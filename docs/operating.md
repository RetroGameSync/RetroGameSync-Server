# Operating a RetroGameSync server

You run this server for yourself, your family or friends. You are responsible for: **TLS, updates,
backups of the data directory, disk space**, and the security of any third-party storage you
connect. RetroGameSync reduces the risk of losing saves; it cannot guarantee it. Keep a second copy
of your data at a different place or provider.

## Docker Compose

```bash
git clone https://github.com/RetroGameSync/RetroGameSync-Server.git
```

```bash
cd RetroGameSync-Server
```

```bash
RGS_INITIAL_ADMIN_USER=admin RGS_INITIAL_ADMIN_PASSWORD='choose-a-long-password' docker compose up -d --build
```

The first admin is created only if no user exists. Remove the variables afterwards. The server
listens on `127.0.0.1:8080`; put a reverse proxy with TLS in front, for example Caddy:

```
saves.example.org {
    reverse_proxy 127.0.0.1:8080
}
```

## Bare metal

```bash
cargo build --release -p rgs-server
```

```bash
./target/release/rgs-server --config /etc/rgs/config.toml serve
```

Run it as an unprivileged user (e.g. a systemd service with `User=rgs`). All settings are in
`config.example.toml`. Environment overrides: `RGS_CONFIG`, `RGS_BIND`, `RGS_DATA_DIR`,
`RGS_COOKIE_SECURE`, `RGS_LOG_FORMAT=json`, `RUST_LOG`.

For a quick local test without TLS: `RGS_COOKIE_SECURE=false rgs-server serve` and open
`http://127.0.0.1:8080`. Never run like that on a network.

## Users

```bash
RGS_PASSWORD='a-long-password' rgs-server user-add alice
```

Add `--admin` for an administrator. Admins can also create and disable users in the dashboard.

## Health and logs

- `GET /healthz` returns `200 {"status":"ok", ...}` or `503` with the failing part.
- `rgs-server healthcheck` probes it (used by the Docker `HEALTHCHECK`).
- Logs go to stdout; `RGS_LOG_FORMAT=json` for structured logs. They contain no passwords, tokens,
  pairing codes or save contents.

## Upgrades and migrations

Stop the server, replace the binary or image, start again. Pending migrations run automatically;
before the first one, a copy of the database is written to `data/backups/`. If a migration fails,
nothing is half-applied and the server refuses to start; your previous binary still works with the
untouched database. A database from a newer release is refused, never downgraded.

## Backups

Back up **both** parts:

1. **Metadata database:** `rgs-server backup-db /backups/metadata-$(date +%F).sqlite` (safe while
   the server runs).
2. **Blobs:** the directory `data/blobs/` (or your `storage.path`). Blobs are immutable, so
   incremental tools (restic, borg, rsync) work well.

Take the database backup **before** the blob backup: then every blob the database refers to is in
the blob backup.

Restore:

```bash
rgs-server restore-db /backups/metadata-2026-12-01.sqlite
```

```bash
rgs-server verify
```

`restore-db` requires the server to be stopped, checks the file's integrity and schema version, and
keeps a copy of the current database in `data/backups/`. `verify` re-hashes every blob and lists
missing or corrupt ones.

Users can download a full export of their own saves at any time (dashboard → Settings → Export),
also when limits are reached. Format: `docs/storage-format.md`.

## Storage

- Default: local disk under `data/blobs/`.
- S3-compatible, WebDAV, Nextcloud or other remotes: mount them, for example with
  `rclone mount --vfs-cache-mode writes remote:retrogamesync /mnt/rgs-blobs`, and set
  `storage.path = "/mnt/rgs-blobs"`. Keep `metadata.sqlite` on local disk.
- **Third-party storage is your responsibility** (availability, retention, encryption, cost). Test a
  restore from it before relying on it, and keep a second copy elsewhere.

## Limits and retention

- Limits (`[limits]`) protect your disk. When one is reached, only new uploads stop; users can
  still download, restore and export.
- Retention defaults keep the last 30 versions and everything younger than a year per save. Users
  can change their own policy (with a preview). Deleted versions are recoverable for 30 days.
  Cleanup runs every hour (`retention.cleanup_interval_secs`), or once with `rgs-server cleanup`
  while the server is stopped.
