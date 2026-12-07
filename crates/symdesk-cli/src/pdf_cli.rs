//! `symdesk pdf compress`: a smaller PDF with the same content (desktop#1408).
//!
//! The command did not exist in the Go oracle. It is declared in
//! `assets/cli-additions.json` (docs/rust-port/cli-additions.md) and intercepted
//! before the frozen Cobra front, which would answer `unknown command "pdf"`.
//!
//! The pipeline itself lives in `symdesk_render::compress`; this module only
//! parses the command line, renders the report and never writes in place: the
//! output is a new file, and an existing output needs `--force`.
use std::{ffi::OsString, path::PathBuf, process::ExitCode};

use symdesk_render::compress::{Preset, Report, compress, default_output};

use crate::{emit_error, write_go_json, write_stdout};

/// The preset a run uses when `--preset` is absent.
const DEFAULT_PRESET: &str = "standard";

/// A parsed `symdesk [global flags] pdf [compress] [flags]`.
struct Invocation {
    /// `pdf` was seen: from here on every unknown word is an error of this
    /// command instead of something Cobra should answer.
    pdf: bool,
    /// The `compress` subcommand was named.
    compress: bool,
    input: Option<String>,
    output: Option<String>,
    preset: String,
    dry_run: bool,
    force: bool,
    json: bool,
    output_format: String,
    help: bool,
    /// Positional arguments after `compress`.
    extra: Vec<String>,
}

struct UsageError {
    message: String,
}

/// `Some` when `args` is `symdesk [global flags] pdf ...`; anything else
/// (including a flag Cobra should reject before the command word) stays with
/// Cobra.
fn parse(args: &[OsString]) -> Option<Result<Invocation, UsageError>> {
    let words: Vec<&str> = args
        .iter()
        .skip(1)
        .map(|word| word.to_str())
        .collect::<Option<_>>()?;
    let mut inv = Invocation {
        pdf: false,
        compress: false,
        input: None,
        output: None,
        preset: DEFAULT_PRESET.to_owned(),
        dry_run: false,
        force: false,
        json: false,
        output_format: String::new(),
        help: false,
        extra: Vec::new(),
    };
    let mut terminator = false;
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        index += 1;
        if !terminator && word == "--" {
            terminator = true;
            continue;
        }
        if !terminator && word.starts_with('-') && word != "-" {
            let (name, inline) = match word.split_once('=') {
                Some((name, value)) if word.starts_with("--") => (name, Some(value)),
                _ => (word, None),
            };
            let mut value = || -> Result<String, String> {
                if let Some(value) = inline {
                    return Ok(value.to_owned());
                }
                let next = words
                    .get(index)
                    .ok_or_else(|| format!("flag needs an argument: {name}"))?;
                index += 1;
                Ok((*next).to_owned())
            };
            let boolean = |inline: Option<&str>| -> Result<bool, String> {
                match inline {
                    None | Some("true" | "1" | "t" | "T" | "TRUE" | "True") => Ok(true),
                    Some("false" | "0" | "f" | "F" | "FALSE" | "False") => Ok(false),
                    Some(other) => Err(format!(
                        "invalid argument {other:?} for {name:?} flag: strconv.ParseBool: parsing {other:?}: invalid syntax"
                    )),
                }
            };
            match name {
                "--json" => match boolean(inline) {
                    Ok(on) => inv.json = on,
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "--help" | "-h" => {
                    if !inv.pdf {
                        // `symdesk --help` is Cobra's document, not ours.
                        return None;
                    }
                    match boolean(inline) {
                        Ok(on) => inv.help = on,
                        Err(message) => return Some(Err(UsageError { message })),
                    }
                }
                "--dry-run" => match boolean(inline) {
                    Ok(on) => inv.dry_run = on,
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "--force" => match boolean(inline) {
                    Ok(on) => inv.force = on,
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "--output" => match value() {
                    Ok(text) => inv.output_format = text,
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "--vault" => match value() {
                    Ok(_) => {}
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "--preset" => match value() {
                    Ok(text) => inv.preset = text,
                    Err(message) => return Some(Err(UsageError { message })),
                },
                "-o" | "--out" => match value() {
                    Ok(text) => inv.output = Some(text),
                    Err(message) => return Some(Err(UsageError { message })),
                },
                _ => {
                    if !inv.pdf {
                        return None;
                    }
                    let message = if word.starts_with("--") {
                        format!("unknown flag: {name}")
                    } else {
                        let letter = word.chars().nth(1).unwrap_or('-');
                        format!("unknown shorthand flag: '{letter}' in {word}")
                    };
                    return Some(Err(UsageError { message }));
                }
            }
            continue;
        }
        if !inv.pdf {
            if word == "pdf" {
                inv.pdf = true;
            } else {
                return None;
            }
        } else if !inv.compress {
            if word == "compress" {
                inv.compress = true;
            } else {
                return Some(Err(UsageError {
                    message: format!("unknown command {word:?} for \"symdesk pdf\""),
                }));
            }
        } else {
            inv.extra.push(word.to_owned());
        }
    }
    if !inv.pdf {
        return None;
    }
    if inv.compress && !inv.help {
        match inv.extra.len() {
            0 => {
                return Some(Err(UsageError {
                    message: "accepts 1 arg(s), received 0".to_owned(),
                }));
            }
            1 => inv.input = inv.extra.first().cloned(),
            count => {
                return Some(Err(UsageError {
                    message: format!("accepts 1 arg(s), received {count}"),
                }));
            }
        }
    }
    Some(Ok(inv))
}

/// Runs before `cobra::front`.
pub fn intercept(args: &[OsString]) -> Option<ExitCode> {
    let inv = match parse(args)? {
        Ok(inv) => inv,
        Err(error) => return Some(emit_error(error.message, false)),
    };
    if inv.help || !inv.compress {
        let mut topics = vec!["pdf".to_owned()];
        if inv.compress {
            topics.push("compress".to_owned());
        }
        return Some(
            crate::help_cli::added_help(&topics)
                .expect("the pdf commands are declared in assets/cli-additions.json"),
        );
    }
    let output_format = inv.output_format.as_str();
    if !output_format.is_empty() && !matches!(output_format, "text" | "json" | "yaml") {
        return Some(emit_error(
            format!("invalid --output value {output_format:?} (want text|json|yaml)"),
            false,
        ));
    }
    let json = match output_format {
        "json" => true,
        "text" | "yaml" => false,
        _ => inv.json,
    };
    Some(run(&inv, json).unwrap_or_else(|message| emit_error(message, json)))
}

fn run(inv: &Invocation, json: bool) -> Result<ExitCode, String> {
    let Some(preset) = Preset::parse(&inv.preset) else {
        return Err(format!(
            "invalid --preset value {:?} (want light|standard|strong)",
            inv.preset
        ));
    };
    let input = PathBuf::from(inv.input.as_deref().unwrap_or_default());
    let output = match inv.output.as_deref() {
        Some(output) => PathBuf::from(output),
        None => default_output(&input),
    };
    let report = compress(&input, &output, preset, inv.dry_run, inv.force)?;
    if json {
        return Ok(write_go_json(&report));
    }
    Ok(write_stdout(render(&report)))
}

/// The text report: what the run did (or would do), per category.
fn render(report: &Report) -> String {
    let mode = if report.dry_run { " (dry run)" } else { "" };
    let mut text = format!(
        "{} -> {} (preset {}){}\n",
        report.input, report.output, report.preset, mode
    );
    text.push_str(&format!(
        "  size: {} -> {}{}",
        human_bytes(report.original_bytes),
        human_bytes(report.output_bytes),
        if report.kept_original {
            " (already compact, input left unchanged)".to_owned()
        } else {
            format!(" ({:.1} % smaller)", report.saved_percent())
        }
    ));
    text.push('\n');
    text.push_str(&format!(
        "  images: {} re-encoded, {} skipped, {} saved\n",
        report.images.changed,
        report.images.skipped,
        human_bytes(report.images.saved_bytes)
    ));
    text.push_str(&format!(
        "  streams: {} recompressed, {} saved\n",
        report.streams.changed,
        human_bytes(report.streams.saved_bytes)
    ));
    text.push_str(&format!(
        "  structure: {} objects removed, {} resource entries removed, {} metadata entries removed\n",
        report.objects_removed, report.resources_removed, report.metadata_removed
    ));
    for warning in &report.warnings {
        text.push_str(&format!("  warning: {warning}\n"));
    }
    if report.dry_run {
        text.push_str("  nothing written\n");
    }
    text
}

/// Binary units with one decimal place, as every other size report prints them.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<OsString> {
        std::iter::once("symdesk")
            .chain(words.iter().copied())
            .map(OsString::from)
            .collect()
    }

    #[test]
    fn the_parser_reads_the_documented_flags() {
        let inv = parse(&args(&[
            "--json",
            "pdf",
            "compress",
            "in.pdf",
            "-o",
            "out.pdf",
            "--preset",
            "strong",
            "--dry-run",
        ]))
        .expect("pdf is ours")
        .ok()
        .expect("valid");
        assert!(inv.compress);
        assert!(inv.json);
        assert!(inv.dry_run);
        assert_eq!(inv.input.as_deref(), Some("in.pdf"));
        assert_eq!(inv.output.as_deref(), Some("out.pdf"));
        assert_eq!(inv.preset, "strong");
    }

    #[test]
    fn a_neighbouring_command_stays_with_cobra() {
        assert!(parse(&args(&["ingest", "split", "in.pdf"])).is_none());
        assert!(parse(&args(&["--vault", "/tmp/v", "pdf", "compress", "a.pdf"])).is_some());
    }

    #[test]
    fn compress_needs_exactly_one_input() {
        let error = parse(&args(&["pdf", "compress"]))
            .expect("ours")
            .err()
            .expect("missing input");
        assert_eq!(error.message, "accepts 1 arg(s), received 0");
        let error = parse(&args(&["pdf", "compress", "a.pdf", "b.pdf"]))
            .expect("ours")
            .err()
            .expect("too many");
        assert_eq!(error.message, "accepts 1 arg(s), received 2");
    }

    #[test]
    fn sizes_are_rendered_in_binary_units() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(6 * 1024 * 1024), "6.0 MiB");
    }
}
