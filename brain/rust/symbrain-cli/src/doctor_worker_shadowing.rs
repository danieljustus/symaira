//! A bundled worker that runs from a copy other than the one shipped beside
//! the running `symbrain` (#1529).
//!
//! `symbrowse`, `symoperate` and `symscope` ship in the same archive as
//! `symbrain`, and the lookup prefers the copy beside the executable — with one
//! exception: a worker that `symbrain setup --from-source` installed into
//! `~/.symaira/bin` wins while its provenance sidecar still matches the binary.
//! That exception is deliberate, but after an install the formula ships the
//! workers, a forgotten source build keeps running an older worker while
//! `symbrain` itself is current, and nothing said so.
//!
//! This check names both copies and their `version` output. The way back is the
//! removal of the winning copy (managed binary plus provenance sidecar, or the
//! `PATH` copy) — never `symbrain setup --fix --force-release`: the embedded
//! manifest pins no worker, so it neither restores nor removes one. Without a
//! shipped copy beside the executable the section stays silent: a lone managed
//! worker is then the only copy there is, and that is current behavior.

use std::fs;
use std::path::{Path, PathBuf};

use super::doctor_core::probe_version;
use super::doctor_superseded::shell_quote;
use super::doctor_types::{OPTIONAL_MODULES, WorkerShadowCheck};
use crate::bundled_workers::{executable_dir, exists_in};

pub(super) fn check_worker_shadowing(managed_dir: &Path) -> Vec<WorkerShadowCheck> {
    let Some(directory) = executable_dir() else {
        return Vec::new();
    };
    OPTIONAL_MODULES
        .iter()
        .filter_map(|(_, binary)| describe(&directory, managed_dir, binary))
        .collect()
}

/// One row when `binary` is shipped in `directory` and the resolution starts a
/// different copy. `discover` is the lookup the gateway uses, so doctor cannot
/// disagree with the process that actually runs.
fn describe(directory: &Path, managed_dir: &Path, binary: &str) -> Option<WorkerShadowCheck> {
    if !exists_in(directory, binary) {
        return None;
    }
    let shipped = directory.join(binary);
    let resolved = PathBuf::from(symbrain_broker::discover(binary, "").ok()?);
    // A `PATH` symlink to the shipped file is the same worker, not a shadow.
    if same_file(&shipped, &resolved) {
        return None;
    }
    let managed = is_managed(&resolved, managed_dir);
    Some(WorkerShadowCheck {
        name: binary.to_string(),
        shipped_version: probe_version(&shipped).unwrap_or_default(),
        shipped: shipped.display().to_string(),
        resolved_version: probe_version(&resolved).unwrap_or_default(),
        resolved_origin: if managed { "managed" } else { "PATH" }.to_string(),
        remove_command: remove_command(&resolved, binary, managed, managed_dir),
        resolved: resolved.display().to_string(),
    })
}

fn same_file(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

fn is_managed(path: &Path, managed_dir: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| same_file(parent, managed_dir))
}

/// Removal of the copy that wins, so the shipped one takes over again. Quoted
/// like every other doctor command; doctor itself never deletes anything.
fn remove_command(resolved: &Path, binary: &str, managed: bool, managed_dir: &Path) -> String {
    let quoted = shell_quote(&resolved.display().to_string());
    if !managed {
        return format!("rm -f {quoted}");
    }
    let sidecar = managed_dir.join(format!("{binary}.provenance.json"));
    match fs::symlink_metadata(&sidecar) {
        Ok(metadata) if metadata.file_type().is_file() => {
            format!(
                "rm -f {quoted} {}",
                shell_quote(&sidecar.display().to_string())
            )
        }
        _ => format!("rm -f {quoted}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_managed_winner_loses_its_binary_and_its_sidecar() {
        let dir = tempfile::tempdir().expect("temp dir");
        let managed = dir.path().join("managed");
        fs::create_dir_all(&managed).expect("managed dir");
        let binary = managed.join("symbrowse");
        fs::write(&binary, b"#!/bin/sh\n").expect("binary");
        // Without a sidecar only the binary is named.
        assert_eq!(
            remove_command(&binary, "symbrowse", true, &managed),
            format!("rm -f {}", binary.display())
        );
        let sidecar = managed.join("symbrowse.provenance.json");
        fs::write(&sidecar, b"{}").expect("sidecar");
        assert_eq!(
            remove_command(&binary, "symbrowse", true, &managed),
            format!("rm -f {} {}", binary.display(), sidecar.display())
        );
    }

    #[test]
    fn a_path_winner_is_named_without_a_sidecar() {
        let dir = tempfile::tempdir().expect("temp dir");
        let on_path = dir.path().join("a copy/symbrowse");
        assert_eq!(
            remove_command(&on_path, "symbrowse", false, dir.path()),
            format!("rm -f '{}'", on_path.display()),
            "a path with a space stays one argument"
        );
    }

    #[test]
    fn a_linked_copy_is_the_same_file_not_a_shadow() {
        let dir = tempfile::tempdir().expect("temp dir");
        let real = dir.path().join("real");
        fs::create_dir_all(&real).expect("real dir");
        let binary = real.join("symbrowse");
        fs::write(&binary, b"#!/bin/sh\n").expect("binary");
        let link = dir.path().join("link");
        fs::create_dir_all(&link).expect("link dir");
        std::os::unix::fs::symlink(&binary, link.join("symbrowse")).expect("symlink");
        assert!(same_file(&binary, &link.join("symbrowse")));
        assert!(is_managed(&binary, &real));
        assert!(!is_managed(&binary, &link));
    }
}
