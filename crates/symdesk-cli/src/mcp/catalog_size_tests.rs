//! Size gate for the `tools/list` catalog `symdesk mcp` serves (#1415).
//!
//! Every MCP client loads the whole catalog into the model context once per
//! session, so its size is a fixed cost that must not grow silently. The
//! committed records hold the tool count and byte length per mode; the gate
//! fails on a different tool count or more than 10 % byte drift. Regenerate the
//! records after an intended catalog change with `make update-mcp-catalog`.

use std::path::Path;

use symaira_core_mcp::catalog_gate::{McpCatalogSize, assert_mcp_catalog_size};

const REGENERATE: &str = "make update-mcp-catalog";

fn gate(allow_write: bool, record: &[u8], file: &str) {
    let catalog =
        super::additions::tools_list(allow_write).expect("compose the tools/list catalog");
    if std::env::var_os("SYMAIRA_UPDATE_MCP_CATALOG").is_some() {
        let size = McpCatalogSize::measure(catalog.as_bytes()).expect("measure the catalog");
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets")
            .join(file);
        let text = serde_json::to_string_pretty(&size).expect("serialize the size record");
        std::fs::write(&path, format!("{text}\n")).expect("write the size record");
        return;
    }
    assert_mcp_catalog_size(catalog.as_bytes(), record, REGENERATE);
}

#[test]
fn read_only_catalog_matches_its_size_record() {
    gate(
        false,
        include_bytes!("../../assets/mcp-catalog.read-only.json"),
        "mcp-catalog.read-only.json",
    );
}

#[test]
fn read_write_catalog_matches_its_size_record() {
    gate(
        true,
        include_bytes!("../../assets/mcp-catalog.read-write.json"),
        "mcp-catalog.read-write.json",
    );
}
