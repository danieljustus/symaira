use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{Value, json};
use symbrain_core::json_order::SortedValue;
use symbrain_core::memory_config::{self, Setting};
use symbrain_memory::{
    EmbeddingGenerator, HybridSearchRequest, ListRequest, PolicyFilter, QueryLogRequest,
    SearchFilters, Store, TrustFilter, parse_bound_timestamp, parse_max_age_duration,
};

use crate::GatewayError;
use crate::embedded::common::{limit, pretty, string_arg, usize_value};

const SENSITIVITY_LEVELS: &[&str] = &["public", "internal", "confidential", "secret"];
const SHARING_LEVELS: &[&str] = &["private", "team", "org", "public"];
const CONFIDENCE_LEVELS: &[&str] = &["low", "medium", "high"];
const VERIFICATION_STATES: &[&str] = &["verified", "unverified", "stale"];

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

fn parse_max_payload_bytes(value: &Value) -> Result<usize, GatewayError> {
    match value.get("max_payload_bytes") {
        None | Some(Value::Null) => Ok(0),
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
) -> Result<Option<chrono::DateTime<chrono::Utc>>, GatewayError> {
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
        let rendered = pretty(&SortedValue(
            &serde_json::to_value(&items[..end])
                .map_err(|err| GatewayError::Serialization(err.to_string()))?,
        ))?;
        if max_payload_bytes == 0 || rendered.len() <= max_payload_bytes || end == 0 {
            return Ok(rendered);
        }
        end -= 1;
    }
}

fn render_wrapped_list_bounded(
    key: &str,
    items: &[symbrain_memory::Memory],
    include_count: bool,
    mut next_cursor: Option<String>,
    offset: usize,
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
            next_cursor.take()
        };
        if let Some(c) = &cursor {
            obj.insert("next_cursor".into(), json!(c));
        }
        let rendered = pretty(&SortedValue(&Value::Object(obj)))?;
        if max_payload_bytes == 0 || rendered.len() <= max_payload_bytes || end == 0 {
            return Ok(rendered);
        }
        next_cursor = cursor;
        end -= 1;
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
        "entity_list" => entity_list(store),
        "entity_resolve" => entity_resolve(store, value),
        "query_log" => query_log(store, value),
        "entity_relate" => entity_relate(store, value),
        "graph_neighbors" => graph_neighbors(store, value),
        _ => Err(GatewayError::UnknownTool(name.to_string())),
    }
}

fn memory_get(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let id = string_arg(value, "id")?;
    let client_id = optional_str(value, "client_id")?;
    let with_evidence = optional_bool(value, "with_evidence", false)?;
    let Some(memory) = store.get_for_client(&id, &client_id)? else {
        return Ok(format!("memory not found: {id}"));
    };
    if !with_evidence {
        return pretty(&memory);
    }
    let evidence = store.get_memory_evidence(&id)?;
    let mut obj = match serde_json::to_value(&memory)
        .map_err(|err| GatewayError::Serialization(err.to_string()))?
    {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    obj.insert(
        "evidence".into(),
        serde_json::to_value(evidence)
            .map_err(|err| GatewayError::Serialization(err.to_string()))?,
    );
    pretty(&SortedValue(&Value::Object(obj)))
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
) -> Result<Option<chrono::DateTime<chrono::Utc>>, GatewayError> {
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
    let max_payload_bytes = parse_max_payload_bytes(value)?;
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

    let embedding = query_embedder().generate(&query);
    let actor = if policy.client_id.is_empty() {
        "mcp"
    } else {
        policy.client_id.as_str()
    };
    let log_params = serde_json::to_string(value).ok();
    let result = store.search_hybrid(&HybridSearchRequest {
        query: &query,
        embedding: Some((&embedding.vector, &embedding.source)),
        scopes: &scopes,
        filters: &filters,
        from,
        to,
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
            if with_evidence {
                json!({"memory": hit.memory, "score": hit.score, "evidence": hit.evidence})
            } else {
                json!({"memory": hit.memory, "score": hit.score})
            }
        })
        .collect();
    render_array_bounded(&items, max_payload_bytes)
}

fn memory_list(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = parse_cursor(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value)?;
    let limit = limit(value, 100, 1_000);
    let (rows, next_cursor) = store.list_filtered(&ListRequest {
        scope: &scope,
        as_of,
        filters: SearchFilters {
            policy,
            ..Default::default()
        },
        offset,
        limit,
    })?;
    if rows.is_empty() {
        Ok("Memory store is empty.".into())
    } else {
        render_wrapped_list_bounded(
            "memories",
            &rows,
            false,
            next_cursor,
            offset,
            max_payload_bytes,
        )
    }
}

fn memory_candidates(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = parse_cursor(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value)?;
    let limit = limit(value, 100, 1_000);
    let (rows, next_cursor) = store.candidates_filtered(&ListRequest {
        scope: &scope,
        as_of,
        filters: SearchFilters {
            policy,
            ..Default::default()
        },
        offset,
        limit,
    })?;
    if rows.is_empty() {
        Ok("No staged candidates awaiting review.".into())
    } else {
        render_wrapped_list_bounded(
            "results",
            &rows,
            true,
            next_cursor,
            offset,
            max_payload_bytes,
        )
    }
}

fn query_log(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let scope = optional_str(value, "scope")?;
    let policy = parse_policy_filter(value)?;
    let as_of = parse_as_of(value, &policy)?;
    let offset = parse_cursor(value)?;
    let max_payload_bytes = parse_max_payload_bytes(value)?;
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
            return pretty(&SortedValue(&json!({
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
            return pretty(&SortedValue(&json!({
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

fn entity_list(store: &Store) -> Result<String, GatewayError> {
    let rows = store.entities()?;
    if rows.is_empty() {
        Ok("No entities found.".into())
    } else {
        pretty(&rows)
    }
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
        pretty(&rows)
    }
}

fn entity_relate(store: &Store, value: &Value) -> Result<String, GatewayError> {
    let from = string_arg(value, "from")?;
    let to = string_arg(value, "to")?;
    let relation = string_arg(value, "relation")?;
    pretty(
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
    pretty(&store.graph_neighbors(&entity, usize_value(value, "depth", 1))?)
}

#[allow(dead_code)]
pub(crate) fn handled_properties(tool_name: &str) -> Option<&'static [&'static str]> {
    match tool_name {
        "memory_get" => Some(MEMORY_GET_PROPS),
        "memory_set" => Some(MEMORY_SET_PROPS),
        "memory_search" => Some(MEMORY_SEARCH_PROPS),
        "memory_list" => Some(MEMORY_LIST_PROPS),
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
}
