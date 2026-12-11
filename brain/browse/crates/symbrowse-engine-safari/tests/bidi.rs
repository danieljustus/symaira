#![cfg(target_os = "macos")]

use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use symbrowse_core::policy::SsrfGuard;
use symbrowse_core::safari_automation::{AutomationDriver, AutomationMode, DriverProbe};
use symbrowse_engine::capabilities::OPTIONAL_INTERFACE_NAMES;
use symbrowse_engine::{EvaluationResult, Page};
use symbrowse_engine_safari::{
    BIDI_ENGINE_KIND, BidiEngine, BidiError, BidiTransport, BoxFuture, DriverOptions,
    NavigationPolicy, ProcessAdapter, ProcessHandle, TransportConnector, parse_session_response,
    require_loopback, session_request,
};

#[derive(Clone, Default)]
struct FakeTransport {
    calls: Arc<Mutex<Vec<String>>>,
    close_count: Arc<Mutex<usize>>,
}
impl FakeTransport {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls lock").clone()
    }
}
impl BidiTransport for FakeTransport {
    fn command<'a>(&'a mut self, method: &'a str, _params: Value) -> BoxFuture<'a, Value> {
        self.calls
            .lock()
            .expect("calls lock")
            .push(method.to_owned());
        Box::pin(async move {
            match method {
                "browsingContext.navigate" => Ok(json!({"navigation": "nav-1"})),
                "script.evaluate" => Ok(json!({"result": {"type": "string", "value": "ok"}})),
                _ => Ok(json!({})),
            }
        })
    }
    fn close<'a>(&'a mut self) -> BoxFuture<'a, ()> {
        *self.close_count.lock().expect("close lock") += 1;
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn bidi_capabilities_partition_excludes_unsupported_interactions() {
    let fake = FakeTransport::default();
    let engine = BidiEngine::from_transport(Box::new(fake.clone()), "page-1");
    let caps = engine.capabilities();
    assert_eq!(caps.kind, BIDI_ENGINE_KIND);
    assert_eq!(caps.launch_mode, "launch");
    assert_eq!(
        caps.interfaces,
        [
            "CookieEngine",
            "InspectionEngine",
            "NavigationStateProvider"
        ]
    );
    assert!(
        caps.unsupported
            .iter()
            .any(|name| name == "InteractionEngine")
    );
    for name in OPTIONAL_INTERFACE_NAMES {
        assert_eq!(
            caps.interfaces
                .iter()
                .chain(&caps.unsupported)
                .filter(|item| *item == name)
                .count(),
            1,
            "{name} must occur in exactly one capability partition"
        );
    }
    assert!(
        fake.calls().is_empty(),
        "capabilities must not call the transport"
    );
}

#[test]
fn session_request_enables_both_bidi_capabilities() {
    let request = session_request();
    let always = &request["capabilities"]["alwaysMatch"];
    assert_eq!(always["browserName"], "safari");
    assert_eq!(always["webSocketUrl"], true);
    assert_eq!(always["safari:experimentalWebSocketUrl"], true);
}

#[test]
fn session_response_rejects_safari_boolean_socket() {
    let body = json!({"value": {"sessionId": "session-1", "capabilities": {"webSocketUrl": true}}});
    assert!(matches!(
        parse_session_response(200, &body),
        Err(BidiError::NoBidiSocket { .. })
    ));
    let good = json!({"value": {"sessionId": "session-1", "capabilities": {"webSocketUrl": "ws://127.0.0.1:1234/session"}}});
    let parsed = parse_session_response(200, &good).expect("valid session");
    assert_eq!(parsed.session_id, "session-1");
}

#[test]
fn loopback_boundary_rejects_foreign_socket() {
    assert!(require_loopback("ws://127.0.0.1:8091/session/x").is_ok());
    assert!(require_loopback("wss://[::1]:8091/session/x").is_ok());
    assert!(matches!(
        require_loopback("http://127.0.0.1:8091/session/x"),
        Err(BidiError::NonLoopback { .. })
    ));
    assert!(matches!(
        require_loopback("ws://user:password@127.0.0.1:8091/session/x"),
        Err(BidiError::NonLoopback { .. })
    ));
    assert!(matches!(
        require_loopback("ws://127.0.0.1/session/x"),
        Err(BidiError::NonLoopback { .. })
    ));
    assert!(matches!(
        require_loopback("not a websocket endpoint"),
        Err(BidiError::Driver { .. })
    ));
}

#[tokio::test]
async fn bidi_policy_denies_before_transport() {
    let fake = FakeTransport::default();
    let policy = NavigationPolicy::from_allowlist(&["allowed.example".to_owned()]);
    let mut engine =
        BidiEngine::from_transport(Box::new(fake.clone()), "page-1").with_navigation_policy(policy);
    let page = engine.new_page().expect("page");
    let error = engine
        .navigate(&page, "https://blocked.example/")
        .await
        .expect_err("blocked navigation");
    assert!(
        matches!(error, BidiError::InvalidTarget { reason, .. } if reason.contains("allowlist"))
    );
    assert!(fake.calls().is_empty(), "denied URL reached BidiTransport");

    let fake = FakeTransport::default();
    let ssrf = SsrfGuard::with_lookup(false, |_host| Ok(vec!["127.0.0.1".to_owned()]));
    let mut engine = BidiEngine::from_transport(Box::new(fake.clone()), "page-1")
        .with_navigation_policy(NavigationPolicy::new().with_ssrf_guard(ssrf));
    let page = engine.new_page().expect("page");
    let error = engine
        .navigate(&page, "https://public.example/")
        .await
        .expect_err("SSRF-denied navigation");
    assert!(matches!(error, BidiError::InvalidTarget { reason, .. } if reason.contains("SSRF")));
    assert!(fake.calls().is_empty(), "denied URL reached BidiTransport");
}

#[tokio::test]
async fn bidi_navigation_evaluation_and_cleanup_use_injected_transport() {
    let fake = FakeTransport::default();
    let close_count = fake.close_count.clone();
    let mut engine = BidiEngine::from_transport(Box::new(fake.clone()), "page-1");
    let page = engine.new_page().expect("page");
    let navigation = engine
        .navigate(&page, "https://example.test/")
        .await
        .expect("navigate");
    assert_eq!(navigation.loader_id, "nav-1");
    assert!(navigation.url.is_empty());
    let result: EvaluationResult = engine
        .evaluate(&page, "document.title")
        .await
        .expect("evaluate");
    assert_eq!(result.value_type, "string");
    assert_eq!(result.value, Some(json!("ok")));
    assert_eq!(engine.capabilities().kind, BIDI_ENGINE_KIND);
    assert!(
        engine
            .capabilities()
            .interfaces
            .iter()
            .any(|name| name == "CookieEngine")
    );
    assert!(
        engine
            .capabilities()
            .unsupported
            .iter()
            .any(|name| name == "FrameManager" || name == "TabManager" || name == "NetworkEvents")
    );
    assert!(engine.screenshot().is_err());
    engine.close().await.expect("close");
    engine.close().await.expect("idempotent close");
    assert_eq!(*close_count.lock().expect("close lock"), 1);
    assert_eq!(
        fake.calls(),
        vec!["browsingContext.navigate", "script.evaluate"]
    );
}

#[tokio::test]
async fn failed_driver_startup_reaps_the_process_handle() {
    #[derive(Clone, Default)]
    struct Probe {
        kills: Arc<Mutex<usize>>,
        waits: Arc<Mutex<usize>>,
    }
    struct ExitedProcess {
        probe: Probe,
    }
    impl ProcessHandle for ExitedProcess {
        fn try_wait(&mut self) -> Result<Option<i32>, BidiError> {
            Ok(Some(7))
        }
        fn kill(&mut self) -> Result<(), BidiError> {
            *self.probe.kills.lock().expect("kill lock") += 1;
            Ok(())
        }
        fn wait(&mut self) -> Result<Option<i32>, BidiError> {
            *self.probe.waits.lock().expect("wait lock") += 1;
            Ok(Some(7))
        }
    }
    struct ExitedAdapter {
        probe: Probe,
    }
    impl ProcessAdapter for ExitedAdapter {
        fn spawn(
            &self,
            _program: &Path,
            _args: &[String],
        ) -> Result<Box<dyn ProcessHandle>, BidiError> {
            Ok(Box::new(ExitedProcess {
                probe: self.probe.clone(),
            }))
        }
    }
    struct NeverConnector;
    impl TransportConnector for NeverConnector {
        fn connect<'a>(
            &'a self,
            _endpoint: &'a str,
            _timeout: std::time::Duration,
        ) -> BoxFuture<'a, Box<dyn BidiTransport>> {
            Box::pin(async {
                Err(BidiError::Driver {
                    operation: "unused connector".to_owned(),
                    message: String::new(),
                })
            })
        }
    }

    let probe = Probe::default();
    let adapter = ExitedAdapter {
        probe: probe.clone(),
    };
    let error =
        BidiEngine::launch_with_adapters(DriverOptions::default(), &adapter, &NeverConnector)
            .await
            .err()
            .expect("exited driver");
    assert!(
        matches!(error, BidiError::Driver { operation, .. } if operation == "wait for readiness")
    );
    assert_eq!(*probe.kills.lock().expect("kill lock"), 1);
    assert_eq!(*probe.waits.lock().expect("wait lock"), 1);
}

#[tokio::test]
async fn bidi_commands_are_bounded_by_request_timeout() {
    struct HangingTransport;
    impl BidiTransport for HangingTransport {
        fn command<'a>(&'a mut self, _method: &'a str, _params: Value) -> BoxFuture<'a, Value> {
            Box::pin(async {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                Ok(Value::Null)
            })
        }
        fn close<'a>(&'a mut self) -> BoxFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    let mut engine = BidiEngine::from_transport_with_timeout(
        Box::new(HangingTransport),
        "page-1",
        std::time::Duration::from_millis(30),
    );
    let page = engine.new_page().expect("page");
    let started = std::time::Instant::now();
    let error = engine
        .evaluate(&page, "document.title")
        .await
        .expect_err("hanging command");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    assert!(
        matches!(error, BidiError::Timeout { operation, .. } if operation.contains("script.evaluate"))
    );
}

#[tokio::test]
async fn bidi_protocol_errors_remain_typed() {
    struct ErrorTransport;
    impl BidiTransport for ErrorTransport {
        fn command<'a>(&'a mut self, method: &'a str, _params: Value) -> BoxFuture<'a, Value> {
            Box::pin(async move {
                Err(BidiError::Protocol {
                    method: method.to_owned(),
                    code: "unknown command".to_owned(),
                    message: "input domain was not found".to_owned(),
                })
            })
        }
        fn close<'a>(&'a mut self) -> BoxFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }
    }
    let mut engine = BidiEngine::from_transport(Box::new(ErrorTransport), "page-1");
    let error = engine
        .evaluate(
            &Page {
                id: "page-1".to_owned(),
                session_id: String::new(),
            },
            "1",
        )
        .await
        .expect_err("protocol error");
    assert!(matches!(error, BidiError::Protocol { code, .. } if code == "unknown command"));
}

#[tokio::test]
async fn real_safari_bidi_launch_is_opt_in_or_reports_typed_blocked_gate() {
    let native =
        std::env::var_os("SYMBROWSE_NATIVE_TARGETS").as_deref() == Some(std::ffi::OsStr::new("1"));
    let options = if native {
        DriverOptions::default()
    } else {
        DriverOptions {
            // A non-directory parent guarantees a missing driver without
            // probing Safari or its Remote Automation permissions.
            driver_path: Path::new("/dev/null/safaridriver").to_path_buf(),
            ready_timeout: std::time::Duration::from_millis(100),
            session_timeout: std::time::Duration::from_millis(100),
            request_timeout: std::time::Duration::from_millis(100),
            ..DriverOptions::default()
        }
    };
    let result = BidiEngine::launch(options).await;
    if native {
        let mut engine = result.expect("launch isolated safaridriver BiDi session");
        let page = engine.new_page().expect("initial Safari automation page");
        let title = engine
            .evaluate(&page, "document.title")
            .await
            .expect("evaluate document.title in Safari")
            .value
            .expect("Safari returned a title value");
        assert_eq!(title, "");
        engine.close().await.expect("close isolated Safari session");
    } else {
        assert!(
            matches!(result, Err(BidiError::Prerequisite { .. })),
            "native gate must be typed, not skipped"
        );
    }
}

// ---------------------------------------------------------------------------
// history: #1564 report the committed document, not the page the step left

/// Answers the two commands a history step issues: the navigation-state read
/// (`JSON.stringify({url, time_origin, ready_state})`) and the step itself.
/// Successive state reads walk `states`; the last one repeats, so a settled
/// document stays settled like a real one.
#[derive(Clone)]
struct HistoryTransport {
    calls: Arc<Mutex<Vec<String>>>,
    states: Vec<Value>,
    reads: Arc<Mutex<usize>>,
}

impl HistoryTransport {
    fn new(states: Vec<Value>) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            states,
            reads: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls lock").clone()
    }
}

impl BidiTransport for HistoryTransport {
    fn command<'a>(&'a mut self, method: &'a str, params: Value) -> BoxFuture<'a, Value> {
        let expression = params
            .get("expression")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.calls
            .lock()
            .expect("calls lock")
            .push(format!("{method} {expression}"));
        let states = self.states.clone();
        let reads = self.reads.clone();
        Box::pin(async move {
            if method != "script.evaluate" {
                return Ok(json!({}));
            }
            if expression.starts_with("JSON.stringify") {
                let index = {
                    let mut next = reads.lock().expect("reads lock");
                    let index = (*next).min(states.len().saturating_sub(1));
                    *next += 1;
                    index
                };
                return Ok(json!({
                    "type": "string",
                    "result": {"type": "string", "value": states[index].to_string()},
                }));
            }
            Ok(json!({"type": "undefined", "result": {"type": "undefined"}}))
        })
    }

    fn close<'a>(&'a mut self) -> BoxFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

fn document_state(url: &str, time_origin: f64) -> Value {
    json!({"url": url, "time_origin": time_origin, "ready_state": "complete"})
}

#[tokio::test]
async fn bidi_history_steps_report_the_committed_url_in_both_directions() {
    let transport = HistoryTransport::new(vec![
        document_state("https://example.test/second", 1.0),
        document_state("https://example.test/", 2.0),
        document_state("https://example.test/", 2.0),
        document_state("https://example.test/second", 3.0),
    ]);
    let mut engine = BidiEngine::from_transport(Box::new(transport.clone()), "page-1");
    let page = engine.new_page().expect("page");

    let back = engine
        .navigation(&page, "back", Duration::from_secs(1))
        .await
        .expect("back");
    assert_eq!(
        back.url, "https://example.test/",
        "back reported the page it left"
    );

    let forward = engine
        .navigation(&page, "forward", Duration::from_secs(1))
        .await
        .expect("forward");
    assert_eq!(
        forward.url, "https://example.test/second",
        "forward reported the page it left"
    );

    let calls = transport.calls();
    assert!(
        calls.iter().any(|call| call.contains("history.back()")),
        "back never reached the BiDi driver: {calls:?}"
    );
    assert!(
        calls.iter().any(|call| call.contains("history.forward()")),
        "forward never reached the BiDi driver: {calls:?}"
    );
}

#[tokio::test]
async fn bidi_history_no_op_settles_after_the_quiet_window() {
    let transport = HistoryTransport::new(vec![document_state("https://example.test/only", 1.0)]);
    let mut engine = BidiEngine::from_transport(Box::new(transport), "page-1");
    let page = engine.new_page().expect("page");

    let started = std::time::Instant::now();
    let back = engine
        .navigation(&page, "back", Duration::from_millis(60))
        .await
        .expect("no-op back");
    let elapsed = started.elapsed();
    assert_eq!(back.url, "https://example.test/only");
    assert!(
        elapsed >= Duration::from_millis(60),
        "no-op step returned before its quiet window: {elapsed:?}"
    );
}

// ---------------------------------------------------------------------------
// driver ownership: fail fast on a taken automation slot, never leak a driver

struct FakeProbe {
    calls: AtomicUsize,
    /// Number of leading calls that report a free slot.
    free_calls: usize,
    driver: AutomationDriver,
}

impl FakeProbe {
    fn busy(driver: AutomationDriver) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            free_calls: 0,
            driver,
        }
    }

    fn free_then_busy(free_calls: usize, driver: AutomationDriver) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            free_calls,
            driver,
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl DriverProbe for FakeProbe {
    fn running(&self) -> Result<Vec<AutomationDriver>, String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call < self.free_calls {
            Ok(Vec::new())
        } else {
            Ok(vec![self.driver.clone()])
        }
    }
}

#[derive(Clone, Default)]
struct GermaneProbe {
    spawns: Arc<Mutex<usize>>,
    kills: Arc<Mutex<usize>>,
    waits: Arc<Mutex<usize>>,
}

struct GermaneProcess {
    probe: GermaneProbe,
}

impl ProcessHandle for GermaneProcess {
    fn pid(&self) -> Option<i32> {
        Some(4242)
    }

    fn try_wait(&mut self) -> Result<Option<i32>, BidiError> {
        Ok(None)
    }

    fn kill(&mut self) -> Result<(), BidiError> {
        *self.probe.kills.lock().expect("kill lock") += 1;
        Ok(())
    }

    fn wait(&mut self) -> Result<Option<i32>, BidiError> {
        *self.probe.waits.lock().expect("wait lock") += 1;
        Ok(Some(0))
    }
}

impl ProcessAdapter for GermaneProbe {
    fn spawn(
        &self,
        _program: &Path,
        _args: &[String],
    ) -> Result<Box<dyn ProcessHandle>, BidiError> {
        *self.spawns.lock().expect("spawn lock") += 1;
        Ok(Box::new(GermaneProcess {
            probe: self.clone(),
        }))
    }
}

fn temporary_driver_path() -> std::path::PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let nonce = NEXT.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!(
        "symbrowse-fake-safaridriver-{}-{nonce}",
        std::process::id()
    ));
    std::fs::write(&path, b"#!/bin/sh\nexit 0\n").expect("fake driver");
    path
}

struct NeverConnector;

impl TransportConnector for NeverConnector {
    fn connect<'a>(
        &'a self,
        _endpoint: &'a str,
        _timeout: Duration,
    ) -> BoxFuture<'a, Box<dyn BidiTransport>> {
        Box::pin(async {
            Err(BidiError::Driver {
                operation: "unused connector".to_owned(),
                message: String::new(),
            })
        })
    }
}

#[tokio::test]
async fn a_running_driver_fails_fast_without_spawning_another() {
    let options = DriverOptions {
        driver_path: temporary_driver_path(),
        ..DriverOptions::default()
    };
    let process = GermaneProbe::default();
    let probe = FakeProbe::busy(AutomationDriver {
        pid: 64960,
        mode: AutomationMode::Mcp,
        command: "/usr/bin/safaridriver --mcp".to_owned(),
    });

    let started = std::time::Instant::now();
    let driver_path = options.driver_path.clone();
    let error =
        match BidiEngine::launch_with_probe(options, &process, &NeverConnector, &probe).await {
            Ok(_) => panic!("busy automation slot must not launch"),
            Err(error) => error,
        };
    assert!(
        matches!(error, BidiError::AutomationBusy { ref driver } if driver.contains("pid 64960") && driver.contains("--mcp")),
        "unexpected error: {error:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(*process.spawns.lock().expect("spawn lock"), 0);
    assert_eq!(probe.calls(), 1);

    let _ = std::fs::remove_file(driver_path);
}

#[tokio::test]
async fn a_cancelled_launch_kills_and_reaps_the_driver_it_spawned() {
    let options = DriverOptions {
        driver_path: temporary_driver_path(),
        ready_timeout: Duration::from_secs(5),
        session_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_millis(50),
        ..DriverOptions::default()
    };
    let process = GermaneProbe::default();
    let cancelled = tokio::time::timeout(
        Duration::from_millis(80),
        BidiEngine::launch_with_adapters(options.clone(), &process, &NeverConnector),
    )
    .await;
    assert!(cancelled.is_err(), "launch must still be waiting");
    assert_eq!(*process.spawns.lock().expect("spawn lock"), 1);
    assert_eq!(
        *process.kills.lock().expect("kill lock"),
        1,
        "a dropped launch future must kill its driver"
    );
    assert_eq!(
        *process.waits.lock().expect("wait lock"),
        1,
        "the killed driver must be reaped"
    );

    let _ = std::fs::remove_file(options.driver_path);
}

/// Serves `/status` so launch proceeds, then holds `POST /session` open until
/// the caller's session timeout fires. The port comes from the driver args,
/// exactly like a real safaridriver.
struct HangingDriverServer;

impl HangingDriverServer {
    fn start(port: u16) {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind fake driver");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 4096];
                let read = stream.read(&mut buffer).unwrap_or(0);
                let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                let response: &[u8] = if request.starts_with("GET /status") {
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}"
                } else if request.starts_with("POST /session") {
                    std::thread::sleep(Duration::from_secs(2));
                    b"HTTP/1.1 500 Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                } else {
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                };
                let _ = stream.write_all(response);
            }
        });
    }
}

struct ServerProcess;

impl ProcessHandle for ServerProcess {
    fn pid(&self) -> Option<i32> {
        Some(4242)
    }

    fn try_wait(&mut self) -> Result<Option<i32>, BidiError> {
        Ok(None)
    }

    fn kill(&mut self) -> Result<(), BidiError> {
        Ok(())
    }

    fn wait(&mut self) -> Result<Option<i32>, BidiError> {
        Ok(Some(0))
    }
}

struct ServerAdapter;

impl ProcessAdapter for ServerAdapter {
    fn spawn(&self, _program: &Path, args: &[String]) -> Result<Box<dyn ProcessHandle>, BidiError> {
        let port: u16 = args
            .iter()
            .position(|arg| arg == "-p")
            .and_then(|index| args.get(index + 1))
            .and_then(|port| port.parse().ok())
            .expect("driver args carry -p <port>");
        HangingDriverServer::start(port);
        Ok(Box::new(ServerProcess))
    }
}

#[tokio::test]
async fn a_session_timeout_reports_the_foreign_driver_that_holds_the_slot() {
    let options = DriverOptions {
        driver_path: temporary_driver_path(),
        ready_timeout: Duration::from_secs(2),
        session_timeout: Duration::from_millis(150),
        request_timeout: Duration::from_millis(100),
        ..DriverOptions::default()
    };
    // Two free preflight reads; the probe then sees the competing driver that
    // appeared while our own driver was waiting for the session.
    let probe = FakeProbe::free_then_busy(
        2,
        AutomationDriver {
            pid: 111,
            mode: AutomationMode::Bidi,
            command: "/usr/bin/safaridriver --bidi 8081".to_owned(),
        },
    );
    let error = match BidiEngine::launch_with_probe(
        options.clone(),
        &ServerAdapter,
        &NeverConnector,
        &probe,
    )
    .await
    {
        Ok(_) => panic!("session timeout must not launch"),
        Err(error) => error,
    };
    assert!(
        matches!(error, BidiError::AutomationBusy { ref driver } if driver.contains("pid 111")),
        "unexpected error: {error:?}"
    );

    let _ = std::fs::remove_file(options.driver_path);
}
