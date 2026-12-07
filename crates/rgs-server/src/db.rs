// SPDX-License-Identifier: AGPL-3.0-or-later
//! Metadata database (SQLite) and schema migrations.
//!
//! Migration rules (CLAUDE.md "Operating"):
//! - migrations run automatically at startup;
//! - an existing database is copied to `backups/` (`VACUUM INTO`) before the first migration runs;
//! - each migration runs in its own transaction together with the `user_version` bump, so a failed
//!   migration leaves the database at the previous version and the server refuses to start;
//! - a database with a newer schema than this binary knows is refused, never downgraded.

use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Released migrations, in order. Index + 1 = schema version.
pub const MIGRATIONS: &[&str] = &[include_str!("../migrations/0001_init.sql")];

pub fn latest_version() -> i64 {
    MIGRATIONS.len() as i64
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("database schema version {found} is newer than this server supports ({supported}); refusing to start")]
    TooNew { found: i64, supported: i64 },
    #[error("migration to schema version {version} failed, database left at version {version_before}: {source}")]
    Migration { version: i64, version_before: i64, source: rusqlite::Error },
    #[error("pre-migration backup failed, no migration was applied: {0}")]
    Backup(String),
    #[error("database integrity check failed: {0}")]
    Integrity(String),
}

/// Shared handle. SQLite with one connection is enough for family-sized instances; all access goes
/// through [`Db::call`], which runs the closure on the blocking thread pool.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    /// Opens (creating if needed) and migrates the database at `path`. Before migrating an existing
    /// database, a copy is written to `backup_dir`.
    pub fn open(path: &Path, backup_dir: &Path, now: i64) -> Result<Db, DbError> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE)?;
        configure(&conn)?;
        migrate(&conn, Some((backup_dir, now)))?;
        Ok(Db { conn: Arc::new(Mutex::new(conn)) })
    }

    /// In-memory database for tests.
    pub fn open_in_memory() -> Result<Db, DbError> {
        let conn = Connection::open_in_memory()?;
        configure(&conn)?;
        migrate(&conn, None)?;
        Ok(Db { conn: Arc::new(Mutex::new(conn)) })
    }

    /// Runs `f` with exclusive access to the connection on the blocking pool.
    pub async fn call<F, R, E>(&self, f: F) -> Result<R, E>
    where
        F: FnOnce(&mut Connection) -> Result<R, E> + Send + 'static,
        R: Send + 'static,
        E: From<String> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| E::from("database lock poisoned".to_string()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| E::from(format!("database task failed: {e}")))?
    }

    /// Synchronous access for CLI commands and tests.
    pub fn with_conn<R>(&self, f: impl FnOnce(&mut Connection) -> R) -> Result<R, DbError> {
        let mut guard = self.conn.lock().map_err(|_| DbError::Integrity("database lock poisoned".into()))?;
        Ok(f(&mut guard))
    }
}

impl From<String> for crate::error::ApiError {
    fn from(s: String) -> Self {
        crate::error::ApiError::Internal(s)
    }
}

fn configure(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // WAL is not available for in-memory databases; ignore the returned mode.
    let _: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    Ok(())
}

pub fn schema_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

/// Applies all pending migrations. `backup` = (directory, now) for the pre-migration copy.
pub fn migrate(conn: &Connection, backup: Option<(&Path, i64)>) -> Result<(), DbError> {
    migrate_to(conn, latest_version(), backup)
}

/// Applies migrations up to `target` (tests use this to build every released schema version).
pub fn migrate_to(conn: &Connection, target: i64, backup: Option<(&Path, i64)>) -> Result<(), DbError> {
    let current = schema_version(conn)?;
    if current > latest_version() {
        return Err(DbError::TooNew { found: current, supported: latest_version() });
    }
    if current >= target {
        return Ok(());
    }
    if current > 0 {
        if let Some((dir, now)) = backup {
            let dest = backup_file_name(dir, &format!("pre-migration-v{current}-to-v{target}"), now);
            backup_to(conn, &dest).map_err(|e| DbError::Backup(e.to_string()))?;
            tracing::info!(path = %dest.display(), "metadata backup written before migration");
        }
    }
    for version in (current + 1)..=target {
        let sql = MIGRATIONS[usize::try_from(version - 1).map_err(|_| DbError::Integrity("bad migration index".into()))?];
        let run = || -> Result<(), rusqlite::Error> {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let r = conn.execute_batch(sql).and_then(|_| conn.pragma_update(None, "user_version", version));
            match r {
                Ok(()) => conn.execute_batch("COMMIT"),
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        };
        run().map_err(|source| DbError::Migration { version, version_before: version - 1, source })?;
        tracing::info!(version, "database migrated");
    }
    Ok(())
}

pub fn backup_file_name(dir: &Path, label: &str, now: i64) -> PathBuf {
    dir.join(format!("metadata-{label}-{now}.sqlite"))
}

/// Consistent online copy of the database (`VACUUM INTO`). Refuses to overwrite an existing file.
pub fn backup_to(conn: &Connection, dest: &Path) -> Result<(), DbError> {
    if dest.exists() {
        return Err(DbError::Backup(format!("{} already exists", dest.display())));
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dest_str = dest.to_str().ok_or_else(|| DbError::Backup("backup path is not valid UTF-8".into()))?;
    conn.execute("VACUUM INTO ?1", [dest_str])?;
    Ok(())
}

/// Checks a database file before it is restored: integrity and a schema version this binary knows.
pub fn verify_backup(path: &Path) -> Result<i64, DbError> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let result: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    if result != "ok" {
        return Err(DbError::Integrity(result));
    }
    let v = schema_version(&conn)?;
    if v > latest_version() {
        return Err(DbError::TooNew { found: v, supported: latest_version() });
    }
    if v == 0 {
        return Err(DbError::Integrity("file has no RetroGameSync schema".into()));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let mut b = [0u8; 8];
        crate::util::random_bytes(&mut b).unwrap();
        let p = std::env::temp_dir().join(format!("rgs-db-{tag}-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn fresh_database_reaches_latest() {
        let db = Db::open_in_memory().unwrap();
        let v = db.with_conn(|c| schema_version(c).unwrap()).unwrap();
        assert_eq!(v, latest_version());
    }

    /// Upgrade from every released schema version, with data present, keeps the data.
    #[test]
    fn upgrade_from_every_released_version() {
        for start in 1..=latest_version() {
            let dir = tmpdir("upgrade");
            let path = dir.join("m.sqlite");
            {
                let conn = Connection::open(&path).unwrap();
                migrate_to(&conn, start, None).unwrap();
                conn.execute("INSERT INTO users (username, password_hash, role, created_at) VALUES ('fixture', 'x', 'member', 1)", []).unwrap();
            }
            let db = Db::open(&path, &dir.join("backups"), 42).unwrap();
            let n: i64 = db.with_conn(|c| c.query_row("SELECT COUNT(*) FROM users WHERE username='fixture'", [], |r| r.get(0)).unwrap()).unwrap();
            assert_eq!(n, 1);
            if start < latest_version() {
                assert!(std::fs::read_dir(dir.join("backups")).unwrap().count() >= 1, "backup before migrating");
            }
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tmpdir("newer");
        let path = dir.join("m.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", latest_version() + 1).unwrap();
        }
        assert!(matches!(Db::open(&path, &dir, 0), Err(DbError::TooNew { .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_migration_rolls_back() {
        let conn = Connection::open_in_memory().unwrap();
        // Pre-create a table the first migration also creates, so it fails halfway.
        conn.execute_batch("CREATE TABLE blobs (x INTEGER)").unwrap();
        let err = migrate(&conn, None).unwrap_err();
        assert!(matches!(err, DbError::Migration { version: 1, .. }));
        assert_eq!(schema_version(&conn).unwrap(), 0);
        let users: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name='users'", [], |r| r.get(0)).unwrap();
        assert_eq!(users, 0, "no half-applied migration");
    }

    #[test]
    fn backup_and_verify() {
        let dir = tmpdir("backup");
        let db = Db::open(&dir.join("m.sqlite"), &dir, 0).unwrap();
        let dest = dir.join("copy.sqlite");
        db.with_conn(|c| backup_to(c, &dest)).unwrap().unwrap();
        assert_eq!(verify_backup(&dest).unwrap(), latest_version());
        assert!(db.with_conn(|c| backup_to(c, &dest)).unwrap().is_err(), "never overwrite");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
