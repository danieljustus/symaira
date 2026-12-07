//! Provider-token detection for skill packages (#1430).
//!
//! Skill packages are rendered into every harness target, so a credential that
//! slips into `SKILL.md` or a reference is shipped to every provider that loads
//! the skill. [`scan_bundle`] finds high-confidence provider-token shapes and
//! reports only the file, line and pattern name — never the matched value, so a
//! validation report cannot leak the secret it is warning about.
//!
//! The rules deliberately match formats, not entropy: a camelCase identifier, a
//! git SHA, a bare `BEGIN PRIVATE KEY` mention and a masked URL password all
//! stay clean. The prefixes are assembled at runtime so no format-valid
//! credential literal exists in this source file.

use crate::load::{read_bundle_optional_bytes, read_skill_md_bytes};
use crate::model::{Bundle, Issue, MAX_INPUT_SIZE, SkillError};

/// Largest text resource scanned per file; binary or huge artifacts are skipped.
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;

/// One detected token: where it is and which shape matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFinding {
    /// Pattern name such as `google-api-key`; never the value.
    pub kind: &'static str,
    /// Slash-separated path inside the skill package.
    pub path: String,
    /// One-based line number.
    pub line: usize,
}

/// Provider-token shapes. Each rule validates the body length and the
/// character class, which is what keeps ordinary identifiers clean.
struct Rule {
    kind: &'static str,
    prefix: &'static str,
    /// Minimum/maximum body length after the prefix.
    min_body: usize,
    max_body: Option<usize>,
}

// Prefix fragments are concatenated at compile time so the source never holds
// a token-shaped literal.
const GOOGLE_PREFIX: &str = concat!("A", "I", "z", "a");
const GITHUB_PREFIX: &str = concat!("g", "h", "p", "_");
const GITHUB_PAT_PREFIX: &str = concat!("git", "hub", "_", "pat", "_");
const PROVIDER_PREFIX: &str = concat!("s", "k", "-");
const AWS_PREFIX: &str = concat!("A", "K", "I", "A");

const RULES: &[Rule] = &[
    Rule {
        kind: "google-api-key",
        prefix: GOOGLE_PREFIX,
        min_body: 35,
        max_body: Some(35),
    },
    Rule {
        kind: "github-token",
        prefix: GITHUB_PREFIX,
        min_body: 36,
        max_body: None,
    },
    Rule {
        kind: "github-fine-grained-token",
        prefix: GITHUB_PAT_PREFIX,
        min_body: 22,
        max_body: None,
    },
    Rule {
        kind: "provider-api-key",
        prefix: PROVIDER_PREFIX,
        min_body: 20,
        max_body: None,
    },
    Rule {
        kind: "aws-access-key-id",
        prefix: AWS_PREFIX,
        min_body: 16,
        max_body: Some(16),
    },
];

/// Whether `byte` may appear inside a token body.
fn token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

/// A match must start a word: `task-runner` never begins a token.
fn starts_word(bytes: &[u8], at: usize) -> bool {
    at == 0 || !token_byte(bytes[at - 1])
}

fn find_prefix(bytes: &[u8], prefix: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let Some(offset) = bytes[index..]
            .windows(prefix.len())
            .position(|window| window == prefix)
        else {
            break;
        };
        found.push(index + offset);
        index += offset + 1;
    }
    found
}

/// Returns the number of body bytes after `at + prefix.len()` that stay in the
/// token character class.
fn body_len(bytes: &[u8], at: usize, prefix: &[u8]) -> usize {
    let start = at + prefix.len();
    let mut length = 0;
    while start + length < bytes.len() && token_byte(bytes[start + length]) {
        length += 1;
    }
    length
}

fn rule_matches(rule: &Rule, bytes: &[u8], at: usize) -> bool {
    if !starts_word(bytes, at) {
        return false;
    }
    let length = body_len(bytes, at, rule.prefix.as_bytes());
    length >= rule.min_body && rule.max_body.is_none_or(|max| length <= max)
}

/// Detects `-----BEGIN … PRIVATE KEY-----` followed by a base64 body: a bare
/// mention of the header in prose stays clean.
fn private_key_at(lines: &[&[u8]], index: usize) -> bool {
    let line = trim_ascii(lines[index]);
    if !line.starts_with(b"-----BEGIN ") || !line.ends_with(b"PRIVATE KEY-----") {
        return false;
    }
    lines[index + 1..]
        .iter()
        .take(6)
        .any(|candidate| is_base64_block(trim_ascii(candidate)))
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |index| index + 1);
    &bytes[start..end.max(start)]
}

fn is_base64_block(line: &[u8]) -> bool {
    line.len() >= 32
        && line
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'='))
}

/// Scans one text blob, reporting one finding per matching rule and line.
#[must_use]
pub fn scan_text(path: &str, text: &str) -> Vec<SecretFinding> {
    let mut findings = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let bytes = line.as_bytes();
        for rule in RULES {
            let hit = find_prefix(bytes, rule.prefix.as_bytes())
                .into_iter()
                .any(|at| rule_matches(rule, bytes, at));
            if hit {
                findings.push(SecretFinding {
                    kind: rule.kind,
                    path: path.to_owned(),
                    line: index + 1,
                });
            }
        }
    }
    let lines = text.split('\n').map(str::as_bytes).collect::<Vec<_>>();
    for index in 0..lines.len() {
        if private_key_at(&lines, index) {
            findings.push(SecretFinding {
                kind: "private-key-block",
                path: path.to_owned(),
                line: index + 1,
            });
        }
    }
    findings
}

/// Extensions scanned as text; anything else is treated as an artifact.
fn is_scannable(path: &str) -> bool {
    let Some(extension) = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
    else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "md" | "markdown"
            | "txt"
            | "json"
            | "jsonl"
            | "toml"
            | "yaml"
            | "yml"
            | "sh"
            | "bash"
            | "zsh"
            | "py"
            | "js"
            | "mjs"
            | "cjs"
            | "ts"
            | "rs"
            | "go"
            | "rb"
            | "pl"
            | "php"
            | "sql"
            | "xml"
            | "html"
            | "css"
            | "swift"
            | "env"
            | "cfg"
            | "ini"
            | "conf"
            | "ps1"
            | "bat"
    )
}

/// Scans every text input of a package: `SKILL.md` and text resources.
///
/// # Errors
/// Returns read errors for a resource that changed after inventory, or one that
/// cannot be read safely.
pub fn scan_bundle(bundle: &Bundle) -> Result<Vec<SecretFinding>, SkillError> {
    let mut findings = Vec::new();
    let document = read_skill_md_bytes(bundle, MAX_INPUT_SIZE)?;
    findings.extend(scan_text("SKILL.md", &String::from_utf8_lossy(&document)));
    for resource in &bundle.resources {
        if !is_scannable(&resource.path) || resource.size > MAX_SCAN_BYTES {
            continue;
        }
        let Some(bytes) = read_bundle_optional_bytes(
            bundle,
            std::path::Path::new(&resource.path),
            &resource.path,
            MAX_SCAN_BYTES,
        )?
        else {
            continue;
        };
        findings.extend(scan_text(&resource.path, &String::from_utf8_lossy(&bytes)));
    }
    findings.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.line.cmp(&right.line))
            .then_with(|| left.kind.cmp(right.kind))
    });
    Ok(findings)
}

/// Converts findings into validation issues that name the file and line but
/// never the matched value.
#[must_use]
pub fn issues(findings: &[SecretFinding]) -> Vec<Issue> {
    findings
        .iter()
        .map(|finding| Issue {
            code: "secret".to_owned(),
            severity: "error".to_owned(),
            message: format!(
                "{}: line {}: possible {}; remove the credential and rotate it",
                finding.path, finding.line, finding.kind
            ),
            path: finding.path.clone(),
        })
        .collect()
}

/// Returns the first finding, for callers that only need a refusal decision.
///
/// # Errors
/// Mirrors [`scan_bundle`].
pub fn first_finding(bundle: &Bundle) -> Result<Option<SecretFinding>, SkillError> {
    Ok(scan_bundle(bundle)?.into_iter().next())
}
