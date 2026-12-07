# ADR-0005: Storage backends, limits and retention

- Status: **Accepted**
- Date: 2026-12-07

## Storage backends

- All blob access goes through the `BlobStore` trait (`put`, `get`, `exists`, `delete`, `health`).
  Sync logic never touches a backend directly.
- The core ships the **local** backend (same on-disk layout as the client's store). Writes go to
  `tmp/`, are `fsync`ed and renamed into place, then the directory is `fsync`ed.
- **S3, WebDAV, Nextcloud and other remotes:** for now, mount them (e.g. `rclone mount`) and point
  `storage.path` at the mount. Native backends can be added behind the trait later. Each must pass
  `storage::contract::run_all`.
- The metadata database always stays on local disk (SQLite over network file systems is unsafe).

## Limits

- `QuotaProvider` is the extension point; the core ships `ConfigQuota` (global values plus
  per-username overrides from the config file). No plans, payments or entitlements.
- Limits: stored bytes, live versions, paired devices. Unset = unlimited (default).
- **Only uploads stop.** `check_upload` is called from blob upload and commit only. Listing,
  download, restore (creates a version but uploads nothing), pin, delete, export keep working.
- Exceeding the device limit does not block pairing (that would block access to existing saves on
  a new device); it pauses uploads until a device is removed.

## Retention

- Policy = `keep_last` (count) **or** `keep_days` (age). A version is kept if it matches either,
  is pinned, is an open conflict, is the head, or is the newest live version. The newest version of
  a unit is never deleted automatically, whatever the policy.
- Order of precedence: unit override → account default → server default (generous: 30 versions /
  365 days).
- Changing a policy: the dashboard shows the preview first ("this will delete N versions, X MB"),
  then applies exactly that plan. All changes are audited.
- Deletion is **soft** first (`deleted_at`), recoverable for `soft_delete_grace_days` (30). The
  periodic cleanup purges afterwards, then garbage-collects blobs no version references. Every
  cleanup is logged and summarised in the audit log.
- Blob GC runs under a lock that uploads also take, so a blob cannot be collected between "stored"
  and "recorded". The CLI `cleanup` refuses to run next to a server.

## Consequences

- Operators can bring any storage that can be mounted as a directory today.
- Defaults are conservative; operators opt into tighter retention or limits.
