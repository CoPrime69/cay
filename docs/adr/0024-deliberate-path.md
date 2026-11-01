# ADR-0024: Goals are planned on the router: templates from the route line, free plans on the same child

- Status: accepted
- Date: 2026-11-01
- Deciders: CoPrime69
- Spike: S24 (planning quality and time, options A and B′, M2), results under `bench/results/m2/`

## Context

The router returns one grammar line in under a second; it does not plan goals that need research,
comparison, questions and follow-through. The maintainer allows about 2 s for reasoning and more RAM where it
materially helps, while the <1 s bar for commands stays. On the baseline laptop the router (1.65 GB) and
Srota (1.77–1.81 GB) share 6 GB of VRAM. Free VRAM is 5.2–5.6 GB in Optimus mode and 4.3–5.2 GB in MUX
mode, with a 0.5 GB margin kept (plan section 3.7). Plan section 23.9.2 has the arithmetic.

## Options

1. **The router plans** (recommended).
   - **Template goals.** The route grammar gains `>|<template>|<slots>`, so a goal that one of four
     templates covers is named, with its slots, by the normal route call, and a model-free expander
     builds its plan.
   - **Free goals.** Other goals get `>|*|<span>` and one `Plan` call on the same child and cached prefix.
     The prefix gains ~0.4k tokens of plan rules; one merged LoRA is trained on routing, memory extraction
     and planning; free plans run under a plan grammar with no free text.
   - **Cost:** est. 2 agent-weeks: the `>|` line, plan grammar and LoRA. Templates are costed in
     ADR-0022, the validator in ADR-0023.
   - **Latency:**
     - a template goal's plan card ≈0.4 s typed, ≈0.8 s by push-to-talk;
     - a free plan's card ≈2.4 s typical and ≈3.4 s p95 typed, +0.4–0.5 s by voice (est.).
   - **RAM and VRAM:** none extra (the KV cache is allocated for the whole `-c` at load).
   - **Risk:** free-plan quality on a 1.7B; templates and the validator bound it.
   - **Reversibility:** easy.
2. **Qwen3-4B-Instruct-2507 Q4_K_M swapped in for the router, Srota left on the GPU.**
   - **Cost:** est. 1.5 agent-weeks more and a 2.5 GB download.
   - **Latency:** ≈3.3–3.4 s a plan plus a 1.5–3 s swap each way.
   - **VRAM:** 3.4–3.75 GB, so 5.7–6.1 GB beside Srota with the margin, against 5.2–5.6 GB free. With S1's
     `--no-warmup` lever (≈−0.4 GB on Srota) it fits only at the best Optimus case and never in MUX mode.
   - **Risk:** it does not fit the baseline laptop.
   - **Reversibility:** days.
   - Rejected for v1.
3. **B′: the same 4B on the GPU, with Srota moved to a CPU `llama-server` while a free plan runs.**
   - **Cost:** as option 2, plus the move.
   - **Latency:** ≈5–6.5 s to the plan card. During it, voice runs at the CPU Srota speed (final text
     0.9–1.3 s) and model commands wait for the swap back.
   - **RAM:** ≈2.0–2.9 GB (est.), at or over the 2 GB cap.
   - **VRAM:** 3.9–4.25 GB with the margin, which fits.
   - **Risk:** the RAM cap and the slower voice while planning.
   - **Reversibility:** days.
   - Measured by S24 against option 1, not adopted without questions 45 and 46.
4. **Qwen3.5-4B (Apache-2.0).**
   - **Cost and fit:** as options 2 and 3 (sizes unverified).
   - **Latency:** its hybrid attention restores a context checkpoint per call (`--ctx-checkpoints`, plan
     section 7.2) rather than reusing the prefix's KV directly; the restore cost is not measured.
   - **Risk:** as options 2 and 3.
   - **Reversibility:** days.
5. **An 8B model on the CPU with 32 GB of RAM.**
   - **Cost:** as option 2.
   - **Latency:** ≈4.8 tok/s, ≈31 s a plan (est.).
   - **RAM:** 5–6 GB (est.).
   - **Risk:** too slow to use.
   - **Reversibility:** days.
   - Rejected.
6. **A cloud planner.**
   - **Cost:** an API client and a key flow.
   - **Latency:** network-bound, not estimated.
   - **RAM:** none.
   - **Risk:** against question 18 (no cloud model in v1).
   - **Reversibility:** days.
   - Rejected.

## Decision

Option 1.

- **The child and its prefix.** Planning shares the router child, so no planning call evicts the routing
  prefix. A planning suffix is capped at 1,600 tokens and its output at 320, which fits `-c 6144`
  (`-c 8192` is the fallback).
- **Priority.** A `Plan` call is `CallKind::Plan` at GPU priority 3. Every priority-1 request (final
  transcript, route, the newest draft) and every running task's priority-2 step aborts it, and it resumes
  by re-reading its suffix and its validated lines. So a command spoken during planning, and the next
  step of any other task, keep their figures; the plan card comes later when the queue is busy.
- **Line markers.** Goal and memory lines start with `>` and `+`, outside the 62-symbol skill alphabet
  (`M` is a shipped skill's id); `Manifest::validate` reserves both. Skills only plans call take ids from
  a separate plan-only namespace.
- **Free plans.** They are lines with no free text, and a model-free validator rejects unknown skills,
  values without provenance, a step kind that does not match its manifest's side effect, and any `act`
  step on a login, payment or booking.
- **S24 gates it:**
  - template choice and slots ≥0.95;
  - free-plan validity ≥0.85 after one repair;
  - correct asks ≥0.95;
  - routing within 1 point of S5;
  - a free-plan card ≤3.4 s p95 typed.
- **If A misses.** If A's free plans miss and the 4B (B′) meets the bar, the maintainer chooses between B′ and
  templates only (question 45). The cap rises only in that state, and only on his answer (question 46).
- **The cap.** The 2 GB cap's value stays in every state. The cap check holds it per state, so a
  free-planning state or a strong-GPU tier after v1 (options 2 or 4 on ≥8 GB of VRAM) can carry its own
  budget. 32 GB of RAM is not needed.

## Consequences

- **Easier:**
  - common goals at command speed;
  - no new model, download, swap or state in the recommended path;
  - template goals work on every tier, including the 0.6B.
- **Harder:**
  - the route grammar grows by `>|` with template slots (S5g measures it), and `n_predict` rises to 24;
  - one LoRA serves three tasks, so its training data and CI's training row must keep routing accuracy;
  - the prefix grows by ~0.4k tokens and its slot file is rebuilt;
  - `CallKind` gains `Plan` and `Extract`.
- **Must stay true:**
  - one GPU request at a time;
  - `cay.exe` loads no model;
  - every acting step keeps the <1 s bar;
  - plans never contain free text;
  - a newer command always pre-empts a plan.
- **Changes:** plan sections 2 (rules 1 and 8), 3.6, 3.8, 7.6, 8.4, 13.1, 18 and 23.7, 23.9, 23.10.

## Open questions

1. The planner: (a) the router plans with templates in v1, a bigger planner after v1 (recommended);
   (b) B′ for free plans if S24 shows the 4B clearly better; (c) templates only; (d) Discuss. Plan
   question 45.
2. The cap: (a) 2 GB per state (recommended); (b) up to 3 GB only while a free plan runs on the 4B,
   with 1(b); (c) Discuss. Plan question 46.
