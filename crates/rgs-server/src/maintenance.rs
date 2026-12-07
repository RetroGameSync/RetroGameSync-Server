// SPDX-License-Identifier: AGPL-3.0-or-later
//! Periodic cleanup:
//! 1. apply each account's retention policy (soft delete only; the newest version is never touched),
//! 2. purge soft-deleted versions whose grace period has passed,
//! 3. garbage-collect blobs no version references any more,
//! 4. expire sessions, tokens, challenges, pairings and launch requests.
//!
//! Every step is logged and summarised in the audit log.

use crate::api::versions::{server_default_policy, user_default_policy, version_metas};
use crate::audit;
use crate::error::{ApiError, ApiResult};
use crate::retention;
use crate::state::AppState;
use crate::util::DAY;
use rgs_protocol::Sha256Hex;
use rusqlite::params;

/// (unit id, head version id, override keep_last, override keep_days)
type UnitRetentionRow = (i64, Option<i64>, Option<u32>, Option<u32>);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    pub soft_deleted: u64,
    pub purged: u64,
    pub blobs_removed: u64,
}

pub async fn run_cleanup(st: &AppState) -> ApiResult<CleanupReport> {
    let now = st.now();
    let def = server_default_policy(st);
    let grace = st.cfg.retention.soft_delete_grace_days;
    let orphan_grace = st.cfg.retention.orphan_blob_grace_secs as i64;
    let mut report = st
        .db
        .call(move |c| -> ApiResult<CleanupReport> {
            let tx = c.transaction()?;
            let mut report = CleanupReport::default();
            let users: Vec<i64> = tx.prepare("SELECT id FROM users")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
            for uid in users {
                let user_default = user_default_policy(&tx, uid, def)?;
                let units: Vec<UnitRetentionRow> = tx
                    .prepare("SELECT id, head_version_id, retention_keep_last, retention_keep_days FROM units WHERE user_id = ?1")?
                    .query_map([uid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<_, _>>()?;
                let (mut soft, mut purged) = (0u64, 0u64);
                for (unit_id, head, l, d) in units {
                    let policy = crate::api::sync::unit_policy(l, d).unwrap_or(user_default);
                    let metas = version_metas(&tx, unit_id)?;
                    for vid in retention::plan_unit(&metas, head, policy, now) {
                        soft += tx.execute("UPDATE versions SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL", params![now, vid])? as u64;
                    }
                    let metas = version_metas(&tx, unit_id)?;
                    for vid in retention::plan_purge(&metas, head, grace, now) {
                        purged += tx.execute("DELETE FROM versions WHERE id = ?1", [vid])? as u64;
                    }
                }
                if soft + purged > 0 {
                    audit::log(&tx, now, Some(uid), None, "retention.cleanup", &format!("soft_deleted={soft} purged={purged}"))?;
                }
                report.soft_deleted += soft;
                report.purged += purged;
            }
            // Ownership records no version of that account references any more.
            tx.execute(
                "DELETE FROM user_blobs WHERE created_at < ?1 AND NOT EXISTS (
                    SELECT 1 FROM version_files f JOIN versions v ON v.id = f.version_id JOIN units u ON u.id = v.unit_id
                    WHERE f.sha256 = user_blobs.sha256 AND u.user_id = user_blobs.user_id)",
                [now - orphan_grace],
            )?;
            // Housekeeping of short-lived records.
            tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
            tx.execute("DELETE FROM device_tokens WHERE expires_at <= ?1", [now])?;
            tx.execute("DELETE FROM device_challenges WHERE expires_at <= ?1", [now])?;
            tx.execute("DELETE FROM pairings WHERE expires_at <= ?1", [now - DAY])?;
            crate::api::launch::expire_requests(&tx, now)?;
            tx.commit()?;
            Ok(report)
        })
        .await?;

    // Blob GC under the write lock, so no upload can sit between "stored" and "recorded".
    let _gc = st.gc_lock.write().await;
    let orphans: Vec<String> = st
        .db
        .call(|c| -> ApiResult<Vec<String>> {
            let rows = c
                .prepare(
                    "SELECT sha256 FROM blobs b WHERE NOT EXISTS (SELECT 1 FROM user_blobs ub WHERE ub.sha256 = b.sha256)
                     AND NOT EXISTS (SELECT 1 FROM version_files f WHERE f.sha256 = b.sha256)",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    for h in orphans {
        let Some(hash) = Sha256Hex::parse(&h) else { continue };
        // Row first: if the file delete fails, the blob is only an unreferenced file (harmless).
        let h2 = h.clone();
        st.db.call(move |c| -> ApiResult<()> { Ok(c.execute("DELETE FROM blobs WHERE sha256 = ?1", [h2]).map(|_| ())?) }).await?;
        if let Err(e) = st.store.delete(&hash).await {
            tracing::warn!(blob = %h, error = %e, "could not delete unreferenced blob from storage");
        }
        report.blobs_removed += 1;
    }
    tracing::info!(soft_deleted = report.soft_deleted, purged = report.purged, blobs_removed = report.blobs_removed, "cleanup finished");
    Ok(report)
}

/// Runs [`run_cleanup`] every `cleanup_interval_secs` (0 = never).
pub fn spawn_background(st: AppState) {
    let interval = st.cfg.retention.cleanup_interval_secs;
    if interval == 0 {
        tracing::info!("automatic cleanup disabled");
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval));
        tick.tick().await; // skip the immediate tick; give the server time to start
        loop {
            tick.tick().await;
            if let Err(e) = run_cleanup(&st).await {
                let msg = match e {
                    ApiError::Internal(m) => m,
                    other => other.to_string(),
                };
                tracing::error!(error = %msg, "cleanup failed");
            }
        }
    });
}
