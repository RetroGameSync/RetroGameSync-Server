# Security

What the server does, what it does not do, and what the operator stays responsible for.
Every security-relevant decision has an ADR; this page is the index.

## Report a vulnerability

Please report privately via GitHub security advisories of this repository. Do not open a public
issue for an unfixed vulnerability.

## Decisions

| Topic | Decision | ADR |
|---|---|---|
| Password storage | Argon2id, min. 10 characters, lockout after 5 failures for 15 min | 0003 |
| Browser sessions | random 256-bit token, stored hashed; cookie `HttpOnly`, `SameSite=Strict`, `Secure` by default; 7-day TTL | 0003 |
| CSRF | per-session token in `X-CSRF-Token` for every state-changing cookie request; JSON-only bodies | 0003 |
| Device pairing | code shown on the device, entered in the browser; 10 min, single use, hashed; per-account lockout after 5 wrong codes | 0003 |
| Device auth | Ed25519 key pair per device; nonce challenge (60 s, single use) → 1 h bearer token, stored hashed | 0003 |
| Revocation | immediate: every request re-checks `revoked_at` and `disabled` | 0003 |
| Re-confirmation | every 90 days (configurable, 0 = never); remote launch pauses, sync continues; auto-extension capped at 12 months | 0003 |
| Remote launch | off by default, enabled only by the device, allowlist entry ids only, no command field, polled outbound, audited | 0004 |
| Blob integrity | SHA-256 verified on upload and on every read; corrupt data is never served | 0002 |
| Cross-account isolation | blobs deduplicated physically, but an account can only use blobs it uploaded | 0002 |
| Limits | only uploads stop; reading, restore and export always work | 0005 |
| Retention | newest version never deleted automatically; soft delete with grace period | 0005 |

## Logging

- Request logs contain method, **route template** (not the concrete path, which may contain a
  pairing id), status and duration.
- The audit log records actions (login, pairing, device changes, launch steps, restores, deletions,
  retention runs) with user and device ids. It never contains passwords, tokens, pairing codes or
  save contents. A test checks this for tokens and passwords.
- Internal errors are logged server-side; clients get a generic message and a stable `code`.

## HTTP hardening

- `Content-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; ...;
  frame-ancestors 'none'`. The dashboard uses no inline scripts or styles and builds the DOM with
  `textContent` only.
- `X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`,
  `Cache-Control: no-store`.
- JSON bodies are limited to 4 MiB; blob uploads to `storage.max_blob_bytes` (default 64 MiB),
  enforced while streaming.

## Not provided (yet)

- **TLS.** The server speaks plain HTTP. Run it behind a TLS-terminating reverse proxy. Keep
  `cookie_secure = true`; without TLS browsers will not send the session cookie.
- **Client-side encryption.** Planned in the device agent. The server is ready for it (blobs are
  opaque), but today the server and its storage can read uploaded saves. A lost passphrase will
  mean lost saves once encryption exists; the docs and UI must say so loudly.
- **OIDC/LDAP**, e-mail/push notifications, IP-based rate limiting (use the reverse proxy).
- **Telemetry:** none. The server makes no outbound connections.

## Operator responsibilities

TLS, updates, backups of `data/` (metadata database **and** blobs), disk space, and the security of
any third-party storage behind `storage.path`. See `docs/operating.md`.
