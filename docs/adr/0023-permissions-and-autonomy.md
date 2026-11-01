# ADR-0023: Read, prepare and execute grants by context; `Prepare` and `AccountWrite` side effects; typed page provenance; bookings are handed back

- Status: proposed
- Date: 2026-11-01
- Deciders: CoPrime69
- Spike: none

## Context

Per-action classes (plan section 8.6) decide what a step needs from you. A personal agent also reads
calendars and mail, runs plans you approved minutes ago, and fires reminders while you are away. Without a
rule for what Cay may read, prepare or do in each of those contexts, either everything asks (unusable) or
an approved plan becomes a blank cheque (unsafe), and injected page text gets a larger target. A plan
also compares typed values read from pages (fares, departures), which the merged `Arg::new` (#7) refuses:
it accepts `Page` provenance for `Text` only.

## Options

1. **Three modes × three contexts, with grants, provenance variants and two new side effects**
   (recommended).
   - **Modes and contexts.** Three modes (read, prepare, execute) × three contexts (foreground, goal,
     background). First-use grants per source are stored in `grants`.
   - **Plan approval.** Approving a plan pre-approves only read steps and prepare steps with no `pii` value;
     consequential steps keep their own cards. Background is model-free.
   - **Provenance.** Three new `ArgProvenance` variants:
     - `PageTyped { site }`: a typed value from a page, never accepted for a consequential argument or a
       recipient;
     - `Asked { card }`: your answer or your choice on a card, the only promotion from `PageTyped`;
     - `Remembered { memory }`: an active `memories` row.

     A taint label goes on any consequential step a plan gains after reading untrusted content.
   - **Side effects.** Two new `SideEffect` values:
     - `Prepare` fills fields of an open page and never submits; it needs a card listing the fields when
       any value is `pii` or comes from a personal or sensitive memory;
     - `AccountWrite` waits for "yes".

     Bookings, payments and logins are always `handoff`.
   - **Cost:** est. 2 agent-weeks (the validator, `decide` and taint 1; grants and side effects 1), plus
     Tier A changes to the merged `SideEffect` and `ArgProvenance`.
   - **Latency:** a grant lookup per step (<1 ms, est.).
   - **RAM:** none.
   - **Risk:** grant prompts feel repetitive, bounded by "only this time" and per-source grants.
   - **Reversibility:** hours to relax a rule.
2. **Plan-level approval**: one "OK" runs the whole plan.
   - **Cost:** lowest, est. 0.5 agent-week.
   - **Latency:** fewer cards.
   - **RAM:** none.
   - **Risk:** a page read in step 4 can steer step 9's send; breaks rule 6.
   - **Reversibility:** hours in code, but trust lost to one bad send is not recoverable.
   - Rejected.
3. **Classes only, no grants; page values as text only.**
   - **Cost:** none.
   - **Latency:** none.
   - **RAM:** none.
   - **Risk:** reading a calendar or mail has no consent moment; nothing states what background may do;
     no typed comparison is possible.
   - **Reversibility:** easy, but the gaps stay.

## Decision

Option 1.

- **No standing execute grants.** There is no standing execute grant for sends, bookings, payments,
  deletes, public actions or account writes, ever.
- **Background.** The background context runs only `trigger_ok` skills and `notify`. Monitoring and
  inbox reading in the background are deferred until they have their own design.
- **`Page`.** Keeps its merged rule: text only, for display.
- **Two manifest flags.** `consequential` marks an argument that must never be invented (a date,
  budget, origin, traveller, recipient, account or amount). `pii` marks a value that identifies you to a
  third party (a name, phone, email, address or ID), which makes a `Prepare` step show its field card.
- **`PageTyped`.** `Arg::new` accepts it for `Int`, `At`, `Dur`, `Enum`, `Flag` and pattern-checked
  `Text`, and refuses it for `Alias` and `Elem`. It may feed a `consequential` argument only in a step
  whose gate is a card (an `AccountWrite`, `Destructive`, `Public` or `ExternalSend` act, a `Prepare` with
  its field card, or a `confirm`). In a step with no card, page values go only into fields stored
  tainted.
- **Promotion.** Confirming the card that showed the values, marked "from <site>", turns them into
  `Asked`.
- **Recipients.** `provenance_ok_for_send` accepts `Remembered`, as it accepts `Memory`, unless the
  row was confirmed from a tainted candidate (`from_untrusted`), and never `PageTyped` or `Asked`.
- **The taint rule.** It follows the "plan before reading untrusted data" idea of CaMeL (Debenedetti et
  al., 2025, arXiv 2503.18813), simplified to a label because the grammar and provenance checks already
  block most injected actions. Cay's planner does read untrusted data and re-plans, so it lacks CaMeL's
  guarantee. What it keeps is the data-flow tracking: values are labelled by origin and checked by
  model-free code before any consequential action.

## Consequences

- **Easier:**
  - a clear answer to "what can Cay do when I am not asking": reminders, and the triggers you set;
  - typed comparisons without letting a page choose.
- **Harder:**
  - `cay-skill-api`'s `SideEffect` gains `Prepare` and `AccountWrite`, and `ArgProvenance` three
    variants (Tier A each, with the tests in plan section 23.14.1);
  - manifests mark `consequential` and `pii` arguments;
  - cards show "added after reading <site>" and the memories a consequential step uses.
- **Must stay true:**
  - recipients come only from your words, aliases or memory;
  - Pay, Buy and booking confirmation are never clicked;
  - grants and classes come from manifests and `grants`, never from a model;
  - a page-derived value never reaches a consequential argument without your card.
- **Changes:** plan sections 2 (rule 6), 8.2, 8.6, 10.5, 15.13 (Settings → Permissions), 23.7.4 and
  23.8.

## Open questions

1. The daily brief: (a) available and off by default (recommended); (b) on by default at 9:00; (c) not in
   v1; (d) Discuss. Plan question 49.
