//! The scheduler's eight invariants, one deterministic interleaving each (docs/architecture.md,
//! "Scheduler"). `props` checks the same rules over random interleavings.

use cay_skill_api::ids::CardId;
use cay_skill_api::lock::Lock;

use super::testkit::{Harness, granted, started, t, wake, win};
use super::{FailWhy, SchedCmd, SchedEvent, Scheduler, TaskState};

/// (1) No two steps hold the same exclusive lock.
#[test]
fn no_two_steps_hold_the_same_exclusive_lock() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    assert!(granted(&h.need(1, &[Lock::Console, win(1)]), 1));
    let ev = h.need(2, &[win(1)]);
    assert!(!granted(&ev, 2));
    assert_eq!(h.s.holder(&win(1)), Some(t(1)));
    assert!(!h.holds(2, &win(1)));
    let ev = h.release(1, &[win(1)]);
    assert!(granted(&ev, 2));
    assert_eq!(h.s.holder(&win(1)), Some(t(2)));
}

/// (2) A step holds no lock while its model call runs: `model` is granted only alone.
#[test]
fn no_lock_is_held_while_a_model_call_runs() {
    let mut h = Harness::new();
    h.command(1);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    let before = h.s.held_by(t(1));
    let refused = h.try_cmd(SchedCmd::NeedLocks {
        task: t(1),
        locks: vec![Lock::Model],
    });
    assert_eq!(refused.unwrap_err(), super::SchedError::ModelBesideLock);
    assert_eq!(h.s.held_by(t(1)), before);
    let mixed = h.try_cmd(SchedCmd::NeedLocks {
        task: t(1),
        locks: vec![Lock::Model, Lock::Input],
    });
    assert_eq!(mixed.unwrap_err(), super::SchedError::ModelBesideLock);

    // Think, then act: release, call the model, then take the locks to act.
    h.release(1, &[win(1)]);
    assert!(granted(&h.need(1, &[Lock::Model]), 1));
    assert_eq!(h.s.held_by(t(1)), vec![Lock::Model]);
    let acting = h.try_cmd(SchedCmd::NeedLocks {
        task: t(1),
        locks: vec![Lock::Input],
    });
    assert_eq!(acting.unwrap_err(), super::SchedError::ModelBesideLock);
    h.release(1, &[Lock::Model]);
    assert!(granted(&h.need(1, &[Lock::Input]), 1));
}

/// (3) `input` is never held longer than 40 ms between releases.
#[test]
fn input_is_never_held_longer_than_40_ms_between_releases() {
    let mut h = Harness::new();
    h.command(1);
    h.at(100);
    let ev = h.need(1, &[Lock::Input, win(1)]);
    assert!(granted(&ev, 1));
    assert_eq!(wake(&ev), Some(h.now + super::INPUT_BATCH));
    h.at(139);
    h.cmd(SchedCmd::Tick);
    assert!(h.holds(1, &Lock::Input));
    h.at(140);
    let ev = h.cmd(SchedCmd::Tick);
    assert!(!h.holds(1, &Lock::Input));
    assert!(h.holds(1, &win(1)), "only input is taken back");
    assert!(ev.iter().any(|e| matches!(
        e,
        SchedEvent::Revoked { task, locks } if *task == t(1) && *locks == vec![Lock::Input]
    )));
}

/// (4) The newest command's step acquires `input` within one release of asking.
#[test]
fn newest_command_acquires_input_within_one_release() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.command(3);
    assert!(granted(&h.need(1, &[Lock::Input]), 1));
    h.at(5);
    h.need(2, &[Lock::Input]);
    h.at(10);
    h.need(3, &[Lock::Input]);
    // Task 1 releases between batches and asks again: the newest goes first, then arrival order.
    h.at(20);
    let ev = h.release(1, &[Lock::Input]);
    assert!(granted(&ev, 3));
    h.need(1, &[Lock::Input]);
    h.at(30);
    let ev = h.release(3, &[Lock::Input]);
    assert!(
        granted(&ev, 2),
        "older waiting steps follow in arrival order"
    );
}

/// (5) A waiting step is overtaken only by a step with disjoint locks.
#[test]
fn waiting_step_is_overtaken_only_by_disjoint_locks() {
    let mut h = Harness::new();
    for n in 1..=4 {
        h.submit_as(n, super::Origin::Trigger, super::TaskKind::Plain);
        h.step(n, false);
    }
    assert!(granted(&h.need(1, &[win(1)]), 1));
    // Task 2 needs window 1 (held) and window 2 (free): it waits, and so blocks window 2.
    assert!(!granted(&h.need(2, &[win(1), win(2)]), 2));
    assert!(
        !granted(&h.need(3, &[win(2)]), 3),
        "shares window 2 with task 2"
    );
    assert!(granted(&h.need(4, &[Lock::Console]), 4), "disjoint");
    let ev = h.release(1, &[win(1)]);
    assert!(granted(&ev, 2));
    assert!(!granted(&ev, 3));
    let ev = h.release(2, &[win(1), win(2)]);
    assert!(granted(&ev, 3));
}

/// (6) A card-waiting task holds no lock, and re-acquires its locks atomically on confirm.
#[test]
fn card_waiting_task_holds_no_lock() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.need(1, &[Lock::Input, win(1)]);
    h.need(2, &[win(1)]);
    let ev = h.cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(7),
    });
    assert!(h.s.held_by(t(1)).is_empty());
    assert!(granted(&ev, 2), "the card freed window 1");
    assert!(matches!(
        h.s.state(t(1)),
        Some(TaskState::WaitingCard {
            card: CardId(7),
            ..
        })
    ));
    let ev = h.cmd(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![Lock::Input, win(1)],
    });
    assert!(!granted(&ev, 1));
    assert!(h.s.held_by(t(1)).is_empty(), "all or none");
    let ev = h.cmd(SchedCmd::StepEnded { task: t(2) });
    let reverify = ev.iter().any(|e| {
        matches!(e, SchedEvent::Granted { task, reverify: true, locks }
            if *task == t(1) && locks.holds(&Lock::Input) && locks.holds(&win(1)))
    });
    assert!(reverify);
}

/// (7) A stop releases every lock within 200 ms.
#[test]
fn stop_releases_every_lock_within_200_ms() {
    let mut h = Harness::new();
    for n in 1..=4 {
        h.command(n);
    }
    h.submit_as(5, super::Origin::Command, super::TaskKind::Plain);
    h.need(1, &[Lock::Input]);
    h.need(2, &[win(1), Lock::Console]);
    h.need(3, &[Lock::Model]);
    h.need(4, &[win(1)]);
    h.at(1000);
    let ev = h.cmd(SchedCmd::StopAll);
    let deadline = h.now + super::STOP_DEADLINE;
    for lock in [Lock::Input, Lock::Console, Lock::Model, win(1)] {
        assert_eq!(h.s.holder(&lock), None, "{lock:?}");
    }
    assert!(h.now <= deadline);
    assert_eq!(h.s.running(), 0);
    assert!(h.s.queue().is_empty());
    assert_eq!(h.s.waiting().count(), 0);
    let cancelled = ev
        .iter()
        .filter(|e| matches!(e, SchedEvent::Cancel(_)))
        .count();
    assert_eq!(
        cancelled, 4,
        "the running workers stop; the queued fifth had none"
    );
    assert_eq!(wake(&ev), None);
}

/// (8) A side-effect step is never re-run after a crash.
#[test]
fn side_effect_step_is_never_rerun_after_a_crash() {
    let mut h = Harness::new();
    let mut disk: Vec<super::SavedTask> = Vec::new();
    let mut keep = |ev: &[SchedEvent]| {
        for e in ev {
            match e {
                SchedEvent::Persist(row) => {
                    disk.retain(|s| s.id != row.id);
                    disk.push(row.clone());
                }
                SchedEvent::Forget(id) => disk.retain(|s| s.id != *id),
                _ => {}
            }
        }
    };
    keep(&h.command(1));
    keep(&h.command(2));
    let ev = h.need(1, &[Lock::Input]);
    let persisted = ev
        .iter()
        .position(|e| matches!(e, SchedEvent::Persist(row) if row.id == t(1) && row.may_have_run));
    let granted_at = ev
        .iter()
        .position(|e| matches!(e, SchedEvent::Granted { .. }));
    assert!(
        matches!((persisted, granted_at), (Some(p), Some(g)) if p < g),
        "the row is written before the worker may act"
    );
    keep(&ev);
    keep(&h.cmd(SchedCmd::CardWait {
        task: t(2),
        card: CardId(3),
    }));
    // Cay crashes here: task 1 may have typed; task 2 waits on its card.
    let mut s = Scheduler::restore(disk.clone());
    let mut out = Vec::new();
    s.handle(SchedCmd::Resume(t(1)), h.now, &mut out).unwrap();
    s.handle(SchedCmd::Resume(t(2)), h.now, &mut out).unwrap();
    assert!(out.iter().any(|e| matches!(
        e,
        SchedEvent::State(id, TaskState::Failed { why: FailWhy::MayHaveRun }) if *id == t(1)
    )));
    assert_eq!(started(&out), vec![t(2)], "task 1 never starts again");
    assert!(out.iter().any(|e| matches!(
        e,
        SchedEvent::Start { task, card: Some(CardId(3)), .. } if *task == t(2)
    )));
}
