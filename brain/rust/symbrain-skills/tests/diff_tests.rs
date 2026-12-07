//! Library-vs-installed comparison (#1443) at crate level.

use std::fs;

use symbrain_skills::diff::{DiffOptions, diff};
use symbrain_skills::install::{self, InstallOptions};
use symbrain_skills::{RenderMetadata, load_bundle, render_target};

fn library_skill(library: &std::path::Path, name: &str) {
    let root = library.join(name);
    fs::create_dir_all(root.join("references")).unwrap();
    fs::write(
        root.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: probe\ncategory: dev\n---\n# Body\n"),
    )
    .unwrap();
    fs::write(root.join("references/r.md"), "ref\n").unwrap();
}

fn install_copy(home: &std::path::Path, library: &std::path::Path, target: &str) {
    let bundle = load_bundle(&library.join("alpha")).unwrap();
    let rendered = render_target(&bundle, target, &RenderMetadata::default()).unwrap();
    install::install_rendered(
        &bundle,
        &rendered,
        &InstallOptions {
            home_dir: home.to_path_buf(),
            mode: "copy".to_owned(),
            ..Default::default()
        },
    )
    .unwrap();
}

fn options(home: &std::path::Path, library: &std::path::Path, target: &str) -> DiffOptions {
    DiffOptions {
        home_dir: home.to_path_buf(),
        project_dir: None,
        scope: "user".to_owned(),
        library_dir: library.to_path_buf(),
        targets: vec![target.to_owned()],
        skills: vec!["alpha".to_owned()],
    }
}

#[test]
fn installed_tree_is_in_sync_with_the_library_render() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, "alpha");
    install_copy(&home, &library, "hermes");

    let rows = diff(&options(&home, &library, "hermes")).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].status, "in-sync");
    assert_eq!(rows[0].changes, []);
}

#[test]
fn edits_and_missing_files_are_reported_by_path_only() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, "alpha");
    install_copy(&home, &library, "hermes");
    let installed = home.join(".hermes/skills/symaira/alpha");

    let mut text = fs::read_to_string(installed.join("SKILL.md")).unwrap();
    text.push_str("harness edit\n");
    fs::write(installed.join("SKILL.md"), text).unwrap();
    fs::write(installed.join("references/new.md"), "new\n").unwrap();
    fs::remove_file(installed.join("references/r.md")).unwrap();

    let rows = diff(&options(&home, &library, "hermes")).unwrap();
    assert_eq!(rows[0].status, "different");
    let changes: Vec<(&str, &str)> = rows[0]
        .changes
        .iter()
        .map(|change| (change.path.as_str(), change.status.as_str()))
        .collect();
    assert_eq!(
        changes,
        [
            ("SKILL.md", "modified"),
            ("references/new.md", "extra"),
            ("references/r.md", "absent")
        ],
        "{rows:?}"
    );
    let serialized = serde_json::to_string(&rows[0]).unwrap();
    assert!(
        !serialized.contains("harness edit"),
        "diff must not return content: {serialized}"
    );
}

#[test]
fn missing_install_and_missing_library_source_are_distinct() {
    let temp = tempfile::tempdir().unwrap();
    let (home, library) = (temp.path().join("home"), temp.path().join("library"));
    library_skill(&library, "alpha");
    fs::create_dir_all(&home).unwrap();

    let rows = diff(&options(&home, &library, "hermes")).unwrap();
    assert_eq!(rows[0].status, "not-installed", "{rows:?}");

    install_copy(&home, &library, "hermes");
    fs::remove_dir_all(library.join("alpha")).unwrap();
    let rows = diff(&options(&home, &library, "hermes")).unwrap();
    assert_eq!(rows[0].status, "error");
    assert!(rows[0].error.contains("library skill not found"));
}
