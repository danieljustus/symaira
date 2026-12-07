//! `symbrain skills sync --skill`: a scoped sync touches only the named skill
//! and still reaches every target (#1447).

#[path = "support/skills_sandbox.rs"]
mod skills_sandbox;

use std::fs;

use skills_sandbox::Sandbox;

fn import(sandbox: &Sandbox, name: &str) {
    let source = sandbox.source(name, "# Body");
    assert_eq!(
        sandbox.skills(&["import", source.to_str().unwrap()]).code,
        0
    );
}

fn edit_library(sandbox: &Sandbox, name: &str, marker: &str) {
    let path = sandbox.library(&format!("{name}/SKILL.md"));
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str(marker);
    text.push('\n');
    fs::write(path, text).unwrap();
}

#[test]
fn skill_filter_installs_one_skill_on_every_target_and_leaves_the_rest() {
    let sandbox = Sandbox::new();
    import(&sandbox, "alpha");
    import(&sandbox, "beta");
    let installed = sandbox.skills(&["install", "--mode", "copy", "--json", "alpha"]);
    assert_eq!(installed.code, 0, "{}", installed.err);
    let targets: Vec<String> = installed
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["target"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(targets.len(), 6, "{targets:?}");

    edit_library(&sandbox, "alpha", "scoped change");
    let plan = sandbox.skills(&["sync", "--skill", "alpha", "--dry-run", "--json"]);
    assert_eq!(plan.code, 0, "{}", plan.err);
    let planned = plan.json()["results"].as_array().unwrap().len();
    assert_eq!(planned, 6, "{}", plan.out);

    let run = sandbox.skills(&["sync", "--skill", "alpha", "--json"]);
    assert_eq!(run.code, 0, "{}", run.err);
    let rows = run.json()["results"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 6, "{}", run.out);
    for row in &rows {
        assert_eq!(row["name"], "alpha");
        assert_eq!(row["action"], "installed");
    }

    for target in [
        "opencode",
        "claude",
        "codex",
        "hermes",
        "antigravity",
        "openclaw",
    ] {
        let status = sandbox.skills(&["status", "--target", target, "--json"]);
        assert_eq!(status.code, 0, "{}", status.err);
        assert_eq!(
            status.json()["summary"]["in_sync"],
            1,
            "{target}: {}",
            status.out
        );
    }

    // A filter that names no installed skill writes nothing and does not hide
    // the stale row of the other skill.
    edit_library(&sandbox, "alpha", "second change");
    let none = sandbox.skills(&["sync", "--skill", "ghost", "--json"]);
    assert_eq!(none.code, 0, "{}", none.err);
    assert_eq!(none.json()["results"].as_array().unwrap().len(), 0);
    let stale = sandbox.skills(&["status", "--target", "hermes", "--json"]);
    assert_eq!(stale.json()["summary"]["stale"], 1, "{}", stale.out);

    // Repeated filters accumulate.
    let both = sandbox.skills(&[
        "sync",
        "--skill",
        "alpha",
        "--skill",
        "beta",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(both.code, 0, "{}", both.err);
    assert_eq!(both.json()["results"].as_array().unwrap().len(), 6);
}
