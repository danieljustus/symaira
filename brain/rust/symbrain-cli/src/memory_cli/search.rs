//! Native memory search contracts.

use super::{
    MEMORY_SEARCH_USAGE, MEMORY_SEARCH_USAGE_ERROR, OsString, OutputFormat, Write, exit, flags,
    open_store, table_content,
};
use symbrain_core::go_time;

pub(super) fn run_search(
    args: &[OsString],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    format: OutputFormat,
) -> u8 {
    if flags::has_help(args) {
        let _ = write!(stdout, "{MEMORY_SEARCH_USAGE}");
        return exit::OK;
    }
    let Ok(parsed) = flags::parse(args, "search", stderr) else {
        return exit::USAGE;
    };
    let mut limit = parsed.limit;
    let scope = parsed.text("scope");
    if parsed.positional.len() != 1 {
        let _ = write!(stderr, "{MEMORY_SEARCH_USAGE_ERROR}");
        return exit::USAGE;
    }
    let query = flags::go_string(&flags::bytes(&parsed.positional[0]));
    if query.is_empty() {
        let _ = writeln!(stderr, "symbrain memory search: query is required");
        return exit::USAGE;
    }
    if limit <= 0 {
        limit = 5;
    }

    let store = match open_store(stderr, "search", Some(&parsed.raw("db"))) {
        Ok(store) => store,
        Err(code) => return code,
    };

    let config = super::config::load();
    // `search.temporal_extraction_enabled` turns a recognised expression in the
    // query into the `created_at` window the search runs in (#1429).
    let window = extraction_window(config, &query);
    let embedding =
        symbrain_memory::EmbeddingGenerator::new(&config.ollama_url, &config.ollama_model)
            .generate(&query);
    let requested_limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let ranked = rank(
        &store,
        &embedding,
        scope.as_str(),
        requested_limit,
        config.prefilter,
        window,
    );
    let mut hits = match ranked {
        Ok(hits) => hits,
        Err(err) => {
            let _ = writeln!(stderr, "symbrain memory search: search memories: {err}");
            return exit::GENERIC;
        }
    };
    merge_lexical_fallback(
        &store,
        &query,
        scope.as_str(),
        requested_limit,
        window,
        &embedding.source,
        &mut hits,
    );
    mark_conflicts(&store, &mut hits);
    // The shipped CLI redacts at the response boundary, on top of the
    // write-time redaction.
    for hit in &mut hits {
        hit.redact();
    }

    match format {
        OutputFormat::Json => {
            let rendered = hits
                .iter()
                .map(symbrain_memory::SearchHit::to_go_json)
                .collect::<Vec<_>>()
                .join(",");
            let _ = writeln!(stdout, "{}", escape_html(&format!("[{rendered}]")));
        }
        OutputFormat::Table => {
            if hits.is_empty() {
                let _ = writeln!(stdout, "No relevant memories found.");
            } else {
                let _ = writeln!(stdout, "SCORE\tID\tSCOPE\tCREATED\tCONTENT");
                for hit in &hits {
                    super::read::write_row(
                        stdout,
                        &[
                            &format!("{:.6}", f64::from(hit.score)),
                            &hit.memory.id,
                            &hit.memory.scope,
                            &hit.memory.created_at_seconds(),
                            &table_content(&hit.memory.content),
                        ],
                    );
                }
                for hit in &hits {
                    if let Some(conflict) = &hit.conflict {
                        let _ = writeln!(
                            stdout,
                            "CONFLICT\t{}\t{}\tpending\t{:.4}",
                            hit.memory.id, conflict.with, conflict.similarity
                        );
                    }
                }
            }
        }
    }

    exit::OK
}

/// Fills the page from the lexical arm when the hash-fallback vector alone left
/// it short and another embedding space exists, honouring the extracted window
/// (#1429).
fn merge_lexical_fallback(
    store: &symbrain_memory::Store,
    query: &str,
    scope: &str,
    requested_limit: usize,
    window: Option<symbrain_memory::temporal::TimeWindow>,
    embedding_source: &str,
    hits: &mut Vec<symbrain_memory::SearchHit>,
) {
    if embedding_source != symbrain_memory::HASH_FALLBACK_SOURCE
        || hits.len() >= requested_limit
        || !store
            .has_other_embedding_space(scope, embedding_source)
            .unwrap_or(false)
    {
        return;
    }
    let Ok(lexical) = store.search_lexical_cli(query, scope, requested_limit) else {
        return;
    };
    for fallback in lexical {
        if hits.len() >= requested_limit {
            break;
        }
        let in_window = window.is_none_or(|window| {
            fallback
                .memory
                .created_at
                .is_none_or(|created| window.contains(created.to_offset(time::UtcOffset::UTC)))
        });
        if in_window
            && !hits
                .iter()
                .any(|existing| existing.memory.id == fallback.memory.id)
        {
            hits.push(fallback);
        }
    }
}

/// Flags memories whose write produced an unresolved conflict, so a reader
/// never sees one side without the marker (#1437).
fn mark_conflicts(store: &symbrain_memory::Store, hits: &mut [symbrain_memory::SearchHit]) {
    let ids: Vec<String> = hits.iter().map(|hit| hit.memory.id.clone()).collect();
    let Ok(markers) = store.pending_conflicts_for(&ids) else {
        return;
    };
    for hit in hits {
        hit.conflict = markers.get(&hit.memory.id).cloned();
    }
}

/// The `created_at` window the query constrains, when
/// `search.temporal_extraction_enabled` is on and the query carries a
/// recognised expression (#1429).
fn extraction_window(
    config: &super::config::Config,
    query: &str,
) -> Option<symbrain_memory::temporal::TimeWindow> {
    if !config.temporal_extraction {
        return None;
    }
    symbrain_memory::temporal::extract(query, go_time::now()).map(|found| found.window)
}

/// The ranked search, restricted to `window` when one was extracted (#1429).
fn rank(
    store: &symbrain_memory::Store,
    embedding: &symbrain_memory::GeneratedEmbedding,
    scope: &str,
    limit: usize,
    prefilter: bool,
    window: Option<symbrain_memory::temporal::TimeWindow>,
) -> Result<Vec<symbrain_memory::SearchHit>, symbrain_memory::StoreError> {
    window.map_or_else(
        || {
            store.search_ranked_prefiltered(
                &embedding.vector,
                &embedding.source,
                scope,
                limit,
                prefilter,
            )
        },
        |window| {
            store.search_ranked_windowed(
                &embedding.vector,
                &embedding.source,
                scope,
                limit,
                prefilter,
                window,
            )
        },
    )
}

/// Escapes `&`, `<`, `>` and the two JavaScript line separators the way Go's
/// `json.Encoder` does by default.
pub(super) fn escape_html(json: &str) -> String {
    json.replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
