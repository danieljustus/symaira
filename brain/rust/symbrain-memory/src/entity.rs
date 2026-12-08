use std::collections::BTreeMap;
use symbrain_core::go_time;

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use symbrain_core::json_order::sorted;

use crate::model::{Store, StoreError};

/// Validated inputs for a paged entity listing (#1436).
#[derive(Debug, Clone, Default)]
pub struct EntityListRequest<'a> {
    /// Optional entity type filter (`type`), compared case-insensitively.
    pub entity_type: &'a str,
    /// Optional case-insensitive name prefix filter.
    pub name_prefix: &'a str,
    /// Offset into the filtered, name-ordered stream.
    pub offset: usize,
    /// Maximum number of rows to return.
    pub limit: usize,
}

/// One page of entities plus the filtered total (#1436).
#[derive(Debug)]
pub struct EntityPage {
    /// The page rows, shaped and ordered like [`Store::entities`].
    pub rows: Vec<Value>,
    /// Number of entities matching the filters before pagination.
    pub total: usize,
}

impl Store {
    /// Lists entities in deterministic case-insensitive name order.
    ///
    /// # Errors
    /// Returns a `StoreError` when the SQLite query fails.
    pub fn entities(&self) -> Result<Vec<Value>, StoreError> {
        Ok(self
            .entities_page(&EntityListRequest {
                limit: usize::MAX,
                ..EntityListRequest::default()
            })?
            .rows)
    }

    /// Lists one page of entities with the total matching the filters (#1436).
    ///
    /// `entity_type` and `name_prefix` are optional and case-insensitive; the
    /// order is the same deterministic one [`Store::entities`] uses, so a
    /// cursor over this method walks a stable sequence.
    ///
    /// # Errors
    /// Returns a [`StoreError`] when the SQLite query fails.
    pub fn entities_page(&self, request: &EntityListRequest<'_>) -> Result<EntityPage, StoreError> {
        let conn = self.lock()?;
        let mut clause = String::new();
        let mut filters: Vec<String> = Vec::new();
        if !request.entity_type.is_empty() {
            clause.push_str(" AND type = ? COLLATE NOCASE");
            filters.push(request.entity_type.to_owned());
        }
        if !request.name_prefix.is_empty() {
            clause.push_str(r" AND name LIKE ? ESCAPE '\'");
            filters.push(format!("{}%", escape_like(request.name_prefix)));
        }
        let total = conn.query_row(
            &format!("SELECT COUNT(*) FROM entities WHERE 1=1{clause}"),
            rusqlite::params_from_iter(filters.iter()),
            |row| row.get::<_, i64>(0),
        )?;
        let total = usize::try_from(total).unwrap_or(usize::MAX);
        let limit = i64::try_from(request.limit.max(1)).unwrap_or(i64::MAX);
        let offset = i64::try_from(request.offset).unwrap_or(i64::MAX);
        let mut args: Vec<&dyn rusqlite::ToSql> = filters
            .iter()
            .map(|value| value as &dyn rusqlite::ToSql)
            .collect();
        args.push(&limit);
        args.push(&offset);
        let mut statement = conn.prepare(&format!(
            "SELECT id,name,type,aliases,description,created_by,created_at,updated_at FROM entities WHERE 1=1{clause} ORDER BY name COLLATE NOCASE,id LIMIT ? OFFSET ?"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(args.iter()), entity_row)?;
        // Go built these as `map[string]any` (sorted keys); sort so `preserve_order` is irrelevant.
        let rows = rows
            .map(|row| row.map(sorted))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(EntityPage { rows, total })
    }

    /// Returns recent query-log rows in deterministic reverse insertion order.
    ///
    /// # Errors
    /// Returns a `StoreError` when the SQLite query fails.
    pub fn query_log(&self, limit: usize) -> Result<Vec<Value>, StoreError> {
        let conn = self.lock()?;
        let mut statement = conn.prepare(
            "SELECT id,tool,query_text,params,duration_ms,created_at,actor,scope,session FROM query_log ORDER BY created_at DESC,id DESC LIMIT ?",
        )?;
        let rows = statement.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok(json!({
                "id": row.get::<_, String>(0)?, "tool": row.get::<_, String>(1)?,
                "query_text": row.get::<_, Option<String>>(2)?, "params": row.get::<_, Option<String>>(3)?,
                "duration_ms": row.get::<_, i64>(4)?, "created_at": row.get::<_, String>(5)?,
                "actor": row.get::<_, Option<String>>(6)?, "scope": row.get::<_, Option<String>>(7)?,
                "session": row.get::<_, Option<String>>(8)?
            }))
        })?;
        // Go built these as `map[string]any` (sorted keys); sort so `preserve_order` is irrelevant.
        rows.map(|row| row.map(sorted))
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Returns the query-log summary used by the native CLI.
    ///
    /// # Errors
    /// Returns a `StoreError` when the SQLite query fails.
    pub fn query_log_summary(&self, limit: usize, actor: &str) -> Result<Value, StoreError> {
        let limit = i64::try_from(limit.clamp(1, 1_000)).unwrap_or(1_000);
        let conn = self.lock()?;
        let where_clause = if actor.is_empty() {
            ""
        } else {
            " WHERE actor = ?"
        };
        let count_args: Vec<&dyn rusqlite::ToSql> = if actor.is_empty() {
            Vec::new()
        } else {
            vec![&actor]
        };

        let total = conn.query_row(
            &format!("SELECT COUNT(*) FROM query_log{where_clause}"),
            rusqlite::params_from_iter(count_args.iter()),
            |row| row.get::<_, i64>(0),
        )?;

        let mut tool_breakdown = BTreeMap::new();
        let mut statement = conn.prepare(&format!(
            "SELECT tool, COUNT(*) FROM query_log{where_clause} GROUP BY tool ORDER BY COUNT(*) DESC"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(count_args.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (tool, count) = row?;
            tool_breakdown.insert(tool, count);
        }

        let mut actor_breakdown = BTreeMap::new();
        let mut statement = conn.prepare(&format!(
            "SELECT actor, COUNT(*) FROM query_log{where_clause} GROUP BY actor ORDER BY COUNT(*) DESC"
        ))?;
        let rows = statement.query_map(rusqlite::params_from_iter(count_args.iter()), |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (value, count) = row?;
            let key = value
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "(unknown)".into());
            *actor_breakdown.entry(key).or_insert(0) += count;
        }

        let query = format!(
            "SELECT id,tool,query_text,params,duration_ms,created_at,actor,scope,session FROM query_log{where_clause} ORDER BY created_at DESC LIMIT ?"
        );
        let mut statement = conn.prepare(&query)?;
        let recent_args: Vec<&dyn rusqlite::ToSql> = if actor.is_empty() {
            vec![&limit]
        } else {
            vec![&actor, &limit]
        };
        let mut rows = statement.query(rusqlite::params_from_iter(recent_args.iter()))?;
        let mut recent_entries = Vec::new();
        while let Some(row) = rows.next()? {
            let mut entry = serde_json::Map::new();
            entry.insert("id".into(), row.get::<_, String>(0)?.into());
            entry.insert("tool".into(), row.get::<_, String>(1)?.into());
            for (key, index) in [
                ("query_text", 2),
                ("params", 3),
                ("actor", 6),
                ("scope", 7),
                ("session", 8),
            ] {
                if let Some(value) = row
                    .get::<_, Option<String>>(index)?
                    .filter(|value| !value.is_empty())
                {
                    entry.insert(key.into(), value.into());
                }
            }
            entry.insert("duration_ms".into(), row.get::<_, i64>(4)?.into());
            entry.insert("created_at".into(), row.get::<_, String>(5)?.into());
            recent_entries.push(Value::Object(entry));
        }

        Ok(sorted(serde_json::json!({
            "total_queries": total,
            "tool_breakdown": tool_breakdown,
            "actor_breakdown": actor_breakdown,
            "recent_entries": recent_entries,
        })))
    }

    /// Creates or deletes a relation between two named entities.
    ///
    /// # Errors
    /// Returns a `StoreError` when validation or SQLite access fails.
    pub fn relate(
        &self,
        from: &str,
        to: &str,
        relation: &str,
        action: &str,
    ) -> Result<Value, StoreError> {
        if from.trim().is_empty() || to.trim().is_empty() || relation.trim().is_empty() {
            return Err(StoreError::Invalid(
                "invalid arguments for 'entity_relate': 'from', 'to', and 'relation' are required"
                    .into(),
            ));
        }
        let conn = self.lock()?;
        let now = crate::gotime::format(go_time::now());
        let entity_id = |name: &str| stable_id(&["entity", &name.to_lowercase()]);
        let from_id = entity_id(from.trim());
        let to_id = entity_id(to.trim());
        for (id, name) in [(&from_id, from.trim()), (&to_id, to.trim())] {
            conn.execute(
                "INSERT OR IGNORE INTO entities(id,name,type,aliases,description,created_by,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?)",
                params![id, name, "other", "[]", "", "mcp", now, now],
            )?;
        }
        match action {
            "create" | "" => {
                let id = stable_id(&["relation", &from_id, &to_id, relation.trim()]);
                conn.execute(
                    "INSERT INTO entity_relations(from_entity_id,to_entity_id,relation_type,created_by,created_at,id,updated_at) VALUES(?,?,?,?,?,?,?) ON CONFLICT(from_entity_id,to_entity_id,relation_type) DO UPDATE SET updated_at=excluded.updated_at",
                    params![from_id, to_id, relation.trim(), "mcp", now, id, now],
                )?;
                Ok(sorted(
                    json!({"from": from.trim(), "to": to.trim(), "relation": relation.trim(), "action": "create"}),
                ))
            }
            "delete" => {
                let deleted = conn.execute(
                    "DELETE FROM entity_relations WHERE from_entity_id=? AND to_entity_id=? AND relation_type=?",
                    params![from_id, to_id, relation.trim()],
                )?;
                Ok(sorted(
                    json!({"from": from.trim(), "to": to.trim(), "relation": relation.trim(), "action": "delete", "deleted": deleted == 1}),
                ))
            }
            other => Err(StoreError::Invalid(format!(
                "invalid arguments for 'entity_relate': 'action' must be 'create' or 'delete', got {other:?}"
            ))),
        }
    }

    /// Returns entities and relations reachable from a named entity.
    ///
    /// # Errors
    /// Returns a `StoreError` when validation or SQLite access fails.
    pub fn graph_neighbors(&self, entity: &str, depth: usize) -> Result<Value, StoreError> {
        if entity.trim().is_empty() {
            return Err(StoreError::Invalid(
                "invalid arguments for 'graph_neighbors': 'entity' is required".into(),
            ));
        }
        let depth = depth.clamp(1, 3);
        let conn = self.lock()?;
        // The start is the entity `entity_by_name` returns: an exact name first,
        // then an exact alias (`entities_aliases` rows). A substring of a name
        // or alias never selects the start.
        let start = crate::cli_entity::resolve(&conn, entity.trim().as_bytes())?;
        let Some(start) = start else {
            return Ok(sorted(json!({"nodes": [], "edges": []})));
        };
        let mut ids = std::collections::BTreeSet::from([start.clone()]);
        let mut frontier = vec![start];
        let mut edges = Vec::new();
        for _ in 0..depth {
            let mut next = Vec::new();
            for node in frontier {
                let mut statement = conn.prepare(
                    "SELECT r.id,r.from_entity_id,r.to_entity_id,r.relation_type,e1.name,e2.name FROM entity_relations r JOIN entities e1 ON e1.id=r.from_entity_id JOIN entities e2 ON e2.id=r.to_entity_id WHERE r.from_entity_id=? OR r.to_entity_id=? ORDER BY r.id",
                )?;
                let rows = statement.query_map(params![node, node], |row| {
                    Ok(json!({"id": row.get::<_, String>(0)?, "from_entity_id": row.get::<_, String>(1)?, "to_entity_id": row.get::<_, String>(2)?, "relation_type": row.get::<_, String>(3)?, "from": row.get::<_, String>(4)?, "to": row.get::<_, String>(5)?}))
                })?;
                for row in rows {
                    let edge = row?;
                    let other = if edge["from_entity_id"] == node {
                        edge["to_entity_id"].as_str().unwrap_or_default()
                    } else {
                        edge["from_entity_id"].as_str().unwrap_or_default()
                    };
                    if ids.insert(other.to_string()) {
                        next.push(other.to_string());
                    }
                    if !edges.iter().any(|existing: &Value| existing == &edge) {
                        edges.push(edge);
                    }
                }
            }
            frontier = next;
            if frontier.is_empty() {
                break;
            }
        }
        let mut nodes = Vec::new();
        for id in ids {
            if let Some(node) = conn
                .query_row(
                    "SELECT id,name,type,aliases,description,created_by,created_at,updated_at FROM entities WHERE id=?",
                    [&id],
                    |row| Ok(json!({"id": row.get::<_, String>(0)?, "name": row.get::<_, String>(1)?, "type": row.get::<_, String>(2)?, "aliases": serde_json::from_str::<Value>(&row.get::<_, String>(3)?).unwrap_or_else(|_| json!([])), "description": row.get::<_, String>(4)?, "created_by": row.get::<_, String>(5)?, "created_at": row.get::<_, String>(6)?, "updated_at": row.get::<_, String>(7)?})),
                )
                .optional()?
            {
                nodes.push(node);
            }
        }
        Ok(sorted(json!({"nodes": nodes, "edges": edges})))
    }
}

pub(crate) fn stable_id(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    let hex = symbrain_core::hex::lower(hasher.finalize());
    format!("memory-{}", &hex[..32])
}

/// Maps one `entities` row to the JSON shape every listing surface returns.
fn entity_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": row.get::<_, String>(0)?, "name": row.get::<_, String>(1)?,
        "type": row.get::<_, String>(2)?,
        "aliases": serde_json::from_str::<Value>(&row.get::<_, String>(3)?).unwrap_or_else(|_| json!([])),
        "description": row.get::<_, String>(4)?, "created_by": row.get::<_, String>(5)?,
        "created_at": row.get::<_, String>(6)?, "updated_at": row.get::<_, String>(7)?
    }))
}

/// Escapes the `LIKE` wildcards so a name prefix matches literally.
fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}
