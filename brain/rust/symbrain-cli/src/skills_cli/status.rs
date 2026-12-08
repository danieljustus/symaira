//! `symbrain skills status` (Go `cmdSkillsStatus`).

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::PathBuf;

use serde::Serialize;
use symbrain_core::config::format_go_quoted_bytes as quote;
use symbrain_core::exit;
use symbrain_core::output::OutputFormat;
use symbrain_skills::install::{self, InstallStatus, RenderStatus, StatusKind, StatusOptions};

use super::env::Env;
use super::flags::{self, Flags, Verb, bytes};
use super::warn::{self, Warned};
use super::{cleaned, finish, json_line};

#[derive(Debug, Default, Serialize)]
struct Summary {
    in_sync: usize,
    stale: usize,
    harness_changed: usize,
    conflict: usize,
    orphaned: usize,
    unmanaged: usize,
}

#[derive(Debug, Serialize)]
struct Report<'a> {
    installs: Vec<Warned<&'a InstallStatus>>,
    summary: Summary,
    /// Targets whose retained render no longer matches the library render. The
    /// field is absent on a clean scan, so a recording without a render cache
    /// keeps exactly the bytes Go produced.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    rendered_drift: Vec<RenderedDriftTarget>,
}

/// State name of a target whose render cache drifted from the library.
pub(super) const RENDERED_DRIFT: &str = "rendered-drift";

/// One target with at least one drifted retained render.
#[derive(Debug, Serialize)]
struct RenderedDriftTarget {
    /// Target identity (`hermes`).
    target: String,
    /// `rendered-drift`, the state this block reports.
    state: &'static str,
    /// Drifted skills in report order.
    skills: Vec<String>,
}

/// Groups `render_status == drift` rows per target.
///
/// A drifted retained render is what a `skill_manage patch` through an
/// installed link leaves behind: the library still holds the old text, so the
/// edit survives only until the next render replaces the cache. Naming it per
/// target makes the repair step (`symbrain skills pull`) obvious.
fn rendered_drift(installs: &[InstallStatus]) -> Vec<RenderedDriftTarget> {
    let mut report: Vec<RenderedDriftTarget> = Vec::new();
    for row in installs {
        if row.render_status != Some(RenderStatus::Drift) {
            continue;
        }
        match report.iter_mut().find(|entry| entry.target == row.target) {
            Some(entry) => entry.skills.push(row.name.clone()),
            None => report.push(RenderedDriftTarget {
                target: row.target.clone(),
                state: RENDERED_DRIFT,
                skills: vec![row.name.clone()],
            }),
        }
    }
    report
}

/// Go `resolveTargets` then `resolveScope`: the trimmed target must be empty
/// or a registered target, the trimmed scope empty, `user` or `project`.
/// Diagnostics quote the exact bytes Go quotes.
pub(super) fn resolve_target_scope(
    verb: Verb,
    parsed: &Flags,
    stderr: &mut dyn Write,
) -> Result<(Option<String>, String), u8> {
    let known = symbrain_skills::default_targets();
    let target = bytes::trim_target(&parsed.target);
    let target_name = std::str::from_utf8(target)
        .ok()
        .filter(|name| name.is_empty() || known.iter().any(|known| known == name));
    let Some(target_name) = target_name else {
        let _ = writeln!(
            stderr,
            "symbrain skills {}: unknown target {} (known: {})",
            verb.name(),
            quote(target),
            known.join(", ")
        );
        return Err(exit::USAGE);
    };
    let scope = match bytes::trim_target(&parsed.scope) {
        b"" | b"user" => "user",
        b"project" => "project",
        _ => {
            let _ = writeln!(
                stderr,
                "symbrain skills {}: unknown scope {} (known: user, project)",
                verb.name(),
                quote(&parsed.scope)
            );
            return Err(exit::USAGE);
        }
    };
    Ok((
        (!target_name.is_empty()).then(|| target_name.to_owned()),
        scope.to_owned(),
    ))
}

/// The user-scope render-drift extension (#621) is on for an explicit target
/// when neither `SYMSKILLS_*` variables nor config files customise the run;
/// every other run reports Go's bytes exactly.
pub(super) fn render_extension(env: &Env, target: Option<&str>) -> Option<PathBuf> {
    if env.customised {
        return None;
    }
    let rendered = super::skills_data_root().join("rendered");
    match target {
        Some(target) => {
            (target == "opencode" || rendered.join(target).is_dir()).then_some(rendered)
        }
        None => rendered.is_dir().then_some(rendered),
    }
}

/// Go's `os.UserHomeDir` error text for the scan.
pub(super) const HOME_UNDEFINED: &str = "$HOME is not defined";

pub(super) fn status_options(env: &Env, scope: String, target: Option<String>) -> StatusOptions {
    StatusOptions {
        home_dir: env.home_dir.clone(),
        project_dir: Some(env.project_dir.clone()),
        render_dir: render_extension(env, target.as_deref()),
        targets: env.target_selection(target),
        scope,
        library_dir: cleaned(&env.cfg.library_dir),
        base_dir: Some(cleaned(&env.cfg.base_dir)),
        skills: Vec::new(),
        // Go hands `install.Status` the config cache directory here (#955).
        cached_render_hash: true,
    }
}

pub(super) fn run(
    args: &[OsString],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    let parsed = match flags::parse(Verb::Status, args, stderr) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let (target, scope) = match resolve_target_scope(Verb::Status, &parsed, stderr) {
        Ok(values) => values,
        Err(code) => return code,
    };
    let env = Env::load();
    if env.home_dir.as_os_str().is_empty() {
        let _ = writeln!(
            stderr,
            "symbrain skills status: scan installs: {HOME_UNDEFINED}"
        );
        return exit::GENERIC;
    }
    let installs = match install::status(&status_options(&env, scope, target)) {
        Ok(rows) => rows,
        Err(error) => {
            let _ = writeln!(stderr, "symbrain skills status: scan installs: {error}");
            return exit::GENERIC;
        }
    };

    let mut summary = Summary::default();
    for row in &installs {
        match row.status {
            StatusKind::InSync | StatusKind::Converged => summary.in_sync += 1,
            StatusKind::Stale => summary.stale += 1,
            StatusKind::HarnessChanged => summary.harness_changed += 1,
            StatusKind::Conflict => summary.conflict += 1,
            StatusKind::Orphaned => summary.orphaned += 1,
            StatusKind::Unmanaged => summary.unmanaged += 1,
        }
    }
    let library = cleaned(&env.cfg.library_dir);
    let installs_tagged = warn::tag_all(&installs, |row| {
        symbrain_skills::gotext::join(&library, &row.name)
    });
    let drift = rendered_drift(&installs);
    let output = match format {
        OutputFormat::Json => json_line(&Report {
            installs: installs_tagged,
            summary,
            rendered_drift: drift,
        }),
        OutputFormat::Table => {
            warn::print("status", &installs_tagged, stderr);
            table(&installs, &drift)
        }
    };
    finish("status", &output, stdout, stderr)
}

fn status_name(status: StatusKind) -> &'static str {
    match status {
        StatusKind::InSync => "in-sync",
        StatusKind::Stale => "stale",
        StatusKind::HarnessChanged => "harness-changed",
        StatusKind::Conflict => "conflict",
        StatusKind::Converged => "converged",
        StatusKind::Orphaned => "orphaned",
        StatusKind::Unmanaged => "unmanaged",
    }
}

fn table(installs: &[InstallStatus], drift: &[RenderedDriftTarget]) -> Vec<u8> {
    if installs.is_empty() {
        return b"No installed skills found.\n".to_vec();
    }
    let has_render = installs.iter().any(|row| row.render_status.is_some());
    let mut out = Vec::new();
    out.extend_from_slice(b"TARGET\tSKILL\tSTATUS\tMODE\tPATH");
    if has_render {
        out.extend_from_slice(b"\tRENDER");
    }
    out.push(b'\n');
    for row in installs {
        let mode = row.mode.as_deref().filter(|mode| !mode.trim().is_empty());
        out.extend_from_slice(
            format!(
                "{}\t{}\t{}\t{}\t",
                row.target,
                row.name,
                status_name(row.status),
                mode.unwrap_or("-")
            )
            .as_bytes(),
        );
        out.extend_from_slice(OsStr::as_encoded_bytes(row.path.as_os_str()));
        if has_render {
            out.extend_from_slice(
                format!("\t{}", row.render_status.map_or("-", RenderStatus::label)).as_bytes(),
            );
        }
        out.push(b'\n');
    }
    // Only drifted targets print an extra block, so a clean table is unchanged.
    for entry in drift {
        out.extend_from_slice(
            format!(
                "{}\t{}\t{} skill(s) differ from the library render: {}\tsymbrain skills pull <skill> --target {}\n",
                entry.state,
                entry.target,
                entry.skills.len(),
                entry.skills.join(","),
                entry.target
            )
            .as_bytes(),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{RENDERED_DRIFT, Report, Summary, rendered_drift};
    use symbrain_skills::install::{InstallStatus, RenderStatus, StatusKind};

    fn row(target: &str, name: &str, render: Option<RenderStatus>) -> InstallStatus {
        InstallStatus {
            target: target.to_owned(),
            name: name.to_owned(),
            path: format!("/skills/{name}").into(),
            status: StatusKind::InSync,
            mode: None,
            installed_at: None,
            source_hash: None,
            allow_executable: None,
            error: None,
            drift: Vec::new(),
            render_status: render,
            render_drift: Vec::new(),
            render_error: None,
        }
    }

    #[test]
    fn a_clean_scan_reports_no_rendered_drift_at_all() {
        let installs = [
            row("hermes", "alpha", Some(RenderStatus::InSync)),
            row("opencode", "beta", None),
        ];
        assert!(rendered_drift(&installs).is_empty());
    }

    #[test]
    fn drifted_renders_are_grouped_per_target_in_report_order() {
        let installs = [
            row("hermes", "alpha", Some(RenderStatus::Drift)),
            row("hermes", "beta", Some(RenderStatus::InSync)),
            row("hermes", "gamma", Some(RenderStatus::Drift)),
            row("opencode", "delta", Some(RenderStatus::Drift)),
        ];
        let report = rendered_drift(&installs);
        assert_eq!(report.len(), 2);
        assert_eq!(report[0].target, "hermes");
        assert_eq!(report[0].state, RENDERED_DRIFT);
        assert_eq!(report[0].skills, ["alpha", "gamma"]);
        assert_eq!(report[1].target, "opencode");
        assert_eq!(report[1].skills, ["delta"]);
    }

    #[test]
    fn the_json_field_appears_only_when_a_render_drifted() {
        let clean = serde_json::to_value(Report {
            installs: Vec::new(),
            summary: Summary::default(),
            rendered_drift: Vec::new(),
        })
        .unwrap();
        assert!(clean.get("rendered_drift").is_none(), "{clean}");

        let drifted = serde_json::to_value(Report {
            installs: Vec::new(),
            summary: Summary::default(),
            rendered_drift: rendered_drift(&[row("hermes", "alpha", Some(RenderStatus::Drift))]),
        })
        .unwrap();
        assert_eq!(drifted["rendered_drift"][0]["state"], "rendered-drift");
        assert_eq!(drifted["rendered_drift"][0]["target"], "hermes");
        assert_eq!(drifted["rendered_drift"][0]["skills"][0], "alpha");
    }
}
