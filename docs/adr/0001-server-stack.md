# ADR-0001: Server stack (Rust, axum, SQLite, one binary)

- Status: **Accepted**
- Date: 2026-12-07

## Context

The open-core server has to be easy to self-host on a small machine (NAS, Raspberry Pi, VPS) by
people who are not professional operators. It shares wire types with the device agent, which is
written in Rust (client repository `RetroGameSave-PCSX2`, client ADR-0002 already names `axum` for
the server). Safety-critical paths (hashing, atomic writes, migrations) benefit from a strong type
system and explicit error handling.

## Decision

- **Language:** Rust (stable, MSRV 1.89 like the client), Cargo workspace.
- **HTTP:** `axum` 0.8 on `tokio`.
- **Metadata database:** SQLite via `rusqlite` (bundled), WAL, `synchronous=FULL`, foreign keys on,
  schema version in `PRAGMA user_version`. All access goes through one connection on the blocking
  pool (`Db::call`). Enough for family-sized instances.
- **Migrations:** SQL files compiled into the binary, applied in order at startup, each in its own
  transaction with the version bump. A copy of the database (`VACUUM INTO`) is written to
  `backups/` before the first pending migration. A failed migration rolls back and the server
  refuses to start. A newer schema than the binary knows is refused.
- **Dashboard:** static HTML/JS/CSS compiled into the binary (`include_str!`), no build step, no
  external resources, strict CSP. Strings in `web/i18n.js` (English default, German).
- **Shared crate:** `rgs-protocol` holds the wire types and the canonical unit-hash function. It
  reproduces the client's `rgs-core::manifest` byte for byte (pinned by a test).
- **API description:** hand-written OpenAPI 3.1 in `docs/openapi.yaml`.
- **License:** AGPL-3.0-or-later, same as the client. Dependencies must be AGPL-compatible and are
  listed in `docs/dependencies.md`.

## Alternatives considered

- **PostgreSQL by default:** better concurrency, but a second service to run and back up. Kept as a
  later option behind the same SQL (the schema avoids SQLite-only features except `COLLATE NOCASE`
  and `VACUUM INTO`). Needs its own ADR when added.
- **An ORM / query builder (sqlx, diesel):** more dependencies and build-time requirements for a
  small schema. Plain SQL with `rusqlite` keeps the migration files readable by operators.
- **A separate SPA build (React etc.):** adds a JavaScript toolchain to every build. Not needed for
  a handful of views.

## Consequences

- One static binary plus one data directory: simple Docker image and bare-metal install.
- Write throughput is bounded by the single SQLite connection. Fine for the target size; revisit
  with PostgreSQL if larger instances need it.
- The open questions "Final server stack and database" in CLAUDE.md are answered by this ADR.
