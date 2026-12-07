// SPDX-License-Identifier: AGPL-3.0-or-later
//! HTTP routes. The API is described in `docs/openapi.yaml`.

pub mod accounts;
pub mod devices;
pub mod launch;
pub mod sync;
pub mod versions;

use crate::auth::AnyAuth;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::json;

const JSON_BODY_LIMIT: usize = 4 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    let api = Router::new()
        // accounts
        .route("/auth/login", post(accounts::login))
        .route("/auth/logout", post(accounts::logout))
        .route("/auth/me", get(accounts::me))
        .route("/auth/password", post(accounts::change_password))
        .route("/admin/users", get(accounts::list_users).post(accounts::admin_create_user))
        .route("/admin/users/{id}/disabled", post(accounts::admin_set_disabled))
        .route("/admin/audit", get(accounts::admin_audit))
        .route("/audit", get(accounts::my_audit))
        // pairing and device auth (no login: the device has none yet)
        .route("/pairing/start", post(devices::pairing_start))
        .route("/pairing/{pairing_id}", get(devices::pairing_status))
        .route("/device-auth/challenge", post(devices::challenge))
        .route("/device-auth/token", post(devices::token))
        // devices, from the browser
        .route("/devices", get(devices::list_devices))
        .route("/devices/pair", post(devices::pair_with_code))
        .route("/devices/{id}", delete(devices::revoke_device))
        .route("/devices/{id}/confirm", post(devices::confirm_device))
        .route("/devices/{id}/launchables", get(launch::list_launchables))
        .route("/devices/{id}/launch", post(launch::request_launch))
        .route("/devices/{id}/remote-launch/disable", post(launch::disable_remote_launch))
        .route("/launch-requests", get(launch::my_launch_requests))
        // the device itself
        .route("/device", get(devices::device_self))
        .route("/device/settings", put(devices::device_settings))
        .route("/device/launchables", put(launch::set_launchables))
        .route("/device/launch-requests", get(launch::device_inbox))
        .route("/device/launch-requests/{id}/result", post(launch::launch_result))
        // sync
        .route("/blobs/missing", post(sync::missing_blobs))
        .route("/blobs/{sha256}", put(sync::upload_blob).get(sync::download_blob).layer(DefaultBodyLimit::disable()))
        .route("/units", get(sync::list_units))
        .route("/units/commit", post(sync::commit))
        .route("/units/{unit_id}/versions", get(versions::list_versions))
        .route("/units/{unit_id}/versions/{version_id}", get(versions::get_version).delete(versions::delete_version))
        .route("/units/{unit_id}/versions/{version_id}/files/{*path}", get(versions::download_file))
        .route("/units/{unit_id}/versions/{version_id}/pin", post(versions::pin_version))
        .route("/units/{unit_id}/versions/{version_id}/restore", post(versions::restore_version))
        .route("/units/{unit_id}/versions/{version_id}/undelete", post(versions::undelete_version))
        .route("/units/{unit_id}/versions/{version_id}/dismiss-conflict", post(versions::dismiss_conflict))
        .route("/retention", get(versions::get_retention))
        .route("/retention/preview", post(versions::preview_retention))
        .route("/retention/apply", post(versions::apply_retention))
        .route("/usage", get(sync::usage))
        .route("/export", get(export))
        .fallback(|| async { ApiError::NotFound });

    Router::new()
        .route("/healthz", get(health))
        .nest("/api/v1", api)
        .merge(crate::web::routes())
        .layer(DefaultBodyLimit::max(JSON_BODY_LIMIT))
        .layer(middleware::from_fn(log_request))
        .layer(middleware::map_response(security_headers))
        .with_state(state)
}

async fn security_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
        ),
    );
    if !h.contains_key(header::CACHE_CONTROL) {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

/// Logs the route *template* (never the concrete path, which can contain a pairing id) and status.
async fn log_request(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req.extensions().get::<MatchedPath>().map(|p| p.as_str().to_string()).unwrap_or_else(|| "<unmatched>".into());
    let start = std::time::Instant::now();
    let resp = next.run(req).await;
    tracing::info!(target: "http", %method, route, status = resp.status().as_u16(), ms = start.elapsed().as_millis() as u64);
    resp
}

async fn health(State(st): State<AppState>) -> Response {
    let db_ok = st.db.call(|c| -> ApiResult<i64> { Ok(c.query_row("SELECT 1", [], |r| r.get(0))?) }).await.is_ok();
    let storage = st.store.health().await;
    let ok = db_ok && storage.is_ok();
    let body = json!({
        "status": if ok { "ok" } else { "degraded" },
        "version": env!("CARGO_PKG_VERSION"),
        "database": if db_ok { "ok" } else { "error" },
        "storage": { "backend": st.store.name(), "status": if storage.is_ok() { "ok" } else { "error" } },
    });
    let status = if ok { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (status, Json(body)).into_response()
}

async fn export(State(st): State<AppState>, AnyAuth(p): AnyAuth) -> ApiResult<Response> {
    let path = st.cfg.tmp_path().join(format!("export-{}.tar", crate::util::random_id()?));
    let r = crate::export::write_export(&st, p.user_id(), &path).await;
    if let Err(e) = r {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(e);
    }
    let file = tokio::fs::File::open(&path).await?;
    let len = file.metadata().await?.len();
    // On Unix the open handle keeps the data readable after unlinking; elsewhere the startup sweep
    // of tmp/ removes it.
    if let Err(e) = tokio::fs::remove_file(&path).await {
        tracing::debug!(error = %e, "export file will be removed by the next tmp sweep");
    }
    let stream = tokio_util::io::ReaderStream::new(file);
    let name = format!("retrogamesync-export-{}.tar", st.now());
    Ok((
        [
            (header::CONTENT_TYPE, "application/x-tar".to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
