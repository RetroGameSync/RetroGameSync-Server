# Storage format

The data of a RetroGameSync server can be read without RetroGameSync. This page documents both
the server's data directory and the export archive.

## Data directory

```
data/
├── metadata.sqlite        SQLite database (WAL mode; also -wal/-shm files while running)
├── blobs/                 default blob store (storage.path)
│   ├── objects/sha256/<aa>/<sha256>   one file per distinct content, exact bytes
│   └── tmp/               writes in progress, never read
├── backups/               automatic copies of metadata.sqlite before migrations and restores
├── tmp/                   upload staging and exports in progress, cleared at startup
└── server.lock            held by the running server
```

- A blob's name is the lower-case hex SHA-256 of its content. Check with `sha256sum`.
- The same layout is used by the client's local snapshot store.

## Metadata (schema v1)

See `crates/rgs-server/migrations/0001_init.sql` for the authoritative definition. The tables that
matter for reading saves:

| Table | Meaning |
|---|---|
| `users` | accounts |
| `units` | one row per save unit: `user_id`, `adapter`, `card_id`, `unit_key`, `kind`, `game_hint`, `display_name`, `head_version_id` |
| `versions` | one row per version of a unit: `seq` (1, 2, …), `unit_hash`, `size`, `created_at` (Unix seconds), `pinned`, `deleted_at` (soft-deleted), `conflict_of`, `restored_from` |
| `version_files` | files of a version: `rel_path` (`/`-separated), `size`, `sha256` (blob name) |

To get the current files of every save with plain SQLite:

```sql
SELECT u.adapter, u.card_id, u.unit_key, f.rel_path, f.sha256
FROM units u JOIN version_files f ON f.version_id = u.head_version_id;
```

Each file is then `blobs/objects/sha256/<first two chars>/<sha256>`.

## Unit hash

`unit_hash` = SHA-256 over the concatenation, for every file in byte-wise ascending `rel_path`
order, of:

```
<rel_path> 0x00 <size as decimal ASCII> 0x00 <sha256 lower-case hex> 0x0A
```

Identical to the client's `rgs-core::manifest::UnitManifest`.

## Export archive (format version 1)

`GET /api/v1/export` or `rgs-server export <user> <file.tar>` produces a POSIX tar:

```
retrogamesync-export/
├── README.txt
├── index.json
├── blobs/sha256/<aa>/<sha256>               every distinct file once
└── units/<id>_<adapter>_<card>_<unit>/v<seq>/<rel_path>   hard links into blobs/
```

`index.json`:

```json
{
  "format": "retrogamesync-export",
  "format_version": 1,
  "exported_at": 1796647943,
  "username": "alice",
  "units": [
    {
      "id": 1, "unit": {"adapter": "pcsx2", "card_id": "Mcd001.ps2", "unit_key": "BESLES-00001"},
      "kind": "folder_save_dir", "game_hint": "...", "display_name": "...",
      "head": { "...": "the current version" },
      "folder": "1_pcsx2_Mcd001.ps2_BESLES-00001",
      "versions": [
        { "id": 1, "seq": 1, "unit_hash": "...", "created_at": 1796647926, "pinned": false,
          "deleted_at": null, "conflict_of": null, "restored_from": null,
          "files": [ {"rel_path": "BESLES-00001", "size": 5000, "sha256": "..."} ] }
      ]
    }
  ]
}
```

Soft-deleted versions are included, with `deleted_at` set. Folder names in `units/` replace every
character outside `A-Z a-z 0-9 . - _` by `_`; the exact ids are in `index.json`.
