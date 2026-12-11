#![cfg(target_os = "macos")]

use std::{
    fs,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use symbrowse_core::policy::SsrfGuard;
use symbrowse_engine::capabilities::Capabilities;
use symbrowse_engine_safari::{
    ATTACH_ENGINE_KIND, AttachEngine, AttachError, NavigationPolicy, OsascriptRunner, ScriptRunner,
};

/// Answers the AppleScripts the attach engine generates, so every test stays
/// off the person's real Safari. The `calls` log is the evidence for what the
/// engine actually addressed.
#[derive(Clone)]
struct ScriptedRunner {
    calls: Arc<Mutex<Vec<String>>>,
    create_answer: String,
    marker_index: String,
    window_answer: String,
    url: Arc<Mutex<String>>,
    apply_navigation: bool,
    evaluate_answer: String,
    /// Where a committed `back`/`forward` step lands, when the fixture pages
    /// have history entries.
    history: Option<(String, String)>,
}

impl ScriptedRunner {
    fn new() -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            create_answer: "77:3:1".to_owned(),
            marker_index: "3".to_owned(),
            window_answer: "9".to_owned(),
            url: Arc::new(Mutex::new(String::new())),
            apply_navigation: true,
            evaluate_answer: "\"https://example.test/\"".to_owned(),
            history: None,
        }
    }

    /// Gives the tab a committed history entry in each direction, as a real
    /// Safari tab does after two page loads.
    fn with_history(mut self, back: &str, forward: &str) -> Self {
        self.history = Some((back.to_owned(), forward.to_owned()));
        self
    }

    fn with_create_answer(mut self, answer: &str) -> Self {
        self.create_answer = answer.to_owned();
        self
    }

    fn with_marker_index(mut self, index: &str) -> Self {
        self.marker_index = index.to_owned();
        self
    }

    fn with_url(self, url: &str) -> Self {
        *self.url.lock().expect("url lock") = url.to_owned();
        self
    }

    /// Keeps the polled URL fixed, as a redirecting or stalled page does.
    fn with_static_url(mut self, url: &str) -> Self {
        *self.url.lock().expect("url lock") = url.to_owned();
        self.apply_navigation = false;
        self
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl ScriptRunner for ScriptedRunner {
    fn run(&self, script: &str, _timeout: Duration) -> Result<String, AttachError> {
        self.calls
            .lock()
            .expect("calls lock")
            .push(script.to_owned());
        if script.contains("make new tab") {
            return Ok(self.create_answer.clone());
        }
        if script.contains("repeat with i") {
            return Ok(self.marker_index.clone());
        }
        if script.contains("count of tabs of target_window") {
            return Ok(self.window_answer.clone());
        }
        if script.contains("set URL of ") {
            if self.apply_navigation
                && let Some(target) = script
                    .split(" to \"")
                    .nth(1)
                    .and_then(|rest| rest.split('"').next())
            {
                *self.url.lock().expect("url lock") = target.to_owned();
            }
            return Ok(String::new());
        }
        if script.contains("return URL") {
            return Ok(self.url.lock().expect("url lock").clone());
        }
        if self.apply_navigation
            && let Some(target) = self.history.as_ref().and_then(|(back, forward)| {
                if script.contains("history.back()") {
                    Some(back)
                } else if script.contains("history.forward()") {
                    Some(forward)
                } else {
                    None
                }
            })
        {
            // The traversal commits before the next URL read, exactly like
            // Safari answering the tab URL property after `history.back()`.
            *self.url.lock().expect("url lock") = target.clone();
            return Ok(String::new());
        }
        if script.contains("do JavaScript") {
            return Ok(self.evaluate_answer.clone());
        }
        Ok(String::new())
    }
}

fn launched_engine(runner: ScriptedRunner) -> AttachEngine<ScriptedRunner> {
    let engine = AttachEngine::new(runner).with_session_marker("symbrowse-session-test");
    engine.launch().expect("attach launch opens a tab");
    engine
}

#[test]
fn attach_launch_opens_its_own_tab_and_close_never_quits_safari() {
    let runner = ScriptedRunner::new();
    let mut engine = AttachEngine::new(runner.clone()).with_session_marker("session-test");
    engine.launch().expect("launch creates a tab");
    engine.launch().expect("launch is idempotent");
    let calls = runner.calls();
    assert_eq!(calls.len(), 1, "launch created more than one tab");
    assert!(calls[0].contains("make new tab at end of tabs of target_window"));
    assert!(calls[0].contains("set target_window to window 1"));
    assert!(calls[0].contains("window.name ="));
    assert!(calls[0].contains("session-test"));

    engine.close().expect("close");
    engine.close().expect("idempotent close");
    assert_eq!(runner.calls().len(), 1, "close ran a script");
    assert!(matches!(engine.new_context(), Err(AttachError::Closed)));
}

#[test]
fn attach_refuses_non_web_targets_and_evaluation_before_the_runner() {
    let runner = ScriptedRunner::new();
    let engine = AttachEngine::new(runner.clone());
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    assert!(engine.navigate(&page, "file:///etc/passwd").is_err());
    assert!(runner.calls().is_empty());
    assert!(matches!(
        engine.evaluate("document.title"),
        Err(AttachError::Unsupported { .. })
    ));
    assert!(
        runner.calls().is_empty(),
        "evaluation needs explicit opt-in"
    );
}

#[test]
fn attach_navigation_uses_the_tab_property_and_never_the_front_window() {
    let runner = ScriptedRunner::new()
        .with_url("https://example.test/")
        .with_marker_index("3");
    let mut engine = launched_engine(runner.clone());
    engine.set_interactions_opt_in(true);
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    let result = engine.navigate(&page, "https://example.test/").unwrap();
    assert_eq!(result.frame_id, "safari-live");
    assert_eq!(result.url, "https://example.test/");
    let calls = runner.calls();
    assert!(
        calls
            .iter()
            .any(|call| call
                .contains("set URL of tab 3 of window id 77 to \"https://example.test/\"")),
        "navigation did not use the tab URL property: {calls:?}"
    );
    assert!(
        !calls
            .iter()
            .skip(1)
            .any(|call| call.contains("window 1") || call.contains("current tab")),
        "navigation addressed the front window or current tab: {calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.contains("return URL")),
        "navigation must poll the tab URL property"
    );
    assert_eq!(
        engine.evaluate("document.title").unwrap(),
        serde_json::Value::String("https://example.test/".to_owned())
    );
    assert!(matches!(
        engine.evaluate("document.cookie"),
        Err(AttachError::Unsupported { .. })
    ));
}

#[test]
fn attach_follows_the_marker_when_the_person_moves_the_tab() {
    let runner = ScriptedRunner::new()
        .with_marker_index("5")
        .with_url("https://example.test/");
    let engine = launched_engine(runner.clone());
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    engine.navigate(&page, "https://example.test/").unwrap();
    assert!(
        runner
            .calls()
            .iter()
            .any(|call| call.contains("set URL of tab 5 of window id 77")),
        "marker lookup did not re-address the moved tab"
    );
}

#[test]
fn attach_falls_back_to_the_recorded_index_without_apple_events_javascript() {
    let runner = ScriptedRunner::new()
        .with_create_answer("77:3:0")
        .with_url("https://example.test/");
    let engine = launched_engine(runner.clone());
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    engine.navigate(&page, "https://example.test/").unwrap();
    let calls = runner.calls();
    assert!(
        !calls.iter().any(|call| call.contains("repeat with i")),
        "marker scan ran although the marker could not be set"
    );
    assert!(
        calls
            .iter()
            .any(|call| call.contains("set URL of tab 3 of window id 77")),
        "index fallback did not address the recorded tab"
    );
}

#[test]
fn attach_reports_a_missing_session_tab_as_typed_tab_unavailable() {
    let runner = ScriptedRunner::new().with_marker_index("0");
    let engine = launched_engine(runner);
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    let error = engine
        .navigate(&page, "https://example.test/")
        .expect_err("closed session tab");
    assert!(matches!(
        error,
        AttachError::Prerequisite {
            check: symbrowse_engine_safari::SafariPrerequisite::TabUnavailable,
            ..
        }
    ));
}

#[test]
fn attach_rejects_a_launch_answer_without_a_tab() {
    let runner = ScriptedRunner::new().with_create_answer("not a tab");
    let engine = AttachEngine::new(runner);
    let error = engine.launch().expect_err("malformed launch answer");
    assert!(matches!(
        error,
        AttachError::Prerequisite {
            check: symbrowse_engine_safari::SafariPrerequisite::TabUnavailable,
            ..
        }
    ));
}

#[test]
fn attach_capabilities_are_honest() {
    let mut engine = AttachEngine::new(ScriptedRunner::new());
    let read_only: Capabilities = engine.capabilities();
    assert_eq!(read_only.kind, ATTACH_ENGINE_KIND);
    assert_eq!(read_only.launch_mode, "attach");
    assert!(
        read_only
            .interfaces
            .iter()
            .any(|name| name == "InspectionEngine")
    );
    assert!(
        !read_only
            .interfaces
            .iter()
            .any(|name| name == "InteractionEngine")
    );
    engine.set_interactions_opt_in(true);
    assert!(
        !engine
            .capabilities()
            .interfaces
            .iter()
            .any(|name| name == "InteractionEngine")
    );
    engine.set_navigation_policy(NavigationPolicy::from_allowlist(&[
        "https://example.test".to_owned()
    ]));
    assert!(
        !engine
            .capabilities()
            .interfaces
            .iter()
            .any(|name| name == "InteractionEngine"),
        "invalid policy configuration must not advertise interactions"
    );
    engine.set_navigation_policy(NavigationPolicy::from_allowlist(&[
        "example.test".to_owned()
    ]));
    assert!(
        engine
            .capabilities()
            .interfaces
            .iter()
            .any(|name| name == "InteractionEngine")
    );
}

#[test]
fn attach_policy_denies_before_script_runner_and_ssrf_fails_closed() {
    let runner = ScriptedRunner::new();
    let policy = NavigationPolicy::from_allowlist(&["allowed.example".to_owned()]);
    let engine = AttachEngine::new(runner.clone()).with_navigation_policy(policy);
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    let error = engine
        .navigate(&page, "https://blocked.example/")
        .expect_err("blocked navigation");
    assert!(
        matches!(error, AttachError::InvalidTarget { reason, .. } if reason.contains("allowlist"))
    );
    assert!(runner.calls().is_empty(), "denied URL reached ScriptRunner");

    let ssrf = SsrfGuard::with_lookup(false, |_host| Ok(vec!["192.168.1.10".to_owned()]));
    let runner = ScriptedRunner::new();
    let engine = AttachEngine::new(runner.clone())
        .with_navigation_policy(NavigationPolicy::new().with_ssrf_guard(ssrf));
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    let error = engine
        .navigate(&page, "https://public.example/")
        .expect_err("SSRF-denied navigation");
    assert!(matches!(error, AttachError::InvalidTarget { reason, .. } if reason.contains("SSRF")));
    assert!(runner.calls().is_empty(), "denied URL reached ScriptRunner");

    let ssrf = SsrfGuard::with_lookup(false, |_host| Err("resolver unavailable".to_owned()));
    let runner = ScriptedRunner::new();
    let engine = AttachEngine::new(runner.clone())
        .with_navigation_policy(NavigationPolicy::new().with_ssrf_guard(ssrf));
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    let error = engine
        .navigate(&page, "https://unresolvable.example/")
        .expect_err("resolution failure must deny navigation");
    assert!(matches!(error, AttachError::InvalidTarget { reason, .. } if reason.contains("SSRF")));
    assert!(
        runner.calls().is_empty(),
        "resolution failure reached ScriptRunner"
    );
}

#[test]
fn attach_prerequisites_are_distinct_and_never_enable_permissions() {
    for (token, expected) in [
        ("application_unavailable", "Safari application unavailable"),
        (
            "automation_permission_denied",
            "Safari Automation permission denied",
        ),
    ] {
        let engine = AttachEngine::new(StaticRunner(token));
        let error = engine
            .check_prerequisites()
            .expect_err("blocked prerequisite");
        assert!(error.to_string().contains(expected));
    }
}

struct StaticRunner(&'static str);

impl ScriptRunner for StaticRunner {
    fn run(&self, _script: &str, _timeout: Duration) -> Result<String, AttachError> {
        Ok(self.0.to_owned())
    }
}

/// #1564: `back` and `forward` report the URL of the committed document, not
/// the page the step left, in both directions.
#[test]
fn attach_history_steps_report_the_committed_url_in_both_directions() {
    let runner = ScriptedRunner::new()
        .with_url("https://example.test/second")
        .with_history("https://example.test/", "https://example.test/second");
    let mut engine = launched_engine(runner.clone()).with_poll_interval(Duration::from_millis(1));
    engine.set_interactions_opt_in(true);

    let back = engine
        .navigation("back", Duration::from_secs(1))
        .expect("back");
    assert_eq!(
        back.url, "https://example.test/",
        "back reported the page it left"
    );
    assert_eq!(back.frame_id, "safari-live");

    let forward = engine
        .navigation("forward", Duration::from_secs(1))
        .expect("forward");
    assert_eq!(
        forward.url, "https://example.test/second",
        "forward reported the page it left"
    );

    let calls = runner.calls();
    assert!(
        calls.iter().any(|call| call.contains("history.back()")),
        "back never reached the session tab: {calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.contains("history.forward()")),
        "forward never reached the session tab: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .filter(|call| call.contains("return URL"))
            .count()
            >= 4,
        "each step must re-read the committed tab URL: {calls:?}"
    );
}

/// A step without an entry in that direction cannot change the tab, so it
/// settles after the quiet window instead of reporting a stale URL instantly.
#[test]
fn attach_history_no_op_settles_after_the_quiet_window() {
    let runner = ScriptedRunner::new().with_static_url("https://example.test/only");
    let mut engine = launched_engine(runner).with_poll_interval(Duration::from_millis(1));
    engine.set_interactions_opt_in(true);

    let started = Instant::now();
    let back = engine
        .navigation("back", Duration::from_millis(60))
        .expect("no-op back");
    let elapsed = started.elapsed();
    assert_eq!(back.url, "https://example.test/only");
    assert!(
        elapsed >= Duration::from_millis(60),
        "no-op step returned before its quiet window: {elapsed:?}"
    );
}

#[test]
fn attach_history_steps_need_the_interaction_opt_in() {
    let runner = ScriptedRunner::new();
    let engine = launched_engine(runner.clone());
    let error = engine
        .navigation("back", Duration::from_secs(1))
        .expect_err("script-backed history needs opt-in");
    assert!(matches!(error, AttachError::Unsupported { .. }));
    assert!(
        !runner
            .calls()
            .iter()
            .any(|call| call.contains("history.back()")),
        "a refused step still reached the tab"
    );
}

#[test]
fn attach_times_out_stable_redirects_and_unsettled_navigation() {
    let redirect = ScriptedRunner::new().with_static_url("https://example.test/final");
    let engine = launched_engine(redirect);
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    assert!(matches!(
        engine
            .with_navigation_timeout(Duration::from_millis(50))
            .with_poll_interval(Duration::from_millis(1))
            .navigate(&page, "https://example.test/start"),
        Err(AttachError::NavigationDidNotSettle { .. })
    ));

    let hanging = ScriptedRunner::new().with_static_url("");
    let engine = AttachEngine::new(hanging)
        .with_session_marker("session-test")
        .with_navigation_timeout(Duration::from_millis(10))
        .with_poll_interval(Duration::from_millis(1));
    engine.launch().expect("attach launch");
    let page = engine.new_page(&engine.new_context().unwrap()).unwrap();
    assert!(matches!(
        engine.navigate(&page, "https://example.test/start"),
        Err(AttachError::NavigationDidNotSettle { .. })
    ));
}

#[test]
fn osascript_runner_kills_descendant_holding_stdout() {
    use std::os::unix::fs::PermissionsExt;

    let suffix = format!(
        "{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let path = std::env::temp_dir().join(format!("symbrowse-safari-descendant-{suffix}"));
    let marker = std::env::temp_dir().join(format!("symbrowse-safari-descendant-pid-{suffix}"));
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&marker);
    fs::write(
        &path,
        format!(
            "#!/bin/sh\n(sleep 60) &\nprintf '%s' \"$!\" > '{}'\nexit 0\n",
            marker.display()
        ),
    )
    .expect("write descendant helper");
    let mut permissions = fs::metadata(&path).expect("helper metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("make helper executable");

    let started = Instant::now();
    let result = OsascriptRunner::new()
        .with_program(&path)
        .run("script delivered on stdin", Duration::from_millis(1500));
    let elapsed = started.elapsed();
    assert!(
        result.is_err(),
        "descendant-held stdout must not report success"
    );
    // The deadline leaves the helper time to record the descendant pid even
    // when the machine is loaded; the bound still proves the runner does not
    // wait for the 60 s descendant.
    assert!(
        elapsed < Duration::from_secs(6),
        "runner exceeded bound: {elapsed:?}"
    );

    let descendant = fs::read_to_string(&marker)
        .expect("helper recorded descendant pid")
        .trim()
        .to_owned();
    let mut dead = false;
    for _ in 0..50 {
        let status = std::process::Command::new("/bin/kill")
            .args(["-0", &descendant])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("probe descendant");
        if !status.success() {
            dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        dead,
        "descendant {descendant} survived process-group cleanup"
    );
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(marker);
}

#[test]
fn osascript_runner_drains_large_output_and_enforces_bound() {
    use std::os::unix::fs::PermissionsExt;

    let path = std::env::temp_dir().join(format!(
        "symbrowse-safari-osascript-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "#!/bin/sh\ndd if=/dev/zero bs=100000 count=1 2>/dev/null | tr '\\000' x\n",
    )
    .expect("write helper");
    let mut permissions = fs::metadata(&path).expect("helper metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("make helper executable");

    let runner = OsascriptRunner::new()
        .with_program(&path)
        .with_max_output_bytes(100_000);
    let output = runner
        .run("ignored", Duration::from_secs(2))
        .expect("large output should drain without deadlock");
    assert_eq!(output.len(), 100_000);

    let bounded = OsascriptRunner::new()
        .with_program(&path)
        .with_max_output_bytes(99_999);
    assert!(matches!(
        bounded.run("ignored", Duration::from_secs(2)),
        Err(AttachError::Runner { message }) if message.contains("stdout exceeded")
    ));
    fs::remove_file(path).expect("remove helper");
}

#[test]
fn osascript_runner_bounds_blocked_stdin_and_script_size() {
    use std::os::unix::fs::PermissionsExt;

    let path = std::env::temp_dir().join(format!(
        "symbrowse-safari-stdin-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(&path, "#!/bin/sh\nsleep 60\n").expect("write helper");
    let mut permissions = fs::metadata(&path).expect("helper metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&path, permissions).expect("make helper executable");

    let runner = OsascriptRunner::new().with_program(&path);
    let started = Instant::now();
    assert!(matches!(
        runner.run(&"x".repeat(128 * 1024), Duration::from_millis(100)),
        Err(AttachError::TimedOut { .. })
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        runner.run(&"x".repeat(1024 * 1024 + 1), Duration::from_secs(1)),
        Err(AttachError::Runner { message }) if message.contains("script exceeded")
    ));
    fs::remove_file(path).expect("remove helper");
}
