//! `search.temporal_extraction_enabled` must actually constrain the search
//! (#1429).
//!
//! The extractor turns "yesterday" into a `created_at` window. These tests seed
//! a memory "now" and prove the window is applied by both library paths the
//! entry points use: the ranked (vector-only) search the CLI runs and the
//! hybrid search the MCP handler runs. The CLI's config switch is covered
//! end-to-end in `symbrain-cli/tests/memory_temporal_window.rs`.

use symbrain_core::go_time;
use time::Duration;

use symbrain_memory::{
    EmbeddingGenerator, HybridSearchRequest, SearchFilters, SetOptions, Store, temporal::TimeWindow,
};

const UNREACHABLE: &str = "http://127.0.0.1:1/api/embeddings";
const MEMORY: &str = "Quarzblau rollout checklist: freeze the build, verify the rollout checklist and inform support.";

fn store_with_memory() -> Store {
    let store = Store::open_in_memory().expect("store");
    store
        .set_with_options(
            MEMORY,
            "global",
            "reference",
            serde_json::Map::new(),
            &SetOptions::default(),
        )
        .expect("seed memory");
    store
}

#[test]
fn a_window_that_excludes_the_write_hides_the_memory_from_ranked_search() {
    let store = store_with_memory();
    let generator = EmbeddingGenerator::new(UNREACHABLE, "window-test");
    let embedding = generator.generate("quarzblau rollout checklist");

    let open = TimeWindow::default();
    let ranked = store
        .search_ranked_windowed(&embedding.vector, &embedding.source, "", 10, false, open)
        .expect("ranked search");
    assert_eq!(ranked.len(), 1, "an empty window must admit everything");

    let now = go_time::now();
    let yesterday = TimeWindow {
        from: Some(now - Duration::days(2)),
        to: Some(now - Duration::days(1)),
    };
    let ranked = store
        .search_ranked_windowed(
            &embedding.vector,
            &embedding.source,
            "",
            10,
            false,
            yesterday,
        )
        .expect("ranked search");
    assert!(
        ranked.is_empty(),
        "a window ending before the write must hide it, got {} hit(s)",
        ranked.len()
    );

    let today = TimeWindow {
        from: Some(now - Duration::hours(1)),
        to: Some(now + Duration::hours(1)),
    };
    let ranked = store
        .search_ranked_windowed(&embedding.vector, &embedding.source, "", 10, false, today)
        .expect("ranked search");
    assert_eq!(ranked.len(), 1, "a window around the write must keep it");
}

#[test]
fn a_window_that_excludes_the_write_hides_the_memory_from_hybrid_search() {
    let store = store_with_memory();
    let generator = EmbeddingGenerator::new(UNREACHABLE, "window-test");
    let query = "quarzblau rollout checklist";
    let embedding = generator.generate(query);
    let now = go_time::now();

    let search = |window: Option<TimeWindow>| {
        store
            .search_hybrid(&HybridSearchRequest {
                query,
                embedding: Some((&embedding.vector, &embedding.source)),
                scopes: &[],
                filters: &SearchFilters::default(),
                from: None,
                to: None,
                window,
                min_score: 0.0,
                prefilter: false,
                with_evidence: false,
                offset: 0,
                limit: 10,
                log_actor: "",
                log_session: "",
                log_params: None,
            })
            .expect("hybrid search")
    };

    assert_eq!(search(None).hits.len(), 1);
    let yesterday = TimeWindow {
        from: Some(now - Duration::days(2)),
        to: Some(now - Duration::days(1)),
    };
    assert!(
        search(Some(yesterday)).hits.is_empty(),
        "the hybrid arm must honour the window too"
    );
    let today = TimeWindow {
        from: Some(now - Duration::hours(1)),
        to: Some(now + Duration::hours(1)),
    };
    assert_eq!(search(Some(today)).hits.len(), 1);
}

#[test]
fn the_extracted_window_matches_the_seeded_write_for_a_natural_query() {
    // The end-to-end shape: "yesterday" must not match a memory written now,
    // while "today" must. This is the assertion the CLI and MCP wrapper rely
    // on, exercised through the same extractor they call.
    let now = go_time::now();
    let yesterday = symbrain_memory::temporal::extract("rollout checklist yesterday", now)
        .expect("extracted")
        .window;
    assert!(!yesterday.contains(now));
    let today = symbrain_memory::temporal::extract("rollout checklist today", now)
        .expect("extracted")
        .window;
    assert!(today.contains(now));
}
