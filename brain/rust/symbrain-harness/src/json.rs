pub(crate) use crate::json_parser::{Object, Value};
use crate::{Entry, Harness, ServerInfo};

/// Decodes a harness JSON document, accepting JSONC for `OpenCode`.
///
/// # Errors
/// Returns Go's decoder error text for invalid input.
pub(crate) fn decode_harness_json(harness: &Harness, data: &[u8]) -> Result<Value, String> {
    if harness.uses_opencode_json() {
        crate::go_json::decode_object(&crate::jsonc::strip(data))
    } else {
        crate::go_json::decode_object(data)
    }
}

pub(crate) fn marshal(value: &Value) -> Vec<u8> {
    let mut output = String::new();
    marshal_value(&mut output, value);
    output.push('\n');
    output.into_bytes()
}

/// An open container of [`marshal_value`] and the element it is writing.
enum Frame<'a> {
    Object(&'a Object, usize),
    Array(&'a [Value], usize),
}

fn push_indent(output: &mut String, depth: usize) {
    output.extend(std::iter::repeat_n(' ', depth * 2));
}

/// Ends the element the innermost container just wrote: the separating
/// comma (all but the last) and the line break.
fn finish_element(output: &mut String, stack: &mut [Frame<'_>]) {
    let Some(frame) = stack.last_mut() else {
        return;
    };
    let (index, len) = match frame {
        Frame::Object(object, index) => (index, object.keys.len()),
        Frame::Array(values, index) => (index, values.len()),
    };
    if *index + 1 != len {
        output.push(',');
    }
    output.push('\n');
    *index += 1;
}

/// Writes `value` with two-space indentation like Go's `marshalJSONValue`.
///
/// Nesting is walked with an explicit stack: Go's decoder accepts any depth
/// below the configuration size cap, so the native stack must not bound it.
fn marshal_value(output: &mut String, root: &Value) {
    let mut stack: Vec<Frame<'_>> = Vec::new();
    let mut pending = Some(root);
    loop {
        if let Some(value) = pending.take() {
            let opened = match value {
                Value::Object(object) if !object.keys.is_empty() => {
                    output.push_str("{\n");
                    stack.push(Frame::Object(object, 0));
                    true
                }
                Value::Object(_) => {
                    output.push_str("{}");
                    false
                }
                Value::Array(values) if !values.is_empty() => {
                    output.push_str("[\n");
                    stack.push(Frame::Array(values, 0));
                    true
                }
                Value::Array(_) => {
                    output.push_str("[]");
                    false
                }
                Value::String(value) => {
                    output
                        .push_str(&serde_json::to_string(value).expect("strings are serializable"));
                    false
                }
                Value::Number(value) => {
                    output.push_str(value);
                    false
                }
                Value::Bool(value) => {
                    output.push_str(if *value { "true" } else { "false" });
                    false
                }
                Value::Null => {
                    output.push_str("null");
                    false
                }
            };
            if !opened {
                finish_element(output, &mut stack);
            }
            continue;
        }
        let depth = stack.len();
        let Some(frame) = stack.last_mut() else {
            return;
        };
        match frame {
            Frame::Object(object, index) => {
                let object: &Object = object;
                if let Some(key) = object.keys.get(*index) {
                    push_indent(output, depth);
                    output.push_str(&serde_json::to_string(key).expect("keys are serializable"));
                    output.push_str(": ");
                    pending = Some(&object.values[key]);
                } else {
                    stack.pop();
                    push_indent(output, depth - 1);
                    output.push('}');
                    finish_element(output, &mut stack);
                }
            }
            Frame::Array(values, index) => {
                let values: &[Value] = values;
                if let Some(value) = values.get(*index) {
                    push_indent(output, depth);
                    pending = Some(value);
                } else {
                    stack.pop();
                    push_indent(output, depth - 1);
                    output.push(']');
                    finish_element(output, &mut stack);
                }
            }
        }
    }
}

pub(crate) fn entry(value: &Value) -> Option<Entry> {
    let Value::Object(object) = value else {
        return None;
    };
    let (command, mut args) = match object.get("command") {
        Some(Value::String(value)) => (value.clone(), Vec::new()),
        Some(Value::Array(values)) => {
            // OpenCode 2.x stores argv as one array; its head is the executable.
            let mut parts = values.iter().filter_map(|value| match value {
                Value::String(value) => Some(value.clone()),
                _ => None,
            });
            (
                parts.next().unwrap_or_default(),
                parts.collect::<Vec<String>>(),
            )
        }
        _ => (String::new(), Vec::new()),
    };
    args.extend(
        object
            .get("args")
            .and_then(|value| match value {
                Value::Array(values) => Some(
                    values
                        .iter()
                        .filter_map(|value| match value {
                            Value::String(value) => Some(value.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .unwrap_or_default(),
    );
    Some(Entry { command, args })
}

pub(crate) fn server_info(name: &str, value: &Value) -> Option<ServerInfo> {
    let Value::Object(object) = value else {
        return None;
    };
    let mut fields = Vec::new();
    for key in ["command", "url", "transport", "type"] {
        if let Some(Value::String(value)) = object.get(key) {
            fields.push((
                key.to_owned(),
                crate::server_info::ValueKind::String(value.clone()),
            ));
        }
    }
    if let Some(Value::Array(values)) = object.get("command") {
        let mut parts = values.iter().filter_map(|value| match value {
            Value::String(value) => Some(value.clone()),
            _ => None,
        });
        if let Some(command) = parts.next() {
            fields.push((
                "command".into(),
                crate::server_info::ValueKind::String(command),
            ));
        }
        let args = parts.collect::<Vec<_>>();
        if !args.is_empty() {
            fields.push(("args".into(), crate::server_info::ValueKind::Strings(args)));
        }
    }
    if let Some(Value::Array(values)) = object.get("args") {
        fields.push((
            "args".into(),
            crate::server_info::ValueKind::Strings(
                values
                    .iter()
                    .filter_map(|value| match value {
                        Value::String(value) => Some(value.clone()),
                        _ => None,
                    })
                    .collect(),
            ),
        ));
    }
    if let Some(Value::Object(env)) = object.get("env") {
        fields.push((
            "env".into(),
            crate::server_info::ValueKind::Names(env.keys.clone()),
        ));
    }
    Some(ServerInfo::from_fields(name, &fields))
}

pub(crate) fn entry_value(entry: Entry) -> Value {
    Value::Object({
        let mut object = Object::new();
        object.set("command", Value::String(entry.command));
        object.set(
            "args",
            Value::Array(entry.args.into_iter().map(Value::String).collect()),
        );
        object
    })
}

pub(crate) fn opencode_entry_value(entry: Entry) -> Value {
    let mut argv = Vec::with_capacity(1 + entry.args.len());
    argv.push(Value::String(entry.command));
    argv.extend(entry.args.into_iter().map(Value::String));
    Value::Object({
        let mut object = Object::new();
        object.set("type", Value::String("local".to_owned()));
        object.set("command", Value::Array(argv));
        object
    })
}

pub(crate) fn ensure_server_map(root: &mut Value, key: &str) {
    let Value::Object(root) = root else { return };
    if !matches!(root.get(key), Some(Value::Object(_))) {
        root.set(key, Value::Object(Object::new()));
    }
}

pub(crate) fn ensure_opencode_server_map(root: &mut Value) {
    let Value::Object(root) = root else { return };
    if !matches!(root.get("mcp"), Some(Value::Object(_))) {
        root.set("mcp", Value::Object(Object::new()));
    }
    if let Some(Value::Object(mcp)) = root.values.get_mut("mcp")
        && !matches!(mcp.get("servers"), Some(Value::Object(_)))
    {
        mcp.set("servers", Value::Object(Object::new()));
    }
}

pub(crate) fn opencode_server_map_mut(root: &mut Value) -> Option<&mut Object> {
    let Value::Object(root) = root else {
        return None;
    };
    let Some(Value::Object(mcp)) = root.values.get_mut("mcp") else {
        return None;
    };
    match mcp.values.get_mut("servers") {
        Some(Value::Object(servers)) => Some(servers),
        _ => None,
    }
}

pub(crate) fn remove_opencode_server(root: &mut Value, name: &str) -> bool {
    let Value::Object(root) = root else {
        return false;
    };
    if let Some(Value::Object(mcp)) = root.values.get_mut("mcp") {
        if let Some(Value::Object(servers)) = mcp.values.get_mut("servers")
            && servers.remove(name)
        {
            if servers.keys.is_empty() {
                mcp.remove("servers");
            }
            if mcp.keys.is_empty() {
                root.remove("mcp");
            }
            return true;
        }
        if mcp.remove(name) {
            if mcp.keys.is_empty() {
                root.remove("mcp");
            }
            return true;
        }
    }
    if let Some(Value::Object(legacy)) = root.values.get_mut("mcpServers")
        && legacy.remove(name)
    {
        if legacy.keys.is_empty() {
            root.remove("mcpServers");
        }
        return true;
    }
    false
}

pub(crate) fn remove_empty_server_map(root: &mut Value, key: &str, removed: bool) {
    if !removed {
        return;
    }
    match root {
        Value::Object(root)
            if root.get(key).is_some_and(
                |value| matches!(value, Value::Object(map) if map.keys.is_empty()),
            ) =>
        {
            root.remove(key);
        }
        _ => {}
    }
}

pub(crate) fn server_map_mut<'a>(root: &'a mut Value, key: &str) -> Option<&'a mut Object> {
    match root {
        Value::Object(root) => match root.get(key) {
            Some(Value::Object(_)) => match root.values.get_mut(key) {
                Some(Value::Object(value)) => Some(value),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}
pub(crate) fn server_map<'a>(root: &'a Value, key: &str) -> Option<&'a Object> {
    match root {
        Value::Object(root) => match root.get(key) {
            Some(Value::Object(value)) => Some(value),
            _ => None,
        },
        _ => None,
    }
}

/// Returns the server maps a JSON harness reads, in precedence order.
///
/// `OpenCode` 2.x nests servers under `mcp.servers`; `OpenCode` 1.x used the flat
/// `mcp` map, and symbrain's legacy writer used `mcpServers`. Every other
/// harness keeps its single configured key.
pub(crate) fn read_server_maps<'a>(root: &'a Value, key: &str, opencode: bool) -> Vec<&'a Object> {
    let mut maps = Vec::new();
    if opencode {
        if let Value::Object(root) = root
            && let Some(Value::Object(mcp)) = root.get("mcp")
        {
            match mcp.get("servers") {
                Some(Value::Object(servers)) => maps.push(servers),
                _ => maps.push(mcp),
            }
        }
        if let Some(legacy) = server_map(root, "mcpServers") {
            maps.push(legacy);
        }
    } else if let Some(map) = server_map(root, key) {
        maps.push(map);
    }
    maps
}
