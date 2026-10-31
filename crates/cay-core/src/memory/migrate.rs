//! The schema as a forward-only list of migrations. `PRAGMA user_version` holds how many have run.
//! A shipped migration is never edited; a change to the schema is a new entry at the end.

use rusqlite::{Connection, TransactionBehavior};

use super::DbError;

/// Columns ending in `_enc` hold encrypted blobs; every other column holds ids, counts, times,
/// hashes or fixed names, never text the user said, typed or read. Times are Unix milliseconds.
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
