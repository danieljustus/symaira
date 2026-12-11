#![deny(unsafe_code)]
//! The daemon's external risk decider, driven end to end (#1562).
//!
//! Every other daemon test runs with `SYMBROWSE_SYMGUARD=off`, so the path in
//! which the daemon spawns an external `symbrain guard decide`-shaped process,
//! reaps it and applies its verdict was never exercised. #1545 shipped because
//! of that gap. These tests start a real daemon in a child process whose
//! `SYMBROWSE_SYMGUARD` points at a fake guard executable checked in under
//! `tests/fixtures/guard/`.
//!
//! The decider is handed over through `Command::env` and never by mutating the
//! process environment (`std::env::set_var` is `unsafe` in edition 2024 and
//! this workspace owns no unsafe code). The daemon runs the `static` engine, so
//! `open` performs a real HTTP fetch against a local fixture server and no
//! Chrome is involved.
//!
//! `doctor`'s guard check consumes the same `policy_guard::Guard::detect()`
//! result the daemon reports through `policy.explain`, so the `guard_active`
//! and guard-command assertions below cover that check's input as well.

mod common;

#[cfg(unix)]
mod unix {
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        path::PathBuf,
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use symbrowse_daemon::{
        Client, ClientOptions, Frame, Response, Server, ServerOptions, SessionSpec, codes,
    };

    /// Ignored test of this binary that serves as the daemon process.
    const DAEMON_FIXTURE: &str = "guard_daemon_fixture";
    const FIXTURE_ROOT_ENV: &str = "SYMBROWSE_TEST_GUARD_DAEMON_ROOT";
    const GUARD_ENV: &str = "SYMBROWSE_SYMGUARD";
    const SESSION: &str = "guarded";
    /// Generous bound for any event these tests wait on. Never a deadline the
    /// behaviour under test has to beat.
    const WAIT: Duration = Duration::from_secs(30);

    fn guard_fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/guard")
            .join(name)
    }

    /// A real daemon process with the fake guard wired in through its
    /// environment. Dropping it stops the daemon and removes its sandbox.
    struct GuardDaemon {
        root: PathBuf,
        socket: PathBuf,
        log: PathBuf,
        child: Child,
    }

    impl GuardDaemon {
        fn start(guard: &str) -> Self {
            let root = crate::common::short_socket_root("sb-guard");
            fs::create_dir_all(&root).expect("guard daemon root");
            let log = root.join("daemon.log");
            let stdout = fs::File::create(&log).expect("guard daemon log");
            let stderr = stdout.try_clone().expect("guard daemon log");
            let child = Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    DAEMON_FIXTURE,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(FIXTURE_ROOT_ENV, &root)
                .env(GUARD_ENV, guard_fixture(guard))
                .env("HOME", root.join("home"))
                .env("XDG_CONFIG_HOME", root.join("xdg-config"))
                .env("SYMBROWSE_OOB_NOTIFY", "off")
                .env("SYMBROWSE_APPROVAL_TIMEOUT", "30")
                .env_remove("SYMBROWSE_MCP")
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .spawn()
                .expect("spawn guard daemon");
            let socket = root.join("default.sock");
            let mut daemon = Self {
                root,
                socket,
                log,
                child,
            };
            daemon.wait_until_ready();
            daemon
        }

        fn client(&self) -> Client {
            Client::new(ClientOptions {
                socket_path: self.socket.clone(),
                session: SESSION.to_owned(),
                autostart: false,
                read_timeout: WAIT,
                ..Default::default()
            })
        }

        fn request(&self, frame: Frame) -> Response {
            let command = frame.cmd.clone();
            self.client()
                .request_without_autostart(frame)
                .unwrap_or_else(|error| {
                    panic!(
                        "daemon transport failed for {command}: {error:?}\n{}",
                        self.log_text()
                    )
                })
        }

        fn log_text(&self) -> String {
            fs::read_to_string(&self.log).unwrap_or_default()
        }

        fn has_exited(&mut self) -> bool {
            self.child
                .try_wait()
                .expect("guard daemon status")
                .is_some()
        }

        fn wait_until_ready(&mut self) {
            let deadline = Instant::now() + WAIT;
            let client = self.client();
            while Instant::now() < deadline {
                assert!(
                    !self.has_exited(),
                    "guard daemon exited before it served:\n{}",
                    self.log_text()
                );
                let ready = client
                    .request_without_autostart(Frame {
                        cmd: "daemon.status".into(),
                        ..Default::default()
                    })
                    .is_ok_and(|response| response.success);
                if ready {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("guard daemon did not become ready:\n{}", self.log_text());
        }
    }

    impl Drop for GuardDaemon {
        fn drop(&mut self) {
            let client = Client::new(ClientOptions {
                socket_path: self.socket.clone(),
                session: SESSION.to_owned(),
                autostart: false,
                read_timeout: Duration::from_secs(2),
                ..Default::default()
            });
            let _ = client.request_without_autostart(Frame {
                cmd: "daemon.stop".into(),
                ..Default::default()
            });
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// The daemon process these tests drive.
    #[test]
    #[ignore = "daemon process spawned by the guard tests with SYMBROWSE_SYMGUARD set"]
    fn guard_daemon_fixture() {
        let root = PathBuf::from(std::env::var_os(FIXTURE_ROOT_ENV).expect("fixture root"));
        let mut spec = SessionSpec::for_session(SESSION);
        spec.state_dir = root.join("state");
        spec.cache_dir = root.join("cache");
        spec.daemon_log = root.join("daemon.log");
        spec.socket_path = root.join("default.sock");
        // Static engine: the guarded command is a real HTTP fetch, so the guard
        // path is exercised without Chrome.
        spec.engine = "static".into();
        spec.mode = "static".into();
        spec.allow_private = true;
        spec.idle_timeout = None;
        spec.operation_timeout = Duration::from_secs(20);
        spec.read_timeout = Duration::from_secs(30);
        let server = Server::new(ServerOptions {
            session_spec: Some(spec),
            state_key_sources: Some(crate::common::isolated_key_sources()),
            ..Default::default()
        })
        .expect("guard daemon server");
        server.listen_and_serve().expect("guard daemon served");
    }

    /// Serves `body` over HTTP on `127.0.0.1` for `connections` requests.
    fn html_server(body: &str, connections: usize) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind html fixture");
        let address = listener.local_addr().expect("html fixture address");
        let body = body.to_owned();
        thread::spawn(move || {
            for _ in 0..connections {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut request = [0_u8; 4096];
                let _ = stream.read(&mut request);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        format!("http://{address}")
    }

    fn open(daemon: &GuardDaemon, url: &str) -> Response {
        daemon.request(Frame {
            cmd: "open".into(),
            args: Some(serde_json::json!({ "url": url })),
            ..Default::default()
        })
    }

    fn explain(daemon: &GuardDaemon, url: &str) -> serde_json::Value {
        let response = daemon.request(Frame {
            cmd: "policy.explain".into(),
            args: Some(serde_json::json!({ "command": "open", "url": url })),
            ..Default::default()
        });
        assert!(response.success, "policy.explain failed: {response:?}");
        response.data.expect("policy.explain data")
    }

    /// The `policy.explain` text, whose tail carries `decider:`, `guard:` and
    /// `reason:` for the command in question.
    fn explanation(explained: &serde_json::Value) -> String {
        explained["explanation"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    /// Waits for the out-of-band prompt the daemon raises for a confirm verdict.
    fn wait_for_prompt(daemon: &GuardDaemon) -> serde_json::Value {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            let status = daemon.request(Frame {
                cmd: "oob.status".into(),
                ..Default::default()
            });
            if status.success {
                let data = status.data.unwrap_or_default();
                if data["active"] == true {
                    return data["prompt"].clone();
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!(
            "the confirm verdict never reached the out-of-band flow:\n{}",
            daemon.log_text()
        );
    }

    #[test]
    fn allowed_guarded_open_succeeds_through_the_external_guard() {
        let endpoint = html_server(
            "<html><title>Guarded</title><main>guarded fixture</main></html>",
            1,
        );
        let daemon = GuardDaemon::start("fake_guard.sh");
        let response = open(&daemon, &endpoint);
        assert!(response.success, "guarded open failed: {response:?}");
        let data = response.data.expect("open data");
        assert!(
            data["content"]
                .as_str()
                .is_some_and(|content| content.contains("guarded fixture")),
            "guarded open returned no page: {data}"
        );

        // The verdict came from the fake executable, so the daemon must report
        // it as the decider -- the same detect() result `doctor`'s guard check
        // consumes.
        let explained = explain(&daemon, &endpoint);
        assert_eq!(explained["decider"], "guard");
        assert_eq!(explained["guard_active"], true);
        let text = explanation(&explained);
        assert!(text.contains("fake guard allows"), "guard reason: {text}");
        let guard = guard_fixture("fake_guard.sh");
        assert!(
            text.contains(&format!("{} decide", guard.display())),
            "explanation does not name the external guard: {text}"
        );
    }

    #[test]
    fn denied_guarded_open_returns_the_typed_peer_denied_error() {
        let daemon = GuardDaemon::start("fake_guard.sh");
        let response = open(&daemon, "https://deny.test/private");
        assert!(!response.success, "denied open succeeded: {response:?}");
        let error = response.error.expect("denied error");
        assert_eq!(error.code, codes::PEER_DENIED);
        assert_eq!(error.message, "policy decision deny denied open");
        assert_eq!(
            explain(&daemon, "https://deny.test/private")["decider"],
            "guard"
        );
    }

    #[test]
    #[allow(clippy::result_large_err)] // The client's typed error is returned inline.
    fn confirm_verdict_routes_the_request_into_the_out_of_band_flow() {
        let daemon = GuardDaemon::start("fake_guard.sh");
        let client = daemon.client();
        let request = thread::spawn(move || {
            client.request_without_autostart(Frame {
                cmd: "open".into(),
                args: Some(serde_json::json!({ "url": "https://confirm.test/approve" })),
                ..Default::default()
            })
        });

        let prompt = wait_for_prompt(&daemon);
        assert_eq!(prompt["kind"], "approval");
        assert_eq!(prompt["status"], "pending");
        assert!(
            prompt["title"]
                .as_str()
                .unwrap_or_default()
                .contains("Freigabe"),
            "prompt title: {prompt}"
        );
        assert!(
            prompt["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("confirm.test"),
            "prompt reason: {prompt}"
        );
        let id = prompt["id"].as_str().expect("prompt id").to_owned();
        let cancelled = daemon.request(Frame {
            cmd: "oob.cancel".into(),
            args: Some(serde_json::json!({ "id": id, "reason": "test" })),
            ..Default::default()
        });
        assert!(cancelled.success, "oob.cancel failed: {cancelled:?}");

        let response = request
            .join()
            .expect("confirm request thread")
            .expect("daemon answered the confirm request");
        assert!(
            !response.success,
            "cancelled confirm succeeded: {response:?}"
        );
        assert_eq!(
            response.error.expect("confirm error").code,
            codes::PEER_DENIED
        );
    }

    #[test]
    fn failing_guard_denies_and_policy_explain_reports_the_failure() {
        let daemon = GuardDaemon::start("fake_guard_exit.sh");
        let response = open(&daemon, "https://fail.test/");
        assert!(
            !response.success,
            "failing guard allowed open: {response:?}"
        );
        assert_eq!(
            response.error.expect("denied error").code,
            codes::PEER_DENIED
        );

        let explained = explain(&daemon, "https://fail.test/");
        assert_eq!(explained["decider"], "guard");
        let text = explanation(&explained);
        assert!(text.contains("guard failure"), "reason: {text}");
        assert!(
            text.contains("fake guard refused (exit 7)"),
            "reason: {text}"
        );
    }

    #[test]
    fn unparseable_guard_output_denies_with_the_documented_fallback() {
        let daemon = GuardDaemon::start("fake_guard_garbage.sh");
        let response = open(&daemon, "https://garbage.test/");
        assert!(
            !response.success,
            "garbage verdict allowed open: {response:?}"
        );
        assert_eq!(
            response.error.expect("denied error").code,
            codes::PEER_DENIED
        );

        let explained = explain(&daemon, "https://garbage.test/");
        let text = explanation(&explained);
        assert!(text.contains("unparseable verdict"), "reason: {text}");
    }

    #[test]
    fn slow_guard_is_killed_at_the_timeout_and_denies() {
        let daemon = GuardDaemon::start("fake_guard_slow.sh");
        let started = Instant::now();
        let response = open(&daemon, "https://slow.test/");
        let elapsed = started.elapsed();
        assert!(!response.success, "slow guard allowed open: {response:?}");
        assert_eq!(
            response.error.expect("denied error").code,
            codes::PEER_DENIED
        );

        let explained = explain(&daemon, "https://slow.test/");
        let text = explanation(&explained);
        assert!(text.contains("timed out"), "reason: {text}");
        // Lower bound only: the guard timeout (5 s) must have elapsed before the
        // verdict was rejected; the upper bound is the generous wait.
        assert!(
            elapsed >= Duration::from_secs(4),
            "the guard timeout did not elapse: {elapsed:?}"
        );

        // A killed guard must not take the session with it.
        assert!(
            daemon
                .request(Frame {
                    cmd: "daemon.status".into(),
                    ..Default::default()
                })
                .success,
            "the daemon stopped serving after a slow guard:\n{}",
            daemon.log_text()
        );
    }

    /// Regression for #1545: reaping a guard child installs a SIGCHLD handler,
    /// which interrupts `poll(2)` in the accept thread. 0.19.0 turned that
    /// `EINTR` into a fatal listener error, so a guarded session died on its
    /// first command. The daemon must keep serving a row of guarded commands.
    #[test]
    fn daemon_keeps_serving_a_row_of_guarded_commands() {
        let endpoint = html_server(
            "<html><title>Guarded</title><main>guarded fixture</main></html>",
            5,
        );
        let mut daemon = GuardDaemon::start("fake_guard.sh");
        for step in 0..4 {
            let response = open(&daemon, &endpoint);
            assert!(
                response.success,
                "guarded command {step} failed: {response:?}\n{}",
                daemon.log_text()
            );
            assert!(
                !daemon.has_exited(),
                "the daemon died after {step} guarded commands:\n{}",
                daemon.log_text()
            );
        }
        let denied = open(&daemon, "https://deny.test/");
        assert_eq!(
            denied.error.expect("denied error").code,
            codes::PEER_DENIED,
            "the guard verdict changed mid-session"
        );
        let after = open(&daemon, &endpoint);
        assert!(
            after.success,
            "the daemon stopped serving after a denied command: {after:?}\n{}",
            daemon.log_text()
        );
        assert!(
            daemon
                .request(Frame {
                    cmd: "daemon.status".into(),
                    ..Default::default()
                })
                .success,
            "the daemon stopped serving after guarded commands:\n{}",
            daemon.log_text()
        );
        assert!(!daemon.has_exited());
    }
}
