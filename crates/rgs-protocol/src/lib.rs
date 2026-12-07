// SPDX-License-Identifier: AGPL-3.0-or-later
//! Wire types of the RetroGameSync sync API (`/api/v1`).
//!
//! This crate is shared by the server and the device agent / CLI. It deliberately contains no
//! emulator knowledge: a save unit is an opaque set of files identified by
//! `(adapter, card_id, unit_key)`, exactly as the client's `rgs-adapter-api::SaveUnit`.
//!
//! The unit hash ([`UnitManifest::from_entries`]) is byte-for-byte the same canonical form as the
//! client's `rgs-core::manifest::UnitManifest`, so a manifest hashed on a device and re-hashed on the
//! server yields the same value.

pub mod api;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Lower-case hex SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Sha256Hex(String);

impl Sha256Hex {
    pub fn from_digest(bytes: &[u8]) -> Self {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            s.push(char::from(HEX[usize::from(b >> 4)]));
            s.push(char::from(HEX[usize::from(b & 0x0f)]));
        }
        Sha256Hex(s)
    }

    pub fn of_bytes(data: &[u8]) -> Self {
        Self::from_digest(&Sha256::digest(data))
    }

    /// Parses a 64-character lower-case hex digest.
    pub fn parse(s: &str) -> Option<Self> {
        (s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then(|| Sha256Hex(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

const HEX: &[u8; 16] = b"0123456789abcdef";

impl fmt::Display for Sha256Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Sha256Hex> for String {
    fn from(h: Sha256Hex) -> String {
        h.0
    }
}

impl TryFrom<String> for Sha256Hex {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Sha256Hex::parse(&s).ok_or_else(|| "invalid SHA-256 hex digest".to_string())
    }
}

/// One file of a unit version. `sha256` names the blob holding the file's exact bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub rel_path: String,
    pub size: u64,
    pub sha256: Sha256Hex,
}

/// The content identity of one unit version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitManifest {
    pub files: Vec<FileEntry>,
    pub unit_hash: Sha256Hex,
}

/// Why a manifest received from a peer is not acceptable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    TooManyFiles { max: usize },
    InvalidPath(String),
    DuplicatePath(String),
    HashMismatch { claimed: Sha256Hex, computed: Sha256Hex },
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::TooManyFiles { max } => write!(f, "manifest lists more than {max} files"),
            ManifestError::InvalidPath(p) => write!(f, "invalid relative path {p:?}"),
            ManifestError::DuplicatePath(p) => write!(f, "path {p:?} is listed twice"),
            ManifestError::HashMismatch { claimed, computed } => write!(f, "unit hash mismatch: claimed {claimed}, computed {computed}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Upper bound for files in one unit (a PS2 folder save has a handful; this only stops abuse).
pub const MAX_FILES_PER_UNIT: usize = 4096;

impl UnitManifest {
    /// Builds a manifest from hashed entries (sorted internally). Same canonical form as the client:
    /// SHA-256 over `path \0 size \0 sha256 \n` lines in byte-wise sorted path order.
    pub fn from_entries(mut files: Vec<FileEntry>) -> Self {
        files.sort_by(|a, b| a.rel_path.as_bytes().cmp(b.rel_path.as_bytes()));
        let unit_hash = canonical_hash(&files);
        UnitManifest { files, unit_hash }
    }

    /// Checks a manifest received over the wire: path rules, no duplicates, and that `unit_hash`
    /// matches the files. Returns the normalised (sorted) manifest.
    pub fn validated(self) -> Result<UnitManifest, ManifestError> {
        if self.files.len() > MAX_FILES_PER_UNIT {
            return Err(ManifestError::TooManyFiles { max: MAX_FILES_PER_UNIT });
        }
        for f in &self.files {
            if !is_valid_rel_path(&f.rel_path) {
                return Err(ManifestError::InvalidPath(f.rel_path.clone()));
            }
        }
        let claimed = self.unit_hash.clone();
        let normalised = UnitManifest::from_entries(self.files);
        for pair in normalised.files.windows(2) {
            if pair[0].rel_path == pair[1].rel_path {
                return Err(ManifestError::DuplicatePath(pair[0].rel_path.clone()));
            }
        }
        if normalised.unit_hash != claimed {
            return Err(ManifestError::HashMismatch { claimed, computed: normalised.unit_hash });
        }
        Ok(normalised)
    }

    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

fn canonical_hash(sorted: &[FileEntry]) -> Sha256Hex {
    let mut canon = Vec::new();
    for f in sorted {
        canon.extend_from_slice(f.rel_path.as_bytes());
        canon.push(0);
        canon.extend_from_slice(f.size.to_string().as_bytes());
        canon.push(0);
        canon.extend_from_slice(f.sha256.as_str().as_bytes());
        canon.push(b'\n');
    }
    Sha256Hex::of_bytes(&canon)
}

/// A relative path with `/` separators that cannot escape its unit directory on any OS.
pub fn is_valid_rel_path(p: &str) -> bool {
    if p.is_empty() || p.len() > 1024 || p.starts_with('/') {
        return false;
    }
    if p.chars().any(|c| c == '\\' || c == ':' || c.is_control()) {
        return false;
    }
    p.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Identifies a save unit within one user's account. Opaque to the server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UnitId {
    /// Adapter id, e.g. `"pcsx2"`.
    pub adapter: String,
    /// Card identifier within the adapter, e.g. the card file name.
    pub card_id: String,
    /// Unit identifier within the card, e.g. the save directory name.
    pub unit_key: String,
}

impl UnitId {
    /// Each part must be 1..=255 bytes without control characters.
    pub fn is_valid(&self) -> bool {
        [&self.adapter, &self.card_id, &self.unit_key].iter().all(|s| !s.is_empty() && s.len() <= 255 && !s.chars().any(char::is_control))
    }
}

/// Message a device signs with its Ed25519 key to obtain an access token.
/// Domain-separated so a signature can never be reused for anything else.
pub fn device_auth_message(device_id: &str, nonce: &str) -> Vec<u8> {
    format!("retrogamesync-device-auth-v1\n{device_id}\n{nonce}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(p: &str, data: &[u8]) -> FileEntry {
        FileEntry { rel_path: p.into(), size: data.len() as u64, sha256: Sha256Hex::of_bytes(data) }
    }

    #[test]
    fn known_vector() {
        assert_eq!(Sha256Hex::of_bytes(b"abc").as_str(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    /// Pins the canonical form so it cannot drift from the client's `rgs-core::manifest`.
    #[test]
    fn canonical_form_is_stable() {
        let m = UnitManifest::from_entries(vec![e("b.bin", b"2"), e("a.bin", b"1")]);
        let expected = Sha256Hex::of_bytes(format!("a.bin\x001\x00{}\nb.bin\x001\x00{}\n", Sha256Hex::of_bytes(b"1"), Sha256Hex::of_bytes(b"2")).as_bytes());
        assert_eq!(m.unit_hash, expected);
        assert_eq!(m.files[0].rel_path, "a.bin");
    }

    #[test]
    fn validated_accepts_unsorted_and_rejects_tampering() {
        let good = UnitManifest::from_entries(vec![e("x", b"1"), e("y", b"2")]);
        let mut shuffled = good.clone();
        shuffled.files.reverse();
        assert_eq!(shuffled.validated().unwrap(), good);

        let mut bad = good.clone();
        bad.files[0].size = 99;
        assert!(matches!(bad.validated(), Err(ManifestError::HashMismatch { .. })));
    }

    #[test]
    fn validated_rejects_bad_paths_and_duplicates() {
        for p in ["", "/abs", "../x", "a/../b", "a\\b", "C:x", "a//b", "./a", "a\0"] {
            let m = UnitManifest::from_entries(vec![e(p, b"1")]);
            assert!(matches!(m.validated(), Err(ManifestError::InvalidPath(_))), "{p:?} must be rejected");
        }
        let m = UnitManifest::from_entries(vec![e("a", b"1"), e("a", b"1")]);
        assert!(matches!(m.validated(), Err(ManifestError::DuplicatePath(_))));
    }

    #[test]
    fn serde_round_trip_rejects_bad_hash() {
        let json = r#"{"rel_path":"a","size":1,"sha256":"XYZ"}"#;
        assert!(serde_json::from_str::<FileEntry>(json).is_err());
    }

    #[test]
    fn unit_id_validation() {
        let ok = UnitId { adapter: "pcsx2".into(), card_id: "Mcd001.ps2".into(), unit_key: "BESLES-12345".into() };
        assert!(ok.is_valid());
        let bad = UnitId { adapter: String::new(), ..ok.clone() };
        assert!(!bad.is_valid());
    }
}
