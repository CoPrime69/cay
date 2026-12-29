use cay_skill_api::ids::CardId;
use cay_skill_api::lock::Lock;

use super::testkit::{Harness, SECOND, granted, started, t, wake, win};
use super::*;

fn spec_after(after: u32) -> TaskSpec {
    TaskSpec {
        origin: Origin::Command,
        kind: TaskKind::Plain,
        after: Some(t(after)),
    }
}

#[test]
fn a_fifth_task_queues_until_one_of_four_ends() {
    let mut h = Harness::new();
    for n in 1..=4 {
        assert_eq!(started(&h.command(n)), vec![t(n)]);
    }
    let ev = h.submit_as(5, Origin::Command, TaskKind::Plain);
    assert!(started(&ev).is_empty());
    assert_eq!(h.s.queue(), &[t(5)]);
    assert_eq!(h.s.running(), MAX_RUNNING);
    let ev = h.cmd(SchedCmd::TaskDone { task: t(2) });
    assert_eq!(started(&ev), vec![t(5)]);
    assert!(
        !ev.iter().any(|e| matches!(e, SchedEvent::Cancel(_))),
        "a finished worker needs no cancel"
    );
}

#[test]
fn the_queue_can_be_reordered_started_now_and_cancelled() {
    let mut h = Harness::new();
    for n in 1..=4 {
        h.command(n);
    }
    for n in 5..=8 {
        h.submit_as(n, Origin::Command, TaskKind::Plain);
    }
    h.cmd(SchedCmd::Reorder(vec![t(7), t(6)]));
    assert_eq!(h.s.queue(), &[t(7), t(6), t(5), t(8)]);
    h.cmd(SchedCmd::StartNow(t(8)));
    assert_eq!(h.s.queue(), &[t(8), t(7), t(6), t(5)]);
    h.cmd(SchedCmd::Cancel(t(7)));
    assert_eq!(h.s.queue(), &[t(8), t(6), t(5)]);
    assert_eq!(h.s.state(t(7)), None);
    assert_eq!(
        h.try_cmd(SchedCmd::StartNow(t(1))).unwrap_err(),
        SchedError::WrongState,
        "a running task is not queued"
    );
    assert_eq!(
        h.try_cmd(SchedCmd::Reorder(vec![t(9)])).unwrap_err(),
        SchedError::UnknownTask
    );
    let ev = h.cmd(SchedCmd::TaskFailed { task: t(1) });
    assert_eq!(
        started(&ev),
        vec![t(8)],
        "a failure does not stop the queue"
    );
}

#[test]
fn after_that_waits_for_done_and_asks_when_the_first_fails() {
    let mut h = Harness::new();
    h.command(1);
    let ev = h.cmd(SchedCmd::Submit {
        task: t(2),
        spec: spec_after(1),
    });
    assert!(started(&ev).is_empty());
    let ev = h.cmd(SchedCmd::TaskDone { task: t(1) });
    assert_eq!(started(&ev), vec![t(2)]);

    h.cmd(SchedCmd::Submit {
        task: t(3),
        spec: spec_after(2),
    });
    let ev = h.cmd(SchedCmd::TaskFailed { task: t(2) });
    assert!(started(&ev).is_empty());
    assert!(ev.iter().any(|e| matches!(
        e,
        SchedEvent::AskDependency { task, failed } if *task == t(3) && *failed == t(2)
    )));
    let again = h.cmd(SchedCmd::Tick);
    assert!(
        !again
            .iter()
            .any(|e| matches!(e, SchedEvent::AskDependency { .. })),
        "asked once"
    );
    let ev = h.cmd(SchedCmd::Proceed(t(3)));
    assert_eq!(started(&ev), vec![t(3)]);
}

#[test]
fn locks_are_granted_all_or_none() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.need(1, &[win(2)]);
    assert!(!granted(&h.need(2, &[win(1), win(2)]), 2));
    assert!(
        h.s.held_by(t(2)).is_empty(),
        "window 1 is free but not taken alone"
    );
    assert!(matches!(
        h.s.state(t(2)),
        Some(TaskState::WaitingLocks { on, .. }) if *on == vec![win(1), win(2)]
    ));
}

#[test]
fn a_step_adds_input_to_the_window_it_holds_between_batches() {
    let mut h = Harness::new();
    h.command(1);
    h.need(1, &[Lock::Input, win(1)]);
    h.release(1, &[Lock::Input]);
    let ev = h.need(1, &[Lock::Input, win(1)]);
    assert!(ev.iter().any(|e| matches!(
        e,
        SchedEvent::Granted { locks, .. } if locks.holds(&Lock::Input) && locks.holds(&win(1))
    )));
    assert_eq!(h.s.held_by(t(1)).len(), 2);
}

#[test]
fn foreground_steps_wait_while_the_user_types_and_background_steps_do_not() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.at(1000);
    h.cmd(SchedCmd::UserInput { island: false });
    let ev = h.need(1, &[Lock::Input]);
    assert!(!granted(&ev, 1));
    assert_eq!(h.s.state(t(1)), Some(&TaskState::WaitingYou));
    assert_eq!(wake(&ev), Some(h.t0 + SECOND + TYPING_QUIET));
    assert!(
        granted(&h.need(2, &[win(1)]), 2),
        "background work carries on"
    );
    h.at(2499);
    assert!(!granted(&h.cmd(SchedCmd::Tick), 1));
    h.at(2500);
    assert!(granted(&h.cmd(SchedCmd::Tick), 1));
}

#[test]
fn a_step_that_only_opens_does_not_wait_for_the_user_to_stop_typing() {
    let mut h = Harness::new();
    for n in 1..=3 {
        h.command(n);
    }
    h.cmd(SchedCmd::OnlyOpens { task: t(1) });
    h.cmd(SchedCmd::OnlyOpens { task: t(2) });
    h.at(1000);
    h.cmd(SchedCmd::UserInput { island: false });
    assert!(granted(&h.need(1, &[Lock::Input]), 1));
    // Two never come to the front at once, and one that presses waits as ever.
    assert!(!granted(&h.need(2, &[Lock::Input]), 2));
    h.need(3, &[Lock::Input]);
    assert_eq!(h.s.state(t(3)), Some(&TaskState::WaitingYou));
    let ev = h.cmd(SchedCmd::StepEnded { task: t(1) });
    assert!(granted(&ev, 2) && !granted(&ev, 3));
    // It is only for that step.
    h.cmd(SchedCmd::StepEnded { task: t(2) });
    h.step(1, true);
    h.need(1, &[Lock::Input]);
    assert_eq!(h.s.state(t(1)), Some(&TaskState::WaitingYou));
    // A game holds it up as before.
    h.cmd(SchedCmd::GameStarted);
    h.step(2, false);
    h.cmd(SchedCmd::OnlyOpens { task: t(2) });
    h.need(2, &[Lock::Input]);
    assert_eq!(h.s.state(t(2)), Some(&TaskState::WaitingGame));
}

#[test]
fn island_input_and_cays_own_input_are_not_the_user_typing() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::UserInput { island: true });
    h.at(10);
    h.cmd(SchedCmd::OwnInput);
    h.at(60);
    h.cmd(SchedCmd::UserInput { island: false });
    assert!(granted(&h.need(1, &[Lock::Input]), 1));
    h.release(1, &[Lock::Input]);
    h.at(61);
    h.cmd(SchedCmd::UserInput { island: false });
    assert!(
        !granted(&h.need(1, &[Lock::Input]), 1),
        "61 ms after Cay's input is the user"
    );
}

#[test]
fn speaking_pauses_only_foreground_steps() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.need(1, &[Lock::Input]);
    h.cmd(SchedCmd::UserSpeaking(true));
    assert!(h.holds(1, &Lock::Input), "the current batch finishes");
    h.at(40);
    h.cmd(SchedCmd::Tick);
    h.need(1, &[Lock::Input]);
    assert_eq!(
        h.s.state(t(1)),
        Some(&TaskState::Paused {
            why: PauseWhy::Speaking
        })
    );
    assert!(granted(&h.need(2, &[win(1)]), 2));
    h.command(3);
    h.need(3, &[Lock::Input]);
    let ev = h.cmd(SchedCmd::UserSpeaking(false));
    assert!(granted(&ev, 3), "the new command takes input first");
    assert!(!granted(&ev, 1));
}

#[test]
fn a_game_withdraws_input_except_from_a_task_spoken_during_it() {
    let mut h = Harness::new();
    h.command(1);
    h.need(1, &[Lock::Input]);
    let ev = h.cmd(SchedCmd::GameStarted);
    assert!(!h.holds(1, &Lock::Input));
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::Revoked { .. })));
    h.need(1, &[Lock::Input]);
    assert_eq!(h.s.state(t(1)), Some(&TaskState::WaitingGame));
    h.submit_as(2, Origin::Trigger, TaskKind::Plain);
    h.step(2, true);
    h.need(2, &[Lock::Input]);
    assert_eq!(h.s.state(t(2)), Some(&TaskState::WaitingGame));
    h.command(3);
    assert!(granted(&h.need(3, &[Lock::Input]), 3));
    h.cmd(SchedCmd::StepEnded { task: t(3) });
    let ev = h.cmd(SchedCmd::GameEnded);
    assert!(granted(&ev, 1), "arrival order again once the game ends");
}

#[test]
fn a_target_that_changed_shows_the_card_again() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(4),
    });
    let ev = h.cmd(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![win(1)],
    });
    assert!(granted(&ev, 1));
    h.cmd(SchedCmd::CardMismatch { task: t(1) });
    assert!(h.s.held_by(t(1)).is_empty());
    assert!(matches!(
        h.s.state(t(1)),
        Some(TaskState::WaitingCard {
            card: CardId(4),
            ..
        })
    ));
    let row = h.s.snapshot().pop().unwrap();
    assert!(!row.may_have_run, "nothing acted on a mismatch");
    let ev = h.cmd(SchedCmd::CardDeclined { task: t(1) });
    assert!(
        ev.iter()
            .any(|e| matches!(e, SchedEvent::State(_, TaskState::Stopped)))
    );
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::Forget(_))));
}

#[test]
fn a_step_times_out_on_running_time_only() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.need(2, &[win(1)]);
    h.at(3000);
    h.need(1, &[win(1)]); // waits for task 2: this time does not count
    h.at(60_000);
    h.cmd(SchedCmd::StepEnded { task: t(2) });
    assert!(h.holds(1, &win(1)));
    h.at(60_000 + 4999);
    assert!(h.s.state(t(1)).is_some());
    h.at(65_000);
    let ev = h.cmd(SchedCmd::Tick);
    assert!(ev.iter().any(|e| matches!(
        e,
        SchedEvent::State(id, TaskState::Failed { why: FailWhy::StepTimedOut }) if *id == t(1)
    )));
    assert!(
        ev.iter()
            .any(|e| matches!(e, SchedEvent::Cancel(id) if *id == t(1)))
    );
    assert_eq!(h.s.holder(&win(1)), None);
}

/// A planner thinks between steps, while its task still counts as running.
#[test]
fn a_steps_time_starts_with_the_step() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::StepEnded { task: t(1) });
    h.at(60_000);
    h.cmd(SchedCmd::StepStarted {
        task: t(1),
        timeout: Duration::from_secs(5),
        side_effect: true,
    });
    h.at(64_999);
    h.cmd(SchedCmd::Tick);
    assert!(matches!(h.s.state(t(1)), Some(TaskState::Running { .. })));
    h.at(65_000);
    let ev = h.cmd(SchedCmd::Tick);
    assert!(ev.iter().any(|e| matches!(
        e,
        SchedEvent::State(
            _,
            TaskState::Failed {
                why: FailWhy::StepTimedOut
            }
        )
    )));
}

#[test]
fn a_loop_task_asks_to_keep_going_after_15_steps() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Loop);
    for _ in 0..LOOP_STEP_LIMIT {
        h.step(1, false);
        h.cmd(SchedCmd::StepEnded { task: t(1) });
    }
    let ev = h.step(1, false);
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))));
    h.need(1, &[win(1)]);
    assert!(h.s.held_by(t(1)).is_empty(), "a parked task gets no lock");
    let ev = h.cmd(SchedCmd::KeepGoing(t(1)));
    assert!(granted(&ev, 1));
}

#[test]
fn a_plain_task_asks_to_keep_going_after_10_minutes_running() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Plain);
    let ev = h.cmd(SchedCmd::Tick);
    assert_eq!(wake(&ev), Some(h.now + TASK_TIME_LIMIT));
    h.at(600_000);
    let ev = h.cmd(SchedCmd::Tick);
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))));
    assert_eq!(wake(&ev), None, "a parked task needs no wakeup");
    h.cmd(SchedCmd::KeepGoing(t(1)));
    assert!(matches!(h.s.state(t(1)), Some(TaskState::Running { .. })));
}

#[test]
fn nothing_waits_on_the_clock_when_idle() {
    let mut h = Harness::new();
    assert_eq!(wake(&h.cmd(SchedCmd::Tick)), None);
    h.command(1);
    h.cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(1),
    });
    assert_eq!(
        wake(&h.cmd(SchedCmd::Tick)),
        None,
        "a card waits on the user"
    );
}

#[test]
fn a_refused_command_changes_nothing() {
    let mut h = Harness::new();
    h.command(1);
    h.need(1, &[win(1)]);
    let before = h.s.snapshot();
    for cmd in [
        SchedCmd::NeedLocks {
            task: t(1),
            locks: vec![Lock::Model],
        },
        SchedCmd::CardMismatch { task: t(1) },
        SchedCmd::StepStarted {
            task: t(1),
            timeout: SECOND,
            side_effect: true,
        },
        SchedCmd::CardConfirmed {
            task: t(1),
            locks: vec![win(2)],
        },
        SchedCmd::KeepGoing(t(1)),
        SchedCmd::Resume(t(1)),
        SchedCmd::TaskDone { task: t(9) },
    ] {
        assert!(h.try_cmd(cmd).is_err());
    }
    assert_eq!(h.s.snapshot(), before);
    assert_eq!(h.s.held_by(t(1)), vec![win(1)]);
}

#[test]
fn restored_tasks_wait_for_the_user_and_resume_where_they_stopped() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::StepEnded { task: t(1) });
    h.step(1, false);
    h.need(1, &[win(1)]); // a step with no side effect may run again
    h.submit_as(2, Origin::Command, TaskKind::Plain);
    let mut s = Scheduler::restore(h.s.snapshot());
    assert_eq!(
        s.state(t(1)),
        Some(&TaskState::Paused {
            why: PauseWhy::Restarted
        })
    );
    let mut out = Vec::new();
    s.handle(SchedCmd::Tick, h.now, &mut out).unwrap();
    assert!(started(&out).is_empty(), "nothing resumes on its own");
    s.handle(SchedCmd::Resume(t(1)), h.now, &mut out).unwrap();
    assert!(out.iter().any(|e| matches!(
        e,
        SchedEvent::Start { task, step: 1, card: None } if *task == t(1)
    )));
    assert!(s.held_by(t(1)).is_empty());
}

#[test]
fn a_background_side_effect_asks_with_no_lock_and_is_marked_before_it_acts() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.need(2, &[Lock::Input, win(1)]);
    let ev = h.need(1, &[]);
    assert!(granted(&ev, 1), "no lock to wait for, even with input held");
    assert!(
        h.s.snapshot()
            .iter()
            .any(|r| r.id == t(1) && r.may_have_run)
    );
}

#[test]
fn model_is_refused_beside_another_lock_even_with_nothing_held() {
    let mut h = Harness::new();
    h.command(1);
    for locks in [vec![Lock::Model, Lock::Input], vec![win(1), Lock::Model]] {
        let refused = h.try_cmd(SchedCmd::NeedLocks { task: t(1), locks });
        assert_eq!(refused.unwrap_err(), SchedError::ModelBesideLock);
    }
    assert!(h.s.held_by(t(1)).is_empty());
    assert_eq!(h.s.waiting().count(), 0);
}

#[test]
fn a_task_restored_at_its_card_is_marked_before_it_acts_on_confirm() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(5),
    });
    let mut s = Scheduler::restore(h.s.snapshot());
    let mut out = Vec::new();
    s.handle(SchedCmd::Resume(t(1)), h.now, &mut out).unwrap();
    assert!(out.iter().any(|e| matches!(
        e,
        SchedEvent::Start { task, step: 0, card: Some(CardId(5)) } if *task == t(1)
    )));
    // The worker opens the step again and shows the saved card.
    let mut run = |cmd| s.handle(cmd, h.now, &mut out).unwrap();
    run(SchedCmd::StepStarted {
        task: t(1),
        timeout: 8 * SECOND,
        side_effect: true,
    });
    run(SchedCmd::CardWait {
        task: t(1),
        card: CardId(5),
    });
    run(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![win(1)],
    });
    let row = s.snapshot().pop().unwrap();
    assert_eq!(row.step, 0);
    assert!(row.may_have_run, "the confirmed step may have acted");
    // Cay crashes again after the grant: the step is never run a second time.
    let mut s = Scheduler::restore(s.snapshot());
    let mut out = Vec::new();
    s.handle(SchedCmd::Resume(t(1)), h.now, &mut out).unwrap();
    assert!(started(&out).is_empty());
}

#[test]
fn locks_and_cards_belong_to_an_open_step() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Plain);
    let need = h.try_cmd(SchedCmd::NeedLocks {
        task: t(1),
        locks: vec![win(1)],
    });
    assert_eq!(need.unwrap_err(), SchedError::WrongState);
    let card = h.try_cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(1),
    });
    assert_eq!(card.unwrap_err(), SchedError::WrongState);
}

#[test]
fn a_parked_task_stays_parked_until_the_user_answers() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Plain);
    h.cmd(SchedCmd::StepStarted {
        task: t(1),
        timeout: 700 * SECOND,
        side_effect: false,
    });
    h.at(600_000);
    let ev = h.cmd(SchedCmd::Tick);
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))));
    // The step that was running when the limit hit ends; the next one starts.
    let ev = h.cmd(SchedCmd::StepEnded { task: t(1) });
    assert!(!ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))));
    let parked = TaskState::Paused {
        why: PauseWhy::Parked,
    };
    assert_eq!(h.s.state(t(1)), Some(&parked));
    let ev = h.step(1, false);
    assert!(
        !ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))),
        "asked once"
    );
    assert!(!granted(&h.need(1, &[win(1)]), 1));
    assert_eq!(h.s.state(t(1)), Some(&parked));
    assert!(granted(&h.cmd(SchedCmd::KeepGoing(t(1))), 1));
}

#[test]
fn proceed_needs_the_question_about_a_failed_dependency() {
    let mut h = Harness::new();
    h.command(1);
    h.cmd(SchedCmd::Submit {
        task: t(2),
        spec: spec_after(1),
    });
    assert_eq!(
        h.try_cmd(SchedCmd::Proceed(t(2))).unwrap_err(),
        SchedError::WrongState,
        "task 1 is still running"
    );
    assert!(started(&h.cmd(SchedCmd::Tick)).is_empty());
}

#[test]
fn a_parked_loop_is_asked_once_however_many_steps_it_opens() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Loop);
    for _ in 0..LOOP_STEP_LIMIT {
        h.step(1, false);
        h.cmd(SchedCmd::StepEnded { task: t(1) });
    }
    let ev = h.step(1, false);
    assert!(ev.iter().any(|e| matches!(e, SchedEvent::AskKeepGoing(_))));
    h.cmd(SchedCmd::StepEnded { task: t(1) });
    let ev = h.step(1, false);
    assert!(ev.is_empty(), "asked once: {ev:?}");
}

#[test]
fn a_mismatch_keeps_the_mark_of_a_grant_before_the_card() {
    let mut h = Harness::new();
    h.command(1);
    h.need(1, &[Lock::Input, win(1)]); // acts before it shows the card, e.g. types the draft
    h.cmd(SchedCmd::CardWait {
        task: t(1),
        card: CardId(6),
    });
    h.cmd(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![win(1)],
    });
    h.cmd(SchedCmd::CardMismatch { task: t(1) });
    let row = h.s.snapshot().pop().unwrap();
    assert!(row.may_have_run, "the grant before the card may have acted");
    let mut s = Scheduler::restore(h.s.snapshot());
    let mut out = Vec::new();
    s.handle(SchedCmd::Resume(t(1)), h.now, &mut out).unwrap();
    assert!(
        started(&out).is_empty(),
        "the step is never run a second time"
    );
}

fn wait_card(h: &mut Harness, n: u32) -> Vec<SchedEvent> {
    h.cmd(SchedCmd::CardWait {
        task: t(n),
        card: CardId(n),
    })
}

#[test]
fn tasks_waiting_on_cards_hold_no_running_slot() {
    let mut h = Harness::new();
    for n in 1..=4 {
        h.command(n);
    }
    assert!(started(&h.submit_as(5, Origin::Command, TaskKind::Plain)).is_empty());
    assert_eq!(started(&wait_card(&mut h, 1)), vec![t(5)]);
    assert_eq!(h.s.running(), MAX_RUNNING);
    for n in 2..=4 {
        wait_card(&mut h, n);
    }
    assert_eq!(h.s.running(), 1);
    for n in 6..=8 {
        assert_eq!(
            started(&h.submit_as(n, Origin::Command, TaskKind::Plain)),
            vec![t(n)]
        );
    }
    assert_eq!(h.s.running(), MAX_RUNNING);
}

#[test]
fn a_confirm_runs_at_once_above_the_cap_and_the_queue_waits_until_below_it() {
    let mut h = Harness::new();
    h.command(1);
    wait_card(&mut h, 1);
    for n in 2..=5 {
        h.command(n);
    }
    assert!(started(&h.submit_as(6, Origin::Command, TaskKind::Plain)).is_empty());
    let ev = h.cmd(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![win(1)],
    });
    assert!(
        granted(&ev, 1),
        "the user's answer does not wait for a slot"
    );
    assert_eq!(h.s.running(), MAX_RUNNING + 1);
    // One ends: back at the cap, so the queue still waits.
    assert!(started(&h.cmd(SchedCmd::TaskDone { task: t(2) })).is_empty());
    assert_eq!(
        started(&h.cmd(SchedCmd::TaskDone { task: t(3) })),
        vec![t(6)]
    );
}

#[test]
fn a_mismatch_gives_the_slot_back() {
    let mut h = Harness::new();
    h.command(1);
    wait_card(&mut h, 1);
    h.cmd(SchedCmd::CardConfirmed {
        task: t(1),
        locks: vec![win(1)],
    });
    assert_eq!(h.s.running(), 1);
    h.cmd(SchedCmd::CardMismatch { task: t(1) });
    assert_eq!(h.s.running(), 0);
}

#[test]
fn a_parked_task_holds_no_running_slot() {
    let mut h = Harness::new();
    h.submit_as(1, Origin::Command, TaskKind::Loop);
    for _ in 0..=LOOP_STEP_LIMIT {
        h.step(1, false);
        h.cmd(SchedCmd::StepEnded { task: t(1) });
    }
    assert_eq!(
        h.s.state(t(1)),
        Some(&TaskState::Paused {
            why: PauseWhy::Parked
        })
    );
    assert_eq!(h.s.running(), 0);
    h.cmd(SchedCmd::KeepGoing(t(1)));
    assert_eq!(h.s.running(), 1);
}

#[test]
fn the_grant_for_a_stepless_request_is_the_model_lock_alone() {
    let grant = Scheduler::new().model_grant();
    assert!(grant.holds(&Lock::Model));
    assert!(!grant.holds(&Lock::Input));
}

#[test]
fn a_step_holding_its_window_takes_input_ahead_of_a_step_waiting_for_that_window() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    assert!(!granted(&h.need(2, &[win(1), Lock::Input]), 2));
    assert!(
        granted(&h.need(1, &[Lock::Input]), 1),
        "the waiting step cannot run until this one lets its window go"
    );
    assert!(h.holds(1, &win(1)) && h.holds(1, &Lock::Input));
}

#[test]
fn a_holder_asking_for_input_still_waits_its_turn_behind_a_step_that_can_run() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    h.command(3);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    assert!(granted(&h.need(3, &[Lock::Input]), 3));
    assert!(!granted(&h.need(2, &[Lock::Input]), 2));
    assert!(!granted(&h.need(1, &[Lock::Input]), 1));
    let ev = h.release(3, &[Lock::Input]);
    assert!(granted(&ev, 2), "the earlier request goes first");
    assert!(!granted(&ev, 1));
    assert!(granted(&h.release(2, &[Lock::Input]), 1));
}

fn took_back(ev: &[SchedEvent], n: u32, lock: &Lock) -> bool {
    ev.iter().any(|e| {
        matches!(e, SchedEvent::Revoked { task, locks } if *task == t(n) && locks.contains(lock))
    })
}

/// The hang the executor's audit found: A holds its window and `input`, C queues for both, A's batch
/// runs out and A asks for `input` again. C must not stand in A's way, or nothing ever moves: A waits
/// behind C by arrival, C waits on A's window, and no timer runs on a lock wait.
#[test]
fn a_batch_that_runs_out_goes_on_ahead_of_a_step_queued_for_its_window() {
    for ask_again in [vec![Lock::Input], vec![win(1), Lock::Input]] {
        let mut h = Harness::new();
        h.command(1);
        h.command(2);
        assert!(granted(&h.need(1, &[win(1), Lock::Input]), 1));
        assert!(!granted(&h.need(2, &[win(1), Lock::Input]), 2));
        let ev = h.at(41).cmd(SchedCmd::Tick);
        assert!(took_back(&ev, 1, &Lock::Input));
        assert!(h.holds(1, &win(1)), "a batch running out takes only input");
        assert!(granted(&h.need(1, &ask_again), 1), "{ask_again:?}");
        assert!(!h.holds(2, &win(1)));
        let ev = h.at(60).release(1, &[win(1), Lock::Input]);
        assert!(granted(&ev, 2), "and the queued step goes next");
    }
}

#[test]
fn a_step_waiting_out_a_game_holds_nothing_a_command_spoken_in_the_game_needs() {
    // Both orders of asking: the spoken command first, and the older step first.
    for spoken_first in [true, false] {
        let mut h = Harness::new();
        h.command(1);
        assert!(granted(&h.need(1, &[win(1)]), 1));
        h.cmd(SchedCmd::GameStarted);
        h.command(2);
        let spoken = if spoken_first {
            assert!(!granted(&h.need(2, &[win(1), Lock::Input]), 2));
            let ev = h.need(1, &[Lock::Input]);
            assert!(took_back(&ev, 1, &win(1)));
            ev
        } else {
            let ev = h.need(1, &[Lock::Input]);
            assert!(took_back(&ev, 1, &win(1)));
            h.need(2, &[win(1), Lock::Input])
        };
        assert!(granted(&spoken, 2), "no wait for the game to end");
        assert_eq!(h.s.state(t(1)), Some(&TaskState::WaitingGame));
        assert!(h.s.held_by(t(1)).is_empty());
        h.release(2, &[win(1), Lock::Input]);
        let ev = h.cmd(SchedCmd::GameEnded);
        assert!(granted(&ev, 1), "everything it gave up comes back at once");
        assert!(h.holds(1, &win(1)) && h.holds(1, &Lock::Input));
    }
}

#[test]
fn a_step_waiting_out_the_users_typing_lets_a_background_step_have_its_window() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    assert!(!granted(&h.need(2, &[win(1)]), 2));
    h.cmd(SchedCmd::UserInput { island: false });
    let ev = h.need(1, &[Lock::Input]);
    assert!(took_back(&ev, 1, &win(1)));
    assert!(granted(&ev, 2));
    assert_eq!(h.s.state(t(1)), Some(&TaskState::WaitingYou));
}

/// Two steps each asking for what the other holds cannot wait on each other: only `input` is waited
/// for while holding anything, so each gives back what it has and asks for all of it at once.
#[test]
fn a_step_that_holds_a_lock_and_asks_for_more_than_input_gives_it_back_first() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    assert!(granted(&h.need(2, &[win(2)]), 2));
    let ev = h.need(1, &[win(2)]);
    assert!(took_back(&ev, 1, &win(1)));
    let ev = h.need(2, &[win(1)]);
    assert!(took_back(&ev, 2, &win(2)));
    assert!(
        granted(&ev, 1),
        "both locks free, so the earlier asker has both"
    );
    assert!(h.holds(1, &win(1)) && h.holds(1, &win(2)));
    assert!(granted(&h.release(1, &[win(1), win(2)]), 2));
}

#[test]
fn a_step_holding_input_that_asks_for_a_window_lets_input_go() {
    let mut h = Harness::new();
    h.command(1);
    h.command(2);
    assert!(granted(&h.need(1, &[win(1)]), 1));
    assert!(granted(&h.need(2, &[Lock::Input]), 2));
    let ev = h.need(2, &[win(1)]);
    assert!(took_back(&ev, 2, &Lock::Input));
    assert_eq!(h.s.holder(&Lock::Input), None);
    assert!(granted(&h.need(1, &[Lock::Input]), 1));
}
