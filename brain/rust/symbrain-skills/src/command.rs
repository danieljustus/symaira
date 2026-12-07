//! Managed slash-command wrappers for targets that separate commands from
//! skills (#1484).
//!
//! `OpenCode` loads skills through a `skill` tool but only offers `/name` for
//! Markdown files under its `commands` directory. A skill that opts in with
//! `user_invocable: true` therefore gets a thin wrapper that loads the skill and
//! forwards `$ARGUMENTS`. Wrappers carry their own ownership lines so install
//! reconciles them, uninstall removes only managed files, and a hand-written
//! command of the same name is never overwritten.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::install::InstallOptions;
use crate::model::{Bundle, SkillError};
use crate::render::Rendered;
use crate::target;

/// Ownership line every generated wrapper carries.
const MANAGED_LINE: &str = "# managed-by: symskills";
const SKILL_PREFIX: &str = "# skill: ";

#[derive(Serialize)]
struct WrapperFrontmatter<'a> {
    description: &'a str,
}

/// The exact wrapper text for one skill: description in frontmatter, ownership
/// comments, and a body that loads the skill and forwards its arguments.
///
/// # Errors
/// Returns an error when the description cannot be encoded as YAML.
pub fn wrapper_text(name: &str, description: &str) -> Result<String, SkillError> {
    let frontmatter = serde_yaml_ng::to_string(&WrapperFrontmatter { description })
        .map_err(|error| SkillError(format!("encode command frontmatter: {error}")))?;
    let yaml = frontmatter.trim_end_matches('\n');
    Ok(format!(
        "---\n{yaml}\n{MANAGED_LINE}\n{SKILL_PREFIX}{name}\n---\n\n\
         Load the `{name}` skill with the `skill` tool, then follow its instructions.\n\n\
         $ARGUMENTS\n"
    ))
}

/// Whether `text` is a wrapper this tool generated for `name`.
fn managed_for(text: &str, name: &str) -> bool {
    let Some(rest) = text.strip_prefix("---\n") else {
        return false;
    };
    let Some((header, _)) = rest.split_once("\n---") else {
        return false;
    };
    let mut managed = false;
    let mut same_skill = false;
    for line in header.lines().map(str::trim) {
        if line == MANAGED_LINE {
            managed = true;
        }
        if let Some(value) = line.strip_prefix(SKILL_PREFIX) {
            same_skill = value.trim() == name;
        }
    }
    managed && same_skill
}

/// The wrapper path for a target/scope, when the target uses wrappers.
#[must_use]
pub fn wrapper_path(target_name: &str, name: &str, options: &InstallOptions) -> Option<PathBuf> {
    let home = if options.home_dir.as_os_str().is_empty() {
        PathBuf::from(std::env::var_os("HOME")?)
    } else {
        options.home_dir.clone()
    };
    let scope = if options.project_dir.is_some() {
        "project"
    } else {
        "user"
    };
    target::commands_dir(target_name, &home, options.project_dir.as_deref(), scope)
        .map(|dir| dir.join(format!("{name}.md")))
}

/// Publishes or reconciles the wrapper for an installed skill.
///
/// A skill without `user_invocable` removes its own previously generated
/// wrapper; a hand-written or foreign command is never touched.
///
/// # Errors
/// Returns a refusal for an unmanaged file at the wrapper path, or an I/O
/// failure while writing.
pub(crate) fn publish(
    bundle: &Bundle,
    rendered: &Rendered,
    options: &InstallOptions,
) -> Result<Option<PathBuf>, SkillError> {
    let Some(path) = wrapper_path(&rendered.target, &rendered.name, options) else {
        return Ok(None);
    };
    if !bundle.frontmatter.user_invocable {
        remove_at(&path, &rendered.name)?;
        return Ok(None);
    }
    if options.dry_run {
        return Ok(Some(path));
    }
    let text = wrapper_text(&rendered.name, &rendered.frontmatter.description)?;
    let parent = path
        .parent()
        .ok_or_else(|| SkillError("command wrapper has no parent".to_owned()))?;
    fs::create_dir_all(parent)
        .map_err(|error| SkillError(format!("create command directory: {error}")))?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(SkillError(format!(
                "refusing to overwrite symlinked command {}",
                path.display()
            )));
        }
        Ok(_) => {
            let existing = fs::read_to_string(&path).map_err(|error| {
                SkillError(format!("read command wrapper {}: {error}", path.display()))
            })?;
            if existing == text {
                return Ok(Some(path));
            }
            if !managed_for(&existing, &rendered.name) {
                return Err(SkillError(format!(
                    "refusing to overwrite unmanaged command {}",
                    path.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(SkillError(format!(
                "stat command wrapper {}: {error}",
                path.display()
            )));
        }
    }
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| SkillError(format!("create command staging: {error}")))?;
    staged
        .write_all(text.as_bytes())
        .map_err(|error| SkillError(format!("write command wrapper: {error}")))?;
    staged
        .persist(&path)
        .map_err(|error| SkillError(format!("publish command wrapper: {}", error.error)))?;
    Ok(Some(path))
}

/// Removes a managed wrapper for `name`; unmanaged files stay untouched.
///
/// # Errors
/// Returns I/O failures while reading or removing the wrapper.
pub(crate) fn remove(
    target_name: &str,
    name: &str,
    options: &InstallOptions,
) -> Result<bool, SkillError> {
    let Some(path) = wrapper_path(target_name, name, options) else {
        return Ok(false);
    };
    remove_at(&path, name)
}

fn remove_at(path: &Path, name: &str) -> Result<bool, SkillError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(SkillError(format!(
                "stat command wrapper {}: {error}",
                path.display()
            )));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(false);
    }
    let text = fs::read_to_string(path)
        .map_err(|error| SkillError(format!("read command wrapper {}: {error}", path.display())))?;
    if !managed_for(&text, name) {
        return Ok(false);
    }
    fs::remove_file(path).map_err(|error| {
        SkillError(format!(
            "remove command wrapper {}: {error}",
            path.display()
        ))
    })?;
    Ok(true)
}
