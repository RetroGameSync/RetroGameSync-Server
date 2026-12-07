// SPDX-License-Identifier: AGPL-3.0-or-later
//! Operator-configured limits. They protect the operator's disk; they are not a product tier.
//!
//! Rule: when a limit is reached, **only new uploads stop**. Listing, downloading, restoring,
//! exporting, pinning and deleting keep working. Only upload paths call [`check_upload`].
//!
//! [`QuotaProvider`] is the extension point. The core ships [`ConfigQuota`] only.

use crate::config::{Limits, LimitsConfig};

pub trait QuotaProvider: Send + Sync {
    fn limits_for(&self, username: &str) -> Limits;
}

/// Limits read from the config file (global default plus per-user overrides).
pub struct ConfigQuota(pub LimitsConfig);

impl QuotaProvider for ConfigQuota {
    fn limits_for(&self, username: &str) -> Limits {
        self.0.for_user(username)
    }
}

/// Current consumption of one account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageNumbers {
    pub stored_bytes: u64,
    pub version_count: u64,
    pub device_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitReached {
    Bytes { limit: u64 },
    Versions { limit: u64 },
    Devices { limit: u64 },
}

impl std::fmt::Display for LimitReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LimitReached::Bytes { limit } => write!(f, "storage limit of {limit} bytes reached"),
            LimitReached::Versions { limit } => write!(f, "limit of {limit} stored versions reached"),
            LimitReached::Devices { limit } => write!(f, "more than {limit} devices are paired; uploads are paused until one is removed"),
        }
    }
}

/// May an upload adding `add_bytes` and `add_versions` proceed?
pub fn check_upload(limits: &Limits, usage: UsageNumbers, add_bytes: u64, add_versions: u64) -> Result<(), LimitReached> {
    if let Some(limit) = limits.max_devices {
        if usage.device_count > limit {
            return Err(LimitReached::Devices { limit });
        }
    }
    if let Some(limit) = limits.max_bytes {
        if usage.stored_bytes.saturating_add(add_bytes) > limit {
            return Err(LimitReached::Bytes { limit });
        }
    }
    if let Some(limit) = limits.max_versions {
        if add_versions > 0 && usage.version_count.saturating_add(add_versions) > limit {
            return Err(LimitReached::Versions { limit });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(b: u64, v: u64, d: u64) -> UsageNumbers {
        UsageNumbers { stored_bytes: b, version_count: v, device_count: d }
    }

    #[test]
    fn unlimited_by_default() {
        assert!(check_upload(&Limits::default(), usage(u64::MAX, u64::MAX, 1000), u64::MAX, 1).is_ok());
    }

    #[test]
    fn bytes_limit_is_inclusive() {
        let l = Limits { max_bytes: Some(100), ..Default::default() };
        assert!(check_upload(&l, usage(60, 0, 0), 40, 0).is_ok());
        assert_eq!(check_upload(&l, usage(60, 0, 0), 41, 0), Err(LimitReached::Bytes { limit: 100 }));
    }

    #[test]
    fn versions_limit_only_counts_new_versions() {
        let l = Limits { max_versions: Some(2), ..Default::default() };
        assert!(check_upload(&l, usage(0, 2, 0), 10, 0).is_ok(), "uploading blobs without a new version");
        assert!(check_upload(&l, usage(0, 2, 0), 0, 1).is_err());
    }

    #[test]
    fn device_limit_pauses_uploads() {
        let l = Limits { max_devices: Some(2), ..Default::default() };
        assert!(check_upload(&l, usage(0, 0, 2), 1, 1).is_ok());
        assert!(check_upload(&l, usage(0, 0, 3), 1, 1).is_err());
    }

    #[test]
    fn per_user_override() {
        let mut cfg = LimitsConfig { max_bytes: Some(1), ..Default::default() };
        cfg.per_user.insert("big".into(), Limits { max_bytes: Some(1000), ..Default::default() });
        let q = ConfigQuota(cfg);
        assert_eq!(q.limits_for("big").max_bytes, Some(1000));
        assert_eq!(q.limits_for("other").max_bytes, Some(1));
    }
}
