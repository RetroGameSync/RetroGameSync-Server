# ADR-0004: Remote launch

- Status: **Accepted** (server side). The device agent part is implemented in the client.
- Date: 2026-12-07
- Security-relevant: yes (see `docs/security.md`)

## Context

Starting a game on a PC from the browser is effectively remote control of that PC. CLAUDE.md:
off by default, enabled on the device only, allowlist only, outbound-only, revocable, paused after
the device confirmation expires, audited. No code path may run arbitrary commands.

## Decision

- `devices.remote_launch_enabled` defaults to **off**. Only a **device token** can turn it on
  (`PUT /device/settings`). The web can only turn it **off**.
- The device publishes the games it has registered **locally** as `{entry_id, display_name}`
  (`PUT /device/launchables`, max 500). The server stores and shows them; it has no field for a
  command, path or argument anywhere.
- A launch request (`POST /devices/{id}/launch`) is accepted only if: the device belongs to the
  user and is not revoked, remote launch is on, the confirmation has not expired, `entry_id` is in
  the device's published list, and no other request for that device is pending.
- The device **polls** `GET /device/launch-requests` (outbound only, no open ports). The server
  returns nothing while remote launch is off or the confirmation has expired. Requests expire after
  `request_ttl_secs` (default 120 s) and are delivered once.
- The device must check `entry_id` against its **own local allowlist again** and refuse anything
  unknown, then report `started`, `failed` or `refused`.
- Every step is written to the audit log: allowlist updates, enable/disable, requested, delivered,
  started/failed/refused.

## Consequences

- A compromised server or web session can at most ask a device to start a game the device owner
  registered on that device, while the owner has remote launch switched on at the device.
- Polling adds latency (a few seconds with a short poll interval). A push channel (WebSocket/SSE,
  still outbound from the device) can replace it later without changing the trust model.
