//! Native embedded skills MCP tools implementation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};
use symbrain_core::json_order::SortedValue;
use symbrain_skills::install::{self, InstallOptions};
use symbrain_skills::{BundleLoader, RenderMetadata, load_bundle, render_target, validate};

use crate::GatewayError;
use crate::embedded::common::{compact_json, limit, page_offset};

#[path = "skills_status.rs"]
mod skills_status;

pub(crate) fn dispatch(name: &str, value: &Value) -> Result<String, GatewayError> {
    match name {
        "skills_list" => list(value),
        "skills_inspect" => inspect(value),
        "skills_validate" => validate_tool(value),
        "skills_render_plan" => render_plan(value),
        "skills_install" => install_tool(value),
        "skills_targets_status" => skills_status::targets_status(value),
        _ => Err(GatewayError::UnknownTool(name.to_string())),
    }
}

pub(super) fn resolve_skills_dirs() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    // Same data root as `symbrain skills` (legacy `symskills` fallback, #1017).
    let home = symbrain_core::xdg::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let data_root = symbrain_skills::runner::skills_data_root()
        .unwrap_or_else(|_| home.join(".local").join("share").join("symskills"));
    let library_dir = symbrain_core::env_alias::var_os("SYMBRAIN_SKILLS_LIBRARY_DIR")
        .map_or_else(|| data_root.join("library"), PathBuf::from);
    let base_dir = symbrain_core::env_alias::var_os("SYMBRAIN_SKILLS_BASE_DIR")
        .map_or_else(|| data_root.join("base"), PathBuf::from);
    let render_dir = symbrain_core::env_alias::var_os("SYMBRAIN_SKILLS_RENDER_DIR")
        .map_or_else(|| data_root.join("rendered"), PathBuf::from);

    (library_dir, base_dir, render_dir, home)
}

#[derive(Debug, Serialize)]
struct SkillItem {
    name: String,
    description: String,
    category: String,
    root: String,
}

/// A default page used to return the whole library inline: 200 skills were
/// about 72K characters of descriptions and absolute roots on this machine,
/// and the reported library was ~98K (#1436).
const SKILLS_LIST_DEFAULT_LIMIT: usize = 50;
const SKILLS_LIST_MAX_LIMIT: usize = 500;

#[derive(Debug, Serialize)]
struct ListResult {
    skills: Vec<SkillItem>,
    category_counts: BTreeMap<String, usize>,
    issues: Vec<String>,
    count: usize,
    offset: usize,
    total: usize,
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
}

fn list(value: &Value) -> Result<String, GatewayError> {
    let (library_dir, _, _, _) = resolve_skills_dirs();
    list_in(&library_dir, value)
}

/// [`list`] against an explicit library root, so tests need no environment.
fn list_in(library_dir: &Path, value: &Value) -> Result<String, GatewayError> {
    let offset = page_offset(value)?;
    let limit = limit(value, SKILLS_LIST_DEFAULT_LIMIT, SKILLS_LIST_MAX_LIMIT);
    let mut skills = Vec::new();
    let mut category_counts = BTreeMap::new();
    let mut issues = Vec::new();

    let paths = symbrain_skills::library::library_paths(library_dir)
        .map_err(|error| GatewayError::InvalidArguments(format!("read skills library: {error}")))?;
    let loader = BundleLoader::default();
    for path in paths {
        if !path.is_dir() {
            continue;
        }
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|s| s.starts_with('.'))
        {
            continue;
        }
        if !path.join("SKILL.md").exists() {
            continue;
        }
        // Each listed skill is one input operation (#1447).
        loader.reset();
        match loader.load(&path) {
            Ok(bundle) => {
                let cat = bundle.frontmatter.category.clone();
                if !cat.is_empty() {
                    *category_counts.entry(cat.clone()).or_insert(0) += 1;
                }
                skills.push(SkillItem {
                    name: bundle.frontmatter.name.clone(),
                    description: bundle.frontmatter.description.clone(),
                    category: cat,
                    root: path.to_string_lossy().into_owned(),
                });
            }
            Err(err) => {
                issues.push(format!("{}: {err}", path.display()));
            }
        }
    }

    let total = skills.len();
    let page: Vec<SkillItem> = skills.into_iter().skip(offset).take(limit).collect();
    let count = page.len();
    let next_cursor = (offset + count < total).then(|| (offset + count).to_string());
    compact_json(&ListResult {
        skills: page,
        category_counts,
        issues,
        count,
        offset,
        total,
        truncated: next_cursor.is_some(),
        next_cursor,
    })
}

fn resolve_bundle_path(value: &Value) -> Result<PathBuf, GatewayError> {
    if let Some(path_str) = value.get("path").and_then(Value::as_str) {
        let path = PathBuf::from(path_str);
        if !path.exists() {
            return Err(GatewayError::InvalidArguments(format!(
                "skill path does not exist: {path_str}"
            )));
        }
        return Ok(path);
    }
    if let Some(name_str) = value.get("name").and_then(Value::as_str) {
        let (library_dir, _, _, _) = resolve_skills_dirs();
        let path = library_dir.join(name_str);
        if !path.exists() {
            return Err(GatewayError::InvalidArguments(format!(
                "skill '{name_str}' not found in library"
            )));
        }
        return Ok(path);
    }
    Err(GatewayError::InvalidArguments(
        "either 'path' or 'name' is required".into(),
    ))
}

fn inspect(value: &Value) -> Result<String, GatewayError> {
    let path = resolve_bundle_path(value)?;
    let bundle = load_bundle(&path)
        .map_err(|err| GatewayError::InvalidArguments(format!("load skill bundle: {err}")))?;

    let res = json!({
        "name": bundle.frontmatter.name,
        "description": bundle.frontmatter.description,
        "category": bundle.frontmatter.category,
        "version": bundle.frontmatter.version,
        "author": bundle.frontmatter.author,
        "license": bundle.frontmatter.license,
        "root": bundle.root.to_string_lossy(),
        "resources_count": bundle.resources.len(),
    });
    // Go emitted these as sorted maps; sort at the boundary so `preserve_order` is irrelevant.
    compact_json(&SortedValue(&res))
}

fn validate_tool(value: &Value) -> Result<String, GatewayError> {
    let path = resolve_bundle_path(value)?;
    let bundle = load_bundle(&path)
        .map_err(|err| GatewayError::InvalidArguments(format!("load skill bundle: {err}")))?;

    let mut issues = validate(&bundle);
    let findings = symbrain_skills::secret::scan_bundle(&bundle)
        .map_err(|err| GatewayError::InvalidArguments(format!("scan skill bundle: {err}")))?;
    issues.extend(symbrain_skills::secret::issues(&findings));
    let issue_messages: Vec<String> = issues.into_iter().map(|i| i.message).collect();
    let res = json!({
        "valid": issue_messages.is_empty(),
        "issues": issue_messages,
    });
    // Go emitted these as sorted maps; sort at the boundary so `preserve_order` is irrelevant.
    compact_json(&SortedValue(&res))
}

fn render_plan(value: &Value) -> Result<String, GatewayError> {
    let path = resolve_bundle_path(value)?;
    let target_name = value
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("opencode");

    let bundle = load_bundle(&path)
        .map_err(|err| GatewayError::InvalidArguments(format!("load skill bundle: {err}")))?;

    let rendered = render_target(&bundle, target_name, &RenderMetadata::default())
        .map_err(|err| GatewayError::InvalidArguments(format!("render skill: {err}")))?;

    let res = json!({
        "action": "planned",
        "target": target_name,
        "name": bundle.frontmatter.name,
        "files_count": rendered.files.len(),
    });
    // Go emitted these as sorted maps; sort at the boundary so `preserve_order` is irrelevant.
    compact_json(&SortedValue(&res))
}

fn install_tool(value: &Value) -> Result<String, GatewayError> {
    let path = resolve_bundle_path(value)?;
    let target_name = value
        .get("target")
        .and_then(Value::as_str)
        .unwrap_or("opencode");
    let dry_run = value
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mode = match value.get("mode").and_then(Value::as_str).map(str::trim) {
        None | Some("" | "symlink") => "symlink".to_string(),
        Some("copy") => "copy".to_string(),
        Some(other) => {
            return Err(GatewayError::InvalidArguments(format!(
                "unknown mode {other:?} (known: symlink, copy)"
            )));
        }
    };

    let bundle = load_bundle(&path)
        .map_err(|err| GatewayError::InvalidArguments(format!("load skill bundle: {err}")))?;

    let allow_secret = value
        .get("allow_secret")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !allow_secret {
        match symbrain_skills::secret::first_finding(&bundle) {
            Ok(Some(finding)) => {
                return Err(GatewayError::InvalidArguments(format!(
                    "{}: line {}: possible {}; refusing to install (rotate the credential, or pass allow_secret)",
                    finding.path, finding.line, finding.kind
                )));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(GatewayError::InvalidArguments(format!(
                    "scan skill bundle: {error}"
                )));
            }
        }
    }

    let rendered = render_target(&bundle, target_name, &RenderMetadata::default())
        .map_err(|err| GatewayError::InvalidArguments(format!("render skill: {err}")))?;

    let (_, base_dir, render_dir, home_dir) = resolve_skills_dirs();
    let install_opts = InstallOptions {
        home_dir,
        project_dir: None,
        base_dir: Some(base_dir),
        render_dir: Some(render_dir),
        mode,
        allow_executable: false,
        force: false,
        dry_run,
        fault: None,
        events_path: None,
    };

    let result = install::install_rendered(&bundle, &rendered, &install_opts)
        .map_err(|err| GatewayError::InvalidArguments(format!("install skill: {err}")))?;

    let res = json!({
        "action": result.action,
        "target": result.target,
        "name": result.name,
        "path": result.path.to_string_lossy(),
    });
    // Go emitted these as sorted maps; sort at the boundary so `preserve_order` is irrelevant.
    compact_json(&SortedValue(&res))
}

#[cfg(test)]
#[path = "skills_list_tests.rs"]
mod list_tests;
