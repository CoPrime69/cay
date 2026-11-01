# ADR-0021: Structured personal memory: entities, statement memories and outcome notes

- Status: accepted
- Date: 2026-11-01
- Deciders: CoPrime69
- Spike: S25 (retrieval recall and index cost, M1), results under `bench/results/m1/`

## Context

Cay's memory is settings (`facts`), names (`aliases`, `places`) and text-free task records (`episodes`).
That serves a fast command agent, not a personal one: it cannot hold "I prefer morning trains, 3A", know
that Manan is a co-founder, or answer "what did we book last time?". Personal data must stay on the PC,
stay editable, never include transcripts, and resist being written by web pages, emails or a model that
has read them. Plan section 23.5 is the long form.

## Options

1. **Typed statement memories linked to entities, outcome notes from templates, structured then lexical
   retrieval** (recommended). Each memory has a kind, domain, subject entity, a predicate from a fixed
   vocabulary (`skills/predicates.toml`), a value, a source, a status, a taint flag, validity and a
   sensitivity, all but ids, statuses and flags sealed. Outcome notes are written by `[remember]`
   templates over verified, pattern-checked fields. Extraction is one `+|` grammar line, either as the
   route line's alternative or as an `Extract` call after an L0 cue. Cost: est. 6 agent-weeks (schema
   and writer 1.5, extraction 0.5, entities 0.5, notes 0.5, learned preferences 0.5, short-term
   context 0.5, retrieval 1, the "What Cay knows" panel 1); encryption is costed in ADR-0025. Latency:
   retrieval ≤5 ms p95 inside the routing suffix's existing 150 tokens; extraction ≤0.4 s typed at GPU
   priority 3, off every action path (est.). RAM: ≤4 MB index (est.). Risk: over-remembering, bounded
   by the pending rules and the review list. Reversibility: the tables are additive; dropping the
   feature empties them (days).
2. **Keep conversations and search them** (a transcript log with a full-text or vector index). Cost:
   about 2 agent-weeks. Latency: a vector search per request, not estimated. RAM: tens of MB for an
   index (est.). Risk: keeps what Cay promised never to keep; stale and contradictory statements stay;
   quoted page text poisons it. Reversibility: poor, because the data is already kept once shipped.
   Rejected on the privacy rule.
3. **More keys in `facts`.** Cost: under 1 agent-week. Latency and RAM: none. Risk: no subjects,
   conflicts, history or retrieval, so v1 stays a stateless tool. Reversibility: easy.

## Decision

Option 1. Memory holds conclusions, not transcripts:

- **Your words, verbatim.** The only verbatim text kept is the words after an explicit "remember that …";
  every other statement must map to a predicate, or Cay asks.
- **Untrusted text.** Page, email and screen text never creates an active memory, instruction, alias,
  entity or agenda item. A candidate from a model call whose context held such text is tainted and pending
  in every learning mode. A tainted instruction, relationship, recipient, address or account is dropped,
  never offered. Confirming any other tainted candidate makes it active with a `from_untrusted` bit, so
  it is never accepted as a recipient or an account.
- **Learned preferences.** They stay pending until you confirm them, in every mode. The evidence is your
  choices on confirm cards, never `episodes`. Pending rows are never retrieved.
- **Notes with page-derived fields.** An outcome note with a page-derived field (a PNR from an email) is
  stored tainted: shown, never packed into a prompt.
- **Retrieval.** Structured, then lexical with the romanisation-variant lexicon. A ≤30 MB static embedder
  in `cay-stt` (never `cay.exe`) is added for planning calls only if S25's lexical recall@5 is under 0.85
  and the embedder also lifts the Hinglish split.
- **Instructions and encryption.** Standing instructions are written to `memories` from the start.
  Encryption of the new columns is ADR-0025.

## Consequences

- **Easier:**
  - preferences, people and projects reach the router and planner;
  - review, correction and deletion are per row;
  - "why do you know this?" is answerable from `memory_audit`.
- **Harder:**
  - an extraction set, a retrieval set and a predicate vocabulary to maintain;
  - the route grammar grows by the `+|` alternative (S5g measures it);
  - "What Cay knows" grows tabs;
  - `Manifest` gains optional `[remember]`, `[readback]` and `[output]` tables and per-argument
    `personal` flags (Tier A).
- **Must stay true:**
  - no transcript is stored except the words of an explicit "remember that …";
  - no content in logs or `memory_audit`;
  - memory lines on the fast path stay inside the 150-token routing suffix;
  - tainted and pending rows never enter a prompt;
  - `cay.exe` loads no model;
  - migrations 1–2 are unchanged;
  - an entity is deleted only in code, with an audit row per deleted memory.
- **Changes:** plan sections 7.2, 7.6, 8.4, 10.1, 15.11–15.15, 17.5 and 23.5;
  `docs/architecture.md` section 6 when built.

## Open questions

1. Outcome notes: (a) on by default, kept 180 days, each deletable (recommended); (b) ask before saving
   each one; (c) off by default; (d) Discuss. Plan question 47.
