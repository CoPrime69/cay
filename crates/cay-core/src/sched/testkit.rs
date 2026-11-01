//! A scripted clock and helpers for the scheduler's tests.

use std::time::{Duration, Instant};

use cay_skill_api::ids::{TaskId, WindowId};
use cay_skill_api::lock::Lock;

use super::{Origin, SchedCmd, SchedError, SchedEvent, Scheduler, TaskKind, TaskSpec};

pub fn t(n: u32) -> TaskId {
    TaskId(n)
}

pub fn win(n: u64) -> Lock {
    Lock::Window { hwnd: WindowId(n) }
}

pub const SECOND: Duration = Duration::from_secs(1);

pub struct Harness {
    pub s: Scheduler,
    pub t0: Instant,
    pub now: Instant,
}

impl Harness {
    pub fn new() -> Harness {
        let t0 = Instant::now();
        Harness {
            s: Scheduler::new(),
            t0,
            now: t0,
        }
    }

    /// Moves the clock to `ms` after the start.
    pub fn at(&mut self, ms: u64) -> &mut Harness {
        self.now = self.t0 + Duration::from_millis(ms);
        self
    }

    pub fn try_cmd(&mut self, cmd: SchedCmd) -> Result<Vec<SchedEvent>, SchedError> {
        let mut out = Vec::new();
        self.s.handle(cmd, self.now, &mut out)?;
        Ok(out)
    }

    pub fn cmd(&mut self, cmd: SchedCmd) -> Vec<SchedEvent> {
        self.try_cmd(cmd).expect("command refused")
    }

    pub fn submit_as(&mut self, n: u32, origin: Origin, kind: TaskKind) -> Vec<SchedEvent> {
        let spec = TaskSpec {
            origin,
            kind,
            after: None,
        };
        self.cmd(SchedCmd::Submit { task: t(n), spec })
    }

    /// Submits a plain command and opens its first step (a side effect, 8 s timeout).
    pub fn command(&mut self, n: u32) -> Vec<SchedEvent> {
        let mut ev = self.submit_as(n, Origin::Command, TaskKind::Plain);
        ev.extend(self.step(n, true));
        ev
    }

    pub fn step(&mut self, n: u32, side_effect: bool) -> Vec<SchedEvent> {
        self.cmd(SchedCmd::StepStarted {
            task: t(n),
            timeout: 8 * SECOND,
            side_effect,
        })
    }

    pub fn need(&mut self, n: u32, locks: &[Lock]) -> Vec<SchedEvent> {
        self.cmd(SchedCmd::NeedLocks {
            task: t(n),
            locks: locks.to_vec(),
        })
    }

    pub fn release(&mut self, n: u32, locks: &[Lock]) -> Vec<SchedEvent> {
        self.cmd(SchedCmd::Release {
            task: t(n),
            locks: locks.to_vec(),
        })
    }

    pub fn holds(&self, n: u32, lock: &Lock) -> bool {
        self.s.held_by(t(n)).contains(lock)
    }
}

pub fn granted(ev: &[SchedEvent], n: u32) -> bool {
    ev.iter()
        .any(|e| matches!(e, SchedEvent::Granted { task, .. } if *task == t(n)))
}

pub fn started(ev: &[SchedEvent]) -> Vec<TaskId> {
    ev.iter()
        .filter_map(|e| match e {
            SchedEvent::Start { task, .. } => Some(*task),
            _ => None,
        })
        .collect()
}

pub fn wake(ev: &[SchedEvent]) -> Option<Instant> {
    ev.iter().rev().find_map(|e| match e {
        SchedEvent::WakeAt(w) => Some(*w),
        _ => None,
    })
}
