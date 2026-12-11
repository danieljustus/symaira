//! `symbrowse`, `symoperate` and `symscope` ship beside `symbrain`, but a
//! verified `setup --from-source` build in `~/.symaira/bin` wins the lookup
//! (#1529). `symbrain doctor` names both copies, their versions and the removal
//! that lets the shipped copy take over again.
#![cfg(unix)]

#[path = "../../test-support/coverage.rs"]
mod coverage;
#[path = "../../test-support/spawn_retrying_busy.rs"]
mod spawn_retrying_busy;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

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

    /// A worker stub: `version --json` answers the version probe, a pass-through
    /// call prints the same text as the marker the lookup resolved.
    fn worker(dir: &Path, name: &str, version: &str) -> PathBuf {
        let path = dir.join(name);
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = version ]; then printf '{{\"version\":\"{version}\"}}\\n'; else printf '{version}\\n'; fi\n"
        );
        {
            // `doctor` execs this file; a fork in another test thread must not
            // inherit the write descriptor (ETXTBSY on Linux).
            let _exec = spawn_retrying_busy::write_lock();
            fs::write(&path, script).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    /// What `setup --from-source` publishes for one worker.
    fn source_build(&self, name: &str, version: &str) -> PathBuf {
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = version ]; then printf '{{\"version\":\"{version}\"}}\\n'; else printf '{version}\\n'; fi\n"
        );
        symbrain_managed::install_source(
            &self.managed(),
            name,
            script.as_bytes(),
            symbrain_managed::SourceOrigin {
                receiver_commit: "receiver123",
                module_dir: module_dir(name),
                builder: b"native identity",
            },
        )
        .unwrap();
        self.managed().join(name)
    }

    /// A copy of the real binary with the given workers beside it, as a release
    /// archive lays it out.
    fn bundle(&self, workers: &[(&str, &str)]) -> PathBuf {
        let dir = self.root.path().join("bundle");
        fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("symbrain");
        fs::copy(env!("CARGO_BIN_EXE_symbrain"), &copy).unwrap();
        for (name, version) in workers {
            Self::worker(&dir, name, version);
        }
        copy.canonicalize().unwrap()
    }

    /// The real binary in a private directory with nothing beside it, so the
    /// joined workspace's `target/debug` cannot answer for a worker.
    fn isolated(&self) -> PathBuf {
        let dir = self.root.path().join("gateway");
        let copy = dir.join("symbrain");
        if !copy.exists() {
            fs::create_dir_all(&dir).unwrap();
            fs::copy(env!("CARGO_BIN_EXE_symbrain"), &copy).unwrap();
        }
        copy
    }

    fn run(&self, binary: &Path, args: &[&str]) -> Output {
        let mut command = Command::new(binary);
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
        spawn_retrying_busy::output(&mut command)
    }

    fn doctor_json(&self, binary: &Path) -> Value {
        let output = self.run(binary, &["doctor", "--json"]);
        assert!(output.status.success(), "{:?}", output.stderr);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn doctor_text(&self, binary: &Path) -> String {
        let output = self.run(binary, &["doctor"]);
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

fn module_dir(binary: &str) -> &'static str {
    match binary {
        "symoperate" => "operate",
        "symscope" => "scope",
        _ => "browse",
    }
}

#[test]
fn a_source_build_that_wins_is_reported_with_both_paths_versions_and_the_removal() {
    let fixture = Fixture::new();
    let managed = fixture.source_build("symbrowse", "0.18.0");
    let symbrain = fixture.bundle(&[("symbrowse", "0.19.0")]);
    let beside = symbrain.parent().unwrap().join("symbrowse");

    // The source build is what actually runs, and doctor says so.
    let browse = fixture.run(&symbrain, &["browse"]);
    assert_eq!(String::from_utf8_lossy(&browse.stdout).trim(), "0.18.0");
    let report = fixture.doctor_json(&symbrain);
    let shadowed = report["worker_shadowing"].as_array().unwrap();
    assert_eq!(shadowed.len(), 1, "{report}");
    let browse = &shadowed[0];
    assert_eq!(browse["name"], "symbrowse");
    assert_eq!(browse["resolved"], managed.display().to_string());
    assert_eq!(browse["resolved_version"], "0.18.0");
    assert_eq!(browse["resolved_origin"], "managed");
    assert_eq!(browse["shipped"], beside.display().to_string());
    assert_eq!(browse["shipped_version"], "0.19.0");
    assert_eq!(
        browse["remove_command"],
        format!(
            "rm -f {} {}",
            managed.display(),
            fixture
                .managed()
                .join("symbrowse.provenance.json")
                .display()
        )
    );
    // The copy is a deliberate source build, not a superseded leftover.
    assert!(report.get("superseded_cores").is_none(), "{report}");

    let text = fixture.doctor_text(&symbrain);
    assert!(text.contains("shadowed bundled workers"), "{text}");
    assert!(
        text.lines()
            .any(|line| line.contains(&managed.display().to_string())),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains("shipped copy") && line.contains("0.19.0")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.contains("remove the managed copy with:")
                && line.contains("symbrowse.provenance.json")
                && line.contains("the shipped one then wins again")),
        "{text}"
    );
    assert!(
        !text.contains("--force-release"),
        "the manifest pins no worker, so that flag cannot restore one: {text}"
    );
    assert!(managed.exists(), "doctor never deletes");
    assert!(fixture.managed().join("symbrowse.provenance.json").exists());
}

#[test]
fn every_bundled_worker_is_checked() {
    for binary in ["symbrowse", "symoperate", "symscope"] {
        let fixture = Fixture::new();
        fixture.source_build(binary, "0.18.0");
        let symbrain = fixture.bundle(&[(binary, "0.19.0")]);
        let report = fixture.doctor_json(&symbrain);
        let shadowed = report["worker_shadowing"]
            .as_array()
            .unwrap_or_else(|| panic!("{binary}: {report}"));
        assert_eq!(shadowed.len(), 1, "{binary}: {report}");
        assert_eq!(shadowed[0]["name"], binary);
        assert_eq!(shadowed[0]["shipped_version"], "0.19.0");
    }
}

#[test]
fn a_shipped_worker_that_wins_is_not_reported() {
    let fixture = Fixture::new();
    let symbrain = fixture.bundle(&[("symbrowse", "0.19.0")]);
    let report = fixture.doctor_json(&symbrain);
    assert!(report.get("worker_shadowing").is_none(), "{report}");
    let text = fixture.doctor_text(&symbrain);
    assert!(!text.contains("shadowed bundled workers"), "{text}");
}

#[test]
fn a_stale_managed_copy_that_loses_stays_a_superseded_copy() {
    let fixture = Fixture::new();
    let stale = Fixture::worker(&fixture.managed(), "symbrowse", "0.18.0");
    let symbrain = fixture.bundle(&[("symbrowse", "0.19.0")]);
    let report = fixture.doctor_json(&symbrain);
    assert!(report.get("worker_shadowing").is_none(), "{report}");
    let cores = report["superseded_cores"].as_array().unwrap();
    assert_eq!(cores.len(), 1, "{report}");
    assert_eq!(cores[0]["path"], stale.display().to_string());
    assert_eq!(cores[0]["winner_origin"], "bundled beside symbrain");
}

#[test]
fn without_a_shipped_copy_the_section_stays_silent() {
    let fixture = Fixture::new();
    let managed = fixture.source_build("symbrowse", "0.18.0");
    let symbrain = fixture.isolated();
    let browse = fixture.run(&symbrain, &["browse"]);
    assert_eq!(String::from_utf8_lossy(&browse.stdout).trim(), "0.18.0");
    let report = fixture.doctor_json(&symbrain);
    assert!(report.get("worker_shadowing").is_none(), "{report}");
    assert!(managed.exists(), "the only copy is kept");
}
