// SPDX-License-Identifier: AGPL-3.0-or-later
//! Append-only audit log. Callers must never pass secrets, tokens, codes or save contents.

use rusqlite::{params, Connection};

pub fn log(conn: &Connection, at: i64, user_id: Option<i64>, device_id: Option<&str>, action: &str, detail: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO audit_log (at, user_id, device_id, action, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![at, user_id, device_id, action, detail],
    )?;
    tracing::info!(target: "audit", action, user_id, device_id, detail);
    Ok(())
}
