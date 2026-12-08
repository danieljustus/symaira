//! Shared lexical, hybrid RRF, and filtered query paths for CLI and MCP memory tools.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use symbrain_core::go_time;

use time::OffsetDateTime;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use symbrain_core::json_order::sorted;

use crate::evidence_store::EvidenceSpan;
use crate::model::{Memory, Store, StoreError};
use crate::retrieval::{SearchFilters, metadata_admits};
use crate::rows::row_memory;
use crate::search_rows::{SEARCH_COLUMNS, SearchHit, SearchRow};

const RRF_K: f64 = 60.0;
const RECENCY_HALF_LIFE_DAYS: f64 = 30.0;
const MAX_CANDIDATE_SCAN: usize = 500;

/// Validated filter inputs for filtered `list` and `candidates` queries.
#[derive(Debug, Clone, Default)]
pub struct ListRequest<'a> {
    /// Optional single scope filter.
    pub scope: &'a str,
    /// Optional historical snapshot upper bound (`created_at <= as_of`).
    pub as_of: Option<OffsetDateTime>,
    /// Policy/client filter (`max_sensitivity`, `min_sharing_level`, `client_id`).
    pub filters: SearchFilters,
    /// Offset into the filtered result stream (from `cursor`).
    pub offset: usize,
    /// Maximum number of items to return.
    pub limit: usize,
}

/// One page of filtered list results plus the caller's paging metadata (#1436).
#[derive(Debug)]
pub struct ListPage {
    /// The page itself.
    pub items: Vec<Memory>,
    /// Cursor for the next page; `None` on the last page.
    pub next_cursor: Option<String>,
    /// Number of records matching the filters before pagination.
    pub total: usize,
}

/// Validated filter inputs for filtered `query_log` queries.
#[derive(Debug, Clone, Default)]
pub struct QueryLogRequest<'a> {
    /// Optional scope filter.
    pub scope: &'a str,
    /// Optional client/actor filter (`actor = client_id`).
    pub client_id: &'a str,
    /// Optional upper bound (`created_at <= as_of`).
    pub as_of: Option<OffsetDateTime>,
    /// Offset into matching query-log entries.
    pub offset: usize,
    /// Maximum number of entries to return.
    pub limit: usize,
}

/// Inputs for hybrid (vector + lexical FTS5/LIKE) search with full trust/policy/temporal filtering.
#[derive(Debug, Clone)]
pub struct HybridSearchRequest<'a> {
    /// Natural-language query text.
    pub query: &'a str,
    /// Optional query embedding vector and its source name.
    pub embedding: Option<(&'a [f32], &'a str)>,
    /// Allowed scopes in precedence order (empty searches all scopes).
    pub scopes: &'a [String],
    /// Entity, trust, and policy filters (including `exclude_superseded`).
    pub filters: &'a SearchFilters,
    /// Lower validity bound (`valid_to >= from` when set).
    pub from: Option<OffsetDateTime>,
    /// Upper validity bound (`valid_from <= to` when set).
    pub to: Option<OffsetDateTime>,
    /// `created_at` window of a temporal query (#1429); `None` means all.
    pub window: Option<crate::temporal::TimeWindow>,
    /// Minimum normalized score threshold in `[0.0, 1.0]`.
    pub min_score: f64,
    /// Whether `hybrid_search.prefilter_enabled` applies to the vector arm.
    pub prefilter: bool,
    /// Attach persisted evidence spans to each hit.
    pub with_evidence: bool,
    /// Pagination offset decoded from `cursor`.
    pub offset: usize,
    /// Maximum number of hits to return.
    pub limit: usize,
    /// Optional query-log metadata (`actor`, `scope_label`, `session_id`, `params`).
    pub log_actor: &'a str,
    pub log_session: &'a str,
    pub log_params: Option<&'a str>,
}

/// One scored hit returned by [`Store::search_hybrid`].
#[derive(Debug, Clone)]
pub struct HybridSearchHit {
    /// Hydrated memory row.
    pub memory: Memory,
    /// Normalized hybrid or lexical score strictly in `(0.0, 1.0]`.
    pub score: f32,
    /// Grounded evidence spans when `with_evidence` is requested.
    pub evidence: Vec<EvidenceSpan>,
    /// Pending write-path conflict this memory is part of (#1437).
    pub conflict: Option<crate::conflicts::ConflictMarker>,
}

/// Complete output of [`Store::search_hybrid`], distinguishing empty DBs from `min_score` cutoffs.
#[derive(Debug, Clone)]
pub struct HybridSearchResult {
    /// Paginated hits meeting all filters and `min_score`.
    pub hits: Vec<HybridSearchHit>,
    /// True when at least one candidate matched before `min_score` pruning.
    pub had_candidates_before_min_score: bool,
    /// Next pagination cursor (`Some(offset_str)`) when additional results exist.
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
struct MemoryRecord {
    memory: Memory,
    superseded_by: String,
    valid_from: Option<OffsetDateTime>,
    valid_to: Option<OffsetDateTime>,
    retired_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone)]
struct LexicalCandidate {
    id: String,
    matched_tokens: usize,
    raw_bm25: f64,
    updated_at: OffsetDateTime,
    importance: f64,
}

/// Parses an RFC3339 or `YYYY-MM-DD` bound timestamp into UTC.
///
/// # Errors
/// Returns [`StoreError::Invalid`] if `raw` does not match either format.
pub fn parse_bound_timestamp(raw: &str, end_of_day: bool) -> Result<OffsetDateTime, StoreError> {
    let trimmed = raw.trim();
    if let Ok(parsed) = go_time::parse_rfc3339(trimmed) {
        return Ok(parsed.to_offset(time::UtcOffset::UTC));
    }
    if let Some(date) = go_time::parse_strftime(trimmed, "%Y-%m-%d") {
        let time = if end_of_day {
            time::Time::from_hms_nano(23, 59, 59, 999_999_999)
        } else {
            Ok(time::Time::MIDNIGHT)
        }
        .unwrap_or(time::Time::MIDNIGHT);
        return Ok(date.replace_time(time).assume_utc());
    }
    Err(StoreError::Invalid(format!(
        "invalid timestamp {raw:?}: expected RFC3339 or YYYY-MM-DD"
    )))
}

/// Extracts deduplicated search tokens using the context tokenizer with whitespace fallback.
pub(crate) fn query_tokens(query: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut tokens = Vec::new();
    for token in crate::context::source::tokenize(query) {
        if seen.insert(token.clone()) {
            tokens.push(token);
        }
    }
    if tokens.is_empty() {
        for word in query.split_whitespace() {
            let clean = word
                .trim_matches(|ch: char| !ch.is_alphanumeric())
                .to_lowercase();
            if !clean.is_empty() && seen.insert(clean.clone()) {
                tokens.push(clean);
            }
        }
    }
    tokens
}

fn build_fts_match(tokens: &[String]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let clauses = tokens
        .iter()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>();
    Some(clauses.join(" OR "))
}

fn like_escape(token: &str) -> String {
    let mut escaped = String::with_capacity(token.len() + 2);
    escaped.push('%');
    for ch in token.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('%');
    escaped
}

fn parse_optional_time(raw: Option<String>) -> rusqlite::Result<Option<OffsetDateTime>> {
    match raw {
        Some(text) if !text.trim().is_empty() => {
            crate::gotime::parse(&text).map(Some).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unrecognized timestamp: {text}"),
                    )),
                )
            })
        }
        _ => Ok(None),
    }
}

fn record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let memory = row_memory(row)?;
    let superseded_by = row.get::<_, Option<String>>(12)?.unwrap_or_default();
    let valid_from = parse_optional_time(row.get::<_, Option<String>>(13)?)?;
    let valid_to = parse_optional_time(row.get::<_, Option<String>>(14)?)?;
    let retired_at = parse_optional_time(row.get::<_, Option<String>>(15)?)?;
    Ok(MemoryRecord {
        memory,
        superseded_by,
        valid_from,
        valid_to,
        retired_at,
    })
}

const RECORD_SELECT: &str = "SELECT id,content,scope,metadata,created_at,updated_at,created_by,created_session,consolidation_status,kind,importance,COALESCE((SELECT json_group_array(e.name) FROM memory_entities me JOIN entities e ON e.id=me.entity_id WHERE me.memory_id=memories.id),'[]'),superseded_by,valid_from,valid_to,retired_at FROM memories";

fn load_record(conn: &Connection, id: &str) -> Result<Option<MemoryRecord>, StoreError> {
    conn.query_row(
        &format!("{RECORD_SELECT} WHERE id = ?"),
        [id],
        record_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn load_records_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<HashMap<String, MemoryRecord>, StoreError> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(64) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("{RECORD_SELECT} WHERE id IN ({placeholders})");
        let mut statement = conn.prepare(&sql)?;
        let rows =
            statement.query_map(rusqlite::params_from_iter(chunk.iter()), record_from_row)?;
        for row in rows {
            let record = row?;
            out.insert(record.memory.id.clone(), record);
        }
    }
    Ok(out)
}

fn admits_record(
    record: &MemoryRecord,
    filters: &SearchFilters,
    from: Option<OffsetDateTime>,
    to: Option<OffsetDateTime>,
    as_of: Option<OffsetDateTime>,
    window: Option<crate::temporal::TimeWindow>,
) -> bool {
    if !metadata_admits(
        &record.memory.metadata,
        record.memory.created_at,
        &record.superseded_by,
        filters,
    ) {
        return false;
    }
    if let Some(window) = window
        && !window.contains(record.memory.created_at)
    {
        return false;
    }
    if let Some(from) = from
        && record.valid_to.is_some_and(|valid_to| valid_to < from)
    {
        return false;
    }
    if let Some(to) = to
        && record.valid_from.is_some_and(|valid_from| valid_from > to)
    {
        return false;
    }
    if let Some(as_of) = as_of {
        if record.memory.created_at > as_of {
            return false;
        }
        if record.retired_at.is_some_and(|retired| retired <= as_of) {
            return false;
        }
    }
    true
}

fn scope_predicate(scopes: &[String], alias: &str, args: &mut Vec<String>) -> String {
    if scopes.is_empty() {
        return String::new();
    }
    let placeholders = vec!["?"; scopes.len()].join(", ");
    args.extend(scopes.iter().cloned());
    if alias.is_empty() {
        format!(" AND scope IN ({placeholders})")
    } else {
        format!(" AND {alias}.scope IN ({placeholders})")
    }
}

fn entity_predicate(entity_id: &str, alias: &str, args: &mut Vec<String>) -> &'static str {
    if entity_id.is_empty() {
        return "";
    }
    args.push(entity_id.to_owned());
    if alias.is_empty() {
        " AND id IN (SELECT memory_id FROM memory_entities WHERE entity_id = ?)"
    } else {
        " AND m.id IN (SELECT memory_id FROM memory_entities WHERE entity_id = ?)"
    }
}

fn collect_fts_candidates(
    conn: &Connection,
    fts_query: &str,
    tokens: &[String],
    scopes: &[String],
    entity_id: &str,
    now_str: &str,
    scan_limit: usize,
) -> Result<Vec<LexicalCandidate>, StoreError> {
    let fts_exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='memories_fts'",
        [],
        |row| row.get(0),
    )?;
    if fts_exists == 0 {
        return Ok(Vec::new());
    }
    let mut args: Vec<String> = vec![fts_query.to_owned(), now_str.to_owned()];
    let scope_sql = scope_predicate(scopes, "m", &mut args);
    let entity_sql = entity_predicate(entity_id, "m", &mut args);
    let limit_i64 = i64::try_from(scan_limit.min(MAX_CANDIDATE_SCAN)).unwrap_or(500);
    let sql = format!(
        "SELECT m.id, -bm25(memories_fts), m.content, m.updated_at, m.importance \
         FROM memories_fts fts JOIN memories m ON fts.id = m.id \
         WHERE memories_fts MATCH ? AND m.review_status != 'staged' \
         AND m.consolidation_status != 'archived' AND m.retired_at IS NULL \
         AND (m.expires_at IS NULL OR symbrain_sync_time(m.expires_at) > symbrain_sync_time(?))\
         {scope_sql}{entity_sql} \
         ORDER BY bm25(memories_fts) ASC, m.updated_at DESC, m.id DESC LIMIT ?",
    );
    let mut statement = conn.prepare(&sql)?;
    let mut params_vec: Vec<&dyn rusqlite::ToSql> = args
        .iter()
        .map(|value| value as &dyn rusqlite::ToSql)
        .collect();
    params_vec.push(&limit_i64);
    let Ok(rows) = statement.query_map(rusqlite::params_from_iter(params_vec), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, f64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, f64>(4)?,
        ))
    }) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for row in rows {
        let (id, raw_bm25, content, updated_raw, importance) = row?;
        let lower = content.to_lowercase();
        let matched = tokens
            .iter()
            .filter(|token| lower.contains(token.as_str()))
            .count()
            .max(1);
        let updated_at = crate::gotime::parse(&updated_raw).unwrap_or_else(go_time::now);
        out.push(LexicalCandidate {
            id,
            matched_tokens: matched,
            raw_bm25: raw_bm25.max(0.0),
            updated_at,
            importance,
        });
    }
    Ok(out)
}

fn collect_like_candidates(
    conn: &Connection,
    tokens: &[String],
    raw_query: &str,
    scopes: &[String],
    entity_id: &str,
    now_str: &str,
    scan_limit: usize,
) -> Result<Vec<LexicalCandidate>, StoreError> {
    let like_tokens: Vec<String> = if tokens.is_empty() {
        let trimmed = raw_query.trim().to_lowercase();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        vec![trimmed]
    } else {
        tokens.to_vec()
    };
    let like_clauses = vec!["lower(content) LIKE ? ESCAPE '\\'"; like_tokens.len()].join(" OR ");
    let mut args: Vec<String> = vec![now_str.to_owned()];
    args.extend(like_tokens.iter().map(|token| like_escape(token)));
    let scope_sql = scope_predicate(scopes, "", &mut args);
    let entity_sql = entity_predicate(entity_id, "", &mut args);
    let limit_i64 = i64::try_from(scan_limit.min(MAX_CANDIDATE_SCAN)).unwrap_or(500);
    let sql = format!(
        "SELECT id, content, updated_at, importance FROM memories \
         WHERE review_status != 'staged' AND consolidation_status != 'archived' \
         AND retired_at IS NULL \
         AND (expires_at IS NULL OR symbrain_sync_time(expires_at) > symbrain_sync_time(?)) \
         AND ({like_clauses}){scope_sql}{entity_sql} \
         ORDER BY updated_at DESC, id DESC LIMIT ?",
    );
    let mut statement = conn.prepare(&sql)?;
    let mut params_vec: Vec<&dyn rusqlite::ToSql> = args
        .iter()
        .map(|value| value as &dyn rusqlite::ToSql)
        .collect();
    params_vec.push(&limit_i64);
    let rows = statement.query_map(rusqlite::params_from_iter(params_vec), |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, f64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, content, updated_raw, importance) = row?;
        let lower = content.to_lowercase();
        let matched = like_tokens
            .iter()
            .filter(|token| lower.contains(token.as_str()))
            .count();
        if matched == 0 {
            continue;
        }
        let updated_at = crate::gotime::parse(&updated_raw).unwrap_or_else(go_time::now);
        out.push(LexicalCandidate {
            id,
            matched_tokens: matched,
            raw_bm25: 0.0,
            updated_at,
            importance,
        });
    }
    Ok(out)
}

fn rank_lexical_candidates(
    conn: &Connection,
    query: &str,
    scopes: &[String],
    entity_id: &str,
    scan_limit: usize,
) -> Result<(Vec<LexicalCandidate>, usize), StoreError> {
    let tokens = query_tokens(query);
    let total_tokens = tokens.len().max(1);
    let now_str = crate::gotime::format(go_time::now());
    let mut by_id: BTreeMap<String, LexicalCandidate> = BTreeMap::new();

    if let Some(fts_query) = build_fts_match(&tokens) {
        for candidate in collect_fts_candidates(
            conn, &fts_query, &tokens, scopes, entity_id, &now_str, scan_limit,
        )? {
            by_id.insert(candidate.id.clone(), candidate);
        }
    }
    if by_id.len() < scan_limit {
        for candidate in collect_like_candidates(
            conn, &tokens, query, scopes, entity_id, &now_str, scan_limit,
        )? {
            by_id.entry(candidate.id.clone()).or_insert(candidate);
        }
    }
    let mut ranked: Vec<LexicalCandidate> = by_id.into_values().collect();
    ranked.sort_by(|left, right| {
        right
            .matched_tokens
            .cmp(&left.matched_tokens)
            .then_with(|| {
                right
                    .raw_bm25
                    .partial_cmp(&left.raw_bm25)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                right
                    .importance
                    .partial_cmp(&left.importance)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok((ranked, total_tokens))
}

fn normalized_lexical_score(
    candidate: &LexicalCandidate,
    total_tokens: usize,
    rank: usize,
    now: OffsetDateTime,
) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let coverage = (candidate.matched_tokens as f64 / total_tokens.max(1) as f64).min(1.0);
    #[allow(clippy::cast_precision_loss)]
    let rank_signal = 1.0 / (1.0 + 0.15 * rank as f64);
    let bm25_signal = if candidate.raw_bm25 > 0.0 {
        candidate.raw_bm25 / (1.0 + candidate.raw_bm25)
    } else {
        rank_signal
    };
    let lexical_part = 0.6 * coverage + 0.25 * rank_signal + 0.15 * bm25_signal;
    let importance = (candidate.importance / 10.0).clamp(0.0, 1.0);
    #[allow(clippy::cast_precision_loss)]
    let age_days = ((now - candidate.updated_at).whole_seconds().max(0) as f64) / 86_400.0;
    let recency = (-0.693 * age_days / RECENCY_HALF_LIFE_DAYS).exp();
    let score = (0.72 * lexical_part + 0.14 * importance + 0.14 * recency).clamp(0.01, 1.0);
    #[allow(clippy::cast_possible_truncation)]
    {
        score as f32
    }
}

fn hydrate_search_row_map(
    conn: &Connection,
    ids: &[String],
) -> Result<HashMap<String, SearchRow>, StoreError> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(64) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("SELECT {SEARCH_COLUMNS} FROM memories WHERE id IN ({placeholders})");
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(
            rusqlite::params_from_iter(chunk.iter()),
            SearchRow::from_row,
        )?;
        for row in rows {
            let parsed = row?;
            out.insert(parsed.id.clone(), parsed);
        }
    }
    Ok(out)
}

fn record_mcp_query_log(
    conn: &Connection,
    request: &HybridSearchRequest<'_>,
    hits: &[HybridSearchHit],
    duration_ms: i64,
) {
    let query_id = crate::write::new_uuid();
    let now = crate::gotime::format(go_time::now());
    let scope_label = match request.scopes {
        [] => String::new(),
        [single] => single.clone(),
        many => many.join(","),
    };
    let nonempty = |text: &str| (!text.is_empty()).then(|| text.to_owned());
    let _ = conn.execute(
        "INSERT INTO query_log(id,tool,query_text,params,duration_ms,created_at,actor,scope,session) VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            query_id,
            "memory_search",
            request.query,
            request.log_params.unwrap_or("{}"),
            duration_ms,
            now,
            nonempty(request.log_actor),
            nonempty(&scope_label),
            nonempty(request.log_session),
        ],
    );
    for (index, hit) in hits.iter().enumerate() {
        let rank = i64::try_from(index + 1).unwrap_or(i64::MAX);
        let _ = conn.execute(
            "INSERT OR IGNORE INTO query_log_results(query_id,memory_id,rank,score) VALUES(?,?,?,?)",
            params![query_id, hit.memory.id, rank, f64::from(hit.score)],
        );
    }
}

impl Store {
    /// Returns true when active memories exist in an embedding space other than `source`
    /// (for example `ollama`-embedded rows when searching offline with `hash-fallback`).
    ///
    /// # Errors
    /// Returns [`StoreError`] when the SQLite query fails.
    pub fn has_other_embedding_space(&self, scope: &str, source: &str) -> Result<bool, StoreError> {
        let conn = self.lock()?;
        let found: i64 = if scope.is_empty() {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE review_status != 'staged' \
                 AND consolidation_status != 'archived' AND retired_at IS NULL \
                 AND embedding_source != '' AND embedding_source != ?)",
                [source],
                |row| row.get(0),
            )?
        } else {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE scope = ? AND review_status != 'staged' \
                 AND consolidation_status != 'archived' AND retired_at IS NULL \
                 AND embedding_source != '' AND embedding_source != ?)",
                params![scope, source],
                |row| row.get(0),
            )?
        };
        Ok(found != 0)
    }

    /// Lexical FTS5/LIKE search across all embedding spaces for offline CLI fallback.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite queries or row decoding fail.
    pub fn search_lexical_cli(
        &self,
        query: &str,
        scope: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, StoreError> {
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let scopes: Vec<String> = if scope.is_empty() {
            Vec::new()
        } else {
            vec![scope.to_owned()]
        };
        let conn = self.lock()?;
        let (ranked, total_tokens) =
            rank_lexical_candidates(&conn, query, &scopes, "", limit.saturating_mul(4).max(32))?;
        if ranked.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<String> = ranked
            .iter()
            .map(|candidate| candidate.id.clone())
            .collect();
        let mut hydrated = hydrate_search_row_map(&conn, &ids)?;
        let now = go_time::now();
        let mut hits = Vec::new();
        for (rank, candidate) in ranked.iter().enumerate() {
            let Some(row) = hydrated.remove(&candidate.id) else {
                continue;
            };
            if !row.superseded_by.is_empty() {
                continue;
            }
            hits.push(SearchHit {
                memory: row,
                score: normalized_lexical_score(candidate, total_tokens, rank, now),
                conflict: None,
            });
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
    }

    /// Basic lexical search across multi-token queries excluding superseded memories by default.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite queries fail.
    pub fn search_lexical_memories(
        &self,
        query: &str,
        scope: &str,
        limit: usize,
    ) -> Result<Vec<(Memory, f32)>, StoreError> {
        let scopes: Vec<String> = if scope.is_empty() {
            Vec::new()
        } else {
            vec![scope.to_owned()]
        };
        let filters = SearchFilters {
            trust: crate::TrustFilter {
                exclude_superseded: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let result = self.search_hybrid(&HybridSearchRequest {
            query,
            embedding: None,
            scopes: &scopes,
            filters: &filters,
            from: None,
            to: None,
            window: None,
            min_score: 0.0,
            prefilter: false,
            with_evidence: false,
            offset: 0,
            limit,
            log_actor: "",
            log_session: "",
            log_params: None,
        })?;
        Ok(result
            .hits
            .into_iter()
            .map(|hit| (hit.memory, hit.score))
            .collect())
    }

    /// Hybrid (vector + FTS5/LIKE RRF) search honoring every MCP filter parameter.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite queries or row decoding fail.
    #[allow(clippy::too_many_lines)]
    pub fn search_hybrid(
        &self,
        request: &HybridSearchRequest<'_>,
    ) -> Result<HybridSearchResult, StoreError> {
        let started = std::time::Instant::now();
        let scopes: Vec<String> = if request.scopes.is_empty() {
            vec![String::new()]
        } else {
            request.scopes.to_vec()
        };
        let target_scan = request
            .offset
            .saturating_add(request.limit)
            .saturating_mul(4)
            .clamp(32, MAX_CANDIDATE_SCAN);
        let now = go_time::now();

        let conn = self.lock()?;
        let (ranked_lex, total_tokens) = rank_lexical_candidates(
            &conn,
            request.query,
            if request.scopes.is_empty() {
                &[]
            } else {
                request.scopes
            },
            &request.filters.entity_id,
            target_scan,
        )?;

        let mut vec_ranks: HashMap<String, usize> = HashMap::new();
        let mut vec_scores: HashMap<String, f32> = HashMap::new();
        if let Some((vector, source)) = request.embedding {
            for scope_name in &scopes {
                let hits = crate::retrieval::search_with(
                    &conn,
                    &crate::retrieval::Query {
                        vector,
                        source,
                        scope: scope_name,
                        limit: target_scan,
                        prefilter: request.prefilter,
                        filters: request.filters,
                        observe: None,
                        window: request.window,
                    },
                )?;
                for (idx, hit) in hits.into_iter().enumerate() {
                    vec_ranks.entry(hit.memory.id.clone()).or_insert(idx);
                    vec_scores
                        .entry(hit.memory.id)
                        .and_modify(|existing| *existing = existing.max(hit.score))
                        .or_insert(hit.score);
                }
            }
        }

        let lex_ranks: HashMap<String, (usize, &LexicalCandidate)> = ranked_lex
            .iter()
            .enumerate()
            .map(|(idx, candidate)| (candidate.id.clone(), (idx, candidate)))
            .collect();

        let mut all_ids = BTreeSet::new();
        for id in vec_ranks.keys() {
            all_ids.insert(id.clone());
        }
        for candidate in &ranked_lex {
            all_ids.insert(candidate.id.clone());
        }
        let id_list: Vec<String> = all_ids.into_iter().collect();
        let mut records = load_records_by_ids(&conn, &id_list)?;
        let scope_precedence: HashMap<&str, usize> = request
            .scopes
            .iter()
            .enumerate()
            .map(|(idx, scope)| (scope.as_str(), idx))
            .collect();

        let use_rrf = !vec_ranks.is_empty() && !lex_ranks.is_empty();
        let max_rrf = 2.0 / (RRF_K + 1.0);
        let mut scored: Vec<(Memory, f32, usize)> = Vec::new();
        for id in id_list {
            let Some(record) = records.remove(&id) else {
                continue;
            };
            if !admits_record(
                &record,
                request.filters,
                request.from,
                request.to,
                None,
                request.window,
            ) {
                continue;
            }
            let prec = scope_precedence
                .get(record.memory.scope.as_str())
                .copied()
                .unwrap_or(0);
            let score: f32 = if use_rrf {
                let rrf = |rank: usize| {
                    1.0 / (RRF_K + f64::from(u32::try_from(rank + 1).unwrap_or(u32::MAX)))
                };
                let v_arm = vec_ranks.get(&id).copied().map_or(0.0, rrf);
                let l_arm = lex_ranks.get(&id).map(|(rank, _)| *rank).map_or(0.0, rrf);
                #[allow(clippy::cast_precision_loss)]
                let prec_bonus = 1.0 / (1.0 + prec as f64) * 0.02;
                let norm = ((v_arm + l_arm) / max_rrf * 0.98 + prec_bonus).clamp(0.01, 1.0);
                #[allow(clippy::cast_possible_truncation)]
                {
                    norm as f32
                }
            } else if let Some((rank, candidate)) = lex_ranks.get(&id) {
                normalized_lexical_score(candidate, total_tokens, *rank, now)
            } else if let Some(vec_score) = vec_scores.get(&id) {
                vec_score.clamp(0.01, 1.0)
            } else {
                0.01
            };
            scored.push((record.memory, score, prec));
        }

        scored.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.2.cmp(&right.2))
                .then_with(|| right.0.updated_at.cmp(&left.0.updated_at))
                .then_with(|| left.0.id.cmp(&right.0.id))
        });

        let had_candidates_before_min_score = !scored.is_empty();
        if request.min_score > 0.0 {
            scored.retain(|(_, score, _)| f64::from(*score) >= request.min_score);
        }
        let total_after_threshold = scored.len();
        let page: Vec<(Memory, f32)> = scored
            .into_iter()
            .skip(request.offset)
            .take(request.limit)
            .map(|(memory, score, _)| (memory, score))
            .collect();
        let next_cursor = (request.offset + page.len() < total_after_threshold)
            .then(|| (request.offset + page.len()).to_string());

        let mut hits = Vec::with_capacity(page.len());
        let page_ids: Vec<String> = page.iter().map(|(memory, _)| memory.id.clone()).collect();
        let markers = crate::conflicts::pending_markers(&conn, &page_ids)?;
        drop(conn);
        for (memory, score) in page {
            let evidence = if request.with_evidence {
                self.get_memory_evidence(&memory.id)?
            } else {
                Vec::new()
            };
            let conflict = markers.get(&memory.id).cloned();
            hits.push(HybridSearchHit {
                memory,
                score,
                evidence,
                conflict,
            });
        }
        if !request.log_actor.is_empty() || !request.log_session.is_empty() {
            let conn = self.lock()?;
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
            record_mcp_query_log(&conn, request, &hits, duration_ms);
        }

        Ok(HybridSearchResult {
            hits,
            had_candidates_before_min_score,
            next_cursor,
        })
    }

    /// Reads memories with full scope, policy (`max_sensitivity`, `min_sharing_level`, `client_id`),
    /// `as_of` temporal visibility, and cursor pagination.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite access fails.
    pub fn list_filtered(&self, request: &ListRequest<'_>) -> Result<ListPage, StoreError> {
        let conn = self.lock()?;
        let now = crate::gotime::format(go_time::now());
        let (sql, args): (String, Vec<String>) = if request.scope.is_empty() {
            (
                format!(
                    "{RECORD_SELECT} WHERE review_status != 'staged' AND (expires_at IS NULL OR expires_at > ?) ORDER BY created_at DESC,id DESC"
                ),
                vec![now],
            )
        } else {
            (
                format!(
                    "{RECORD_SELECT} WHERE scope=? AND review_status != 'staged' AND (expires_at IS NULL OR expires_at > ?) ORDER BY created_at DESC,id DESC"
                ),
                vec![request.scope.to_owned(), now],
            )
        };
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(args.iter()), record_from_row)?;
        let mut matched = Vec::new();
        for row in rows {
            let record = row?;
            if admits_record(&record, &request.filters, None, None, request.as_of, None) {
                matched.push(record.memory);
            }
        }
        let total = matched.len();
        let page: Vec<Memory> = matched
            .into_iter()
            .skip(request.offset)
            .take(request.limit)
            .collect();
        let next_cursor = (request.offset + page.len() < total)
            .then(|| (request.offset + page.len()).to_string());
        Ok(ListPage {
            items: page,
            next_cursor,
            total,
        })
    }

    /// Reads staged candidate memories with scope, policy, `as_of`, and cursor pagination.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite access fails.
    pub fn candidates_filtered(&self, request: &ListRequest<'_>) -> Result<ListPage, StoreError> {
        let conn = self.lock()?;
        let now = crate::gotime::format(go_time::now());
        let (sql, args): (String, Vec<String>) = if request.scope.is_empty() {
            (
                format!(
                    "{RECORD_SELECT} WHERE review_status='staged' AND (expires_at IS NULL OR expires_at > ?) ORDER BY created_at ASC,id ASC"
                ),
                vec![now],
            )
        } else {
            (
                format!(
                    "{RECORD_SELECT} WHERE scope=? AND review_status='staged' AND (expires_at IS NULL OR expires_at > ?) ORDER BY created_at ASC,id ASC"
                ),
                vec![request.scope.to_owned(), now],
            )
        };
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(args.iter()), record_from_row)?;
        let mut matched = Vec::new();
        for row in rows {
            let record = row?;
            if admits_record(&record, &request.filters, None, None, request.as_of, None) {
                matched.push(record.memory);
            }
        }
        let total = matched.len();
        let page: Vec<Memory> = matched
            .into_iter()
            .skip(request.offset)
            .take(request.limit)
            .collect();
        let next_cursor = (request.offset + page.len() < total)
            .then(|| (request.offset + page.len()).to_string());
        Ok(ListPage {
            items: page,
            next_cursor,
            total,
        })
    }

    /// Reads `query_log` rows with optional `scope`, `client_id` (`actor`), `as_of`, and cursor.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite access fails.
    pub fn query_log_filtered(
        &self,
        request: &QueryLogRequest<'_>,
    ) -> Result<(Vec<Value>, Option<String>), StoreError> {
        let conn = self.lock()?;
        let mut statement = conn.prepare(
            "SELECT id,tool,query_text,params,duration_ms,created_at,actor,scope,session \
             FROM query_log ORDER BY created_at DESC,id DESC LIMIT ?",
        )?;
        let fetch_limit = i64::try_from(
            request
                .offset
                .saturating_add(request.limit)
                .saturating_mul(4)
                .clamp(100, 10_000),
        )
        .unwrap_or(10_000);
        let rows = statement.query_map([fetch_limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
            ))
        })?;
        let mut matched = Vec::new();
        for row in rows {
            let (id, tool, query_text, params, duration_ms, created_at, actor, scope, session) =
                row?;
            if !request.scope.is_empty() && scope.as_deref() != Some(request.scope) {
                continue;
            }
            if !request.client_id.is_empty() && actor.as_deref() != Some(request.client_id) {
                continue;
            }
            if let Some(as_of) = request.as_of
                && let Some(parsed) = crate::gotime::parse(&created_at)
                && parsed > as_of
            {
                continue;
            }
            matched.push(sorted(json!({
                "id": id,
                "tool": tool,
                "query_text": query_text,
                "params": params,
                "duration_ms": duration_ms,
                "created_at": created_at,
                "actor": actor,
                "scope": scope,
                "session": session,
            })));
        }
        let total = matched.len();
        let page: Vec<Value> = matched
            .into_iter()
            .skip(request.offset)
            .take(request.limit)
            .collect();
        let next_cursor = (request.offset + page.len() < total)
            .then(|| (request.offset + page.len()).to_string());
        Ok((page, next_cursor))
    }

    /// Loads one memory and enforces `client_id` access control on its metadata.
    ///
    /// # Errors
    /// Returns [`StoreError`] when SQLite queries fail.
    pub fn get_for_client(&self, id: &str, client_id: &str) -> Result<Option<Memory>, StoreError> {
        let conn = self.lock()?;
        let Some(record) = load_record(&conn, id)? else {
            return Ok(None);
        };
        let filters = SearchFilters {
            policy: crate::PolicyFilter {
                client_id: client_id.to_owned(),
                ..Default::default()
            },
            ..Default::default()
        };
        if !metadata_admits(
            &record.memory.metadata,
            record.memory.created_at,
            &record.superseded_by,
            &filters,
        ) {
            return Ok(None);
        }
        Ok(Some(record.memory))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_superseded_store() -> (Store, String, String) {
        let store = Store::open_in_memory().expect("open store");
        let kept = store
            .set_with_options(
                "corekit migration release checklist",
                "global",
                "reference",
                serde_json::Map::new(),
                &crate::SetOptions {
                    actor: "test".into(),
                    ..Default::default()
                },
            )
            .expect("set kept");
        let old = store
            .set_with_options(
                "corekit legacy checklist",
                "global",
                "reference",
                serde_json::Map::new(),
                &crate::SetOptions::default(),
            )
            .expect("set old");
        {
            let conn = store.lock().expect("lock");
            conn.execute(
                "UPDATE memories SET embedding_source='ollama', valid_from='2026-01-01 00:00:00 +0000 UTC', valid_to='2026-06-01 00:00:00 +0000 UTC' WHERE id=?",
                [&kept.id],
            )
            .expect("update kept");
            conn.execute(
                "UPDATE memories SET superseded_by=? WHERE id=?",
                [&kept.id, &old.id],
            )
            .expect("mark superseded");
        }
        (store, kept.id, old.id)
    }

    #[test]
    fn offline_lexical_cli_fallback_finds_ollama_rows() {
        let (store, kept_id, _) = seed_superseded_store();
        let cli_hits = store
            .search_lexical_cli("corekit checklist", "global", 5)
            .expect("cli lexical");
        assert_eq!(cli_hits.len(), 1);
        assert_eq!(cli_hits[0].memory.id, kept_id);
    }

    #[test]
    fn hybrid_search_filters_superseded_and_temporal_bounds() {
        let (store, kept_id, _) = seed_superseded_store();
        let exclude_filters = SearchFilters {
            trust: crate::TrustFilter {
                exclude_superseded: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let res_excluded = store
            .search_hybrid(&HybridSearchRequest {
                query: "corekit checklist",
                embedding: None,
                scopes: &[],
                filters: &exclude_filters,
                from: Some(parse_bound_timestamp("2026-02-01", false).unwrap()),
                to: Some(parse_bound_timestamp("2026-02-01", true).unwrap()),
                window: None,
                min_score: 0.0,
                prefilter: false,
                with_evidence: false,
                offset: 0,
                limit: 10,
                log_actor: "",
                log_session: "",
                log_params: None,
            })
            .expect("hybrid excluded");
        assert_eq!(res_excluded.hits.len(), 1);
        assert_eq!(res_excluded.hits[0].memory.id, kept_id);

        let include_filters = SearchFilters::default();
        let res_included = store
            .search_hybrid(&HybridSearchRequest {
                query: "corekit checklist",
                embedding: None,
                scopes: &[],
                filters: &include_filters,
                from: None,
                to: None,
                window: None,
                min_score: 0.0,
                prefilter: false,
                with_evidence: false,
                offset: 0,
                limit: 10,
                log_actor: "",
                log_session: "",
                log_params: None,
            })
            .expect("hybrid included");
        assert_eq!(res_included.hits.len(), 2);

        let res_after_valid = store
            .search_hybrid(&HybridSearchRequest {
                query: "corekit checklist",
                embedding: None,
                scopes: &[],
                filters: &exclude_filters,
                from: Some(parse_bound_timestamp("2026-07-01", false).unwrap()),
                to: None,
                window: None,
                min_score: 0.0,
                prefilter: false,
                with_evidence: false,
                offset: 0,
                limit: 10,
                log_actor: "",
                log_session: "",
                log_params: None,
            })
            .expect("hybrid out-of-window");
        assert_eq!(res_after_valid.hits.len(), 0);
    }
}
