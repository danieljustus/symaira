//! Managed slash-command wrappers (#1484) through `symbrain skills`.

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

/// Rewrites the library copy with `user_invocable: true` in its frontmatter.
fn flag_user_invocable(sandbox: &Sandbox, name: &str) {
    let path = sandbox.library(&format!("{name}/SKILL.md"));
    let text = fs::read_to_string(&path).unwrap();
    let flagged = text.replacen("---\n", "---\nuser_invocable: true\n", 1);
    fs::write(path, flagged).unwrap();
}

fn wrapper_path(sandbox: &Sandbox, name: &str) -> std::path::PathBuf {
    sandbox.path(&format!("home/.config/opencode/commands/{name}.md"))
}

#[test]
fn install_publishes_and_uninstall_removes_the_opencode_wrapper() {
    let sandbox = Sandbox::new();
    import(&sandbox, "alpha");
    flag_user_invocable(&sandbox, "alpha");

    let installed = sandbox.skills(&["install", "--mode", "copy", "--json", "alpha"]);
    assert_eq!(installed.code, 0, "{}", installed.err);

    let path = wrapper_path(&sandbox, "alpha");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(text.starts_with("---\n"), "{text}");
    assert!(text.contains("# managed-by: symskills"), "{text}");
    assert!(text.contains("# skill: alpha"), "{text}");
    assert!(text.ends_with("$ARGUMENTS\n"), "{text}");

    let removed = sandbox.skills(&["uninstall", "--json", "alpha"]);
    assert_eq!(removed.code, 0, "{}", removed.err);
    assert!(
        !path.exists(),
        "removing the install removes its generated command"
    );
}

#[test]
fn a_hand_written_command_blocks_the_wrapper_and_survives_uninstall() {
    let sandbox = Sandbox::new();
    import(&sandbox, "alpha");
    flag_user_invocable(&sandbox, "alpha");
    let path = wrapper_path(&sandbox, "alpha");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "---\ndescription: mine\n---\nhand written\n").unwrap();

    let installed = sandbox.skills(&["install", "--mode", "copy", "--json", "alpha"]);
    assert_ne!(installed.code, 0, "{}", installed.out);
    assert!(
        installed
            .err
            .contains("refusing to overwrite unmanaged command"),
        "{}",
        installed.err
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "---\ndescription: mine\n---\nhand written\n"
    );
}

#[test]
fn targets_json_reports_how_each_harness_exposes_slash_commands() {
    let sandbox = Sandbox::new();
    import(&sandbox, "alpha");

    let run = sandbox.skills(&["targets", "--json"]);
    assert_eq!(run.code, 0, "{}", run.err);
    let payload = run.json();
    let rows = payload["targets"].as_array().unwrap_or_else(|| {
        payload
            .as_array()
            .unwrap_or_else(|| panic!("targets json: {}", run.out))
    });
    let state = |name: &str| {
        rows.iter()
            .find(|row| row["target"] == name)
            .unwrap()["runtime_capabilities"]["slash_commands"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(state("opencode"), "wrapper", "{}", run.out);
    assert_eq!(state("claude"), "implicit", "{}", run.out);
    assert_eq!(state("codex"), "unknown", "{}", run.out);
}

#[test]
fn a_skill_without_the_flag_never_creates_a_command() {
    let sandbox = Sandbox::new();
    import(&sandbox, "beta");

    let installed = sandbox.skills(&["install", "--mode", "copy", "--json", "beta"]);
    assert_eq!(installed.code, 0, "{}", installed.err);
    assert!(!wrapper_path(&sandbox, "beta").exists());
}
