// SPDX-License-Identifier: AGPL-3.0-or-later
//! Request and response bodies of `/api/v1`. See `docs/openapi.yaml` for the full description.
//!
//! Times are Unix seconds (UTC). Ids are opaque strings or integers; clients must not interpret them.

use crate::{Sha256Hex, UnitId, UnitManifest};
use serde::{Deserialize, Serialize};

/// Every error response has this body. `code` is stable and machine readable; `message` is English
/// and meant for logs. User interfaces translate `code`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
}

// ---------- accounts ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    Member,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInfo {
    pub id: i64,
    pub username: String,
    pub role: Role,
    pub disabled: bool,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub user: UserInfo,
    /// Send back in the `X-CSRF-Token` header on every state-changing request made with the session cookie.
    pub csrf_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateUserRequest {
    pub username: String,
    pub password: String,
    pub role: Role,
}

// ---------- pairing and device auth ----------

/// Sent by the device agent. The device then shows `code` on its own screen; the user types it
/// into the browser. Never the reverse.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingStartRequest {
    pub device_name: String,
    /// Ed25519 public key, standard base64 of the 32 raw bytes. The private key never leaves the device.
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingStartResponse {
    /// Secret handle the device uses to poll the status. Never shown to the user.
    pub pairing_id: String,
    /// Short-lived, single-use code to show on the device.
    pub code: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    Pending,
    Completed,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingStatus {
    pub state: PairingState,
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairWithCodeRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeRequest {
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub nonce: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRequest {
    pub device_id: String,
    pub nonce: String,
    /// Ed25519 signature (standard base64) over [`crate::device_auth_message`].
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    /// Send as `Authorization: Bearer <token>`.
    pub access_token: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    /// `None` when re-confirmation is disabled by the operator.
    pub confirm_until: Option<i64>,
    /// True when the confirmation has expired. Remote launch is paused; sync and backup keep running.
    pub confirmation_expired: bool,
    /// Set when expiry is 7 days or less away ("please confirm this device is still active").
    pub confirmation_notice: bool,
    /// Can only be changed from the device itself.
    pub remote_launch_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSettingsRequest {
    pub remote_launch_enabled: bool,
}

// ---------- remote launch ----------

/// A game the device has registered locally as launchable. The server only ever forwards `entry_id`;
/// the device resolves it against its own allowlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchableEntry {
    pub entry_id: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetLaunchablesRequest {
    pub entries: Vec<LaunchableEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchRequestBody {
    pub entry_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchStatus {
    Pending,
    Delivered,
    Started,
    Failed,
    Refused,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchRequestInfo {
    pub id: String,
    pub device_id: String,
    pub entry_id: String,
    pub display_name: String,
    pub status: LaunchStatus,
    pub requested_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchResultRequest {
    /// One of `started`, `failed`, `refused`.
    pub status: LaunchStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: i64,
    pub user_id: Option<i64>,
    pub device_id: Option<String>,
    pub action: String,
    pub detail: String,
}

// ---------- sync ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingBlobsRequest {
    pub hashes: Vec<Sha256Hex>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingBlobsResponse {
    /// Blobs this account must upload with `PUT /api/v1/blobs/{sha256}` before committing.
    pub missing: Vec<Sha256Hex>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnConflict {
    /// Reject with 409 if `base_version_id` is not the current head (default).
    #[default]
    Reject,
    /// Store the version next to the head as an open conflict. The head does not move.
    KeepBoth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitRequest {
    pub unit: UnitId,
    /// Opaque kind from the adapter (e.g. `folder_save_dir`, `raw_image`). Stored, not interpreted.
    pub kind: String,
    pub game_hint: Option<String>,
    pub display_name: Option<String>,
    /// The head the device last synced. `None` for a unit the device has never synced.
    pub base_version_id: Option<i64>,
    pub manifest: UnitManifest,
    #[serde(default)]
    pub on_conflict: OnConflict,
    /// Free text from the device, e.g. "after session". Not interpreted.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitOutcome {
    /// A new head was created.
    Created,
    /// The head already has exactly this content; nothing was stored (safe retry).
    Unchanged,
    /// Stored as an open conflict next to the head.
    ConflictStored,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitResponse {
    pub outcome: CommitOutcome,
    pub unit_id: i64,
    pub version: VersionInfo,
    pub head: VersionInfo,
}

/// Body of a 409 `conflict` response to a commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictBody {
    pub code: String,
    pub message: String,
    pub unit_id: i64,
    pub head: VersionInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub id: i64,
    pub unit_id: i64,
    /// Per-unit sequence number, starting at 1.
    pub seq: i64,
    pub unit_hash: Sha256Hex,
    pub size: u64,
    pub file_count: u64,
    pub created_at: i64,
    pub device_id: Option<String>,
    pub pinned: bool,
    pub deleted_at: Option<i64>,
    /// Set when this version was stored as a conflict against that head.
    pub conflict_of: Option<i64>,
    pub conflict_open: bool,
    /// Set when this version was created by restoring an older one.
    pub restored_from: Option<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionDetail {
    pub version: VersionInfo,
    pub manifest: UnitManifest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitSummary {
    pub id: i64,
    pub unit: UnitId,
    pub kind: String,
    pub game_hint: Option<String>,
    pub display_name: Option<String>,
    pub head: Option<VersionInfo>,
    pub version_count: u64,
    pub open_conflicts: u64,
    pub retention_override: Option<RetentionPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinRequest {
    pub pinned: bool,
}

// ---------- retention, usage ----------

/// A version is kept if it is among the newest `keep_last` **or** younger than `keep_days`.
/// Pinned versions and the newest version are always kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub keep_last: u32,
    pub keep_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionChange {
    /// `None` applies to the account default; `Some(id)` to one unit's override.
    pub unit_id: Option<i64>,
    /// `None` removes a unit override (falls back to the account default).
    pub policy: Option<RetentionPolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPreview {
    pub versions_to_delete: u64,
    pub bytes_freed_estimate: u64,
    pub units_affected: u64,
    pub version_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionSettings {
    pub default_policy: RetentionPolicy,
    pub soft_delete_grace_days: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub stored_bytes: u64,
    pub version_count: u64,
    pub device_count: u64,
    pub max_bytes: Option<u64>,
    pub max_versions: Option<u64>,
    pub max_devices: Option<u64>,
    /// False when a limit is reached. Only new uploads stop; everything else keeps working.
    pub uploads_allowed: bool,
    pub blocked_reason: Option<String>,
}
