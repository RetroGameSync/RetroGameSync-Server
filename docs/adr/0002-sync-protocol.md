# ADR-0002: Sync protocol (content-addressed units, compare-and-swap heads)

- Status: **Accepted**
- Date: 2026-12-07

## Context

The client (`RetroGameSave-PCSX2`) splits emulator data into **save units** identified by
`(adapter, card_id, unit_key)`. A unit version is a set of files; its identity is the **unit hash**
(SHA-256 over `path \0 size \0 sha256 \n` lines in byte-wise path order). The client already stores
blobs content-addressed under `objects/sha256/<aa>/<hash>` and never uses mtimes.

The server must: never lose a save, never merge binary data, detect conflicts, keep a backup before
every overwrite, and know nothing emulator-specific.

## Decision

1. **Blobs.** A blob is the exact bytes of one file, named by its SHA-256. Upload with
   `PUT /api/v1/blobs/{sha256}`; the server hashes while streaming into a private staging file and
   rejects the upload if the bytes do not match. Only then is it handed to the storage backend.
   Reads re-verify the hash; a corrupt blob is reported, never served.
2. **Per-account ownership.** Blobs are deduplicated physically, but an account can only reference
   or download blobs **it uploaded itself** (`user_blobs`). Knowing a hash is not enough, so
   deduplication does not reveal other accounts' saves.
3. **Commits.** `POST /api/v1/units/commit` carries the unit id, the manifest and
   `base_version_id` (the head the device last synced). The server recomputes the unit hash, checks
   that every file is an owned blob of the stated size, and then, in one transaction:
   - same content as the head → `unchanged` (safe retry, nothing stored);
   - `base_version_id` is the head (or the unit is new) → new version, head moves (`created`);
   - otherwise → **409 `conflict`** with the current head, or with `on_conflict = keep_both` the
     version is stored next to the head as an **open conflict** (`conflict_stored`); the head does
     not move. Identical retries return the same conflict version.
4. **No overwrite without backup.** A new head is always a new version; the previous head stays in
   history. "Restore" of an old version creates a new head with the old content
   (`restored_from`). Nothing is ever modified in place.
5. **Conflict resolution** is the user's: make the conflict version current (restore), or keep the
   current one (dismiss). Both versions stay in history either way.
6. **Server-side restore is metadata only.** Applying a version to a device (staged, verified,
   swapped as a whole, journaled; never while the emulator runs) is the device agent's job; the
   client already implements it (`rgs-core::restore`).

## Consequences

- Retries are safe at every step: blob uploads are idempotent, commits of identical content are
  no-ops.
- A crash between upload and commit leaves only unreferenced blobs, which the garbage collector
  removes after `orphan_blob_grace_secs`.
- Encrypted saves (client-side encryption, later) fit unchanged: blobs are opaque bytes, and the
  manifest can carry opaque paths. The server never needs the plaintext.
- Changing the canonical unit-hash form would break compatibility with the client; it is pinned by
  `rgs-protocol` tests.
