-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Schema version 1. Never edit a released migration; add a new file instead.
-- Times are Unix seconds (UTC). Secrets (session/device tokens, pairing ids and codes) are stored
-- only as SHA-256 hashes.

CREATE TABLE users (
    id                  INTEGER PRIMARY KEY,
    username            TEXT NOT NULL UNIQUE COLLATE NOCASE,
    password_hash       TEXT NOT NULL,
    role                TEXT NOT NULL CHECK (role IN ('admin', 'member')),
    disabled            INTEGER NOT NULL DEFAULT 0,
    created_at          INTEGER NOT NULL,
    failed_logins       INTEGER NOT NULL DEFAULT 0,
    login_locked_until  INTEGER,
    failed_pairings     INTEGER NOT NULL DEFAULT 0,
    pairing_locked_until INTEGER,
    retention_keep_last INTEGER,
    retention_keep_days INTEGER
);

CREATE TABLE sessions (
    token_hash  TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token  TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL
);

CREATE TABLE devices (
    id                    TEXT PRIMARY KEY,
    user_id               INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name                  TEXT NOT NULL,
    public_key            BLOB NOT NULL UNIQUE,
    created_at            INTEGER NOT NULL,
    last_seen_at          INTEGER,
    confirmed_at          INTEGER NOT NULL,
    confirm_until         INTEGER,
    remote_launch_enabled INTEGER NOT NULL DEFAULT 0,
    revoked_at            INTEGER
);
CREATE INDEX devices_user ON devices(user_id);

CREATE TABLE pairings (
    id_hash     TEXT PRIMARY KEY,
    code_hash   TEXT NOT NULL UNIQUE,
    device_name TEXT NOT NULL,
    public_key  BLOB NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER,
    device_id   TEXT REFERENCES devices(id) ON DELETE SET NULL
);

CREATE TABLE device_challenges (
    nonce       TEXT PRIMARY KEY,
    device_id   TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    expires_at  INTEGER NOT NULL
);

CREATE TABLE device_tokens (
    token_hash  TEXT PRIMARY KEY,
    device_id   TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    expires_at  INTEGER NOT NULL
);

CREATE TABLE launchables (
    device_id    TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    entry_id     TEXT NOT NULL,
    display_name TEXT NOT NULL,
    PRIMARY KEY (device_id, entry_id)
);

CREATE TABLE launch_requests (
    id           TEXT PRIMARY KEY,
    device_id    TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    entry_id     TEXT NOT NULL,
    display_name TEXT NOT NULL,
    status       TEXT NOT NULL,
    requested_at INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE INDEX launch_requests_device ON launch_requests(device_id, status);

-- Append-only. Never contains secrets or save contents.
CREATE TABLE audit_log (
    id        INTEGER PRIMARY KEY,
    at        INTEGER NOT NULL,
    user_id   INTEGER,
    device_id TEXT,
    action    TEXT NOT NULL,
    detail    TEXT NOT NULL
);
CREATE INDEX audit_user ON audit_log(user_id, at);

-- Blobs physically present in the storage backend (content-addressed, shared).
CREATE TABLE blobs (
    sha256     TEXT PRIMARY KEY,
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

-- Which account has uploaded which blob. A user can only reference blobs it uploaded itself,
-- so deduplication never reveals another account's data.
CREATE TABLE user_blobs (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    sha256     TEXT NOT NULL REFERENCES blobs(sha256),
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, sha256)
);
CREATE INDEX user_blobs_sha ON user_blobs(sha256);

CREATE TABLE units (
    id                  INTEGER PRIMARY KEY,
    user_id             INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    adapter             TEXT NOT NULL,
    card_id             TEXT NOT NULL,
    unit_key            TEXT NOT NULL,
    kind                TEXT NOT NULL,
    game_hint           TEXT,
    display_name        TEXT,
    head_version_id     INTEGER,
    retention_keep_last INTEGER,
    retention_keep_days INTEGER,
    created_at          INTEGER NOT NULL,
    UNIQUE (user_id, adapter, card_id, unit_key)
);

CREATE TABLE versions (
    id             INTEGER PRIMARY KEY,
    unit_id        INTEGER NOT NULL REFERENCES units(id) ON DELETE CASCADE,
    seq            INTEGER NOT NULL,
    unit_hash      TEXT NOT NULL,
    size           INTEGER NOT NULL,
    file_count     INTEGER NOT NULL,
    created_at     INTEGER NOT NULL,
    device_id      TEXT,
    pinned         INTEGER NOT NULL DEFAULT 0,
    deleted_at     INTEGER,
    conflict_of    INTEGER,
    conflict_open  INTEGER NOT NULL DEFAULT 0,
    restored_from  INTEGER,
    note           TEXT,
    UNIQUE (unit_id, seq)
);
CREATE INDEX versions_deleted ON versions(deleted_at);

CREATE TABLE version_files (
    version_id INTEGER NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
    rel_path   TEXT NOT NULL,
    size       INTEGER NOT NULL,
    sha256     TEXT NOT NULL REFERENCES blobs(sha256),
    PRIMARY KEY (version_id, rel_path)
);
CREATE INDEX version_files_sha ON version_files(sha256);
