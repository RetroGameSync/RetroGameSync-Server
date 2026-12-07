// SPDX-License-Identifier: AGPL-3.0-or-later
//! Device pairing, device authentication and device management.
//!
//! Pairing (docs/adr/0003-device-pairing.md):
//! 1. The device creates an Ed25519 key pair and calls `POST /pairing/start` with its public key.
//! 2. The server returns a short-lived single-use code; the device shows it on its own screen.
//! 3. The user, logged in in the browser, enters the code (`POST /devices/pair`).
//! 4. The device polls `GET /pairing/{pairing_id}` and learns its device id.
//! 5. From then on it authenticates by signing a server nonce (`/device-auth/*`).
//!
//! Failed code entries are counted per account; after `max_failed_attempts` the account cannot pair
//! for `lockout_secs`. A code is marked used atomically and never accepted again.

use crate::audit;
use crate::auth::{DeviceAuth, UserAuth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::util::{normalize_code, pairing_code, random_id, random_token, token_hash, DAY};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use rgs_protocol::api::{
    ChallengeRequest, ChallengeResponse, DeviceInfo, DeviceSettingsRequest, PairWithCodeRequest, PairingStartRequest, PairingStartResponse, PairingState,
    PairingStatus, TokenRequest, TokenResponse,
};
use rusqlite::{params, Connection, OptionalExtension, Row};

/// (used_at, expires_at, device_id)
type PairingRow = (Option<i64>, i64, Option<String>);

const CHALLENGE_TTL: i64 = 60;
const MAX_OPEN_CHALLENGES: i64 = 5;
pub const CONFIRM_NOTICE_SECS: i64 = 7 * DAY;

pub const DEVICE_COLUMNS: &str = "id, name, created_at, last_seen_at, confirm_until, remote_launch_enabled";

pub fn device_from_row(r: &Row<'_>, now: i64) -> rusqlite::Result<DeviceInfo> {
    let confirm_until: Option<i64> = r.get(4)?;
    let expired = confirm_until.is_some_and(|t| t <= now);
    Ok(DeviceInfo {
        id: r.get(0)?,
        name: r.get(1)?,
        created_at: r.get(2)?,
        last_seen_at: r.get(3)?,
        confirm_until,
        confirmation_expired: expired,
        confirmation_notice: !expired && confirm_until.is_some_and(|t| t - now <= CONFIRM_NOTICE_SECS),
        remote_launch_enabled: r.get(5)?,
    })
}

/// Loads a non-revoked device that belongs to `user_id`.
pub fn load_device(c: &Connection, user_id: i64, device_id: &str, now: i64) -> ApiResult<DeviceInfo> {
    c.query_row(&format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE id = ?1 AND user_id = ?2 AND revoked_at IS NULL"), params![device_id, user_id], |r| {
        device_from_row(r, now)
    })
    .optional()?
    .ok_or(ApiError::NotFound)
}

fn confirm_until(st: &AppState, now: i64) -> Option<i64> {
    let days = st.cfg.devices.confirm_interval_days;
    (days > 0).then(|| now + i64::from(days) * DAY)
}

fn valid_name(s: &str) -> bool {
    let len = s.chars().count();
    (1..=100).contains(&len) && !s.chars().any(char::is_control)
}

fn decode_public_key(b64: &str) -> ApiResult<[u8; 32]> {
    let raw = STANDARD.decode(b64.trim()).map_err(|_| ApiError::BadRequest("public_key is not valid base64".into()))?;
    let bytes: [u8; 32] = raw.try_into().map_err(|_| ApiError::BadRequest("public_key must be 32 bytes (Ed25519)".into()))?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| ApiError::BadRequest("public_key is not a valid Ed25519 key".into()))?;
    Ok(bytes)
}

// ---------- pairing ----------

pub async fn pairing_start(State(st): State<AppState>, Json(req): Json<PairingStartRequest>) -> ApiResult<(StatusCode, Json<PairingStartResponse>)> {
    if !valid_name(&req.device_name) {
        return Err(ApiError::BadRequest("device_name must be 1-100 characters".into()));
    }
    let key = decode_public_key(&req.public_key)?;
    let now = st.now();
    let ttl = st.cfg.pairing.code_ttl_secs as i64;
    let max_pending = i64::from(st.cfg.pairing.max_pending);
    let pairing_id = random_token()?;
    let id_hash = token_hash(&pairing_id);
    let mut codes = Vec::new();
    for _ in 0..5 {
        codes.push(pairing_code()?);
    }
    let name = req.device_name.clone();
    let code = st
        .db
        .call(move |c| -> ApiResult<String> {
            c.execute("DELETE FROM pairings WHERE used_at IS NULL AND expires_at < ?1", [now - DAY])?;
            let pending: i64 = c.query_row("SELECT COUNT(*) FROM pairings WHERE used_at IS NULL AND expires_at > ?1", [now], |r| r.get(0))?;
            if pending >= max_pending {
                return Err(ApiError::TooManyRequests);
            }
            let in_use: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE public_key = ?1)", [&key[..]], |r| r.get(0))?;
            if in_use {
                return Err(ApiError::Refused("key_in_use", "this public key is already registered; generate a new key pair".into()));
            }
            for code in codes {
                let code_hash = token_hash(&normalize_code(&code));
                let r = c.execute(
                    "INSERT INTO pairings (id_hash, code_hash, device_name, public_key, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id_hash, code_hash, name, &key[..], now, now + ttl],
                );
                match r {
                    Ok(_) => return Ok(code),
                    Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            Err(ApiError::Internal("could not allocate a unique pairing code".into()))
        })
        .await?;
    Ok((StatusCode::CREATED, Json(PairingStartResponse { pairing_id, code, expires_at: now + ttl })))
}

pub async fn pairing_status(State(st): State<AppState>, Path(pairing_id): Path<String>) -> ApiResult<Json<PairingStatus>> {
    let id_hash = token_hash(&pairing_id);
    let now = st.now();
    let row = st
        .db
        .call(move |c| -> ApiResult<Option<PairingRow>> {
            Ok(c.query_row("SELECT used_at, expires_at, device_id FROM pairings WHERE id_hash = ?1", [id_hash], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?)
        })
        .await?
        .ok_or(ApiError::NotFound)?;
    let status = match row {
        (Some(_), _, Some(device_id)) => PairingStatus { state: PairingState::Completed, device_id: Some(device_id) },
        (Some(_), _, None) => PairingStatus { state: PairingState::Expired, device_id: None },
        (None, exp, _) if exp <= now => PairingStatus { state: PairingState::Expired, device_id: None },
        _ => PairingStatus { state: PairingState::Pending, device_id: None },
    };
    Ok(Json(status))
}

pub async fn pair_with_code(
    State(st): State<AppState>,
    UserAuth(u): UserAuth,
    Json(req): Json<PairWithCodeRequest>,
) -> ApiResult<(StatusCode, Json<DeviceInfo>)> {
    let now = st.now();
    let code_hash = token_hash(&normalize_code(&req.code));
    let pcfg = st.cfg.pairing.clone();
    let confirm = confirm_until(&st, now);
    let device_id = random_id()?;
    let result = st
        .db
        .call(move |c| -> ApiResult<Result<DeviceInfo, ApiError>> {
            let tx = c.transaction()?;
            let (failed, locked): (u32, Option<i64>) =
                tx.query_row("SELECT failed_pairings, pairing_locked_until FROM users WHERE id = ?1", [u.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if let Some(until) = locked.filter(|t| *t > now) {
                return Ok(Err(ApiError::Locked { until }));
            }
            let pairing = tx
                .query_row(
                    "SELECT id_hash, device_name, public_key FROM pairings WHERE code_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                    params![code_hash, now],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Vec<u8>>(2)?)),
                )
                .optional()?;
            let Some((id_hash, name, key)) = pairing else {
                let failed = failed + 1;
                if failed >= pcfg.max_failed_attempts {
                    tx.execute("UPDATE users SET failed_pairings = 0, pairing_locked_until = ?1 WHERE id = ?2", params![now + pcfg.lockout_secs as i64, u.id])?;
                    audit::log(&tx, now, Some(u.id), None, "pairing.locked", "too many invalid pairing codes")?;
                } else {
                    tx.execute("UPDATE users SET failed_pairings = ?1 WHERE id = ?2", params![failed, u.id])?;
                }
                audit::log(&tx, now, Some(u.id), None, "pairing.failed", "invalid or expired code")?;
                tx.commit()?;
                return Ok(Err(ApiError::Refused("invalid_code", "the code is invalid, expired or already used".into())));
            };
            // Single use: only the first claim flips used_at.
            let claimed = tx.execute("UPDATE pairings SET used_at = ?1, device_id = NULL WHERE id_hash = ?2 AND used_at IS NULL", params![now, id_hash])?;
            if claimed != 1 {
                return Ok(Err(ApiError::Refused("invalid_code", "the code is invalid, expired or already used".into())));
            }
            let key_used: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE public_key = ?1)", [&key], |r| r.get(0))?;
            if key_used {
                tx.commit()?; // keep the code burned
                return Ok(Err(ApiError::Refused("key_in_use", "this device key is already registered".into())));
            }
            tx.execute(
                "INSERT INTO devices (id, user_id, name, public_key, created_at, confirmed_at, confirm_until) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                params![device_id, u.id, name, key, now, confirm],
            )?;
            tx.execute("UPDATE pairings SET device_id = ?1 WHERE id_hash = ?2", params![device_id, id_hash])?;
            tx.execute("UPDATE users SET failed_pairings = 0, pairing_locked_until = NULL WHERE id = ?1", [u.id])?;
            audit::log(&tx, now, Some(u.id), Some(&device_id), "device.paired", &format!("name={name}"))?;
            let info = load_device(&tx, u.id, &device_id, now)?;
            tx.commit()?;
            Ok(Ok(info))
        })
        .await?;
    result.map(|d| (StatusCode::CREATED, Json(d)))
}

// ---------- device authentication ----------

pub async fn challenge(State(st): State<AppState>, Json(req): Json<ChallengeRequest>) -> ApiResult<Json<ChallengeResponse>> {
    let now = st.now();
    let nonce = random_token()?;
    let n2 = nonce.clone();
    st.db
        .call(move |c| -> ApiResult<()> {
            let ok: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE id = ?1 AND revoked_at IS NULL)", [&req.device_id], |r| r.get(0))?;
            if !ok {
                return Err(ApiError::Unauthorized);
            }
            c.execute("DELETE FROM device_challenges WHERE expires_at <= ?1", [now])?;
            c.execute(
                "DELETE FROM device_challenges WHERE device_id = ?1 AND nonce NOT IN
                   (SELECT nonce FROM device_challenges WHERE device_id = ?1 ORDER BY expires_at DESC LIMIT ?2)",
                params![req.device_id, MAX_OPEN_CHALLENGES - 1],
            )?;
            c.execute("INSERT INTO device_challenges (nonce, device_id, expires_at) VALUES (?1, ?2, ?3)", params![n2, req.device_id, now + CHALLENGE_TTL])?;
            Ok(())
        })
        .await?;
    Ok(Json(ChallengeResponse { nonce, expires_at: now + CHALLENGE_TTL }))
}

pub async fn token(State(st): State<AppState>, Json(req): Json<TokenRequest>) -> ApiResult<Json<TokenResponse>> {
    let now = st.now();
    let sig_bytes = STANDARD.decode(req.signature.trim()).map_err(|_| ApiError::Unauthorized)?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|_| ApiError::Unauthorized)?;
    let token = random_token()?;
    let th = token_hash(&token);
    let ttl = st.cfg.security.device_token_ttl_secs as i64;
    st.db
        .call(move |c| -> ApiResult<()> {
            // Consume the nonce first: single use even if the signature is wrong.
            let consumed =
                c.execute("DELETE FROM device_challenges WHERE nonce = ?1 AND device_id = ?2 AND expires_at > ?3", params![req.nonce, req.device_id, now])?;
            if consumed != 1 {
                return Err(ApiError::Unauthorized);
            }
            let key: Vec<u8> = c
                .query_row(
                    "SELECT d.public_key FROM devices d JOIN users u ON u.id = d.user_id WHERE d.id = ?1 AND d.revoked_at IS NULL AND u.disabled = 0",
                    [&req.device_id],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(ApiError::Unauthorized)?;
            let key: [u8; 32] = key.try_into().map_err(|_| ApiError::Internal("stored device key has wrong length".into()))?;
            let vk = VerifyingKey::from_bytes(&key).map_err(ApiError::internal)?;
            vk.verify(&rgs_protocol::device_auth_message(&req.device_id, &req.nonce), &signature).map_err(|_| ApiError::Unauthorized)?;
            c.execute("DELETE FROM device_tokens WHERE device_id = ?1 AND expires_at <= ?2", params![req.device_id, now])?;
            c.execute("INSERT INTO device_tokens (token_hash, device_id, expires_at) VALUES (?1, ?2, ?3)", params![th, req.device_id, now + ttl])?;
            c.execute("UPDATE devices SET last_seen_at = ?1 WHERE id = ?2", params![now, req.device_id])?;
            Ok(())
        })
        .await?;
    Ok(Json(TokenResponse { access_token: token, expires_at: now + ttl }))
}

// ---------- management (browser) ----------

pub async fn list_devices(State(st): State<AppState>, UserAuth(u): UserAuth) -> ApiResult<Json<Vec<DeviceInfo>>> {
    let now = st.now();
    let list = st
        .db
        .call(move |c| -> ApiResult<Vec<DeviceInfo>> {
            let mut s = c.prepare(&format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE user_id = ?1 AND revoked_at IS NULL ORDER BY created_at"))?;
            let rows = s.query_map([u.id], |r| device_from_row(r, now))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(list))
}

/// "Yes, this device is still active."
pub async fn confirm_device(State(st): State<AppState>, UserAuth(u): UserAuth, Path(id): Path<String>) -> ApiResult<Json<DeviceInfo>> {
    let now = st.now();
    let until = confirm_until(&st, now);
    let d = st
        .db
        .call(move |c| -> ApiResult<DeviceInfo> {
            load_device(c, u.id, &id, now)?;
            c.execute("UPDATE devices SET confirmed_at = ?1, confirm_until = ?2 WHERE id = ?3", params![now, until, id])?;
            audit::log(c, now, Some(u.id), Some(&id), "device.confirmed", "")?;
            load_device(c, u.id, &id, now)
        })
        .await?;
    Ok(Json(d))
}

/// Revocation takes effect immediately: tokens and challenges are deleted, pending launches expire.
pub async fn revoke_device(State(st): State<AppState>, UserAuth(u): UserAuth, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let now = st.now();
    st.db
        .call(move |c| -> ApiResult<()> {
            let tx = c.transaction()?;
            load_device(&tx, u.id, &id, now)?;
            tx.execute("UPDATE devices SET revoked_at = ?1, remote_launch_enabled = 0 WHERE id = ?2", params![now, id])?;
            tx.execute("DELETE FROM device_tokens WHERE device_id = ?1", [&id])?;
            tx.execute("DELETE FROM device_challenges WHERE device_id = ?1", [&id])?;
            tx.execute("DELETE FROM launchables WHERE device_id = ?1", [&id])?;
            tx.execute(
                "UPDATE launch_requests SET status = 'expired', updated_at = ?1 WHERE device_id = ?2 AND status IN ('pending', 'delivered')",
                params![now, id],
            )?;
            audit::log(&tx, now, Some(u.id), Some(&id), "device.revoked", "")?;
            tx.commit()?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- device side ----------

pub async fn device_self(State(st): State<AppState>, DeviceAuth(d): DeviceAuth) -> ApiResult<Json<DeviceInfo>> {
    let now = st.now();
    Ok(Json(st.db.call(move |c| load_device(c, d.user_id, &d.device_id, now)).await?))
}

/// Remote launch can only be switched on from the device itself (device token), never from the web.
pub async fn device_settings(State(st): State<AppState>, DeviceAuth(d): DeviceAuth, Json(req): Json<DeviceSettingsRequest>) -> ApiResult<Json<DeviceInfo>> {
    let now = st.now();
    let info = st
        .db
        .call(move |c| -> ApiResult<DeviceInfo> {
            c.execute("UPDATE devices SET remote_launch_enabled = ?1 WHERE id = ?2", params![req.remote_launch_enabled, d.device_id])?;
            let action = if req.remote_launch_enabled { "device.remote_launch_enabled" } else { "device.remote_launch_disabled" };
            audit::log(c, now, Some(d.user_id), Some(&d.device_id), action, "")?;
            load_device(c, d.user_id, &d.device_id, now)
        })
        .await?;
    Ok(Json(info))
}
