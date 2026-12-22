//! The schema as a forward-only list of migrations. `PRAGMA user_version` holds how many have run.
//! A shipped migration is never edited; a change to the schema is a new entry at the end.

use rusqlite::{Connection, TransactionBehavior};

use super::DbError;

/// Columns ending in `_enc` hold sealed blobs; every other column holds ids, uids, counts, times,
/// flags, hashes or fixed names, never text the user said, typed or read. Times are Unix milliseconds.
pub(crate) const MIGRATIONS: &[&str] = &[
    // 1: the tables.
    "
CREATE TABLE facts     (key TEXT PRIMARY KEY, value_enc BLOB NOT NULL, source TEXT NOT NULL,            -- source: asked | learned | default
                        created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE TABLE aliases   (id INTEGER PRIMARY KEY, kind TEXT NOT NULL,                                     -- kind: whatsapp_chat | instagram_thread | email | phone | steam_account | audio_device | folder | app | notion_page
                        spoken_enc BLOB NOT NULL, spoken_norm_hash BLOB NOT NULL,                      -- HMAC-SHA256 of the normalised spoken form, for exact lookups without decrypting
                        target_enc BLOB NOT NULL, negative INTEGER NOT NULL DEFAULT 0,                 -- negative = \"not this one\"
                        uses INTEGER NOT NULL DEFAULT 0, last_used INTEGER, created INTEGER NOT NULL);
CREATE TABLE places    (app TEXT NOT NULL, account_enc BLOB, account_hash BLOB NOT NULL,                -- account_hash: HMAC like spoken_norm_hash (of \"\" when no account)
                        location_enc BLOB NOT NULL, verified INTEGER NOT NULL,
                        PRIMARY KEY (app, account_hash));
CREATE TABLE episodes  (id INTEGER PRIMARY KEY, started INTEGER NOT NULL, skill TEXT NOT NULL,
                        alias_ids TEXT NOT NULL,                                                       -- JSON array of alias ids, never text
                        outcome TEXT NOT NULL, steps INTEGER NOT NULL, ms_to_action INTEGER, ms_total INTEGER,
                        gates INTEGER NOT NULL, undone INTEGER NOT NULL DEFAULT 0);
CREATE TABLE undo_log  (id INTEGER PRIMARY KEY, task INTEGER NOT NULL, skill TEXT NOT NULL, record_enc BLOB NOT NULL,
                        created INTEGER NOT NULL, expires INTEGER NOT NULL, done INTEGER NOT NULL DEFAULT 0);
CREATE TABLE tasks     (id INTEGER PRIMARY KEY, state TEXT NOT NULL, plan_enc BLOB NOT NULL, step INTEGER NOT NULL,
                        card_enc BLOB, locks TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE TABLE triggers  (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, cond_enc BLOB NOT NULL, action_enc BLOB NOT NULL,
                        restores_state INTEGER NOT NULL, created INTEGER NOT NULL, armed INTEGER NOT NULL DEFAULT 1);
CREATE TABLE latency_log (id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, path TEXT NOT NULL, state TEXT NOT NULL, tier TEXT NOT NULL,
                        backend TEXT NOT NULL, input TEXT NOT NULL,                                     -- input: typed | ptt | session
                        ms_stt INTEGER, ms_l0 INTEGER, ms_route INTEGER, ms_dispatch INTEGER, ms_to_action INTEGER NOT NULL,
                        held INTEGER NOT NULL DEFAULT 0, aborted INTEGER NOT NULL DEFAULT 0, spec_hit INTEGER);
CREATE TABLE state_history (ts INTEGER NOT NULL, from_state TEXT NOT NULL, to_state TEXT NOT NULL, reason TEXT NOT NULL,
                        commit_mb INTEGER, vram_mb INTEGER);
",
    // 2: update state and the lookup indexes.
    "
CREATE TABLE update_state (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE INDEX aliases_lookup ON aliases (kind, spoken_norm_hash);
CREATE INDEX episodes_started ON episodes (started);
CREATE INDEX latency_path_ts ON latency_log (path, ts);
CREATE INDEX undo_expires ON undo_log (expires) WHERE done = 0;
CREATE INDEX triggers_armed ON triggers (armed) WHERE armed = 1;
",
    // 3: personal memory, goals, agenda and grants (ADR-0021, ADR-0022, ADR-0023, ADR-0025).
    "
CREATE TABLE entities (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  kind TEXT NOT NULL,                  -- person | project | org | trip | other
  name_enc BLOB NOT NULL, name_hash BLOB NOT NULL,      -- HMAC under lookup_key, like aliases.spoken_norm_hash
  attrs_enc BLOB,                      -- small JSON: a project's folder and repo, a trip's dates
  created INTEGER NOT NULL, updated INTEGER NOT NULL, last_used INTEGER);
CREATE INDEX entities_lookup ON entities (name_hash);

ALTER TABLE aliases ADD COLUMN entity_id INTEGER REFERENCES entities(id) ON DELETE SET NULL;

CREATE TABLE memories (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  subject_id INTEGER REFERENCES entities(id),          -- NULL = about the user; deleted with its entity in code
  meta_enc BLOB NOT NULL,              -- {kind, domain, predicate, cardinality, sensitivity, valid_from, valid_to}
  text_enc BLOB NOT NULL,              -- the statement, at most 200 chars
  value_enc BLOB,                      -- the typed value when the predicate has one
  source TEXT NOT NULL,                -- told | confirmed | learned | imported
  tainted INTEGER NOT NULL DEFAULT 0,  -- 1 = proposed by a model call that had read untrusted content
  origin_goal INTEGER REFERENCES goals(id) ON DELETE SET NULL, origin_step INTEGER,
  status TEXT NOT NULL,                -- active | pending | superseded | retracted
  supersedes INTEGER REFERENCES memories(id) ON DELETE SET NULL,
  pinned INTEGER NOT NULL DEFAULT 0, uses INTEGER NOT NULL DEFAULT 0, last_used INTEGER,
  created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE INDEX memories_subject ON memories (subject_id, status);

CREATE TABLE outcome_notes (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  episode_id INTEGER REFERENCES episodes(id) ON DELETE SET NULL,
  goal_id INTEGER REFERENCES goals(id) ON DELETE SET NULL,
  text_enc BLOB NOT NULL,              -- at most 280 chars, from a template over verified, pattern-checked fields
  tainted INTEGER NOT NULL DEFAULT 0,  -- 1 = a field came from a page or an email: shown, never put into a prompt
  entity_ids TEXT NOT NULL,            -- JSON array of entity ids, never text
  created INTEGER NOT NULL, expires INTEGER, pinned INTEGER NOT NULL DEFAULT 0);

CREATE TABLE goals (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  title_enc BLOB NOT NULL,
  state TEXT NOT NULL,                 -- a fixed name from the goal state machine
  plan_enc BLOB NOT NULL,              -- the template id and slots, or the free plan; and the success criteria
  plan_version INTEGER NOT NULL,       -- +1 on every re-plan
  tainted INTEGER NOT NULL DEFAULT 0,  -- the planner's context has held untrusted content
  entity_ids TEXT NOT NULL, replans INTEGER NOT NULL DEFAULT 0,
  created INTEGER NOT NULL, updated INTEGER NOT NULL, last_active INTEGER NOT NULL);
CREATE TABLE goal_steps (
  goal_id INTEGER NOT NULL REFERENCES goals(id) ON DELETE CASCADE,
  n INTEGER NOT NULL,                  -- never reused in a goal: a re-plan numbers its steps after the last done step
  plan_version INTEGER NOT NULL,       -- the plan version that wrote this step
  kind TEXT NOT NULL,                  -- ask | read | decide | prepare | confirm | act | handoff | schedule | remember | wait
  state TEXT NOT NULL,                 -- pending | running | done | failed | skipped | uncertain
  task_id INTEGER,                     -- the scheduler task that ran it
  side_effect TEXT,                    -- from the manifest, never from the planner
  result_enc BLOB,                     -- typed result fields with their provenance; a confirm step's choice
  started INTEGER, finished INTEGER,
  PRIMARY KEY (goal_id, n));

CREATE TABLE agenda (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  meta_enc BLOB NOT NULL,              -- {kind, due_local, remind_local, tz, recur}: wall times with a time-zone id; recur is an RRULE subset
  title_enc BLOB NOT NULL, notes_enc BLOB,
  tainted INTEGER NOT NULL DEFAULT 0,  -- 1 = a field came from a page or an email
  entity_id INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  goal_id INTEGER REFERENCES goals(id) ON DELETE SET NULL,
  status TEXT NOT NULL,                -- open | snoozed | done | dropped
  source TEXT NOT NULL,                -- told | confirmed | goal
  trigger_id INTEGER REFERENCES triggers(id) ON DELETE SET NULL,   -- the one armed reminder
  created INTEGER NOT NULL, updated INTEGER NOT NULL, done_at INTEGER);
CREATE INDEX agenda_status ON agenda (status);
CREATE TABLE agenda_deps (
  item INTEGER NOT NULL REFERENCES agenda(id) ON DELETE CASCADE,
  needs INTEGER NOT NULL REFERENCES agenda(id) ON DELETE CASCADE,
  PRIMARY KEY (item, needs));

CREATE TABLE grants (
  id INTEGER PRIMARY KEY, uid BLOB NOT NULL UNIQUE,
  scope_hash BLOB NOT NULL,            -- HMAC under lookup_key of source:<id>, site:<origin> or folder:<path>
  scope_enc BLOB NOT NULL,             -- the same scope, for the permissions page
  mode TEXT NOT NULL,                  -- read | prepare | execute (execute only for local, undoable skills)
  context TEXT NOT NULL,               -- foreground | goal | background
  expires INTEGER, created INTEGER NOT NULL);
CREATE UNIQUE INDEX grants_key ON grants (scope_hash, mode, context);

CREATE TABLE memory_audit (
  id INTEGER PRIMARY KEY, ts INTEGER NOT NULL,
  tbl TEXT NOT NULL, row_uid BLOB NOT NULL,              -- every audited table has a uid
  op TEXT NOT NULL,                    -- create | update | supersede | confirm | retract | delete | grant | revoke
  source TEXT NOT NULL,                -- you | cay | import
  goal INTEGER);                       -- no content, ever; uses are counted in memories.uses, not audited
",
    // 4: ways that worked before (ADR-0029).
    "
CREATE TABLE ways (id INTEGER PRIMARY KEY, record_enc BLOB NOT NULL,   -- JSON: the goal's words and how it was reached
                   used INTEGER NOT NULL);
",
];

/// The schema version this build writes.
pub(crate) const LATEST: u32 = MIGRATIONS.len() as u32;

/// Runs the missing migrations in one write transaction and bumps `user_version` with them, so a
/// failure leaves the file as it was. Refuses a file from a newer build. The version is written
/// even when nothing ran, so a file that cannot be written is found here, at open.
pub(crate) fn migrate(conn: &mut Connection) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if found > LATEST {
        return Err(DbError::NewerSchema {
            found,
            supported: LATEST,
        });
    }
    for sql in &MIGRATIONS[found as usize..] {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", LATEST)?;
    tx.commit()?;
    Ok(())
}
