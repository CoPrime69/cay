# ADR-0025: Envelope encryption for the store: a DPAPI-wrapped data key in Credential Manager and AES-256-GCM per column

- Status: proposed
- Date: 2026-11-01
- Deciders: CoPrime69
- Spike: none; tested by unit tests on the fakes and the M6 other-user test

## Context

Every `_enc` column is to be encrypted under the user's Windows logon. The design so far calls DPAPI
once per column value, and it is not wired yet. The personal layer adds many more sealed values
(memories, notes, goals, agenda), needs deletes that do not leave readable pages in the WAL or the free
list, needs metadata that does not reveal what rows are about, and should not tie the store to a
Windows-only primitive if a macOS shell or a sync ever comes.

## Options

1. **Envelope: a random data key wrapped by DPAPI, kept in Credential Manager, sealing each value with
   AES-256-GCM** (recommended).
   - **The keys.** A random 256-bit data key per install, wrapped by DPAPI (user scope) and kept outside
     `cay.db`, as the generic credential `Cay/data_key` in Credential Manager. `lookup_key` (the HMAC key)
     moves beside it as `Cay/lookup_key`.
   - **Sealing.** Each value is sealed with AES-256-GCM through BCrypt behind the `Crypto` trait, with a
     random 96-bit nonce. The associated data is table, column and row uid (or `rowid` or key for the
     shipped tables).
   - **Metadata.** Every column that says what a row is about is sealed, and lookups use HMACs under
     `lookup_key`.
   - **Erasure.** "Forget everything" deletes both credentials first.
   - **Cost:** est. 1 agent-week, including the sealed metadata and a Tier A change adding `seal`, `open`
     and `uuid_v7` to the merged `Crypto` trait.
   - **Latency:** one DPAPI unwrap at start, then microseconds per value (est.).
   - **RAM:** none.
   - **Risk:** losing the credential (a profile reset) loses the store, as DPAPI would.
   - **Reversibility:** days (re-seal).
2. **Per-column DPAPI** (the current design).
   - **Cost:** lowest, no trait change.
   - **Latency:** one `CryptUnprotectData` per value, slower for an index of thousands of rows (not
     measured).
   - **RAM:** none.
   - **Risk:** Windows-only; no crypto-erasure, so deleted values may stay readable to the same user in
     old pages until a vacuum; ciphertext can be moved between rows unnoticed.
   - **Reversibility:** easy now.
3. **SQLCipher** (whole-file encryption).
   - **Cost:** a C dependency in `cay.exe`, and a key to manage anyway.
   - **Latency:** page-level overhead on every query (not measured).
   - **RAM:** small.
   - **Risk:** against the no-C++ and lean-dependency rules; a bigger installer.
   - **Reversibility:** weeks.
   - Rejected.

## Decision

Option 1, wired before any `_enc` column is written, so no shipped data is re-encrypted.

- **Nonces.** Random nonces stay far below the 2³² seals per key that random 96-bit nonces allow.
- **Associated data.** It binds each value to its row, so a moved blob fails to open. A shipped row keyed
  by `rowid` is inserted first and sealed in the same transaction, because its `rowid` exists only after
  the insert.
- **When the key is held.** The data key is unwrapped in `cay.exe`'s memory while Active or in game mode.
  In Dormant, a reminder, a trigger re-arm or a resume that needs a sealed value unwraps it for that one
  use and zeroes it after.
- **Forget everything.** It deletes both credentials, which makes every old WAL and free page unreadable
  and old hashes untestable, then deletes the rows and vacuums.
- **Uninstall.** It asks keep or delete. "Keep" leaves `cay.db` and both credentials, so a reinstall
  opens it; "delete" deletes the credentials first, then the files.
- **Single-row deletes** run with `secure_delete` on and a `wal_checkpoint(TRUNCATE)`.
- **Hash lookups** keep the separate `lookup_key` (plan section 10.1).

## Consequences

- **Easier:**
  - fast decryption for the memory index;
  - crypto-erasure;
  - a copied `cay.db` shows only row counts, timestamps, statuses and fixed labels (entity kinds, step
    kinds and side effects, grant modes, memory sources, audit operations), never what a row says;
  - the same store on another OS by wrapping the data key with its key store;
  - an encrypted export or a sync later.
- **Harder:**
  - one more secret to protect;
  - the `Crypto` trait changes (Tier A);
  - the merged plaintext-column test lists the new tables' known columns.
- **Must stay true:**
  - no key or plaintext is logged;
  - the data key never sits in `cay.db`;
  - a value never opens under another row's associated data;
  - the key is zeroed on Dormant and after each Dormant use.
- **Changes:** plan sections 10.1, 17.4 and 23.5.3, 23.5.7; `docs/architecture.md` section 6 when built.

## Open questions

None.
