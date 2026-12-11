//! Real-Chrome `open` + `read` through the `symbrowse` binary and its
//! autostarted daemon, the path a user and PERF-003 take (#780), plus the
//! inspection and history surface of #1547.
//!
//! The daemon-level Chrome tests drive the server in-process and did not catch
//! that a CLI-spawned daemon held every `open` until its operation timeout, nor
//! that `read` returned plain text where the CLI renders Go's `{html, title,
//! url}`. Opt-in: `SYMBROWSE_E2E=1` and `SYMBROWSE_CHROME_EXECUTABLE`.

use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

const TITLE: &str = "CLI flow fixture";
const SECOND_TITLE: &str = "CLI flow second";
const TOKEN: &str = "cli-flow-token-5150";
/// A well-formed throwaway state key, so no host key provider is consulted.
const STATE_KEY: &str = "c11f10c11f10c11f10c11f10c11f10c11f10c11f10c11f10c11f10c11f10c11f";

fn page_body(path: &str) -> String {
    if path.starts_with("/second") {
        return format!(
            "<!doctype html><html><head><title>{SECOND_TITLE}</title></head>\
             <body><main><h1>{SECOND_TITLE}</h1></main></body></html>"
        );
    }
    format!(
        "<!doctype html><html><head><title>{TITLE}</title></head>\
         <body><main><h1>{TITLE}</h1><p>{TOKEN}</p>\
         <ul><li>one</li><li>two</li><li>three</li></ul>\
         <div id=\"probe\">probe text</div>\
         <input id=\"q\" value=\"typed value\">\
         <a id=\"link\" href=\"/second\">second page</a>\
         <a id=\"next\" href=\"/second\">go second</a>\
         </main></body></html>"
    )
}

fn serve_fixture() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture");
    let address = listener.local_addr().expect("fixture address");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0_u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let request = String::from_utf8_lossy(&request[..read]).into_owned();
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let body = page_body(&path);
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    format!("http://{address}/")
}

fn run_args(root: &Path, chrome: &str, args: &[&str], output_flags: &[&str]) -> (Output, Duration) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_symbrowse"));
    command
        .args(args)
        .args(output_flags)
        .args(["--session", "cliflow"])
        .current_dir(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", root.join("h"))
        .env("XDG_CONFIG_HOME", root.join("c"))
        .env("XDG_CACHE_HOME", root.join("k"))
        .env("XDG_DATA_HOME", root.join("d"))
        .env("XDG_STATE_HOME", root.join("s"))
        .env("XDG_RUNTIME_DIR", root.join("r"))
        .env("TMPDIR", root.join("t"))
        .env("SYMBROWSE_MODE", "browser")
        .env("SYMBROWSE_ENGINE", "chrome")
        .env("SYMBROWSE_CHROME_EXECUTABLE", chrome)
        .env("SYMBROWSE_HEADLESS", "1")
        .env("SYMBROWSE_ALLOW_PRIVATE", "true")
        .env("SYMBROWSE_CHECK_UPDATES", "0")
        .env("SYMBROWSE_SYMGUARD", "off")
        .env("SYMBROWSE_OOB_NOTIFY", "off")
        // Pin the key to the throwaway environment key: the default provider
        // order asks a host `symvault` first and a failure there would decide
        // this test instead of the browser path under test.
        .env("SYMBROWSE_KEY_SOURCE", "env")
        .env("SYMBROWSE_ENCRYPTION_KEY", STATE_KEY)
        .stdin(Stdio::null());
    let started = Instant::now();
    let output = command.output().expect("run symbrowse");
    (output, started.elapsed())
}

fn run(root: &Path, chrome: &str, args: &[&str]) -> (Output, Duration) {
    run_args(root, chrome, args, &["--json"])
}

/// Text mode: no `--json`, so the CLI prints the raw inspection value.
fn run_text(root: &Path, chrome: &str, args: &[&str]) -> Output {
    run_args(root, chrome, args, &[]).0
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn chrome_open_and_read_through_the_cli() {
    if std::env::var_os("SYMBROWSE_E2E").is_none() {
        return;
    }
    let chrome = std::env::var("SYMBROWSE_CHROME_EXECUTABLE")
        .expect("SYMBROWSE_E2E requires SYMBROWSE_CHROME_EXECUTABLE");
    // Short path: macOS AF_UNIX socket paths are limited to 104 bytes.
    let root = Root(PathBuf::from(format!("/tmp/sbcf-{}", std::process::id())));
    for dir in ["h", "c", "k", "d", "s", "r", "t"] {
        fs::create_dir_all(root.0.join(dir)).expect("create isolated root");
    }
    let url = serve_fixture();

    let (opened, elapsed) = run(&root.0, &chrome, &["open", &url]);
    let opened_json = json(&opened);
    assert_eq!(opened_json["success"], true, "open: {opened_json}");
    assert_eq!(
        opened_json["data"]["url"],
        url.as_str(),
        "open: {opened_json}"
    );
    assert_eq!(
        opened_json["data"]["http_status"], 200,
        "open: {opened_json}"
    );
    // Launch included; the broken path only answered at the 25 s deadline.
    assert!(elapsed < Duration::from_secs(20), "open took {elapsed:?}");

    let (read, _) = run(&root.0, &chrome, &["read"]);
    let text = String::from_utf8_lossy(&read.stdout);
    assert!(read.status.success(), "read: {text}");
    assert!(text.contains(TITLE), "read lost the title: {text}");
    assert!(text.contains(TOKEN), "read lost the content: {text}");
    assert!(text.contains(url.as_str()), "read lost the URL: {text}");

    let (stopped, _) = run(&root.0, &chrome, &["daemon", "stop"]);
    assert!(stopped.status.success(), "daemon stop: {stopped:?}");
}

fn isolated_root(prefix: &str) -> Root {
    // Short path: macOS AF_UNIX socket paths are limited to 104 bytes.
    let root = Root(PathBuf::from(format!(
        "/tmp/{prefix}-{}",
        std::process::id()
    )));
    for dir in ["h", "c", "k", "d", "s", "r", "t"] {
        fs::create_dir_all(root.0.join(dir)).expect("create isolated root");
    }
    root
}

/// #1547: every inspection kind prints its value in text mode, `back`/`forward`
/// report the URL the history step settled on, and an unmatched selector is a
/// typed `not_found` naming the selector instead of CDP `ExceptionDetails`.
#[test]
fn chrome_inspection_and_history_through_the_cli() {
    if std::env::var_os("SYMBROWSE_E2E").is_none() {
        return;
    }
    let chrome = std::env::var("SYMBROWSE_CHROME_EXECUTABLE")
        .expect("SYMBROWSE_E2E requires SYMBROWSE_CHROME_EXECUTABLE");
    let root = isolated_root("sbgi");
    let url = serve_fixture();
    let second_url = format!("{url}second");

    let opened = json(&run(&root.0, &chrome, &["open", &url]).0);
    assert_eq!(opened["success"], true, "open: {opened}");

    let text_of = |args: &[&str]| {
        String::from_utf8_lossy(&run_text(&root.0, &chrome, args).stdout).into_owned()
    };
    let get = |args: &[&str]| json(&run(&root.0, &chrome, args).0);

    // Text mode: the value itself, for every scalar inspection kind.
    assert_eq!(text_of(&["get", "url"]), format!("{url}\n"));
    assert_eq!(text_of(&["get", "title"]), format!("{TITLE}\n"));
    assert_eq!(text_of(&["get", "count", "li"]), "3\n");
    assert_eq!(text_of(&["get", "text", "h1"]), format!("{TITLE}\n"));
    assert_eq!(text_of(&["get", "html", "#probe"]), "probe text\n");
    assert_eq!(text_of(&["get", "value", "#q"]), "typed value\n");
    assert_eq!(text_of(&["get", "attr", "#link", "href"]), "/second\n");

    // The same kinds through --json.
    assert_eq!(get(&["get", "url"])["data"], url.as_str());
    assert_eq!(get(&["get", "title"])["data"], TITLE);
    assert_eq!(get(&["get", "count", "li"])["data"], 3_i64);
    assert_eq!(get(&["get", "text", "h1"])["data"], TITLE);
    assert_eq!(get(&["get", "html", "#probe"])["data"], "probe text");
    assert_eq!(get(&["get", "value", "#q"])["data"], "typed value");
    assert_eq!(get(&["get", "attr", "#link", "href"])["data"], "/second");
    let boxed = get(&["get", "box", "#probe"]);
    assert!(
        boxed["data"]["width"]
            .as_f64()
            .is_some_and(|width| width > 0.0),
        "box: {boxed}"
    );
    let styles = get(&["get", "styles", "#probe", "color"]);
    assert!(styles["data"]["color"].is_string(), "styles: {styles}");
    assert_eq!(get(&["is", "visible", "#probe"])["data"], true);

    // An unmatched selector names itself and never leaks the CDP debug text.
    let missing = run(&root.0, &chrome, &["get", "text", "#missing"]).0;
    assert_eq!(
        missing.status.code(),
        Some(5),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let envelope = json(&missing);
    assert_eq!(envelope["success"], false);
    assert_eq!(envelope["error"]["code"], "not_found");
    let message = envelope["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("selector not found: #missing"),
        "{message}"
    );
    assert!(!message.contains("ExceptionDetails"), "{message}");
    let text_missing = run_text(&root.0, &chrome, &["get", "text", "#missing"]);
    assert_eq!(text_missing.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&text_missing.stderr);
    assert!(stderr.contains("selector not found: #missing"), "{stderr}");
    assert!(!stderr.contains("ExceptionDetails"), "{stderr}");

    // History steps report the URL they settled on, not the previous page.
    let clicked = get(&["click", "#next"]);
    assert_eq!(clicked["success"], true, "click: {clicked}");
    let waited = get(&["wait", "--url", "/second"]);
    assert_eq!(waited["success"], true, "wait: {waited}");
    assert_eq!(get(&["get", "title"])["data"], SECOND_TITLE);

    let back = run_text(&root.0, &chrome, &["back"]);
    assert_eq!(
        String::from_utf8_lossy(&back.stdout),
        format!("back {url}\n")
    );
    assert_eq!(get(&["get", "url"])["data"], url.as_str());

    let forward = run_text(&root.0, &chrome, &["forward"]);
    assert_eq!(
        String::from_utf8_lossy(&forward.stdout),
        format!("forward {second_url}\n")
    );
    assert_eq!(get(&["get", "url"])["data"], second_url.as_str());

    let (stopped, _) = run(&root.0, &chrome, &["daemon", "stop"]);
    assert!(stopped.status.success(), "daemon stop: {stopped:?}");
}
