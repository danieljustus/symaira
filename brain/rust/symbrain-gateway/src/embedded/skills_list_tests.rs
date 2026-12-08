//! Tests of the paged, compact `skills_list` result (#1436).

use serde_json::{Value, json};

use super::{SKILLS_LIST_DEFAULT_LIMIT, list_in};

/// Writes `count` loadable skill bundles into a fresh library root.
fn library(count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("library");
    for index in 0..count {
        let name = format!("probe-skill-{index:03}");
        let root = dir.path().join(&name);
        std::fs::create_dir_all(&root).expect("skill dir");
        std::fs::write(
            root.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Use when the release gate needs an evidence-backed \
                 check of the pinned toolchain and the signed archive inputs.\ncategory: \
                 software-development\nversion: 1.0.{index}\n---\n\n# {name}\n"
            ),
        )
        .expect("SKILL.md");
    }
    dir
}

fn parsed(text: &str) -> Value {
    serde_json::from_str(text).expect("json result")
}

#[test]
fn skills_list_default_call_is_compact_paged_and_bounded() {
    let library = library(120);
    let first_text = list_in(library.path(), &json!({})).expect("skills_list");
    assert!(
        !first_text.contains('\n'),
        "MCP results are compact JSON: {first_text}"
    );
    assert!(
        first_text.len() < 50_000,
        "default skills_list page is {} chars",
        first_text.len()
    );
    let first = parsed(&first_text);
    assert_eq!(
        first["skills"].as_array().unwrap().len(),
        SKILLS_LIST_DEFAULT_LIMIT
    );
    assert_eq!(first["count"], SKILLS_LIST_DEFAULT_LIMIT);
    assert_eq!(first["total"], 120);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["next_cursor"], SKILLS_LIST_DEFAULT_LIMIT.to_string());
    assert_eq!(first["category_counts"]["software-development"], 120);

    let second = parsed(
        &list_in(library.path(), &json!({ "cursor": first["next_cursor"] })).expect("second page"),
    );
    assert_eq!(second["offset"], SKILLS_LIST_DEFAULT_LIMIT);
    assert_eq!(second["count"], SKILLS_LIST_DEFAULT_LIMIT);
    assert_eq!(second["total"], 120);
}

#[test]
fn skills_list_last_page_ends_pagination() {
    let library = library(5);
    let out = parsed(&list_in(library.path(), &json!({ "limit": 3 })).expect("first"));
    assert_eq!(out["count"], 3);
    assert_eq!(out["truncated"], true);
    let last = parsed(&list_in(library.path(), &json!({ "offset": 3, "limit": 3 })).expect("last"));
    assert_eq!(last["count"], 2);
    assert_eq!(last["truncated"], false);
    assert!(last.get("next_cursor").is_none(), "{last}");
}

#[test]
fn skills_list_schema_documents_paging() {
    let tool = crate::embedded::catalog::listed("skills_list");
    let schema: Value = serde_json::from_str(tool.input_schema.as_ref().unwrap().get()).unwrap();
    let properties = schema["properties"].as_object().expect("properties");
    for key in ["cursor", "limit", "offset"] {
        assert!(
            properties.contains_key(key),
            "schema misses {key}: {schema}"
        );
    }
    assert!(
        tool.description.contains("defaults to 50 skills"),
        "description documents the default page: {}",
        tool.description
    );
}

#[test]
fn skills_list_rejects_a_non_numeric_cursor() {
    let library = library(1);
    let error = list_in(library.path(), &json!({ "cursor": "next" })).unwrap_err();
    assert!(error.to_string().contains("cursor"), "{error}");
}
