# RetroGameSync Server

The self-hosted, open-core server of **RetroGameSync**: back up, version and sync emulator save
games (PCSX2 first) between your devices, with a web dashboard. Free to run yourself. No billing,
no ads, no tracking, no external services required.

The device agent and desktop app live in
[RetroGameSave-PCSX2](https://github.com/RetroGameSync/RetroGameSave-PCSX2).

> The server stores **save data and its metadata only**. It never stores or distributes ROMs, BIOS
> files or game images.

## What it does

- **Versioned saves.** Every push is a new version; the previous one stays. Restore any version
  from the dashboard. Content-addressed storage, SHA-256 verified on upload and on every read.
- **Conflict-safe sync.** Heads move only by compare-and-swap. If two devices changed the same save,
  both versions are kept and you decide. Binary data is never merged.
- **Retention you control.** Keep the newest N versions and everything younger than D days. Pinned
  versions and the newest version are never deleted automatically. Preview before applying.
  Deletions are soft for 30 days.
- **Multi-user.** Family and friends on one instance; admin and member roles.
- **Devices.** Pair with a short code shown on the device. Ed25519 key per device, revocable
  instantly, re-confirmation every 90 days (configurable).
- **Remote launch (optional).** Off by default, enabled only at the device, only games the device
  registered itself, every step audited.
- **Your data stays readable.** Full export in an open, documented format; plain files and SQLite
  on disk.
- **Operator-friendly.** One binary or one Docker container, automatic migrations with a backup
  first, health endpoint, structured logs, one-command metadata backup and restore.

## Quick start

```bash
RGS_INITIAL_ADMIN_USER=admin RGS_INITIAL_ADMIN_PASSWORD='choose-a-long-password' docker compose up -d --build
```

Put a TLS reverse proxy in front of `127.0.0.1:8080` and open it in the browser. For a local test
without TLS:

```bash
RGS_COOKIE_SECURE=false RGS_INITIAL_ADMIN_USER=admin RGS_INITIAL_ADMIN_PASSWORD='choose-a-long-password' cargo run -p rgs-server
```

Then open <http://127.0.0.1:8080>.

## Documentation

| Document | Content |
|---|---|
| [docs/operating.md](docs/operating.md) | Install, TLS, upgrades, backups, storage, limits |
| [docs/client-integration.md](docs/client-integration.md) | How a device agent pairs, pushes and pulls |
| [docs/openapi.yaml](docs/openapi.yaml) | HTTP API |
| [docs/storage-format.md](docs/storage-format.md) | Data directory and export format |
| [docs/security.md](docs/security.md) | Security model and operator responsibilities |
| [docs/adr/](docs/adr/) | Architecture decisions |
| [docs/dependencies.md](docs/dependencies.md) | Dependencies and licenses |

## What you are responsible for as operator

TLS, updates, backups of the data directory (database **and** blobs), disk space, and any
third-party storage you connect. Keep a second copy of your data at a different place.

## Development

```bash
cargo fmt --all
```

```bash
cargo clippy --workspace --all-targets -- -D warnings
```

```bash
cargo test --workspace
```

Layout: `crates/rgs-protocol` (wire types shared with the client), `crates/rgs-server` (server,
migrations, embedded dashboard in `web/`). Principles and rules for contributors: [CLAUDE.md](CLAUDE.md).

## License

AGPL-3.0-or-later. If you run a modified version as a network service, you must offer its source
to its users.
