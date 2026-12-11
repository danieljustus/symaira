//! `symbrowse state check` (#1548): signed-in precheck over saved states.
//!
//! The acceptance criterion is a verdict from cookie metadata only: a state with
//! one valid and one expired cookie is `yes` with the right earliest expiry, a
//! state with only expired cookies is `no`, and no cookie **value** appears in
//! text, JSON or the journal. The tests write real state files (schema 3,
//! plaintext) so the CLI exercises the production decode path.

#![cfg(unix)]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const SECRET: &str = "SUPERSECRET";

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let base = std::env::temp_dir();
        let base = if base.as_os_str().len() > 40 {
            PathBuf::from("/tmp")
        } else {
            base
        };
        let root = base.join(format!("sc-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("s/symbrowse/states")).expect("state dir");
        fs::create_dir_all(root.join("h")).expect("home");
        Self { root }
    }

    fn states(&self) -> PathBuf {
        self.root.join("s/symbrowse/states")
    }

    fn write_state(&self, name: &str, cookies: &[(String, i64, bool)], origin: &str) {
        let cookies: Vec<String> = cookies
            .iter()
            .map(|(cookie, expires, session)| {
                format!(
                    "{{\"name\":{cookie:?},\"value\":\"{SECRET}\",\"domain\":\".example.com\",\"path\":\"/\",\"expires\":{expires},\"size\":11,\"http_only\":true,\"secure\":true,\"session\":{session}}}"
                )
            })
            .collect();
        let body = format!(
            "{{\"schema_version\":3,\"name\":{name:?},\"saved_at\":\"2026-12-01T00:00:00Z\",\"expires_at\":\"2027-01-01T00:00:00Z\",\"key_source\":\"none\",\"origins\":{{\"{origin}\":{{\"cookies\":[{}],\"local_storage\":{{}}}}}}}}",
            cookies.join(",")
        );
        let header = "{\"schema_version\":3,\"saved_at\":\"2026-12-01T00:00:00Z\",\"expires_at\":\"2027-01-01T00:00:00Z\",\"key_source\":\"none\"}";
        let mut raw = Vec::new();
        raw.extend_from_slice(b"SYMBROWSE-STATE\0");
        raw.extend_from_slice(header.as_bytes());
        raw.push(b'\n');
        raw.extend_from_slice(body.as_bytes());
        fs::write(self.states().join(format!("{name}.json")), raw).expect("write state");
    }

    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_symbrowse"))
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .env("HOME", self.root.join("h"))
            .env("XDG_STATE_HOME", self.root.join("s"))
            .env("XDG_CONFIG_HOME", self.root.join("c"))
            .env("XDG_CACHE_HOME", self.root.join("k"))
            .env("XDG_DATA_HOME", self.root.join("d"))
            .env("XDG_RUNTIME_DIR", self.root.join("r"))
            .env("TMPDIR", self.root.join("t"))
            .env("SYMBROWSE_KEY_SOURCE", "env")
            .env("SYMBROWSE_ENCRYPTION_KEY", KEY)
            .env("SYMBROWSE_NO_AUTOSTART", "1")
            .env("LANG", "C")
            .output()
            .expect("run symbrowse");
        (
            output.status.code().expect("exit code"),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A fixed far-future expiry keeps the reported timestamp byte-comparable.
const VALID_EXPIRY: i64 = 2_000_000_000; // 2033-05-18T03:33:20Z
const VALID_EXPIRY_TEXT: &str = "2033-05-18T03:33:20Z";
const EXPIRED_EXPIRY: i64 = 1_000_000_000; // 2001-09-09T01:46:40Z

#[test]
fn one_valid_and_one_expired_cookie_is_signed_in_with_its_earliest_expiry() {
    let fixture = Fixture::new("mixed");
    fixture.write_state(
        "mixed",
        &[
            ("sid".to_owned(), VALID_EXPIRY, false),
            ("stale".to_owned(), EXPIRED_EXPIRY, false),
        ],
        "https://app.example.com",
    );

    let (code, stdout, stderr) =
        fixture.run(&["state", "check", "mixed", "--origin", "app.example.com"]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("signed_in: yes"), "{stdout}");
    assert!(
        stdout.contains("cookies: 2 matched (1 valid, 1 expired, 0 session-only)"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("earliest_expiry: {VALID_EXPIRY_TEXT} (sid)")),
        "earliest expiry must be the valid cookie's: {stdout}"
    );
    assert!(stdout.contains("expired: stale"), "{stdout}");
    assert!(!stdout.contains(SECRET) && !stderr.contains(SECRET));

    let (code, stdout, stderr) = fixture.run(&[
        "state",
        "check",
        "mixed",
        "--origin",
        "https://app.example.com:8443/login?x=1",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr={stderr}");
    let envelope: serde_json::Value = serde_json::from_str(&stdout).expect("JSON envelope");
    let data = &envelope["data"];
    assert_eq!(envelope["success"], true);
    assert_eq!(data["verdict"], "yes");
    assert_eq!(data["origin"], "app.example.com");
    assert_eq!(data["count"], 2);
    assert_eq!(data["valid"], 1);
    assert_eq!(data["expired"], 1);
    assert_eq!(data["session_only"], 0);
    assert_eq!(data["earliest_cookie"], "sid");
    assert_eq!(data["earliest_expiry"], VALID_EXPIRY_TEXT);
    assert!(
        !stdout.contains(SECRET),
        "cookie value leaked into JSON: {stdout}"
    );
}

#[test]
fn only_expired_cookies_is_not_signed_in() {
    let fixture = Fixture::new("expired");
    fixture.write_state(
        "expired",
        &[
            ("stale".to_owned(), EXPIRED_EXPIRY, false),
            ("older".to_owned(), EXPIRED_EXPIRY - 600, false),
        ],
        "https://app.example.com",
    );

    let (code, stdout, stderr) =
        fixture.run(&["state", "check", "expired", "--origin", "app.example.com"]);
    assert_eq!(code, 1, "a `no` verdict exits 1: {stdout} {stderr}");
    assert!(stdout.contains("signed_in: no"), "{stdout}");
    assert!(stdout.contains("expired: older, stale"), "{stdout}");
    assert!(!stdout.contains(SECRET));
}

#[test]
fn session_only_cookies_are_reported_separately_and_count_as_valid() {
    let fixture = Fixture::new("session");
    fixture.write_state(
        "session",
        &[("csrf".to_owned(), -1, true)],
        "https://app.example.com",
    );

    let (code, stdout, _) = fixture.run(&[
        "state",
        "check",
        "session",
        "--origin",
        "app.example.com",
        "--json",
    ]);
    assert_eq!(code, 0);
    let envelope: serde_json::Value = serde_json::from_str(&stdout).expect("JSON envelope");
    assert_eq!(envelope["data"]["verdict"], "yes");
    assert_eq!(envelope["data"]["session_only"], 1);
    assert_eq!(envelope["data"]["valid"], 1);
    assert_eq!(envelope["data"]["expired"], 0);
    assert!(!stdout.contains(SECRET));
}

#[test]
fn an_origin_without_cookies_is_unknown() {
    let fixture = Fixture::new("foreign");
    fixture.write_state(
        "foreign",
        &[("sid".to_owned(), VALID_EXPIRY, false)],
        "https://app.example.com",
    );

    let (code, stdout, _) =
        fixture.run(&["state", "check", "foreign", "--origin", "other.example.net"]);
    assert_eq!(code, 2, "an `unknown` verdict exits 2: {stdout}");
    assert!(stdout.contains("signed_in: unknown"), "{stdout}");
    assert!(stdout.contains("cookies: 0 matched"), "{stdout}");
}

#[test]
fn missing_states_and_origins_are_typed_errors() {
    let fixture = Fixture::new("errors");
    let (code, stdout, stderr) =
        fixture.run(&["state", "check", "nope", "--origin", "app.example.com"]);
    assert_eq!(code, 1, "{stdout} {stderr}");
    assert!(stderr.contains("state \"nope\" not found"), "{stderr}");

    let (code, stdout, stderr) = fixture.run(&["state", "check", "nope"]);
    assert_eq!(code, 2, "usage errors exit 2: {stdout} {stderr}");
    assert!(stderr.contains("--origin"), "{stderr}");
}

#[test]
fn the_session_variant_reports_a_missing_daemon_instead_of_starting_a_browser() {
    let fixture = Fixture::new("live");
    let (code, stdout, stderr) = fixture.run(&[
        "state",
        "check",
        "--session",
        "default",
        "--origin",
        "app.example.com",
    ]);
    // Autostart is disabled: the live precheck must fail as a typed daemon
    // error rather than launching Chrome or navigating.
    assert_ne!(code, 0, "{stdout} {stderr}");
    assert!(
        stderr.to_lowercase().contains("daemon"),
        "expected a daemon diagnostic: {stderr}"
    );
}

#[test]
fn help_documents_the_origin_flag() {
    let fixture = Fixture::new("help");
    let (code, stdout, stderr) = fixture.run(&["state", "check", "--help"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("--origin"), "{stdout}");
    assert!(stdout.contains("Usage:"), "{stdout}");

    let (code, stdout, _) = fixture.run(&["state", "--help"]);
    assert_eq!(code, 0);
    assert!(
        stdout.contains("check       Check whether a saved state"),
        "{stdout}"
    );
}

#[test]
fn state_files_are_never_rewritten_by_a_check() {
    let fixture = Fixture::new("readonly");
    fixture.write_state(
        "keep",
        &[("sid".to_owned(), VALID_EXPIRY, false)],
        "https://app.example.com",
    );
    let path = Path::new(&fixture.states()).join("keep.json");
    let before = fs::read(&path).expect("state file");
    let (code, _, _) = fixture.run(&["state", "check", "keep", "--origin", "app.example.com"]);
    assert_eq!(code, 0);
    let after = fs::read(&path).expect("state file");
    assert_eq!(before, after, "state check must not rewrite the state file");
}
