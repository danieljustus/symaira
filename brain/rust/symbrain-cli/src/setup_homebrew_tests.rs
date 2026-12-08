//! #1450: `symbrain setup` leaves a core to Homebrew when an equal or newer
//! copy is installed, and `--force-release` restores the old download.
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use symbrain_managed::Core;

use super::{CoreResult, homebrew_note, homebrew_satisfies};

/// A prefix whose `bin/<binary>` links into its Cellar, as `brew link` writes it.
fn homebrew_prefix(root: &Path, binary: &str, version: &str) -> PathBuf {
    // One prefix per version, so a test can compare several of them at once.
    let prefix = root.join(format!("brew-{version}"));
    let cellar = prefix.join("Cellar").join(binary).join(version).join("bin");
    fs::create_dir_all(&cellar).unwrap();
    let target = cellar.join(binary);
    fs::write(&target, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
    fs::create_dir_all(prefix.join("bin")).unwrap();
    symlink(
        format!("../Cellar/{binary}/{version}/bin/{binary}"),
        prefix.join("bin").join(binary),
    )
    .unwrap();
    prefix
}

fn core(binary: &str, pinned: &str) -> Core {
    Core {
        version: pinned.to_string(),
        binary_name: binary.to_string(),
        ..Core::default()
    }
}

#[test]
fn an_equal_or_newer_homebrew_copy_makes_the_managed_install_unnecessary() {
    let root = tempfile::tempdir().unwrap();
    let pinned = core("symvault", "0.24.1");
    for (version, skipped) in [("0.24.1", true), ("0.25.0", true), ("0.22.0", false)] {
        let prefix = homebrew_prefix(root.path(), "symvault", version);
        assert_eq!(
            homebrew_satisfies(&pinned, std::slice::from_ref(&prefix), false).is_some(),
            skipped,
            "Homebrew {version} against pinned 0.24.1"
        );
    }
}

#[test]
fn force_release_installs_the_managed_copy_anyway() {
    let root = tempfile::tempdir().unwrap();
    let prefix = homebrew_prefix(root.path(), "symvault", "0.25.0");
    let pinned = core("symvault", "0.24.1");
    assert_eq!(
        homebrew_satisfies(&pinned, std::slice::from_ref(&prefix), false)
            .unwrap()
            .version,
        "0.25.0"
    );
    assert!(homebrew_satisfies(&pinned, &[prefix], true).is_none());
}

#[test]
fn a_prefix_without_a_cellar_link_is_not_a_homebrew_copy() {
    let root = tempfile::tempdir().unwrap();
    let prefix = root.path().join("brew");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    fs::write(prefix.join("bin/symvault"), b"#!/bin/sh\n").unwrap();
    let pinned = core("symvault", "0.24.1");
    assert!(homebrew_satisfies(&pinned, &[prefix], false).is_none());
}

#[test]
fn a_skipped_core_reports_the_homebrew_copy_in_json_and_in_the_human_line() {
    let root = tempfile::tempdir().unwrap();
    let prefix = homebrew_prefix(root.path(), "symvault", "0.25.0");
    let copy = homebrew_satisfies(&core("symvault", "0.24.1"), &[prefix], false).unwrap();
    let result = CoreResult::skipped_homebrew("symvault".to_string(), "0.24.1", &copy);
    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains(r#""status":"skipped""#), "{json}");
    assert!(json.contains(r#""homebrew":{"path":""#), "{json}");
    assert!(json.contains(r#""version":"0.25.0""#), "{json}");
    assert!(!json.contains("\"error\""), "{json}");

    let note = homebrew_note("symvault", "0.24.1", &copy);
    assert!(note.contains("symvault 0.24.1"), "{note}");
    assert!(note.contains("version 0.25.0"), "{note}");
    assert!(note.contains(&copy.path.display().to_string()), "{note}");
    assert!(note.contains("--force-release"), "{note}");
}

#[test]
fn a_core_without_a_homebrew_copy_keeps_the_plain_skip_shape() {
    let result = CoreResult::skipped("symvault".to_string(), "0.24.1");
    let json = serde_json::to_string(&result).unwrap();
    assert_eq!(
        json,
        r#"{"name":"symvault","version":"0.24.1","status":"skipped"}"#
    );
}
