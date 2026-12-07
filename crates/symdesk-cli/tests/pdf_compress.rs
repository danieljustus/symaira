//! `symdesk pdf compress` through the real binary: the documented flags, the
//! dry run, the refusal to overwrite, and the help documents (desktop#1408).
//!
//! The PDF is built in the test, byte by byte, so no binary fixture is needed.
#[path = "../../test-support/process_env.rs"]
mod process_env;
use process_env::IsolatedEnvironment;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};

struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "symdesk-pdf-cli-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("sandbox");
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_symdesk"))
            .current_dir(&self.root)
            .isolated_env()
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("TMPDIR", self.root.join("tmp"))
            .args(args)
            .output()
            .expect("run symdesk")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A one-page PDF with a highly compressible content stream, written by hand so
/// the cross-reference offsets are exact.
fn minimal_pdf(path: &Path) {
    let mut content = String::from("BT /F1 12 Tf 72 760 Td\n");
    for line in 0..400 {
        content.push_str(&format!(
            "(Line {line} of the compression sample) Tj 0 -12 Td\n"
        ));
    }
    content.push_str("ET");
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        "<</Type/Pages/Count 1/Kids[3 0 R]>>".to_owned(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Resources<</Font<</F1 5 0 R>>>>/Contents 4 0 R>>".to_owned(),
        format!(
            "<</Length {}>>\nstream\n{}\nendstream",
            content.len(),
            content
        ),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_owned(),
    ];
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{body}\nendobj\n", index + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    pdf.push_str("0000000000 65535 f \n");
    for offset in &offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    fs::write(path, pdf).expect("write the sample PDF");
}

#[test]
fn a_dry_run_reports_the_expected_size_without_writing() {
    let sandbox = Sandbox::new("dry-run");
    let input = sandbox.path("sample.pdf");
    let output = sandbox.path("sample-small.pdf");
    minimal_pdf(&input);
    let original = fs::read(&input).expect("input");

    let run = sandbox.run(&[
        "pdf",
        "compress",
        input.to_str().expect("utf8"),
        "-o",
        output.to_str().expect("utf8"),
        "--dry-run",
    ]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let text = stdout(&run);
    assert!(text.contains("(dry run)"), "{text}");
    assert!(text.contains("nothing written"), "{text}");
    assert!(text.contains("smaller"), "{text}");
    assert!(!output.exists(), "the dry run created the output");
    assert_eq!(fs::read(&input).expect("input"), original);
}

#[test]
fn a_real_run_writes_a_smaller_pdf_and_reports_json() {
    let sandbox = Sandbox::new("write");
    let input = sandbox.path("sample.pdf");
    let output = sandbox.path("small.pdf");
    minimal_pdf(&input);
    let original = fs::metadata(&input).expect("input").len();

    let run = sandbox.run(&[
        "--json",
        "pdf",
        "compress",
        input.to_str().expect("utf8"),
        "-o",
        output.to_str().expect("utf8"),
        "--preset",
        "strong",
    ]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    let value: serde_json::Value = serde_json::from_slice(&run.stdout).expect("one JSON document");
    assert_eq!(value["preset"], "strong");
    assert_eq!(value["dry_run"], false);
    assert_eq!(value["original_bytes"], original);
    assert_eq!(
        value["output_bytes"],
        fs::metadata(&output).expect("output").len()
    );
    assert!(value["output_bytes"].as_u64().expect("size") < original);
    assert_eq!(value["kept_original"], false);

    // The written file is still a PDF and the input is untouched.
    let written = fs::read(&output).expect("output");
    assert!(written.starts_with(b"%PDF-"));
    assert_eq!(fs::metadata(&input).expect("input").len(), original);
}

#[test]
fn an_existing_output_needs_force() {
    let sandbox = Sandbox::new("overwrite");
    let input = sandbox.path("sample.pdf");
    let output = sandbox.path("taken.pdf");
    minimal_pdf(&input);
    fs::write(&output, b"sentinel").expect("sentinel");

    let refused = sandbox.run(&[
        "pdf",
        "compress",
        input.to_str().expect("utf8"),
        "-o",
        output.to_str().expect("utf8"),
    ]);
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr(&refused).contains("already exists"),
        "{}",
        stderr(&refused)
    );
    assert_eq!(fs::read(&output).expect("sentinel"), b"sentinel");

    let forced = sandbox.run(&[
        "pdf",
        "compress",
        input.to_str().expect("utf8"),
        "-o",
        output.to_str().expect("utf8"),
        "--force",
    ]);
    assert_eq!(forced.status.code(), Some(0), "{}", stderr(&forced));
    assert!(fs::read(&output).expect("output").starts_with(b"%PDF-"));
}

#[test]
fn the_input_is_never_the_output() {
    let sandbox = Sandbox::new("in-place");
    let input = sandbox.path("sample.pdf");
    minimal_pdf(&input);
    let before = fs::read(&input).expect("input");
    let run = sandbox.run(&[
        "pdf",
        "compress",
        input.to_str().expect("utf8"),
        "-o",
        input.to_str().expect("utf8"),
        "--force",
    ]);
    assert_eq!(run.status.code(), Some(1));
    assert!(
        stderr(&run).contains("refusing to overwrite the input"),
        "{}",
        stderr(&run)
    );
    assert_eq!(fs::read(&input).expect("input"), before);
}

#[test]
fn without_output_the_default_name_is_used() {
    let sandbox = Sandbox::new("default");
    let input = sandbox.path("report.pdf");
    minimal_pdf(&input);
    let run = sandbox.run(&["pdf", "compress", "report.pdf"]);
    assert_eq!(run.status.code(), Some(0), "{}", stderr(&run));
    assert!(sandbox.path("report-compressed.pdf").exists());
}

#[test]
fn usage_errors_are_named() {
    let sandbox = Sandbox::new("errors");
    let input = sandbox.path("notes.txt");
    fs::write(&input, b"not a pdf").expect("input");

    let missing = sandbox.run(&["pdf", "compress"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("accepts 1 arg(s), received 0"));

    let unknown = sandbox.run(&["pdf", "frobnicate"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).contains("unknown command"));

    let preset = sandbox.run(&["pdf", "compress", "sample.pdf", "--preset", "maximum"]);
    assert_eq!(preset.status.code(), Some(1));
    assert!(stderr(&preset).contains("invalid --preset value"));

    let not_pdf = sandbox.run(&["pdf", "compress", input.to_str().expect("utf8")]);
    assert_eq!(not_pdf.status.code(), Some(1));
    assert!(stderr(&not_pdf).contains("not a PDF file"));
}

#[test]
fn the_help_documents_are_the_declared_additions() {
    let sandbox = Sandbox::new("help");
    let pdf_help = sandbox.run(&["pdf", "--help"]);
    assert_eq!(pdf_help.status.code(), Some(0));
    assert!(stdout(&pdf_help).contains("symdesk pdf <command> [flags]"));
    assert!(stdout(&pdf_help).contains("  compress    Compress a PDF into a new file"));

    let compress_help = sandbox.run(&["pdf", "compress", "--help"]);
    assert_eq!(compress_help.status.code(), Some(0));
    assert_eq!(
        stdout(&compress_help),
        stdout(&sandbox.run(&["help", "pdf", "compress"]))
    );
    assert!(stdout(&compress_help).contains("symdesk pdf compress <input> [flags]"));

    // The group help and the added subcommand are reachable through `help`.
    assert_eq!(stdout(&pdf_help), stdout(&sandbox.run(&["help", "pdf"])));

    // The root document lists the command in the Document group.
    let root = sandbox.run(&["--help"]);
    assert_eq!(root.status.code(), Some(0));
    assert!(
        stdout(&root).contains("  pdf         Compress PDFs without changing their content"),
        "{}",
        stdout(&root)
    );
}

/// The MCP tool is the same pipeline: `tools/call` answers the report, and its
/// dry run leaves the disk alone.
#[test]
fn the_mcp_tool_reports_the_same_pipeline_and_its_dry_run_writes_nothing() {
    use std::{io::Write, process::Stdio};

    let sandbox = Sandbox::new("mcp");
    let vault = sandbox.path("vault");
    fs::create_dir_all(&vault).expect("vault");
    let input = sandbox.path("scan.pdf");
    let output = sandbox.path("scan-small.pdf");
    minimal_pdf(&input);
    let original = fs::metadata(&input).expect("input").len();

    let call = |arguments: String| {
        let request = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"pdf\",\"method\":\"tools/call\",\"params\":{{\"name\":\"pdf_compress\",\"arguments\":{arguments}}}}}\n"
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_symdesk"))
            .current_dir(&sandbox.root)
            .isolated_env()
            .env("HOME", sandbox.root.join("home"))
            .env("XDG_CONFIG_HOME", sandbox.root.join("config"))
            .env("XDG_DATA_HOME", sandbox.root.join("data"))
            .env("XDG_CACHE_HOME", sandbox.root.join("cache"))
            .env("TMPDIR", sandbox.root.join("tmp"))
            .args([
                "--vault",
                vault.to_str().expect("utf8"),
                "mcp",
                "--allow-write",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start symdesk mcp");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(request.as_bytes())
            .expect("send the call");
        child.wait_with_output().expect("mcp output")
    };

    let dry = call(format!(
        "{{\"input\":\"{}\",\"output\":\"{}\",\"dry_run\":true}}",
        input.display(),
        output.display()
    ));
    assert_eq!(dry.status.code(), Some(0), "{}", stderr(&dry));
    let report: serde_json::Value =
        serde_json::from_str(stdout(&dry).trim()).expect("one JSON-RPC response");
    let text = report["result"]["content"][0]["text"]
        .as_str()
        .expect("the report as text");
    let report: serde_json::Value = serde_json::from_str(text).expect("report JSON");
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["original_bytes"], original);
    assert!(!output.exists(), "a dry run writes nothing");

    let real = call(format!(
        "{{\"input\":\"{}\",\"output\":\"{}\",\"preset\":\"strong\"}}",
        input.display(),
        output.display()
    ));
    assert_eq!(real.status.code(), Some(0), "{}", stderr(&real));
    let envelope: serde_json::Value =
        serde_json::from_str(stdout(&real).trim()).expect("one JSON-RPC response");
    let text = envelope["result"]["content"][0]["text"]
        .as_str()
        .expect("the report as text");
    let report: serde_json::Value = serde_json::from_str(text).expect("report JSON");
    assert_eq!(report["preset"], "strong");
    assert_eq!(
        report["output_bytes"],
        fs::metadata(&output).expect("output").len()
    );
    assert!(report["output_bytes"].as_u64().expect("size") < original);
    assert!(fs::read(&output).expect("output").starts_with(b"%PDF-"));
    assert_eq!(fs::metadata(&input).expect("input").len(), original);
}
