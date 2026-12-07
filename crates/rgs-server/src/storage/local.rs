// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local-disk backend. Same layout as the client's snapshot store (client ADR-0003), so the
//! directory can be read with ordinary tools:
//!
//! - `objects/sha256/<aa>/<full-hash>`: immutable blobs
//! - `tmp/`: writes in progress (same volume, so the final rename is atomic)
//!
//! Write: copy into `tmp/` → `fsync` → rename → `fsync` of the directory.
//! Also works on a mounted remote (rclone, NFS, SMB); atomicity then depends on that mount.

use super::{BlobStore, BoxFuture};
use rgs_protocol::Sha256Hex;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("objects").join("sha256"))?;
        fs::create_dir_all(root.join("tmp"))?;
        Ok(LocalStore { root })
    }

    pub fn object_path(&self, hash: &Sha256Hex) -> PathBuf {
        let h = hash.as_str();
        self.root.join("objects").join("sha256").join(&h[..2]).join(h)
    }

    fn put_blocking(&self, hash: &Sha256Hex, staged: &Path) -> io::Result<()> {
        let dest = self.object_path(hash);
        if let Ok(existing) = fs::read(&dest) {
            if &Sha256Hex::of_bytes(&existing) == hash {
                return Ok(()); // already stored and intact
            }
            tracing::warn!(blob = %hash, "replacing corrupt blob with verified upload");
        }
        let dir = dest.parent().ok_or_else(|| io::Error::other("object path has no parent"))?;
        fs::create_dir_all(dir)?;
        let tmp = self.root.join("tmp").join(format!("{}.{}.part", hash, crate::util::random_id()?));
        let result = (|| {
            fs::copy(staged, &tmp)?;
            File::open(&tmp)?.sync_all()?;
            fs::rename(&tmp, &dest)?;
            sync_dir(dir)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

impl BlobStore for LocalStore {
    fn name(&self) -> &'static str {
        "local"
    }

    fn put<'a>(&'a self, hash: &'a Sha256Hex, staged: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move { tokio::task::block_in_place(|| self.put_blocking(hash, staged)) })
    }

    fn get<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<Vec<u8>>> {
        Box::pin(async move { tokio::fs::read(self.object_path(hash)).await })
    }

    fn exists<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move { tokio::fs::try_exists(self.object_path(hash)).await })
    }

    fn delete<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            match tokio::fs::remove_file(self.object_path(hash)).await {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        })
    }

    fn health<'a>(&'a self) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let probe = self.root.join("tmp").join(format!("health.{}", crate::util::random_id()?));
            tokio::fs::write(&probe, b"ok").await?;
            tokio::fs::remove_file(&probe).await
        })
    }
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(()) // NTFS journals the rename; std cannot fsync a directory on Windows.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn local_store_passes_contract() {
        let dir = std::env::temp_dir().join(format!("rgs-local-store-{}", crate::util::random_id().unwrap()));
        let store = LocalStore::open(dir.join("blobs")).unwrap();
        super::super::contract::run_all(&store, &dir.join("staging")).await;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn corrupt_blob_is_refused_and_healed() {
        let dir = std::env::temp_dir().join(format!("rgs-local-corrupt-{}", crate::util::random_id().unwrap()));
        let store = LocalStore::open(dir.join("blobs")).unwrap();
        let staged = dir.join("s.bin");
        fs::write(&staged, b"card data").unwrap();
        let h = Sha256Hex::of_bytes(b"card data");
        store.put(&h, &staged).await.unwrap();
        fs::write(store.object_path(&h), b"card dXta").unwrap();
        let err = super::super::read_verified(&store, &h).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        store.put(&h, &staged).await.unwrap();
        assert_eq!(super::super::read_verified(&store, &h).await.unwrap(), b"card data");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
