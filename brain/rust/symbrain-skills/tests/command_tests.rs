//! Managed slash-command wrappers for command/skill-splitting harnesses (#1484).

use std::fs;
use std::path::{Path, PathBuf};

use symbrain_skills::command::{wrapper_path, wrapper_text};
use symbrain_skills::install::{self, InstallOptions};
use symbrain_skills::targets_status::{StatusOptions, list_status};
use symbrain_skills::{RenderMetadata, load_bundle, render_target};

const MANIFEST: &str = "---\nname: alpha\ndescription: Probe skill\ncategory: dev\n---\n# Body\n";
const FLAGGED: &str = "---\nname: alpha\ndescription: Probe skill\ncategory: dev\nuser_invocable: true\n---\n# Body\n";

fn library_skill(library: &Path, body: &str) {
    let root = library.join("alpha");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("SKILL.md"), body).unwrap();
}

fn options(home: &Path, mode: &str) -> InstallOptions {
    InstallOptions {
        home_dir: home.to_path_buf(),
        mode: mode.to_owned(),
        ..Default::default()
    }
}

fn install(library: &Path, home: &Path, name: &str) -> Result<(), String> {
    let bundle = load_bundle(&library.join("alpha")).unwrap();
    let rendered = render_target(&bundle, name, &RenderMetadata::default()).unwrap();
    install::install_rendered(&bundle, &rendered, &options(home, "copy"))
        .map(|_| ())
        .map_err(|error| error.0)
}

fn command_path(home: &Path) -> PathBuf {
    home.join(".config/opencode/commands/alpha.md")
}

#[test]
fn wrapper_text_is_a_self_describing_command() {
    let text = wrapper_text("alpha", "Probe skill").unwrap();
    assert_eq!(
        text,
        "---\ndescription: Probe skill\n# managed-by: symskills\n# skill: alpha\n---\n\n\
         Load the `alpha` skill with the `skill` tool, then follow its instructions.\n\n\
         $ARGUMENTS\n"
    );
}

#[test]
fn wrapper_targets_are_exactly_the_command_splitting_harnesses() {
    let temp = tempfile::tempdir().unwrap();
    let options = options(temp.path(), "copy");
    for name in [
        "opencode",
        "claude",
        "hermes",
        "codex",
        "antigravity",
        "openclaw",
    ] {
        let path = wrapper_path(name, "alpha", &options);
        assert_eq!(path.is_some(), name == "opencode", "{name}: {path:?}");
    }
}

#[test]
fn flagged_skill_installs_a_managed_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, FLAGGED);

    install(&library, &home, "opencode").unwrap();

    let path = command_path(&home);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text, wrapper_text("alpha", "Probe skill").unwrap());

    // Reinstalling is idempotent: same bytes, no error.
    install(&library, &home, "opencode").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn unflagged_skill_gets_no_wrapper_and_reconciles_a_stale_one() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, MANIFEST);

    install(&library, &home, "opencode").unwrap();
    assert!(!command_path(&home).exists());

    library_skill(&library, FLAGGED);
    install(&library, &home, "opencode").unwrap();
    assert!(command_path(&home).exists());

    // Turning the flag off removes the wrapper this tool generated.
    library_skill(&library, MANIFEST);
    install(&library, &home, "opencode").unwrap();
    assert!(!command_path(&home).exists());
}

#[test]
fn targets_without_a_command_surface_never_get_a_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, FLAGGED);

    for name in ["claude", "hermes"] {
        install(&library, &home, name).unwrap();
        assert!(
            !home.join(".claude/commands/alpha.md").exists()
                && !home.join(".hermes/commands/alpha.md").exists(),
            "{name} must not write a wrapper"
        );
    }
}

#[test]
fn hand_written_command_is_never_overwritten_or_removed() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, FLAGGED);
    let path = command_path(&home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "---\ndescription: mine\n---\nhand written\n").unwrap();

    let error = install(&library, &home, "opencode").unwrap_err();
    assert!(
        error.contains("refusing to overwrite unmanaged command"),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "---\ndescription: mine\n---\nhand written\n"
    );

    install::uninstall("opencode", "alpha", &options(&home, "copy")).unwrap();
    assert!(path.exists(), "uninstall must leave a hand-written command");
}

#[test]
fn uninstall_removes_the_generated_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, FLAGGED);
    install(&library, &home, "opencode").unwrap();
    let path = command_path(&home);
    assert!(path.exists());

    let removed = install::uninstall("opencode", "alpha", &options(&home, "copy")).unwrap();
    assert!(removed);
    assert!(!path.exists(), "managed wrapper must follow the install");
}

#[test]
fn slash_command_requirements_are_met_where_commands_are_produced() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("alpha");
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("SKILL.md"),
        "---\nname: alpha\ndescription: Probe skill\ncategory: dev\n---\n# Body\n",
    )
    .unwrap();
    fs::write(
        root.join("symskills.toml"),
        "[skill]\nrequires = [\"slash_commands\"]\n",
    )
    .unwrap();
    let bundle = load_bundle(&root).unwrap();

    for target_name in ["claude", "opencode"] {
        let rendered = render_target(&bundle, target_name, &RenderMetadata::default()).unwrap();
        assert!(rendered.warnings.is_empty(), "{target_name}: {rendered:?}");
        assert!(rendered.unmet_requirements.is_empty(), "{rendered:?}");
    }
    let unverified = render_target(&bundle, "codex", &RenderMetadata::default()).unwrap();
    assert!(
        unverified
            .warnings
            .iter()
            .any(|warning| warning.contains("\"slash_commands\"")),
        "{unverified:?}"
    );
}

#[test]
fn targets_report_how_slash_commands_are_produced() {
    let temp = tempfile::tempdir().unwrap();
    let status = list_status(&StatusOptions {
        home_dir: temp.path().to_path_buf(),
        project_dir: None,
        scope: "user".to_owned(),
        disabled_targets: Vec::new(),
    });
    let state = |name: &str| {
        let row = status.iter().find(|row| row.target == name).unwrap();
        row.runtime_capabilities["slash_commands"].clone()
    };
    assert_eq!(state("opencode"), "wrapper");
    assert_eq!(state("claude"), "implicit");
    assert_eq!(state("hermes"), "implicit");
    assert_eq!(state("codex"), "unknown");
}
