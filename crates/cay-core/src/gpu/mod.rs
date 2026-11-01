//! The GPU priority queue: the one sender of every GPU request, one at a time across all children
//! (docs/architecture.md, "GPU queue"). Pure: the caller passes the time, acts on the returned
//! [`Action`]s and reports each stream's end, so it runs and is tested with no child and no clock.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cay_skill_api::ids::TaskId;
use cay_skill_api::lock::{HeldLocks, Lock};

use crate::llm::{CancelToken, ChatRequest, ChildClient, Chunk, Completion, LlmError};
use crate::model::Child;

/// A waiting partial older than this is dropped for the next one (est.).
pub const PARTIAL_CADENCE: Duration = Duration::from_millis(500);
/// No request gets a shorter deadline.
pub const MIN_DEADLINE: Duration = Duration::from_secs(2);

/// What a request is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallKind {
    FinalTranscript,
    CapDecode,
    Route,
    Clarify,
    Draft,
    Click,
    /// One step of a task on an app or site Cay has no adapter for.
    T16Step,
    Score,
    Partial,
    Speculative,
    VisionStep,
    SlotBuild,
    /// A free goal plan.
    Plan,
    /// A memory statement.
    Extract,
}

/// Most urgent first; arrival order within one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Prio {
    P1Newest,
    P2TaskStep,
    P3OlderDraft,
    P4Partial,
}

const PRIOS: usize = 4;

impl CallKind {
    /// `newest`: the request serves the newest command. It matters only for a draft.
    pub fn prio(self, newest: bool) -> Prio {
        use CallKind::*;
        match self {
            FinalTranscript | CapDecode | Route | Clarify => Prio::P1Newest,
            Draft if newest => Prio::P1Newest,
            Click | T16Step | VisionStep | Score => Prio::P2TaskStep,
            Draft | Plan | Extract => Prio::P3OlderDraft,
            Partial | Speculative | SlotBuild => Prio::P4Partial,
        }
    }

    /// An aborted request of this kind goes back in line and re-reads its own suffix.
    fn resumes(self) -> bool {
        matches!(
            self,
            CallKind::Draft | CallKind::T16Step | CallKind::Click | CallKind::Plan
        )
    }
}

/// A queued request's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReqId(pub u64);

/// One request. `B` is what the transport sends; its `Debug` never prints it.
pub struct GpuRequest<B> {
    pub kind: CallKind,
    /// Set only by [`GpuRequest::new`], so a kind can't be queued above its priority.
    prio: Prio,
    pub task: Option<TaskId>,
    pub body: B,
    pub deadline: Duration,
    pub target: Child,
    /// The step's grant: the shared `model` lock, and never `input`.
    pub locks: Arc<HeldLocks>,
}

impl<B> GpuRequest<B> {
    pub fn new(
        kind: CallKind,
        newest: bool,
        task: Option<TaskId>,
        body: B,
        deadline: Duration,
        target: Child,
        locks: Arc<HeldLocks>,
    ) -> Self {
        GpuRequest {
            kind,
            prio: kind.prio(newest),
            task,
            body,
            deadline,
            target,
            locks,
        }
    }
}

impl<B> fmt::Debug for GpuRequest<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuRequest")
            .field("kind", &self.kind)
            .field("prio", &self.prio)
            .field("task", &self.task)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// How a request ended.
#[derive(Clone, Debug, PartialEq)]
pub enum GpuOutcome {
    Done(Completion),
    Aborted {
        resumable: bool,
    },
    Timeout,
    ChildGone,
    /// A stale partial, never sent.
    Dropped,
    /// A request without the right lock, never sent.
    NoLock,
    /// The child answered with an error; it is still there.
    Failed(LlmError),
}

/// What the caller does next.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Open this request's stream on its child. `resumed`: it was aborted earlier, so re-read its suffix.
    Start {
        id: ReqId,
        child: Child,
        resumed: bool,
    },
    /// Close this request's stream. An abort is a dropped connection, never a server call.
    Cancel { id: ReqId },
    /// This request is over; tell whoever waits on it.
    Finished { id: ReqId, outcome: GpuOutcome },
    /// The active request ran past its deadline; probe the child's health.
    DeadlineMissed { id: ReqId, child: Child },
}

struct Waiting<B> {
    id: ReqId,
    req: GpuRequest<B>,
    submitted: Instant,
    resumed: bool,
}

struct Active<B> {
    entry: Waiting<B>,
    started: Instant,
    /// A cancel went out.
    cancelling: bool,
    /// Ended by [`GpuQueue::abort`], so it does not go back in line.
    abandoned: bool,
    encoding: bool,
    missed: bool,
}

/// The queue. See the module's documentation.
pub struct GpuQueue<B> {
    waiting: [VecDeque<Waiting<B>>; PRIOS],
    active: Option<Active<B>>,
    down: BTreeSet<Child>,
    partial_cadence: Duration,
    next_id: u64,
}

impl<B> GpuQueue<B> {
    pub fn new(partial_cadence: Duration) -> Self {
        GpuQueue {
            waiting: std::array::from_fn(|_| VecDeque::new()),
            active: None,
            down: BTreeSet::new(),
            partial_cadence,
            next_id: 1,
        }
    }

    /// Queues a request. It may start at once, or abort a less urgent active one.
    pub fn submit(&mut self, mut req: GpuRequest<B>, now: Instant) -> (ReqId, Vec<Action>) {
        let id = ReqId(self.next_id);
        self.next_id += 1;
        let mut out = Vec::new();
        // No path reaches a child without the scheduler, and `input` is never held across a model call.
        if !req.locks.holds(&Lock::Model) || req.locks.holds(&Lock::Input) {
            out.push(finished(id, GpuOutcome::NoLock));
            return (id, out);
        }
        // Refused here, or it would abort the active request for nothing.
        if self.down.contains(&req.target) {
            out.push(finished(id, GpuOutcome::ChildGone));
            return (id, out);
        }
        req.deadline = req.deadline.max(MIN_DEADLINE);
        if req.kind == CallKind::Partial {
            // One partial waits at a time: the newer one has the newer audio.
            let line = &mut self.waiting[req.prio as usize];
            line.retain(|w| {
                let stale = w.req.kind == CallKind::Partial && w.req.target == req.target;
                if stale {
                    out.push(finished(w.id, GpuOutcome::Dropped));
                }
                !stale
            });
        }
        self.waiting[req.prio as usize].push_back(Waiting {
            id,
            req,
            submitted: now,
            resumed: false,
        });
        if self.active.is_some() {
            self.preempt_if_needed(&mut out);
        } else {
            self.start_next(now, &mut out);
        }
        (id, out)
    }

    /// A stream ended. A result for anything but the active request is late and ignored.
    pub fn on_finished(&mut self, id: ReqId, outcome: GpuOutcome, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if self.active.as_ref().is_none_or(|a| a.entry.id != id) {
            return out;
        }
        let Some(active) = self.active.take() else {
            return out;
        };
        if outcome == GpuOutcome::ChildGone {
            out.push(finished(id, outcome));
            out.extend(self.child_gone(active.entry.req.target, now));
            return out;
        }
        let requeue = matches!(outcome, GpuOutcome::Aborted { .. })
            && !active.abandoned
            && active.entry.req.kind.resumes();
        if requeue {
            let mut entry = active.entry;
            entry.resumed = true;
            let line = &mut self.waiting[entry.req.prio as usize];
            // Ids are in arrival order, so this is its original place.
            let at = line.partition_point(|w| w.id < entry.id);
            line.insert(at, entry);
        } else {
            out.push(finished(id, outcome));
        }
        self.start_next(now, &mut out);
        out
    }

    /// The image encode of the active vision step began; it cannot be interrupted until it ends.
    pub fn encode_started(&mut self, id: ReqId) {
        if let Some(a) = self.active.as_mut().filter(|a| a.entry.id == id) {
            a.encoding = true;
        }
    }

    /// The encode ended; a request that waited for it may now abort the step.
    pub fn encode_finished(&mut self, id: ReqId) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(a) = self.active.as_mut().filter(|a| a.entry.id == id) {
            a.encoding = false;
            if a.abandoned && !a.cancelling {
                a.cancelling = true;
                out.push(Action::Cancel { id });
            }
            self.preempt_if_needed(&mut out);
        }
        out
    }

    /// Ends one request for good. An active one in its image encode is cancelled when the encode ends.
    pub fn abort(&mut self, id: ReqId) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(a) = self.active.as_mut().filter(|a| a.entry.id == id) {
            a.abandoned = true;
            if !a.encoding && !a.cancelling {
                a.cancelling = true;
                out.push(Action::Cancel { id });
            }
            return out;
        }
        for line in &mut self.waiting {
            if let Some(at) = line.iter().position(|w| w.id == id) {
                line.remove(at);
                out.push(finished(id, GpuOutcome::Aborted { resumable: false }));
            }
        }
        out
    }

    /// Ends every request, for the emergency stop.
    pub fn abort_all(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        if let Some(id) = self.active.as_ref().map(|a| a.entry.id) {
            out = self.abort(id);
        }
        for line in &mut self.waiting {
            for w in line.drain(..) {
                out.push(finished(w.id, GpuOutcome::Aborted { resumable: false }));
            }
        }
        out
    }

    /// A child died: its requests end, and nothing is sent to it until [`Self::child_up`].
    pub fn child_gone(&mut self, child: Child, now: Instant) -> Vec<Action> {
        self.down.insert(child);
        let mut out = Vec::new();
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.entry.req.target == child)
            && let Some(a) = self.active.take()
        {
            out.push(finished(a.entry.id, GpuOutcome::ChildGone));
        }
        for line in &mut self.waiting {
            line.retain(|w| {
                let gone = w.req.target == child;
                if gone {
                    out.push(finished(w.id, GpuOutcome::ChildGone));
                }
                !gone
            });
        }
        if self.active.is_none() {
            self.start_next(now, &mut out);
        }
        out
    }

    pub fn child_up(&mut self, child: Child) {
        self.down.remove(&child);
    }

    /// Reports the active request's missed deadline, once.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        match self.active.as_mut() {
            Some(a) if !a.missed && now.duration_since(a.started) > a.entry.req.deadline => {
                a.missed = true;
                vec![Action::DeadlineMissed {
                    id: a.entry.id,
                    child: a.entry.req.target,
                }]
            }
            _ => Vec::new(),
        }
    }

    /// When [`Self::tick`] next has something to say; `None` while idle, so idle means no wakeups.
    pub fn next_wake(&self) -> Option<Instant> {
        let a = self.active.as_ref().filter(|a| !a.missed)?;
        Some(a.started + a.entry.req.deadline)
    }

    /// The body of the active request, for the caller to send after [`Action::Start`].
    pub fn active_body(&self, id: ReqId) -> Option<&B> {
        let a = self.active.as_ref().filter(|a| a.entry.id == id)?;
        Some(&a.entry.req.body)
    }

    /// The active request's deadline with its floor, which is what the caller passes to [`run`].
    pub fn active_deadline(&self, id: ReqId) -> Option<Duration> {
        let a = self.active.as_ref().filter(|a| a.entry.id == id)?;
        Some(a.entry.req.deadline)
    }

    fn preempt_if_needed(&mut self, out: &mut Vec<Action>) {
        let Some(top) = self.waiting.iter().position(|l| !l.is_empty()) else {
            return;
        };
        let Some(a) = self.active.as_mut() else {
            return;
        };
        if top < a.entry.req.prio as usize && !a.encoding && !a.cancelling {
            a.cancelling = true;
            out.push(Action::Cancel { id: a.entry.id });
        }
    }

    fn start_next(&mut self, now: Instant, out: &mut Vec<Action>) {
        for p in 0..PRIOS {
            while let Some(entry) = self.waiting[p].pop_front() {
                if entry.req.kind == CallKind::Partial
                    && now.duration_since(entry.submitted) > self.partial_cadence
                {
                    out.push(finished(entry.id, GpuOutcome::Dropped));
                    continue;
                }
                if self.down.contains(&entry.req.target) {
                    out.push(finished(entry.id, GpuOutcome::ChildGone));
                    continue;
                }
                out.push(Action::Start {
                    id: entry.id,
                    child: entry.req.target,
                    resumed: entry.resumed,
                });
                self.active = Some(Active {
                    entry,
                    started: now,
                    cancelling: false,
                    abandoned: false,
                    encoding: false,
                    missed: false,
                });
                return;
            }
        }
    }
}

fn finished(id: ReqId, outcome: GpuOutcome) -> Action {
    Action::Finished { id, outcome }
}

/// Sends one body to a child. The seam between the queue's driver and HTTP.
pub trait Transport<B> {
    fn stream(
        &self,
        body: &B,
        deadline: Duration,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<Completion, LlmError>;
}

impl<'r> Transport<ChatRequest<'r>> for ChildClient {
    fn stream(
        &self,
        body: &ChatRequest<'r>,
        deadline: Duration,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<Completion, LlmError> {
        ChildClient::stream(self, body, deadline, cancel, on_chunk)
    }
}

/// Runs one stream on the child's HTTP thread and names how it ended, for [`GpuQueue::on_finished`],
/// which decides whether an aborted request resumes.
pub fn run<B>(
    transport: &dyn Transport<B>,
    body: &B,
    deadline: Duration,
    cancel: &CancelToken,
    on_chunk: &mut dyn FnMut(Chunk),
) -> GpuOutcome {
    match transport.stream(body, deadline, cancel, on_chunk) {
        Ok(c) => GpuOutcome::Done(c),
        Err(LlmError::Cancelled) => GpuOutcome::Aborted { resumable: false },
        Err(LlmError::Deadline) => GpuOutcome::Timeout,
        Err(LlmError::ConnectTimeout | LlmError::Io(_)) => GpuOutcome::ChildGone,
        Err(e) => GpuOutcome::Failed(e),
    }
}

#[cfg(test)]
mod tests;
