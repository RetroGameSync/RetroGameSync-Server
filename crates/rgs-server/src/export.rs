// SPDX-License-Identifier: AGPL-3.0-or-later
//! Full export of one account in an open format (docs/storage-format.md), readable without this
//! software: a plain tar archive with
//!
//! - `retrogamesync-export/README.txt`
//! - `retrogamesync-export/index.json`: units, versions and manifests
//! - `retrogamesync-export/blobs/sha256/<aa>/<hash>`: every file version, named by its SHA-256
//! - `retrogamesync-export/units/<unit>/v<seq>/<path>`: hard links into `blobs/`, i.e. every version
//!   as an ordinary folder tree
//!
//! Soft-deleted versions are included and flagged. Exports never depend on limits.

use crate::api::sync::{list_unit_summaries, load_files, version_from_row, VERSION_COLUMNS};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::storage::read_verified;
use rgs_protocol::api::{UnitSummary, VersionInfo};
use rgs_protocol::{FileEntry, Sha256Hex};
use serde::Serialize;
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;

pub const ROOT: &str = "retrogamesync-export";

#[derive(Serialize)]
struct Index {
    format: &'static str,
    format_version: u32,
    exported_at: i64,
    username: String,
    units: Vec<UnitExport>,
}

#[derive(Serialize)]
struct UnitExport {
    #[serde(flatten)]
    summary: UnitSummary,
    folder: String,
    versions: Vec<VersionExport>,
}

#[derive(Serialize)]
struct VersionExport {
    #[serde(flatten)]
    info: VersionInfo,
    files: Vec<FileEntry>,
}

const README: &str = "RetroGameSync export\n\
=====================\n\n\
index.json   lists every save unit, its versions and the files of each version (path, size, SHA-256).\n\
blobs/       holds each distinct file once, at blobs/sha256/<first two hex chars>/<sha256>.\n\
units/       shows every version as a normal folder: units/<unit>/v<version number>/<files>.\n\
             These entries are hard links to blobs/ (no extra space once extracted).\n\n\
Check a file: sha256sum <file> must print the hash in its blob name / in index.json.\n\
'deleted_at' set = the version was soft-deleted on the server but is still included here.\n\
The format is documented in docs/storage-format.md of RetroGameSync-Server.\n";

fn safe_component(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        "_".into()
    } else {
        trimmed.chars().take(80).collect()
    }
}

fn header_for(size: u64, kind: tar::EntryType) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_size(size);
    h.set_mode(0o644);
    h.set_entry_type(kind);
    h.set_mtime(0);
    h
}

/// Writes the export of `user_id` to `dest` (must not exist).
pub async fn write_export(st: &AppState, user_id: i64, dest: &Path) -> ApiResult<()> {
    let now = st.now();
    let (username, units) = st
        .db
        .call(move |c| -> ApiResult<(String, Vec<UnitExport>)> {
            let username: String = c.query_row("SELECT username FROM users WHERE id = ?1", [user_id], |r| r.get(0))?;
            let mut out = Vec::new();
            for summary in list_unit_summaries(c, user_id)? {
                let mut s = c.prepare(&format!("SELECT {VERSION_COLUMNS} FROM versions WHERE unit_id = ?1 ORDER BY seq"))?;
                let infos = s.query_map([summary.id], version_from_row)?.collect::<Result<Vec<_>, _>>()?;
                let mut versions = Vec::new();
                for info in infos {
                    let mut files = load_files(c, info.id)?;
                    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
                    versions.push(VersionExport { info, files });
                }
                let folder = format!(
                    "{}_{}_{}_{}",
                    summary.id,
                    safe_component(&summary.unit.adapter),
                    safe_component(&summary.unit.card_id),
                    safe_component(&summary.unit.unit_key)
                );
                out.push(UnitExport { summary, folder, versions });
            }
            Ok((username, out))
        })
        .await?;

    let file = File::options().write(true).create_new(true).open(dest)?;
    let mut tar = tar::Builder::new(file);
    let index = Index { format: "retrogamesync-export", format_version: 1, exported_at: now, username, units };
    let json = serde_json::to_vec_pretty(&index).map_err(ApiError::internal)?;
    let append = |tar: &mut tar::Builder<File>, path: &str, data: &[u8]| -> ApiResult<()> {
        let mut h = header_for(data.len() as u64, tar::EntryType::Regular);
        tokio::task::block_in_place(|| tar.append_data(&mut h, path, data))?;
        Ok(())
    };
    append(&mut tar, &format!("{ROOT}/README.txt"), README.as_bytes())?;
    append(&mut tar, &format!("{ROOT}/index.json"), &json)?;

    let mut written: HashSet<Sha256Hex> = HashSet::new();
    for unit in &index.units {
        for v in &unit.versions {
            for f in &v.files {
                let blob_path = format!("{ROOT}/blobs/sha256/{}/{}", &f.sha256.as_str()[..2], f.sha256);
                if written.insert(f.sha256.clone()) {
                    let data = read_verified(st.store.as_ref(), &f.sha256).await.map_err(|e| ApiError::Internal(format!("export: blob {}: {e}", f.sha256)))?;
                    append(&mut tar, &blob_path, &data)?;
                }
                let link_path = format!("{ROOT}/units/{}/v{}/{}", unit.folder, v.info.seq, f.rel_path);
                let mut h = header_for(0, tar::EntryType::Link);
                tokio::task::block_in_place(|| tar.append_link(&mut h, &link_path, &blob_path))?;
            }
        }
    }
    let file = tokio::task::block_in_place(|| tar.into_inner())?;
    tokio::task::block_in_place(|| file.sync_all())?;
    Ok(())
}
