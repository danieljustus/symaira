//! Pull through a link-mode install and the guarded promotion into the library.
//!
//! A link-mode install (`hermes`) keeps its content in the retained render, so
//! an edit made through the installed link never reaches the library until it
//! is pulled back. These tests pin the whole flow: detection of that edit, the
//! staging step, the promotion with its backup, and the refusal to overwrite
//! uncommitted library work.
use std::fs;
use std::path::{Path, PathBuf};

use symbrain_skills::install::{self, InstallOptions};
use symbrain_skills::pull::{self, PullOptions};
use symbrain_skills::{RenderMetadata, load_bundle, render_target, vcs};

struct Fixture {
    root: tempfile::TempDir,
    home: PathBuf,
    library: PathBuf,
    render: PathBuf,
    pending: PathBuf,
    base: PathBuf,
    installed: PathBuf,
}

fn library_skill(library: &Path, name: &str) {
    let root = library.join(name);
    fs::create_dir_all(root.join("references")).unwrap();
    fs::write(
        root.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: pull probe\ncategory: dev\n---\n# Body\n"),
    )
    .unwrap();
    fs::write(root.join("references/lesson.md"), "Original lesson\n").unwrap();
}

impl Fixture {
    fn new(target: &str, mode: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let library = root.path().join("library");
        let render = root.path().join("rendered");
        let pending = root.path().join("pending");
        let base = root.path().join("base");
        library_skill(&library, "alpha");
        let bundle = load_bundle(&library.join("alpha")).unwrap();
        let rendered = render_target(&bundle, target, &RenderMetadata::default()).unwrap();
        let result = install::install_rendered(
            &bundle,
            &rendered,
            &InstallOptions {
                home_dir: home.clone(),
                render_dir: Some(render.clone()),
                base_dir: Some(base.clone()),
                mode: mode.to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
        Self {
            root,
            home,
            library,
            render,
            pending,
            base,
            installed: result.path,
        }
    }

    fn rendered(&self, target: &str) -> PathBuf {
        install::render_path(&self.render, target, "alpha")
    }

    fn options(&self, target: &str) -> PullOptions {
        PullOptions {
            home_dir: self.home.clone(),
            project_dir: None,
            scope: "user".to_owned(),
            library_dir: self.library.clone(),
            pending_dir: self.pending.clone(),
            base_dir: Some(self.base.clone()),
            target: target.to_owned(),
            name: "alpha".to_owned(),
            dry_run: false,
            render_dir: Some(self.render.clone()),
        }
    }

    fn library_file(&self, relative: &str) -> String {
        fs::read_to_string(self.library.join("alpha").join(relative)).unwrap()
    }

    fn path(&self) -> &Path {
        self.root.path()
    }
}

#[test]
fn link_mode_install_points_at_the_retained_render() {
    let fixture = Fixture::new("hermes", "symlink");
    assert!(
        fs::symlink_metadata(&fixture.installed)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the test must exercise a link-mode install"
    );
    assert_eq!(
        fs::canonicalize(&fixture.installed).unwrap(),
        fs::canonicalize(fixture.rendered("hermes")).unwrap()
    );
}

#[test]
fn pull_stages_the_edit_made_through_the_installed_link() {
    let fixture = Fixture::new("hermes", "symlink");
    fs::write(
        fixture.rendered("hermes").join("references/lesson.md"),
        "Lesson learned during the session\n",
    )
    .unwrap();

    let result = pull::pull(&fixture.options("hermes")).unwrap();
    assert_eq!(result.action, "staged", "{result:?}");
    assert_eq!(
        result
            .changes
            .iter()
            .map(|change| (change.path.as_str(), change.status.as_str()))
            .collect::<Vec<_>>(),
        [("references/lesson.md", "modified")]
    );
    assert!(result.refusals.is_empty(), "{result:?}");
    assert!(Path::new(&result.stage_path).is_dir());
    // Staging never writes the library.
    assert_eq!(
        fixture.library_file("references/lesson.md"),
        "Original lesson\n"
    );
}

#[test]
fn apply_promotes_the_pull_and_keeps_a_backup_of_the_replaced_tree() {
    let fixture = Fixture::new("hermes", "symlink");
    fs::write(
        fixture.rendered("hermes").join("references/lesson.md"),
        "Lesson learned during the session\n",
    )
    .unwrap();
    pull::pull(&fixture.options("hermes")).unwrap();

    let applied = pull::apply_pending(&fixture.options("hermes")).unwrap();
    assert_eq!(
        fixture.library_file("references/lesson.md"),
        "Lesson learned during the session\n"
    );
    let backup = PathBuf::from(&applied.backup_path);
    assert!(backup.starts_with(fixture.path()), "{backup:?}");
    assert_eq!(
        fs::read_to_string(backup.join("references/lesson.md")).unwrap(),
        "Original lesson\n",
        "the backup holds the tree the promotion replaced"
    );
    assert!(!fixture.library.join("alpha/.git").exists());
}

#[test]
fn apply_refuses_to_overwrite_uncommitted_library_changes() {
    let fixture = Fixture::new("hermes", "symlink");
    assert!(vcs::init(&fixture.library.join("alpha")).unwrap());
    fs::write(
        fixture.rendered("hermes").join("references/lesson.md"),
        "Lesson learned during the session\n",
    )
    .unwrap();
    pull::pull(&fixture.options("hermes")).unwrap();
    fs::write(
        fixture.library.join("alpha/SKILL.md"),
        "---\nname: alpha\ndescription: pull probe\ncategory: dev\n---\n# Uncommitted\n",
    )
    .unwrap();

    let error = pull::apply_pending(&fixture.options("hermes")).unwrap_err();
    assert!(error.0.contains("uncommitted"), "{error}");
    assert!(fixture.library.join("alpha/SKILL.md").is_file());
    assert_eq!(
        fixture.library_file("SKILL.md"),
        "---\nname: alpha\ndescription: pull probe\ncategory: dev\n---\n# Uncommitted\n",
        "the refusal leaves the work in progress untouched"
    );
    assert_eq!(
        fixture.library_file("references/lesson.md"),
        "Original lesson\n"
    );
}

#[test]
fn a_clean_versioned_library_accepts_the_pull_as_one_commit() {
    let fixture = Fixture::new("hermes", "symlink");
    assert!(vcs::init(&fixture.library.join("alpha")).unwrap());
    fs::write(
        fixture.rendered("hermes").join("references/lesson.md"),
        "Lesson learned during the session\n",
    )
    .unwrap();
    pull::pull(&fixture.options("hermes")).unwrap();
    pull::apply_pending(&fixture.options("hermes")).unwrap();

    let subject = String::from_utf8_lossy(
        &std::process::Command::new("git")
            .arg("-C")
            .arg(fixture.library.join("alpha"))
            .args(["log", "-1", "--pretty=%s"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_owned();
    assert_eq!(subject, "pull: apply pending changes for alpha");
    assert!(
        !vcs::dirty(&fixture.library.join("alpha")).unwrap(),
        "the promotion commits its own change"
    );
}

#[test]
fn a_link_outside_the_render_cache_is_still_refused() {
    let fixture = Fixture::new("hermes", "symlink");
    let outside = fixture.path().join("outside/alpha");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("SKILL.md"),
        "---\nname: alpha\n---\n# Elsewhere\n",
    )
    .unwrap();
    fs::remove_file(&fixture.installed).unwrap();
    std::os::unix::fs::symlink(&outside, &fixture.installed).unwrap();

    let error = pull::pull(&fixture.options("hermes")).unwrap_err();
    assert!(
        error.0.contains("symlink outside the render cache"),
        "{error}"
    );
}

#[test]
fn a_pull_without_a_render_root_keeps_the_copy_mode_requirement() {
    let fixture = Fixture::new("hermes", "symlink");
    let mut options = fixture.options("hermes");
    options.render_dir = None;
    let error = pull::pull(&options).unwrap_err();
    assert!(
        error.0.contains("symlink outside the render cache"),
        "{error}"
    );
}
