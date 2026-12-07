// SPDX-License-Identifier: AGPL-3.0-or-later
use crate::config::Config;
use crate::db::Db;
use crate::quota::QuotaProvider;
use crate::storage::BlobStore;
use crate::util::Clock;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub db: Db,
    pub store: Arc<dyn BlobStore>,
    pub quota: Arc<dyn QuotaProvider>,
    pub clock: Arc<dyn Clock>,
    /// Uploads hold a read guard; blob garbage collection holds the write guard, so a blob can never
    /// be collected between "file written" and "row inserted".
    pub gc_lock: Arc<tokio::sync::RwLock<()>>,
}

impl AppState {
    pub fn now(&self) -> i64 {
        self.clock.now()
    }
}
