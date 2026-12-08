//! #1450: a Homebrew-owned copy of a managed core next to the `~/.symaira/bin`
//! copy. `symbrain doctor` reports both copies, their versions, their owner and
//! the one the broker resolution starts; `symbrain setup` leaves a core to
//! Homebrew when its copy is equal or newer. No test touches a real Homebrew
//! installation: every prefix, Cellar and binary is a temporary fixture.
#![cfg(unix)]

#[path = "../../test-support/coverage.rs"]
mod coverage;
#[path = "../../test-support/spawn_retrying_busy.rs"]
mod spawn_retrying_busy;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

const HOMEBREW_PREFIX: &str = "HOMEBREW_PREFIX";

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for dir in [
            "home/.symaira/bin",
            "config",
            "data",
            "cache",
            "path",
            "project",
        ] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        Self { root }
    }

    fn managed(&self) -> PathBuf {
        self.root.path().join("home/.symaira/bin")
    }

    fn path_dir(&self) -> PathBuf {
        self.root.path().join("path")
    }

    fn prefix(&self) -> PathBuf {
        self.root.path().join("brew")
    }

    fn stub(dir: &Path, name: &str, version: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\nprintf '{{\"version\":\"{version}\"}}\\n'\n"),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// `brew link` layout: `bin/<binary>` resolves into `Cellar/<binary>/<version>`.
    fn homebrew(&self, name: &str, version: &str) -> PathBuf {
        let cellar = self
            .prefix()
            .join("Cellar")
            .join(name)
            .join(version)
            .join("bin");
        fs::create_dir_all(&cellar).unwrap();
        Fixture::stub(&cellar, name, version);
        fs::create_dir_all(self.prefix().join("bin")).unwrap();
        let link = self.prefix().join("bin").join(name);
        symlink(format!("../Cellar/{name}/{version}/bin/{name}"), &link).unwrap();
        link
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_homebrew(args, None)
    }

    fn run_with_homebrew(&self, args: &[&str], homebrew: Option<&Path>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_symbrain"));
        command
            .args(args)
            .env_clear()
            .envs(coverage::profile_environment())
            .env("HOME", self.root.path().join("home"))
            .env("XDG_CONFIG_HOME", self.root.path().join("config"))
            .env("XDG_DATA_HOME", self.root.path().join("data"))
            .env("XDG_CACHE_HOME", self.root.path().join("cache"))
            .env("PATH", self.path_dir())
            .env("LANG", "C.UTF-8")
            .env("TZ", "UTC")
            .current_dir(self.root.path().join("project"));
        if let Some(prefix) = homebrew {
            command.env(HOMEBREW_PREFIX, prefix);
        }
        spawn_retrying_busy::output(&mut command)
    }

    fn doctor_json(&self, homebrew: Option<&Path>) -> Value {
        let output = self.run_with_homebrew(&["doctor", "--json"], homebrew);
        assert!(output.status.success(), "{:?}", output.stderr);
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

fn manifest_pin(name: &str) -> String {
    let manifest: Value =
        serde_json::from_str(include_str!("../../symbrain-managed/assets/manifest.json")).unwrap();
    manifest["cores"][name]["version"]
        .as_str()
        .unwrap()
        .trim_start_matches('v')
        .to_string()
}

#[test]
fn doctor_reports_both_copies_their_versions_and_the_resolved_one() {
    let fixture = Fixture::new();
    let managed = Fixture::stub(&fixture.managed(), "symvault", "0.20.0");
    let homebrew = fixture.homebrew("symvault", "0.25.0");
    let report = fixture.doctor_json(Some(&fixture.prefix()));

    let duplicate = &report["duplicate_cores"][0];
    assert_eq!(duplicate["name"], "symvault", "{report}");
    let copies = duplicate["copies"].as_array().unwrap();
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert_eq!(copies[0]["path"], managed.display().to_string());
    assert_eq!(copies[0]["version"], "0.20.0");
    assert_eq!(copies[0]["owner"], "managed");
    assert_eq!(copies[1]["path"], homebrew.display().to_string());
    assert_eq!(copies[1]["version"], "0.25.0");
    assert_eq!(copies[1]["owner"], "homebrew");
    // `symvault` is not a bundled worker: the managed copy wins the lookup.
    assert_eq!(duplicate["used"], managed.display().to_string());
    assert_eq!(duplicate["used_owner"], "managed");

    let human = fixture.run_with_homebrew(&["doctor"], Some(&fixture.prefix()));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(text.contains("duplicate core copies"), "{text}");
    assert!(
        text.lines().any(|line| line.contains("!  symvault")
            && line.contains(&managed.display().to_string())
            && line.contains("(managed)")
            && line.contains(&homebrew.display().to_string())
            && line.contains("(homebrew)")),
        "{text}"
    );
    assert!(
        text.contains(&format!("resolved copy: {} (managed)", managed.display())),
        "{text}"
    );
    // A warning never changes the exit status, and nothing is removed.
    assert!(human.status.success());
    assert!(managed.exists() && homebrew.exists());
}

#[test]
fn doctor_stays_silent_without_a_homebrew_copy() {
    let fixture = Fixture::new();
    Fixture::stub(&fixture.managed(), "symvault", "0.20.0");
    let report = fixture.doctor_json(None);
    assert!(report.get("duplicate_cores").is_none(), "{report}");
    let human = fixture.run(&["doctor"]);
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(!text.contains("duplicate core copies"), "{text}");
    assert!(!text.contains("homebrew"), "{text}");
}

#[test]
fn setup_fix_leaves_a_core_to_an_equal_or_newer_homebrew_copy() {
    let fixture = Fixture::new();
    // Every other core is already at its pin, so the run never downloads.
    Fixture::stub(
        &fixture.managed(),
        "symcockpit",
        &manifest_pin("symcockpit"),
    );
    let stale = Fixture::stub(&fixture.managed(), "symvault", "0.20.0");
    let pinned = manifest_pin("symvault");
    let homebrew = fixture.homebrew("symvault", &pinned);

    let output = fixture.run_with_homebrew(&["setup", "--fix", "--json"], Some(&fixture.prefix()));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let vault = report["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| result["name"] == "symvault")
        .unwrap();
    assert_eq!(vault["status"], "skipped", "{vault}");
    assert_eq!(vault["homebrew"]["path"], homebrew.display().to_string());
    assert_eq!(vault["homebrew"]["version"], pinned);

    let human = fixture.run_with_homebrew(&["setup", "--fix"], Some(&fixture.prefix()));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.lines().any(|line| line.contains("symvault")
            && line.contains("Homebrew version")
            && line.contains(&homebrew.display().to_string())
            && line.contains("equal or newer")),
        "{text}"
    );
    // The stale managed copy is reported, not replaced.
    assert!(
        fs::read_to_string(&stale).unwrap().contains("0.20.0"),
        "setup must not overwrite the managed copy it skipped"
    );
}
