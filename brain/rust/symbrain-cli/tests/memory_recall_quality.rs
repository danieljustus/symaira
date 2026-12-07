//! Recall-quality cases for `symbrain memory search` (#1439).
//!
//! The CLI runs the vector arm alone (no lexical fusion), so this test drives
//! the real binary against the shared bank and asserts what that arm reaches
//! today. Cases the arm cannot reach are marked `vector_only: false` in the
//! bank and asserted negatively — flipping them is the acceptance check for
//! #1441. Seeding happens in-process through the same store the CLI opens; the
//! query embedding is the shipped hash fallback, so no model and no network are
//! needed (the configured endpoint refuses the connection immediately).

#[allow(dead_code)] // Entry points use different subsets of the helpers.
#[path = "../../symbrain-memory/tests/recall_bank/mod.rs"]
mod recall_bank;

use std::path::{Path, PathBuf};
use std::process::Command;

use recall_bank::{CASES, HAYSTACK, id_of};
use symbrain_memory::{SetOptions, Store};

const BIN: &str = env!("CARGO_BIN_EXE_symbrain");
/// An endpoint that refuses immediately, so the CLI falls back to the hash
/// vector instead of waiting on a real embedding backend.
const UNREACHABLE: &str = "http://127.0.0.1:1/api/embeddings";

struct Sandbox {
    _guard: tempfile::TempDir,
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let guard = tempfile::Builder::new()
            .prefix(&format!("recall-cli-{name}-"))
            .tempdir()
            .expect("sandbox directory");
        let root = guard.path().canonicalize().expect("canonical sandbox");
        for dir in ["home", "work", "xdg/config", "xdg/data", "xdg/cache"] {
            std::fs::create_dir_all(root.join(dir)).expect("sandbox layout");
        }
        let config_dir = root.join("xdg/config/symmemory");
        std::fs::create_dir_all(&config_dir).expect("config directory");
        std::fs::write(
            config_dir.join("config.toml"),
            format!("ollama.url = \"{UNREACHABLE}\"\n"),
        )
        .expect("config file");
        Self {
            _guard: guard,
            root,
        }
    }

    fn db(&self) -> PathBuf {
        self.root.join("memory.db")
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    /// The child environment: a disposable HOME/XDG root and no inherited
    /// variables. The coverage profile file is forwarded so an instrumented
    /// child writes its profile where the parent expects it.
    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("xdg/config"))
            .env("XDG_DATA_HOME", self.root.join("xdg/data"))
            .env("XDG_CACHE_HOME", self.root.join("xdg/cache"))
            .env("PATH", "")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .current_dir(self.work());
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", profile);
        }
        command
    }
}

fn seed(db: &Path) {
    let store = Store::open(db).expect("open store");
    for (_, content) in HAYSTACK {
        store
            .set_with_options(
                content,
                "global",
                "reference",
                serde_json::Map::new(),
                &SetOptions {
                    actor: "recall-bank".into(),
                    ..SetOptions::default()
                },
            )
            .expect("seed memory");
    }
}

fn search(sandbox: &Sandbox, query: &str, limit: usize) -> Vec<&'static str> {
    let db = sandbox.db();
    let output = sandbox
        .command()
        .args([
            "memory",
            "search",
            query,
            "--db",
            db.to_str().expect("db path"),
            "--limit",
            &limit.to_string(),
            "--json",
        ])
        .output()
        .expect("run symbrain memory search");
    assert!(
        output.status.success(),
        "search {query:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Vec<serde_json::Value> =
        serde_json::from_slice(&output.stdout).expect("json search output");
    parsed
        .iter()
        .filter_map(|hit| hit["memory"]["content"].as_str())
        .filter_map(id_of)
        .collect()
}

#[test]
fn cli_search_reaches_every_vector_reachable_target() {
    let sandbox = Sandbox::new("bank");
    seed(&sandbox.db());
    for case in CASES {
        let top = search(&sandbox, case.query, 10);
        let ranked: Vec<&'static str> = top.into_iter().take(case.top_k).collect();
        if case.vector_only {
            assert!(
                ranked.contains(&case.expected),
                "{}: expected {} in top {} of {:?}",
                case.name,
                case.expected,
                case.top_k,
                ranked
            );
        } else {
            assert!(
                !ranked.contains(&case.expected),
                "{}: the vector-only CLI arm reached {}; the #1441 gap closed — flip `vector_only`",
                case.name,
                case.expected
            );
        }
    }
}

#[test]
fn cli_search_json_keeps_the_shipped_shape() {
    let sandbox = Sandbox::new("shape");
    seed(&sandbox.db());
    let db = sandbox.db();
    let output = sandbox
        .command()
        .args([
            "memory",
            "search",
            "quarzblau rollout checklist",
            "--db",
            db.to_str().expect("db path"),
            "--json",
        ])
        .output()
        .expect("run symbrain memory search");
    assert!(output.status.success());
    let parsed: Vec<serde_json::Value> =
        serde_json::from_slice(&output.stdout).expect("json search output");
    assert!(!parsed.is_empty(), "no hits");
    for hit in &parsed {
        let keys: Vec<&str> = hit
            .as_object()
            .expect("hit object")
            .keys()
            .map(String::as_str)
            .collect();
        // A memory without a pending conflict keeps the shipped two members.
        assert_eq!(keys, ["memory", "similarity_score"], "{keys:?}");
    }
}
