//! JSONC input for `OpenCode`'s `opencode.jsonc`.
//!
//! `OpenCode` 2.x parses both `opencode.jsonc` and `opencode.json` with comments
//! and trailing commas. The parity decoder in [`crate::go_json`] is strict
//! JSON, so this module removes only those two extensions before decoding.
//! String literals are never touched.

/// Returns `data` without comments and trailing commas outside string literals.
///
/// Unterminated block comments are consumed to the end of the input; the
/// decoder then reports the resulting truncated document as invalid.
pub(crate) fn strip(data: &[u8]) -> Vec<u8> {
    strip_trailing_commas(&strip_comments(data))
}

/// Reports whether `data` contains JSONC comments or trailing commas outside strings.
pub(crate) fn has_jsonc_syntax(data: &[u8]) -> bool {
    strip(data).len() < data.len()
}

#[derive(Debug, Clone)]
pub(crate) enum ServerEdit {
    Set(String, crate::Entry),
    Remove(String),
}

struct MemberSpan {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    comma_after: Option<usize>,
}

struct ObjectSpan {
    obj_end: usize,
    members: Vec<MemberSpan>,
}

/// Applies surgical `OpenCode` server edits onto raw JSONC bytes while preserving
/// comments, formatting, and trailing commas outside the modified entry.
pub(crate) fn apply_opencode_edits(raw: &[u8], edits: &[ServerEdit]) -> Result<Vec<u8>, String> {
    let mut buf = raw.to_vec();
    for edit in edits {
        match edit {
            ServerEdit::Set(name, entry) => apply_set(&mut buf, name, entry)?,
            ServerEdit::Remove(name) => apply_remove(&mut buf, name)?,
        }
    }
    Ok(buf)
}

fn find_root_object(bytes: &[u8]) -> Result<usize, String> {
    let mut pos = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    pos = skip_ws_and_comments(bytes, pos)?;
    if bytes.get(pos) != Some(&b'{') {
        return Err("JSONC root is not an object; refusing to rewrite comments".to_owned());
    }
    Ok(pos)
}

fn apply_set(buf: &mut Vec<u8>, name: &str, entry: &crate::Entry) -> Result<(), String> {
    let root_start = find_root_object(buf)?;
    let root = parse_object_members(buf, root_start)?;
    let mcp_matches: Vec<&MemberSpan> = root.members.iter().filter(|m| m.key == "mcp").collect();
    if mcp_matches.len() > 1 {
        return Err("duplicate \"mcp\" key in JSONC document; refusing to rewrite comments".into());
    }
    if let Some(mcp_member) = mcp_matches.first() {
        if buf.get(mcp_member.value_start) != Some(&b'{') {
            return Err("\"mcp\" is not an object in JSONC document".into());
        }
        let mcp = parse_object_members(buf, mcp_member.value_start)?;
        let srv_matches: Vec<&MemberSpan> =
            mcp.members.iter().filter(|m| m.key == "servers").collect();
        if srv_matches.len() > 1 {
            return Err(
                "duplicate \"servers\" key in JSONC document; refusing to rewrite comments".into(),
            );
        }
        if let Some(srv_member) = srv_matches.first() {
            if buf.get(srv_member.value_start) != Some(&b'{') {
                return Err("\"mcp.servers\" is not an object in JSONC document".into());
            }
            let servers = parse_object_members(buf, srv_member.value_start)?;
            let key_matches: Vec<&MemberSpan> =
                servers.members.iter().filter(|m| m.key == name).collect();
            if key_matches.len() > 1 {
                return Err(format!(
                    "duplicate {name:?} key in JSONC document; refusing to rewrite comments"
                ));
            }
            if let Some(existing) = key_matches.first() {
                let indent = line_indent_at(buf, existing.key_start);
                let replacement = format_opencode_entry(entry, &indent);
                buf.splice(
                    existing.value_start..existing.value_end,
                    replacement.bytes(),
                );
            } else {
                let entry_indent = member_indent(buf, &servers, srv_member.value_start);
                let formatted = format_opencode_entry(entry, &entry_indent);
                let key_json = serde_json::to_string(name).expect("key serializable");
                let kv = format!("{entry_indent}{key_json}: {formatted}");
                insert_member_into_object(buf, &servers, &kv);
            }
        } else {
            let mcp_indent = member_indent(buf, &mcp, mcp_member.value_start);
            let entry_indent = format!("{mcp_indent}  ");
            let formatted = format_opencode_entry(entry, &entry_indent);
            let key_json = serde_json::to_string(name).expect("key serializable");
            let block = format!(
                "{mcp_indent}\"servers\": {{\n{entry_indent}{key_json}: {formatted}\n{mcp_indent}}}"
            );
            insert_member_into_object(buf, &mcp, &block);
        }
    } else {
        let root_indent = member_indent(buf, &root, root_start);
        let servers_indent = format!("{root_indent}  ");
        let entry_indent = format!("{servers_indent}  ");
        let formatted = format_opencode_entry(entry, &entry_indent);
        let key_json = serde_json::to_string(name).expect("key serializable");
        let block = format!(
            "{root_indent}\"mcp\": {{\n{servers_indent}\"servers\": {{\n{entry_indent}{key_json}: {formatted}\n{servers_indent}}}\n{root_indent}}}"
        );
        insert_member_into_object(buf, &root, &block);
    }
    Ok(())
}

fn apply_remove(buf: &mut Vec<u8>, name: &str) -> Result<(), String> {
    let root_start = find_root_object(buf)?;
    let root = parse_object_members(buf, root_start)?;
    let mcp_matches: Vec<&MemberSpan> = root.members.iter().filter(|m| m.key == "mcp").collect();
    if mcp_matches.len() > 1 {
        return Err("duplicate \"mcp\" key in JSONC document; refusing to rewrite comments".into());
    }
    if let Some(mcp_member) = mcp_matches.first()
        && buf.get(mcp_member.value_start) == Some(&b'{')
    {
        let mcp = parse_object_members(buf, mcp_member.value_start)?;
        let srv_matches: Vec<&MemberSpan> =
            mcp.members.iter().filter(|m| m.key == "servers").collect();
        if srv_matches.len() > 1 {
            return Err(
                "duplicate \"servers\" key in JSONC document; refusing to rewrite comments".into(),
            );
        }
        if let Some(srv_member) = srv_matches.first() {
            if buf.get(srv_member.value_start) == Some(&b'{') {
                let servers = parse_object_members(buf, srv_member.value_start)?;
                if remove_member_by_key(buf, &servers, name)? {
                    return Ok(());
                }
            }
        } else if remove_member_by_key(buf, &mcp, name)? {
            return Ok(());
        }
    }
    let legacy_matches: Vec<&MemberSpan> = root
        .members
        .iter()
        .filter(|m| m.key == "mcpServers")
        .collect();
    if legacy_matches.len() > 1 {
        return Err(
            "duplicate \"mcpServers\" key in JSONC document; refusing to rewrite comments".into(),
        );
    }
    if let Some(legacy_member) = legacy_matches.first()
        && buf.get(legacy_member.value_start) == Some(&b'{')
    {
        let legacy = parse_object_members(buf, legacy_member.value_start)?;
        let _ = remove_member_by_key(buf, &legacy, name)?;
    }
    Ok(())
}

fn remove_member_by_key(
    buf: &mut Vec<u8>,
    obj: &ObjectSpan,
    name: &str,
) -> Result<bool, String> {
    let matches: Vec<(usize, &MemberSpan)> = obj
        .members
        .iter()
        .enumerate()
        .filter(|(_, m)| m.key == name)
        .collect();
    if matches.len() > 1 {
        return Err(format!(
            "duplicate {name:?} key in JSONC document; refusing to rewrite comments"
        ));
    }
    let Some(&(idx, member)) = matches.first() else {
        return Ok(false);
    };
    let line_start = line_start_if_indent_only(buf, member.key_start);
    let end = if let Some(comma) = member.comma_after {
        consume_trailing_horizontal_and_one_newline(buf, comma + 1)
    } else {
        consume_trailing_horizontal_and_one_newline(buf, member.value_end)
    };
    let remove_comma_on_prev = if member.comma_after.is_none() && idx > 0 {
        obj.members[idx - 1].comma_after
    } else {
        None
    };
    buf.drain(line_start..end);
    if let Some(prev_comma) = remove_comma_on_prev
        && prev_comma < line_start
    {
        buf.remove(prev_comma);
    }
    Ok(true)
}

fn line_start_if_indent_only(bytes: &[u8], pos: usize) -> usize {
    let mut start = pos;
    while start > 0 && bytes[start - 1] != b'\n' {
        if !matches!(bytes[start - 1], b' ' | b'\t') {
            return pos;
        }
        start -= 1;
    }
    start
}

fn consume_trailing_horizontal_and_one_newline(bytes: &[u8], pos: usize) -> usize {
    let mut cursor = pos;
    while matches!(bytes.get(cursor), Some(b' ' | b'\t')) {
        cursor += 1;
    }
    if bytes.get(cursor) == Some(&b'\r') && bytes.get(cursor + 1) == Some(&b'\n') {
        return cursor + 2;
    }
    if bytes.get(cursor) == Some(&b'\n') {
        return cursor + 1;
    }
    pos
}

fn line_indent_at(bytes: &[u8], pos: usize) -> String {
    let mut line_start = pos;
    while line_start > 0 && bytes[line_start - 1] != b'\n' {
        line_start -= 1;
    }
    let mut end = line_start;
    while end < pos && matches!(bytes.get(end), Some(b' ' | b'\t')) {
        end += 1;
    }
    String::from_utf8_lossy(&bytes[line_start..end]).into_owned()
}

fn member_indent(bytes: &[u8], obj: &ObjectSpan, obj_start: usize) -> String {
    if let Some(last) = obj.members.last() {
        let indent = line_indent_at(bytes, last.key_start);
        if !indent.is_empty() {
            return indent;
        }
    }
    format!("{}  ", line_indent_at(bytes, obj_start))
}

fn insert_member_into_object(buf: &mut Vec<u8>, obj: &ObjectSpan, formatted_member: &str) {
    let trailing_comma = obj.members.last().is_some_and(|m| m.comma_after.is_some());
    let closing_indent = line_indent_at(buf, obj.obj_end);
    let mut insert_at = obj.obj_end;
    while insert_at > 0 && matches!(buf.get(insert_at - 1), Some(b' ' | b'\t')) {
        insert_at -= 1;
    }
    let needs_leading_newline = insert_at == 0 || buf[insert_at - 1] != b'\n';
    let mut insertion = String::new();
    if needs_leading_newline {
        insertion.push('\n');
    }
    insertion.push_str(formatted_member);
    if trailing_comma {
        insertion.push(',');
    }
    insertion.push('\n');
    insertion.push_str(&closing_indent);
    // Splice closing-indent insertion before adding preceding comma so `last.value_end` stays valid.
    let prev_comma_insert = obj
        .members
        .last()
        .filter(|m| m.comma_after.is_none())
        .map(|m| m.value_end);
    buf.splice(insert_at..obj.obj_end, insertion.bytes());
    if let Some(at) = prev_comma_insert {
        buf.insert(at, b',');
    }
}

fn format_opencode_entry(entry: &crate::Entry, indent: &str) -> String {
    let inner = format!("{indent}  ");
    let elem = format!("{inner}  ");
    let mut argv = Vec::with_capacity(1 + entry.args.len());
    argv.push(&entry.command);
    argv.extend(entry.args.iter());
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&inner);
    out.push_str("\"type\": \"local\",\n");
    out.push_str(&inner);
    out.push_str("\"command\": [\n");
    for (idx, item) in argv.iter().enumerate() {
        out.push_str(&elem);
        out.push_str(&serde_json::to_string(item).expect("arg serializable"));
        if idx + 1 < argv.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str(&inner);
    out.push_str("]\n");
    out.push_str(indent);
    out.push('}');
    out
}

fn skip_ws_and_comments(bytes: &[u8], mut pos: usize) -> Result<usize, String> {
    while pos < bytes.len() {
        match bytes[pos] {
            b' ' | b'\t' | b'\r' | b'\n' => pos += 1,
            b'/' if bytes.get(pos + 1) == Some(&b'/') => {
                pos += 2;
                while pos < bytes.len() && bytes[pos] != b'\n' {
                    pos += 1;
                }
            }
            b'/' if bytes.get(pos + 1) == Some(&b'*') => {
                pos += 2;
                while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                    pos += 1;
                }
                if pos + 1 >= bytes.len() {
                    return Err("unterminated block comment in JSONC".to_owned());
                }
                pos += 2;
            }
            _ => break,
        }
    }
    Ok(pos)
}

fn scan_string_end(bytes: &[u8], quote_pos: usize) -> Result<usize, String> {
    if bytes.get(quote_pos) != Some(&b'"') {
        return Err("expected string literal".to_owned());
    }
    let mut pos = quote_pos + 1;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\\' => pos += 2,
            b'"' => return Ok(pos + 1),
            _ => pos += 1,
        }
    }
    Err("unterminated string literal in JSONC".to_owned())
}

fn skip_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    let mut pos = start;
    let mut depth = 0_usize;
    loop {
        pos = skip_ws_and_comments(bytes, pos)?;
        let Some(&byte) = bytes.get(pos) else {
            return Err("unexpected end of JSONC value".to_owned());
        };
        match byte {
            b'"' => {
                pos = scan_string_end(bytes, pos)?;
                if depth == 0 {
                    return Ok(pos);
                }
            }
            b'{' | b'[' => {
                depth += 1;
                pos += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return Err("unexpected closing delimiter in JSONC".to_owned());
                }
                depth -= 1;
                pos += 1;
                if depth == 0 {
                    return Ok(pos);
                }
            }
            _ => {
                if depth == 0 {
                    while pos < bytes.len()
                        && !matches!(
                            bytes[pos],
                            b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']' | b'/'
                        )
                    {
                        pos += 1;
                    }
                    return Ok(pos);
                }
                pos += 1;
            }
        }
    }
}

fn parse_object_members(bytes: &[u8], obj_start: usize) -> Result<ObjectSpan, String> {
    if bytes.get(obj_start) != Some(&b'{') {
        return Err("expected object start".to_owned());
    }
    let mut pos = skip_ws_and_comments(bytes, obj_start + 1)?;
    let mut members = Vec::new();
    while pos < bytes.len() {
        if bytes[pos] == b'}' {
            return Ok(ObjectSpan {
                obj_end: pos,
                members,
            });
        }
        if bytes[pos] != b'"' {
            return Err("expected string key in JSONC object".to_owned());
        }
        let key_start = pos;
        let key_end = scan_string_end(bytes, key_start)?;
        let key: String = serde_json::from_slice(&bytes[key_start..key_end])
            .map_err(|e| format!("invalid JSONC key: {e}"))?;
        pos = skip_ws_and_comments(bytes, key_end)?;
        if bytes.get(pos) != Some(&b':') {
            return Err("expected ':' after JSONC key".to_owned());
        }
        let value_start = skip_ws_and_comments(bytes, pos + 1)?;
        let value_end = skip_value(bytes, value_start)?;
        pos = skip_ws_and_comments(bytes, value_end)?;
        let comma_after = if bytes.get(pos) == Some(&b',') {
            let c = pos;
            pos = skip_ws_and_comments(bytes, pos + 1)?;
            Some(c)
        } else {
            None
        };
        members.push(MemberSpan {
            key,
            key_start,
            value_start,
            value_end,
            comma_after,
        });
        if comma_after.is_none() && bytes.get(pos) != Some(&b'}') {
            return Err("expected ',' or '}' in JSONC object".to_owned());
        }
    }
    Err("unterminated JSONC object".to_owned())
}

fn strip_comments(data: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(data.len());
    let mut index = 0;
    let mut in_string = false;
    while index < data.len() {
        let byte = data[index];
        if in_string {
            output.push(byte);
            if byte == b'\\' {
                if let Some(&escaped) = data.get(index + 1) {
                    output.push(escaped);
                    index += 2;
                    continue;
                }
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                output.push(byte);
                index += 1;
            }
            b'/' if data.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < data.len() && data[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if data.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < data.len() && !(data[index] == b'*' && data[index + 1] == b'/') {
                    index += 1;
                }
                index = (index + 2).min(data.len());
                // Keep the surrounding tokens separate.
                output.push(b' ');
            }
            _ => {
                output.push(byte);
                index += 1;
            }
        }
    }
    output
}

fn strip_trailing_commas(data: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(data.len());
    let mut index = 0;
    let mut in_string = false;
    while index < data.len() {
        let byte = data[index];
        if in_string {
            output.push(byte);
            if byte == b'\\' {
                if let Some(&escaped) = data.get(index + 1) {
                    output.push(escaped);
                    index += 2;
                    continue;
                }
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        if byte == b'"' {
            in_string = true;
        } else if byte == b',' {
            let mut next = index + 1;
            while matches!(data.get(next), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                next += 1;
            }
            if matches!(data.get(next), Some(b'}' | b']')) {
                index += 1;
                continue;
            }
        }
        output.push(byte);
        index += 1;
    }
    output
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn removes_comments_and_trailing_commas_outside_strings() {
        let input = br#"{
  // line comment
  "url": "https://example.test/a//b", /* block */
  "list": [1, 2,],
}"#;
        assert_eq!(
            String::from_utf8(strip(input)).unwrap(),
            "{\n  \n  \"url\": \"https://example.test/a//b\",  \n  \"list\": [1, 2]\n}"
        );
    }

    #[test]
    fn keeps_escaped_quotes_and_commas_inside_strings() {
        let input = br#"{"a":"quote \" // not a comment,","b":"x,"}"#;
        assert_eq!(
            String::from_utf8(strip(input)).unwrap(),
            r#"{"a":"quote \" // not a comment,","b":"x,"}"#
        );
    }

    #[test]
    fn plain_json_is_unchanged() {
        let input = br#"{"mcp":{"servers":{"x":{"command":["x"]}}}}"#;
        assert_eq!(strip(input), input);
    }
}
