// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wave E3 integration tests: refusal EXIT CODES for the `apply` and `edit`
//! verbs (defect H3, INV-2).  A refused operation must exit **1 in BOTH
//! plain and JSON modes** — before E3 both verbs exited 0 on refusals, so
//! scripted consumers checking `$?` missed them.
//!
//! Refusal predicates under test (crates/cli/src/main.rs):
//! - `apply`: `success` explicitly false OR `accepted` explicitly false
//!   (a missing key is NOT a refusal).  Covers executor refusals
//!   (accepted=false), the E1 unknown-field refusals (GP-E-012, no `status`
//!   key) and the degenerate accepted-but-empty-output case.
//! - `edit`: the same plus `status == "error"` (the comment route's
//!   envelope shape) — ONE predicate for every sugar refusal shape.
//!
//! Unchanged contract (non-regression legs below): successful
//! applies/edits exit 0; malformed ops JSON exits 1 via the anyhow error
//! path; the MCP serve path has no exit-code dimension.
//!
//! Wave E4 (defect H4) semantic flip — previews now run the REAL executor,
//! so a dry-run PREVIEW of a would-refuse op REFUSES in the preview and
//! exits 1 with the refusal envelope (the pre-E4 preview never ran the
//! executor, so it vacuously accepted everything — the "preview
//! undercounts" dishonesty).  See `test_dry_run_preview_of_would_refuse_op_
//! exits_1` below; previews of ops that really apply still exit 0
//! (preview_truth_e4.rs).
//!
//! Fixtures: committed corpus blobs (real, loadable Office/PDF files),
//! copied into a tempdir so sidecar assertions can scan the fixture dir.

use std::process::Command;

fn run_stichos(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .output()
        .expect("failed to run stichos");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

/// Copy a committed corpus blob into `dir` under the same file name.
fn corpus_fixture(dir: &std::path::Path, name: &str) -> String {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../corpus/blobs")
        .join(name);
    let dst = dir.join(name);
    std::fs::copy(&src, &dst)
        .unwrap_or_else(|e| panic!("failed to copy corpus fixture {}: {}", src.display(), e));
    dst.to_str().unwrap().to_string()
}

/// Does any diagnostic in the envelope carry `code`?
fn has_code(envelope: &serde_json::Value, code: &str) -> bool {
    envelope["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["code"].as_str() == Some(code))
}

/// Assert the JSON-mode refusal contract: exit 1, stdout is a JSON envelope
/// carrying the refusal signal (`success`/`accepted` explicitly false or
/// `status:"error"`) and the expected diagnostic `code`.
fn assert_json_refusal(
    code: i32,
    stdout: &str,
    stderr: &str,
    expected_diag: &str,
    ctx: &str,
) -> serde_json::Value {
    assert_eq!(
        code, 1,
        "{ctx}: JSON-mode refusal must exit 1; stderr: {stderr}"
    );
    let envelope: serde_json::Value = serde_json::from_str(stdout)
        .unwrap_or_else(|e| panic!("{ctx}: stdout must be a JSON envelope ({e}): {stdout}"));
    let refused = envelope["success"].as_bool() == Some(false)
        || envelope["accepted"].as_bool() == Some(false)
        || envelope["status"].as_str() == Some("error");
    assert!(
        refused,
        "{ctx}: envelope must carry the refusal signal: {envelope:?}"
    );
    assert!(
        has_code(&envelope, expected_diag),
        "{ctx}: expected diagnostic {expected_diag}: {envelope:?}"
    );
    envelope
}

/// Assert the plain-mode refusal contract (lightly): exit 1 and the stderr
/// summary names the failure + the diagnostic code.
fn assert_plain_refusal(code: i32, stdout: &str, stderr: &str, expected_diag: &str, ctx: &str) {
    assert_eq!(
        code, 1,
        "{ctx}: plain-mode refusal must exit 1; stdout: {stdout}"
    );
    assert!(
        stderr.contains(expected_diag),
        "{ctx}: stderr must name the diagnostic {expected_diag}: {stderr}"
    );
    // Apply prints "apply: failed"; edit prints "— refused".  One of the
    // two verbs' summaries must be present (don't over-fit the exact text).
    assert!(
        stderr.contains("failed") || stderr.contains("refused"),
        "{ctx}: stderr must carry a refusal summary: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// `apply` verb — three distinct refusal classes, each in BOTH modes.
// ---------------------------------------------------------------------------

/// Class 1: GP-E-012 unknown payload field (the E1 strict-parse refusal —
/// fires BEFORE the document is read, so it refuses in preview mode too).
#[test]
fn test_apply_unknown_field_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");
    let ops = r#"[{"op":"set_cell_value","cell":"A1","value":"x","vale":"typo"}]"#;

    // JSON mode.
    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--json"]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "GP-E-012", "GP-E-012 (json)");
    assert_eq!(envelope["success"], serde_json::Value::Bool(false));
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert!(
        envelope["output_path"].is_null(),
        "no output on refusal: {envelope:?}"
    );

    // Plain mode.
    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops]);
    assert_plain_refusal(code, &stdout, &stderr, "GP-E-012", "GP-E-012 (plain)");

    // --apply (commit mode) refuses the same way — refusals are mode- and
    // dry-run-independent.
    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply", "--json"]);
    assert_json_refusal(
        code,
        &stdout,
        &stderr,
        "GP-E-012",
        "GP-E-012 --apply (json)",
    );
    let (code, _stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply"]);
    assert_plain_refusal(code, "", &stderr, "GP-E-012", "GP-E-012 --apply (plain)");
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "refusal must write no sidecar"
    );
}

/// Class 2: OOX-E-081 executor refusal — a well-formed op addressing a
/// nonexistent element (unknown cell id).  The pre-E3 shape: `accepted` AND
/// `success` both false, no `status` key.
#[test]
fn test_apply_unknown_element_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");
    let ops = r#"[{"op":"set_cell_value","cell":"ZZ99_NOT_A_CELL","value":"x"}]"#;

    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply", "--json"]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "OOX-E-081", "OOX-E-081 (json)");
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert_eq!(envelope["success"], serde_json::Value::Bool(false));
    assert!(
        envelope.get("status").is_none(),
        "apply envelopes carry no `status` key: {envelope:?}"
    );

    let (code, _stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply"]);
    assert_plain_refusal(code, "", &stderr, "OOX-E-081", "OOX-E-081 (plain)");
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "refusal must write no sidecar"
    );
}

/// Class 3: PDF write-back refusal — the executor's format refusal for
/// `apply file.pdf …`.  The diagnostic code is `PDF-E-001` whose message
/// names GP-I-005 ("PDF write-back is not yet supported").
#[test]
fn test_apply_pdf_writeback_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "pdf-a-pdf-001.pdf");
    let ops = r#"[{"op":"replace_text","elem":"para:0","old":"a","new":"b"}]"#;

    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply", "--json"]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "PDF-E-001", "PDF-E-001 (json)");
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert_eq!(envelope["success"], serde_json::Value::Bool(false));

    let (code, _stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply"]);
    assert_plain_refusal(code, "", &stderr, "PDF-E-001", "PDF-E-001 (plain)");
}

// ---------------------------------------------------------------------------
// `edit` verb — three distinct refusal classes, each in BOTH modes.
// ---------------------------------------------------------------------------

/// Class 1: CLI-E-001 unsupported-format sugar refusal — `edit --kind
/// comment` on an xlsx has no comment route.  The comment envelope's shape:
/// `status:"error"` + `accepted:false` (NO `success` key) — exercises the
/// `status` leg of the unified predicate.
#[test]
fn test_edit_unsupported_format_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");

    let (code, stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        &path,
        "--element-id",
        "A1",
        "--new-text",
        "hi",
        "--json",
    ]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "CLI-E-001", "CLI-E-001 (json)");
    assert_eq!(
        envelope["status"],
        serde_json::Value::String("error".into())
    );
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert!(
        envelope.get("success").is_none(),
        "the comment envelope carries no `success` key: {envelope:?}"
    );
    assert!(envelope["output_path"].is_null());

    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        &path,
        "--element-id",
        "A1",
        "--new-text",
        "hi",
    ]);
    assert_plain_refusal(code, "", &stderr, "CLI-E-001", "CLI-E-001 (plain)");
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "refusal must write no sidecar"
    );
}

/// Class 2: OOX-E-081 executor refusal through the cell sugar — an
/// apply_tool-shaped envelope (`success:false` + `accepted:false`, no
/// `status` key), exercising the boolean legs of the unified predicate.
#[test]
fn test_edit_unknown_element_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");

    let (code, stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "cell",
        &path,
        "--element-id",
        "ZZ99_NOT_A_CELL",
        "--new-text",
        "x",
        "--apply",
        "--json",
    ]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "OOX-E-081", "OOX-E-081 (json)");
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert_eq!(envelope["success"], serde_json::Value::Bool(false));

    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "cell",
        &path,
        "--element-id",
        "ZZ99_NOT_A_CELL",
        "--new-text",
        "x",
        "--apply",
    ]);
    assert_plain_refusal(code, "", &stderr, "OOX-E-081", "OOX-E-081 (plain)");
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "refusal must write no sidecar"
    );
}

/// Class 3: PDF write-back refusal through the text sugar — `edit --kind
/// text` on a PDF reaches the executor's format refusal (PDF-E-001 /
/// GP-I-005 message), an apply_tool-shaped refusal envelope.
#[test]
fn test_edit_pdf_writeback_refuses_exit_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "pdf-a-pdf-001.pdf");

    let (code, stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "text",
        &path,
        "--element-id",
        "para:0",
        "--old-text",
        "a",
        "--new-text",
        "b",
        "--json",
    ]);
    let envelope = assert_json_refusal(code, &stdout, &stderr, "PDF-E-001", "PDF-E-001 (json)");
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(false));
    assert_eq!(envelope["success"], serde_json::Value::Bool(false));

    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "text",
        &path,
        "--element-id",
        "para:0",
        "--old-text",
        "a",
        "--new-text",
        "b",
    ]);
    assert_plain_refusal(code, "", &stderr, "PDF-E-001", "PDF-E-001 (plain)");
}

// ---------------------------------------------------------------------------
// Non-regression — the exit-0 and error-path contract must NOT change.
// ---------------------------------------------------------------------------

/// A successful `apply --apply` exits 0 and writes the output sidecar.
#[test]
fn test_successful_apply_exits_0_and_writes_output() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-docx-001.docx");
    let ops = r#"[{"op":"docx_add_paragraph","anchor":"para:0","content":"E3 success probe"}]"#;

    let (code, stdout, stderr) = run_stichos(&[
        "apply", &path, "--ops", ops, "--apply", "--direct", "--json",
    ]);
    assert_eq!(code, 0, "successful apply must exit 0; stderr: {stderr}");
    let envelope: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(true));
    assert_eq!(envelope["success"], serde_json::Value::Bool(true));
    assert!(
        dir.path().join("cjk-text-docx-001.edited.docx").exists(),
        "the output sidecar must exist"
    );

    // Plain mode: the "apply: success" summary + exit 0.
    let (code, _stdout, stderr) =
        run_stichos(&["apply", &path, "--ops", ops, "--apply", "--direct"]);
    assert_eq!(code, 0, "plain-mode success must exit 0; stderr: {stderr}");
    assert!(stderr.contains("apply: success"), "stderr: {stderr}");
}

/// Wave E4 (defect H4) SEMANTIC FLIP of the old `test_dry_run_preview_exits_0`:
/// the default (preview) mode of a would-refuse op now REFUSES in the
/// preview — the preview runs the real executor, so the refusal surfaces
/// (accepted=false + OOX-E-081) and E3's predicate exits 1.  The pre-E4
/// preview never ran the executor and vacuously reported accepted=true
/// ("preview undercounts" — the dishonest semantics this test encoded).
/// The byte_diffs array is empty on the refusal envelope (E4/H5a).
#[test]
fn test_dry_run_preview_of_would_refuse_op_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");
    let ops = r#"[{"op":"set_cell_value","cell":"ZZ99_NOT_A_CELL","value":"x"}]"#;

    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--json"]);
    assert_eq!(
        code, 1,
        "a would-refuse op must refuse in the preview and exit 1; stderr: {stderr}"
    );
    let envelope: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        envelope["accepted"],
        serde_json::Value::Bool(false),
        "the preview must carry the real refusal: {envelope:?}"
    );
    assert!(
        has_code(&envelope, "OOX-E-081"),
        "the preview refusal must name OOX-E-081: {envelope:?}"
    );
    assert_eq!(
        envelope["byte_diffs"],
        serde_json::Value::Array(vec![]),
        "a refusal envelope carries no byte_diffs noise (E4/H5a): {envelope:?}"
    );
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "preview must write nothing"
    );
}

/// A successful `edit --kind comment` on a docx exits 0 in both modes and
/// writes the sidecar (also covers the "comment on docx succeeds" leg).
#[test]
fn test_successful_edit_comment_exits_0_both_modes() {
    // JSON mode.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "comments-annotations-docx-001.docx");
    let (code, stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        &path,
        "--element-id",
        "para:0",
        "--new-text",
        "E3 success probe",
        "--apply",
        "--json",
    ]);
    assert_eq!(code, 0, "successful edit must exit 0; stderr: {stderr}");
    let envelope: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(envelope["status"], serde_json::Value::String("ok".into()));
    assert_eq!(envelope["accepted"], serde_json::Value::Bool(true));
    assert!(
        dir.path()
            .join("comments-annotations-docx-001.edited.docx")
            .exists(),
        "the sidecar must exist"
    );

    // Plain mode.
    let (code, _stdout, stderr) = run_stichos(&[
        "edit",
        "--kind",
        "comment",
        &path,
        "--element-id",
        "para:0",
        "--new-text",
        "E3 plain probe",
        "--apply",
    ]);
    assert_eq!(code, 0, "plain-mode success must exit 0; stderr: {stderr}");
    assert!(
        stderr.contains("comments-annotations-docx-001.edited.docx"),
        "plain-mode success names the sidecar: {stderr}"
    );
}

/// Malformed ops JSON keeps the anyhow error path: exit 1 with
/// "invalid patch operations JSON" on stderr, in BOTH modes.
#[test]
fn test_malformed_ops_json_exits_1_both_modes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");

    let (code, _stdout, stderr) = run_stichos(&["apply", &path, "--ops", "not json", "--json"]);
    assert_eq!(code, 1, "malformed ops JSON must exit 1");
    assert!(
        stderr.contains("invalid patch operations JSON"),
        "stderr must name the serde class: {stderr}"
    );

    let (code, _stdout, stderr) = run_stichos(&["apply", &path, "--ops", "not json"]);
    assert_eq!(code, 1, "malformed ops JSON (plain) must exit 1");
    assert!(
        stderr.contains("invalid patch operations JSON"),
        "stderr must name the serde class: {stderr}"
    );
}
