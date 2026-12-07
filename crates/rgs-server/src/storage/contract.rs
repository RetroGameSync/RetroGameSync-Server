// SPDX-License-Identifier: AGPL-3.0-or-later
//! Contract tests every [`BlobStore`] must pass. Call [`run_all`] from the backend's own tests.
//! Uses generated data only, never real saves.

use super::{read_verified, BlobStore};
use rgs_protocol::Sha256Hex;
use std::path::Path;

/// Runs every contract check. Panics on the first violation.
pub async fn run_all(store: &dyn BlobStore, staging_dir: &Path) {
    std::fs::create_dir_all(staging_dir).expect("staging dir");
    put_get_roundtrip(store, staging_dir).await;
    put_is_idempotent(store, staging_dir).await;
    missing_blob(store).await;
    delete_is_idempotent(store, staging_dir).await;
    empty_and_large_blobs(store, staging_dir).await;
    staged_file_is_left_alone(store, staging_dir).await;
    store.health().await.expect("health");
}

fn stage(dir: &Path, name: &str, data: &[u8]) -> (Sha256Hex, std::path::PathBuf) {
    let p = dir.join(name);
    std::fs::write(&p, data).expect("write staged");
    (Sha256Hex::of_bytes(data), p)
}

async fn put_get_roundtrip(store: &dyn BlobStore, dir: &Path) {
    let (h, p) = stage(dir, "a", b"contract: round trip");
    assert!(!store.exists(&h).await.unwrap());
    store.put(&h, &p).await.unwrap();
    assert!(store.exists(&h).await.unwrap());
    assert_eq!(read_verified(store, &h).await.unwrap(), b"contract: round trip");
}

async fn put_is_idempotent(store: &dyn BlobStore, dir: &Path) {
    let (h, p) = stage(dir, "b", b"contract: idempotent");
    store.put(&h, &p).await.unwrap();
    store.put(&h, &p).await.unwrap();
    assert_eq!(read_verified(store, &h).await.unwrap(), b"contract: idempotent");
}

async fn missing_blob(store: &dyn BlobStore) {
    let h = Sha256Hex::of_bytes(b"contract: never stored");
    assert!(!store.exists(&h).await.unwrap());
    let err = store.get(&h).await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

async fn delete_is_idempotent(store: &dyn BlobStore, dir: &Path) {
    let (h, p) = stage(dir, "c", b"contract: delete");
    store.put(&h, &p).await.unwrap();
    store.delete(&h).await.unwrap();
    assert!(!store.exists(&h).await.unwrap());
    store.delete(&h).await.unwrap();
}

async fn empty_and_large_blobs(store: &dyn BlobStore, dir: &Path) {
    let (h, p) = stage(dir, "empty", b"");
    store.put(&h, &p).await.unwrap();
    assert!(read_verified(store, &h).await.unwrap().is_empty());
    // 8 MiB + 1: a full PS2 card image plus one byte, generated pattern.
    let big: Vec<u8> = (0..(8 * 1024 * 1024 + 1)).map(|i: u32| (i % 251) as u8).collect();
    let (h, p) = stage(dir, "big", &big);
    store.put(&h, &p).await.unwrap();
    assert_eq!(read_verified(store, &h).await.unwrap(), big);
}

async fn staged_file_is_left_alone(store: &dyn BlobStore, dir: &Path) {
    let (h, p) = stage(dir, "d", b"contract: staged");
    store.put(&h, &p).await.unwrap();
    assert!(p.exists(), "backend must not consume the staged file");
}
