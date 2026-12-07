//! `pdf_compress`: `symdesk pdf compress` as an MCP tool (desktop#1408).
//!
//! A declared addition with an inline definition (`assets/tools-additions.json`),
//! listed only with `--allow-write`: it writes a file. The work is the one of
//! the CLI command (`symdesk_render::compress`): same presets, same dry run,
//! same refusal to overwrite an existing output without `force`.
//!
//! Paths are used as given, like the recorded `desk_*` PDF tools: the tool does
//! not widen what an agent can write, and the server is only in write mode when
//! the operator passed `--allow-write`.
use std::path::PathBuf;

use serde_json::Value;
use symdesk_render::compress::{Preset, compress, default_output};

use super::{
    ServerConfig,
    args::{Kind, decode, field},
};

pub(super) const NAME: &str = "pdf_compress";

/// The preset a call uses when it names none, as on the command line.
const DEFAULT_PRESET: &str = "standard";

pub(super) fn call(raw: Option<&str>, _config: &ServerConfig) -> Result<Value, String> {
    let args = decode(
        raw,
        &[
            field("input", "Input", Kind::Str),
            field("output", "Output", Kind::Str),
            field("preset", "Preset", Kind::Str),
            field("dry_run", "DryRun", Kind::Bool),
            field("force", "Force", Kind::Bool),
        ],
    )?;
    let input = args.str("input");
    if input.is_empty() {
        return Err("input is required: the PDF to compress".into());
    }
    let preset_name = match args.str("preset") {
        preset if preset.is_empty() => DEFAULT_PRESET.to_owned(),
        preset => preset,
    };
    let Some(preset) = Preset::parse(&preset_name) else {
        return Err(format!(
            "invalid preset {preset_name:?} (want light|standard|strong)"
        ));
    };
    let input = PathBuf::from(input);
    let output = match args.str("output") {
        output if output.is_empty() => default_output(&input),
        output => PathBuf::from(output),
    };
    let report = compress(
        &input,
        &output,
        preset,
        args.bool("dry_run"),
        args.bool("force"),
    )?;
    serde_json::to_value(&report).map_err(|error| error.to_string())
}
