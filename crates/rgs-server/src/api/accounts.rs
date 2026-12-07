// SPDX-License-Identifier: AGPL-3.0-or-later
//! Login, logout, password change and user management (admin).

use crate::audit;
use crate::auth::{self, AdminAuth, UserAuth, SESSION_COOKIE};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::util::{random_token, token_hash};
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rgs_protocol::api::{AuditEntry, ChangePasswordRequest, CreateUserRequest, LoginRequest, SessionInfo, UserInfo};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Deserialize;

pub const USER_COLUMNS: &str = "id, username, role, disabled, created_at";

pub fn user_from_row(r: &Row<'_>) -> rusqlite::Result<UserInfo> {
    Ok(UserInfo { id: r.get(0)?, username: r.get(1)?, role: auth::role_from_str(&r.get::<_, String>(2)?), disabled: r.get(3)?, created_at: r.get(4)? })
}

pub fn load_user(c: &Connection, id: i64) -> ApiResult<UserInfo> {
    c.query_row(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"), [id], user_from_row).optional()?.ok_or(ApiError::NotFound)
}

/// Creates a user. Used by the admin API, the CLI and first-run bootstrap.
pub fn create_user(c: &Connection, now: i64, username: &str, password_hash: &str, role: rgs_protocol::api::Role) -> ApiResult<UserInfo> {
    let exists: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username = ?1)", [username], |r| r.get(0))?;
    if exists {
        return Err(ApiError::Refused("username_taken", "a user with this name already exists".into()));
    }
    c.execute(
        "INSERT INTO users (username, password_hash, role, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![username, password_hash, auth::role_str(role), now],
    )?;
    let id = c.last_insert_rowid();
    audit::log(c, now, Some(id), None, "user.created", &format!("username={username} role={}", auth::role_str(role)))?;
    load_user(c, id)
}

fn session_cookie(state: &AppState, token: &str, max_age: i64) -> ApiResult<HeaderValue> {
    let secure = if state.cfg.security.cookie_secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")).map_err(ApiError::internal)
}

struct LoginRow {
    id: i64,
    hash: String,
    disabled: bool,
    failed: u32,
    locked_until: Option<i64>,
}

pub async fn login(State(st): State<AppState>, Json(req): Json<LoginRequest>) -> ApiResult<Response> {
    let now = st.now();
    let username = req.username.clone();
    let row = st
        .db
        .call(move |c| -> ApiResult<Option<LoginRow>> {
            Ok(c.query_row("SELECT id, password_hash, disabled, failed_logins, login_locked_until FROM users WHERE username = ?1", [&username], |r| {
                Ok(LoginRow { id: r.get(0)?, hash: r.get(1)?, disabled: r.get(2)?, failed: r.get(3)?, locked_until: r.get(4)? })
            })
            .optional()?)
        })
        .await?;
    let password = req.password.clone();
    let Some(row) = row else {
        tokio::task::spawn_blocking(move || auth::dummy_verify(&password)).await.map_err(ApiError::internal)?;
        return Err(ApiError::InvalidCredentials);
    };
    if let Some(until) = row.locked_until.filter(|u| *u > now) {
        return Err(ApiError::Locked { until });
    }
    let hash = row.hash.clone();
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&password, &hash)).await.map_err(ApiError::internal)?;
    let sec = st.cfg.security.clone();
    let user_id = row.id;
    if !ok || row.disabled {
        let failed = row.failed + 1;
        st.db
            .call(move |c| -> ApiResult<()> {
                if failed >= sec.max_failed_logins {
                    c.execute(
                        "UPDATE users SET failed_logins = 0, login_locked_until = ?1 WHERE id = ?2",
                        params![now + sec.login_lockout_secs as i64, user_id],
                    )?;
                    audit::log(c, now, Some(user_id), None, "login.locked", "too many failed logins")?;
                } else {
                    c.execute("UPDATE users SET failed_logins = ?1 WHERE id = ?2", params![failed, user_id])?;
                }
                audit::log(c, now, Some(user_id), None, "login.failed", "")?;
                Ok(())
            })
            .await?;
        return Err(ApiError::InvalidCredentials);
    }
    let token = random_token()?;
    let csrf = random_token()?;
    let th = token_hash(&token);
    let ttl = i64::try_from(sec.session_ttl_hours * 3600).unwrap_or(i64::MAX / 4);
    let csrf2 = csrf.clone();
    let user = st
        .db
        .call(move |c| -> ApiResult<UserInfo> {
            c.execute("UPDATE users SET failed_logins = 0, login_locked_until = NULL WHERE id = ?1", [user_id])?;
            c.execute(
                "INSERT INTO sessions (token_hash, user_id, csrf_token, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![th, user_id, csrf2, now, now + ttl],
            )?;
            audit::log(c, now, Some(user_id), None, "login.ok", "")?;
            load_user(c, user_id)
        })
        .await?;
    let cookie = session_cookie(&st, &token, ttl)?;
    Ok(([(header::SET_COOKIE, cookie)], Json(SessionInfo { user, csrf_token: csrf })).into_response())
}

pub async fn logout(State(st): State<AppState>, UserAuth(u): UserAuth) -> ApiResult<Response> {
    let csrf = u.csrf_token.clone();
    st.db
        .call(move |c| -> ApiResult<()> { Ok(c.execute("DELETE FROM sessions WHERE user_id = ?1 AND csrf_token = ?2", params![u.id, csrf]).map(|_| ())?) })
        .await?;
    let cookie = session_cookie(&st, "", 0)?;
    Ok(([(header::SET_COOKIE, cookie)], StatusCode::NO_CONTENT).into_response())
}

pub async fn me(State(st): State<AppState>, UserAuth(u): UserAuth) -> ApiResult<Json<SessionInfo>> {
    let id = u.id;
    let user = st.db.call(move |c| load_user(c, id)).await?;
    Ok(Json(SessionInfo { user, csrf_token: u.csrf_token }))
}

pub async fn change_password(State(st): State<AppState>, UserAuth(u): UserAuth, Json(req): Json<ChangePasswordRequest>) -> ApiResult<StatusCode> {
    auth::check_password_policy(&req.new_password)?;
    let id = u.id;
    let stored: String =
        st.db.call(move |c| -> ApiResult<String> { Ok(c.query_row("SELECT password_hash FROM users WHERE id = ?1", [id], |r| r.get(0))?) }).await?;
    let current = req.current_password.clone();
    let ok = tokio::task::spawn_blocking(move || auth::verify_password(&current, &stored)).await.map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::InvalidCredentials);
    }
    let new_hash = tokio::task::spawn_blocking(move || auth::hash_password(&req.new_password)).await.map_err(ApiError::internal)??;
    let now = st.now();
    st.db
        .call(move |c| -> ApiResult<()> {
            c.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![new_hash, id])?;
            // Sign out every other browser session.
            c.execute("DELETE FROM sessions WHERE user_id = ?1 AND csrf_token != ?2", params![id, u.csrf_token])?;
            audit::log(c, now, Some(id), None, "user.password_changed", "")?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_users(State(st): State<AppState>, AdminAuth(_): AdminAuth) -> ApiResult<Json<Vec<UserInfo>>> {
    let users = st
        .db
        .call(|c| -> ApiResult<Vec<UserInfo>> {
            let mut s = c.prepare(&format!("SELECT {USER_COLUMNS} FROM users ORDER BY username"))?;
            let rows = s.query_map([], user_from_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(users))
}

pub async fn admin_create_user(
    State(st): State<AppState>,
    AdminAuth(admin): AdminAuth,
    Json(req): Json<CreateUserRequest>,
) -> ApiResult<(StatusCode, Json<UserInfo>)> {
    auth::check_username(&req.username)?;
    auth::check_password_policy(&req.password)?;
    let pw = req.password.clone();
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&pw)).await.map_err(ApiError::internal)??;
    let now = st.now();
    let user = st
        .db
        .call(move |c| -> ApiResult<UserInfo> {
            let u = create_user(c, now, &req.username, &hash, req.role)?;
            audit::log(c, now, Some(admin.id), None, "admin.user_created", &format!("user_id={}", u.id))?;
            Ok(u)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

#[derive(Debug, Deserialize)]
pub struct DisableRequest {
    pub disabled: bool,
}

/// Disabling a user signs them out everywhere and stops their devices. Saves are not touched.
pub async fn admin_set_disabled(
    State(st): State<AppState>,
    AdminAuth(admin): AdminAuth,
    Path(id): Path<i64>,
    Json(req): Json<DisableRequest>,
) -> ApiResult<Json<UserInfo>> {
    if id == admin.id {
        return Err(ApiError::Refused("cannot_disable_self", "admins cannot disable their own account".into()));
    }
    let now = st.now();
    let user = st
        .db
        .call(move |c| -> ApiResult<UserInfo> {
            load_user(c, id)?;
            c.execute("UPDATE users SET disabled = ?1 WHERE id = ?2", params![req.disabled, id])?;
            if req.disabled {
                c.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
                c.execute("DELETE FROM device_tokens WHERE device_id IN (SELECT id FROM devices WHERE user_id = ?1)", [id])?;
            }
            audit::log(c, now, Some(admin.id), None, if req.disabled { "admin.user_disabled" } else { "admin.user_enabled" }, &format!("user_id={id}"))?;
            load_user(c, id)
        })
        .await?;
    Ok(Json(user))
}

pub fn audit_from_row(r: &Row<'_>) -> rusqlite::Result<AuditEntry> {
    Ok(AuditEntry { id: r.get(0)?, at: r.get(1)?, user_id: r.get(2)?, device_id: r.get(3)?, action: r.get(4)?, detail: r.get(5)? })
}

pub async fn my_audit(State(st): State<AppState>, UserAuth(u): UserAuth) -> ApiResult<Json<Vec<AuditEntry>>> {
    let rows = st
        .db
        .call(move |c| -> ApiResult<Vec<AuditEntry>> {
            let mut s = c.prepare("SELECT id, at, user_id, device_id, action, detail FROM audit_log WHERE user_id = ?1 ORDER BY id DESC LIMIT 200")?;
            let rows = s.query_map([u.id], audit_from_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(rows))
}

pub async fn admin_audit(State(st): State<AppState>, AdminAuth(_): AdminAuth) -> ApiResult<Json<Vec<AuditEntry>>> {
    let rows = st
        .db
        .call(|c| -> ApiResult<Vec<AuditEntry>> {
            let mut s = c.prepare("SELECT id, at, user_id, device_id, action, detail FROM audit_log ORDER BY id DESC LIMIT 500")?;
            let rows = s.query_map([], audit_from_row)?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(rows))
}
