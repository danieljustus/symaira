//! Recorded result-page fixtures for the keyless search sources.
//!
//! The fixtures mirror the rendered structure of each source (result
//! container, title anchor, snippet block) and the challenge pages that
//! replace results for a suspected bot. They are small, hand-minimized files:
//! no full page dump and no third-party content is vendored. No test here
//! opens a network connection.

use symbrowse_fetch::search::{self, Hit, SourceKind, challenge};

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/data/search/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

fn source(name: &str) -> &'static search::Source {
    search::source(name).unwrap_or_else(|| panic!("unknown source {name}"))
}

fn urls(hits: &[Hit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.url.as_str()).collect()
}

#[test]
fn duckduckgo_result_page_yields_ranked_hits() {
    let hits = search::parse(
        source("duckduckgo"),
        &fixture("duckduckgo.html"),
        "https://html.duckduckgo.com/html/?q=rust+async",
        10,
    );
    assert_eq!(
        urls(&hits),
        vec![
            "https://doc.rust-lang.org/book/ch16-00-concurrency.html",
            "https://tokio.rs/tokio/tutorial",
            "https://example.org/blog/async-notes",
        ]
    );
    assert_eq!(hits[0].title, "Async Programming in Rust");
    assert_eq!(
        hits[0].snippet,
        "Asynchronous programming lets a program keep working while it waits for other work to finish."
    );
    // A result without a snippet keeps its hit and an empty snippet.
    assert_eq!(hits[2].title, "Async notes from a small service");
    assert_eq!(hits[2].snippet, "");
}

#[test]
fn duckduckgo_redirect_wrapper_is_unwrapped_to_the_target() {
    let hits = search::parse(
        source("duckduckgo"),
        &fixture("duckduckgo.html"),
        "https://html.duckduckgo.com/html/",
        10,
    );
    assert!(
        hits.iter()
            .all(|hit| !hit.url.contains("duckduckgo.com/l/")),
        "{:?}",
        urls(&hits)
    );
}

#[test]
fn mojeek_result_page_yields_ranked_hits() {
    let hits = search::parse(
        source("mojeek"),
        &fixture("mojeek.html"),
        "https://www.mojeek.com/search?q=rust+async",
        10,
    );
    assert_eq!(
        urls(&hits),
        vec![
            "https://doc.rust-lang.org/book/ch16-00-concurrency.html",
            "https://example.org/guides/async-rust",
            "https://tokio.rs/tokio/tutorial",
        ]
    );
    assert_eq!(hits[1].title, "Async Rust: a practical guide");
    assert_eq!(
        hits[1].snippet,
        "Futures, executors and runtimes explained with small, runnable examples."
    );
}

#[test]
fn wikipedia_api_response_yields_hits_without_markup() {
    let hits = search::parse(
        source("wikipedia"),
        &fixture("wikipedia.json"),
        "https://en.wikipedia.org/w/api.php",
        10,
    );
    assert_eq!(
        urls(&hits),
        vec![
            "https://en.wikipedia.org/wiki/Asynchronous_I/O",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            "https://en.wikipedia.org/wiki/Future_and_promises",
        ]
    );
    assert_eq!(hits[1].title, "Rust (programming language)");
    assert!(
        hits.iter().all(|hit| !hit.snippet.contains('<')),
        "{hits:?}"
    );
    assert!(hits[0].snippet.contains("asynchronous input/output"));
}

#[test]
fn limit_truncates_per_source_hits() {
    let hits = search::parse(
        source("duckduckgo"),
        &fixture("duckduckgo.html"),
        "https://html.duckduckgo.com/html/",
        2,
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[1].title, "Tutorial - Tokio");
}

#[test]
fn html_sources_are_browser_backed_and_wikipedia_is_an_api_source() {
    assert_eq!(source("duckduckgo").kind, SourceKind::Html);
    assert_eq!(source("mojeek").kind, SourceKind::Html);
    assert_eq!(source("wikipedia").kind, SourceKind::Json);
}

#[test]
fn the_classifier_detects_every_recorded_challenge_page() {
    for (name, expected) in [
        ("challenge-duckduckgo-anomaly.html", "duckduckgo_anomaly"),
        (
            "challenge-cloudflare-interstitial.html",
            "cloudflare_challenge",
        ),
        (
            "challenge-google-unusual-traffic.html",
            "google_unusual_traffic",
        ),
        ("challenge-mojeek-captcha.html", "mojeek_captcha"),
        ("challenge-mojeek-403.html", "mojeek_automated_queries"),
    ] {
        let detected = challenge::detect(&fixture(name))
            .unwrap_or_else(|| panic!("{name} was not classified as a challenge"));
        assert_eq!(detected.kind, expected, "{name}");
    }
}

#[test]
fn the_classifier_accepts_every_recorded_result_page() {
    for name in ["duckduckgo.html", "mojeek.html", "article-captcha.html"] {
        assert_eq!(
            challenge::detect(&fixture(name)),
            None,
            "{name} must not be a challenge"
        );
    }
    // The Wikipedia API answers JSON, which is never a challenge page.
    assert_eq!(challenge::detect(&fixture("wikipedia.json")), None);
}

#[test]
fn a_challenge_page_yields_no_hits() {
    for name in [
        "challenge-duckduckgo-anomaly.html",
        "challenge-cloudflare-interstitial.html",
        "challenge-google-unusual-traffic.html",
        "challenge-mojeek-captcha.html",
        "challenge-mojeek-403.html",
    ] {
        let body = fixture(name);
        for source_name in ["duckduckgo", "mojeek"] {
            let hits = search::parse(
                source(source_name),
                &body,
                "https://html.duckduckgo.com/html/",
                10,
            );
            assert!(hits.is_empty(), "{name} via {source_name}: {hits:?}");
        }
        assert!(search::parse(source("wikipedia"), &body, "", 10).is_empty());
    }
}

#[test]
fn unparseable_bodies_degrade_to_no_hits() {
    assert!(search::parse(source("wikipedia"), "not json", "", 10).is_empty());
    assert!(search::parse(source("wikipedia"), "{}", "", 10).is_empty());
    assert!(search::parse(source("duckduckgo"), "", "", 10).is_empty());
    assert!(search::parse(source("mojeek"), "<html></html>", "", 10).is_empty());
}
