//! Durable pending write-path conflicts (#1437).
//!
//! The write-path checker classifies a near-duplicate pair as `Repeat`,
//! `Contradiction` or `Ambiguous`. A contradiction supersedes one side; an
//! ambiguous verdict leaves both rows active, and the shipped port only wrote
//! an `audit_log` row (`conflict_pending`), which readers never see and which
//! disappears when `retention.audit_log_enabled` is off. This module keeps that
//! outcome as data instead: one row per ambiguous pair, independent of the
//! audit setting, and a reader-side marker for the two memories involved.
//!
//! The table is created on first use rather than declared in the shipped
//! schema, so a store that never meets an ambiguous write keeps a schema that
//! is byte-identical to the Go oracle's (`tests/fixtures/db_memory_oracle.json`).
//! Readers tolerate its absence.

use std::collections::HashMap;
use symbrain_core::go_time;

use time::OffsetDateTime;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::model::StoreError;

/// Status of one recorded pair.
pub const PENDING: &str = "pending";
/// Status after a human or agent resolved the pair.
pub const RESOLVED: &str = "resolved";

/// Reader-side marker of a memory that is part of a pending conflict.
///
/// Serializes as `{"status":"pending","with":"<other id>"}` — the shape the
/// read paths expose.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConflictMarker {
    /// `pending` (a `resolved` pair never marks a reader again).
    pub status: String,
    /// The other memory of the pair.
    pub with: String,
    /// Cosine similarity that put the pair in the contradiction band.
    pub similarity: f32,
}

/// One recorded pair.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PendingConflict {
    /// The memory the write created.
    pub memory_id: String,
    /// The memory it was compared against.
    pub other_id: String,
    /// Cosine similarity at write time.
    pub similarity: f32,
    /// `pending` or `resolved`.
    pub status: String,
    /// Scope of the writing memory.
    pub scope: String,
    /// When the pair was recorded.
    pub created_at: String,
    /// When it was resolved, empty while pending.
    pub resolved_at: String,
    /// How it was resolved (`keep-both`, `supersede:<id>`, ...).
    pub resolution: String,
}

/// How a caller resolves a pending pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Keep both facts and mark the pair resolved.
    KeepBoth,
    /// Mark the pair resolved and supersede the memory the write created.
    SupersedeNew,
    /// Mark the pair resolved and supersede the memory it was compared with.
    SupersedeOther,
}

impl Resolution {
    /// The resolution label stored with the row.
    #[must_use]
    pub fn label(self, superseded: &str) -> String {
        match self {
            Self::KeepBoth => "keep-both".to_owned(),
            Self::SupersedeNew | Self::SupersedeOther => format!("supersede:{superseded}"),
        }
    }
}

const CREATE: &str = "CREATE TABLE IF NOT EXISTS memory_conflicts (\n\
     id TEXT PRIMARY KEY,\n\
     memory_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,\n\
     other_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,\n\
     similarity REAL NOT NULL,\n\
     scope TEXT NOT NULL DEFAULT '',\n\
     status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'resolved')),\n\
     created_at DATETIME NOT NULL,\n\
     resolved_at DATETIME,\n\
     resolution TEXT NOT NULL DEFAULT '',\n\
     UNIQUE (memory_id, other_id)\n\
 );\n\
 CREATE INDEX IF NOT EXISTS idx_memory_conflicts_memory ON memory_conflicts(memory_id, status);\n\
 CREATE INDEX IF NOT EXISTS idx_memory_conflicts_other ON memory_conflicts(other_id, status);";

fn exists(conn: &Connection) -> Result<bool, StoreError> {
    let found: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='memory_conflicts'",
        [],
        |row| row.get(0),
    )?;
    Ok(found != 0)
}

fn ensure(conn: &Connection) -> Result<(), StoreError> {
    if exists(conn)? {
        return Ok(());
    }
    conn.execute_batch(CREATE)?;
    Ok(())
}

/// Records an ambiguous verdict for `memory_id` and `other_id`.
///
/// Runs regardless of `retention.audit_log_enabled`: the pair is data, not an
/// audit message.
pub(crate) fn record_pending(
    conn: &Connection,
    scope: &str,
    memory_id: &str,
    other_id: &str,
    similarity: f32,
    now: OffsetDateTime,
) -> Result<(), StoreError> {
    ensure(conn)?;
    let id = crate::write::new_uuid();
    conn.execute(
        "INSERT OR IGNORE INTO memory_conflicts(id,memory_id,other_id,similarity,scope,status,created_at,resolved_at,resolution) \
         VALUES(?,?,?,?,?,?,?,NULL,'')",
        params![
            id,
            memory_id,
            other_id,
            f64::from(similarity),
            scope,
            PENDING,
            crate::gotime::format(now),
        ],
    )?;
    Ok(())
}

/// The pending marker of every id in `ids` that is part of an open pair.
pub(crate) fn pending_markers(
    conn: &Connection,
    ids: &[String],
) -> Result<HashMap<String, ConflictMarker>, StoreError> {
    let mut markers = HashMap::new();
    if ids.is_empty() || !exists(conn)? {
        return Ok(markers);
    }
    for chunk in ids.chunks(64) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT memory_id, other_id, similarity FROM memory_conflicts \
             WHERE status = ? AND (memory_id IN ({placeholders}) OR other_id IN ({placeholders}))"
        );
        let mut arguments: Vec<String> = vec![PENDING.to_owned()];
        arguments.extend(chunk.iter().cloned());
        arguments.extend(chunk.iter().cloned());
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(arguments.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, f64>(2)?,
            ))
        })?;
        for row in rows {
            let (memory_id, other_id, similarity) = row?;
            // The stored column is `f64`; the marker keeps the `f32` the
            // checker computed.
            #[allow(clippy::cast_possible_truncation)]
            let similarity = similarity as f32;
            // Both sides get a marker: a reader holding either memory must see
            // that the pair is unresolved, not only the side the write touched.
            for (mine, theirs) in [(&memory_id, &other_id), (&other_id, &memory_id)] {
                if !chunk.contains(mine) {
                    continue;
                }
                markers
                    .entry(mine.clone())
                    .or_insert_with(|| ConflictMarker {
                        status: PENDING.to_owned(),
                        with: theirs.clone(),
                        similarity,
                    });
            }
        }
    }
    Ok(markers)
}

/// The pending conflict one memory is part of, if any.
pub(crate) fn pending_marker(
    conn: &Connection,
    id: &str,
) -> Result<Option<ConflictMarker>, StoreError> {
    Ok(pending_markers(conn, &[id.to_owned()])?.remove(id))
}

fn row_of(row: &rusqlite::Row<'_>) -> rusqlite::Result<PendingConflict> {
    // The stored column is `f64`; the shipped checker computes an `f32`.
    #[allow(clippy::cast_possible_truncation)]
    let similarity = row.get::<_, f64>(2)? as f32;
    Ok(PendingConflict {
        memory_id: row.get(0)?,
        other_id: row.get(1)?,
        similarity,
        status: row.get(3)?,
        scope: row.get(4)?,
        created_at: row.get(5)?,
        resolved_at: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        resolution: row.get(7)?,
    })
}

/// Every recorded pair, pending first.
pub(crate) fn list(
    conn: &Connection,
    pending_only: bool,
) -> Result<Vec<PendingConflict>, StoreError> {
    if !exists(conn)? {
        return Ok(Vec::new());
    }
    let sql = if pending_only {
        "SELECT memory_id,other_id,similarity,status,scope,created_at,resolved_at,resolution \
         FROM memory_conflicts WHERE status = 'pending' ORDER BY created_at ASC, memory_id ASC"
    } else {
        "SELECT memory_id,other_id,similarity,status,scope,created_at,resolved_at,resolution \
         FROM memory_conflicts ORDER BY status DESC, created_at ASC, memory_id ASC"
    };
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map([], row_of)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// Resolves one recorded pair, optionally superseding one side.
///
/// Returns `false` when no pending pair links the two ids.
pub(crate) fn resolve(
    conn: &Connection,
    left: &str,
    right: &str,
    resolution: Resolution,
    now: OffsetDateTime,
) -> Result<bool, StoreError> {
    if !exists(conn)? {
        return Ok(false);
    }
    let pair: Option<(String, String, String)> = conn
        .query_row(
            "SELECT memory_id, other_id, status FROM memory_conflicts \
             WHERE ((memory_id = ?1 AND other_id = ?2) OR (memory_id = ?2 AND other_id = ?1))",
            params![left, right],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((memory_id, other_id, status)) = pair else {
        return Ok(false);
    };
    if status != PENDING {
        return Ok(false);
    }
    let superseded = match resolution {
        Resolution::KeepBoth => String::new(),
        Resolution::SupersedeNew => memory_id.clone(),
        Resolution::SupersedeOther => other_id.clone(),
    };
    if !superseded.is_empty() {
        conn.execute(
            "UPDATE memories SET superseded_by = ?, updated_at = ? \
             WHERE id = ? AND (superseded_by IS NULL OR superseded_by = '')",
            params![
                if superseded == memory_id {
                    other_id.as_str()
                } else {
                    memory_id.as_str()
                },
                crate::gotime::format(now),
                superseded,
            ],
        )?;
    }
    conn.execute(
        "UPDATE memory_conflicts SET status = ?, resolved_at = ?, resolution = ? \
         WHERE memory_id = ? AND other_id = ?",
        params![
            RESOLVED,
            crate::gotime::format(now),
            resolution.label(&superseded),
            memory_id,
            other_id,
        ],
    )?;
    Ok(true)
}

impl crate::model::Store {
    /// Records an ambiguous write verdict as a durable pending conflict.
    ///
    /// # Errors
    /// Returns a store error when SQLite access fails.
    pub fn record_pending_conflict(
        &self,
        scope: &str,
        memory_id: &str,
        other_id: &str,
        similarity: f32,
    ) -> Result<(), StoreError> {
        let conn = self.lock()?;
        record_pending(
            &conn,
            scope,
            memory_id,
            other_id,
            similarity,
            go_time::now(),
        )
    }

    /// The pending conflict marker of one memory, if it is part of one.
    ///
    /// # Errors
    /// Returns a store error when SQLite access fails.
    pub fn pending_conflict(&self, id: &str) -> Result<Option<ConflictMarker>, StoreError> {
        let conn = self.lock()?;
        pending_marker(&conn, id)
    }

    /// The pending conflict markers of many memories, keyed by memory id.
    ///
    /// # Errors
    /// Returns a store error when SQLite access fails.
    pub fn pending_conflicts_for(
        &self,
        ids: &[String],
    ) -> Result<HashMap<String, ConflictMarker>, StoreError> {
        let conn = self.lock()?;
        pending_markers(&conn, ids)
    }

    /// Lists recorded pairs, pending ones only unless `include_resolved`.
    ///
    /// # Errors
    /// Returns a store error when SQLite access fails.
    pub fn list_conflicts(
        &self,
        include_resolved: bool,
    ) -> Result<Vec<PendingConflict>, StoreError> {
        let conn = self.lock()?;
        list(&conn, !include_resolved)
    }

    /// Resolves a pending pair and optionally supersedes one side.
    ///
    /// # Errors
    /// Returns a store error when SQLite access fails.
    pub fn resolve_conflict(
        &self,
        left: &str,
        right: &str,
        resolution: Resolution,
    ) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        resolve(&conn, left, right, resolution, go_time::now())
    }
}
