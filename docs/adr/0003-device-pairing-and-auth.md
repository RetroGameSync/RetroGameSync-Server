# ADR-0003: Accounts, device pairing and device authentication

- Status: **Accepted**
- Date: 2026-12-07
- Security-relevant: yes (see `docs/security.md`)

## Context

Devices act for a user (sync, and later remote launch). Pairing must not require typing secrets
into a device, must resist guessing, and must be revocable immediately. CLAUDE.md requires: code
shown on the target device and entered in the browser (never the reverse), short-lived single-use
code, rate limiting and lockout, device-bound key pair afterwards, periodic re-confirmation.

## Decision

### Browser accounts
- Passwords hashed with **Argon2id** (`argon2` crate defaults), minimum 10 characters.
- Login creates a random 256-bit session token, stored **hashed** (SHA-256). Cookie
  `rgs_session`: `HttpOnly`, `SameSite=Strict`, `Path=/`, `Secure` by default.
- **CSRF:** every state-changing request with the cookie must send the session's CSRF token in
  `X-CSRF-Token` (constant-time compare). JSON bodies (`Content-Type: application/json`) also force
  a CORS preflight for cross-site requests.
- 5 failed logins lock the account for 15 minutes. Unknown usernames take the same time as wrong
  passwords (dummy hash verification).
- Roles: `admin` (user management, global audit log) and `member`.

### Pairing
1. Device generates an **Ed25519** key pair and calls `POST /pairing/start` with its public key.
2. Server returns a random `pairing_id` (256 bits, used only by the device to poll) and an
   8-character **code** from a 31-symbol alphabet without look-alikes (~39.6 bits), valid for
   10 minutes. Both are stored hashed.
3. The device **shows the code**. The user enters it in the browser (`POST /devices/pair`). The
   claim flips `used_at` atomically: a code works once, even under concurrent claims.
4. Wrong codes count per account; after 5 the account cannot pair for 15 minutes. The unauthenticated
   start endpoint is capped by `max_pending` open pairings.
5. A public key can be registered only once, ever. After revocation the device must create a new
   key pair.

### Device authentication
- `POST /device-auth/challenge` → 256-bit nonce, valid 60 s, single use.
- `POST /device-auth/token` with an Ed25519 signature over
  `"retrogamesync-device-auth-v1\n{device_id}\n{nonce}"` → bearer token (default 1 h), stored hashed.
  The nonce is consumed before the signature is checked.
- Device tokens can sync and use device-side endpoints; they cannot manage devices, users or
  remote launch from the web side.

### Revocation and re-confirmation
- Revoking deletes tokens and challenges, clears launchables, expires pending launch requests and
  sets `revoked_at`. Every request re-checks `revoked_at` and the user's `disabled` flag: lock-out
  is immediate.
- Each device has `confirm_until` (default 90 days, `0` = never). The dashboard shows a notice
  7 days before expiry. After expiry **remote launch pauses; sync and backup keep running**.
- Optional auto-extension on device activity (`auto_extend_on_activity`, off by default) never goes
  beyond `confirmed_at + auto_extend_cap_days` (default 365) and never revives an expired
  confirmation.

## Consequences

- No long-lived secret ever crosses the network after pairing; a stolen access token expires in an
  hour and dies with revocation.
- Notifications are shown in the dashboard only (no e-mail/push infrastructure in the core). The
  1-day reminder is the same notice; an operator-side notification channel is a later addition.
- OIDC/LDAP login can be added later beside password login; it needs its own ADR.
