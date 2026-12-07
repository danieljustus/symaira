//! `symbrain skills validate` / `install` secret scan (#1430) through the real
//! binary. Token-shaped fixtures are assembled at runtime, never written as
//! literals.

#[path = "support/skills_sandbox.rs"]
mod skills_sandbox;

use std::fs;

use skills_sandbox::Sandbox;

fn token(parts: &[&str], body: &str) -> String {
    format!("{}{body}", parts.concat())
}

#[test]
fn validate_fails_with_a_secret_issue_and_never_prints_the_value() {
    let sandbox = Sandbox::new();
    let source = sandbox.source("alpha", "# Alpha");
    let value = token(&["A", "I", "za"], &"g".repeat(35));
    fs::write(
        source.join("references/leak.md"),
        format!("# Notes\n\nkey = {value}\n"),
    )
    .unwrap();
    assert_eq!(
        sandbox.skills(&["import", source.to_str().unwrap()]).code,
        0
    );

    let run = sandbox.skills(&["validate", "--json", "alpha"]);
    assert_eq!(run.code, 1, "{}", run.err);
    let report = run.json();
    let secret = report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|issue| issue["code"] == "secret")
        .expect("secret issue");
    assert_eq!(secret["severity"], "error");
    assert_eq!(secret["path"], "references/leak.md");
    assert!(
        secret["message"]
            .as_str()
            .unwrap()
            .contains("line 3: possible google-api-key"),
        "{}",
        secret["message"]
    );
    assert!(!run.out.contains(&value), "the value leaked: {}", run.out);
    assert!(!run.err.contains(&value), "the value leaked: {}", run.err);

    let table = sandbox.skills(&["validate", "alpha"]);
    assert_eq!(table.code, 1);
    assert!(
        table
            .out
            .contains("error\tsecret\treferences/leak.md: line 3"),
        "{}",
        table.out
    );
    assert!(
        !table.out.contains(&value),
        "the value leaked: {}",
        table.out
    );
}

#[test]
fn install_refuses_a_token_package_unless_allow_secret_is_given() {
    let sandbox = Sandbox::new();
    let source = sandbox.source("alpha", "# Alpha");
    let value = token(&["g", "h", "p", "_"], &"h".repeat(36));
    fs::write(source.join("references/leak.md"), format!("{value}\n")).unwrap();
    assert_eq!(
        sandbox.skills(&["import", source.to_str().unwrap()]).code,
        0
    );

    let refused = sandbox.skills(&["install", "--target", "hermes", "--mode", "copy", "alpha"]);
    assert_eq!(refused.code, 1, "{}", refused.out);
    assert!(
        refused
            .err
            .contains("references/leak.md: line 1: possible github-token"),
        "{}",
        refused.err
    );
    assert!(!refused.err.contains(&value), "the value leaked");
    assert!(!sandbox.path("home/.hermes/skills/symaira/alpha").exists());

    let allowed = sandbox.skills(&[
        "install",
        "--allow-secret",
        "--target",
        "hermes",
        "--mode",
        "copy",
        "alpha",
    ]);
    assert_eq!(allowed.code, 0, "{}", allowed.err);
    assert!(
        sandbox
            .path("home/.hermes/skills/symaira/alpha/SKILL.md")
            .is_file()
    );
}

#[test]
fn identifier_and_masked_text_shapes_stay_clean() {
    let sandbox = Sandbox::new();
    let source = sandbox.source("alpha", "# Alpha");
    fs::write(
        source.join("references/clean.md"),
        "supportedCatalogIds maps ids\n\
         commit 4f1c9b2d7a0e5c3b8d6f1a2e9c0b7d4f6a8e2c1d\n\
         url: postgres://postgres:***@localhost\n\
         mentions -----BEGIN PRIVATE KEY----- only as a header name\n",
    )
    .unwrap();
    assert_eq!(
        sandbox.skills(&["import", source.to_str().unwrap()]).code,
        0
    );
    let run = sandbox.skills(&["validate", "--strict", "alpha"]);
    assert_eq!((run.code, run.out.as_str()), (0, "valid\n"), "{}", run.err);
    assert_eq!(
        sandbox
            .skills(&["install", "--target", "hermes", "--mode", "copy", "alpha"])
            .code,
        0
    );
}
