// SPDX-License-Identifier: AGPL-3.0-or-later
//! Retention planning (pure, no I/O).
//!
//! A version is **kept** if any of these hold:
//! - it is the unit's head, or the newest live version (highest `seq`), whatever the policy says;
//! - it is pinned;
//! - it is an open conflict (the user has not decided yet);
//! - it is among the newest `keep_last` live versions;
//! - it is younger than `keep_days`.
//!
//! Everything else is *soft*-deleted. Soft-deleted versions are recoverable for the grace period and
//! are hard-deleted ("purged") only after it.

use rgs_protocol::api::RetentionPolicy;

#[derive(Debug, Clone)]
pub struct VersionMeta {
    pub id: i64,
    pub seq: i64,
    pub created_at: i64,
    pub size: u64,
    pub pinned: bool,
    pub conflict_open: bool,
    pub deleted_at: Option<i64>,
}

/// Ids of live versions of one unit that the policy would soft-delete.
pub fn plan_unit(versions: &[VersionMeta], head_version_id: Option<i64>, policy: RetentionPolicy, now: i64) -> Vec<i64> {
    let mut live: Vec<&VersionMeta> = versions.iter().filter(|v| v.deleted_at.is_none()).collect();
    live.sort_by_key(|v| std::cmp::Reverse(v.seq)); // newest first
    let min_created = now.saturating_sub(i64::from(policy.keep_days).saturating_mul(crate::util::DAY));
    let mut delete = Vec::new();
    for (rank, v) in live.iter().enumerate() {
        let keep = rank == 0 // newest version is never deleted automatically
            || Some(v.id) == head_version_id
            || v.pinned
            || v.conflict_open
            || rank < policy.keep_last as usize
            || v.created_at > min_created;
        if !keep {
            delete.push(v.id);
        }
    }
    delete
}

/// Ids of soft-deleted versions whose grace period has passed. Never includes the head.
pub fn plan_purge(versions: &[VersionMeta], head_version_id: Option<i64>, grace_days: u32, now: i64) -> Vec<i64> {
    let cutoff = now.saturating_sub(i64::from(grace_days).saturating_mul(crate::util::DAY));
    versions.iter().filter(|v| matches!(v.deleted_at, Some(d) if d <= cutoff) && Some(v.id) != head_version_id && !v.pinned).map(|v| v.id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::DAY;

    const NOW: i64 = 1_000 * DAY;

    fn v(id: i64, age_days: i64) -> VersionMeta {
        VersionMeta { id, seq: id, created_at: NOW - age_days * DAY, size: 10, pinned: false, conflict_open: false, deleted_at: None }
    }

    fn policy(keep_last: u32, keep_days: u32) -> RetentionPolicy {
        RetentionPolicy { keep_last, keep_days }
    }

    #[test]
    fn newest_version_is_never_deleted_even_with_zero_policy() {
        let vs = vec![v(1, 500), v(2, 400), v(3, 300)];
        let del = plan_unit(&vs, Some(3), policy(0, 0), NOW);
        assert_eq!(del, vec![2, 1]);
        // Even if the head points elsewhere, the newest stays.
        let del = plan_unit(&vs, Some(1), policy(0, 0), NOW);
        assert_eq!(del, vec![2]);
    }

    #[test]
    fn single_version_is_never_deleted() {
        assert!(plan_unit(&[v(1, 10_000)], None, policy(0, 0), NOW).is_empty());
    }

    #[test]
    fn count_or_age_keeps() {
        // keep last 2 OR younger than 30 days
        let vs = vec![v(1, 100), v(2, 90), v(3, 20), v(4, 10), v(5, 5)];
        let del = plan_unit(&vs, Some(5), policy(2, 30), NOW);
        assert_eq!(del, vec![2, 1], "3 is young enough, 4 and 5 are the last two");
    }

    #[test]
    fn pinned_and_open_conflicts_are_exempt() {
        let mut vs = vec![v(1, 100), v(2, 90), v(3, 80)];
        vs[0].pinned = true;
        vs[1].conflict_open = true;
        assert!(plan_unit(&vs, Some(3), policy(0, 0), NOW).is_empty());
    }

    #[test]
    fn already_deleted_versions_do_not_count_as_newest() {
        let mut vs = vec![v(1, 100), v(2, 90)];
        vs[1].deleted_at = Some(NOW);
        assert!(plan_unit(&vs, Some(1), policy(0, 0), NOW).is_empty(), "1 is the newest live version");
    }

    #[test]
    fn purge_respects_grace_and_head() {
        let mut vs = vec![v(1, 100), v(2, 90), v(3, 80)];
        vs[0].deleted_at = Some(NOW - 31 * DAY);
        vs[1].deleted_at = Some(NOW - 29 * DAY);
        vs[2].deleted_at = Some(NOW - 31 * DAY); // corrupted state: head marked deleted
        assert_eq!(plan_purge(&vs, Some(3), 30, NOW), vec![1]);
    }
}
