use serde_json::Value;
use symbrain_mcp::DispatchContext;

use crate::GatewayError;
use crate::response::{GatewayResponse, tool_result};
use symbrain_memory::Store;

pub(crate) fn arg<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key)
}

pub(crate) fn string_arg(value: &Value, key: &str) -> Result<String, GatewayError> {
    arg(value, key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| GatewayError::InvalidArguments(format!("'{key}' is required")))
}

pub(crate) fn limit(value: &Value, default: usize, max: usize) -> usize {
    value
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|number| usize::try_from(number).ok())
        .unwrap_or(default)
        .min(max)
        .max(1)
}

pub(crate) fn usize_value(value: &Value, key: &str, default: usize) -> usize {
    value
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|number| usize::try_from(number).ok())
        .unwrap_or(default)
}

/// Reads a page offset from `offset` (integer) or `cursor` (the numeric string
/// an earlier page returned), so one paging vocabulary works for every list
/// tool while a repeated `next_cursor` keeps working unchanged (#1436).
pub(crate) fn page_offset(value: &Value) -> Result<usize, GatewayError> {
    match value.get("offset") {
        None | Some(Value::Null) => match value.get("cursor").and_then(Value::as_str) {
            None => Ok(0),
            Some(raw) if raw.trim().is_empty() => Ok(0),
            Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
                GatewayError::InvalidArguments(format!(
                    "invalid 'cursor' {raw:?}: expected non-negative integer"
                ))
            }),
        },
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|raw| usize::try_from(raw).ok())
            .ok_or_else(|| {
                GatewayError::InvalidArguments("'offset' must be a non-negative integer".into())
            }),
        Some(_) => Err(GatewayError::InvalidArguments(
            "'offset' must be a non-negative integer".into(),
        )),
    }
}

pub(crate) fn text_response(
    id: Value,
    text: String,
    error: bool,
) -> Result<GatewayResponse, GatewayError> {
    GatewayResponse::success(id, tool_result(text, error))
}

/// Serializes one MCP tool result as compact JSON.
///
/// MCP text results are read by a model, so indentation is pure token
/// overhead: a default list call used to spend about a fifth of its budget on
/// spaces (#1436). Callers that need the byte budget to bound a payload use
/// the length of the returned text.
pub(crate) fn compact_json<T: serde::Serialize>(value: &T) -> Result<String, GatewayError> {
    serde_json::to_string(value).map_err(|error| GatewayError::Serialization(error.to_string()))
}

pub(crate) fn check_cancel(context: DispatchContext<'_>) -> Result<(), GatewayError> {
    if context.is_cancelled() {
        Err(GatewayError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn dispatch_memory(
    store: &Store,
    name: &str,
    value: &Value,
) -> Result<String, GatewayError> {
    super::memory::dispatch(store, name, value)
}

pub(crate) fn dispatch_activity(
    store: &Store,
    name: &str,
    value: &Value,
) -> Result<String, GatewayError> {
    super::activity::dispatch(store, name, value)
}
