// SPDX-License-Identifier: MIT OR Apache-2.0
//! Integration tests for the stichos CLI.
//!
//! These tests verify:
//! - `apply` subcommand exists (Phase 2 Wave E)
//! - Help output contains all expected commands
//! - JSON output is valid for inspect, diff, doctor
//! - Transport validation on serve
//! - Server startup for stdio/HTTP modes
//! - Exit codes

use std::io::Write;
use std::process::Command;

/// Run the CLI with the given arguments and return (exit_code, stdout, stderr).
fn run_stichos(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .output()
        .expect("failed to run stichos");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

/// Run the CLI with stdio input and return (exit_code, stdout, stderr).
fn run_stichos_with_stdin(args: &[&str], stdin: &[u8]) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("failed to spawn stichos");

    {
        let stdin_handle = child.stdin.as_mut().expect("failed to get stdin");
        stdin_handle
            .write_all(stdin)
            .expect("failed to write to stdin");
    }

    let output = child.wait_with_output().expect("failed to wait on child");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

/// `apply` MUST be a subcommand (Phase 2 Wave E).
#[test]
fn test_apply_command() {
    let (_code, stdout, stderr) = run_stichos(&["--help"]);
    let output = format!("{}{}", stdout, stderr);
    assert!(
        output.contains("apply"),
        "apply must be a CLI verb in Phase 2 Wave E"
    );
}

/// Help output lists all 6 expected commands including apply.
#[test]
fn test_help_snapshot() {
    let (code, stdout, stderr) = run_stichos(&["--help"]);
    let output = format!("{}{}", stdout, stderr);
    assert_eq!(code, 0);
    assert!(output.contains("inspect"));
    assert!(output.contains("render"));
    assert!(output.contains("diff"));
    assert!(output.contains("doctor"));
    assert!(output.contains("serve"));
    assert!(output.contains("apply"));
}

/// B4 (workplan 2026-12-30): `revisions accept/reject` stderr names the
/// `<stem>.revised.<ext>` sidecar instead of implying the edits landed "in"
/// the input file (report 04 §5 #19 — the input file is never touched).
#[test]
fn test_revisions_message_names_sidecar() {
    let corpus = format!(
        "{}/../../corpus/blobs/revision-insert-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    assert!(
        std::path::Path::new(&corpus).exists(),
        "corpus fixture missing: {corpus}"
    );
    // Work on a temp copy so the sidecar can never pollute the corpus.
    let tmp_dir = std::env::temp_dir().join(format!(
        "stichos-b4-revisions-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let work = tmp_dir.join("revision-insert-docx-001.docx");
    std::fs::copy(&corpus, &work).unwrap();

    // The bulk accept (`--all`) is policy-denied by default, so the message
    // test targets the id-filtered path: read the revision id from `list`
    // and accept exactly that revision (the W3/C11 semantics the audit item
    // exercised).
    let (code, stdout, _stderr) =
        run_stichos(&["revisions", "list", "--path", work.to_str().unwrap()]);
    assert_eq!(code, 0, "list must succeed");
    let listed: serde_json::Value =
        serde_json::from_str(&stdout).expect("revisions list must be valid JSON");
    let rev_id = listed["revisions"][0]["id"].as_str().unwrap().to_string();

    let (code, _stdout, stderr) = run_stichos(&[
        "revisions",
        "accept",
        "--path",
        work.to_str().unwrap(),
        "--ids",
        &rev_id,
    ]);
    assert_eq!(code, 0, "accept must succeed: {stderr}");
    assert!(
        !stderr.contains(" accepted in "),
        "the misleading 'accepted in <orig>' wording must be gone: {stderr}"
    );
    assert!(
        stderr.contains("revision-insert-docx-001.revised.docx"),
        "the message must name the sidecar: {stderr}"
    );
    assert!(stderr.contains("input file untouched"), "{stderr}");
    assert!(stderr.contains("1 revision(s) accepted"), "{stderr}");
    assert!(work.exists(), "the input file must stay in place");
    let sidecar = tmp_dir.join("revision-insert-docx-001.revised.docx");
    assert!(sidecar.exists(), "the sidecar must exist");
    let sidecar_bytes = std::fs::read(&sidecar).unwrap();
    assert!(
        sidecar_bytes.starts_with(b"PK"),
        "the sidecar must be a real package, got {} bytes",
        sidecar_bytes.len()
    );

    let (code, _stdout, stderr) = run_stichos(&[
        "revisions",
        "reject",
        "--path",
        work.to_str().unwrap(),
        "--ids",
        &rev_id,
    ]);
    assert_eq!(code, 0, "reject must succeed: {stderr}");
    assert!(
        stderr.contains("revision-insert-docx-001.revised.docx"),
        "the reject message must name the sidecar: {stderr}"
    );
    assert!(stderr.contains("input file untouched"), "{stderr}");

    std::fs::remove_dir_all(&tmp_dir).unwrap();
}

/// `inspect --json` outputs valid JSON with tool/status fields.
#[test]
fn test_inspect_json() {
    // Use a corpus file that exists
    let corpus_path = format!(
        "{}/../../corpus/blobs/cjk-text-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    let (code, stdout, _stderr) = run_stichos(&["inspect", &corpus_path, "--json"]);
    assert_eq!(code, 0, "inspect should succeed with valid docx");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("inspect --json did not produce valid JSON");
    // Verify required fields per P1-48 contract
    assert_eq!(parsed["tool"].as_str().unwrap(), "inspect_document");
    assert!(parsed["path"].is_string());
    assert_eq!(
        parsed["ir_version"].as_str().unwrap(),
        gp_core::ir::IR_VERSION
    );
    assert!(parsed["document_type"].is_string());
    assert!(parsed["structure"].is_object());
    // C14 context budget: default summary inspect samples element IDs (element_ids_sample).
    assert!(parsed["element_ids_sample"].is_array());
    assert!(parsed["total_elements"].is_number());
    assert!(parsed["coordinates"].is_array());
    assert!(parsed["fidelity_budget"].is_object());

    // C2 contract: element IDs must have kind/path/id
    for entry in parsed["element_ids_sample"].as_array().unwrap() {
        assert!(entry["kind"].is_string(), "Missing kind in: {}", entry);
        assert!(entry["path"].is_string(), "Missing path in: {}", entry);
        assert!(entry["id"].is_string(), "Missing id in: {}", entry);
    }

    // C4 contract: fidelity_budget must be present
    assert!(parsed["fidelity_budget"]["confidence"].is_number());
}

/// `inspect` without `--json` outputs text to stderr.
#[test]
fn test_inspect_text() {
    // Use a corpus file that exists
    let corpus_path = format!(
        "{}/../../corpus/blobs/cjk-text-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    let (code, _stdout, stderr) = run_stichos(&["inspect", &corpus_path]);
    assert_eq!(code, 0, "inspect should succeed with valid docx");
    assert!(
        stderr.contains("inspect_document") || stderr.contains("elements"),
        "inspect text output should contain tool name or element count: {}",
        stderr
    );
}

/// `doctor --json` includes chromium and typst versions in system info.
#[test]
fn test_doctor_system_info_versions() {
    let (code, stdout, _stderr) = run_stichos(&["doctor", "--json"]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("doctor --json did not produce valid JSON");
    // system info should include the new engine version fields
    assert!(
        parsed["system"]["chromium_version"].is_null()
            || parsed["system"]["chromium_version"].is_string(),
        "chromium_version should be null or string, got: {}",
        parsed["system"]["chromium_version"]
    );
    assert!(
        parsed["system"]["pandoc_version"].is_null()
            || parsed["system"]["pandoc_version"].is_string(),
        "pandoc_version should be null or string, got: {}",
        parsed["system"]["pandoc_version"]
    );
    assert!(
        parsed["system"]["typst_version"].is_null()
            || parsed["system"]["typst_version"].is_string(),
        "typst_version should be null or string, got: {}",
        parsed["system"]["typst_version"]
    );
}

/// `doctor --json` outputs valid JSON with engines and system info.
#[test]
fn test_doctor_json() {
    let (code, stdout, _stderr) = run_stichos(&["doctor", "--json"]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("doctor --json did not produce valid JSON");
    // engines is an array of engine capability entries
    assert!(parsed["engines"].is_array());
    assert!(!parsed["engines"].as_array().unwrap().is_empty());
    // Each engine has id, version, available, capabilities
    let engines = parsed["engines"].as_array().unwrap();
    let first = &engines[0];
    assert!(first["id"].is_string());
    assert!(first["available"].is_boolean());
    assert!(first["capabilities"].is_array());
    // system info present
    assert!(parsed["system"].is_object());
    assert!(parsed["fonts"].is_object());
}

/// `diff --json` outputs valid JSON with IR structural diff.
#[test]
fn test_diff_json() {
    let corpus_path = format!(
        "{}/../../corpus/blobs/cjk-text-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    // Diff a file with itself — should be identical
    let (code, stdout, _stderr) = run_stichos(&["diff", &corpus_path, &corpus_path, "--json"]);
    assert_eq!(code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("diff --json did not produce valid JSON");
    assert_eq!(parsed["tool"].as_str().unwrap(), "diff_documents");
    assert!(parsed["path_a"].is_string());
    assert!(parsed["path_b"].is_string());
    assert!(parsed["ir_diff"].is_object());
    assert!(parsed["ir_diff"]["identical"].as_bool().unwrap());
    assert_eq!(parsed["ir_diff"]["totalOperations"].as_u64().unwrap(), 0);
}

/// `serve --transport stdio` starts the MCP server and exits on EOF.
#[test]
fn test_serve_stdio() {
    // Pipe empty stdin — server prints startup message then exits on EOF
    let (code, _stdout, stderr) = run_stichos_with_stdin(&["serve", "--transport", "stdio"], &[]);
    assert_eq!(code, 0, "stdio server should start and exit cleanly on EOF");
    assert!(
        stderr.contains("stdio"),
        "should mention stdio mode: {}",
        stderr
    );
    assert!(
        stderr.contains("MCP server"),
        "should start MCP server: {}",
        stderr
    );
}

/// `serve --transport unknown` exits with code 1 and error message.
#[test]
fn test_serve_invalid_transport() {
    let (code, _stdout, stderr) = run_stichos(&["serve", "--transport", "unknown"]);
    assert_eq!(code, 1);
    assert!(
        stderr.contains("unknown transport"),
        "error message should mention unknown transport: {}",
        stderr
    );
}

/// `serve --transport invalid` exits with code 1.
#[test]
fn test_exit_code_error() {
    let (code, _stdout, _stderr) = run_stichos(&["serve", "--transport", "invalid"]);
    assert_eq!(code, 1);
}

/// A successful command exits 0.
#[test]
fn test_exit_code_success() {
    let (code, _stdout, _stderr) = run_stichos(&["doctor"]);
    assert_eq!(code, 0);
}

/// A1 (audit V4): the edit-sugar no-op class.  `edit --kind cell` with an
/// element id that matches no cell must report `accepted=false` plus a
/// registry diagnostic (OOX-E-081) — never the pre-A1 silent
/// `accepted=true` on an unchanged file with no sidecar written.
#[test]
fn test_edit_cell_unmatched_id_refused() {
    let corpus = format!(
        "{}/../../corpus/blobs/cjk-text-xlsx-001.xlsx",
        env!("CARGO_MANIFEST_DIR")
    );
    assert!(
        std::path::Path::new(&corpus).exists(),
        "corpus fixture missing: {corpus}"
    );
    // Work on a temp copy so a stray sidecar could never pollute the corpus.
    let tmp_dir = std::env::temp_dir().join(format!(
        "stichos-a1-edit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let work = tmp_dir.join("edit-probe.xlsx");
    std::fs::copy(&corpus, &work).unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "cell",
        "--element-id",
        "ZZ99_NOT_A_CELL",
        "--new-text",
        "a1-probe",
        "--apply",
        "--json",
        work.to_str().unwrap(),
    ]);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    // Wave E3 (defect H3): a refusal now exits 1 in JSON mode too — the
    // envelope is still printed on stdout, but the exit code signals it.
    assert_eq!(
        code, 1,
        "edit must exit 1 on refusal (Wave E3) and report it in JSON; stderr: {stderr}"
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("edit --json did not produce valid JSON");
    assert_eq!(
        parsed["accepted"],
        serde_json::Value::Bool(false),
        "unmatched cell id must not be accepted: {stdout}"
    );
    assert_eq!(
        parsed["success"],
        serde_json::Value::Bool(false),
        "refused edit must report success=false: {stdout}"
    );
    let diags = parsed["diagnostics"]
        .as_array()
        .expect("diagnostics must be an array");
    assert!(
        diags.iter().any(|d| d["code"] == "OOX-E-081"),
        "expected OOX-E-081 in diagnostics: {diags:?}"
    );
    assert!(
        parsed["output_path"].is_null(),
        "refused edit must not write an output path: {stdout}"
    );
}

/// Wave A4 (audit V3): the lead's probe shape — `edit --kind comment` WITHOUT
/// `--json`.  A bogus anchor must exit non-zero with the registry diagnostic
/// on stderr (the pre-A4 sugar hard-bailed; the envelope must never be
/// silently swallowed), and write no sidecar.
#[test]
fn test_edit_comment_nonjson_refusal_exits_nonzero() {
    let corpus = format!(
        "{}/../../corpus/blobs/comments-annotations-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    assert!(
        std::path::Path::new(&corpus).exists(),
        "corpus fixture missing: {corpus}"
    );
    let tmp_dir = std::env::temp_dir().join(format!(
        "stichos-a4-edit-neg-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let work = tmp_dir.join("neg.docx");
    std::fs::copy(&corpus, &work).unwrap();

    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        "--element-id",
        "para:99",
        "--new-text",
        "orphan",
        "--apply",
        work.to_str().unwrap(),
    ]);
    assert_eq!(code, 1, "non-JSON refusal must exit non-zero: {stderr}");
    assert!(
        stderr.contains("OOX-E-081"),
        "stderr must carry the registry code: {stderr}"
    );
    assert!(
        !tmp_dir.join("neg.edited.docx").exists(),
        "refused comment edit must not write a sidecar"
    );
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Wave A4 (audit V3): the success leg of the lead's probe — non-JSON mode
/// exits 0, names the sidecar on stderr, and the sidecar is a real package
/// (comments part present).
#[test]
fn test_edit_comment_nonjson_success_names_sidecar() {
    let corpus = format!(
        "{}/../../corpus/blobs/comments-annotations-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    );
    let tmp_dir = std::env::temp_dir().join(format!(
        "stichos-a4-edit-pos-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let work = tmp_dir.join("pos.docx");
    std::fs::copy(&corpus, &work).unwrap();

    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        "--element-id",
        "para:0",
        "--new-text",
        "a4 non-json probe",
        "--apply",
        work.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "successful comment edit must exit 0: {stderr}");
    let sidecar = tmp_dir.join("pos.edited.docx");
    assert!(
        sidecar.exists(),
        "sidecar must be written; stderr: {stderr}"
    );
    assert!(
        stderr.contains("pos.edited.docx"),
        "non-JSON success must name the sidecar: {stderr}"
    );
    // The sidecar is a valid OPC zip carrying the comments part.
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&sidecar).unwrap()).unwrap();
    assert!(
        zip.by_name("word/comments.xml").is_ok(),
        "sidecar must carry word/comments.xml"
    );
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
