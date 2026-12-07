//! Provider-token scanning of skill packages (#1430).
//!
//! Every token-shaped fixture is assembled at runtime from fragments, so this
//! file never contains a format-valid credential literal.

use std::fs;

use symbrain_skills::{load_bundle, secret};

/// Assembles a token-shaped value from fragments instead of a literal.
fn token(parts: &[&str], body: &str) -> String {
    format!("{}{body}", parts.concat())
}

fn bundle_with(skill_body: &str, resource: Option<(&str, &str)>) -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::write(
        temp.path().join("SKILL.md"),
        format!("---\nname: probe\ndescription: probe skill\ncategory: dev\n---\n{skill_body}\n"),
    )
    .expect("SKILL.md");
    if let Some((path, text)) = resource {
        let path = temp.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).expect("resource dir");
        fs::write(path, text).expect("resource");
    }
    temp
}

#[test]
fn skill_md_token_is_reported_by_file_and_line_without_the_value() {
    let value = token(&["A", "I", "za"], &"b".repeat(35));
    let body = format!("First line\nsecond line\n\nKEY={value}");
    let temp = bundle_with(&body, None);
    let bundle = load_bundle(temp.path()).expect("bundle");
    let findings = secret::scan_bundle(&bundle).expect("scan");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, "google-api-key");
    assert_eq!(findings[0].path, "SKILL.md");
    assert_eq!(findings[0].line, 9, "one-based line in the whole document");

    let issues = secret::issues(&findings);
    assert_eq!(issues[0].code, "secret");
    assert_eq!(issues[0].severity, "error");
    assert_eq!(issues[0].path, "SKILL.md");
    assert!(
        issues[0].message.contains("SKILL.md: line 9"),
        "{}",
        issues[0].message
    );
    assert!(
        issues[0].message.contains("google-api-key"),
        "{}",
        issues[0].message
    );
    assert!(!issues[0].message.contains(&value), "the value leaked");
    assert!(
        !format!("{findings:?}").contains(&value),
        "the value leaked"
    );
}

#[test]
fn reference_text_resources_are_scanned() {
    let value = token(&["g", "h", "p", "_"], &"c".repeat(36));
    let temp = bundle_with(
        "body",
        Some(("references/notes.md", &format!("token: {value}\n"))),
    );
    let bundle = load_bundle(temp.path()).expect("bundle");
    let findings = secret::scan_bundle(&bundle).expect("scan");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, "github-token");
    assert_eq!(findings[0].path, "references/notes.md");
    assert_eq!(findings[0].line, 1);
}

#[test]
fn private_key_blocks_need_a_body_and_bare_mentions_stay_clean() {
    let header = format!("-----{}{}-----", "BEGIN ", "RSA PRIVATE KEY");
    let body = "MIIEowIBAAKCAQEA1234567890abcdefghijKLmnopqrstuvwx";
    let temp = bundle_with(
        "body",
        Some(("scripts/deploy.sh", &format!("{header}\n{body}\n"))),
    );
    let bundle = load_bundle(temp.path()).expect("bundle");
    let findings = secret::scan_bundle(&bundle).expect("scan");
    assert_eq!(findings.len(), 1, "{findings:?}");
    assert_eq!(findings[0].kind, "private-key-block");
    assert_eq!(findings[0].line, 1);

    let prose = format!("Never paste a {header} header into a skill.");
    let temp = bundle_with(&prose, None);
    let bundle = load_bundle(temp.path()).expect("bundle");
    assert!(
        secret::scan_bundle(&bundle).expect("scan").is_empty(),
        "a bare header mention must stay clean"
    );
}

#[test]
fn identifier_shaped_and_masked_text_stays_clean() {
    let body = "supportedCatalogIds maps the ids\n\
                commit 4f1c9b2d7a0e5c3b8d6f1a2e9c0b7d4f6a8e2c1d\n\
                password: postgres://postgres:***@localhost\n\
                uses sk-learn style names and task-runner ids\n\
                AKIA is only a prefix in this sentence\n";
    let temp = bundle_with(body, None);
    let bundle = load_bundle(temp.path()).expect("bundle");
    assert_eq!(secret::scan_bundle(&bundle).expect("scan"), []);
}

#[test]
fn artifacts_and_large_binary_resources_are_skipped() {
    let value = token(&["A", "I", "za"], &"d".repeat(35));
    let temp = bundle_with("body", Some(("assets/data.bin", &value)));
    let bundle = load_bundle(temp.path()).expect("bundle");
    assert_eq!(
        secret::scan_bundle(&bundle).expect("scan"),
        [],
        "binary artifacts are not scanned"
    );
}

#[test]
fn scan_text_reports_each_rule_once_per_line() {
    let github = token(&["g", "h", "p", "_"], &"e".repeat(36));
    let provider = token(&["s", "k", "-"], &"f".repeat(24));
    let text = format!("{github} {provider}\nplain\n");
    let findings = secret::scan_text("SKILL.md", &text);
    let kinds: Vec<&str> = findings.iter().map(|finding| finding.kind).collect();
    assert_eq!(kinds, ["github-token", "provider-api-key"]);
    assert!(findings.iter().all(|finding| finding.line == 1));
}
