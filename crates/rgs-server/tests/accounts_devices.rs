// SPDX-License-Identifier: AGPL-3.0-or-later
//! Accounts, sessions, CSRF, pairing and device authentication.

mod common;

use axum::http::{Method, StatusCode};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn health_and_security_headers() {
    let app = TestApp::new();
    let r = app.get("/healthz", &Auth::None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "ok");
    assert_eq!(r.headers["x-frame-options"], "DENY");
    assert!(r.headers["content-security-policy"].to_str().unwrap().contains("default-src 'self'"));
    let r = app.get("/", &Auth::None).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn login_logout_and_csrf() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let bad = app.post("/api/v1/auth/login", &Auth::None, json!({"username": "alice", "password": "nope"})).await;
    assert_eq!(bad.status, StatusCode::UNAUTHORIZED);
    let unknown = app.post("/api/v1/auth/login", &Auth::None, json!({"username": "bob", "password": "nope"})).await;
    assert_eq!(unknown.code(), bad.code(), "unknown users look the same as wrong passwords");

    let s = app.login("alice").await;
    assert_eq!(app.get("/api/v1/auth/me", &s).await.json()["user"]["username"], "alice");

    // State-changing request without the CSRF token is refused.
    let Auth::Session { cookie, .. } = &s else { unreachable!() };
    let no_csrf = Auth::Session { cookie: cookie.clone(), csrf: "wrong".into() };
    let r = app.post("/api/v1/devices/pair", &no_csrf, json!({"code": "AAAA-BBBB"})).await;
    assert_eq!(r.code(), "csrf_failed");

    let r = app.post("/api/v1/auth/logout", &s, json!({})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.get("/api/v1/auth/me", &s).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn login_lockout_after_failed_attempts() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    for _ in 0..5 {
        app.post("/api/v1/auth/login", &Auth::None, json!({"username": "alice", "password": "wrong-password"})).await;
    }
    let r = app.post("/api/v1/auth/login", &Auth::None, json!({"username": "alice", "password": PASSWORD})).await;
    assert_eq!(r.code(), "locked", "even the right password is refused while locked");
    app.clock.advance(901);
    app.login("alice").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_user_management() {
    let app = TestApp::new();
    app.add_user("root", true).await;
    app.add_user("alice", false).await;
    let admin = app.login("root").await;
    let member = app.login("alice").await;
    assert_eq!(app.get("/api/v1/admin/users", &member).await.status, StatusCode::FORBIDDEN);
    let r = app.post("/api/v1/admin/users", &admin, json!({"username": "bob", "password": "short", "role": "member"})).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "password policy");
    let r = app.post("/api/v1/admin/users", &admin, json!({"username": "bob", "password": PASSWORD, "role": "member"})).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let bob = r.json()["id"].as_i64().unwrap();
    app.login("bob").await;
    let r = app.post(&format!("/api/v1/admin/users/{bob}/disabled"), &admin, json!({"disabled": true})).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = app.post("/api/v1/auth/login", &Auth::None, json!({"username": "bob", "password": PASSWORD})).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_code_is_single_use() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    app.add_user("eve", false).await;
    let alice = app.login("alice").await;
    let eve = app.login("eve").await;
    let key = SigningKey::from_bytes(&[7u8; 32]);
    let start = app
        .post("/api/v1/pairing/start", &Auth::None, json!({"device_name": "Living room PC", "public_key": STANDARD.encode(key.verifying_key().to_bytes())}))
        .await;
    let code = start.json()["code"].as_str().unwrap().to_string();
    // Lower case and without the dash is accepted.
    let typed = code.replace('-', "").to_lowercase();
    assert_eq!(app.post("/api/v1/devices/pair", &alice, json!({"code": typed})).await.status, StatusCode::CREATED);
    let again = app.post("/api/v1/devices/pair", &eve, json!({"code": code})).await;
    assert_eq!(again.code(), "invalid_code", "a used code is never accepted again");
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_code_expires() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let key = SigningKey::from_bytes(&[8u8; 32]);
    let start =
        app.post("/api/v1/pairing/start", &Auth::None, json!({"device_name": "PC", "public_key": STANDARD.encode(key.verifying_key().to_bytes())})).await;
    let code = start.json()["code"].as_str().unwrap().to_string();
    let pid = start.json()["pairing_id"].as_str().unwrap().to_string();
    app.clock.advance(601);
    assert_eq!(app.post("/api/v1/devices/pair", &alice, json!({"code": code})).await.code(), "invalid_code");
    assert_eq!(app.get(&format!("/api/v1/pairing/{pid}"), &Auth::None).await.json()["state"], "expired");
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_lockout_after_failed_codes() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let key = SigningKey::from_bytes(&[9u8; 32]);
    let start =
        app.post("/api/v1/pairing/start", &Auth::None, json!({"device_name": "PC", "public_key": STANDARD.encode(key.verifying_key().to_bytes())})).await;
    let code = start.json()["code"].as_str().unwrap().to_string();
    for _ in 0..5 {
        assert_eq!(app.post("/api/v1/devices/pair", &alice, json!({"code": "ZZZZ-ZZZZ"})).await.code(), "invalid_code");
    }
    let r = app.post("/api/v1/devices/pair", &alice, json!({"code": code})).await;
    assert_eq!(r.code(), "locked", "the right code is refused while locked");
    app.clock.advance(901);
    // Code TTL (600 s) has passed as well, so start again: the lock itself is lifted.
    let start =
        app.post("/api/v1/pairing/start", &Auth::None, json!({"device_name": "PC", "public_key": STANDARD.encode(key.verifying_key().to_bytes())})).await;
    let code = start.json()["code"].as_str().unwrap().to_string();
    assert_eq!(app.post("/api/v1/devices/pair", &alice, json!({"code": code})).await.status, StatusCode::CREATED);
}

#[tokio::test(flavor = "multi_thread")]
async fn device_auth_rejects_wrong_key_and_replayed_nonce() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;

    let ch = app.post("/api/v1/device-auth/challenge", &Auth::None, json!({"device_id": dev.id})).await;
    let nonce = ch.json()["nonce"].as_str().unwrap().to_string();
    let other = SigningKey::from_bytes(&[1u8; 32]);
    let bad_sig = other.sign(&rgs_protocol::device_auth_message(&dev.id, &nonce));
    let r = app
        .post("/api/v1/device-auth/token", &Auth::None, json!({"device_id": dev.id, "nonce": nonce, "signature": STANDARD.encode(bad_sig.to_bytes())}))
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // The nonce was consumed by the failed attempt: a correct signature now fails too.
    let good = dev.key.sign(&rgs_protocol::device_auth_message(&dev.id, &nonce));
    let r =
        app.post("/api/v1/device-auth/token", &Auth::None, json!({"device_id": dev.id, "nonce": nonce, "signature": STANDARD.encode(good.to_bytes())})).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    // Device tokens work for sync but not for browser-only actions.
    assert_eq!(app.get("/api/v1/units", &dev.auth()).await.status, StatusCode::OK);
    assert_eq!(app.get("/api/v1/devices", &dev.auth()).await.status, StatusCode::FORBIDDEN);
    // Tokens expire.
    app.clock.advance(3601);
    assert_eq!(app.get("/api/v1/units", &dev.auth()).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread")]
async fn revocation_locks_device_out_immediately() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;
    assert_eq!(app.get("/api/v1/device", &dev.auth()).await.status, StatusCode::OK);
    let r = app.call(Method::DELETE, &format!("/api/v1/devices/{}", dev.id), &alice, None).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(app.get("/api/v1/device", &dev.auth()).await.status, StatusCode::UNAUTHORIZED);
    let ch = app.post("/api/v1/device-auth/challenge", &Auth::None, json!({"device_id": dev.id})).await;
    assert_eq!(ch.status, StatusCode::UNAUTHORIZED);
    // The same key cannot be paired again.
    let r =
        app.post("/api/v1/pairing/start", &Auth::None, json!({"device_name": "PC", "public_key": STANDARD.encode(dev.key.verifying_key().to_bytes())})).await;
    assert_eq!(r.code(), "key_in_use");
}

#[tokio::test(flavor = "multi_thread")]
async fn other_users_devices_are_invisible() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    app.add_user("bob", false).await;
    let alice = app.login("alice").await;
    let bob = app.login("bob").await;
    let dev = app.pair_device(&alice, "PC").await;
    assert_eq!(app.post(&format!("/api/v1/devices/{}/confirm", dev.id), &bob, json!({})).await.status, StatusCode::NOT_FOUND);
    assert_eq!(app.call(Method::DELETE, &format!("/api/v1/devices/{}", dev.id), &bob, None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(app.get("/api/v1/devices", &bob).await.json().as_array().unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn confirmation_notice_and_expiry() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;
    let list = app.get("/api/v1/devices", &alice).await.json();
    assert_eq!(list[0]["confirmation_notice"], false);
    app.advance_days(84);
    let alice = app.login("alice").await; // browser sessions last 7 days
    let list = app.get("/api/v1/devices", &alice).await.json();
    assert_eq!(list[0]["confirmation_notice"], true, "7 days before expiry");
    app.advance_days(6);
    let alice = app.login("alice").await;
    let list = app.get("/api/v1/devices", &alice).await.json();
    assert_eq!(list[0]["confirmation_expired"], true);
    let r = app.post(&format!("/api/v1/devices/{}/confirm", dev.id), &alice, json!({})).await;
    assert_eq!(r.json()["confirmation_expired"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_log_contains_no_secrets() {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;
    let entries = app.get("/api/v1/audit", &alice).await;
    let text = String::from_utf8_lossy(&entries.bytes).to_string();
    assert!(text.contains("device.paired"));
    assert!(!text.contains(&dev.token), "no tokens in the audit log");
    assert!(!text.contains(PASSWORD));
}
