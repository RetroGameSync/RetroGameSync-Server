// SPDX-License-Identifier: AGPL-3.0-or-later
//! Test harness: a real router over a temp data directory, a manual clock and generated data only.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{header, Method, Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use rgs_protocol::{FileEntry, Sha256Hex, UnitManifest};
use rgs_server::config::Config;
use rgs_server::state::AppState;
use rgs_server::util::{ManualClock, DAY};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

pub const START: i64 = 1_800_000_000;
pub const PASSWORD: &str = "test-password-123";

pub struct TestApp {
    pub router: Router,
    pub state: AppState,
    pub clock: ManualClock,
    pub dir: PathBuf,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Clone)]
pub enum Auth {
    None,
    Session { cookie: String, csrf: String },
    Device(String),
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub bytes: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }
    pub fn code(&self) -> String {
        self.json()["code"].as_str().unwrap_or_default().to_string()
    }
}

pub struct Device {
    pub id: String,
    pub key: SigningKey,
    pub token: String,
}

impl Device {
    pub fn auth(&self) -> Auth {
        Auth::Device(self.token.clone())
    }
}

pub fn config(dir: &std::path::Path) -> Config {
    Config { data_dir: dir.to_path_buf(), ..Default::default() }
}

impl TestApp {
    pub fn new() -> Self {
        Self::with_config(|_| {})
    }

    pub fn with_config(f: impl FnOnce(&mut Config)) -> Self {
        let dir = std::env::temp_dir().join(format!("rgs-it-{}", rgs_server::util::random_id().unwrap()));
        let mut cfg = config(&dir);
        f(&mut cfg);
        let clock = ManualClock::new(START);
        let state = rgs_server::build_state(cfg, Arc::new(clock.clone())).unwrap();
        let router = rgs_server::api::router(state.clone());
        TestApp { router, state, clock, dir }
    }

    pub fn advance_days(&self, days: i64) {
        self.clock.advance(days * DAY);
    }

    pub async fn raw(&self, method: Method, path: &str, auth: &Auth, body: Body, content_type: Option<&str>) -> Resp {
        let mut b = Request::builder().method(method).uri(path);
        if let Some(ct) = content_type {
            b = b.header(header::CONTENT_TYPE, ct);
        }
        match auth {
            Auth::None => {}
            Auth::Session { cookie, csrf } => {
                b = b.header(header::COOKIE, format!("rgs_session={cookie}")).header("x-csrf-token", csrf);
            }
            Auth::Device(t) => {
                b = b.header(header::AUTHORIZATION, format!("Bearer {t}"));
            }
        }
        let resp = self.router.clone().oneshot(b.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap().to_vec();
        Resp { status, headers, bytes }
    }

    pub async fn call(&self, method: Method, path: &str, auth: &Auth, body: Option<Value>) -> Resp {
        match body {
            Some(v) => self.raw(method, path, auth, Body::from(v.to_string()), Some("application/json")).await,
            None => self.raw(method, path, auth, Body::empty(), None).await,
        }
    }

    pub async fn get(&self, path: &str, auth: &Auth) -> Resp {
        self.call(Method::GET, path, auth, None).await
    }

    pub async fn post(&self, path: &str, auth: &Auth, body: Value) -> Resp {
        self.call(Method::POST, path, auth, Some(body)).await
    }

    pub async fn add_user(&self, name: &str, admin: bool) {
        let hash = rgs_server::auth::hash_password(PASSWORD).unwrap();
        let role = if admin { rgs_protocol::api::Role::Admin } else { rgs_protocol::api::Role::Member };
        let name = name.to_string();
        let now = self.state.now();
        self.state.db.call(move |c| rgs_server::api::accounts::create_user(c, now, &name, &hash, role)).await.unwrap();
    }

    pub async fn login(&self, name: &str) -> Auth {
        let r = self.post("/api/v1/auth/login", &Auth::None, json!({"username": name, "password": PASSWORD})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", String::from_utf8_lossy(&r.bytes));
        let cookie = r.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().to_string();
        assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict") && cookie.contains("Secure"));
        let token = cookie.split(';').next().unwrap().strip_prefix("rgs_session=").unwrap().to_string();
        Auth::Session { cookie: token, csrf: r.json()["csrf_token"].as_str().unwrap().to_string() }
    }

    /// Full pairing: device starts, user enters the code, device signs a challenge.
    pub async fn pair_device(&self, user: &Auth, name: &str) -> Device {
        let mut seed = [0u8; 32];
        rgs_server::util::random_bytes(&mut seed).unwrap();
        let key = SigningKey::from_bytes(&seed);
        let start =
            self.post("/api/v1/pairing/start", &Auth::None, json!({"device_name": name, "public_key": STANDARD.encode(key.verifying_key().to_bytes())})).await;
        assert_eq!(start.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&start.bytes));
        let code = start.json()["code"].as_str().unwrap().to_string();
        let pid = start.json()["pairing_id"].as_str().unwrap().to_string();
        let paired = self.post("/api/v1/devices/pair", user, json!({"code": code})).await;
        assert_eq!(paired.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&paired.bytes));
        let status = self.get(&format!("/api/v1/pairing/{pid}"), &Auth::None).await.json();
        assert_eq!(status["state"], "completed");
        let id = status["device_id"].as_str().unwrap().to_string();
        let token = self.device_token(&id, &key).await;
        Device { id, key, token }
    }

    pub async fn device_token(&self, id: &str, key: &SigningKey) -> String {
        let ch = self.post("/api/v1/device-auth/challenge", &Auth::None, json!({"device_id": id})).await;
        assert_eq!(ch.status, StatusCode::OK);
        let nonce = ch.json()["nonce"].as_str().unwrap().to_string();
        let sig = key.sign(&rgs_protocol::device_auth_message(id, &nonce));
        let t =
            self.post("/api/v1/device-auth/token", &Auth::None, json!({"device_id": id, "nonce": nonce, "signature": STANDARD.encode(sig.to_bytes())})).await;
        assert_eq!(t.status, StatusCode::OK, "{}", String::from_utf8_lossy(&t.bytes));
        t.json()["access_token"].as_str().unwrap().to_string()
    }

    pub async fn upload(&self, auth: &Auth, data: &[u8]) -> Resp {
        let h = Sha256Hex::of_bytes(data);
        self.raw(Method::PUT, &format!("/api/v1/blobs/{h}"), auth, Body::from(data.to_vec()), Some("application/octet-stream")).await
    }

    /// Uploads files and commits them as a unit version.
    pub async fn commit(&self, auth: &Auth, unit_key: &str, files: &[(&str, &[u8])], base: Option<i64>, on_conflict: &str) -> Resp {
        let mut entries = Vec::new();
        for (p, data) in files {
            let r = self.upload(auth, data).await;
            assert!(r.status.is_success(), "upload failed: {} {}", r.status, String::from_utf8_lossy(&r.bytes));
            entries.push(FileEntry { rel_path: (*p).into(), size: data.len() as u64, sha256: Sha256Hex::of_bytes(data) });
        }
        let manifest = UnitManifest::from_entries(entries);
        self.post(
            "/api/v1/units/commit",
            auth,
            json!({
                "unit": {"adapter": "pcsx2", "card_id": "Mcd001.ps2", "unit_key": unit_key},
                "kind": "folder_save_dir",
                "game_hint": "SLUS-00000",
                "display_name": "Test Game",
                "base_version_id": base,
                "manifest": manifest,
                "on_conflict": on_conflict,
            }),
        )
        .await
    }
}

/// Generated, deterministic test data (never real saves).
pub fn data(tag: &str, len: usize) -> Vec<u8> {
    let seed = Sha256Hex::of_bytes(tag.as_bytes());
    seed.as_str().bytes().cycle().take(len).collect()
}
