#![deny(unsafe_code)]
//! A confirm-gated command nobody answers must fail with a typed error that
//! names the pending out-of-band approval (#1567), not with a generic
//! `operation_timeout`.
//!
//! Every test starts a real daemon in a child process with a throwaway
//! HOME/XDG root and a throwaway `policy.toml`, and the daemon runs the
//! `static` engine: the gated command is a real loopback HTTP fetch, so no
//! browser and no personal state are involved. The child process is needed
//! because the approval deadline is read once, from the environment, when the
//! daemon builds its gate.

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
    const DAEMON_FIXTURE: &str = "approval_daemon_fixture";
    const FIXTURE_ROOT_ENV: &str = "SYMBROWSE_TEST_APPROVAL_DAEMON_ROOT";
    const OPERATION_MS_ENV: &str = "SYMBROWSE_TEST_APPROVAL_OPERATION_MS";
    const SESSION: &str = "approval";
    /// Generous bound for any event these tests wait on. Never a deadline the
    /// behaviour under test has to beat.
    const WAIT: Duration = Duration::from_secs(30);

    const CONFIRM_NAVIGATE: &str =
        "[[rules]]\nclass = \"navigate\"\ndomain = \"127.0.0.1\"\ndecision = \"confirm\"\n";
    const DENY_NAVIGATE: &str =
        "[[rules]]\nclass = \"navigate\"\ndomain = \"127.0.0.1\"\ndecision = \"deny\"\n";

    /// A real daemon process with a throwaway policy profile. Dropping it stops
    /// the daemon and removes its sandbox.
    struct ApprovalDaemon {
        root: PathBuf,
        socket: PathBuf,
        log: PathBuf,
        child: Child,
    }

    impl ApprovalDaemon {
        fn start(operation: Duration, approval_seconds: u64, policy: &str) -> Self {
            let root = crate::common::short_socket_root("sb-approval");
            fs::create_dir_all(root.join("state")).expect("approval daemon state dir");
            fs::write(root.join("state/policy.toml"), policy).expect("write policy profile");
            let log = root.join("daemon.log");
            let stdout = fs::File::create(&log).expect("approval daemon log");
            let stderr = stdout.try_clone().expect("approval daemon log");
            let child = Command::new(std::env::current_exe().expect("test binary"))
                .args([
                    DAEMON_FIXTURE,
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(FIXTURE_ROOT_ENV, &root)
                .env(OPERATION_MS_ENV, operation.as_millis().to_string())
                .env("HOME", root.join("home"))
                .env("XDG_CONFIG_HOME", root.join("xdg-config"))
                .env("XDG_STATE_HOME", root.join("xdg-state"))
                .env("SYMBROWSE_SYMGUARD", "off")
                .env("SYMBROWSE_OOB_NOTIFY", "off")
                .env("SYMBROWSE_APPROVAL_TIMEOUT", approval_seconds.to_string())
                .env_remove("SYMBROWSE_MCP")
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .spawn()
                .expect("spawn approval daemon");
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
                .expect("approval daemon status")
                .is_some()
        }

        fn wait_until_ready(&mut self) {
            let deadline = Instant::now() + WAIT;
            let client = self.client();
            while Instant::now() < deadline {
                assert!(
                    !self.has_exited(),
                    "approval daemon exited before it served:\n{}",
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
            panic!("approval daemon did not become ready:\n{}", self.log_text());
        }
    }

    impl Drop for ApprovalDaemon {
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
    #[ignore = "daemon process spawned by the approval-gate tests with a throwaway policy profile"]
    fn approval_daemon_fixture() {
        let root = PathBuf::from(std::env::var_os(FIXTURE_ROOT_ENV).expect("fixture root"));
        let operation_ms = std::env::var(OPERATION_MS_ENV)
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(5_000);
        let mut spec = SessionSpec::for_session(SESSION);
        spec.state_dir = root.join("state");
        spec.cache_dir = root.join("cache");
        spec.daemon_log = root.join("daemon.log");
        spec.socket_path = root.join("default.sock");
        // Static engine: the gated command is a real HTTP fetch, so the gate
        // path is exercised without Chrome.
        spec.engine = "static".into();
        spec.mode = "static".into();
        spec.allow_private = true;
        spec.idle_timeout = None;
        spec.operation_timeout = Duration::from_millis(operation_ms);
        spec.read_timeout = Duration::from_secs(30);
        let server = Server::new(ServerOptions {
            session_spec: Some(spec),
            state_key_sources: Some(crate::common::isolated_key_sources()),
            ..Default::default()
        })
        .expect("approval daemon server");
        server.listen_and_serve().expect("approval daemon served");
    }

    /// Serves one HTML response on `127.0.0.1` and returns its base URL.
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

    fn open_frame(url: &str) -> Frame {
        Frame {
            cmd: "open".into(),
            args: Some(serde_json::json!({ "url": url })),
            ..Default::default()
        }
    }

    /// Waits for the out-of-band prompt the daemon raises for a confirm verdict.
    fn wait_for_prompt(daemon: &ApprovalDaemon) -> serde_json::Value {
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

    fn prompt_id(prompt: &serde_json::Value) -> String {
        prompt["id"].as_str().expect("prompt id").to_owned()
    }

    /// Runs one client request on its own thread. The boxed error keeps
    /// `ClientError` out of clippy's `result_large_err` diagnostics.
    fn request_in_thread(
        client: Client,
        frame: Frame,
    ) -> thread::JoinHandle<Result<Response, Box<symbrowse_daemon::ClientError>>> {
        thread::spawn(move || client.request_without_autostart(frame).map_err(Box::new))
    }

    #[test]
    fn unanswered_approval_returns_approval_timeout_naming_it() {
        let endpoint = html_server("<html><title>Never approved</title></html>", 1);
        // The approval window is shorter than the operation deadline: the gate
        // itself must produce the typed error.
        let daemon = ApprovalDaemon::start(Duration::from_secs(20), 1, CONFIRM_NAVIGATE);
        let request_client = daemon.client();
        let url = format!("{endpoint}/pending");
        let request = request_in_thread(request_client, open_frame(&url));

        let prompt = wait_for_prompt(&daemon);
        let id = prompt_id(&prompt);
        assert_eq!(prompt["kind"], "approval");
        assert_eq!(
            prompt["reason"],
            format!("open (navigate) requires approval for {endpoint}/pending"),
            "the OOB status line must be English and name the target"
        );
        assert!(
            !prompt["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("gegen"),
            "the OOB status line still mixes in German: {prompt}"
        );

        let response = request
            .join()
            .expect("approval request thread")
            .expect("daemon answered the pending approval");
        assert!(
            !response.success,
            "an unanswered approval succeeded: {response:?}"
        );
        let error = response.error.expect("approval error");
        assert_eq!(error.code, codes::APPROVAL_TIMEOUT);
        assert!(
            error.message.contains(&id),
            "the error does not name the approval {id}: {}",
            error.message
        );
        assert!(
            error.message.contains("symbrowse oob status"),
            "the error does not say how to inspect the approval: {}",
            error.message
        );
        assert!(
            error.message.contains("policy.toml"),
            "the error does not name the allow-rule location: {}",
            error.message
        );
        assert_eq!(error.retryable, Some(false));
        assert_eq!(error.requires_user_confirmation, Some(true));
        let details = error.details.expect("approval details");
        assert_eq!(details["approval_id"], id);
        assert_eq!(details["command"], "open");
        assert_eq!(details["class"], "navigate");

        let after = daemon.request(Frame {
            cmd: "oob.status".into(),
            ..Default::default()
        });
        assert_eq!(
            after.data.unwrap_or_default()["active"],
            false,
            "the expired approval still shows as pending"
        );
    }

    #[test]
    fn operation_deadline_while_pending_returns_approval_timeout() {
        let endpoint = html_server("<html><title>Deadline</title></html>", 1);
        // The operation deadline is shorter than the approval window: the
        // transport must answer with the registered approval, not the generic
        // operation timeout.
        let daemon = ApprovalDaemon::start(Duration::from_secs(1), 30, CONFIRM_NAVIGATE);
        let request_client = daemon.client();
        let url = format!("{endpoint}/deadline");
        let request = request_in_thread(request_client, open_frame(&url));

        let prompt = wait_for_prompt(&daemon);
        let id = prompt_id(&prompt);
        let response = request
            .join()
            .expect("deadline request thread")
            .expect("daemon answered the pending approval");
        assert!(
            !response.success,
            "a deadline approval succeeded: {response:?}"
        );
        let error = response.error.expect("deadline error");
        assert_eq!(
            error.code,
            codes::APPROVAL_TIMEOUT,
            "the operation deadline hid the approval: {error:?}"
        );
        assert!(
            error.message.contains(&id),
            "the deadline error does not name {id}: {}",
            error.message
        );
    }

    #[test]
    fn approved_confirm_runs_the_command() {
        let endpoint = html_server(
            "<html><title>Approved</title><main>approved fixture</main></html>",
            1,
        );
        let daemon = ApprovalDaemon::start(Duration::from_secs(20), 30, CONFIRM_NAVIGATE);
        let request_client = daemon.client();
        let url = format!("{endpoint}/approved");
        let request = request_in_thread(request_client, open_frame(&url));

        let prompt = wait_for_prompt(&daemon);
        let completed = daemon.request(Frame {
            cmd: "oob.complete".into(),
            args: Some(serde_json::json!({ "id": prompt_id(&prompt) })),
            ..Default::default()
        });
        assert!(completed.success, "oob.complete failed: {completed:?}");
        assert_eq!(completed.data.unwrap_or_default()["status"], "completed");

        let response = request
            .join()
            .expect("approved request thread")
            .expect("daemon answered the approved request");
        assert!(response.success, "approved command failed: {response:?}");
        let data = response.data.expect("approved data");
        assert!(
            data["content"]
                .as_str()
                .is_some_and(|content| content.contains("approved fixture")),
            "the approved command returned no page: {data}"
        );
    }

    #[test]
    fn cancelled_confirm_keeps_the_typed_denial() {
        let endpoint = html_server("<html><title>Cancelled</title></html>", 1);
        let daemon = ApprovalDaemon::start(Duration::from_secs(20), 30, CONFIRM_NAVIGATE);
        let request_client = daemon.client();
        let url = format!("{endpoint}/cancelled");
        let request = request_in_thread(request_client, open_frame(&url));

        let prompt = wait_for_prompt(&daemon);
        let cancelled = daemon.request(Frame {
            cmd: "oob.cancel".into(),
            args: Some(serde_json::json!({ "id": prompt_id(&prompt), "reason": "test" })),
            ..Default::default()
        });
        assert!(cancelled.success, "oob.cancel failed: {cancelled:?}");

        let response = request
            .join()
            .expect("cancelled request thread")
            .expect("daemon answered the cancelled request");
        assert!(
            !response.success,
            "a cancelled approval succeeded: {response:?}"
        );
        assert_eq!(
            response.error.expect("denial error").code,
            codes::PEER_DENIED,
            "a human denial must keep the existing typed denial"
        );
    }

    #[test]
    fn policy_deny_returns_peer_denied_without_a_prompt() {
        let endpoint = html_server("<html><title>Denied</title></html>", 1);
        let daemon = ApprovalDaemon::start(Duration::from_secs(5), 5, DENY_NAVIGATE);
        let response = daemon.request(open_frame(&format!("{endpoint}/denied")));
        assert!(
            !response.success,
            "a denied command succeeded: {response:?}"
        );
        assert_eq!(
            response.error.expect("denied error").code,
            codes::PEER_DENIED
        );
        let status = daemon.request(Frame {
            cmd: "oob.status".into(),
            ..Default::default()
        });
        assert_eq!(
            status.data.unwrap_or_default()["active"],
            false,
            "a policy deny must not raise an approval prompt"
        );
    }

    #[test]
    fn eval_stays_confirm_in_tty_mode() {
        let daemon = ApprovalDaemon::start(Duration::from_secs(5), 5, CONFIRM_NAVIGATE);
        let response = daemon.request(Frame {
            cmd: "policy.explain".into(),
            args: Some(serde_json::json!({ "command": "eval", "url": "https://example.test/" })),
            ..Default::default()
        });
        assert!(response.success, "policy.explain failed: {response:?}");
        let data = response.data.expect("explain data");
        let explanation = data["explanation"].as_str().unwrap_or_default();
        assert!(
            explanation.contains("decision: confirm"),
            "eval must stay confirm by default: {explanation}"
        );
        assert!(
            explanation.contains("mode:     tty"),
            "the default mode changed: {explanation}"
        );
    }
}
