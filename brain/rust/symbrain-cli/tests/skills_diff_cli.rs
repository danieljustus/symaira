//! `symbrain skills diff` (#1443) through the real binary.

#[path = "support/skills_sandbox.rs"]
mod skills_sandbox;

use std::fs;

use skills_sandbox::Sandbox;

fn prepared() -> (Sandbox, std::path::PathBuf) {
    let sandbox = Sandbox::new();
    let source = sandbox.source("alpha", "# Alpha");
    assert_eq!(
        sandbox.skills(&["import", source.to_str().unwrap()]).code,
        0
    );
    let run = sandbox.skills(&["install", "--target", "hermes", "--mode", "copy", "alpha"]);
    assert_eq!(run.code, 0, "{}", run.err);
    let installed = sandbox.path("home/.hermes/skills/symaira/alpha");
    (sandbox, installed)
}

#[test]
fn diff_reports_an_in_sync_install_and_its_changes() {
    let (sandbox, installed) = prepared();
    let clean = sandbox.skills(&["diff", "--target", "hermes"]);
    assert_eq!(clean.code, 0, "{}", clean.err);
    assert!(
        clean.out.starts_with("TARGET\tSKILL\tSTATUS\tDETAIL\n"),
        "{}",
        clean.out
    );
    assert!(
        clean.out.contains("hermes\talpha\tin-sync\t-"),
        "{}",
        clean.out
    );

    let text = fs::read_to_string(installed.join("SKILL.md")).unwrap();
    fs::write(installed.join("SKILL.md"), format!("{text}harness edit\n")).unwrap();
    fs::remove_file(installed.join("references/r.md")).unwrap();

    let changed = sandbox.skills(&["diff", "--target", "hermes", "--json"]);
    assert_eq!(changed.code, 1, "{}", changed.err);
    let rows = changed.json()["results"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "different");
    let reported: Vec<String> = rows[0]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            format!(
                "{}:{}",
                change["status"].as_str().unwrap(),
                change["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(reported, ["modified:SKILL.md", "absent:references/r.md"]);
    assert!(!changed.out.contains("harness edit"), "{}", changed.out);
    assert!(changed.err.contains("differences found"), "{}", changed.err);

    let named = sandbox.skills(&["diff", "--target", "hermes", "alpha"]);
    assert_eq!(named.code, 1);
    assert!(
        named.out.contains("hermes\talpha\tmodified\tSKILL.md"),
        "{}",
        named.out
    );
}

#[test]
fn diff_distinguishes_not_installed_from_a_library_error() {
    let (sandbox, _) = prepared();
    let missing = sandbox.skills(&["diff", "--target", "codex", "--json", "alpha"]);
    assert_eq!(missing.code, 1);
    assert_eq!(missing.json()["results"][0]["status"], "not-installed");

    fs::remove_dir_all(sandbox.library("alpha")).unwrap();
    let broken = sandbox.skills(&["diff", "--target", "hermes", "--json", "alpha"]);
    assert_eq!(broken.code, 1, "{}", broken.err);
    assert_eq!(broken.json()["results"][0]["status"], "error");
    assert!(
        broken.json()["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("library skill not found")
    );
}

#[test]
fn diff_usage_and_unknown_target_are_reported() {
    let (sandbox, _) = prepared();
    let help = sandbox.skills(&["diff", "--help"]);
    assert_eq!(help.code, 0);
    assert!(help.out.contains("Usage: symbrain skills diff"));
    let bad = sandbox.skills(&["diff", "--target", "nowhere"]);
    assert_eq!(bad.code, 2);
    assert!(bad.err.contains("unknown target"), "{}", bad.err);
}
