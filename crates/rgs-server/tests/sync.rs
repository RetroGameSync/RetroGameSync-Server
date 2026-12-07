// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sync, versions, conflicts, limits, retention, export and fault injection.

mod common;

use axum::body::Body;
use axum::http::{Method, StatusCode};
use common::*;
use rgs_protocol::Sha256Hex;
use serde_json::json;
use std::io::Read;

async fn setup() -> (TestApp, Auth, Device) {
    let app = TestApp::new();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;
    (app, alice, dev)
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_verifies_hash() {
    let (app, _, dev) = setup().await;
    let wrong = Sha256Hex::of_bytes(b"something else");
    let r = app.raw(Method::PUT, &format!("/api/v1/blobs/{wrong}"), &dev.auth(), Body::from("data"), None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = app.post("/api/v1/blobs/missing", &dev.auth(), json!({"hashes": [wrong]})).await;
    assert_eq!(r.json()["missing"].as_array().unwrap().len(), 1, "nothing was stored");
    assert_eq!(std::fs::read_dir(app.dir.join("tmp")).unwrap().count(), 0, "no staging leftovers");
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_size_limit() {
    let app = TestApp::with_config(|c| c.storage.max_blob_bytes = 10);
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let r = app.upload(&alice, &data("x", 11)).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_download_and_idempotent_retry() {
    let (app, _, dev) = setup().await;
    let file = data("save-1", 5000);
    let r = app.commit(&dev.auth(), "BASLUS-00000", &[("BASLUS-00000", &file), ("icon.sys", b"icon")], None, "reject").await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", String::from_utf8_lossy(&r.bytes));
    assert_eq!(r.json()["outcome"], "created");
    let unit = r.json()["unit_id"].as_i64().unwrap();
    let v1 = r.json()["version"]["id"].as_i64().unwrap();

    // Retry of the same content (lost response): no new version.
    let r = app.commit(&dev.auth(), "BASLUS-00000", &[("BASLUS-00000", &file), ("icon.sys", b"icon")], None, "reject").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["outcome"], "unchanged");

    let got = app.get(&format!("/api/v1/units/{unit}/versions/{v1}/files/BASLUS-00000"), &dev.auth()).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.bytes, file);
    let detail = app.get(&format!("/api/v1/units/{unit}/versions/{v1}"), &dev.auth()).await.json();
    assert_eq!(detail["manifest"]["files"].as_array().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn commit_refuses_tampered_manifest_and_missing_blobs() {
    let (app, _, dev) = setup().await;
    let entry = json!({"rel_path": "a", "size": 3, "sha256": Sha256Hex::of_bytes(b"abc")});
    let body = |hash: &str| {
        json!({"unit": {"adapter": "pcsx2", "card_id": "c", "unit_key": "k"}, "kind": "raw_image", "base_version_id": null,
               "manifest": {"files": [entry.clone()], "unit_hash": hash}})
    };
    let r = app.post("/api/v1/units/commit", &dev.auth(), body(Sha256Hex::of_bytes(b"x").as_str())).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "unit hash is recomputed by the server");
    let good = rgs_protocol::UnitManifest::from_entries(vec![serde_json::from_value(entry.clone()).unwrap()]);
    let r = app.post("/api/v1/units/commit", &dev.auth(), body(good.unit_hash.as_str())).await;
    assert_eq!(r.code(), "missing_blobs");
    assert_eq!(app.get("/api/v1/units", &dev.auth()).await.json().as_array().unwrap().len(), 0, "failed commit left no unit");
}

#[tokio::test(flavor = "multi_thread")]
async fn cannot_reference_other_users_blobs() {
    let (app, _, dev) = setup().await;
    app.add_user("eve", false).await;
    let eve = app.login("eve").await;
    let secret = data("alice-secret", 100);
    app.commit(&dev.auth(), "k", &[("f", &secret)], None, "reject").await;
    // Eve knows the hash but has never uploaded the bytes.
    let h = Sha256Hex::of_bytes(&secret);
    assert_eq!(app.get(&format!("/api/v1/blobs/{h}"), &eve).await.status, StatusCode::NOT_FOUND);
    let r = app.post("/api/v1/blobs/missing", &eve, json!({"hashes": [h]})).await;
    assert_eq!(r.json()["missing"].as_array().unwrap().len(), 1, "dedup does not reveal other accounts' data");
}

#[tokio::test(flavor = "multi_thread")]
async fn conflicts_are_detected_and_both_versions_kept() {
    let (app, alice, dev_a) = setup().await;
    let dev_b = app.pair_device(&alice, "Laptop").await;
    let r = app.commit(&dev_a.auth(), "k", &[("f", b"base")], None, "reject").await;
    let base = r.json()["version"]["id"].as_i64().unwrap();
    let unit = r.json()["unit_id"].as_i64().unwrap();
    // A plays and pushes.
    let r = app.commit(&dev_a.auth(), "k", &[("f", b"from A")], Some(base), "reject").await;
    let head_a = r.json()["version"]["id"].as_i64().unwrap();
    // B played offline from the same base: rejected with the current head.
    let r = app.commit(&dev_b.auth(), "k", &[("f", b"from B")], Some(base), "reject").await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(r.json()["head"]["id"].as_i64().unwrap(), head_a);
    // B keeps both: stored next to the head, head unchanged.
    let r = app.commit(&dev_b.auth(), "k", &[("f", b"from B")], Some(base), "keep_both").await;
    assert_eq!(r.json()["outcome"], "conflict_stored");
    let conflict_v = r.json()["version"]["id"].as_i64().unwrap();
    assert_eq!(r.json()["head"]["id"].as_i64().unwrap(), head_a);
    // Identical retry does not create another version.
    let r = app.commit(&dev_b.auth(), "k", &[("f", b"from B")], Some(base), "keep_both").await;
    assert_eq!(r.json()["version"]["id"].as_i64().unwrap(), conflict_v);
    let units = app.get("/api/v1/units", &alice).await.json();
    assert_eq!(units[0]["open_conflicts"], 1);
    assert_eq!(units[0]["head"]["id"].as_i64().unwrap(), head_a);
    // The user picks B: restore creates a new head; A stays in history.
    let r = app.post(&format!("/api/v1/units/{unit}/versions/{conflict_v}/restore"), &alice, json!({})).await;
    assert_eq!(r.status, StatusCode::CREATED);
    let units = app.get("/api/v1/units", &alice).await.json();
    assert_eq!(units[0]["open_conflicts"], 0);
    assert_eq!(units[0]["version_count"], 4, "base, A, B (conflict), restored B");
    let new_head = units[0]["head"]["id"].as_i64().unwrap();
    let f = app.get(&format!("/api/v1/units/{unit}/versions/{new_head}/files/f"), &alice).await;
    assert_eq!(f.bytes, b"from B");
    let f = app.get(&format!("/api/v1/units/{unit}/versions/{head_a}/files/f"), &alice).await;
    assert_eq!(f.bytes, b"from A", "the overwritten head is still there");
}

#[tokio::test(flavor = "multi_thread")]
async fn head_cannot_be_deleted_and_soft_delete_is_recoverable() {
    let (app, alice, dev) = setup().await;
    let r = app.commit(&dev.auth(), "k", &[("f", b"1")], None, "reject").await;
    let unit = r.json()["unit_id"].as_i64().unwrap();
    let v1 = r.json()["version"]["id"].as_i64().unwrap();
    let r = app.call(Method::DELETE, &format!("/api/v1/units/{unit}/versions/{v1}"), &alice, None).await;
    assert_eq!(r.code(), "cannot_delete_head");
    let v2 = app.commit(&dev.auth(), "k", &[("f", b"2")], Some(v1), "reject").await.json()["version"]["id"].as_i64().unwrap();
    let r = app.call(Method::DELETE, &format!("/api/v1/units/{unit}/versions/{v1}"), &alice, None).await;
    assert!(r.json()["deleted_at"].is_i64());
    // Still downloadable and restorable during the grace period.
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{v1}/files/f"), &alice).await.bytes, b"1");
    let r = app.post(&format!("/api/v1/units/{unit}/versions/{v1}/undelete"), &alice, json!({})).await;
    assert!(r.json()["deleted_at"].is_null());
    let _ = v2;
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_stop_only_uploads() {
    let app = TestApp::with_config(|c| c.limits.max_bytes = Some(100));
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let dev = app.pair_device(&alice, "PC").await;
    let r = app.commit(&dev.auth(), "k", &[("f", &data("a", 60))], None, "reject").await;
    let unit = r.json()["unit_id"].as_i64().unwrap();
    let v1 = r.json()["version"]["id"].as_i64().unwrap();
    let r = app.commit(&dev.auth(), "k", &[("f", &data("b", 30))], Some(v1), "reject").await;
    let v2 = r.json()["version"]["id"].as_i64().unwrap();
    // Next upload would exceed 100 bytes.
    let r = app.upload(&dev.auth(), &data("c", 20)).await;
    assert_eq!(r.code(), "upload_limit_reached");
    let usage = app.get("/api/v1/usage", &alice).await.json();
    assert_eq!(usage["uploads_allowed"], true, "90 of 100 bytes: a 1-byte upload still fits");
    // Everything else keeps working.
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{v1}/files/f"), &dev.auth()).await.bytes, data("a", 60));
    let r = app.post(&format!("/api/v1/units/{unit}/versions/{v1}/restore"), &dev.auth(), json!({})).await;
    assert_eq!(r.status, StatusCode::CREATED, "restore is not an upload");
    assert_eq!(app.post(&format!("/api/v1/units/{unit}/versions/{v2}/pin"), &alice, json!({"pinned": true})).await.status, StatusCode::OK);
    assert_eq!(app.get("/api/v1/export", &alice).await.status, StatusCode::OK);
    assert_eq!(app.get("/api/v1/units", &dev.auth()).await.status, StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn version_limit_stops_new_versions_only() {
    let app = TestApp::with_config(|c| c.limits.max_versions = Some(1));
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let r = app.commit(&alice, "k", &[("f", b"1")], None, "reject").await;
    let v1 = r.json()["version"]["id"].as_i64().unwrap();
    let r = app.commit(&alice, "k", &[("f", b"2")], Some(v1), "reject").await;
    assert_eq!(r.code(), "upload_limit_reached");
    let units = app.get("/api/v1/units", &alice).await.json();
    assert_eq!(units[0]["version_count"], 1, "rejected commit stored nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn retention_preview_apply_and_purge() {
    let (app, alice, _dev) = setup().await;
    let mut base = None;
    let mut ids = Vec::new();
    for i in 0..5 {
        let r = app.commit(&alice, "k", &[("f", &data(&format!("v{i}"), 10))], base, "reject").await;
        let id = r.json()["version"]["id"].as_i64().unwrap();
        ids.push(id);
        base = Some(id);
        app.advance_days(1);
    }
    let unit = app.get("/api/v1/units", &alice).await.json()[0]["id"].as_i64().unwrap();
    app.post(&format!("/api/v1/units/{unit}/versions/{}/pin", ids[0]), &alice, json!({"pinned": true})).await;

    let change = json!({"unit_id": null, "policy": {"keep_last": 1, "keep_days": 0}});
    let preview = app.post("/api/v1/retention/preview", &alice, change.clone()).await.json();
    assert_eq!(preview["versions_to_delete"], 3, "v1 pinned, v5 newest");
    assert_eq!(preview["bytes_freed_estimate"], 30);
    // Preview changed nothing.
    assert_eq!(
        app.get(&format!("/api/v1/units/{unit}/versions"), &alice).await.json().as_array().unwrap().iter().filter(|v| v["deleted_at"].is_null()).count(),
        5
    );
    let applied = app.post("/api/v1/retention/apply", &alice, change).await.json();
    assert_eq!(applied["version_ids"], preview["version_ids"]);
    let versions = app.get(&format!("/api/v1/units/{unit}/versions"), &alice).await.json();
    let live: Vec<i64> = versions.as_array().unwrap().iter().filter(|v| v["deleted_at"].is_null()).map(|v| v["id"].as_i64().unwrap()).collect();
    assert_eq!(live, vec![ids[4], ids[0]]);

    // Cleanup purges only after the grace period, and then garbage-collects the blobs.
    let r = rgs_server::maintenance::run_cleanup(&app.state).await.unwrap();
    assert_eq!(r.purged, 0);
    app.advance_days(31);
    let r = rgs_server::maintenance::run_cleanup(&app.state).await.unwrap();
    assert_eq!(r.purged, 3);
    let alice = app.login("alice").await;
    assert_eq!(r.blobs_removed, 3);
    let versions = app.get(&format!("/api/v1/units/{unit}/versions"), &alice).await.json();
    assert_eq!(versions.as_array().unwrap().len(), 2);
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{}/files/f", ids[4]), &alice).await.bytes, data("v4", 10));
}

#[tokio::test(flavor = "multi_thread")]
async fn automatic_cleanup_never_deletes_newest_version() {
    let app = TestApp::with_config(|c| {
        c.retention.keep_last = 0;
        c.retention.keep_days = 0;
    });
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    app.commit(&alice, "only", &[("f", b"precious")], None, "reject").await;
    app.advance_days(10_000);
    for _ in 0..3 {
        rgs_server::maintenance::run_cleanup(&app.state).await.unwrap();
        app.advance_days(100);
    }
    let alice = app.login("alice").await;
    let units = app.get("/api/v1/units", &alice).await.json();
    let unit = units[0]["id"].as_i64().unwrap();
    let head = units[0]["head"]["id"].as_i64().unwrap();
    assert!(units[0]["head"]["deleted_at"].is_null());
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{head}/files/f"), &alice).await.bytes, b"precious");
}

#[tokio::test(flavor = "multi_thread")]
async fn orphan_uploads_are_collected_after_grace() {
    let (app, _, dev) = setup().await;
    let r = app.upload(&dev.auth(), b"uploaded but never committed").await;
    assert_eq!(r.status, StatusCode::CREATED);
    assert_eq!(rgs_server::maintenance::run_cleanup(&app.state).await.unwrap().blobs_removed, 0, "may be mid-commit");
    app.advance_days(2);
    assert_eq!(rgs_server::maintenance::run_cleanup(&app.state).await.unwrap().blobs_removed, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn export_is_readable_without_the_server() {
    let (app, alice, dev) = setup().await;
    let r = app.commit(&dev.auth(), "BASLUS-1", &[("BASLUS-1", &data("e1", 100)), ("sub/icon.sys", b"ico")], None, "reject").await;
    let v1 = r.json()["version"]["id"].as_i64().unwrap();
    app.commit(&dev.auth(), "BASLUS-1", &[("BASLUS-1", &data("e2", 100)), ("sub/icon.sys", b"ico")], Some(v1), "reject").await;
    let r = app.get("/api/v1/export", &alice).await;
    assert_eq!(r.status, StatusCode::OK);
    let mut archive = tar::Archive::new(&r.bytes[..]);
    let mut names = Vec::new();
    let mut index = String::new();
    for e in archive.entries().unwrap() {
        let mut e = e.unwrap();
        let name = e.path().unwrap().to_string_lossy().to_string();
        if name.ends_with("index.json") {
            e.read_to_string(&mut index).unwrap();
        }
        names.push(name);
    }
    assert!(names.iter().any(|n| n.ends_with("README.txt")));
    assert!(names.iter().any(|n| n.ends_with(&format!(
        "blobs/sha256/{}/{}",
        &Sha256Hex::of_bytes(&data("e1", 100)).as_str()[..2],
        Sha256Hex::of_bytes(&data("e1", 100))
    ))));
    assert!(names.iter().any(|n| n.ends_with("/v1/BASLUS-1")));
    assert!(names.iter().any(|n| n.ends_with("/v2/sub/icon.sys")));
    let index: serde_json::Value = serde_json::from_str(&index).unwrap();
    assert_eq!(index["format"], "retrogamesync-export");
    assert_eq!(index["units"][0]["versions"].as_array().unwrap().len(), 2);
    // Shared blob stored once.
    assert_eq!(names.iter().filter(|n| n.contains(&Sha256Hex::of_bytes(b"ico").to_string())).count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn corrupt_blob_is_never_served() {
    let (app, alice, dev) = setup().await;
    let r = app.commit(&dev.auth(), "k", &[("f", b"good bytes")], None, "reject").await;
    let unit = r.json()["unit_id"].as_i64().unwrap();
    let v = r.json()["version"]["id"].as_i64().unwrap();
    let h = Sha256Hex::of_bytes(b"good bytes");
    let path = app.dir.join("blobs/objects/sha256").join(&h.as_str()[..2]).join(h.as_str());
    std::fs::write(&path, b"bad! bytes").unwrap();
    let r = app.get(&format!("/api/v1/units/{unit}/versions/{v}/files/f"), &alice).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_ne!(r.bytes, b"bad! bytes");
    // Re-uploading the right bytes heals the store (upload is idempotent per account → via another account).
    app.add_user("bob", false).await;
    let bob = app.login("bob").await;
    app.upload(&bob, b"good bytes").await;
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{v}/files/f"), &alice).await.bytes, b"good bytes");
}

// ---------- fault injection ----------

use rgs_server::storage::{BlobStore, BoxFuture};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Wraps the real local store and fails `put` / `delete` on demand.
struct FaultyStore {
    inner: rgs_server::storage::local::LocalStore,
    fail_put: AtomicBool,
    fail_delete: AtomicBool,
}

impl BlobStore for FaultyStore {
    fn name(&self) -> &'static str {
        "faulty"
    }
    fn put<'a>(&'a self, hash: &'a Sha256Hex, staged: &'a std::path::Path) -> BoxFuture<'a, std::io::Result<()>> {
        if self.fail_put.load(Ordering::SeqCst) {
            return Box::pin(async { Err(std::io::Error::other("injected: disk full")) });
        }
        self.inner.put(hash, staged)
    }
    fn get<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, std::io::Result<Vec<u8>>> {
        self.inner.get(hash)
    }
    fn exists<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, std::io::Result<bool>> {
        self.inner.exists(hash)
    }
    fn delete<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, std::io::Result<()>> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Box::pin(async { Err(std::io::Error::other("injected: remote unreachable")) });
        }
        self.inner.delete(hash)
    }
    fn health<'a>(&'a self) -> BoxFuture<'a, std::io::Result<()>> {
        self.inner.health()
    }
}

fn faulty_app() -> (TestApp, Arc<FaultyStore>) {
    let mut app = TestApp::new();
    let store = Arc::new(FaultyStore {
        inner: rgs_server::storage::local::LocalStore::open(app.dir.join("faulty-blobs")).unwrap(),
        fail_put: AtomicBool::new(false),
        fail_delete: AtomicBool::new(false),
    });
    app.state.store = store.clone();
    app.router = rgs_server::api::router(app.state.clone());
    (app, store)
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_storage_write_records_nothing() {
    let (app, store) = faulty_app();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    store.fail_put.store(true, Ordering::SeqCst);
    let r = app.upload(&alice, b"will not be stored").await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    let h = Sha256Hex::of_bytes(b"will not be stored");
    assert_eq!(app.post("/api/v1/blobs/missing", &alice, json!({"hashes": [h]})).await.json()["missing"].as_array().unwrap().len(), 1);
    assert_eq!(std::fs::read_dir(app.dir.join("tmp")).unwrap().count(), 0);
    // A commit cannot reference it, so no version can point at missing data.
    let entry = rgs_protocol::FileEntry { rel_path: "f".into(), size: 18, sha256: h };
    let m = rgs_protocol::UnitManifest::from_entries(vec![entry]);
    let r = app
        .post(
            "/api/v1/units/commit",
            &alice,
            json!({"unit": {"adapter": "a", "card_id": "c", "unit_key": "k"}, "kind": "raw_image", "base_version_id": null, "manifest": m}),
        )
        .await;
    assert_eq!(r.code(), "missing_blobs");
    // After recovery the same upload succeeds.
    store.fail_put.store(false, Ordering::SeqCst);
    assert_eq!(app.upload(&alice, b"will not be stored").await.status, StatusCode::CREATED);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_blob_delete_during_cleanup_is_harmless() {
    let (app, store) = faulty_app();
    app.add_user("alice", false).await;
    let alice = app.login("alice").await;
    let r = app.commit(&alice, "k", &[("f", b"old")], None, "reject").await;
    let v1 = r.json()["version"]["id"].as_i64().unwrap();
    let unit = r.json()["unit_id"].as_i64().unwrap();
    app.commit(&alice, "k", &[("f", b"new")], Some(v1), "reject").await;
    app.call(Method::DELETE, &format!("/api/v1/units/{unit}/versions/{v1}"), &alice, None).await;
    app.advance_days(40);
    store.fail_delete.store(true, Ordering::SeqCst);
    let r = rgs_server::maintenance::run_cleanup(&app.state).await.unwrap();
    assert_eq!(r.purged, 1);
    // A second run does not fail on the leftover file, and the head is intact.
    rgs_server::maintenance::run_cleanup(&app.state).await.unwrap();
    let alice = app.login("alice").await;
    let units = app.get("/api/v1/units", &alice).await.json();
    let head = units[0]["head"]["id"].as_i64().unwrap();
    assert_eq!(app.get(&format!("/api/v1/units/{unit}/versions/{head}/files/f"), &alice).await.bytes, b"new");
}
