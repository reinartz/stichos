// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wave E4 integration tests: TRUTHFUL dry-run previews + refusal/echo
//! hygiene (defects H4/H5, INV-2).
//!
//! The pre-E4 dry-run preview diffed a MINIMAL IR via `gp_core::patch::apply_op`
//! — a model that does not understand most structural ops — so it reported
//! `GP-I-001 "Dry-run: N ops would modify 0 parts"` + `changed_parts: []` for
//! changes that really modify 1 part when committed (reverify reports 05/06
//! N2-half; the MCP `edit_cell`/`edit_text` preview was the original H4
//! surface).  E4 makes the preview run the SAME real in-memory pipeline a
//! commit runs (nothing written or journaled — the caller gates both), so:
//!
//! 1. previews report the REAL part counts (GP-I-001 names the truthful
//!    count; `changed_parts` matches what `--apply` reports and writes);
//! 2. a would-refuse op REFUSES in the preview (accepted=false + the real
//!    refusal diagnostics — the honest end state, E3 exit 1) and the
//!    refusal envelope carries `byte_diffs: []` (H5a — no ~6 KB part-hash
//!    noise on refusals; the degenerate accepted-but-empty-output case keeps
//!    its byte_diffs — the predicate is exactly `accepted == false`);
//! 3. ODF previews were ALREADY truthful (the ODF executor takes no config —
//!    it ignores dry_run and runs the real pipeline; apply_tool gates the
//!    writes) — pinned here so the asymmetry stays documented, not accidental.
//!
//! Fixtures: committed corpus blobs (real, loadable Office files), copied
//! into a tempdir so the sidecar assertions can scan the fixture dir.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};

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

/// Read one entry of a zip archive as UTF-8.
fn zip_entry(path: &str, name: &str) -> String {
    let file = std::fs::File::open(path).unwrap_or_else(|e| {
        panic!("open output {}: {}", path, e);
    });
    let mut archive = zip::ZipArchive::new(file).expect("output is a valid zip");
    let mut entry = archive
        .by_name(name)
        .unwrap_or_else(|e| panic!("output lacks entry {}: {}", name, e));
    let mut s = String::new();
    entry.read_to_string(&mut s).expect("read zip entry");
    s
}

/// The GP-I-001 diagnostic messages in an envelope.
fn gp_i_001_messages(envelope: &serde_json::Value) -> Vec<String> {
    envelope["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["code"].as_str() == Some("GP-I-001"))
        .map(|d| d["message"].as_str().unwrap_or_default().to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// (a) H4 — truthful preview counts on all three OOXML formats.
// ---------------------------------------------------------------------------

/// For each format: a 1-part op previews with the REAL counts (GP-I-001 names
/// "1 parts", `changed_parts` non-empty), writes nothing (no sidecar, no
/// journal_id), and `--apply` reports the IDENTICAL `changed_parts` and lands
/// the change in the sidecar (zip read-back) with the source untouched.
#[test]
fn preview_reports_truthful_counts_all_ooxml_formats() {
    let cases: Vec<(&str, serde_json::Value, &str, &str)> = vec![
        (
            "cjk-text-docx-001.docx",
            serde_json::json!([{"op":"docx_add_paragraph","anchor":"para:0",
                                "content":"E4 truth probe"}]),
            "word/document.xml",
            "E4 truth probe",
        ),
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_cell_value","cell":"A1",
                                "value":"E4 truth probe"}]),
            "xl/worksheets/sheet1.xml",
            "E4 truth probe",
        ),
        (
            "cjk-text-pptx-001.pptx",
            serde_json::json!([{"op":"pptx_add_shape","slide_id":"0","kind":"textbox",
                                "text":"E4 truth probe","width_pt":200,"height_pt":40}]),
            "ppt/slides/slide1.xml",
            "E4 truth probe",
        ),
    ];
    for (fixture, ops, expected_part, marker) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = corpus_fixture(dir.path(), fixture);
        let ops_json = ops.to_string();
        let ext = fixture.rsplit('.').next().unwrap();
        let sidecar = dir.path().join(format!(
            "{}.edited.{}",
            fixture
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(&format!(".{}", ext)),
            ext
        ));

        // ---- PREVIEW (the CLI DEFAULT mode): truthful counts, zero writes.
        let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", &ops_json, "--json"]);
        assert_eq!(code, 0, "{fixture}: preview must exit 0; stderr: {stderr}");
        let preview: serde_json::Value =
            serde_json::from_str(&stdout).expect("preview envelope is valid JSON");
        assert_eq!(
            preview["accepted"],
            serde_json::Value::Bool(true),
            "{fixture}: a real op must preview accepted: {preview:?}"
        );
        let changed = preview["changed_parts"]
            .as_array()
            .unwrap_or_else(|| panic!("{fixture}: changed_parts array: {preview:?}"));
        assert_eq!(
            changed.len(),
            1,
            "{fixture}: the 1-part op must report exactly 1 changed part, got {changed:?}"
        );
        assert_eq!(
            changed[0].as_str().unwrap(),
            expected_part,
            "{fixture}: changed_parts must name the REAL part"
        );
        let msgs = gp_i_001_messages(&preview);
        assert!(
            msgs.iter()
                .any(|m| m == "Dry-run: 1 ops would modify 1 parts"),
            "{fixture}: GP-I-001 must name the TRUTHFUL count, got {msgs:?}"
        );
        assert!(
            preview["output_path"].is_null(),
            "{fixture}: preview must not write an output file: {preview:?}"
        );
        assert!(
            preview["journal_id"].is_null(),
            "{fixture}: preview must not journal: {preview:?}"
        );
        assert!(
            !sidecar.exists(),
            "{fixture}: preview must create no sidecar, found {}",
            sidecar.display()
        );

        // ---- COMMIT (--apply): identical changed_parts, the change lands.
        let source_before = std::fs::read(&path).expect("read source");
        let (code, stdout, stderr) =
            run_stichos(&["apply", &path, "--ops", &ops_json, "--apply", "--json"]);
        assert_eq!(code, 0, "{fixture}: apply must exit 0; stderr: {stderr}");
        let applied: serde_json::Value =
            serde_json::from_str(&stdout).expect("apply envelope is valid JSON");
        assert_eq!(
            applied["changed_parts"], preview["changed_parts"],
            "{fixture}: preview/commit changed_parts must be IDENTICAL"
        );
        assert!(
            sidecar.exists(),
            "{fixture}: --apply must write the sidecar"
        );
        let part_xml = zip_entry(sidecar.to_str().unwrap(), expected_part);
        assert!(
            part_xml.contains(marker),
            "{fixture}: the change must land in {expected_part}"
        );
        assert_eq!(
            std::fs::read(&path).expect("re-read source"),
            source_before,
            "{fixture}: the source file must be untouched"
        );
    }
}

// ---------------------------------------------------------------------------
// (a)+(b) — a would-refuse op refuses IN the preview (the honest end state)
// and the refusal envelope carries no byte_diffs noise (H5a).
// ---------------------------------------------------------------------------

#[test]
fn preview_of_would_refuse_op_refuses_with_empty_byte_diffs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");
    let ops = r#"[{"op":"set_cell_value","cell":"ZZ99_NOT_A_CELL","value":"x"}]"#;

    // PREVIEW: the real executor runs → the refusal surfaces (accepted=false
    // + OOX-E-081), E3's predicate exits 1, and the envelope carries no
    // byte_diffs noise (the key stays — shape stability).
    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", ops, "--json"]);
    assert_eq!(
        code, 1,
        "a would-refuse preview must exit 1; stderr: {stderr}"
    );
    let envelope: serde_json::Value =
        serde_json::from_str(&stdout).expect("refusal envelope is valid JSON");
    assert_eq!(
        envelope["accepted"],
        serde_json::Value::Bool(false),
        "the preview must carry the real refusal: {envelope:?}"
    );
    let diags = envelope["diagnostics"].as_array().expect("diagnostics");
    assert!(
        diags.iter().any(|d| d["code"] == "OOX-E-081"),
        "the refusal must name OOX-E-081: {envelope:?}"
    );
    // The GP-I-001 count stays truthful on refusal: the refused op modifies
    // 0 parts — consistent with accepted=false.
    let msgs = gp_i_001_messages(&envelope);
    assert!(
        msgs.iter()
            .any(|m| m == "Dry-run: 1 ops would modify 0 parts"),
        "GP-I-001 must stay truthful on refusal: {msgs:?}"
    );
    assert_eq!(
        envelope["byte_diffs"],
        serde_json::Value::Array(vec![]),
        "a refusal envelope carries no byte_diffs noise (H5a): {envelope:?}"
    );
    assert!(envelope["output_path"].is_null());
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "a refused preview must write nothing"
    );

    // COMMIT (--apply): the same refusal shape — byte_diffs [] on executor
    // refusals too (not just the new preview refusals).
    let (code, stdout, _stderr) = run_stichos(&["apply", &path, "--ops", ops, "--apply", "--json"]);
    assert_eq!(code, 1, "the commit refusal must exit 1");
    let applied: serde_json::Value =
        serde_json::from_str(&stdout).expect("apply envelope is valid JSON");
    assert_eq!(applied["accepted"], serde_json::Value::Bool(false));
    assert_eq!(
        applied["byte_diffs"],
        serde_json::Value::Array(vec![]),
        "an executor refusal carries no byte_diffs noise: {applied:?}"
    );
    assert!(
        !dir.path().join("cjk-text-xlsx-001.edited.xlsx").exists(),
        "a refused apply must write nothing"
    );
}

// ---------------------------------------------------------------------------
// ODF — previews were ALREADY truthful (documented asymmetry, no code change):
// `OdfPatchExecutor::new()` takes NO config — it ignores dry_run and runs the
// real pipeline; apply_tool gates the writes.  The preview's `changed_parts`
// is the real count (the ODF executor emits no GP-I-001 — the truthfulness
// lives in changed_parts itself).
// ---------------------------------------------------------------------------

#[test]
fn odf_preview_is_already_truthful() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-odt-001.odt");

    // Resolve a real paragraph id through inspect (the workflow's own id
    // source — no hard-coded content hashes).
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json"]);
    assert_eq!(code, 0, "inspect must exit 0; stderr: {stderr}");
    let inspected: serde_json::Value =
        serde_json::from_str(&stdout).expect("inspect envelope is valid JSON");
    let para_id = inspected["element_ids_sample"]
        .as_array()
        .expect("element_ids_sample")
        .iter()
        .find(|e| e["kind"].as_str() == Some("paragraph"))
        .expect("the corpus odt has a paragraph")["id"]
        .as_str()
        .expect("paragraph id")
        .to_string();
    let ops = serde_json::json!([{
        "op": "replace_text",
        "elem": para_id,
        "old": "cjk-text odt 001",
        "new": "E4 ODF probe",
    }]);
    let ops_json = ops.to_string();

    // PREVIEW: accepted with the REAL changed part (content.xml) — the ODF
    // executor ran the real pipeline even in preview mode.
    let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", &ops_json, "--json"]);
    assert_eq!(code, 0, "odt preview must exit 0; stderr: {stderr}");
    let preview: serde_json::Value =
        serde_json::from_str(&stdout).expect("preview envelope is valid JSON");
    assert_eq!(
        preview["accepted"],
        serde_json::Value::Bool(true),
        "the ODF preview must accept the real op: {preview:?}"
    );
    assert_eq!(
        preview["changed_parts"],
        serde_json::json!(["content.xml"]),
        "the ODF preview must report the REAL changed part"
    );
    assert!(
        preview["output_path"].is_null(),
        "the ODF preview must write nothing: {preview:?}"
    );
    assert!(
        !dir.path().join("cjk-text-odt-001.edited.odt").exists(),
        "the ODF preview must create no sidecar"
    );

    // COMMIT: identical changed_parts; the change lands in content.xml.
    let (code, stdout, _stderr) =
        run_stichos(&["apply", &path, "--ops", &ops_json, "--apply", "--json"]);
    assert_eq!(code, 0, "odt apply must exit 0");
    let applied: serde_json::Value =
        serde_json::from_str(&stdout).expect("apply envelope is valid JSON");
    assert_eq!(
        applied["changed_parts"], preview["changed_parts"],
        "preview/commit changed_parts must be IDENTICAL"
    );
    let sidecar = dir.path().join("cjk-text-odt-001.edited.odt");
    assert!(sidecar.exists(), "--apply must write the sidecar");
    let content = zip_entry(sidecar.to_str().unwrap(), "content.xml");
    assert!(
        content.contains("E4 ODF probe"),
        "the ODF change must land in content.xml"
    );
}

// ---------------------------------------------------------------------------
// MCP surface — the ORIGINAL H4 finding: `edit_cell` dry-run (the tool's
// default) said "would modify 0 parts" for a real 1-part change.  Drives the
// REAL stdio server (same harness as mcp_apply_patch_e2.rs).
// ---------------------------------------------------------------------------

/// The spawned stdio MCP server: one request line in, one response line out.
struct McpStdio {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl McpStdio {
    fn spawn() -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stichos"))
            .args(["serve", "--transport", "stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn stichos serve --transport stdio");
        let stdout = child.stdout.take().expect("stdout pipe");
        Self {
            child,
            reader: BufReader::new(stdout),
        }
    }

    fn request(&mut self, value: serde_json::Value) -> serde_json::Value {
        let stdin = self.child.stdin.as_mut().expect("stdin pipe");
        writeln!(stdin, "{}", value).expect("write request to server stdin");
        stdin.flush().expect("flush server stdin");
        let mut line = String::new();
        let n = self
            .reader
            .read_line(&mut line)
            .expect("read response from server stdout");
        assert!(n > 0, "server closed stdout without responding");
        serde_json::from_str(line.trim()).expect("server response is valid JSON")
    }

    fn call(&mut self, id: i64, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        let resp = self.request(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
            "id": id
        }));
        assert!(
            resp.get("error").is_none(),
            "tools/call {} returned a JSON-RPC error: {}",
            name,
            resp
        );
        resp.get("result").cloned().expect("tools/call result")
    }
}

impl Drop for McpStdio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_edit_cell_preview_reports_truthful_counts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("probe.xlsx");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/blobs/cjk-text-xlsx-001.xlsx"),
        &src,
    )
    .expect("copy xlsx fixture");
    let src_before = std::fs::read(&src).expect("read fixture");

    let mut mcp = McpStdio::spawn();
    let init = mcp.request(serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "clientInfo": { "name": "preview_truth_e4", "version": "1.0" }
        },
        "id": 1
    }));
    assert!(init.get("error").is_none(), "initialize failed: {}", init);

    // edit_cell with `dry_run` OMITTED — the tool's documented default is a
    // preview (owner decision D27).  Pre-E4 this said "would modify 0 parts"
    // (changed_parts []) for a real 1-part change; now it reports the truth.
    let r = mcp.call(
        2,
        "edit_cell",
        serde_json::json!({
            "path": src,
            "element_id": "A1",
            "value": "E4 MCP probe"
        }),
    );
    assert_eq!(
        r["isError"], false,
        "edit_cell preview must not error: {}",
        r
    );
    let env = &r["structuredContent"];
    assert_eq!(
        env["accepted"], true,
        "the preview must accept the real op: {}",
        env
    );
    let changed = env["changed_parts"]
        .as_array()
        .expect("changed_parts array");
    assert!(
        !changed.is_empty(),
        "the MCP preview must report the REAL changed parts (the H4 kill shot): {}",
        env
    );
    let msgs: Vec<String> = env["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .filter(|d| d["code"] == "GP-I-001")
        .map(|d| d["message"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        msgs.iter()
            .any(|m| m == "Dry-run: 1 ops would modify 1 parts"),
        "the MCP preview must name the truthful count: {:?}",
        msgs
    );
    assert!(
        env["output_path"].is_null(),
        "the preview must write nothing: {}",
        env
    );
    assert!(
        !dir.path().join("probe.edited.xlsx").exists(),
        "the MCP preview must create no sidecar"
    );
    assert_eq!(
        std::fs::read(&src).expect("re-read source"),
        src_before,
        "the source file must be untouched"
    );
}

// ---------------------------------------------------------------------------
// G2 (reverify P1 / report 06 N2) — pptx `replace_text` id resolution.
//
// The generic text-edit route refused EVERY inspect-emitted pptx id
// (OOX-E-081 for both the `--detail full` surface id and the `--ids`
// tagged-tree id), and the dry-run preview masked the failure with
// "would modify 0 parts".  Post-G2 both id systems resolve: the preview
// reports the REAL changed part, `--apply` lands the change, and a bogus id
// still refuses with exit 1 (E3).  This is also the CLI-level probe for the
// MCP `edit_text` tool, which builds the very same `replace_text` op
// (sugar_edits::edit_text → apply_patch) and shares this path.
// ---------------------------------------------------------------------------

#[test]
fn pptx_replace_text_resolves_both_inspect_id_systems() {
    let dir = tempfile::tempdir().expect("tempdir");
    let fixture = "cjk-text-pptx-001.pptx";
    let path = corpus_fixture(dir.path(), fixture);
    let sidecar = dir.path().join("cjk-text-pptx-001.edited.pptx");

    // The two id systems, sourced from inspect itself (the workflow's own
    // id source — no hard-coded content hashes).
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--detail", "full", "--json"]);
    assert_eq!(
        code, 0,
        "inspect --detail full must exit 0; stderr: {stderr}"
    );
    let inspected: serde_json::Value =
        serde_json::from_str(&stdout).expect("inspect envelope is valid JSON");
    let surface_id = inspected["surface"]["pptx"]["slides"][0]["shapes"][0]["id"]
        .as_str()
        .expect("surface shape id")
        .to_string();

    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--ids", "--json"]);
    assert_eq!(code, 0, "inspect --ids must exit 0; stderr: {stderr}");
    let tagged: serde_json::Value =
        serde_json::from_str(&stdout).expect("inspect envelope is valid JSON");
    let tagged_id = tagged["element_ids"]
        .as_array()
        .expect("element_ids array")
        .iter()
        .find(|e| e["kind"].as_str() == Some("shape:text"))
        .expect("the corpus pptx has a shape:text node")["id"]
        .as_str()
        .expect("tagged-tree shape id")
        .to_string();
    assert_ne!(surface_id, tagged_id, "the two id systems must differ");

    for id in [&surface_id, &tagged_id] {
        let ops = serde_json::json!([{
            "op": "replace_text",
            "elem": id,
            "old": "",
            "new": "G2 id-resolution probe",
        }]);
        let ops_json = ops.to_string();

        // PREVIEW: accepted with the REAL changed part — the N2 "0 parts"
        // undercount is dead (it was the id-resolution failure itself).
        let (code, stdout, stderr) = run_stichos(&["apply", &path, "--ops", &ops_json, "--json"]);
        assert_eq!(
            code, 0,
            "preview with a resolvable id must exit 0; stderr: {stderr}"
        );
        let preview: serde_json::Value =
            serde_json::from_str(&stdout).expect("preview envelope is valid JSON");
        assert_eq!(
            preview["accepted"],
            serde_json::Value::Bool(true),
            "the preview must accept the op for id {id}: {preview:?}"
        );
        let changed = preview["changed_parts"]
            .as_array()
            .expect("changed_parts array");
        assert_eq!(
            changed.len(),
            1,
            "the preview must report exactly the real changed part for {id}: {preview:?}"
        );
        assert!(
            changed[0]
                .as_str()
                .is_some_and(|s| s.starts_with("ppt/slides/slide")),
            "the changed part must be a slide part: {preview:?}"
        );
        assert!(
            preview["output_path"].is_null(),
            "the preview must write nothing: {preview:?}"
        );
        assert!(
            !sidecar.exists(),
            "the preview must create no sidecar (id {id})"
        );

        // COMMIT: identical changed_parts; the change lands in the slide part.
        let (code, stdout, _stderr) =
            run_stichos(&["apply", &path, "--ops", &ops_json, "--apply", "--json"]);
        assert_eq!(code, 0, "apply with a resolvable id must exit 0 (id {id})");
        let applied: serde_json::Value =
            serde_json::from_str(&stdout).expect("apply envelope is valid JSON");
        assert_eq!(
            applied["changed_parts"], preview["changed_parts"],
            "preview/commit changed_parts must be IDENTICAL (id {id})"
        );
        assert!(sidecar.exists(), "--apply must write the sidecar (id {id})");
        let part = zip_entry(sidecar.to_str().unwrap(), changed[0].as_str().unwrap());
        assert!(
            part.contains("G2 id-resolution probe"),
            "the replaced text must land in {} (id {id})",
            changed[0].as_str().unwrap()
        );
        // Clean up the sidecar so the second id starts from the pristine
        // source (the source itself is never touched).
        std::fs::remove_file(&sidecar).expect("remove sidecar");
    }

    // E3 refusal contract: a bogus id refuses with OOX-E-081, exit 1, and
    // writes nothing.
    let ops = serde_json::json!([{
        "op": "replace_text",
        "elem": "id-deadbeefdead",
        "old": "",
        "new": "Nope",
    }]);
    let (code, stdout, _stderr) = run_stichos(&[
        "apply",
        &path,
        "--ops",
        &ops.to_string(),
        "--apply",
        "--json",
    ]);
    assert_eq!(code, 1, "a bogus id must exit 1 (E3)");
    let refused: serde_json::Value =
        serde_json::from_str(&stdout).expect("refusal envelope is valid JSON");
    assert_eq!(refused["accepted"], serde_json::Value::Bool(false));
    assert!(
        refused["diagnostics"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|d| d["code"].as_str() == Some("OOX-E-081")),
        "the refusal must carry OOX-E-081: {refused:?}"
    );
    assert!(!sidecar.exists(), "a refused apply must write no sidecar");
}
