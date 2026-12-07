# Device agent integration guide

How a device agent (e.g. `rgs` from `RetroGameSave-PCSX2`) talks to the server. Wire types are in
the `rgs-protocol` crate; the client can depend on it directly. Full API: `docs/openapi.yaml`.

All endpoints are under `/api/v1`. Errors are `{"code": "...", "message": "..."}` with a stable
`code`. The server must be reached over HTTPS.

## 1. Pairing (once per device)

1. Generate an Ed25519 key pair and store the private key in the device's state directory (never
   upload it).
2. `POST /pairing/start` `{"device_name": "Living room PC", "public_key": "<base64 of 32 bytes>"}`
   → `{"pairing_id", "code": "ABCD-EFGH", "expires_at"}`.
3. **Show `code` on the device** and tell the user to enter it in the dashboard (Devices → Pair).
   Keep `pairing_id` secret.
4. Poll `GET /pairing/{pairing_id}` every 2-3 s until `state` is `completed` (store `device_id`)
   or `expired` (start again with a **new** key pair if the key was ever registered).

## 2. Authentication

1. `POST /device-auth/challenge` `{"device_id"}` → `{"nonce", "expires_at"}` (60 s, single use).
2. Sign `rgs_protocol::device_auth_message(device_id, nonce)`
   (= `"retrogamesync-device-auth-v1\n{device_id}\n{nonce}"`, UTF-8) with the private key.
3. `POST /device-auth/token` `{"device_id", "nonce", "signature": "<base64 of 64 bytes>"}` →
   `{"access_token", "expires_at"}` (1 h). Send `Authorization: Bearer <token>`.
4. On `401`, repeat 1-3. A `401` on the challenge itself means the device was revoked: stop and
   tell the user to pair again.

## 3. Push after a session (Mode A: after the emulator exited)

For every changed unit (local hash ≠ base hash):

1. `POST /blobs/missing` `{"hashes": [<sha256 of every file>]}` → `{"missing": [...]}`.
2. For each missing hash: `PUT /blobs/{sha256}` with the file's exact bytes
   (`Content-Type: application/octet-stream`). Read the bytes from the client's verified snapshot
   store, not from the live emulator folder. `201` stored, `200` already present.
3. `POST /units/commit`:
   ```json
   {
     "unit": {"adapter": "pcsx2", "card_id": "Mcd001.ps2", "unit_key": "BESLES-12345"},
     "kind": "folder_save_dir", "game_hint": "SLES-12345", "display_name": "…",
     "base_version_id": 17,
     "manifest": {"files": [{"rel_path": "…", "size": 123, "sha256": "…"}], "unit_hash": "…"},
     "on_conflict": "reject",
     "note": "after session"
   }
   ```
   - `201 created`: store `version.id` as the unit's new **base**.
   - `200 unchanged`: the server already has this content as head; store `head.id` as base.
   - `409 conflict` (body has `head`): someone else pushed. **Never merge.** Either pull the head
     and run the client's conflict policy, or re-send with `"on_conflict": "keep_both"`: the version
     is kept next to the head as an open conflict (`conflict_stored`), and the user decides in the
     dashboard or the client.
   - `507 upload_limit_reached`: keep the version locally, tell the user; reading still works.
   - `409 missing_blobs`: upload the listed blobs and retry.

All calls are idempotent; retry on network errors.

## 4. Pull before launch

1. `GET /units` → for each unit: `head` (`id`, `unit_hash`), `open_conflicts`.
2. If `head.unit_hash` equals the local hash: nothing to do (store `head.id` as base).
3. If only the remote changed (local hash = base hash, head.id ≠ base): fetch
   `GET /units/{unit_id}/versions/{head.id}` (manifest), download each file with
   `GET /blobs/{sha256}` (or `…/files/{rel_path}`), **verify every SHA-256 and the unit hash**, then
   apply with the client's staged, verified, journaled restore, only while no emulator runs. Take a
   local backup snapshot first.
4. If both changed: conflict. Keep both, never merge.

A user can make an old version current in the dashboard ("restore"). That creates a new head, so
devices simply pull it like any other remote change.

## 5. Remote launch (optional, off by default)

- Only the device can enable it: `PUT /device/settings` `{"remote_launch_enabled": true}` after
  the user switched it on **locally**.
- Publish locally registered games: `PUT /device/launchables`
  `{"entries": [{"entry_id": "…", "display_name": "…"}]}`. The `entry_id` is the client's own key
  for an allowlisted game; never a path or command.
- Poll `GET /device/launch-requests` (e.g. every 5 s while enabled). For each request: look up
  `entry_id` in the **local** allowlist; refuse anything unknown. Run the normal Mode A launch (pull,
  launch, push). Report `POST /device/launch-requests/{id}/result` `{"status": "started" | "failed" | "refused"}`.
- `GET /device` shows `confirmation_expired`; while true, the inbox stays empty.

## 6. Mapping to the client today

| Client (`rgs-core`) | Server |
|---|---|
| `SaveUnit` `(adapter, card_id, unit_key)` | `UnitId` |
| `UnitManifest` (files + unit_hash) | `rgs_protocol::UnitManifest` (same canonical hash) |
| `Store` objects `sha256/<aa>/<hash>` | blobs, same naming |
| unit head / base | `base_version_id` ↔ server `head.id` |
| `UnitKind` (`folder_save_dir`, `raw_image`, …) | `kind` string, stored as is |
| `CrashLeftover` units | push as their own unit (recovery copy); never restore in place |
