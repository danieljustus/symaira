//! Library-vs-installed comparison behind `symbrain skills diff`.
//!
//! `status` classifies an install against its recorded base snapshot; `diff`
//! answers a narrower question with no base: which files differ between the
//! library's current render for a target and the tree the harness has now.
//! Only paths and change kinds are reported, never file content.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::install;
use crate::model::SkillError;
use crate::{BundleLoader, RenderMetadata, materialize, render_target};

/// Inputs for a read-only diff.
#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    /// User home used to resolve harness skill roots.
    pub home_dir: PathBuf,
    /// Project root for project scope.
    pub project_dir: Option<PathBuf>,
    /// `user` (default) or `project`.
    pub scope: String,
    /// Library root containing `<name>/SKILL.md`.
    pub library_dir: PathBuf,
    /// Empty means every registered target.
    pub targets: Vec<String>,
    /// Empty means every managed install in the scanned roots.
    pub skills: Vec<String>,
}

/// One differing path inside a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffChange {
    /// Slash-separated path inside the skill.
    pub path: String,
    /// `modified`, `absent` (library has it, install does not) or `extra`
    /// (install has it, library does not).
    pub status: String,
}

/// One skill/target comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffRow {
    /// Harness target.
    pub target: String,
    /// Skill name.
    pub name: String,
    /// Installed path the comparison read.
    pub path: PathBuf,
    /// `in-sync`, `different`, `not-installed` or `error`.
    pub status: String,
    /// Differing paths, empty when the trees agree.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub changes: Vec<DiffChange>,
    /// Why the comparison could not complete, or nothing.
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub error: String,
}

/// Compares every requested skill/target pair.
///
/// # Errors
/// Returns configuration errors (unknown target, project scope without a
/// project directory). Per-skill failures are reported as `error` rows.
pub fn diff(options: &DiffOptions) -> Result<Vec<DiffRow>, SkillError> {
    let scope = if options.scope.is_empty() {
        "user"
    } else {
        options.scope.as_str()
    };
    if scope == "project" && options.project_dir.is_none() {
        return Err(SkillError(
            "project scope requires a project directory".to_owned(),
        ));
    }
    let targets = if options.targets.is_empty() {
        crate::target::target_names()
    } else {
        options.targets.clone()
    };
    let mut rows = Vec::new();
    for target in targets {
        if crate::target::lookup(&target).is_none() {
            return Err(SkillError(format!("unknown target {target:?}")));
        }
        rows.extend(diff_target(options, &target, scope));
    }
    Ok(rows)
}

fn diff_target(options: &DiffOptions, target: &str, scope: &str) -> Vec<DiffRow> {
    let Some(root) = crate::target::skill_root(
        target,
        &options.home_dir,
        options.project_dir.as_deref(),
        scope,
    ) else {
        return vec![error_row(
            target,
            "",
            PathBuf::new(),
            format!("cannot resolve the {target} skill root"),
        )];
    };
    let names = if options.skills.is_empty() {
        installed_names(&root)
    } else {
        options.skills.clone()
    };
    let loader = BundleLoader::default();
    names
        .into_iter()
        .map(|name| diff_one(options, target, &root, &name, &loader))
        .collect()
}

/// Managed skill directories currently installed under `root`.
fn installed_names(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() || kind.is_symlink())
        })
        .map(|entry| entry.path())
        .filter(|path| crate::targets_status::is_managed_skill(path))
        .filter_map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn diff_one(
    options: &DiffOptions,
    target: &str,
    root: &Path,
    name: &str,
    loader: &BundleLoader,
) -> DiffRow {
    let path = root.join(name);
    let installed = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return DiffRow {
                target: target.to_owned(),
                name: name.to_owned(),
                path,
                status: "not-installed".to_owned(),
                changes: Vec::new(),
                error: String::new(),
            };
        }
        Err(error) => {
            return error_row(target, name, path, format!("stat install: {error}"));
        }
    };
    let source = options.library_dir.join(name);
    if fs::symlink_metadata(source.join("SKILL.md")).is_err() {
        return error_row(
            target,
            name,
            path,
            format!("library skill not found at {}", source.display()),
        );
    }
    let compared = if installed.file_type().is_symlink() {
        fs::canonicalize(&path)
    } else {
        Ok(path.clone())
    };
    let compared = match compared {
        Ok(compared) => compared,
        Err(error) => {
            return error_row(target, name, path, format!("resolve install: {error}"));
        }
    };
    // One skill is one input operation (#1447).
    loader.reset();
    let bundle = match loader.load(&source) {
        Ok(bundle) => bundle,
        Err(error) => return error_row(target, name, path, error.0),
    };
    let rendered = match render_target(&bundle, target, &RenderMetadata::default()) {
        Ok(rendered) => rendered,
        Err(error) => return error_row(target, name, path, error.0),
    };
    let scratch = match tempfile::tempdir() {
        Ok(scratch) => scratch,
        Err(error) => return error_row(target, name, path, format!("create staging: {error}")),
    };
    let fresh = match materialize(&bundle, &rendered, scratch.path()) {
        Ok(fresh) => fresh,
        Err(error) => return error_row(target, name, path, error.0),
    };
    let library_side = match install::file_hashes(&fresh.root, false) {
        Ok(hashes) => hashes,
        Err(error) => return error_row(target, name, path, error.0),
    };
    let installed_side = if compared.is_dir() {
        match install::file_hashes(&compared, false) {
            Ok(hashes) => hashes,
            Err(error) => return error_row(target, name, path, error.0),
        }
    } else {
        std::collections::BTreeMap::new()
    };
    let changes = changes(&library_side, &installed_side);
    DiffRow {
        target: target.to_owned(),
        name: name.to_owned(),
        path,
        status: if changes.is_empty() {
            "in-sync".to_owned()
        } else {
            "different".to_owned()
        },
        changes,
        error: String::new(),
    }
}

fn changes(
    library: &std::collections::BTreeMap<String, String>,
    installed: &std::collections::BTreeMap<String, String>,
) -> Vec<DiffChange> {
    let paths: BTreeSet<&String> = library.keys().chain(installed.keys()).collect();
    paths
        .into_iter()
        .filter_map(|path| {
            let status = match (library.get(path), installed.get(path)) {
                (Some(_), None) => "absent",
                (None, Some(_)) => "extra",
                (Some(left), Some(right)) if left != right => "modified",
                _ => return None,
            };
            Some(DiffChange {
                path: path.clone(),
                status: status.to_owned(),
            })
        })
        .collect()
}

fn error_row(target: &str, name: &str, path: PathBuf, error: String) -> DiffRow {
    DiffRow {
        target: target.to_owned(),
        name: name.to_owned(),
        path,
        status: "error".to_owned(),
        changes: Vec::new(),
        error,
    }
}
