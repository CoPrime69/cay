# ADR-0022: Durable goals over the existing scheduler, and a model-free agenda with reminders

- Status: accepted
- Date: 2026-11-01
- Deciders: CoPrime69
- Spike: none; the goal runner is tested on the fakes, reminders by T20, resume by T21

## Context

A Cay task lives for one command. A personal agent must carry work across commands, days and restarts
("research trains today, book tomorrow, remind me to pack"), and must keep your own commitments (bills,
deadlines, recurring reminders). The scheduler, its locks and its invariants are being built now and must
not be duplicated or weakened.

## Options

1. **A goal runner in `cay-core::goals`, plus an agenda whose reminders are model-free timer triggers**
   (recommended).
   - **What it runs.** The runner stores a validated plan of typed steps (`ask`, `read`, `decide`,
     `prepare`, `confirm`, `act`, `handoff`, `schedule`, `remember`, `wait`). The plan comes from a goal
     template (`skills/goals/*.toml`, the goal-level twin of composite skills, named by the route line
     with its slots and expanded model-free) or from a free plan (ADR-0024).
   - **How.** It checkpoints each step and submits every step to the existing scheduler as an ordinary
     task. Agenda reminders fire as timer triggers that run a new `trigger_ok` skill, `notify`.
   - **Cost:** est. 4 agent-weeks: runner and state machine 1.5, templates and the expander 1, agenda 1.5.
   - **Latency:** none on the fast path; a template goal's plan card comes at the route call's time.
   - **RAM:** negligible; one timer per open reminder, no polling.
   - **Risk:** resume after a crash, handled by the `uncertain` step state.
   - **Reversibility:** additive (days).
2. **An agent framework with its own task graph and executor** (LangGraph-style).
   - **Cost:** a second executor in Python or a new runtime, est. 3+ agent-weeks plus its integration.
   - **Latency:** an extra process hop per step (not estimated).
   - **RAM:** a Python runtime, 50–100 MB (est.).
   - **Risk:** two places enforce safety; against "extend before adding" and the no-Python-at-runtime
     rule.
   - **Reversibility:** weeks, once skills depend on it.
   - Rejected.
3. **Long-lived scheduler tasks** (raise the 10-minute soft limit, persist more).
   - **Cost:** est. 1.5 agent-weeks.
   - **Latency:** none.
   - **RAM:** none.
   - **Risk:** a task holds cards and lock state for days; there is no notion of steps that wait for you
     or a time; crash recovery, the scheduler's hardest path, gets harder.
   - **Reversibility:** hard once tasks carry goal state.

## Decision

Option 1. The executor stays the one place that enforces classes, cards, provenance and verification;
goals only sequence tasks.

- **The state machine.** Plan section 23.6.2 lists it in full, as a pure `transition` function tested
  row by row. It adds `unverified`, for steps that are done but have a success criterion unchecked, and a
  `ready` flag on `waiting`.
- **Timed waits.** A goal whose `wait` ends on a time or an event only becomes `ready`: Cay notifies, and
  the next step runs on your tap, in the foreground context. A goal never moves on by itself.
- **Crashes.** A step with side effects that was running at a crash becomes `uncertain`. It is verified by
  the skill's read-back where one exists, and otherwise asked about. It is never re-run (scheduler
  invariant 8).
- **Reminders.** They arm only their next occurrence, at most 30 days ahead (a timer-queue due time tops
  out near 49.7 days), and re-arm when they fire early. They run with no model and are grouped after
  sleep or shutdown.
- **Time.** Reminders store wall time and the time-zone id, sealed, so "09:00 on the 5th" survives a zone
  change. Every timer is re-armed on a time change.
- **Bookings, logins and payments** are `handoff` steps.

## Consequences

- **Easier:**
  - "continue the Pune trip";
  - follow-through steps (calendar, reminders, outcome notes) are plan steps like any other.
- **Harder:**
  - state-machine and crash tests at every step boundary;
  - RRULE next-occurrence code with property tests;
  - re-plans that keep step numbers stable (`plan_version`).
- **Must stay true:**
  - background context is model-free and runs `trigger_ok` skills only;
  - nothing resumes after a restart without you;
  - a goal step's class comes from its manifest.
- **Changes:**
  - plan sections 3.10, 8.5, 15.12, 15.13 and 23.6;
  - later, `Task` gains an optional goal link and `TaskProvenance` an origin (foreground, goal,
    background), both additive.

## Open questions

None.
