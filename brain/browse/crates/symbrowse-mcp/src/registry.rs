#![deny(unsafe_code)]

use serde_json::Value;

mod generated {
    include!("generated_registry.rs");
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub canonical: &'static str,
    pub command: &'static str,
    pub profile: &'static str,
}

const SPECS: &[ToolSpec] = &[
    ToolSpec {
        name: "open",
        canonical: "open",
        command: "open",
        profile: "core",
    },
    ToolSpec {
        name: "goto",
        canonical: "open",
        command: "open",
        profile: "core",
    },
    ToolSpec {
        name: "snapshot",
        canonical: "snapshot",
        command: "snapshot",
        profile: "core",
    },
    ToolSpec {
        name: "click",
        canonical: "click",
        command: "click",
        profile: "core",
    },
    ToolSpec {
        name: "fill",
        canonical: "fill",
        command: "fill",
        profile: "core",
    },
    ToolSpec {
        name: "type",
        canonical: "type",
        command: "type",
        profile: "core",
    },
    ToolSpec {
        name: "press",
        canonical: "press",
        command: "press",
        profile: "core",
    },
    ToolSpec {
        name: "wait",
        canonical: "wait",
        command: "wait",
        profile: "core",
    },
    ToolSpec {
        name: "read",
        canonical: "read",
        command: "read",
        profile: "core",
    },
    ToolSpec {
        name: "get",
        canonical: "get",
        command: "get.text",
        profile: "core",
    },
    ToolSpec {
        name: "find",
        canonical: "find",
        command: "find",
        profile: "core",
    },
    ToolSpec {
        name: "back",
        canonical: "back",
        command: "back",
        profile: "nav",
    },
    ToolSpec {
        name: "forward",
        canonical: "forward",
        command: "forward",
        profile: "nav",
    },
    ToolSpec {
        name: "reload",
        canonical: "reload",
        command: "reload",
        profile: "nav",
    },
    ToolSpec {
        name: "fetch_url",
        canonical: "fetch_url",
        command: "fetch.url",
        profile: "core",
    },
    ToolSpec {
        name: "fetch_batch",
        canonical: "fetch_batch",
        command: "fetch.batch",
        profile: "core",
    },
    ToolSpec {
        name: "cache_get",
        canonical: "cache_get",
        command: "cache.get",
        profile: "core",
    },
    ToolSpec {
        name: "wayback_snapshots",
        canonical: "wayback_snapshots",
        command: "wayback.snapshots",
        profile: "core",
    },
    // ---- Rust additions beyond the Go oracle (#1552) ----------------------
    //
    // These register CLI capabilities the Go MCP server never exposed. They
    // are appended after the recorded surface on purpose: `tools/list` keeps
    // the Go order first, so the frozen `tools_*` frames replay byte-exactly
    // with a declared suffix (see `tests/mcp_frozen_go_frames.rs`).
    ToolSpec {
        name: "tab_list",
        canonical: "tab_list",
        command: "tabs.list",
        profile: "nav",
    },
    ToolSpec {
        name: "tab_new",
        canonical: "tab_new",
        command: "tab.new",
        profile: "nav",
    },
    ToolSpec {
        name: "tab_switch",
        canonical: "tab_switch",
        command: "tab.switch",
        profile: "nav",
    },
    ToolSpec {
        name: "tab_close",
        canonical: "tab_close",
        command: "tab.close",
        profile: "nav",
    },
    ToolSpec {
        name: "screenshot",
        canonical: "screenshot",
        command: "screenshot",
        profile: "debug",
    },
    ToolSpec {
        name: "eval",
        canonical: "eval",
        command: "eval",
        profile: "debug",
    },
    ToolSpec {
        name: "console",
        canonical: "console",
        command: "console.list",
        profile: "debug",
    },
    ToolSpec {
        name: "errors",
        canonical: "errors",
        command: "errors.list",
        profile: "debug",
    },
    ToolSpec {
        name: "dialog",
        canonical: "dialog",
        command: "dialog.status",
        profile: "debug",
    },
    ToolSpec {
        name: "a11y",
        canonical: "a11y",
        command: "a11y",
        profile: "debug",
    },
    ToolSpec {
        name: "network_requests",
        canonical: "network_requests",
        command: "network.requests",
        profile: "network",
    },
    ToolSpec {
        name: "network_request",
        canonical: "network_request",
        command: "network.request",
        profile: "network",
    },
    ToolSpec {
        name: "state_list",
        canonical: "state_list",
        command: "state.list",
        profile: "state",
    },
    ToolSpec {
        name: "state_show",
        canonical: "state_show",
        command: "state.show",
        profile: "state",
    },
    ToolSpec {
        name: "state_save",
        canonical: "state_save",
        command: "state.save",
        profile: "state",
    },
    ToolSpec {
        name: "state_load",
        canonical: "state_load",
        command: "state.load",
        profile: "state",
    },
    ToolSpec {
        name: "state_check",
        canonical: "state_check",
        command: "state.check",
        profile: "state",
    },
    ToolSpec {
        name: "auth_login",
        canonical: "auth_login",
        command: "auth.login",
        profile: "state",
    },
    ToolSpec {
        name: "handoff",
        canonical: "handoff",
        command: "handoff",
        profile: "state",
    },
    ToolSpec {
        name: "oob_status",
        canonical: "oob_status",
        command: "oob.status",
        profile: "state",
    },
    ToolSpec {
        name: "cookies_list",
        canonical: "cookies_list",
        command: "cookies.list",
        profile: "state",
    },
    ToolSpec {
        name: "flow_list",
        canonical: "flow_list",
        command: "flow.list",
        profile: "flows",
    },
    ToolSpec {
        name: "flow_run",
        canonical: "flow_run",
        command: "flow.run",
        profile: "flows",
    },
    // `search` (#1556): one merged result document per call. The daemon owns
    // the sources, the challenge classification and the ranking; the tool only
    // forwards `query`, `sources` and `limit`.
    ToolSpec {
        name: "search",
        canonical: "search",
        command: "search",
        profile: "core",
    },
];

const PROFILES: &[&str] = &["core", "nav", "state", "network", "debug", "flows"];

#[must_use]
pub fn all_tools_json() -> &'static str {
    generated::ALL_TOOLS_JSON
}

#[must_use]
pub fn specs() -> &'static [ToolSpec] {
    SPECS
}

#[must_use]
pub fn lookup(name: &str) -> Option<&'static ToolSpec> {
    SPECS.iter().find(|spec| spec.name == name)
}

pub fn canonical(name: &str) -> Option<&'static ToolSpec> {
    lookup(name).or_else(|| SPECS.iter().find(|spec| spec.canonical == name))
}

pub fn validate_profile_selection(selection: &str) -> Result<Vec<&str>, String> {
    let selection = if selection.trim().is_empty() {
        "core"
    } else {
        selection
    };
    let mut selected = Vec::new();
    for raw in selection
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if raw != "all" && !PROFILES.contains(&raw) {
            return Err(format!("unknown tool profile {raw:?}"));
        }
        if raw == "all" {
            selected.extend(PROFILES.iter().copied());
        } else {
            selected.push(raw);
        }
    }
    if selected.is_empty() {
        selected.push("core");
    }
    Ok(selected)
}

#[allow(clippy::collapsible_if)]
fn object_slices() -> Vec<&'static str> {
    let source = generated::ALL_TOOLS_JSON;
    let bytes = source.as_bytes();
    let mut result = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().copied().enumerate() {
        if string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                string = false;
            }
            continue;
        }
        match byte {
            b'"' => string = true,
            b'{' => {
                if depth == 0 {
                    start = Some(index);
                }
                depth += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    if let Some(begin) = start.take() {
                        result.push(&source[begin..=index]);
                    }
                }
            }
            _ => {}
        }
    }
    result
}

fn tool_name(raw: &str) -> Result<String, String> {
    serde_json::from_str::<Value>(raw)
        .map_err(|error| error.to_string())?
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "generated MCP tool lacks a name".to_owned())
}

fn selected(name: &str, profiles: &[&str]) -> bool {
    let canonical = lookup(name).map_or(name, |spec| spec.canonical);
    SPECS
        .iter()
        .any(|spec| spec.canonical == canonical && profiles.contains(&spec.profile))
}

fn with_session(raw: &str, session: &str) -> String {
    let old = serde_json::to_string("session name (default: default)").expect("fixed string");
    let replacement = serde_json::to_string(&format!("session name (default: {session})"))
        .expect("session string");
    raw.replace(&old, &replacement)
}

pub fn tools_list(profile_selection: &str, session: &str, id: &Value) -> Result<String, String> {
    let profiles = validate_profile_selection(profile_selection)?;
    let mut objects = Vec::new();
    for raw in object_slices() {
        let name = tool_name(raw)?;
        if selected(&name, &profiles) {
            objects.push(with_session(raw, session));
        }
    }
    let id = serde_json::to_string(id).map_err(|error| error.to_string())?;
    Ok(format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{}]}}}}",
        objects.join(",")
    ))
}

pub fn validate_arguments(spec: &ToolSpec, args: &Value) -> Result<(), String> {
    let object = args.as_object().ok_or_else(|| format!("invalid arguments for {}: json: cannot unmarshal {} into Go value of type map[string]interface {{}}", spec.name, json_type(args)))?;
    for key in required(spec.name) {
        if object
            .get(*key)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(format!("missing required argument {key:?}"));
        }
    }
    if spec.name == "fetch_batch"
        && object
            .get("urls")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    {
        return Err("missing required argument \"urls\"".to_owned());
    }
    if spec.name == "fetch_batch"
        && object
            .get("urls")
            .and_then(Value::as_array)
            .is_some_and(|urls| urls.iter().any(|url| !url.is_string()))
    {
        return Err("urls entries must be strings".to_owned());
    }
    if spec.name == "get" {
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            kind,
            "text"
                | "html"
                | "value"
                | "attr"
                | "title"
                | "url"
                | "count"
                | "box"
                | "styles"
                | "visible"
                | "enabled"
                | "checked"
        ) {
            return Err(format!(
                "invalid get kind {kind:?}: expected text, html, value, attr, title, url, count, box, styles, visible, enabled, or checked"
            ));
        }
    }
    Ok(())
}

fn required(name: &str) -> &'static [&'static str] {
    match name {
        "open" => &["url"],
        "goto" => &["url"],
        "click" => &["selector"],
        "fill" => &["selector", "value"],
        "type" => &["value"],
        "press" => &["key"],
        "wait" => &["kind"],
        "get" => &["kind"],
        "find" => &["kind", "query"],
        "fetch_url" | "wayback_snapshots" => &["url"],
        "cache_get" => &["cache_id"],
        "tab_switch" => &["tab"],
        "eval" => &["expression"],
        "network_request" => &["id"],
        "state_show" | "state_save" | "state_load" => &["name"],
        "state_check" => &["origin"],
        "auth_login" => &["entry"],
        "handoff" => &["reason"],
        "flow_run" => &["yaml"],
        "search" => &["query"],
        _ => &[],
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_registry_has_the_pinned_surface() {
        assert_eq!(object_slices().len(), 42);
        assert_eq!(
            serde_json::from_str::<Value>(
                &tools_list("core", "default", &Value::from(2)).expect("core list")
            )
            .expect("core response")
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
            16
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                &tools_list("nav", "default", &Value::from(2)).expect("nav list")
            )
            .expect("nav response")
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
            7
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                &tools_list("all", "default", &Value::from(2)).expect("all list")
            )
            .expect("all response")
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
            42
        );
    }

    #[test]
    fn every_profile_is_reachable_and_the_recorded_tools_come_first() {
        for profile in PROFILES {
            let listed = tools_list(profile, "default", &Value::from(2)).expect("profile list");
            let parsed: Value = serde_json::from_str(&listed).expect("profile response");
            let names: Vec<&str> = parsed["result"]["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect();
            assert!(!names.is_empty(), "profile {profile} lists no tools");
            for name in names {
                let spec = lookup(name).expect("listed tool is registered");
                assert_eq!(spec.profile, *profile, "{name} is not in {profile}");
            }
        }
        // The recorded Go surface keeps its order so the frozen `tools_*`
        // frames replay with a declared suffix only (#1552).
        let all: Value =
            serde_json::from_str(&tools_list("all", "default", &Value::from(2)).expect("all list"))
                .expect("all response");
        let names: Vec<&str> = all["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert_eq!(
            &names[..18],
            &[
                "open",
                "goto",
                "snapshot",
                "click",
                "fill",
                "type",
                "press",
                "wait",
                "read",
                "get",
                "find",
                "back",
                "forward",
                "reload",
                "fetch_url",
                "fetch_batch",
                "cache_get",
                "wayback_snapshots",
            ]
        );
    }

    #[test]
    fn aliases_resolve_without_changing_profile_membership() {
        assert_eq!(canonical("goto").expect("alias").canonical, "open");
        assert!(
            !tools_list("core", "default", &Value::from(2))
                .expect("core list")
                .contains("\"name\":\"back\"")
        );
    }

    #[test]
    fn fetch_batch_rejects_non_string_urls_like_go() {
        let spec = lookup("fetch_batch").unwrap();
        assert_eq!(
            validate_arguments(spec, &serde_json::json!({"urls":[1]})),
            Err("urls entries must be strings".to_owned())
        );
        assert!(validate_arguments(spec, &serde_json::json!({"urls":[""]})).is_ok());
    }
}
