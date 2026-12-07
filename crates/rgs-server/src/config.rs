// SPDX-License-Identifier: AGPL-3.0-or-later
//! Server configuration: a TOML file (optional) plus a few environment overrides.
//! Every value has a safe default, so `rgs-server serve` works without any file.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address to listen on. Put a TLS-terminating reverse proxy in front of it.
    pub bind: String,
    /// Holds `metadata.sqlite`, `blobs/`, `backups/` and `tmp/`.
    pub data_dir: PathBuf,
    pub security: SecurityConfig,
    pub devices: DeviceConfig,
    pub pairing: PairingConfig,
    pub storage: StorageConfig,
    pub limits: LimitsConfig,
    pub retention: RetentionConfig,
    pub launch: LaunchConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    /// Mark the session cookie `Secure`. Only turn off for plain-HTTP testing on localhost.
    pub cookie_secure: bool,
    pub session_ttl_hours: u64,
    pub device_token_ttl_secs: u64,
    pub max_failed_logins: u32,
    pub login_lockout_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DeviceConfig {
    /// Days until a device must be re-confirmed. 0 = never.
    pub confirm_interval_days: u32,
    /// Extend the confirmation when the device is active.
    pub auto_extend_on_activity: bool,
    /// Hard cap for auto-extension, counted from the last explicit confirmation.
    pub auto_extend_cap_days: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PairingConfig {
    pub code_ttl_secs: u64,
    /// Failed code entries per account before it is locked for `lockout_secs`.
    pub max_failed_attempts: u32,
    pub lockout_secs: u64,
    /// Global cap on unclaimed pairing requests (the start endpoint needs no login).
    pub max_pending: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    /// `local` is the only built-in backend for now. For S3/WebDAV/Nextcloud, mount the remote
    /// (e.g. with `rclone mount`) and point `path` at it; see docs/operating.md.
    pub backend: String,
    /// Defaults to `<data_dir>/blobs`.
    pub path: Option<PathBuf>,
    /// Largest single file accepted (memory cards are 8 MiB; default leaves headroom).
    pub max_blob_bytes: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_bytes: Option<u64>,
    pub max_versions: Option<u64>,
    pub max_devices: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LimitsConfig {
    /// These three apply to every user without an entry in `per_user`. Unset = unlimited.
    pub max_bytes: Option<u64>,
    pub max_versions: Option<u64>,
    pub max_devices: Option<u64>,
    /// Overrides by username.
    pub per_user: HashMap<String, Limits>,
}

impl LimitsConfig {
    pub fn for_user(&self, username: &str) -> Limits {
        self.per_user.get(username).cloned().unwrap_or(Limits { max_bytes: self.max_bytes, max_versions: self.max_versions, max_devices: self.max_devices })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionConfig {
    pub keep_last: u32,
    pub keep_days: u32,
    pub soft_delete_grace_days: u32,
    /// How often retention, purge and blob garbage collection run. 0 = never automatically.
    pub cleanup_interval_secs: u64,
    /// Uploaded blobs no version references are kept this long (an upload may be mid-commit).
    pub orphan_blob_grace_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LaunchConfig {
    /// A launch request the device has not picked up within this time expires.
    pub request_ttl_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            bind: "127.0.0.1:8080".into(),
            data_dir: PathBuf::from("./data"),
            security: SecurityConfig::default(),
            devices: DeviceConfig::default(),
            pairing: PairingConfig::default(),
            storage: StorageConfig::default(),
            limits: LimitsConfig::default(),
            retention: RetentionConfig::default(),
            launch: LaunchConfig::default(),
        }
    }
}

impl Default for SecurityConfig {
    fn default() -> Self {
        SecurityConfig { cookie_secure: true, session_ttl_hours: 24 * 7, device_token_ttl_secs: 3600, max_failed_logins: 5, login_lockout_secs: 900 }
    }
}

impl Default for DeviceConfig {
    fn default() -> Self {
        DeviceConfig { confirm_interval_days: 90, auto_extend_on_activity: false, auto_extend_cap_days: 365 }
    }
}

impl Default for PairingConfig {
    fn default() -> Self {
        PairingConfig { code_ttl_secs: 600, max_failed_attempts: 5, lockout_secs: 900, max_pending: 100 }
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig { backend: "local".into(), path: None, max_blob_bytes: 64 * 1024 * 1024 }
    }
}

impl Default for RetentionConfig {
    fn default() -> Self {
        // Generous on purpose: new users should lose nothing by accident.
        RetentionConfig { keep_last: 30, keep_days: 365, soft_delete_grace_days: 30, cleanup_interval_secs: 3600, orphan_blob_grace_secs: 24 * 3600 }
    }
}

impl Default for LaunchConfig {
    fn default() -> Self {
        LaunchConfig { request_ttl_secs: 120 }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("invalid config file {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("invalid value for {name}: {value:?}")]
    Env { name: &'static str, value: String },
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

impl Config {
    /// Loads `RGS_CONFIG` (if set) or `path`, then applies `RGS_BIND`, `RGS_DATA_DIR` and
    /// `RGS_COOKIE_SECURE`.
    pub fn load(path: Option<&Path>) -> Result<Config, ConfigError> {
        let env_path = std::env::var_os("RGS_CONFIG").map(PathBuf::from);
        let path = env_path.as_deref().or(path);
        let mut cfg = match path {
            Some(p) => {
                let text = std::fs::read_to_string(p).map_err(|source| ConfigError::Read { path: p.to_path_buf(), source })?;
                toml::from_str(&text).map_err(|source| ConfigError::Parse { path: p.to_path_buf(), source })?
            }
            None => Config::default(),
        };
        if let Ok(v) = std::env::var("RGS_BIND") {
            cfg.bind = v;
        }
        if let Some(v) = std::env::var_os("RGS_DATA_DIR") {
            cfg.data_dir = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("RGS_COOKIE_SECURE") {
            cfg.security.cookie_secure = match v.as_str() {
                "1" | "true" => true,
                "0" | "false" => false,
                _ => return Err(ConfigError::Env { name: "RGS_COOKIE_SECURE", value: v }),
            };
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.storage.backend != "local" {
            return Err(ConfigError::Invalid(format!("unknown storage backend {:?} (supported: local)", self.storage.backend)));
        }
        if self.storage.max_blob_bytes == 0 {
            return Err(ConfigError::Invalid("storage.max_blob_bytes must be > 0".into()));
        }
        if self.pairing.code_ttl_secs == 0 || self.pairing.code_ttl_secs > 3600 {
            return Err(ConfigError::Invalid("pairing.code_ttl_secs must be between 1 and 3600".into()));
        }
        if self.pairing.max_failed_attempts == 0 {
            return Err(ConfigError::Invalid("pairing.max_failed_attempts must be > 0".into()));
        }
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("metadata.sqlite")
    }

    pub fn blob_path(&self) -> PathBuf {
        self.storage.path.clone().unwrap_or_else(|| self.data_dir.join("blobs"))
    }

    pub fn tmp_path(&self) -> PathBuf {
        self.data_dir.join("tmp")
    }

    pub fn backup_path(&self) -> PathBuf {
        self.data_dir.join("backups")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_safe() {
        let c = Config::default();
        c.validate().unwrap();
        assert!(c.security.cookie_secure);
        assert_eq!(c.devices.confirm_interval_days, 90);
        assert_eq!(c.devices.auto_extend_cap_days, 365);
        assert!(c.limits.max_bytes.is_none(), "no limits unless the operator sets them");
    }

    #[test]
    fn parses_partial_file_with_per_user_limits() {
        let c: Config = toml::from_str(
            r#"
            bind = "0.0.0.0:9000"
            [limits]
            max_bytes = 1000
            [limits.per_user.alice]
            max_bytes = 5000
            "#,
        )
        .unwrap();
        assert_eq!(c.bind, "0.0.0.0:9000");
        assert_eq!(c.limits.for_user("bob").max_bytes, Some(1000));
        assert_eq!(c.limits.for_user("alice").max_bytes, Some(5000));
        assert_eq!(c.retention.keep_last, 30);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<Config>("bnid = \"x\"").is_err());
    }
}
