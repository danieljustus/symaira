//! Safety boundaries of the MCP tools registered in #1552.
//!
//! Each test drives the production MCP server with a fake daemon on a Unix
//! socket, so the assertions are about what an agent actually receives: cookie
//! values never cross the MCP boundary, network payloads are filtered and
//! bounded, and the mode arguments (`console`/`errors`/`dialog`) reach the
//! right daemon command.

#![cfg(unix)]

use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Write},
    os::unix::net::UnixListener,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use symbrowse_mcp::{ServeOptions, serve_stdio};

const SESSION: &str = "default";

struct FakeDaemon {
    stop: Arc<AtomicBool>,
    frames: Arc<Mutex<Vec<Value>>>,
    responses: Arc<Mutex<Value>>,
    dir: PathBuf,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeDaemon {
    fn start(responses: Value) -> Self {
        // Short path: AF_UNIX sockets are limited to ~104 bytes on macOS and a
        // build-directory TMPDIR exceeds that.
        let base = std::env::temp_dir();
        let base = if base.as_os_str().len() > 40 {
            PathBuf::from("/tmp")
        } else {
            base
        };
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = base.join(format!(
            "mcp-shape-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("socket dir");
        let listener = UnixListener::bind(dir.join("d.sock")).expect("bind fake daemon");
        listener.set_nonblocking(true).expect("nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(Vec::new()));
        let responses = Arc::new(Mutex::new(responses));
        let (stop_flag, frame_log, table) = (stop.clone(), frames.clone(), responses.clone());
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).ok();
                        stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() {
                            continue;
                        }
                        let frame: Value = serde_json::from_str(&line)
                            .unwrap_or_else(|_| json!({"cmd": null, "raw": line}));
                        let table = table.lock().expect("responses");
                        let response = frame
                            .get("cmd")
                            .and_then(Value::as_str)
                            .and_then(|cmd| table.get(cmd))
                            .or_else(|| table.get("*"))
                            .cloned()
                            .unwrap_or_else(|| json!({"success": true}));
                        drop(table);
                        frame_log.lock().expect("frames").push(frame);
                        let _ = writeln!(stream, "{response}");
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(3));
                    }
                    Err(_) => return,
                }
            }
        });
        Self {
            stop,
            frames,
            responses,
            dir,
            handle: Some(handle),
        }
    }

    fn endpoint(&self) -> PathBuf {
        self.dir.join("d.sock")
    }

    /// Replace the response table after the socket exists, so a test can name
    /// a file inside the daemon's directory.
    fn set_responses(&self, responses: Value) {
        *self.responses.lock().expect("responses") = responses;
    }

    fn sent(&self) -> Vec<Value> {
        self.frames.lock().expect("frames").clone()
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn daemon_status() -> Value {
    json!({
        "success": true,
        "data": {
            "session": SESSION,
            "engine": "chrome",
            "policy": { "allow_private": false },
        },
    })
}

/// Runs one `tools/call` through the production server against `daemon`.
fn serve(daemon: &FakeDaemon, tool: &str, arguments: Value) -> Value {
    let input = format!(
        "{}\n{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "capabilities": {},
                "clientInfo": {"name": "shaping-test", "version": "1"},
                "protocolVersion": "2025-06-18",
            },
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        }),
    );
    let mut out = Vec::new();
    serve_stdio(
        Cursor::new(input.into_bytes()),
        &mut out,
        ServeOptions {
            version: "v0.0.0".to_owned(),
            session: SESSION.to_owned(),
            profiles: "all".to_owned(),
            executable: String::new(),
            allow_private: false,
            engine: None,
            daemon_log_path: None,
            endpoint: Some(daemon.endpoint().to_string_lossy().into_owned()),
        },
    )
    .expect("serve MCP call");
    let text = String::from_utf8(out).expect("UTF-8 stdout");
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| value["id"] == 2)
        .unwrap_or_else(|| panic!("no tools/call response for {tool}: {text}"))
}

fn call(tool: &str, arguments: Value, responses: Value) -> (Value, Vec<Value>) {
    let daemon = FakeDaemon::start(responses);
    let response = serve(&daemon, tool, arguments);
    (response, daemon.sent())
}

/// The payload an agent sees: the JSON carried in `content[0].text`.
fn payload(response: &Value) -> Value {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool text: {response}"));
    serde_json::from_str(text)
        .unwrap_or_else(|error| panic!("tool text is not JSON ({error}): {text}"))
}

fn frame<'a>(sent: &'a [Value], cmd: &str) -> &'a Value {
    sent.iter()
        .find(|frame| frame["cmd"] == cmd)
        .unwrap_or_else(|| panic!("no {cmd} frame in {sent:?}"))
}

#[test]
fn cookies_list_never_carries_a_value() {
    let responses = json!({
        "daemon.status": daemon_status(),
        "cookies.list": {
            "success": true,
            "data": {
                "cookies": [{
                    "name": "sid",
                    "value": "TOPSECRET",
                    "domain": ".example.com",
                    "path": "/",
                    "expires": 1_800_000_000.0,
                    "size": 9,
                    "http_only": true,
                    "secure": true,
                    "session": false,
                    "same_site": "Lax",
                }],
            },
        },
    });
    let (response, sent) = call("cookies_list", json!({}), responses);
    assert!(
        !response.to_string().contains("TOPSECRET"),
        "cookie value leaked into the MCP result"
    );
    let data = payload(&response);
    assert_eq!(data["cookies"][0]["name"], "sid");
    assert_eq!(data["cookies"][0]["http_only"], true);
    assert_eq!(data["count"], 1);
    assert!(data["cookies"][0].get("value").is_none());
    frame(&sent, "cookies.list");
}

#[test]
fn network_requests_filter_and_bound_without_daemon_arguments() {
    let entry = |id: &str, url: &str, status: i64| {
        json!({
            "id": id,
            "url": url,
            "method": "GET",
            "type": "xhr",
            "status": status,
            "started_at": "2026-12-11T10:00:00Z",
            "finished": true,
        })
    };
    let responses = json!({
        "daemon.status": daemon_status(),
        "network.requests": {
            "success": true,
            "data": {
                "requests": [
                    entry("1", "https://app.example.com/api/users", 200),
                    entry("2", "https://app.example.com/api/orders", 500),
                    entry("3", "https://app.example.com/static/app.js", 200),
                    entry("4", "https://app.example.com/API/ping", 200),
                ],
                "count": 4,
            },
        },
    });
    let (response, sent) = call(
        "network_requests",
        json!({"filter": "api", "limit": 2}),
        responses,
    );
    let data = payload(&response);
    assert_eq!(data["total"], 4);
    assert_eq!(data["count"], 3, "case-insensitive substring filter");
    assert_eq!(data["requests"].as_array().unwrap().len(), 2, "limit");
    assert_eq!(data["truncated"], true);
    let sent_frame = frame(&sent, "network.requests");
    assert!(
        sent_frame.get("args").is_none() || sent_frame["args"].is_null(),
        "MCP-only filters must not reach the daemon: {sent_frame}"
    );
}

#[test]
fn network_request_is_clipped_to_the_token_budget() {
    let huge = "x".repeat(4_096);
    let headers: serde_json::Map<String, Value> = (0..60)
        .map(|index| (format!("x-header-{index:02}"), json!(huge)))
        .collect();
    let responses = json!({
        "daemon.status": daemon_status(),
        "network.request": {
            "success": true,
            "data": {
                "request": {
                    "id": "7",
                    "url": "https://app.example.com/api/users",
                    "method": "GET",
                    "type": "xhr",
                    "status": 200,
                    "request_headers": headers,
                    "response_headers": headers,
                },
            },
        },
    });
    let (response, _) = call(
        "network_request",
        json!({"id": "7", "max_tokens": 100}),
        responses,
    );
    let data = payload(&response);
    assert_eq!(data["request"]["id"], "7");
    assert_eq!(data["request"]["truncated"], true);
    if let Some(headers) = data["request"]["request_headers"].as_object() {
        assert!(headers.len() <= 20, "header map was not bounded");
        for value in headers.values() {
            assert!(
                value.as_str().unwrap_or_default().chars().count() <= 257,
                "header value was not clipped"
            );
        }
    }
    let rendered = response.to_string();
    assert!(
        rendered.len() < 16 * 1024,
        "bounded payload is still {} bytes",
        rendered.len()
    );
}

#[test]
fn console_errors_and_dialog_map_their_mode_to_the_daemon_command() {
    let responses = json!({
        "daemon.status": daemon_status(),
        "*": {"success": true, "data": {"cleared": true, "handled": true, "action": "accept"}},
    });
    let (_, sent) = call("console", json!({"kind": "clear"}), responses.clone());
    frame(&sent, "console.clear");

    let (_, sent) = call("errors", json!({}), responses.clone());
    frame(&sent, "errors.list");

    let (_, sent) = call(
        "dialog",
        json!({"action": "accept", "text": "yes"}),
        responses.clone(),
    );
    let accept = frame(&sent, "dialog.accept");
    assert_eq!(accept["args"]["text"], "yes");

    let (_, sent) = call("dialog", json!({}), responses);
    frame(&sent, "dialog.status");
}

#[test]
fn state_check_and_flow_list_reach_their_daemon_commands() {
    let responses = json!({
        "daemon.status": daemon_status(),
        "state.check": {
            "success": true,
            "data": {
                "origin": "app.example.com",
                "state": "work",
                "verdict": "yes",
                "count": 1,
                "valid": 1,
                "expired": 0,
                "session_only": 0,
                "earliest_cookie": "sid",
                "earliest_expiry": "2026-12-11T18:00:00Z",
            },
        },
        "flow.list": {"success": true, "data": {"flows": []}},
    });
    let (response, sent) = call(
        "state_check",
        json!({"name": "work", "origin": "app.example.com"}),
        responses.clone(),
    );
    let data = payload(&response);
    assert_eq!(data["verdict"], "yes");
    assert_eq!(data["earliest_cookie"], "sid");
    let check = frame(&sent, "state.check");
    assert_eq!(check["args"]["origin"], "app.example.com");
    assert_eq!(check["args"]["name"], "work");

    let (response, sent) = call("flow_list", json!({}), responses);
    assert!(payload(&response)["flows"].is_array());
    frame(&sent, "flow.list");
}

#[test]
fn screenshot_inline_attaches_the_written_file() {
    let daemon = FakeDaemon::start(json!({"daemon.status": daemon_status()}));
    let shot = daemon.dir.join("shot.png");
    fs::write(&shot, b"hello").expect("write screenshot");
    daemon.set_responses(json!({
        "daemon.status": daemon_status(),
        "screenshot": {
            "success": true,
            "data": {
                "path": shot.to_string_lossy(),
                "format": "png",
                "width": 10,
                "height": 20,
                "bytes": 5,
            },
        },
    }));
    let response = serve(&daemon, "screenshot", json!({"inline": true}));
    let data = payload(&response);
    assert_eq!(data["width"], 10);
    assert_eq!(data["inline_image"]["data"], "aGVsbG8=");
    assert_eq!(data["inline_image"]["media_type"], "image/png");
    let sent = daemon.sent();
    let shot_frame = frame(&sent, "screenshot");
    assert!(
        shot_frame["args"].get("inline").is_none(),
        "the MCP-only `inline` flag must not reach the daemon"
    );

    // Without `inline` the bytes stay on disk.
    let response = serve(&daemon, "screenshot", json!({}));
    let data = payload(&response);
    assert!(data.get("inline_image").is_none());
    assert_eq!(data["path"], shot.to_string_lossy().as_ref());
}
