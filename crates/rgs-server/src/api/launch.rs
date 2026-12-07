// SPDX-License-Identifier: AGPL-3.0-or-later
//! Remote launch (docs/adr/0004-remote-launch.md).
//!
//! - Off by default. Only the device can switch it on (`PUT /device/settings`); the web can only
//!   switch it off.
//! - The device publishes the games it has registered locally (`PUT /device/launchables`). The web
//!   can only request one of those entry ids. There is no field for a command, path or argument.
//! - The device polls its inbox (outbound only) and must check the entry id against its **own**
//!   local allowlist again before starting anything.
//! - Paused while the device's confirmation has expired. Every step is audited.

use crate::api::devices::load_device;
use crate::audit;
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::util::random_id;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use rgs_protocol::api::{DeviceInfo, LaunchRequestBody, LaunchRequestInfo, LaunchResultRequest, LaunchStatus, LaunchableEntry, SetLaunchablesRequest};
use rusqlite::{params, Connection, OptionalExtension, Row};

const MAX_LAUNCHABLES: usize = 500;

fn status_str(s: LaunchStatus) -> &'static str {
    match s {
        LaunchStatus::Pending => "pending",
        LaunchStatus::Delivered => "delivered",
        LaunchStatus::Started => "started",
        LaunchStatus::Failed => "failed",
        LaunchStatus::Refused => "refused",
        LaunchStatus::Expired => "expired",
    }
}

fn status_from(s: &str) -> LaunchStatus {
    match s {
        "pending" => LaunchStatus::Pending,
        "delivered" => LaunchStatus::Delivered,
        "started" => LaunchStatus::Started,
        "failed" => LaunchStatus::Failed,
        "refused" => LaunchStatus::Refused,
        _ => LaunchStatus::Expired,
    }
}

const LR_COLUMNS: &str = "id, device_id, entry_id, display_name, status, requested_at, expires_at";

fn lr_from_row(r: &Row<'_>) -> rusqlite::Result<LaunchRequestInfo> {
    Ok(LaunchRequestInfo {
        id: r.get(0)?,
        device_id: r.get(1)?,
        entry_id: r.get(2)?,
        display_name: r.get(3)?,
        status: status_from(&r.get::<_, String>(4)?),
        requested_at: r.get(5)?,
        expires_at: r.get(6)?,
    })
}

pub fn expire_requests(c: &Connection, now: i64) -> rusqlite::Result<usize> {
    c.execute("UPDATE launch_requests SET status = 'expired', updated_at = ?1 WHERE status IN ('pending', 'delivered') AND expires_at <= ?1", [now])
}

fn valid_text(s: &str, max: usize) -> bool {
    let n = s.chars().count();
    (1..=max).contains(&n) && !s.chars().any(char::is_control)
}

/// Device publishes its locally registered games (replaces the previous list).
pub async fn set_launchables(State(st): State<AppState>, DeviceAuth(d): DeviceAuth, Json(req): Json<SetLaunchablesRequest>) -> ApiResult<StatusCode> {
    if req.entries.len() > MAX_LAUNCHABLES {
        return Err(ApiError::BadRequest(format!("at most {MAX_LAUNCHABLES} entries")));
    }
    if req.entries.iter().any(|e| !valid_text(&e.entry_id, 200) || !valid_text(&e.display_name, 200)) {
        return Err(ApiError::BadRequest("entry_id and display_name must be 1-200 characters".into()));
    }
    let now = st.now();
    st.db
        .call(move |c| -> ApiResult<()> {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM launchables WHERE device_id = ?1", [&d.device_id])?;
            for e in &req.entries {
                tx.execute(
                    "INSERT OR REPLACE INTO launchables (device_id, entry_id, display_name) VALUES (?1, ?2, ?3)",
                    params![d.device_id, e.entry_id, e.display_name],
                )?;
            }
            audit::log(&tx, now, Some(d.user_id), Some(&d.device_id), "launch.allowlist_updated", &format!("entries={}", req.entries.len()))?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_launchables(State(st): State<AppState>, UserAuth(u): UserAuth, Path(device_id): Path<String>) -> ApiResult<Json<Vec<LaunchableEntry>>> {
    let now = st.now();
    let list = st
        .db
        .call(move |c| -> ApiResult<Vec<LaunchableEntry>> {
            load_device(c, u.id, &device_id, now)?;
            let mut s = c.prepare("SELECT entry_id, display_name FROM launchables WHERE device_id = ?1 ORDER BY display_name")?;
            let rows = s.query_map([&device_id], |r| Ok(LaunchableEntry { entry_id: r.get(0)?, display_name: r.get(1)? }))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(list))
}

/// The web may switch remote launch **off** (never on).
pub async fn disable_remote_launch(State(st): State<AppState>, UserAuth(u): UserAuth, Path(device_id): Path<String>) -> ApiResult<Json<DeviceInfo>> {
    let now = st.now();
    let d = st
        .db
        .call(move |c| -> ApiResult<DeviceInfo> {
            load_device(c, u.id, &device_id, now)?;
            c.execute("UPDATE devices SET remote_launch_enabled = 0 WHERE id = ?1", [&device_id])?;
            c.execute(
                "UPDATE launch_requests SET status = 'expired', updated_at = ?1 WHERE device_id = ?2 AND status IN ('pending', 'delivered')",
                params![now, device_id],
            )?;
            audit::log(c, now, Some(u.id), Some(&device_id), "device.remote_launch_disabled", "from web")?;
            load_device(c, u.id, &device_id, now)
        })
        .await?;
    Ok(Json(d))
}

pub async fn request_launch(
    State(st): State<AppState>,
    UserAuth(u): UserAuth,
    Path(device_id): Path<String>,
    Json(req): Json<LaunchRequestBody>,
) -> ApiResult<(StatusCode, Json<LaunchRequestInfo>)> {
    let now = st.now();
    let ttl = st.cfg.launch.request_ttl_secs as i64;
    let id = random_id()?;
    let info = st
        .db
        .call(move |c| -> ApiResult<LaunchRequestInfo> {
            let tx = c.transaction()?;
            let dev = load_device(&tx, u.id, &device_id, now)?;
            if !dev.remote_launch_enabled {
                return Err(ApiError::Refused("remote_launch_disabled", "remote launch is off on this device; it can only be turned on at the device".into()));
            }
            if dev.confirmation_expired {
                return Err(ApiError::Refused("device_confirmation_expired", "confirm the device first; remote launch is paused".into()));
            }
            let display_name: String = tx
                .query_row("SELECT display_name FROM launchables WHERE device_id = ?1 AND entry_id = ?2", params![device_id, req.entry_id], |r| r.get(0))
                .optional()?
                .ok_or_else(|| ApiError::Refused("not_in_allowlist", "this game is not registered for launch on the device".into()))?;
            expire_requests(&tx, now)?;
            let busy: bool =
                tx.query_row("SELECT EXISTS(SELECT 1 FROM launch_requests WHERE device_id = ?1 AND status IN ('pending', 'delivered'))", [&device_id], |r| {
                    r.get(0)
                })?;
            if busy {
                return Err(ApiError::Refused("launch_pending", "a launch request for this device is already pending".into()));
            }
            tx.execute(
                "INSERT INTO launch_requests (id, device_id, user_id, entry_id, display_name, status, requested_at, expires_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7, ?6)",
                params![id, device_id, u.id, req.entry_id, display_name, now, now + ttl],
            )?;
            audit::log(&tx, now, Some(u.id), Some(&device_id), "launch.requested", &format!("request={id} entry={} name={display_name}", req.entry_id))?;
            let info = tx.query_row(&format!("SELECT {LR_COLUMNS} FROM launch_requests WHERE id = ?1"), [&id], lr_from_row)?;
            tx.commit()?;
            Ok(info)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// Device inbox. Returns nothing while remote launch is off or the confirmation has expired.
pub async fn device_inbox(State(st): State<AppState>, DeviceAuth(d): DeviceAuth) -> ApiResult<Json<Vec<LaunchRequestInfo>>> {
    let now = st.now();
    let list = st
        .db
        .call(move |c| -> ApiResult<Vec<LaunchRequestInfo>> {
            let tx = c.transaction()?;
            expire_requests(&tx, now)?;
            let dev = load_device(&tx, d.user_id, &d.device_id, now)?;
            if !dev.remote_launch_enabled || dev.confirmation_expired {
                tx.commit()?;
                return Ok(Vec::new());
            }
            let mut s = tx.prepare(&format!("SELECT {LR_COLUMNS} FROM launch_requests WHERE device_id = ?1 AND status = 'pending' ORDER BY requested_at"))?;
            let rows = s.query_map([&d.device_id], lr_from_row)?.collect::<Result<Vec<_>, _>>()?;
            drop(s);
            for r in &rows {
                tx.execute("UPDATE launch_requests SET status = 'delivered', updated_at = ?1 WHERE id = ?2", params![now, r.id])?;
                audit::log(&tx, now, Some(d.user_id), Some(&d.device_id), "launch.delivered", &format!("request={}", r.id))?;
            }
            tx.commit()?;
            Ok(rows
                .into_iter()
                .map(|mut r| {
                    r.status = LaunchStatus::Delivered;
                    r
                })
                .collect())
        })
        .await?;
    Ok(Json(list))
}

pub async fn launch_result(
    State(st): State<AppState>,
    DeviceAuth(d): DeviceAuth,
    Path(id): Path<String>,
    Json(req): Json<LaunchResultRequest>,
) -> ApiResult<StatusCode> {
    if !matches!(req.status, LaunchStatus::Started | LaunchStatus::Failed | LaunchStatus::Refused) {
        return Err(ApiError::BadRequest("status must be started, failed or refused".into()));
    }
    let now = st.now();
    st.db
        .call(move |c| -> ApiResult<()> {
            let n = c.execute(
                "UPDATE launch_requests SET status = ?1, updated_at = ?2 WHERE id = ?3 AND device_id = ?4 AND status = 'delivered'",
                params![status_str(req.status), now, id, d.device_id],
            )?;
            if n != 1 {
                return Err(ApiError::NotFound);
            }
            audit::log(c, now, Some(d.user_id), Some(&d.device_id), &format!("launch.{}", status_str(req.status)), &format!("request={id}"))?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn my_launch_requests(State(st): State<AppState>, UserAuth(u): UserAuth) -> ApiResult<Json<Vec<LaunchRequestInfo>>> {
    let now = st.now();
    let list = st
        .db
        .call(move |c| -> ApiResult<Vec<LaunchRequestInfo>> {
            expire_requests(c, now)?;
            let mut s = c.prepare(&format!("SELECT {LR_COLUMNS} FROM launch_requests WHERE user_id = ?1 ORDER BY requested_at DESC LIMIT 50"))?;
            let rows = s.query_map([u.id], lr_from_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(list))
}
