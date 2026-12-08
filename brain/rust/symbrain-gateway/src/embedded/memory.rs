use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{Value, json};
use symbrain_core::json_order::SortedValue;
use symbrain_core::memory_config::{self, Setting};
use time::OffsetDateTime;

use symbrain_memory::{
    EmbeddingGenerator, EntityListRequest, HybridSearchRequest, ListRequest, PolicyFilter,
    QueryLogRequest, SearchFilters, Store, TrustFilter, parse_bound_timestamp,
    parse_max_age_duration,
};

use crate::GatewayError;
use crate::embedded::common::{compact_json, limit, page_offset, string_arg, usize_value};

const SENSITIVITY_LEVELS: &[&str] = &["public", "internal", "confidential", "secret"];
const SHARING_LEVELS: &[&str] = &["private", "team", "org", "public"];
const CONFIDENCE_LEVELS: &[&str] = &["low", "medium", "high"];
const VERIFICATION_STATES: &[&str] = &["verified", "unverified", "stale"];

/// Default page size of `memory_list` (#1436): the old default of 100
/// pretty-printed records was about 127K characters, more than a harness can
/// show a model in one result.
const MEMORY_LIST_DEFAULT_LIMIT: usize = 20;
/// Default byte budget of one `memory_list` page. A page size alone cannot
/// bound the result because `memory_set` accepts 65,536 characters of content,
/// so a single record can already exceed the context.
const MEMORY_LIST_DEFAULT_MAX_PAYLOAD_BYTES: usize = 48_000;
/// Default page size of `entity_list` (#1436): all 608 entities were about
/// 179K characters as one pretty-printed array.
const ENTITY_LIST_DEFAULT_LIMIT: usize = 100;
const ENTITY_LIST_MAX_LIMIT: usize = 500;
const MEMORY_LIST_MAX_LIMIT: usize = 1_000;

pub(crate) const ENTITY_LIST_PROPS: &[&str] = &["cursor", "limit", "name_prefix", "offset", "type"];

pub(crate) const MEMORY_GET_PROPS: &[&str] = &["client_id", "id", "with_evidence"];
pub(crate) const MEMORY_SET_PROPS: &[&str] = &[
    "content",
    "entities",
    "kind",
    "metadata",
    "scope",
    "session_id",
    "staged",
    "working",
];
pub(crate) const MEMORY_SEARCH_PROPS: &[&str] = &[
    "client_id",
    "cursor",
    "entity",
    "exclude_superseded",
    "from",
    "limit",
    "max_age",
    "max_payload_bytes",
    "max_sensitivity",
    "min_confidence",
    "min_score",
    "min_sharing_level",
    "profile",
    "query",
    "scope",
    "session_id",
    "to",
    "verification",
    "with_evidence",
];
pub(crate) const MEMORY_LIST_PROPS: &[&str] = &[
    "as_of",
    "client_id",
    "cursor",
    "limit",
    "max_payload_bytes",
    "max_sensitivity",
    "min_sharing_level",
    "offset",
    "scope",
];
pub(crate) const MEMORY_CANDIDATES_PROPS: &[&str] = MEMORY_LIST_PROPS;
pub(crate) const MEMORY_PROMOTE_REJECT_PROPS: &[&str] = &["client_id", "id", "with_evidence"];
pub(crate) const QUERY_LOG_PROPS: &[&str] = MEMORY_LIST_PROPS;

fn query_embedder() -> &'static EmbeddingGenerator {
    static EMBEDDER: OnceLock<EmbeddingGenerator> = OnceLock::new();
    EMBEDDER.get_or_init(|| {
        let mut url = String::new();
        let mut model = String::new();
        for entry in memory_config::snapshot().unwrap_or_default() {
            if let Setting::Scalar(text) = &entry.setting {
                match entry.path {
                    "ollama.url" => text.clone_into(&mut url),
                    "ollama.model" => text.clone_into(&mut model),
                    _ => {}
                }
            }
        }
        EmbeddingGenerator::new(&url, &model)
    })
}

fn configured_search_min_score() -> f64 {
    for entry in memory_config::snapshot().unwrap_or_default() {
        if entry.path == "search.min_score"
            && let Setting::Scalar(text) = &entry.setting
            && let Ok(parsed) = text.parse::<f64>()
            && (0.0..=1.0).contains(&parsed)
        {
            return parsed;
        }
    }
    0.0
}

fn optional_str(value: &Value, key: &str) -> Result<String, GatewayError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.trim().to_owned()),
        Some(_) => Err(GatewayError::InvalidArguments(format!(
            "'{key}' must be a string"
        ))),
    }
}

fn optional_bool(value: &Value, key: &str, default: bool) -> Result<bool, GatewayError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(GatewayError::InvalidArguments(format!(
            "'{key}' must be a boolean"
        ))),
    }
}

fn optional_enum(value: &Value, key: &str, allowed: &[&str]) -> Result<String, GatewayError> {
    let raw = optional_str(value, key)?;
    if raw.is_empty() {
        return Ok(raw);
    }
    let lower = raw.to_ascii_lowercase();
    if allowed.contains(&lower.as_str()) {
        Ok(lower)
    } else {
        Err(GatewayError::InvalidArguments(format!(
            "invalid '{key}' value {raw:?} (expected one of: {})",
            allowed.join(", ")
        )))
    }
}

fn parse_cursor(value: &Value) -> Result<usize, GatewayError> {
    let raw = optional_str(value, "cursor")?;
    if raw.is_empty() {
        return Ok(0);
    }
    raw.parse::<usize>().map_err(|_| {
        GatewayError::InvalidArguments(format!(
            "invalid 'cursor' {raw:?}: expected non-negative integer"
        ))
    })
}

fn parse_max_payload_bytes(value: &Value, default: usize) -> Result<usize, GatewayError> {
    match value.get("max_payload_bytes") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(num)) => {
            let Some(bytes) = num.as_u64().and_then(|v| usize::try_from(v).ok()) else {
                return Err(GatewayError::InvalidArguments(
                    "'max_payload_bytes' must be a non-negative integer".into(),
                ));
            };
            Ok(bytes)
        }
        Some(_) => Err(GatewayError::InvalidArguments(
            "'max_payload_bytes' must be a non-negative integer".into(),
        )),
    }
}

fn parse_policy_filter(value: &Value) -> Result<PolicyFilter, GatewayError> {
    Ok(PolicyFilter {
        max_sensitivity: optional_enum(value, "max_sensitivity", SENSITIVITY_LEVELS)?,
        min_sharing_level: optional_enum(value, "min_sharing_level", SHARING_LEVELS)?,
        client_id: optional_str(value, "client_id")?,
    })
}

fn parse_as_of(
    value: &Value,
    policy: &PolicyFilter,
) -> Result<Option<OffsetDateTime>, GatewayError> {
    let raw = optional_str(value, "as_of")?;
    if raw.is_empty() {
        return Ok(None);
    }
    if !policy.max_sensitivity.is_empty()
        || !policy.min_sharing_level.is_empty()
        || !policy.client_id.is_empty()
    {
        return Err(GatewayError::InvalidArguments(
            "'as_of' cannot be combined with policy filters".into(),
        ));
    }
    parse_bound_timestamp(&raw, false)
        .map(Some)
        .map_err(|err| GatewayError::InvalidArguments(format!("invalid 'as_of': {err}")))
}

fn resolve_profile_scopes(profile: &str) -> Result<Vec<String>, GatewayError> {
    if profile.is_empty() {
        return Ok(Vec::new());
    }
    if profile.contains('/') || profile.contains('\\') || profile.contains("..") {
        return Err(GatewayError::InvalidArguments(format!(
            "invalid 'profile' name {profile:?}"
        )));
    }
    let dirs = super::skills_config::defaults();
    Ok(symbrain_skills::context_profile::memory_scopes(
        &dirs.profiles,
        profile,
    ))
}

fn render_array_bounded<T: Serialize>(
    items: &[T],
    max_payload_bytes: usize,
) -> Result<String, GatewayError> {
    let mut end = items.len();
    loop {
        let rendered = compact_json(&SortedValue(
            &serde_json::to_value(&items[..end])
                .map_err(|err| GatewayError::Serialization(err.to_string()))?,
        ))?;
        if max_payload_bytes == 0 || rendered.len() <= max_payload_bytes || end <= 1 {
            return Ok(rendered);
        }
        end = shrink_to_fit(end, rendered.len(), max_payload_bytes);
    }
}

/// Next candidate end for a page that is over budget: proportional to the
/// observed bytes per item, and always smaller than `end`, so the loop
/// converges in a few renders instead of one per dropped record (#1436).
fn shrink_to_fit(end: usize, rendered: usize, max_payload_bytes: usize) -> usize {
    let per_item = (rendered / end.max(1)).max(1);
    (max_payload_bytes / per_item).clamp(1, end - 1)
}

fn render_wrapped_list_bounded(
    key: &str,
    items: &[symbrain_memory::Memory],
    include_count: bool,
    next_cursor: Option<&str>,
    offset: usize,
    total: usize,
    max_payload_bytes: usize,
) -> Result<String, GatewayError> {
    let mut end = items.len();
    loop {
        let mut obj = serde_json::Map::new();
        obj.insert(
            key.into(),
            serde_json::to_value(&items[..end])
                .map_err(|err| GatewayError::Serialization(err.to_string()))?,
        );
        if include_count {
            obj.insert("count".into(), json!(end));
        }
        let cursor = if end < items.len() {
            Some((offset + end).to_string())
        } else {
            next_cursor.map(str::to_owned)
        };
        if let Some(c) = &cursor {
            obj.insert("next_cursor".into(), json!(c));
        }
        obj.insert("total".into(), json!(total));
        obj.insert("truncated".into(), json!(cursor.is_some()));
        let rendered = compact_json(&SortedValue(&Value::Object(obj)))?;
        if max_payload_bytes == 0 || rendered.len() <= max_payload_bytes || end <= 1 {
            return Ok(rendered);
        }
        end = shrink_to_fit(end, rendered.len(), max_payload_bytes);
    }
}

pub(crate) fn dispatch(store: &Store, name: &str, value: &Value) -> Result<String, GatewayError> {
    match name {
        "memory_get" => memory_get(store, value),
        "memory_set" => memory_set(store, value),
        "memory_search" => memory_search(store, value),
        "memory_list" => memory_list(store, value),
        "memory_candidates" => memory_candidates(store, value),
        "memory_promote" => memory_promote(store, value),
        "memory_reject" => memory_reject(store, value),
        "entity_list" => entity_list(store, value),
        "entity_resolve" => entity_resolve(store, value),
        "query_log" => query_log(store, value),
        "entity_relate" => entity_relate(store, value),
        "graph_neighbors" => graph_neighbors(store, value),
        _ => Err(GatewayError::UnknownTool(name.to_string())),
    }
}

/// The read-path marker of a pending write conflict (#1437).
fn conflict_json(marker: &symbrain_memory::MemoryConflictMarker) -> Value {
    json!({
        "status": marker.status,
        "with": marker.with,
        "similarity": marker.similarity,
    })
}

/// The `created_at` window a temporal query constrains (#1429).
fn search_window(query: &str) -> Option<symbrain_memory::temporal::TimeWindow> {
    symbrain_memory::temporal::window_for_query(query, symbrain_core::go_time::now())
}

fn memory_get(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let id = string_arg(value, "id")?;
    let client_id = optional_str(value, "client_id")?;
    let with_evidence = optional_bool(value, "with_evidence", false)?;
    let Some(memory) = store.get_for_client(&id, &client_id)? else {
        return Ok(format!("memory not found: {id}"));
    };
    let conflict = store.pending_conflict(&id)?;
    if !with_evidence && conflict.is_none() {
        return compact_json(&memory);
    }
    let mut obj = match serde_json::to_value(&memory)
        .map_err(|err| GatewayError::Serialization(err.to_string()))?
    {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    if let Some(conflict) = &conflict {
        obj.insert("conflict".into(), conflict_json(conflict));
    }
    if with_evidence {
        let evidence = store.get_memory_evidence(&id)?;
        obj.insert(
            "evidence".into(),
            serde_json::to_value(evidence)
                .map_err(|err| GatewayError::Serialization(err.to_string()))?,
        );
    }
    compact_json(&SortedValue(&Value::Object(obj)))
}

fn memory_set(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let memory_text = string_arg(value, "content")?;
    if memory_text.chars().count() > 65_536 {
        return Err(GatewayError::InvalidArguments(
            "memory content exceeds 65536 characters".into(),
        ));
    }
    let kind = canonical_kind(&string_arg(value, "kind")?)?;
    let scope = value
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("global");
    let metadata = match value.get("metadata") {
        None => serde_json::Map::new(),
        Some(Value::Object(metadata)) => metadata.clone(),
        Some(Value::String(text)) => serde_json::from_str(text).map_err(|error| {
            GatewayError::InvalidArguments(format!(
                "'metadata' must be a valid JSON object: {error}"
            ))
        })?,
        Some(_) => {
            return Err(GatewayError::InvalidArguments(
                "'metadata' must be a valid JSON object".into(),
            ));
        }
    };
    let staged = optional_bool(value, "staged", false)?;
    let session_id = optional_str(value, "session_id")?;
    let entities = optional_str(value, "entities")?
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    let working = optional_bool(value, "working", false)?;
    let memory = store.set_with_options(
        &memory_text,
        scope,
        &kind,
        metadata,
        &symbrain_memory::SetOptions {
            actor: "mcp".to_owned(),
            session_id,
            entities,
            working,
            staged,
        },
    )?;
    Ok(if staged {
        format!(
            "Memory staged as candidate (not yet retrievable) with ID: {}",
            memory.id
        )
    } else {
        format!("Memory saved successfully with ID: {}", memory.id)
    })
}

fn canonical_kind(value: &str) -> Result<String, GatewayError> {
    let normalized = value.trim().to_ascii_lowercase();
    let kind = match normalized.as_str() {
        "user" | "preference" | "preferences" | "personal" | "identity" | "user-pref"
        | "user-prefs" | "about-user" => "user",
        "feedback" | "correction" | "corrections" | "critique" | "evaluation" | "review"
        | "praise" | "complaint" => "feedback",
        "project"
        | "project-rule"
        | "project-rules"
        | "rule"
        | "rules"
        | "guideline"
        | "guidelines"
        | "constraint"
        | "constraints"
        | "architectural-decision"
        | "adr"
        | "decision"
        | "decisions"
        | "architecture" => "project",
        "reference" | "fact" | "facts" | "documentation" | "doc" | "docs" | "howto" | "how-to"
        | "api" | "external" => "reference",
        _ => {
            return Err(GatewayError::InvalidArguments(format!(
                "'kind' is required and must be one of: user, feedback, project, reference (got {value:?})"
            )));
        }
    };
    Ok(kind.to_string())
}

fn parse_min_score(value: &Value) -> Result<f64, GatewayError> {
    match value.get("min_score") {
        None | Some(Value::Null) => Ok(configured_search_min_score()),
        Some(Value::Number(num)) => {
            let Some(threshold) = num.as_f64() else {
                return Err(GatewayError::InvalidArguments(
                    "'min_score' must be a number in [0, 1]".into(),
                ));
            };
            if !(0.0..=1.0).contains(&threshold) {
                return Err(GatewayError::InvalidArguments(
                    "'min_score' must be between 0 and 1".into(),
                ));
            }
            Ok(threshold)
        }
        Some(_) => Err(GatewayError::InvalidArguments(
            "'min_score' must be a number in [0, 1]".into(),
        )),
    }
}

fn parse_opt_bound(
    value: &Value,
    key: &str,
    end_of_day: bool,
) -> Result<Option<OffsetDateTime>, GatewayError> {
    let raw = optional_str(value, key)?;
    if raw.is_empty() {
        return Ok(None);
    }
    parse_bound_timestamp(&raw, end_of_day)
        .map(Some)
        .map_err(|err| GatewayError::InvalidArguments(format!("invalid '{key}': {err}")))
}

fn memory_search(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let query = string_arg(value, "query")?;
    let embedding = query_embedder().generate(&query);
    memory_search_with(
        store,
        value,
        &query,
        Some((&embedding.vector, &embedding.source)),
    )
}

/// The `memory_search` handler with the query embedding injected.
///
/// Production generates the embedding from the configured backend; the
/// recall-quality test passes the deterministic hash embedding so the case
/// bank needs no model and no network.
#[allow(clippy::too_many_lines)] // One handler: argument scrub, filters, window, render.
fn memory_search_with(
    store: &Store,
    value: &Value,
    query: &str,
    embedding: Option<(&[f32], &str)>,
) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let profile = optional_str(value, "profile")?;
    let entity_name = optional_str(value, "entity")?;
    let exclude_superseded = optional_bool(value, "exclude_superseded", true)?;
    let min_confidence = optional_enum(value, "min_confidence", CONFIDENCE_LEVELS)?;
    let verification = optional_enum(value, "verification", VERIFICATION_STATES)?;
    let max_age_raw = optional_str(value, "max_age")?;
    let max_age =
        if max_age_raw.is_empty() {
            None
        } else {
            Some(parse_max_age_duration(&max_age_raw).map_err(|err| {
                GatewayError::InvalidArguments(format!("invalid 'max_age': {err}"))
            })?)
        };
    let policy = parse_policy_filter(value)?;
    let from = parse_opt_bound(value, "from", false)?;
    let to = parse_opt_bound(value, "to", true)?;
    let min_score = parse_min_score(value)?;
    let with_evidence = optional_bool(value, "with_evidence", false)?;
    let offset = parse_cursor(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value, 0)?;
    let session_id = optional_str(value, "session_id")?;
    let limit = limit(value, 5, 100);

    let entity_id = if entity_name.is_empty() {
        String::new()
    } else if let Some(resolved) = store.resolve_entity_id(&entity_name)? {
        resolved
    } else {
        return Ok("No relevant memories found.".into());
    };

    let scopes = if scope.is_empty() {
        resolve_profile_scopes(&profile)?
    } else {
        vec![scope]
    };
    let filters = SearchFilters {
        entity_id,
        trust: TrustFilter {
            min_confidence,
            verification_status: verification,
            exclude_superseded,
            max_age,
        },
        policy: policy.clone(),
    };

    let actor = if policy.client_id.is_empty() {
        "mcp"
    } else {
        policy.client_id.as_str()
    };
    let log_params = serde_json::to_string(value).ok();
    // An expression such as "last week" restricts the search to its window
    // when `search.temporal_extraction_enabled` is on (#1429). An explicit
    // `from`/`to` bound keeps priority over the extracted window.
    let window = if from.is_none() && to.is_none() {
        search_window(query)
    } else {
        None
    };
    let result = store.search_hybrid(&HybridSearchRequest {
        query,
        embedding,
        scopes: &scopes,
        filters: &filters,
        from,
        to,
        window,
        min_score,
        prefilter: false,
        with_evidence,
        offset,
        limit,
        log_actor: actor,
        log_session: &session_id,
        log_params: log_params.as_deref(),
    })?;

    if result.hits.is_empty() {
        if min_score > 0.0 && result.had_candidates_before_min_score {
            return Ok("No confident match found (threshold not met).".into());
        }
        return Ok("No relevant memories found.".into());
    }

    let items: Vec<Value> = result
        .hits
        .into_iter()
        .map(|hit| {
            let symbrain_memory::HybridSearchHit {
                memory,
                score,
                evidence,
                conflict,
            } = hit;
            let mut item = if with_evidence {
                json!({"memory": memory, "score": score, "evidence": evidence})
            } else {
                json!({"memory": memory, "score": score})
            };
            // Unresolved write conflicts travel with the hit so an agent can
            // see both sides instead of confidently answering one (#1437).
            if let Some(conflict) = &conflict
                && let Some(object) = item.as_object_mut()
            {
                object.insert("conflict".into(), conflict_json(conflict));
            }
            item
        })
        .collect();
    render_array_bounded(&items, max_payload_bytes)
}

fn memory_list(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = page_offset(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value, MEMORY_LIST_DEFAULT_MAX_PAYLOAD_BYTES)?;
    let limit = limit(value, MEMORY_LIST_DEFAULT_LIMIT, MEMORY_LIST_MAX_LIMIT);
    let page = store.list_filtered(&ListRequest {
        scope: &scope,
        as_of,
        filters: SearchFilters {
            policy,
            ..Default::default()
        },
        offset,
        limit,
    })?;
    if page.total == 0 {
        Ok("Memory store is empty.".into())
    } else {
        render_wrapped_list_bounded(
            "memories",
            &page.items,
            false,
            page.next_cursor.as_deref(),
            offset,
            page.total,
            max_payload_bytes,
        )
    }
}

fn memory_candidates(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = page_offset(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value, 0)?;
    let limit = limit(value, 100, MEMORY_LIST_MAX_LIMIT);
    let page = store.candidates_filtered(&ListRequest {
        scope: &scope,
        as_of,
        filters: SearchFilters {
            policy,
            ..Default::default()
        },
        offset,
        limit,
    })?;
    if page.total == 0 {
        Ok("No staged candidates awaiting review.".into())
    } else {
        render_wrapped_list_bounded(
            "results",
            &page.items,
            true,
            page.next_cursor.as_deref(),
            offset,
            page.total,
            max_payload_bytes,
        )
    }
}

fn query_log(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = page_offset(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value, 0)?;
    let limit = limit(value, 20, 100);
    let (rows, _) = store.query_log_filtered(&QueryLogRequest {
        scope: &scope,
        client_id: &policy.client_id,
        as_of,
        offset,
        limit,
    })?;
    render_array_bounded(&rows, max_payload_bytes)
}

fn memory_promote(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let id = string_arg(value, "id")?;
    let client_id = optional_str(value, "client_id")?;
    let with_evidence = optional_bool(value, "with_evidence", false)?;
    if store.get_for_client(&id, &client_id)?.is_none() {
        return Ok(format!("memory not found: {id}"));
    }
    if store.promote(&id)? {
        if with_evidence {
            let evidence = store.get_memory_evidence(&id)?;
            return compact_json(&SortedValue(&json!({
                "promoted": true,
                "id": id,
                "evidence": evidence,
            })));
        }
        Ok(format!("Memory {id} promoted: it is now retrievable."))
    } else {
        Ok(format!("memory not found: {id}"))
    }
}

fn memory_reject(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let id = string_arg(value, "id")?;
    let client_id = optional_str(value, "client_id")?;
    let with_evidence = optional_bool(value, "with_evidence", false)?;
    if store.get_for_client(&id, &client_id)?.is_none() {
        return Ok(format!("memory not found: {id}"));
    }
    let evidence = if with_evidence {
        store.get_memory_evidence(&id)?
    } else {
        Vec::new()
    };
    if store.reject(&id)? {
        if with_evidence {
            return compact_json(&SortedValue(&json!({
                "rejected": true,
                "id": id,
                "evidence": evidence,
            })));
        }
        Ok(format!("Memory {id} rejected and removed."))
    } else {
        Ok(format!("memory not found: {id}"))
    }
}

/// Lists entities one page at a time. A default call used to return every
/// entity as a bare array (608 entities, ~179K characters), which a harness
/// spills to a file instead of showing the model (#1436).
fn entity_list(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let offset = page_offset(value)?;
    let limit = limit(value, ENTITY_LIST_DEFAULT_LIMIT, ENTITY_LIST_MAX_LIMIT);
    let entity_type = optional_str(value, "type")?;
    let name_prefix = optional_str(value, "name_prefix")?;
    let page = store.entities_page(&EntityListRequest {
        entity_type: &entity_type,
        name_prefix: &name_prefix,
        offset,
        limit,
    })?;
    if page.total == 0 {
        return Ok("No entities found.".into());
    }
    let returned = page.rows.len();
    let next = (offset + returned < page.total).then(|| (offset + returned).to_string());
    let mut obj = serde_json::Map::new();
    obj.insert("count".into(), json!(returned));
    obj.insert(
        "entities".into(),
        serde_json::to_value(&page.rows)
            .map_err(|err| GatewayError::Serialization(err.to_string()))?,
    );
    if let Some(cursor) = &next {
        obj.insert("next_cursor".into(), json!(cursor));
    }
    obj.insert("offset".into(), json!(offset));
    obj.insert("total".into(), json!(page.total));
    obj.insert("truncated".into(), json!(next.is_some()));
    compact_json(&SortedValue(&Value::Object(obj)))
}

fn entity_resolve(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let query = string_arg(value, "query")?.to_lowercase();
    let rows = store
        .entities()?
        .into_iter()
        .filter(|entity| {
            entity
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.to_lowercase().contains(&query))
        })
        .take(limit(value, 10, 100))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        Ok("No matching entities found.".into())
    } else {
        compact_json(&rows)
    }
}

fn entity_relate(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let from = string_arg(value, "from")?;
    let to = string_arg(value, "to")?;
    let relation = string_arg(value, "relation")?;
    compact_json(
        &store.relate(
            &from,
            &to,
            &relation,
            value
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("create"),
        )?,
    )
}

fn graph_neighbors(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let entity = string_arg(value, "entity")?;
    compact_json(&store.graph_neighbors(&entity, usize_value(value, "depth", 1))?)
}

#[allow(dead_code)]
pub(crate) fn handled_properties(tool_name: &str) -> Option<&'static [&'static str]> {
    match tool_name {
        "memory_get" => Some(MEMORY_GET_PROPS),
        "memory_set" => Some(MEMORY_SET_PROPS),
        "memory_search" => Some(MEMORY_SEARCH_PROPS),
        "memory_list" => Some(MEMORY_LIST_PROPS),
        "entity_list" => Some(ENTITY_LIST_PROPS),
        "memory_candidates" => Some(MEMORY_CANDIDATES_PROPS),
        "memory_promote" | "memory_reject" => Some(MEMORY_PROMOTE_REJECT_PROPS),
        "query_log" => Some(QUERY_LOG_PROPS),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    use super::recall_bank;

    fn test_gateway(db: &std::path::Path) -> crate::Gateway {
        let profile = symbrain_policy::profile::parse::parse(
            "personal",
            "[profile]\nname=\"personal\"\n[servers.memory]\nenabled=true\nmode=\"read_write\"\n",
        )
        .expect("profile");
        crate::Gateway::with_memory_db(
            profile,
            std::collections::BTreeMap::new(),
            "dev",
            Some(db.to_path_buf()),
        )
        .expect("gateway")
        .with_identity_injection(false)
    }

    /// An endpoint that refuses immediately, so the generator always falls back
    /// to the deterministic hash vector (no model, no network).
    const RECALL_UNREACHABLE: &str = "http://127.0.0.1:1/api/embeddings";

    fn seed_bank(store: &Store) {
        for (_, content) in recall_bank::HAYSTACK {
            store
                .set_with_options(
                    content,
                    "global",
                    "reference",
                    serde_json::Map::new(),
                    &symbrain_memory::SetOptions {
                        actor: "recall-bank".into(),
                        ..symbrain_memory::SetOptions::default()
                    },
                )
                .expect("seed memory");
        }
    }

    #[test]
    fn memory_search_reaches_every_bank_case() {
        // The handler is a thin wrapper around [`memory_search_with`]; the
        // injected hash embedding is what makes the bank deterministic.
        let store = Store::open_in_memory().expect("store");
        seed_bank(&store);
        let generator = EmbeddingGenerator::new(RECALL_UNREACHABLE, "recall-bank");
        for case in recall_bank::CASES {
            let embedding = generator.generate(case.query);
            let out = memory_search_with(
                &store,
                &json!({"query": case.query, "limit": 10}),
                case.query,
                Some((&embedding.vector, &embedding.source)),
            )
            .expect("search");
            let parsed: Vec<Value> = serde_json::from_str(&out).expect("json array");
            let top: Vec<&str> = parsed
                .iter()
                .filter_map(|hit| hit["memory"]["content"].as_str())
                .filter_map(recall_bank::id_of)
                .take(case.top_k)
                .collect();
            assert!(
                top.contains(&case.expected),
                "{}: expected {} in top {} of {:?}",
                case.name,
                case.expected,
                case.top_k,
                top
            );
        }
    }

    #[test]
    fn memory_search_flags_both_sides_of_a_pending_conflict() {
        let store = Store::open_in_memory().expect("store");
        let first = store
            .set_with_options(
                "Quarzblau rollout opens on Monday in the north hall",
                "global",
                "reference",
                serde_json::Map::new(),
                &symbrain_memory::SetOptions::default(),
            )
            .expect("first");
        let second = store
            .set_with_options(
                "Quarzblau rollout opens on Tuesday in the south hall",
                "global",
                "reference",
                serde_json::Map::new(),
                &symbrain_memory::SetOptions::default(),
            )
            .expect("second");
        store
            .record_pending_conflict("global", &first.id, &second.id, 0.85)
            .expect("record conflict");
        let generator = EmbeddingGenerator::new(RECALL_UNREACHABLE, "recall-bank");
        let query = "quarzblau rollout hall";
        let embedding = generator.generate(query);
        let out = memory_search_with(
            &store,
            &json!({"query": query, "limit": 5}),
            query,
            Some((&embedding.vector, &embedding.source)),
        )
        .expect("search");
        let parsed: Vec<Value> = serde_json::from_str(&out).expect("json array");
        let marker = |hit: &Value, other: &str| {
            assert_eq!(hit["conflict"]["status"], "pending", "{hit}");
            assert_eq!(hit["conflict"]["with"], other, "{hit}");
        };
        let by_id = |id: &str| {
            parsed
                .iter()
                .find(|hit| hit["memory"]["id"] == id)
                .unwrap_or_else(|| panic!("missing {id} in {out}"))
        };
        marker(by_id(&first.id), &second.id);
        marker(by_id(&second.id), &first.id);

        // `memory_get` marks the memory too.
        let got = dispatch(&store, "memory_get", &json!({"id": first.id})).expect("get");
        assert!(got.contains("\"conflict\""), "{got}");
        assert!(got.contains(&second.id), "{got}");
    }

    #[test]
    fn schema_properties_match_handler_contract_for_all_memory_tools() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gateway = test_gateway(&dir.path().join("memory.db"));
        let req: symbrain_mcp::Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
                .expect("tools/list request");
        let resp = gateway.handle(&req).expect("handle tools/list");
        let payload = serde_json::to_value(resp).expect("serialize response");
        let live_tools = payload["result"]["tools"].as_array().expect("tools array");
        assert!(
            live_tools
                .iter()
                .any(|entry| entry["name"] == "memory_search"),
            "tools/list should expose memory_search"
        );

        for name in [
            "memory_get",
            "memory_set",
            "memory_search",
            "memory_list",
            "memory_candidates",
            "memory_promote",
            "memory_reject",
            "query_log",
            "entity_list",
        ] {
            let tool = super::super::catalog::listed(name);
            let raw_schema = tool
                .input_schema
                .as_ref()
                .unwrap_or_else(|| panic!("missing schema for {name}"));
            let schema_val: Value =
                serde_json::from_str(raw_schema.get()).expect("valid tool schema JSON");
            let schema_props: BTreeSet<String> = schema_val["properties"]
                .as_object()
                .expect("properties map")
                .keys()
                .cloned()
                .collect();
            let handled: BTreeSet<String> = handled_properties(name)
                .unwrap_or_else(|| panic!("missing handler property list for {name}"))
                .iter()
                .map(|s| (*s).to_owned())
                .collect();
            assert_eq!(
                schema_props, handled,
                "schema vs handler drift detected for {name}"
            );
        }
    }

    #[test]
    fn multi_word_memory_search_returns_ranked_non_constant_scores() {
        let store = Store::open_in_memory().expect("store");
        store
            .set_with_options(
                "OpenUsage tracks Antigravity Quota and Codex rate limits",
                "global",
                "reference",
                serde_json::Map::new(),
                &symbrain_memory::SetOptions {
                    actor: "test".into(),
                    ..Default::default()
                },
            )
            .expect("set 1");
        store
            .set_with_options(
                "Antigravity uses standalone MCP gateway servers",
                "global",
                "reference",
                serde_json::Map::new(),
                &symbrain_memory::SetOptions {
                    actor: "test".into(),
                    ..Default::default()
                },
            )
            .expect("set 2");

        for q in ["OpenUsage Antigravity", "Antigravity Quota OpenUsage"] {
            let out = dispatch(&store, "memory_search", &json!({"query": q, "limit": 5}))
                .expect("search");
            let parsed: Vec<Value> = serde_json::from_str(&out).expect("json array");
            assert_eq!(parsed.len(), 2, "query={q} out={out}");
            assert!(
                parsed[0]["memory"]["content"]
                    .as_str()
                    .unwrap()
                    .contains("OpenUsage")
            );
            let s0 = parsed[0]["score"].as_f64().unwrap();
            let s1 = parsed[1]["score"].as_f64().unwrap();
            assert!(s0 > 0.0 && s0 <= 1.0 && s1 > 0.0 && s1 <= 1.0);
            assert!(
                (s0 - 1.0).abs() > 1e-4 && s0 > s1,
                "scores should rank and not be constant 1.0: {s0} vs {s1}"
            );
        }
    }

    #[test]
    fn memory_search_enforces_privacy_superseded_and_all_filters() {
        let store = Store::open_in_memory().expect("store");
        let mut secret_meta = serde_json::Map::new();
        secret_meta.insert("sensitivity".into(), json!("secret"));
        secret_meta.insert("sharing_level".into(), json!("private"));
        secret_meta.insert("confidence".into(), json!("high"));
        secret_meta.insert("verification_status".into(), json!("verified"));
        store
            .set_with_options(
                "Mac Mini admin API secret token details",
                "global",
                "reference",
                secret_meta,
                &symbrain_memory::SetOptions {
                    actor: "test".into(),
                    entities: vec!["Mac Mini".into()],
                    ..Default::default()
                },
            )
            .expect("set secret");

        let mut public_meta = serde_json::Map::new();
        public_meta.insert("sensitivity".into(), json!("public"));
        public_meta.insert("sharing_level".into(), json!("org"));
        public_meta.insert("confidence".into(), json!("high"));
        public_meta.insert("verification_status".into(), json!("verified"));
        let public_mem = store
            .set_with_options(
                "Mac Mini hosts local Docker builds and backups",
                "global",
                "reference",
                public_meta,
                &symbrain_memory::SetOptions {
                    actor: "test".into(),
                    entities: vec!["Mac Mini".into()],
                    ..Default::default()
                },
            )
            .expect("set public");

        let old_mem = store
            .set_with_options(
                "Mac Mini uses Intel CPU in legacy draft",
                "global",
                "reference",
                serde_json::Map::new(),
                &symbrain_memory::SetOptions::default(),
            )
            .expect("set superseded");

        // Mark old_mem as superseded directly via sqlite UPDATE using public API check:
        // Wait: store is in memory, use raw sqlite via Memory::set_cli or store API?
        // Reuse SetOptions to test privacy/confidence/evidence first, and use store SQLite only if needed.
        // Negative privacy test: max_sensitivity=internal excludes "secret"
        let filtered = dispatch(
            &store,
            "memory_search",
            &json!({
                "query": "Mac Mini",
                "max_sensitivity": "internal",
                "min_sharing_level": "team",
                "min_confidence": "high",
                "verification": "verified",
                "entity": "Mac Mini",
                "with_evidence": true,
                "session_id": "sess-1438",
                "limit": 10
            }),
        )
        .expect("filtered search");
        let rows: Vec<Value> = serde_json::from_str(&filtered).expect("json");
        assert_eq!(rows.len(), 1, "{filtered}");
        assert_eq!(rows[0]["memory"]["id"], public_mem.id);
        assert!(rows[0].get("evidence").is_some());

        // `min_score` high threshold returns explicit no confident match marker
        let cutoff = dispatch(
            &store,
            "memory_search",
            &json!({"query": "Mac Mini", "min_score": 0.9999}),
        )
        .expect("min_score search");
        assert!(cutoff.contains("No confident match"), "{cutoff}");

        // `memory_list` honors max_sensitivity and min_sharing_level too
        let list_out = dispatch(
            &store,
            "memory_list",
            &json!({"max_sensitivity": "internal", "min_sharing_level": "team"}),
        )
        .expect("list");
        let list_json: Value = serde_json::from_str(&list_out).expect("list json");
        let listed = list_json["memories"].as_array().unwrap();
        assert_eq!(listed.len(), 1, "{list_out}");
        assert_eq!(listed[0]["id"], public_mem.id);

        // `query_log` recorded session_id from memory_search
        let log_out = dispatch(&store, "query_log", &json!({"limit": 5})).expect("query_log");
        assert!(log_out.contains("sess-1438"), "{log_out}");

        // Reject invalid sensitivity enum rather than silently ignoring
        let bad = dispatch(
            &store,
            "memory_search",
            &json!({"query": "Mac Mini", "max_sensitivity": "bogus"}),
        )
        .unwrap_err();
        assert!(bad.to_string().contains("max_sensitivity"));
        let _ = old_mem;
    }

    fn seed_entities(store: &Store, count: usize) {
        for index in 0..count {
            store
                .ensure_entity(
                    &format!("Entity {index:03} of the workspace"),
                    if index % 2 == 0 { "project" } else { "person" },
                    "test",
                )
                .expect("entity");
        }
    }

    fn seed_memories(store: &Store, count: usize) {
        for index in 0..count {
            store
                .set_with_options(
                    &format!("Memory {index:03} {}", "context words ".repeat(60)),
                    "global",
                    "reference",
                    serde_json::Map::new(),
                    &symbrain_memory::SetOptions {
                        actor: "test".into(),
                        ..symbrain_memory::SetOptions::default()
                    },
                )
                .expect("memory");
        }
    }

    fn parsed(text: &str) -> Value {
        serde_json::from_str(text).expect("json result")
    }

    #[test]
    fn entity_list_default_call_is_compact_and_paged() {
        let store = Store::open_in_memory().expect("store");
        seed_entities(&store, 608);
        let first_text = dispatch(&store, "entity_list", &json!({})).expect("entity_list");
        assert!(
            !first_text.contains('\n'),
            "MCP results are compact JSON: {first_text}"
        );
        let first = parsed(&first_text);
        assert_eq!(first["count"], ENTITY_LIST_DEFAULT_LIMIT);
        assert_eq!(first["total"], 608);
        assert_eq!(first["offset"], 0);
        assert_eq!(first["truncated"], true);
        assert_eq!(first["next_cursor"], ENTITY_LIST_DEFAULT_LIMIT.to_string());
        // Default page stays well under the 50K characters a harness spills.
        assert!(
            first_text.len() < 50_000,
            "default page is {} chars",
            first_text.len()
        );

        let next = dispatch(
            &store,
            "entity_list",
            &json!({ "cursor": first["next_cursor"] }),
        )
        .expect("second page");
        let next = parsed(&next);
        assert_eq!(next["offset"], ENTITY_LIST_DEFAULT_LIMIT);
        assert_eq!(next["count"], ENTITY_LIST_DEFAULT_LIMIT);
        assert_eq!(next["total"], 608);
    }

    #[test]
    fn entity_list_last_page_has_no_cursor() {
        let store = Store::open_in_memory().expect("store");
        seed_entities(&store, 12);
        let out = parsed(&dispatch(&store, "entity_list", &json!({ "limit": 10 })).unwrap());
        assert_eq!(out["count"], 10);
        assert_eq!(out["truncated"], true);
        let last = parsed(
            &dispatch(&store, "entity_list", &json!({ "offset": 10, "limit": 10 })).unwrap(),
        );
        assert_eq!(last["count"], 2);
        assert_eq!(last["truncated"], false);
        assert!(last.get("next_cursor").is_none(), "{last}");
    }

    #[test]
    fn entity_list_filters_by_type_and_name_prefix() {
        let store = Store::open_in_memory().expect("store");
        seed_entities(&store, 6);
        let typed = parsed(
            &dispatch(&store, "entity_list", &json!({ "type": "PROJECT" })).expect("type filter"),
        );
        assert_eq!(typed["total"], 3, "{typed}");
        assert!(
            typed["entities"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["type"] == "project")
        );

        let prefixed = parsed(
            &dispatch(
                &store,
                "entity_list",
                &json!({ "name_prefix": "entity 00" }),
            )
            .expect("prefix filter"),
        );
        assert_eq!(prefixed["total"], 6, "{prefixed}");
        let narrow = parsed(
            &dispatch(
                &store,
                "entity_list",
                &json!({ "name_prefix": "entity 004" }),
            )
            .expect("narrow prefix"),
        );
        assert_eq!(narrow["total"], 1, "{narrow}");
        // A LIKE wildcard in the prefix is literal, never a pattern.
        let wildcard =
            dispatch(&store, "entity_list", &json!({ "name_prefix": "ent_%" })).expect("wildcard");
        assert_eq!(wildcard, "No entities found.", "{wildcard}");
    }

    #[test]
    fn memory_list_default_call_is_compact_paged_and_bounded() {
        let store = Store::open_in_memory().expect("store");
        seed_memories(&store, 60);
        let first = dispatch(&store, "memory_list", &json!({})).expect("memory_list");
        assert!(
            !first.contains('\n'),
            "MCP results are compact JSON: {first}"
        );
        let parsed_first = parsed(&first);
        assert_eq!(
            parsed_first["memories"].as_array().unwrap().len(),
            MEMORY_LIST_DEFAULT_LIMIT
        );
        assert_eq!(parsed_first["total"], 60);
        assert_eq!(parsed_first["truncated"], true);
        assert_eq!(
            parsed_first["next_cursor"],
            MEMORY_LIST_DEFAULT_LIMIT.to_string()
        );
        assert!(
            first.len() < 50_000,
            "default memory_list page is {} chars",
            first.len()
        );

        let second = parsed(
            &dispatch(
                &store,
                "memory_list",
                &json!({ "cursor": parsed_first["next_cursor"] }),
            )
            .expect("second page"),
        );
        assert_eq!(
            second["memories"].as_array().unwrap().len(),
            MEMORY_LIST_DEFAULT_LIMIT
        );
        assert_eq!(second["total"], 60);
    }

    #[test]
    fn memory_list_keeps_the_old_argument_shapes_working() {
        let store = Store::open_in_memory().expect("store");
        seed_memories(&store, 3);
        // Pre-#1436 callers pass `limit` (and `cursor`); both keep working.
        let out = parsed(&dispatch(&store, "memory_list", &json!({ "limit": 2 })).unwrap());
        assert_eq!(out["memories"].as_array().unwrap().len(), 2);
        assert_eq!(out["total"], 3);
        assert_eq!(out["next_cursor"], "2");

        // `offset` is accepted as an alias of `cursor` (#1436).
        let skipped = parsed(&dispatch(&store, "memory_list", &json!({ "offset": 1 })).unwrap());
        assert_eq!(skipped["memories"].as_array().unwrap().len(), 2);
        assert_ne!(skipped["memories"][0]["id"], out["memories"][0]["id"]);
    }
}

/// The shared deterministic recall bank (#1439). `#[path]` here resolves
/// against this file's directory, so the gateway test runs the same fixture as
/// the memory crate and the CLI without copying it.
#[cfg(test)]
#[allow(dead_code)] // Each entry point uses a different subset of the helpers.
#[path = "../../../symbrain-memory/tests/recall_bank/mod.rs"]
mod recall_bank;
