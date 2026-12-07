//! Deterministic recall-quality cases for the in-process search paths (#1439).
//!
//! Two entry points live in this crate: the hybrid search the MCP
//! `memory_search` tool runs, and the context assembler's retrieval layer. The
//! CLI entry point is covered by `symbrain-cli/tests/memory_recall_quality.rs`
//! and the MCP handler itself by the gateway's own test, all against this
//! bank. No Ollama, no network, no LLM: the embedding is the shipped
//! hash-fallback vector.

#[allow(dead_code)] // Entry points use different subsets of the helpers.
#[path = "recall_bank/mod.rs"]
mod recall_bank;

use symbrain_core::go_time;
use time::OffsetDateTime;

use recall_bank::{CASES, HAYSTACK, id_of};
use symbrain_memory::context::source::StoreSource;
use symbrain_memory::context::{Assembler, ContextConfig, ContextLayer, DegradationConfig};
use symbrain_memory::{EmbeddingGenerator, HybridSearchRequest, SearchFilters, SetOptions, Store};

/// An endpoint that refuses immediately, so the generator always falls back to
/// the deterministic hash vector.
const UNREACHABLE: &str = "http://127.0.0.1:1/api/embeddings";

fn seed(store: &Store) {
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

fn generator() -> EmbeddingGenerator {
    EmbeddingGenerator::new(UNREACHABLE, "recall-bank")
}

/// Ids of the top `depth` results, mapped back onto the bank ids.
fn top_ids(contents: impl Iterator<Item = String>, depth: usize) -> Vec<&'static str> {
    contents
        .take(depth)
        .filter_map(|content| id_of(&content))
        .collect()
}

#[test]
fn hybrid_search_reaches_every_case_target() {
    let store = Store::open_in_memory().expect("store");
    seed(&store);
    let generator = generator();
    for case in CASES {
        let embedding = generator.generate(case.query);
        let result = store
            .search_hybrid(&HybridSearchRequest {
                query: case.query,
                embedding: Some((&embedding.vector, &embedding.source)),
                scopes: &[],
                filters: &SearchFilters::default(),
                from: None,
                to: None,
                window: None,
                min_score: 0.0,
                prefilter: false,
                with_evidence: false,
                offset: 0,
                limit: 10,
                log_actor: "",
                log_session: "",
                log_params: None,
            })
            .expect("hybrid search");
        let top = top_ids(
            result.hits.iter().map(|hit| hit.memory.content.clone()),
            case.top_k,
        );
        assert!(
            top.contains(&case.expected),
            "{}: expected {} in top {} of {:?}",
            case.name,
            case.expected,
            case.top_k,
            top
        );
    }
}

#[test]
fn context_retrieval_reaches_every_vector_reachable_target() {
    let store = Store::open_in_memory().expect("store");
    seed(&store);
    let generator = generator();
    let now = || -> OffsetDateTime { go_time::now() };
    let source = StoreSource::new(&store, &now);
    for case in CASES {
        // The degradation ladder renders one piece per item, in ranking order,
        // which is what makes this assertion about recall and not about layout.
        let assembler = Assembler::new(Some(&source), ContextConfig::default(), &now)
            .with_embedder(|text| {
                let embedding = generator.generate(text);
                (embedding.vector, embedding.source)
            })
            .with_degradation(DegradationConfig::default());
        let context = assembler.assemble(case.query, "", "").expect("assemble");
        let ranked: Vec<&'static str> = context
            .pieces
            .iter()
            .filter(|piece| piece.layer == ContextLayer::Retrieval)
            .filter_map(|piece| {
                HAYSTACK
                    .iter()
                    .find(|(_, text)| piece.content.contains(*text))
                    .map(|(id, _)| *id)
            })
            .take(case.top_k)
            .collect();
        if case.vector_only {
            assert!(
                ranked.contains(&case.expected),
                "{}: expected {} in retrieval top {} of {:?}",
                case.name,
                case.expected,
                case.top_k,
                ranked
            );
        } else {
            // The vector-only arm cannot reach this case yet: its LSH bucket
            // is outside the two-flip envelope. When #1441 lands, this fails
            // and the case flips to `vector_only: true`.
            assert!(
                !ranked.contains(&case.expected),
                "{}: the vector-only arm reached {}; the #1441 gap closed — flip `vector_only`",
                case.name,
                case.expected
            );
        }
    }
}

#[test]
fn the_bank_stays_a_haystack_with_near_miss_decoys() {
    assert!(HAYSTACK.len() >= 30, "haystack too small for decoys");
    assert!(CASES.len() >= 6);
    for case in CASES {
        assert!(
            HAYSTACK.iter().any(|(id, _)| *id == case.expected),
            "{}: unknown expected id",
            case.name
        );
        // Every case must have company: two other memories sharing a word with
        // the query. That is what makes the ranking assertion meaningful.
        let words: Vec<String> = case
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let sharing = HAYSTACK
            .iter()
            .filter(|(id, content)| {
                *id != case.expected && {
                    let lower = content.to_lowercase();
                    words.iter().any(|word| lower.contains(word.as_str()))
                }
            })
            .count();
        assert!(
            sharing >= 2,
            "{}: no near-miss decoys share a query word",
            case.name
        );
    }
}
