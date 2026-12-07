// SPDX-License-Identifier: AGPL-3.0-or-later
//! RetroGameSync server (open core). See CLAUDE.md for the principles this code must keep.

pub mod api;
pub mod audit;
pub mod auth;
pub mod config;
pub mod db;
pub mod error;
pub mod export;
pub mod maintenance;
pub mod quota;
pub mod retention;
pub mod state;
pub mod storage;
pub mod util;
pub mod web;

use config::Config;
use state::AppState;
use std::sync::Arc;
use util::Clock;

#[derive(Debug, thiserror::Error)]
pub enum StartupError {
    #[error("cannot prepare data directory {path}: {source}")]
    DataDir { path: std::path::PathBuf, source: std::io::Error },
    #[error("metadata database: {0}")]
    Db(#[from] db::DbError),
    #[error("storage backend: {0}")]
    Storage(std::io::Error),
}

/// Prepares directories, migrates the database (with a backup first) and opens storage.
pub fn build_state(cfg: Config, clock: Arc<dyn Clock>) -> Result<AppState, StartupError> {
    for dir in [cfg.data_dir.clone(), cfg.tmp_path(), cfg.backup_path()] {
        std::fs::create_dir_all(&dir).map_err(|source| StartupError::DataDir { path: dir.clone(), source })?;
    }
    let db = db::Db::open(&cfg.db_path(), &cfg.backup_path(), clock.now())?;
    let store = storage::local::LocalStore::open(cfg.blob_path()).map_err(StartupError::Storage)?;
    let quota = quota::ConfigQuota(cfg.limits.clone());
    Ok(AppState { cfg: Arc::new(cfg), db, store: Arc::new(store), quota: Arc::new(quota), clock, gc_lock: Arc::new(tokio::sync::RwLock::new(())) })
}

/// Leftover uploads/exports from a crash are never read. Only call this while holding the
/// data-directory lock (i.e. from `serve`), never from a CLI command that may run next to a server.
pub fn sweep_tmp(dir: &std::path::Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_file() {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}
