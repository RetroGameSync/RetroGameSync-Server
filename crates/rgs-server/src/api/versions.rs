// SPDX-License-Identifier: AGPL-3.0-or-later
//! Version history: list, download, pin, restore, soft delete, conflicts, retention.
//!
//! None of these is an upload, so none of them is affected by limits.

use crate::api::sync::{blob_response, insert_head_version, load_files, load_manifest, load_version, owned_unit_head, Origin, VERSION_COLUMNS};
use crate::audit;
use crate::auth::{AnyAuth, UserAuth};
use crate::error::{ApiError, ApiResult};
use crate::retention::{self, VersionMeta};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use rgs_protocol::api::{
    CommitOutcome, CommitResponse, PinRequest, RetentionChange, RetentionPolicy, RetentionPreview, RetentionSettings, VersionDetail, VersionInfo,
};
use rusqlite::{params, Connection};

/// Loads a version and checks that it belongs to `unit_id` of `user_id`. Returns (head id, version).
fn owned_version(c: &Connection, user_id: i64, unit_id: i64, version_id: i64) -> ApiResult<(Option<i64>, VersionInfo)> {
    let head = owned_unit_head(c, user_id, unit_id)?;
    let v = load_version(c, version_id)?;
    if v.unit_id != unit_id {
        return Err(ApiError::NotFound);
    }
    Ok((head, v))
}

pub async fn list_versions(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path(unit_id): Path<i64>) -> ApiResult<Json<Vec<VersionInfo>>> {
    let uid = p.user_id();
    let list = st
        .db
        .call(move |c| -> ApiResult<Vec<VersionInfo>> {
            owned_unit_head(c, uid, unit_id)?;
            let mut s = c.prepare(&format!("SELECT {VERSION_COLUMNS} FROM versions WHERE unit_id = ?1 ORDER BY seq DESC"))?;
            let rows = s.query_map([unit_id], crate::api::sync::version_from_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(list))
}

pub async fn get_version(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path((unit_id, vid)): Path<(i64, i64)>) -> ApiResult<Json<VersionDetail>> {
    let uid = p.user_id();
    let d = st
        .db
        .call(move |c| -> ApiResult<VersionDetail> {
            let (_, version) = owned_version(c, uid, unit_id, vid)?;
            Ok(VersionDetail { manifest: load_manifest(c, vid)?, version })
        })
        .await?;
    Ok(Json(d))
}

pub async fn download_file(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path((unit_id, vid, path)): Path<(i64, i64, String)>) -> ApiResult<Response> {
    let uid = p.user_id();
    let p2 = path.clone();
    let hash = st
        .db
        .call(move |c| -> ApiResult<rgs_protocol::Sha256Hex> {
            owned_version(c, uid, unit_id, vid)?;
            load_files(c, vid)?.into_iter().find(|f| f.rel_path == p2).map(|f| f.sha256).ok_or(ApiError::NotFound)
        })
        .await?;
    let name = path.rsplit('/').next().unwrap_or("file");
    blob_response(&st, &hash, Some(name)).await
}

pub async fn pin_version(
    State(st): State<AppState>,
    AnyAuth(p): AnyAuth,
    Path((unit_id, vid)): Path<(i64, i64)>,
    Json(req): Json<PinRequest>,
) -> ApiResult<Json<VersionInfo>> {
    let uid = p.user_id();
    let dev = p.device_id().map(str::to_string);
    let now = st.now();
    let v = st
        .db
        .call(move |c| -> ApiResult<VersionInfo> {
            owned_version(c, uid, unit_id, vid)?;
            c.execute("UPDATE versions SET pinned = ?1 WHERE id = ?2", params![req.pinned, vid])?;
            audit::log(
                c,
                now,
                Some(uid),
                dev.as_deref(),
                if req.pinned { "version.pinned" } else { "version.unpinned" },
                &format!("unit={unit_id} version={vid}"),
            )?;
            load_version(c, vid)
        })
        .await?;
    Ok(Json(v))
}

/// Makes an older version the head again by creating a **new** version with its content.
/// The current head stays in history (backup before overwrite). Devices pick the new head up on
/// their next pull and apply it with their own staged, verified, journaled restore.
pub async fn restore_version(
    State(st): State<AppState>,
    AnyAuth(p): AnyAuth,
    Path((unit_id, vid)): Path<(i64, i64)>,
) -> ApiResult<(StatusCode, Json<CommitResponse>)> {
    let uid = p.user_id();
    let dev = p.device_id().map(str::to_string);
    let now = st.now();
    let (status, resp) = st
        .db
        .call(move |c| -> ApiResult<(StatusCode, CommitResponse)> {
            let tx = c.transaction()?;
            let (head_id, v) = owned_version(&tx, uid, unit_id, vid)?;
            let manifest = load_manifest(&tx, vid)?;
            if v.conflict_open {
                tx.execute("UPDATE versions SET conflict_open = 0 WHERE id = ?1", [vid])?;
            }
            if let Some(h) = head_id.map(|h| load_version(&tx, h)).transpose()? {
                if h.unit_hash == manifest.unit_hash {
                    tx.commit()?;
                    return Ok((StatusCode::OK, CommitResponse { outcome: CommitOutcome::Unchanged, unit_id, version: h.clone(), head: h }));
                }
            }
            let new_id = insert_head_version(
                &tx,
                unit_id,
                &manifest,
                now,
                Origin { device_id: dev.as_deref(), conflict_of: None, restored_from: Some(vid), note: Some("restored") },
            )?;
            audit::log(&tx, now, Some(uid), dev.as_deref(), "version.restored", &format!("unit={unit_id} from={vid} new={new_id}"))?;
            let nv = load_version(&tx, new_id)?;
            tx.commit()?;
            Ok((StatusCode::CREATED, CommitResponse { outcome: CommitOutcome::Created, unit_id, version: nv.clone(), head: nv }))
        })
        .await?;
    Ok((status, Json(resp)))
}

/// Soft delete. Recoverable until the grace period ends. The head can never be deleted.
pub async fn delete_version(State(st): State<AppState>, UserAuth(u): UserAuth, Path((unit_id, vid)): Path<(i64, i64)>) -> ApiResult<Json<VersionInfo>> {
    let now = st.now();
    let v = st
        .db
        .call(move |c| -> ApiResult<VersionInfo> {
            let (head, v) = owned_version(c, u.id, unit_id, vid)?;
            if head == Some(vid) {
                return Err(ApiError::Refused("cannot_delete_head", "the current version cannot be deleted; restore another version first".into()));
            }
            if v.pinned {
                return Err(ApiError::Refused("version_pinned", "unpin the version first".into()));
            }
            if v.deleted_at.is_none() {
                c.execute("UPDATE versions SET deleted_at = ?1, conflict_open = 0 WHERE id = ?2", params![now, vid])?;
                audit::log(c, now, Some(u.id), None, "version.deleted", &format!("unit={unit_id} version={vid}"))?;
            }
            load_version(c, vid)
        })
        .await?;
    Ok(Json(v))
}

pub async fn undelete_version(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path((unit_id, vid)): Path<(i64, i64)>) -> ApiResult<Json<VersionInfo>> {
    let uid = p.user_id();
    let now = st.now();
    let v = st
        .db
        .call(move |c| -> ApiResult<VersionInfo> {
            owned_version(c, uid, unit_id, vid)?;
            c.execute("UPDATE versions SET deleted_at = NULL WHERE id = ?1", [vid])?;
            audit::log(c, now, Some(uid), None, "version.undeleted", &format!("unit={unit_id} version={vid}"))?;
            load_version(c, vid)
        })
        .await?;
    Ok(Json(v))
}

/// "Keep the current head": closes the conflict. The other version stays in history.
pub async fn dismiss_conflict(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path((unit_id, vid)): Path<(i64, i64)>) -> ApiResult<Json<VersionInfo>> {
    let uid = p.user_id();
    let now = st.now();
    let v = st
        .db
        .call(move |c| -> ApiResult<VersionInfo> {
            owned_version(c, uid, unit_id, vid)?;
            c.execute("UPDATE versions SET conflict_open = 0 WHERE id = ?1", [vid])?;
            audit::log(c, now, Some(uid), None, "conflict.dismissed", &format!("unit={unit_id} version={vid}"))?;
            load_version(c, vid)
        })
        .await?;
    Ok(Json(v))
}

// ---------- retention ----------

pub fn server_default_policy(st: &AppState) -> RetentionPolicy {
    RetentionPolicy { keep_last: st.cfg.retention.keep_last, keep_days: st.cfg.retention.keep_days }
}

pub fn user_default_policy(c: &Connection, user_id: i64, server_default: RetentionPolicy) -> rusqlite::Result<RetentionPolicy> {
    let (l, d): (Option<u32>, Option<u32>) =
        c.query_row("SELECT retention_keep_last, retention_keep_days FROM users WHERE id = ?1", [user_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(crate::api::sync::unit_policy(l, d).unwrap_or(server_default))
}

pub fn version_metas(c: &Connection, unit_id: i64) -> rusqlite::Result<Vec<VersionMeta>> {
    let mut s = c.prepare("SELECT id, seq, created_at, size, pinned, conflict_open, deleted_at FROM versions WHERE unit_id = ?1")?;
    let rows = s
        .query_map([unit_id], |r| {
            Ok(VersionMeta {
                id: r.get(0)?,
                seq: r.get(1)?,
                created_at: r.get(2)?,
                size: r.get(3)?,
                pinned: r.get(4)?,
                conflict_open: r.get(5)?,
                deleted_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Computes what a retention change would soft-delete. `change.policy = None` means "fall back".
pub fn preview(c: &Connection, user_id: i64, change: &RetentionChange, server_default: RetentionPolicy, now: i64) -> ApiResult<RetentionPreview> {
    let user_default = user_default_policy(c, user_id, server_default)?;
    let mut s = c.prepare("SELECT id, head_version_id, retention_keep_last, retention_keep_days FROM units WHERE user_id = ?1")?;
    let units = s
        .query_map([user_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, crate::api::sync::unit_policy(r.get(2)?, r.get(3)?))))?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(target) = change.unit_id {
        if !units.iter().any(|u| u.0 == target) {
            return Err(ApiError::NotFound);
        }
    }
    let mut out = RetentionPreview { versions_to_delete: 0, bytes_freed_estimate: 0, units_affected: 0, version_ids: Vec::new() };
    for (unit_id, head, unit_override) in units {
        let policy = match change.unit_id {
            Some(target) if target == unit_id => change.policy.unwrap_or(user_default),
            Some(_) => continue,
            None => unit_override.unwrap_or(change.policy.unwrap_or(server_default)),
        };
        let metas = version_metas(c, unit_id)?;
        let del = retention::plan_unit(&metas, head, policy, now);
        if !del.is_empty() {
            out.units_affected += 1;
            out.versions_to_delete += del.len() as u64;
            out.bytes_freed_estimate += metas.iter().filter(|m| del.contains(&m.id)).map(|m| m.size).sum::<u64>();
            out.version_ids.extend(del);
        }
    }
    Ok(out)
}

pub async fn get_retention(State(st): State<AppState>, AnyAuth(p): AnyAuth) -> ApiResult<Json<RetentionSettings>> {
    let uid = p.user_id();
    let def = server_default_policy(&st);
    let grace = st.cfg.retention.soft_delete_grace_days;
    let policy = st.db.call(move |c| -> ApiResult<RetentionPolicy> { Ok(user_default_policy(c, uid, def)?) }).await?;
    Ok(Json(RetentionSettings { default_policy: policy, soft_delete_grace_days: grace }))
}

pub async fn preview_retention(State(st): State<AppState>, UserAuth(u): UserAuth, Json(change): Json<RetentionChange>) -> ApiResult<Json<RetentionPreview>> {
    let def = server_default_policy(&st);
    let now = st.now();
    Ok(Json(st.db.call(move |c| preview(c, u.id, &change, def, now)).await?))
}

/// Saves the policy and soft-deletes exactly what the preview shows. The dashboard always shows the
/// preview first ("this will delete N versions, X MB").
pub async fn apply_retention(State(st): State<AppState>, UserAuth(u): UserAuth, Json(change): Json<RetentionChange>) -> ApiResult<Json<RetentionPreview>> {
    let def = server_default_policy(&st);
    let now = st.now();
    let result = st
        .db
        .call(move |c| -> ApiResult<RetentionPreview> {
            let tx = c.transaction()?;
            let plan = preview(&tx, u.id, &change, def, now)?;
            let (l, d) = (change.policy.map(|p| p.keep_last), change.policy.map(|p| p.keep_days));
            match change.unit_id {
                Some(unit) => {
                    tx.execute("UPDATE units SET retention_keep_last = ?1, retention_keep_days = ?2 WHERE id = ?3 AND user_id = ?4", params![l, d, unit, u.id])?
                }
                None => tx.execute("UPDATE users SET retention_keep_last = ?1, retention_keep_days = ?2 WHERE id = ?3", params![l, d, u.id])?,
            };
            for vid in &plan.version_ids {
                tx.execute("UPDATE versions SET deleted_at = ?1 WHERE id = ?2 AND deleted_at IS NULL", params![now, vid])?;
            }
            let detail = format!(
                "unit={:?} policy={:?} soft_deleted={} bytes={}",
                change.unit_id,
                change.policy.map(|p| (p.keep_last, p.keep_days)),
                plan.versions_to_delete,
                plan.bytes_freed_estimate
            );
            audit::log(&tx, now, Some(u.id), None, "retention.applied", &detail)?;
            tx.commit()?;
            Ok(plan)
        })
        .await?;
    Ok(Json(result))
}
