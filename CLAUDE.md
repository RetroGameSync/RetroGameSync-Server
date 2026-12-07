# CLAUDE.md: RetroGameSync Server (Core, self-hosted, no billing)

Guidance for Claude Code (and humans) working on the **open core server** of RetroGameSync. This is the part everyone can run themselves, for free. It contains **no payment, plan or invoicing code** and none will be added here.

> Items marked **[ASSUMPTION]** are not confirmed yet. Check the repo (Cargo workspace, existing crates, `docs/adr`) first, and fix this file when reality differs.

## What this is

RetroGameSync backs up, versions, restores and (later) syncs emulator save games. The first supported emulator is PCSX2. The server lets a user's devices share saves through a web dashboard and an agent on each device, and later adds remote game launch.

- Runs on the user's own machine or server. The operator is responsible for updates and backups of their instance.
- Multiple users can share one instance (family, friends), so user management is part of the core.
- Storage can be local disk, S3-compatible, WebDAV/Nextcloud, or other remotes (e.g. via rclone).
- The server **never** stores or distributes ROMs, BIOS files or game images. Only save data and its metadata.

## Non-negotiable principles

These override convenience, speed and feature requests. If a task conflicts with one, stop and ask.

### 1. Never lose a save
- Restores are **staged, verified (SHA-256), swapped as a whole, and journaled**. After a crash the user has the old or the new version, never a mix.
- **Never merge binary save data.** Conflicts are detected and shown, not resolved silently.
- Always create a backup version **before** overwriting anything.
- The **newest version of a game is never deleted automatically**, whatever the retention settings say.
- Deletions are soft first (recoverable for a grace period). Hard deletion only after that.
- Memory cards and save folders are never touched while the emulator is running.

### 2. No pressure, no lock-in
- Every feature works without any external service or account. Bring-your-own-storage is first-class, not an afterthought.
- Limits (storage, versions, devices) are **operator-configured**, not commercial. They exist to protect the operator's disk, not to sell anything.
- If a limit is reached, only **new uploads** stop. Reading, downloading, restoring and exporting existing saves always keep working.
- Provide full export and a documented, open storage format, so data can be read without this software.
- No ads, no upsell UI, no tracking, no "premium" gating in this codebase.

### 3. Security by default
Remote launch is effectively remote control of a user's PC. Treat it that way.
- **Off by default.** Enabled on the device itself, never only from the web account.
- **Pairing:** a short-lived, single-use code is shown **on the target device** and entered in the browser (never the reverse). Rate-limit failed attempts and lock after a few. After pairing, use a **device-bound key pair**. The code is never reused.
- **Allowlist only:** the agent starts only games registered locally on that device. No free-form commands. Not from the server, not from the web UI, not ever.
- **Outbound-only:** the agent connects to the server. Do not require open ports or router changes on the device.
- **Revocation:** devices can be removed at any time and are locked out immediately.
- **Periodic re-confirmation:** each device must be re-confirmed ("Yes, this device is still active") every N days (default 90, configurable, 0 = never). Remote launch pauses after expiry. **Sync and backup keep running.** Notify 7 days and 1 day before expiry. Auto-extension on activity is allowed but has a hard cap (default 12 months).
- **Audit log:** record which device launched what, and when.
- Never log secrets, tokens, pairing codes or save contents.
- Safe defaults for operators: TLS expected in front of the server, secure session cookies, CSRF protection, password hashing with a modern algorithm, optional OIDC/LDAP later.

### 4. Privacy
- Optional **client-side encryption** of saves. The server (and third-party storage) sees only encrypted blobs. Document loudly that a lost passphrase means lost saves.
- Collect minimal metadata. No telemetry unless explicitly opted in by the operator.

## Architecture (high level)

```
Device agent / CLI (rgs)  ->  Server API  ->  Storage backend(s)
                                  |               |- local disk
                                  |               |- S3-compatible
                                  |               |- WebDAV / rclone remotes
                                  +-> Metadata DB (users, devices, games, versions, policies)
Browser dashboard -> Server API (overview, restore, launch request, settings)
```

- **Storage backends** sit behind one trait/interface. Adding one must not touch sync logic.
- **Emulator adapters** (PCSX2 first) live in their own crates and implement a shared interface: locate installation and paths, list saves per game, detect running instance, detect crash leftovers (e.g. PCSX2 `.binx`), restore safely. The server knows nothing emulator-specific beyond generic metadata.
- The metadata DB is part of the backup story. Objects without metadata are anonymous files.
- Keep an explicit extension point for limits, e.g. a `QuotaProvider` interface. The core ships a simple **config-based** implementation only. Do not build plans, payments or entitlements here.

## Data model (concepts)

- `User` (with roles: admin, member), `Device` (pairing state, public key, confirm-until, last seen), `Game` (emulator, id/serial, display name), `SaveVersion` (hash, size, created-at, pinned, soft-deleted-at), `RetentionPolicy` (global, per-game override), `Limits` (per user or global, from config).
- Retention combines **count and age** (e.g. keep the last 10 and anything younger than 90 days). Pinned versions are exempt. Always show a preview ("this will delete 14 versions, 1.2 GB") before applying a change. Soft-delete grace period before permanent removal. Log cleanups.
- Defaults are generous so new users lose nothing by accident.

## Operating a self-hosted instance

- Provide a **single `docker-compose.yml`** with sane defaults, plus a documented bare-metal path (`docs/operating.md`).
- **Migrations run automatically and safely** on upgrade. Take a metadata backup first, and refuse to start on a failed migration instead of half-applying it.
- Ship a health endpoint, structured logs (no secrets) and clear startup errors.
- Document what the operator is responsible for: updates, TLS, backups of data and metadata DB, disk space. Offer a one-command backup/restore for the metadata DB.
- Recommend a second copy at a different location or provider, and say so in the docs. Third-party storage is the operator's/user's responsibility: show a clear amber notice, require a one-time confirmation when connecting it. Reserve red for destructive actions.

## Conventions

- Rust (Cargo workspace: `rgs-protocol`, `rgs-server`), `axum`, SQLite via `rusqlite` with SQL migrations in `crates/rgs-server/migrations/` (ADR-0001). PostgreSQL is a later option and needs an ADR. The HTTP API is described in `docs/openapi.yaml`; keep it in sync with `api/mod.rs`. Follow the patterns already in the repo and do not introduce a new framework without an ADR in `docs/adr`.
- `rgs-protocol` must stay byte-compatible with the client's unit hash (`RetroGameSave-PCSX2`, `rgs-core::manifest`). Never change the canonical form.
- Never edit a released migration; add a new file and extend `db::MIGRATIONS`.
- Every dependency goes into `docs/dependencies.md` with its license (AGPL-compatible only).
- No `unwrap()`/`expect()` on paths that handle user data. Return typed errors. Make failure states explicit.
- All writes that touch save data are idempotent and journaled where a crash could leave partial state.
- Config via environment/config file with safe defaults. Secrets never in the repo.
- User-facing text: English default, German available. Keep strings in the localization layer.
- Every security-relevant decision gets an ADR and an entry in `docs/security.md`.

## Testing

- Unit tests for retention rules (including the "newest version is never deleted" invariant), limits (only uploads stop) and pairing (expiry, single use, lockout, re-confirmation).
- Crash and fault-injection tests for upload, restore and cleanup: kill mid-operation and assert old-or-new, never a mix.
- Storage backend contract tests that every backend must pass.
- Migration tests: upgrade from every released schema version.
- Never use real user saves in tests. Use generated fixtures only.

## Commands

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## Do / Don't

**Do**
- Prefer the smallest change that keeps the principles above intact.
- Ask before adding dependencies, changing the storage format, or touching pairing/auth.
- Update docs (`docs/adr`, `docs/security.md`, README sections) together with behavior changes.

**Don't**
- Don't add billing, payment providers, invoicing, plans, ads, tracking or upsell UI.
- Don't add any code path that runs arbitrary commands on a device.
- Don't block access to existing saves for any reason other than the user's own permission settings.
- Don't claim guarantees the system doesn't give ("unlosable", "100% safe"). Docs say what we do and what the operator stays responsible for.
- Don't include ROMs, BIOS files or game images in code, tests, fixtures or docs.

## Open questions

- ~~Final server stack and database~~: decided in ADR-0001 (Rust, axum, SQLite).
- Default values for retention (30 versions / 365 days, 30-day grace), limits (none) and device confirmation (90 days, auto-extension off, cap 365 days) are implemented as proposals in `config.rs`; confirm or adjust.
- Which storage backends get the "supported" label first.
