// SPDX-License-Identifier: AGPL-3.0-or-later
//! Authentication.
//!
//! - **Browser:** username + password (Argon2id) → session cookie (`HttpOnly`, `SameSite=Strict`,
//!   `Secure` by default). Every state-changing request made with the cookie must carry the
//!   session's CSRF token in `X-CSRF-Token`.
//! - **Device agent:** Ed25519 challenge-response → short-lived bearer token (see `api::devices`).
//!
//! Tokens are stored only as SHA-256 hashes.

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::util::{token_hash, DAY};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, Method};
use rgs_protocol::api::Role;
use rusqlite::{params, OptionalExtension};

pub const SESSION_COOKIE: &str = "rgs_session";
pub const CSRF_HEADER: &str = "x-csrf-token";

pub const MIN_PASSWORD_LEN: usize = 10;
pub const MAX_PASSWORD_LEN: usize = 1024;

pub fn hash_password(password: &str) -> ApiResult<String> {
    let mut salt = [0u8; 16];
    crate::util::random_bytes(&mut salt)?;
    let salt = SaltString::encode_b64(&salt).map_err(ApiError::internal)?;
    Ok(Argon2::default().hash_password(password.as_bytes(), &salt).map_err(ApiError::internal)?.to_string())
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    match PasswordHash::new(stored) {
        Ok(h) => Argon2::default().verify_password(password.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

/// Spends the same work as a real verification, so unknown usernames are not faster to reject.
pub fn dummy_verify(password: &str) {
    static DUMMY: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(h) = DUMMY.get_or_init(|| hash_password("dummy-password-for-timing").ok()) {
        let _ = verify_password(password, h);
    }
}

pub fn check_password_policy(password: &str) -> ApiResult<()> {
    let len = password.chars().count();
    if len < MIN_PASSWORD_LEN {
        return Err(ApiError::BadRequest(format!("password must have at least {MIN_PASSWORD_LEN} characters")));
    }
    if password.len() > MAX_PASSWORD_LEN {
        return Err(ApiError::BadRequest("password is too long".into()));
    }
    Ok(())
}

pub fn check_username(name: &str) -> ApiResult<()> {
    let ok = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest("username must be 1-64 characters of a-z, 0-9, '-', '_', '.'".into()))
    }
}

pub fn role_from_str(s: &str) -> Role {
    if s == "admin" {
        Role::Admin
    } else {
        Role::Member
    }
}

pub fn role_str(r: Role) -> &'static str {
    match r {
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

/// Constant-time comparison for secrets of equal length.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Debug, Clone)]
pub struct UserCtx {
    pub id: i64,
    pub username: String,
    pub role: Role,
    pub csrf_token: String,
}

#[derive(Debug, Clone)]
pub struct DeviceCtx {
    pub device_id: String,
    pub user_id: i64,
    pub username: String,
}

/// Whoever is making the request: a logged-in browser user or a paired device acting for its user.
#[derive(Debug, Clone)]
pub enum Principal {
    User(UserCtx),
    Device(DeviceCtx),
}

impl Principal {
    pub fn user_id(&self) -> i64 {
        match self {
            Principal::User(u) => u.id,
            Principal::Device(d) => d.user_id,
        }
    }
    pub fn username(&self) -> &str {
        match self {
            Principal::User(u) => &u.username,
            Principal::Device(d) => &d.username,
        }
    }
    pub fn device_id(&self) -> Option<&str> {
        match self {
            Principal::User(_) => None,
            Principal::Device(d) => Some(&d.device_id),
        }
    }
}

fn cookie_value<'a>(parts: &'a Parts, name: &str) -> Option<&'a str> {
    parts.headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then_some(v)
    })
}

fn bearer(parts: &Parts) -> Option<&str> {
    parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

async fn session_user(state: &AppState, parts: &Parts) -> ApiResult<UserCtx> {
    let token = cookie_value(parts, SESSION_COOKIE).ok_or(ApiError::Unauthorized)?;
    let th = token_hash(token);
    let now = state.now();
    let user = state
        .db
        .call(move |c| -> ApiResult<Option<UserCtx>> {
            Ok(c.query_row(
                "SELECT u.id, u.username, u.role, s.csrf_token FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.disabled = 0",
                params![th, now],
                |r| Ok(UserCtx { id: r.get(0)?, username: r.get(1)?, role: role_from_str(&r.get::<_, String>(2)?), csrf_token: r.get(3)? }),
            )
            .optional()?)
        })
        .await?
        .ok_or(ApiError::Unauthorized)?;
    let safe = matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe {
        let sent = parts.headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
        if !ct_eq(sent.as_bytes(), user.csrf_token.as_bytes()) {
            return Err(ApiError::Csrf);
        }
    }
    Ok(user)
}

async fn device_from_token(state: &AppState, token: &str) -> ApiResult<DeviceCtx> {
    let th = token_hash(token);
    let now = state.now();
    let dcfg = state.cfg.devices.clone();
    state
        .db
        .call(move |c| -> ApiResult<DeviceCtx> {
            let row = c
                .query_row(
                    "SELECT d.id, d.user_id, u.username, d.confirmed_at, d.confirm_until FROM device_tokens t
                     JOIN devices d ON d.id = t.device_id JOIN users u ON u.id = d.user_id
                     WHERE t.token_hash = ?1 AND t.expires_at > ?2 AND d.revoked_at IS NULL AND u.disabled = 0",
                    params![th, now],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Option<i64>>(4)?)),
                )
                .optional()?;
            let (device_id, user_id, username, confirmed_at, confirm_until) = row.ok_or(ApiError::Unauthorized)?;
            let extended = extended_confirmation(&dcfg, now, confirmed_at, confirm_until);
            c.execute("UPDATE devices SET last_seen_at = ?1, confirm_until = ?2 WHERE id = ?3", params![now, extended, device_id])?;
            Ok(DeviceCtx { device_id, user_id, username })
        })
        .await
}

/// Auto-extension on activity: never beyond `confirmed_at + cap`, never shortens, never revives
/// an expired confirmation (that needs an explicit confirmation by the user).
pub fn extended_confirmation(cfg: &crate::config::DeviceConfig, now: i64, confirmed_at: i64, current: Option<i64>) -> Option<i64> {
    let current = current?;
    if !cfg.auto_extend_on_activity || cfg.confirm_interval_days == 0 || current <= now {
        return Some(current);
    }
    let wanted = now + i64::from(cfg.confirm_interval_days) * DAY;
    let cap = confirmed_at + i64::from(cfg.auto_extend_cap_days) * DAY;
    Some(current.max(wanted.min(cap)))
}

/// Browser session or device token.
pub struct AnyAuth(pub Principal);
/// Browser session only (account and device management, launch requests).
pub struct UserAuth(pub UserCtx);
/// Browser session of an admin.
pub struct AdminAuth(pub UserCtx);
/// Device token only (device-side settings, launch inbox).
pub struct DeviceAuth(pub DeviceCtx);

impl FromRequestParts<AppState> for AnyAuth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(t) = bearer(parts) {
            return Ok(AnyAuth(Principal::Device(device_from_token(state, t).await?)));
        }
        Ok(AnyAuth(Principal::User(session_user(state, parts).await?)))
    }
}

impl FromRequestParts<AppState> for UserAuth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        if bearer(parts).is_some() {
            return Err(ApiError::Forbidden("this action needs a browser session, not a device token"));
        }
        Ok(UserAuth(session_user(state, parts).await?))
    }
}

impl FromRequestParts<AppState> for AdminAuth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let UserAuth(u) = UserAuth::from_request_parts(parts, state).await?;
        if u.role != Role::Admin {
            return Err(ApiError::Forbidden("admin role required"));
        }
        Ok(AdminAuth(u))
    }
}

impl FromRequestParts<AppState> for DeviceAuth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let t = bearer(parts).ok_or(ApiError::Forbidden("this action can only be done from the device itself"))?;
        Ok(DeviceAuth(device_from_token(state, t).await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DeviceConfig;

    #[test]
    fn password_roundtrip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password("correct horse battery", &h));
        assert!(!verify_password("wrong", &h));
        assert!(!verify_password("x", "not a hash"));
    }

    #[test]
    fn auto_extension_has_hard_cap() {
        let cfg = DeviceConfig { confirm_interval_days: 90, auto_extend_on_activity: true, auto_extend_cap_days: 365 };
        let confirmed = 0;
        // Active on day 300: wants 390, capped at 365.
        assert_eq!(extended_confirmation(&cfg, 300 * DAY, confirmed, Some(320 * DAY)), Some(365 * DAY));
        // Active on day 10: extends to 100.
        assert_eq!(extended_confirmation(&cfg, 10 * DAY, confirmed, Some(90 * DAY)), Some(100 * DAY));
        // Already expired: not revived by activity.
        assert_eq!(extended_confirmation(&cfg, 400 * DAY, confirmed, Some(365 * DAY)), Some(365 * DAY));
        // Disabled auto-extension: unchanged.
        let off = DeviceConfig { auto_extend_on_activity: false, ..cfg };
        assert_eq!(extended_confirmation(&off, 10 * DAY, confirmed, Some(90 * DAY)), Some(90 * DAY));
        // Confirmation disabled entirely.
        assert_eq!(extended_confirmation(&cfg, 10 * DAY, confirmed, None), None);
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
