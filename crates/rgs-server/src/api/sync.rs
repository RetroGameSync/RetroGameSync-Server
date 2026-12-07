// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sync: blob upload/download and unit commits (docs/adr/0002-sync-protocol.md).
//!
//! Upload order for a device:
//! 1. `POST /blobs/missing` with the file hashes of the new unit version.
//! 2. `PUT /blobs/{sha256}` for each missing one. The server hashes the bytes while receiving them and
//!    rejects the upload if they do not match the name.
//! 3. `POST /units/commit` with the manifest and the head the device last synced (`base_version_id`).
//!    The server re-computes the unit hash and moves the head only if `base_version_id` is still the
//!    head (compare-and-swap). Otherwise: 409, or with `on_conflict = keep_both` the version is stored
//!    next to the head as an open conflict. Binary data is never merged.
//!
//! The previous head always stays as a version, so every overwrite has a backup by construction.

use crate::audit;
use crate::auth::AnyAuth;
use crate::config::Limits;
use crate::error::{ApiError, ApiResult};
use crate::quota::{self, UsageNumbers};
use crate::state::AppState;
use crate::storage::read_verified;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use rgs_protocol::api::{
    CommitOutcome, CommitRequest, CommitResponse, MissingBlobsRequest, MissingBlobsResponse, OnConflict, RetentionPolicy, UnitSummary, Usage, VersionInfo,
};
use rgs_protocol::{FileEntry, Sha256Hex, UnitId, UnitManifest};
use rusqlite::{params, Connection, OptionalExtension, Row};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

pub const VERSION_COLUMNS: &str =
    "id, unit_id, seq, unit_hash, size, file_count, created_at, device_id, pinned, deleted_at, conflict_of, conflict_open, restored_from, note";

pub fn version_from_row(r: &Row<'_>) -> rusqlite::Result<VersionInfo> {
    let hash: String = r.get(3)?;
    Ok(VersionInfo {
        id: r.get(0)?,
        unit_id: r.get(1)?,
        seq: r.get(2)?,
        unit_hash: Sha256Hex::parse(&hash).ok_or_else(|| rusqlite::Error::InvalidColumnType(3, "unit_hash".into(), rusqlite::types::Type::Text))?,
        size: r.get(4)?,
        file_count: r.get(5)?,
        created_at: r.get(6)?,
        device_id: r.get(7)?,
        pinned: r.get(8)?,
        deleted_at: r.get(9)?,
        conflict_of: r.get(10)?,
        conflict_open: r.get(11)?,
        restored_from: r.get(12)?,
        note: r.get(13)?,
    })
}

pub fn load_version(c: &Connection, version_id: i64) -> ApiResult<VersionInfo> {
    c.query_row(&format!("SELECT {VERSION_COLUMNS} FROM versions WHERE id = ?1"), [version_id], version_from_row).optional()?.ok_or(ApiError::NotFound)
}

pub fn load_files(c: &Connection, version_id: i64) -> ApiResult<Vec<FileEntry>> {
    let mut s = c.prepare("SELECT rel_path, size, sha256 FROM version_files WHERE version_id = ?1")?;
    let rows = s
        .query_map([version_id], |r| {
            let h: String = r.get(2)?;
            Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?, h))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(rel_path, size, h)| {
            Ok(FileEntry { rel_path, size, sha256: Sha256Hex::parse(&h).ok_or_else(|| ApiError::Internal("bad hash in database".into()))? })
        })
        .collect()
}

pub fn load_manifest(c: &Connection, version_id: i64) -> ApiResult<UnitManifest> {
    Ok(UnitManifest::from_entries(load_files(c, version_id)?))
}

/// Unit row owned by `user_id`: (head_version_id).
pub fn owned_unit_head(c: &Connection, user_id: i64, unit_id: i64) -> ApiResult<Option<i64>> {
    c.query_row("SELECT head_version_id FROM units WHERE id = ?1 AND user_id = ?2", params![unit_id, user_id], |r| r.get(0))
        .optional()?
        .ok_or(ApiError::NotFound)
}

pub fn usage_numbers(c: &Connection, user_id: i64) -> rusqlite::Result<UsageNumbers> {
    let stored_bytes: i64 = c.query_row("SELECT COALESCE(SUM(size), 0) FROM user_blobs WHERE user_id = ?1", [user_id], |r| r.get(0))?;
    let version_count: i64 =
        c.query_row("SELECT COUNT(*) FROM versions v JOIN units u ON u.id = v.unit_id WHERE u.user_id = ?1 AND v.deleted_at IS NULL", [user_id], |r| r.get(0))?;
    let device_count: i64 = c.query_row("SELECT COUNT(*) FROM devices WHERE user_id = ?1 AND revoked_at IS NULL", [user_id], |r| r.get(0))?;
    Ok(UsageNumbers { stored_bytes: stored_bytes as u64, version_count: version_count as u64, device_count: device_count as u64 })
}

fn limit_check(c: &Connection, limits: &Limits, user_id: i64, add_bytes: u64, add_versions: u64) -> ApiResult<()> {
    let usage = usage_numbers(c, user_id)?;
    quota::check_upload(limits, usage, add_bytes, add_versions).map_err(|e| ApiError::LimitReached(e.to_string()))
}

// ---------- blobs ----------

pub async fn missing_blobs(State(st): State<AppState>, AnyAuth(p): AnyAuth, Json(req): Json<MissingBlobsRequest>) -> ApiResult<Json<MissingBlobsResponse>> {
    if req.hashes.len() > 10_000 {
        return Err(ApiError::BadRequest("at most 10000 hashes per request".into()));
    }
    let uid = p.user_id();
    let missing = st
        .db
        .call(move |c| -> ApiResult<Vec<Sha256Hex>> {
            let mut s = c.prepare("SELECT EXISTS(SELECT 1 FROM user_blobs WHERE user_id = ?1 AND sha256 = ?2)")?;
            let mut out = Vec::new();
            for h in req.hashes {
                let have: bool = s.query_row(params![uid, h.as_str()], |r| r.get(0))?;
                if !have && !out.contains(&h) {
                    out.push(h);
                }
            }
            Ok(out)
        })
        .await?;
    Ok(Json(MissingBlobsResponse { missing }))
}

pub async fn upload_blob(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path(hash): Path<String>, body: Body) -> ApiResult<StatusCode> {
    let hash = Sha256Hex::parse(&hash).ok_or_else(|| ApiError::BadRequest("path must be a lower-case SHA-256 hex digest".into()))?;
    let uid = p.user_id();
    let limits = st.quota.limits_for(p.username());
    let h2 = hash.clone();
    let l2 = limits.clone();
    let already = st
        .db
        .call(move |c| -> ApiResult<bool> {
            let have: bool =
                c.query_row("SELECT EXISTS(SELECT 1 FROM user_blobs WHERE user_id = ?1 AND sha256 = ?2)", params![uid, h2.as_str()], |r| r.get(0))?;
            if !have {
                limit_check(c, &l2, uid, 0, 0)?; // fail fast before receiving bytes
            }
            Ok(have)
        })
        .await?;
    if already {
        return Ok(StatusCode::OK);
    }

    // Stream into a private staging file while hashing.
    let max = st.cfg.storage.max_blob_bytes;
    let staged = st.cfg.tmp_path().join(format!("upload-{}.part", crate::util::random_id()?));
    let result = async {
        let mut file = tokio::fs::File::create(&staged).await?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::BadRequest(format!("upload interrupted: {e}")))?;
            size += chunk.len() as u64;
            if size > max {
                return Err(ApiError::PayloadTooLarge);
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.sync_all().await?;
        drop(file);
        let actual = Sha256Hex::from_digest(&hasher.finalize());
        if actual != hash {
            return Err(ApiError::BadRequest("uploaded bytes do not match the SHA-256 in the path".into()));
        }

        let _gc = st.gc_lock.read().await;
        let now = st.now();
        let h3 = hash.clone();
        let l3 = limits.clone();
        // Check the limit with the real size before the blob counts against the account.
        st.db.call(move |c| limit_check(c, &l3, uid, size, 0)).await?;
        st.store.put(&hash, &staged).await?;
        st.db
            .call(move |c| -> ApiResult<()> {
                let tx = c.transaction()?;
                tx.execute("INSERT OR IGNORE INTO blobs (sha256, size, created_at) VALUES (?1, ?2, ?3)", params![h3.as_str(), size, now])?;
                tx.execute(
                    "INSERT OR IGNORE INTO user_blobs (user_id, sha256, size, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![uid, h3.as_str(), size, now],
                )?;
                tx.commit()?;
                Ok(())
            })
            .await?;
        Ok::<(), ApiError>(())
    }
    .await;
    let _ = tokio::fs::remove_file(&staged).await;
    result.map(|_| StatusCode::CREATED)
}

pub async fn download_blob(State(st): State<AppState>, AnyAuth(p): AnyAuth, Path(hash): Path<String>) -> ApiResult<Response> {
    let hash = Sha256Hex::parse(&hash).ok_or(ApiError::NotFound)?;
    let uid = p.user_id();
    let h2 = hash.clone();
    let owned = st
        .db
        .call(move |c| -> ApiResult<bool> {
            Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM user_blobs WHERE user_id = ?1 AND sha256 = ?2)", params![uid, h2.as_str()], |r| r.get(0))?)
        })
        .await?;
    if !owned {
        return Err(ApiError::NotFound);
    }
    blob_response(&st, &hash, None).await
}

/// Sends a blob after verifying its hash. A corrupt blob is reported, never served.
pub async fn blob_response(st: &AppState, hash: &Sha256Hex, filename: Option<&str>) -> ApiResult<Response> {
    let data = read_verified(st.store.as_ref(), hash).await.map_err(|e| ApiError::Internal(format!("blob {hash}: {e}")))?;
    let mut resp =
        (StatusCode::OK, [(header::CONTENT_TYPE, "application/octet-stream".to_string()), (header::ETAG, format!("\"{hash}\""))], data).into_response();
    if let Some(name) = filename {
        let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
        if let Ok(v) = format!("attachment; filename=\"{safe}\"").parse() {
            resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
        }
    }
    Ok(resp)
}

// ---------- units ----------

pub fn unit_policy(keep_last: Option<u32>, keep_days: Option<u32>) -> Option<RetentionPolicy> {
    Some(RetentionPolicy { keep_last: keep_last?, keep_days: keep_days? })
}

pub fn list_unit_summaries(c: &Connection, user_id: i64) -> ApiResult<Vec<UnitSummary>> {
    let mut s = c.prepare(
        "SELECT u.id, u.adapter, u.card_id, u.unit_key, u.kind, u.game_hint, u.display_name, u.head_version_id, u.retention_keep_last, u.retention_keep_days,
                (SELECT COUNT(*) FROM versions v WHERE v.unit_id = u.id),
                (SELECT COUNT(*) FROM versions v WHERE v.unit_id = u.id AND v.conflict_open = 1)
         FROM units u WHERE u.user_id = ?1 ORDER BY COALESCE(u.display_name, u.game_hint, u.unit_key), u.id",
    )?;
    let rows = s
        .query_map([user_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                UnitId { adapter: r.get(1)?, card_id: r.get(2)?, unit_key: r.get(3)? },
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                unit_policy(r.get(8)?, r.get(9)?),
                r.get::<_, u64>(10)?,
                r.get::<_, u64>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, unit, kind, game_hint, display_name, head_id, retention_override, version_count, open_conflicts) in rows {
        let head = head_id.map(|h| load_version(c, h)).transpose()?;
        out.push(UnitSummary { id, unit, kind, game_hint, display_name, head, version_count, open_conflicts, retention_override });
    }
    Ok(out)
}

pub async fn list_units(State(st): State<AppState>, AnyAuth(p): AnyAuth) -> ApiResult<Json<Vec<UnitSummary>>> {
    let uid = p.user_id();
    Ok(Json(st.db.call(move |c| list_unit_summaries(c, uid)).await?))
}

fn opt_text(s: &Option<String>, max: usize, field: &str) -> ApiResult<()> {
    match s {
        Some(v) if v.chars().count() > max || v.chars().any(char::is_control) => {
            Err(ApiError::BadRequest(format!("{field} is too long or contains control characters")))
        }
        _ => Ok(()),
    }
}

/// Where a new version comes from.
#[derive(Debug, Clone, Copy, Default)]
pub struct Origin<'a> {
    pub device_id: Option<&'a str>,
    /// Stored as an open conflict against this head.
    pub conflict_of: Option<i64>,
    pub restored_from: Option<i64>,
    pub note: Option<&'a str>,
}

fn insert_version(c: &Connection, unit_id: i64, manifest: &UnitManifest, now: i64, o: Origin<'_>) -> ApiResult<i64> {
    let Origin { device_id, conflict_of, restored_from, note } = o;
    let seq: i64 = c.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM versions WHERE unit_id = ?1", [unit_id], |r| r.get(0))?;
    c.execute(
        "INSERT INTO versions (unit_id, seq, unit_hash, size, file_count, created_at, device_id, conflict_of, conflict_open, restored_from, note)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            unit_id,
            seq,
            manifest.unit_hash.as_str(),
            manifest.total_size(),
            manifest.files.len() as i64,
            now,
            device_id,
            conflict_of,
            conflict_of.is_some(),
            restored_from,
            note
        ],
    )?;
    let vid = c.last_insert_rowid();
    let mut s = c.prepare("INSERT INTO version_files (version_id, rel_path, size, sha256) VALUES (?1, ?2, ?3, ?4)")?;
    for f in &manifest.files {
        s.execute(params![vid, f.rel_path, f.size, f.sha256.as_str()])?;
    }
    Ok(vid)
}

/// Inserts a new version as head (used by commit and restore). The old head stays as a version.
pub fn insert_head_version(c: &Connection, unit_id: i64, manifest: &UnitManifest, now: i64, origin: Origin<'_>) -> ApiResult<i64> {
    let vid = insert_version(c, unit_id, manifest, now, Origin { conflict_of: None, ..origin })?;
    c.execute("UPDATE units SET head_version_id = ?1 WHERE id = ?2", params![vid, unit_id])?;
    Ok(vid)
}

pub async fn commit(State(st): State<AppState>, AnyAuth(p): AnyAuth, Json(req): Json<CommitRequest>) -> ApiResult<(StatusCode, Json<CommitResponse>)> {
    if !req.unit.is_valid() {
        return Err(ApiError::BadRequest("adapter, card_id and unit_key must be 1-255 characters without control characters".into()));
    }
    if req.kind.is_empty() || req.kind.len() > 64 || req.kind.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("kind must be 1-64 characters".into()));
    }
    opt_text(&req.game_hint, 255, "game_hint")?;
    opt_text(&req.display_name, 255, "display_name")?;
    opt_text(&req.note, 500, "note")?;
    let manifest = req.manifest.clone().validated().map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let uid = p.user_id();
    let device_id = p.device_id().map(str::to_string);
    let limits = st.quota.limits_for(p.username());
    let now = st.now();
    let (status, resp) = st
        .db
        .call(move |c| -> ApiResult<(StatusCode, CommitResponse)> {
            let tx = c.transaction()?;
            // Every file must be a blob this account uploaded, with the size it claims.
            let mut missing = Vec::new();
            {
                let mut s = tx.prepare("SELECT size FROM user_blobs WHERE user_id = ?1 AND sha256 = ?2")?;
                for f in &manifest.files {
                    let size: Option<u64> = s.query_row(params![uid, f.sha256.as_str()], |r| r.get(0)).optional()?;
                    match size {
                        Some(s) if s == f.size => {}
                        Some(_) => return Err(ApiError::BadRequest(format!("size of {} does not match the uploaded blob", f.rel_path))),
                        None => missing.push(f.sha256.to_string()),
                    }
                }
            }
            if !missing.is_empty() {
                return Err(ApiError::Refused("missing_blobs", format!("upload these blobs first: {}", missing.join(","))));
            }
            let unit_row: Option<(i64, Option<i64>)> = tx
                .query_row(
                    "SELECT id, head_version_id FROM units WHERE user_id = ?1 AND adapter = ?2 AND card_id = ?3 AND unit_key = ?4",
                    params![uid, req.unit.adapter, req.unit.card_id, req.unit.unit_key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (unit_id, head_id) = match unit_row {
                Some((id, head)) => {
                    tx.execute(
                        "UPDATE units SET kind = ?1, game_hint = COALESCE(?2, game_hint), display_name = COALESCE(?3, display_name) WHERE id = ?4",
                        params![req.kind, req.game_hint, req.display_name, id],
                    )?;
                    (id, head)
                }
                None => {
                    tx.execute(
                        "INSERT INTO units (user_id, adapter, card_id, unit_key, kind, game_hint, display_name, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![uid, req.unit.adapter, req.unit.card_id, req.unit.unit_key, req.kind, req.game_hint, req.display_name, now],
                    )?;
                    (tx.last_insert_rowid(), None)
                }
            };
            let head = head_id.map(|h| load_version(&tx, h)).transpose()?;

            // Same content as the head: nothing to store (safe retry after a lost response).
            if let Some(h) = &head {
                if h.unit_hash == manifest.unit_hash {
                    tx.commit()?;
                    return Ok((StatusCode::OK, CommitResponse { outcome: CommitOutcome::Unchanged, unit_id, version: h.clone(), head: h.clone() }));
                }
            }

            let base_matches = match (&head, req.base_version_id) {
                (None, _) => true, // nothing to overwrite yet
                (Some(h), Some(b)) => h.id == b,
                (Some(_), None) => false,
            };
            if !base_matches {
                let h = head.ok_or_else(|| ApiError::Internal("head vanished".into()))?;
                if req.on_conflict == OnConflict::Reject {
                    return Err(ApiError::Conflict { unit_id, head: Box::new(h) });
                }
                // keep_both: store next to the head; identical retries return the stored version.
                let existing: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM versions WHERE unit_id = ?1 AND conflict_of = ?2 AND conflict_open = 1 AND unit_hash = ?3",
                        params![unit_id, h.id, manifest.unit_hash.as_str()],
                        |r| r.get(0),
                    )
                    .optional()?;
                let vid = match existing {
                    Some(v) => v,
                    None => {
                        limit_check(&tx, &limits, uid, 0, 1)?;
                        let v = insert_version(
                            &tx,
                            unit_id,
                            &manifest,
                            now,
                            Origin { device_id: device_id.as_deref(), conflict_of: Some(h.id), restored_from: None, note: req.note.as_deref() },
                        )?;
                        audit::log(&tx, now, Some(uid), device_id.as_deref(), "sync.conflict_stored", &format!("unit={unit_id} version={v} head={}", h.id))?;
                        v
                    }
                };
                let version = load_version(&tx, vid)?;
                tx.commit()?;
                return Ok((StatusCode::CREATED, CommitResponse { outcome: CommitOutcome::ConflictStored, unit_id, version, head: h }));
            }

            limit_check(&tx, &limits, uid, 0, 1)?;
            let vid = insert_head_version(&tx, unit_id, &manifest, now, Origin { device_id: device_id.as_deref(), note: req.note.as_deref(), ..Origin::default() })?;
            let version = load_version(&tx, vid)?;
            tx.commit()?;
            Ok((StatusCode::CREATED, CommitResponse { outcome: CommitOutcome::Created, unit_id, version: version.clone(), head: version }))
        })
        .await?;
    Ok((status, Json(resp)))
}

pub async fn usage(State(st): State<AppState>, AnyAuth(p): AnyAuth) -> ApiResult<Json<Usage>> {
    let uid = p.user_id();
    let limits = st.quota.limits_for(p.username());
    let n = st.db.call(move |c| -> ApiResult<UsageNumbers> { Ok(usage_numbers(c, uid)?) }).await?;
    let blocked = quota::check_upload(&limits, n, 1, 1).err();
    Ok(Json(Usage {
        stored_bytes: n.stored_bytes,
        version_count: n.version_count,
        device_count: n.device_count,
        max_bytes: limits.max_bytes,
        max_versions: limits.max_versions,
        max_devices: limits.max_devices,
        uploads_allowed: blocked.is_none(),
        blocked_reason: blocked.map(|b| b.to_string()),
    }))
}
