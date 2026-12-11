//! Live `symbrowse search` (#1556): one real query per source through Chrome.
//!
//! This is a native, opt-in test — it touches the public web, so it never runs
//! in CI. Gate it with `SYMBROWSE_SEARCH_E2E=1` and point
//! `SYMBROWSE_CHROME_EXECUTABLE` at the Chrome binary:
//!
//! ```text
//! SYMBROWSE_SEARCH_E2E=1 \
//! SYMBROWSE_CHROME_EXECUTABLE="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
//!   cargo test -p symbrowse-cli --test search_native -- --nocapture
//! ```
//!
//! One query per source: the test asserts that a source either returned
//! results or answered with a typed `challenge` status, and prints the observed
//! per-source outcome either way. It also pins `read --engine chrome`, which
//! used to fail with `unknown flag: --engine`.
//!
//! Keep the run rate-limited: the sources are keyless and a person runs this.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

use serde_json::Value;

/// A well-formed throwaway state key, so no host key provider is consulted.
const STATE_KEY: &str = "5ea7e15ea7e15ea7e15ea7e15ea7e15ea7e15ea7e15ea7e15ea7e15ea7e15ea7";

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

fn run(root: &Path, chrome: &str, args: &[&str]) -> (Output, Duration) {
    let started = Instant::now();
    let output = Command::new(env!("CARGO_BIN_EXE_symbrowse"))
        .args(args)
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
        .env("SYMBROWSE_CHROME_EXECUTABLE", chrome)
        .env("SYMBROWSE_HEADLESS", "1")
        .env("SYMBROWSE_CHECK_UPDATES", "0")
        .env("SYMBROWSE_SYMGUARD", "off")
        .env("SYMBROWSE_OOB_NOTIFY", "off")
        .env("SYMBROWSE_KEY_SOURCE", "env")
        .env("SYMBROWSE_ENCRYPTION_KEY", STATE_KEY)
        .stdin(Stdio::null())
        .output()
        .expect("run symbrowse");
    (output, started.elapsed())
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

fn chrome_executable() -> Option<String> {
    std::env::var_os("SYMBROWSE_SEARCH_E2E")?;
    Some(
        std::env::var("SYMBROWSE_CHROME_EXECUTABLE")
            .expect("SYMBROWSE_SEARCH_E2E requires SYMBROWSE_CHROME_EXECUTABLE"),
    )
}

#[test]
fn one_live_query_per_source_returns_results_or_a_typed_challenge() {
    let Some(chrome) = chrome_executable() else {
        return;
    };
    let root = isolated_root("sbsq");
    let (output, elapsed) = run(
        &root.0,
        &chrome,
        &[
            "search",
            "rust asynchronous programming",
            "--engine",
            "chrome",
            "--json",
        ],
    );
    let payload = json(&output);
    assert!(
        payload["success"].as_bool().unwrap_or(false),
        "search failed: {payload}"
    );
    let data = &payload["data"];
    assert_eq!(data["engine"], "chrome");
    println!("search runtime {:?}", elapsed);

    let sources = data["sources"].as_array().expect("sources array");
    assert!(!sources.is_empty(), "no source was queried: {data}");
    let mut ok_sources = 0;
    for source in sources {
        let name = source["source"].as_str().unwrap_or_default();
        let status = source["status"].as_str().unwrap_or_default();
        let count = source["count"].as_u64().unwrap_or(0);
        println!(
            "source {name}: status={status} count={count} challenge={} error={}",
            source["challenge"].as_str().unwrap_or("-"),
            source["error"].as_str().unwrap_or("-")
        );
        match status {
            "ok" => {
                assert!(count > 0, "{name} reported ok without results: {source}");
                ok_sources += 1;
            }
            "challenge" => {
                assert!(
                    source["challenge"].as_str().is_some(),
                    "{name} must name the detected challenge family: {source}"
                );
            }
            other => panic!("{name} answered {other}: {source}"),
        }
    }
    assert!(ok_sources > 0, "every source ended in a challenge: {data}");

    let results = data["results"].as_array().expect("results array");
    assert!(!results.is_empty(), "merged results are empty: {data}");
    for (index, result) in results.iter().enumerate() {
        assert_eq!(result["rank"], Value::from(index as u64 + 1));
        assert!(result["title"].as_str().is_some(), "{result}");
        assert!(
            result["url"]
                .as_str()
                .is_some_and(|url| url.starts_with("http")),
            "{result}"
        );
        assert!(result["source"].as_str().is_some(), "{result}");
        assert_eq!(result["engine"], "chrome");
    }

    let (stopped, _) = run(&root.0, &chrome, &["daemon", "stop"]);
    assert!(stopped.status.success(), "daemon stop: {stopped:?}");
}

#[test]
fn live_read_accepts_the_engine_flag() {
    let Some(chrome) = chrome_executable() else {
        return;
    };
    let root = isolated_root("sbrd");
    let (output, elapsed) = run(
        &root.0,
        &chrome,
        &[
            "read",
            "https://example.com/",
            "--engine",
            "chrome",
            "--json",
        ],
    );
    let payload = json(&output);
    assert!(
        payload["success"].as_bool().unwrap_or(false),
        "read --engine chrome failed: {payload}"
    );
    let data = &payload["data"];
    assert_eq!(
        data["title"], "Example Domain",
        "read lost the title: {data}"
    );
    assert_eq!(data["meta"]["status_code"], 200, "read: {data}");
    assert!(
        data["markdown"]
            .as_str()
            .is_some_and(|body| body.contains("documentation examples")),
        "read lost the page body: {data}"
    );
    println!("read runtime {:?}", elapsed);

    let (stopped, _) = run(&root.0, &chrome, &["daemon", "stop"]);
    assert!(stopped.status.success(), "daemon stop: {stopped:?}");
}
