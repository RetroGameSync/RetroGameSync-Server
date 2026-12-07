// SPDX-License-Identifier: AGPL-3.0-or-later
//! Storage backends for save blobs.
//!
//! Every backend implements [`BlobStore`]. Sync logic only talks to this trait, so adding a backend
//! (S3, WebDAV, …) never touches it. Every backend must pass [`contract::run_all`].
//!
//! Blobs are content-addressed: the name is the SHA-256 of the exact bytes. The server verifies the
//! hash on every upload (before `put`) and on every read ([`read_verified`]).

#[cfg(test)]
pub mod contract;
pub mod local;

use rgs_protocol::Sha256Hex;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait BlobStore: Send + Sync {
    /// Short name for logs and the health endpoint.
    fn name(&self) -> &'static str;

    /// Stores the file at `staged`, whose content the caller has already verified to hash to `hash`.
    /// Must be atomic: afterwards the blob is either absent or complete. Idempotent.
    /// The backend must not move or delete `staged`; the caller cleans it up.
    fn put<'a>(&'a self, hash: &'a Sha256Hex, staged: &'a Path) -> BoxFuture<'a, io::Result<()>>;

    /// Returns the stored bytes. `NotFound` if absent. Callers use [`read_verified`].
    fn get<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<Vec<u8>>>;

    fn exists<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<bool>>;

    /// Removes a blob. Deleting an absent blob is not an error. Only the garbage collector calls this,
    /// and only for blobs no version references.
    fn delete<'a>(&'a self, hash: &'a Sha256Hex) -> BoxFuture<'a, io::Result<()>>;

    /// Cheap check that the backend is reachable and writable.
    fn health<'a>(&'a self) -> BoxFuture<'a, io::Result<()>>;
}

/// Reads a blob and refuses it if the bytes do not match the name ("verify before use").
pub async fn read_verified(store: &dyn BlobStore, hash: &Sha256Hex) -> io::Result<Vec<u8>> {
    let data = store.get(hash).await?;
    let actual = Sha256Hex::of_bytes(&data);
    if &actual != hash {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("blob {hash} is corrupt in storage")));
    }
    Ok(data)
}
