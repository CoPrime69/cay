use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cay_skill_api::ids::TaskId;
use cay_skill_api::lock::{HeldLocks, Lock};
use proptest::prelude::*;

use super::*;
use crate::llm::{CancelToken, Chunk, Completion, LlmError, StopReason};
use crate::model::Child;

const SEC: Duration = Duration::from_secs(1);

fn req(kind: CallKind, newest: bool) -> GpuRequest<&'static str> {
    GpuRequest::new(
        kind,
        newest,
        None,
        "body",
        3 * SEC,
        Child::Router,
        Arc::new(HeldLocks::scheduler_grant(vec![Lock::Model])),
    )
}

fn done() -> GpuOutcome {
    GpuOutcome::Done(Completion {
        stop: StopReason::Stop,
        timings: None,
    })
}

struct Q {
    q: GpuQueue<&'static str>,
    now: Instant,
}

impl Q {
    fn new() -> Q {
        Q {
            q: GpuQueue::new(PARTIAL_CADENCE),
            now: Instant::now(),
        }
    }
    fn add(&mut self, kind: CallKind, newest: bool) -> (ReqId, Vec<Action>) {
        self.q.submit(req(kind, newest), self.now)
    }
    fn fin(&mut self, id: ReqId, o: GpuOutcome) -> Vec<Action> {
        self.q.on_finished(id, o, self.now)
    }
}

fn start(id: ReqId) -> Action {
    Action::Start {
        id,
        child: Child::Router,
        resumed: false,
    }
}

#[test]
fn priorities_follow_the_kind_and_whether_the_command_is_newest() {
    use CallKind::*;
    for k in [FinalTranscript, CapDecode, Route, Clarify] {
        assert_eq!(k.prio(true), Prio::P1Newest, "{k:?}");
    }
    assert_eq!(Draft.prio(true), Prio::P1Newest);
    assert_eq!(Draft.prio(false), Prio::P3OlderDraft);
    for k in [Click, T16Step, VisionStep, Score] {
        assert_eq!(k.prio(false), Prio::P2TaskStep, "{k:?}");
    }
    for k in [Plan, Extract] {
        assert_eq!(k.prio(true), Prio::P3OlderDraft, "{k:?}");
    }
    for k in [Partial, Speculative, SlotBuild] {
        assert_eq!(k.prio(false), Prio::P4Partial, "{k:?}");
    }
}

#[test]
fn an_idle_queue_starts_at_once_and_a_busy_one_keeps_arrival_order() {
    let mut q = Q::new();
    let (a, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [start(a)]);
    assert_eq!(q.q.active_body(a), Some(&"body"));
    let (b, acts) = q.add(CallKind::Score, false);
    assert_eq!(q.q.active_body(b), None);
    assert!(acts.is_empty());
    let (c, _) = q.add(CallKind::T16Step, false);
    let acts = q.fin(a, done());
    assert_eq!(
        acts,
        [
            Action::Finished {
                id: a,
                outcome: done()
            },
            start(b)
        ]
    );
    assert_eq!(q.fin(b, done())[1], start(c));
    assert_eq!(q.fin(c, done()).len(), 1);
}

#[test]
fn a_more_urgent_request_aborts_the_active_one_which_resumes_after() {
    let mut q = Q::new();
    let (draft, _) = q.add(CallKind::Draft, false);
    let (route, acts) = q.add(CallKind::Route, true);
    assert_eq!(acts, [Action::Cancel { id: draft }]);
    // The aborted draft goes back in line: no result yet, and the route runs.
    let acts = q.fin(draft, GpuOutcome::Aborted { resumable: false });
    assert_eq!(acts, [start(route)]);
    let acts = q.fin(route, done());
    assert_eq!(
        acts[1],
        Action::Start {
            id: draft,
            child: Child::Router,
            resumed: true
        }
    );
}

#[test]
fn a_cancel_is_sent_once_even_with_two_urgent_arrivals() {
    let mut q = Q::new();
    q.add(CallKind::Plan, true);
    let (_, first) = q.add(CallKind::Route, true);
    let (_, second) = q.add(CallKind::Click, false);
    assert_eq!(first.len(), 1);
    assert!(second.is_empty());
}

#[test]
fn a_plan_resumes_and_an_extract_does_not() {
    let mut q = Q::new();
    let (e, _) = q.add(CallKind::Extract, true);
    let (c, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [Action::Cancel { id: e }]);
    let acts = q.fin(e, GpuOutcome::Aborted { resumable: false });
    assert_eq!(
        acts,
        [
            Action::Finished {
                id: e,
                outcome: GpuOutcome::Aborted { resumable: false }
            },
            start(c)
        ]
    );
    q.fin(c, done());

    let (p, _) = q.add(CallKind::Plan, true);
    let (c, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [Action::Cancel { id: p }]);
    assert_eq!(
        q.fin(p, GpuOutcome::Aborted { resumable: false }),
        [start(c)]
    );
}

#[test]
fn equal_or_lower_priority_never_aborts() {
    let mut q = Q::new();
    q.add(CallKind::Click, false);
    assert!(q.add(CallKind::Score, false).1.is_empty());
    assert!(q.add(CallKind::Plan, true).1.is_empty());
    assert!(q.add(CallKind::SlotBuild, false).1.is_empty());
}

#[test]
fn a_resumed_request_keeps_its_place_ahead_of_later_arrivals() {
    let mut q = Q::new();
    let (first, _) = q.add(CallKind::Draft, false);
    let (later, _) = q.add(CallKind::Plan, true);
    let (route, _) = q.add(CallKind::Route, true);
    q.fin(first, GpuOutcome::Aborted { resumable: false });
    let acts = q.fin(route, done());
    assert_eq!(
        acts[1],
        Action::Start {
            id: first,
            child: Child::Router,
            resumed: true
        }
    );
    assert_eq!(q.fin(first, done())[1], start(later));
}

#[test]
fn a_new_partial_replaces_a_waiting_one() {
    let mut q = Q::new();
    let (r, _) = q.add(CallKind::Click, false);
    let (old, _) = q.add(CallKind::Partial, false);
    let (new, acts) = q.add(CallKind::Partial, false);
    assert_eq!(
        acts,
        [Action::Finished {
            id: old,
            outcome: GpuOutcome::Dropped
        }]
    );
    assert_eq!(q.fin(r, done())[1], start(new));
}

#[test]
fn a_partial_older_than_its_cadence_is_dropped_not_run() {
    let mut q = Q::new();
    let (r, _) = q.add(CallKind::Click, false);
    let (old, _) = q.add(CallKind::Partial, false);
    let (spec, _) = q.add(CallKind::Speculative, false);
    q.now += PARTIAL_CADENCE + Duration::from_millis(1);
    let acts = q.fin(r, done());
    assert_eq!(
        acts[1],
        Action::Finished {
            id: old,
            outcome: GpuOutcome::Dropped
        }
    );
    assert_eq!(acts[2], start(spec), "only a partial goes stale");
}

#[test]
fn a_partial_exactly_at_its_cadence_still_runs() {
    let mut q = Q::new();
    let (r, _) = q.add(CallKind::Click, false);
    let (p, _) = q.add(CallKind::Partial, false);
    q.now += PARTIAL_CADENCE;
    assert_eq!(q.fin(r, done())[1], start(p));
}

#[test]
fn a_running_image_encode_is_never_aborted_until_it_ends() {
    let mut q = Q::new();
    let (v, _) = q.add(CallKind::VisionStep, false);
    q.q.encode_started(v);
    let (route, acts) = q.add(CallKind::Route, true);
    assert!(acts.is_empty());
    assert!(q.q.abort(v).is_empty());
    assert_eq!(q.q.encode_finished(v), [Action::Cancel { id: v }]);
    let acts = q.fin(v, GpuOutcome::Aborted { resumable: false });
    assert_eq!(acts.last(), Some(&start(route)));
}

#[test]
fn before_its_encode_a_vision_step_can_be_aborted() {
    let mut q = Q::new();
    let (v, _) = q.add(CallKind::VisionStep, false);
    let (_, acts) = q.add(CallKind::Route, true);
    assert_eq!(acts, [Action::Cancel { id: v }]);
}

#[test]
fn an_encode_ending_with_nothing_urgent_cancels_nothing() {
    let mut q = Q::new();
    let (v, _) = q.add(CallKind::VisionStep, false);
    q.q.encode_started(v);
    assert!(q.q.encode_finished(v).is_empty());
    assert!(q.add(CallKind::Route, true).1.len() == 1, "abortable again");
}

#[test]
fn an_explicit_abort_ends_a_request_for_good() {
    let mut q = Q::new();
    let (d, _) = q.add(CallKind::Click, false);
    let (w, _) = q.add(CallKind::Score, false);
    assert_eq!(q.q.abort(d), [Action::Cancel { id: d }]);
    let acts = q.fin(d, GpuOutcome::Aborted { resumable: false });
    assert_eq!(
        acts[0],
        Action::Finished {
            id: d,
            outcome: GpuOutcome::Aborted { resumable: false }
        }
    );
    assert_eq!(acts[1], start(w));
    let (x, _) = q.add(CallKind::Score, false);
    assert_eq!(
        q.q.abort(x),
        [Action::Finished {
            id: x,
            outcome: GpuOutcome::Aborted { resumable: false }
        }]
    );
    assert!(q.q.abort(ReqId(999)).is_empty());
}

#[test]
fn abort_all_empties_the_queue_and_starts_nothing() {
    let mut q = Q::new();
    let (a, _) = q.add(CallKind::Click, false);
    let (b, _) = q.add(CallKind::Score, false);
    let acts = q.q.abort_all();
    assert!(acts.contains(&Action::Cancel { id: a }));
    assert!(acts.contains(&Action::Finished {
        id: b,
        outcome: GpuOutcome::Aborted { resumable: false }
    }));
    assert_eq!(q.fin(a, GpuOutcome::Aborted { resumable: false }).len(), 1);
}

#[test]
fn a_late_result_for_another_request_is_ignored() {
    let mut q = Q::new();
    let (a, _) = q.add(CallKind::Click, false);
    assert!(q.fin(ReqId(a.0 + 9), done()).is_empty());
    assert_eq!(q.fin(a, done()).len(), 1);
}

#[test]
fn a_gone_child_ends_its_requests_and_others_run_on() {
    let mut q = Q::new();
    let (a, _) = q.add(CallKind::Click, false);
    let (b, _) = q.add(CallKind::Score, false);
    let mut other = req(CallKind::Score, false);
    other.target = Child::Vision;
    let (c, _) = q.q.submit(other, q.now);
    let acts = q.q.child_gone(Child::Router, q.now);
    let gone = |id| Action::Finished {
        id,
        outcome: GpuOutcome::ChildGone,
    };
    assert_eq!(
        acts,
        [
            gone(a),
            gone(b),
            Action::Start {
                id: c,
                child: Child::Vision,
                resumed: false
            }
        ]
    );
    q.fin(c, done());
    let (d, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [gone(d)], "still down");
    q.q.child_up(Child::Router);
    let (e, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [start(e)]);
}

#[test]
fn deadlines_have_a_floor_and_a_miss_is_reported_once_for_the_active_request() {
    let mut q = Q::new();
    let mut r = req(CallKind::Click, false);
    r.deadline = Duration::from_millis(100);
    let (a, _) = q.q.submit(r, q.now);
    assert_eq!(q.q.next_wake(), Some(q.now + MIN_DEADLINE));
    assert_eq!(q.q.active_deadline(a), Some(MIN_DEADLINE));
    assert_eq!(q.q.active_deadline(ReqId(a.0 + 9)), None);
    assert!(q.q.tick(q.now + MIN_DEADLINE).is_empty());
    let late = q.now + MIN_DEADLINE + Duration::from_millis(1);
    assert_eq!(
        q.q.tick(late),
        [Action::DeadlineMissed {
            id: a,
            child: Child::Router
        }]
    );
    assert!(q.q.tick(late).is_empty());
    assert_eq!(q.q.next_wake(), None);
    q.fin(a, done());
    assert_eq!(q.q.next_wake(), None, "idle means no wakeups");
}

#[test]
fn every_request_needs_the_model_lock_and_never_the_input_lock() {
    let cases = [
        (vec![], false),
        (vec![Lock::Input], false),
        (vec![Lock::Model, Lock::Input], false),
        (vec![Lock::Model], true),
    ];
    for (locks, runs) in cases {
        for task in [None, Some(TaskId(1))] {
            let mut q = Q::new();
            let mut r = req(CallKind::Click, false);
            r.task = task;
            r.locks = Arc::new(HeldLocks::scheduler_grant(locks.clone()));
            let (id, acts) = q.q.submit(r, q.now);
            let want = if runs {
                start(id)
            } else {
                Action::Finished {
                    id,
                    outcome: GpuOutcome::NoLock,
                }
            };
            assert_eq!(acts, [want]);
        }
    }
}

#[test]
fn a_request_for_a_down_child_never_aborts_the_active_one() {
    let mut q = Q::new();
    q.q.child_gone(Child::Vision, q.now);
    let (e, _) = q.add(CallKind::Extract, false);
    let mut r = req(CallKind::Route, true);
    r.target = Child::Vision;
    let (id, acts) = q.q.submit(r, q.now);
    assert_eq!(
        acts,
        [Action::Finished {
            id,
            outcome: GpuOutcome::ChildGone
        }]
    );
    assert_eq!(q.q.active_body(e), Some(&"body"));
}

#[test]
fn a_stream_that_found_its_child_gone_stops_the_requests_behind_it() {
    let mut q = Q::new();
    let (a, _) = q.add(CallKind::Click, false);
    let (b, _) = q.add(CallKind::Score, false);
    let gone = |id| Action::Finished {
        id,
        outcome: GpuOutcome::ChildGone,
    };
    assert_eq!(q.fin(a, GpuOutcome::ChildGone), [gone(a), gone(b)]);
    let (c, acts) = q.add(CallKind::Click, false);
    assert_eq!(acts, [gone(c)]);
}

#[test]
fn a_failed_or_timed_out_stream_leaves_its_child_up() {
    for outcome in [
        GpuOutcome::Failed(LlmError::Http { status: 500 }),
        GpuOutcome::Timeout,
    ] {
        let mut q = Q::new();
        let (a, _) = q.add(CallKind::Click, false);
        let (b, _) = q.add(CallKind::Score, false);
        let acts = q.fin(a, outcome.clone());
        assert_eq!(acts, [Action::Finished { id: a, outcome }, start(b),]);
        q.fin(b, done());
        let (c, acts) = q.add(CallKind::Click, false);
        assert_eq!(acts, [start(c)]);
    }
}

#[test]
fn a_partial_for_another_child_is_not_replaced() {
    let mut q = Q::new();
    q.add(CallKind::Click, false);
    let mut other = req(CallKind::Partial, false);
    other.target = Child::Vision;
    q.q.submit(other, q.now);
    assert!(q.add(CallKind::Partial, false).1.is_empty());
}

#[test]
fn a_request_prints_no_body() {
    let mut r = req(CallKind::Draft, false);
    r.body = "my secret";
    assert!(!format!("{r:?}").contains("secret"));
}

struct Script(Result<Completion, LlmError>);

impl Transport<&'static str> for Script {
    fn stream(
        &self,
        _: &&'static str,
        _: Duration,
        _: &CancelToken,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<Completion, LlmError> {
        on_chunk(Chunk::default());
        self.0.clone()
    }
}

#[test]
fn the_transport_result_maps_to_an_outcome() {
    let ok = Completion {
        stop: StopReason::Stop,
        timings: None,
    };
    let cases = [
        (Ok(ok), GpuOutcome::Done(ok)),
        (
            Err(LlmError::Cancelled),
            GpuOutcome::Aborted { resumable: false },
        ),
        (Err(LlmError::Deadline), GpuOutcome::Timeout),
        (Err(LlmError::ConnectTimeout), GpuOutcome::ChildGone),
        (
            Err(LlmError::Io(std::io::ErrorKind::ConnectionReset)),
            GpuOutcome::ChildGone,
        ),
        (
            Err(LlmError::Http { status: 500 }),
            GpuOutcome::Failed(LlmError::Http { status: 500 }),
        ),
    ];
    for (result, want) in cases {
        let mut chunks = 0;
        let got = run(&Script(result), &"b", SEC, &CancelToken::new(), &mut |_| {
            chunks += 1
        });
        assert_eq!(got, want);
        assert_eq!(chunks, 1);
    }
}

#[derive(Clone, Debug)]
enum Op {
    Submit(usize, bool, bool),
    SubmitUnlocked(usize),
    Finish,
    Abort(u64),
    Advance(u64),
    Encode,
    AbortAll,
    Gone(bool),
    Up(bool),
}

fn child(vision: bool) -> Child {
    if vision { Child::Vision } else { Child::Router }
}

const KINDS: [CallKind; 14] = [
    CallKind::FinalTranscript,
    CallKind::CapDecode,
    CallKind::Route,
    CallKind::Clarify,
    CallKind::Draft,
    CallKind::Click,
    CallKind::T16Step,
    CallKind::Score,
    CallKind::Partial,
    CallKind::Speculative,
    CallKind::VisionStep,
    CallKind::SlotBuild,
    CallKind::Plan,
    CallKind::Extract,
];

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..KINDS.len(), any::<bool>(), any::<bool>()).prop_map(|(k, n, v)| Op::Submit(k, n, v)),
        1 => (0..KINDS.len()).prop_map(Op::SubmitUnlocked),
        3 => Just(Op::Finish),
        1 => (0u64..12).prop_map(Op::Abort),
        2 => (0u64..900).prop_map(Op::Advance),
        1 => Just(Op::Encode),
        1 => prop_oneof![
            Just(Op::AbortAll),
            any::<bool>().prop_map(Op::Gone),
            any::<bool>().prop_map(Op::Up),
        ],
    ]
}

proptest! {
    /// Whatever happens: one active at a time, the most urgent waiting request starts, nothing starts
    /// on a down child or after its result, a stale partial never starts, an encoding request is never
    /// cancelled, and every request gets exactly one result once the queue drains.
    #[test]
    fn the_queue_keeps_its_invariants(ops in prop::collection::vec(op(), 1..60)) {
        let mut q = GpuQueue::new(PARTIAL_CADENCE);
        let mut now = Instant::now();
        let mut active: Option<ReqId> = None;
        let mut encoding: Option<ReqId> = None;
        let mut cancelled = HashSet::new();
        let mut results: HashMap<ReqId, u32> = HashMap::new();
        let mut info: HashMap<ReqId, (CallKind, Prio, Instant)> = HashMap::new();
        let mut ids = Vec::new();
        let mut waiting: HashSet<ReqId> = HashSet::new();
        let mut down: HashSet<Child> = HashSet::new();
        for op in ops.into_iter().chain(std::iter::repeat_n(Op::Finish, 200)) {
            let acts = match op {
                Op::Submit(k, n, v) => {
                    let mut r = req(KINDS[k], n);
                    r.target = child(v);
                    let (id, a) = q.submit(r, now);
                    info.insert(id, (KINDS[k], KINDS[k].prio(n), now));
                    ids.push(id);
                    waiting.insert(id);
                    a
                }
                Op::SubmitUnlocked(k) => {
                    let mut r = req(KINDS[k], false);
                    r.locks = Arc::new(HeldLocks::none());
                    let (id, a) = q.submit(r, now);
                    info.insert(id, (KINDS[k], KINDS[k].prio(false), now));
                    ids.push(id);
                    waiting.insert(id);
                    prop_assert_eq!(a.clone(), vec![Action::Finished { id, outcome: GpuOutcome::NoLock }]);
                    a
                }
                Op::Finish => match active.take().inspect(|id| { waiting.insert(*id); }) {
                    Some(id) if cancelled.contains(&id) => {
                        q.on_finished(id, GpuOutcome::Aborted { resumable: false }, now)
                    }
                    Some(id) => {
                        if encoding == Some(id) {
                            encoding = None;
                            let a = q.encode_finished(id);
                            for x in &a {
                                if let Action::Cancel { id } = x { cancelled.insert(*id); }
                            }
                        }
                        if cancelled.contains(&id) {
                            q.on_finished(id, GpuOutcome::Aborted { resumable: false }, now)
                        } else {
                            q.on_finished(id, done(), now)
                        }
                    }
                    None => Vec::new(),
                },
                Op::Abort(i) => ids.get(i as usize).map_or(Vec::new(), |id| q.abort(*id)),
                Op::Advance(ms) => { now += Duration::from_millis(ms); Vec::new() }
                Op::Encode => {
                    if let Some(id) = active
                        && info[&id].0 == CallKind::VisionStep
                        && !cancelled.contains(&id)
                    {
                        q.encode_started(id);
                        encoding = Some(id);
                    }
                    Vec::new()
                }
                Op::AbortAll => q.abort_all(),
                Op::Gone(v) => { down.insert(child(v)); q.child_gone(child(v), now) }
                Op::Up(v) => { down.remove(&child(v)); q.child_up(child(v)); Vec::new() }
            };
            for a in acts {
                match a {
                    Action::Start { id, child: c, .. } => {
                        prop_assert!(active.is_none(), "two active");
                        prop_assert!(!results.contains_key(&id), "started after its result");
                        prop_assert!(!down.contains(&c), "started on a down child");
                        waiting.remove(&id);
                        let urgency = info[&id].1;
                        prop_assert!(waiting.iter().all(|w| info[w].1 >= urgency), "overtaken");
                        active = Some(id);
                        cancelled.remove(&id);
                        let (k, _, at) = info[&id];
                        if k == CallKind::Partial {
                            prop_assert!(now.duration_since(at) <= PARTIAL_CADENCE, "stale partial ran");
                        }
                    }
                    Action::Cancel { id } => {
                        prop_assert_eq!(active, Some(id));
                        prop_assert!(encoding != Some(id), "cancelled an encode");
                        cancelled.insert(id);
                    }
                    Action::Finished { id, .. } => {
                        *results.entry(id).or_default() += 1;
                        waiting.remove(&id);
                        if active == Some(id) {
                            active = None;
                            if encoding == Some(id) { encoding = None; }
                        }
                    }
                    Action::DeadlineMissed { .. } => {}
                }
            }
        }
        prop_assert!(active.is_none());
        for id in &ids {
            prop_assert_eq!(results.get(id).copied(), Some(1), "{:?}", id);
        }
    }
}
