//! `symbrain memory set` against the Go oracle with the conflict checker,
//! PII redaction and fact extraction enabled (#758). The Rust process has no
//! Go fallback available.

#[path = "support/memory_native_oracle.rs"]
mod oracle;

use oracle::{Scenario, argv, compare};
use std::ffi::OsString;

const BIN: &str = env!("CARGO_BIN_EXE_symbrain");
const CONFIG: &str = "ollama.url = \"{EMBED}\"\n";

fn scenario(name: &str) -> Scenario<'_> {
    let mut scenario = Scenario::new(name, BIN);
    CONFIG.clone_into(&mut scenario.config);
    scenario
}

fn set(content: &str, extra: &[&str]) -> Vec<OsString> {
    let mut args = vec!["set", content, "--kind", "reference", "--db", "{DB}"];
    args.extend_from_slice(extra);
    argv(&args)
}

#[test]
fn plain_set_with_default_config() {
    let mut s = scenario("plain-default");
    s.steps = vec![set("hello world", &["--json"]), set("another note", &[])];
    compare(&s);
}

#[test]
fn set_without_pii_or_extraction_table_output() {
    let mut s = scenario("table");
    s.steps = vec![set("quarterly planning notes", &[])];
    compare(&s);
}

#[test]
fn set_redacts_pii_and_logs_the_patterns() {
    let mut s = scenario("pii");
    s.steps = vec![set("reach me at alice@example.com please", &["--json"])];
    compare(&s);
}

#[test]
fn set_extracts_secondary_facts_with_evidence() {
    let mut s = scenario("extract");
    s.steps = vec![set("I like tea. I use vim", &["--json"])];
    compare(&s);
}

#[test]
fn byte_identical_repeat_is_deduplicated() {
    let mut s = scenario("dedupe");
    s.seed = vec![set("the sky is blue today", &[])];
    s.steps = vec![set("the sky is blue today", &["--json"])];
    compare(&s);
}

#[test]
fn staged_write_bypasses_the_checker() {
    let mut s = scenario("staged");
    s.seed = vec![set("the sky is blue today", &[])];
    s.steps = vec![set("the sky is blue today", &["--staged", "--json"])];
    compare(&s);
}

#[test]
fn memory_set_session_and_offline_lexical_search_work_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let config = dir.path().join("config");
    let data = dir.path().join("data");
    let cache = dir.path().join("cache");
    for path in [&home, &config, &data, &cache] {
        std::fs::create_dir_all(path).expect("dir");
    }
    std::fs::create_dir_all(config.join("symmemory")).expect("symmemory config dir");
    std::fs::write(
        config.join("symmemory/config.toml"),
        "[ollama]\nurl = \"http://127.0.0.1:9/api/embeddings\"\n",
    )
    .expect("write offline ollama config");

    let db = dir.path().join("default.db");
    let run_cli = |args: &[&str]| {
        std::process::Command::new(BIN)
            .env_clear()
            // Keep LLVM's profiling destination and run outside the crate
            // directory, or the instrumented child writes default_*.profraw
            // into rust/symbrain-cli and the coverage gate rejects the run.
            .envs(std::env::var_os("LLVM_PROFILE_FILE").map(|path| ("LLVM_PROFILE_FILE", path)))
            .current_dir(dir.path())
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_DATA_HOME", &data)
            .env("XDG_CACHE_HOME", &cache)
            .env("PATH", "/usr/bin:/bin")
            .args(args)
            .output()
            .expect("run symbrain memory cli")
    };

    for (content, entity) in [
        ("corekit workspace release package", "corekit"),
        ("Homebrew tap distribution workflow", "Homebrew"),
        ("Symaira Media indexing pipeline docs", "Symaira Media"),
    ] {
        let out = run_cli(&[
            "memory",
            "set",
            content,
            "--kind",
            "reference",
            "--scope",
            "global",
            "--session",
            "sess-1494",
            "--entities",
            entity,
            "--db",
            db.to_str().unwrap(),
            "--output",
            "json",
        ]);
        assert!(
            out.status.success(),
            "set failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let conn = rusqlite::Connection::open(&db).expect("open db");
    let session: String = conn
        .query_row("SELECT created_session FROM memories LIMIT 1", [], |row| {
            row.get(0)
        })
        .expect("query created_session");
    assert_eq!(session, "sess-1494");

    // Simulate Ollama-embedded rows while Ollama is unreachable during search.
    conn.execute("UPDATE memories SET embedding_source='ollama'", [])
        .expect("mark rows ollama");
    drop(conn);

    for query in ["corekit", "Homebrew", "Symaira Media"] {
        let out = run_cli(&[
            "memory",
            "search",
            query,
            "--output",
            "json",
            "--limit",
            "5",
            "--db",
            db.to_str().unwrap(),
        ]);
        assert!(
            out.status.success(),
            "search {query} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("json search output");
        assert!(
            !rows.as_array().expect("array").is_empty(),
            "offline search for {query} returned empty: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
