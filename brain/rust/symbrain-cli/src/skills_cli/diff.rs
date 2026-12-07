//! `symbrain skills diff [skill] [--target T] [--scope]`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::Write;

use serde::Serialize;
use symbrain_core::exit;
use symbrain_core::output::OutputFormat;
use symbrain_skills::diff::{DiffOptions, DiffRow, diff};

use super::env::Env;
use super::opargs::{self, Spec};
use super::{cleaned, finish, json_line, ops};

const SPEC: Spec = Spec {
    verb: "diff",
    bools: &[],
    values: &["target", "scope"],
    shorts: &[],
    usage: "Usage: symbrain skills diff [skill ...] [--target all|a,b] [--scope user|project] [--json]\n\n\
Compare the library's current render for each target with the tree the harness\n\
has installed now. Only paths and change kinds (modified, absent, extra) are\n\
reported, never file content. With no skill named, every managed install in the\n\
selected targets is compared. Exits 1 when anything differs, 0 when every\n\
compared tree is in sync.\n",
};

#[derive(Serialize)]
struct Report<'a> {
    results: &'a [DiffRow],
}

pub(super) fn run(
    args: &[OsString],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    let parsed = match opargs::parse(&SPEC, args, stdout, stderr) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let env = Env::load();
    let scope = match ops::scope_of(parsed.value("scope")) {
        Ok(scope) => scope,
        Err(message) => return ops::usage(stderr, "diff", message),
    };
    let targets = match ops::targets_of(parsed.value("target"), &env) {
        Ok(targets) => targets,
        Err(message) => return ops::usage(stderr, "diff", message),
    };
    let rows = match diff(&DiffOptions {
        home_dir: env.home_dir.clone(),
        project_dir: Some(env.project_dir.clone()),
        scope,
        library_dir: cleaned(&env.cfg.library_dir),
        targets,
        skills: parsed.positional.clone(),
    }) {
        Ok(rows) => rows,
        Err(error) => return ops::fail(stderr, "diff", format!("compare installs: {error}")),
    };
    let output = match format {
        OutputFormat::Json => json_line(&Report { results: &rows }),
        OutputFormat::Table => table(&rows),
    };
    let written = finish("diff", &output, stdout, stderr);
    if written != exit::OK {
        return written;
    }
    if rows.iter().all(|row| row.status == "in-sync") {
        exit::OK
    } else {
        let _ = writeln!(stderr, "symbrain skills diff: differences found");
        exit::GENERIC
    }
}

fn table(rows: &[DiffRow]) -> Vec<u8> {
    if rows.is_empty() {
        return b"no managed installs to compare\n".to_vec();
    }
    let mut text = String::from("TARGET\tSKILL\tSTATUS\tDETAIL\n");
    for row in rows {
        if row.status == "error" {
            let _ = writeln!(text, "{}\t{}\terror\t{}", row.target, row.name, row.error);
            continue;
        }
        if row.changes.is_empty() {
            let detail = if row.status == "not-installed" {
                "not installed"
            } else {
                "-"
            };
            let _ = writeln!(
                text,
                "{}\t{}\t{}\t{detail}",
                row.target, row.name, row.status
            );
            continue;
        }
        for change in &row.changes {
            let _ = writeln!(
                text,
                "{}\t{}\t{}\t{}",
                row.target, row.name, change.status, change.path
            );
        }
    }
    text.into_bytes()
}
