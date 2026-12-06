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
