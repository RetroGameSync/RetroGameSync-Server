// SPDX-License-Identifier: AGPL-3.0-or-later
//! Remote launch: off by default, device-side opt-in, allowlist only, paused after confirmation expiry.

mod common;

use axum::http::{Method, StatusCode};
use common::*;
use serde_json::json;

async fn setup() -> (TestApp, Auth, Device) {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "Living room PC").await;
    let r =
        app.call(Method::PUT, "/api/v1/device/launchables", &dev.auth(), Some(json!({"entries": [{"entry_id": "game-1", "display_name": "Some Game"}]}))).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    (app, alice, dev)
}

fn launch_path(dev: &Device) -> String {
    format!("/api/v1/devices/{}/launch", dev.id)
}

#[tokio::test(flavor = "multi_thread")]
async fn off_by_default_and_only_the_device_can_enable_it() {
    let (app, alice, dev) = setup().await;
    let r = app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await;
    assert_eq!(r.code(), "remote_launch_disabled");
    // The browser session cannot switch it on.
    let r = app.call(Method::PUT, "/api/v1/device/settings", &alice, Some(json!({"remote_launch_enabled": true}))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // The device can.
    let r = app.call(Method::PUT, "/api/v1/device/settings", &dev.auth(), Some(json!({"remote_launch_enabled": true}))).await;
    assert_eq!(r.json()["remote_launch_enabled"], true);
    // The web can switch it off again.
    let r = app.post(&format!("/api/v1/devices/{}/remote-launch/disable", dev.id), &alice, json!({})).await;
    assert_eq!(r.json()["remote_launch_enabled"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn allowlist_only_and_full_round_trip_is_audited() {
    let (app, alice, dev) = setup().await;
    app.call(Method::PUT, "/api/v1/device/settings", &dev.auth(), Some(json!({"remote_launch_enabled": true}))).await;
    let r = app.post(&launch_path(&dev), &alice, json!({"entry_id": "C:\\Windows\\system32\\cmd.exe"})).await;
    assert_eq!(r.code(), "not_in_allowlist");
    // Unknown fields such as a command are rejected outright? They are ignored by serde; the only
    // thing forwarded is the entry id, verified against the device's list.
    let r = app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1", "command": "rm -rf /"})).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let req_id = r.json()["id"].as_str().unwrap().to_string();
    assert!(!String::from_utf8_lossy(&r.bytes).contains("rm -rf"));
    // Only one pending at a time.
    assert_eq!(app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await.code(), "launch_pending");

    let inbox = app.get("/api/v1/device/launch-requests", &dev.auth()).await.json();
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    assert_eq!(inbox[0]["entry_id"], "game-1");
    assert_eq!(app.get("/api/v1/device/launch-requests", &dev.auth()).await.json().as_array().unwrap().len(), 0, "delivered once");
    let r = app.post(&format!("/api/v1/device/launch-requests/{req_id}/result"), &dev.auth(), json!({"status": "started"})).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let audit = String::from_utf8_lossy(&app.get("/api/v1/audit", &alice).await.bytes).to_string();
    for action in ["launch.requested", "launch.delivered", "launch.started", "device.remote_launch_enabled"] {
        assert!(audit.contains(action), "audit log misses {action}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn requests_expire() {
    let (app, alice, dev) = setup().await;
    app.call(Method::PUT, "/api/v1/device/settings", &dev.auth(), Some(json!({"remote_launch_enabled": true}))).await;
    app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await;
    app.clock.advance(121);
    let token = app.device_token(&dev.id, &dev.key).await;
    assert_eq!(app.get("/api/v1/device/launch-requests", &Auth::Device(token)).await.json().as_array().unwrap().len(), 0);
    let list = app.get("/api/v1/launch-requests", &alice).await.json();
    assert_eq!(list[0]["status"], "expired");
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_confirmation_pauses_launch_but_not_sync() {
    let (app, _alice, dev) = setup().await;
    app.call(Method::PUT, "/api/v1/device/settings", &dev.auth(), Some(json!({"remote_launch_enabled": true}))).await;
    app.advance_days(91);
    let alice = app.login("alice").await;
    let token = Auth::Device(app.device_token(&dev.id, &dev.key).await);
    let r = app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await;
    assert_eq!(r.code(), "device_confirmation_expired");
    // Sync and backup keep running.
    let r = app.commit(&token, "k", &[("f", b"still syncing")], None, "reject").await;
    assert_eq!(r.status, StatusCode::CREATED);
    // Re-confirm: launch works again.
    app.post(&format!("/api/v1/devices/{}/confirm", dev.id), &alice, json!({})).await;
    assert_eq!(app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await.status, StatusCode::CREATED);
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_device_gets_nothing() {
    let (app, alice, dev) = setup().await;
    app.call(Method::PUT, "/api/v1/device/settings", &dev.auth(), Some(json!({"remote_launch_enabled": true}))).await;
    app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await;
    app.call(Method::DELETE, &format!("/api/v1/devices/{}", dev.id), &alice, None).await;
    assert_eq!(app.get("/api/v1/device/launch-requests", &dev.auth()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(app.post(&launch_path(&dev), &alice, json!({"entry_id": "game-1"})).await.status, StatusCode::NOT_FOUND);
}
