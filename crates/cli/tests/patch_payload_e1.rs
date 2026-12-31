// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wave E1-b integration tests: strict op-payload validation end to end
//! through the CLI `apply` verb (which shares the single parse site with the
//! MCP `apply_patch` tool — `apply_tool::apply_patch`).
//!
//! Every probe is a recorded misspelling from the re-verification reports
//! (`docs/alignment-audits/04-reverify-docx-2026-12-26.md` §5.1,
//! `05-reverify-xlsx-2026-12-27.md` §4.2, `06-reverify-pptx-2026-12-27.md`
//! N3): the op carries its REAL required fields plus exactly one bogus
//! top-level key, so the only violation is the bogus key.  Each must refuse
//! with a `GP-E-012` diagnostic naming BOTH the key and the op variant,
//! `accepted:false` + `success:false`, and NO `<stem>.edited.*` output file.
//!
//! NOTE: exit codes are task E3's scope — these tests never assert them.
//!
//! Fixtures: the committed corpus blobs (real, loadable Office files), copied
//! into a tempdir so the "no .edited.* output" assertion can scan the
//! fixture directory.

use std::io::Read;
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

/// The `<stem>.edited.*` files in `dir` (must be empty on every refusal).
fn edited_files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .expect("fixture dir readable")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".edited."))
        .collect()
}

/// Run `apply --json` with the given ops and return the parsed envelope.
fn apply_json(path: &str, ops: &serde_json::Value, extra: &[&str]) -> serde_json::Value {
    let ops_json = ops.to_string();
    let mut args: Vec<&str> = vec!["apply", path, "--ops", &ops_json, "--json"];
    args.extend_from_slice(extra);
    let (code, stdout, stderr) = run_stichos(&args);
    assert!(
        stdout.contains('{'),
        "apply must print a JSON envelope on stdout (exit {}): stderr={}",
        code,
        stderr
    );
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout is not valid JSON ({}): {}", e, stdout))
}

/// Assert the GP-E-012 refusal contract on an envelope: `success:false`,
/// `accepted:false`, and at least one `GP-E-012` diagnostic whose message
/// names every expected unknown key AND the op variant.
fn assert_refusal(envelope: &serde_json::Value, op_variant: &str, bad_keys: &[&str]) {
    assert_eq!(
        envelope["accepted"].as_bool(),
        Some(false),
        "accepted must be false: {:#?}",
        envelope
    );
    assert_eq!(
        envelope["success"].as_bool(),
        Some(false),
        "success must be false: {:#?}",
        envelope
    );
    assert!(
        envelope["output_path"].is_null(),
        "output_path must be null: {:#?}",
        envelope
    );
    assert!(
        envelope["diagnostics"].is_array(),
        "diagnostics must be an array: {:#?}",
        envelope
    );
    let messages: Vec<String> = envelope["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .map(|d| d["message"].as_str().unwrap_or_default().to_string())
        .collect();
    let e012: Vec<String> = envelope["diagnostics"]
        .as_array()
        .expect("diagnostics array")
        .iter()
        .filter(|d| d["code"].as_str() == Some("GP-E-012"))
        .map(|d| d["message"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(
        !e012.is_empty(),
        "a GP-E-012 diagnostic must exist: {:#?}",
        envelope
    );
    for key in bad_keys {
        assert!(
            e012.iter()
                .any(|m| m.contains(key) && m.contains(op_variant)),
            "GP-E-012 must name BOTH '{}' and op '{}': messages={:?}",
            key,
            op_variant,
            messages
        );
    }
}

// ---------------------------------------------------------------------------
// The 14 recorded probes — each op carries its REAL required fields plus
// exactly one bogus key (probe 3 carries two; both must be named).
// ---------------------------------------------------------------------------

/// (fixture, ops JSON, op variant, bad keys)
fn probes() -> Vec<(
    &'static str,
    serde_json::Value,
    &'static str,
    Vec<&'static str>,
)> {
    vec![
        // 1. docx `docx_add_table` + `table_style` — report 04 §5.1 (D3)
        //    recorded this probe with `style`, which G5/D3 made a REAL field
        //    (→ `<w:tblStyle>`); `table_style` keeps the probe on genuinely
        //    unknown-key territory.
        (
            "cjk-text-docx-001.docx",
            serde_json::json!([{"op":"docx_add_table","anchor":"para:0","rows":2,"cols":2,
                                "table_style":"Table Grid"}]),
            "docx_add_table",
            vec!["table_style"],
        ),
        // 2. docx `set_core_props` + `author` — correct field is `creator`.
        (
            "cjk-text-docx-001.docx",
            serde_json::json!([{"op":"set_core_props","author":"Someone"}]),
            "set_core_props",
            vec!["author"],
        ),
        // 3. docx `docx_set_cell_props` + `shading_fill` AND `elem` — BOTH
        //    unknown for this variant (correct: `shading`; address is
        //    table/row/col).  The diagnostic must name BOTH.
        (
            "cjk-text-docx-001.docx",
            serde_json::json!([{"op":"docx_set_cell_props","table":"table:0","row":0,"col":0,
                                "shading_fill":"FFFF00","elem":"para:0"}]),
            "docx_set_cell_props",
            vec!["shading_fill", "elem"],
        ),
        // 4. xlsx `set_cell_style` + `numfmt` — correct: `number_format`.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_cell_style","cell_ref":"B2","numfmt":"0.00"}]),
            "set_cell_style",
            vec!["numfmt"],
        ),
        // 5. xlsx `add_sheet` + `posn` — correct: `position`.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"add_sheet","sheet_name":"Extra","posn":0}]),
            "add_sheet",
            vec!["posn"],
        ),
        // 6. xlsx `sort_range` + `descendingg` — correct: `descending`.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"sort_range","sheet_name":"Sheet1",
                                "range":"A1:C10","descendingg":true}]),
            "sort_range",
            vec!["descendingg"],
        ),
        // 7. xlsx `set_workbook_protection` + `lock_structure` — correct:
        //    `protect_*`.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_workbook_protection","lock_structure":true}]),
            "set_workbook_protection",
            vec!["lock_structure"],
        ),
        // 8. xlsx `set_workbook_protection` + `lock_windows`.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_workbook_protection","lock_windows":true}]),
            "set_workbook_protection",
            vec!["lock_windows"],
        ),
        // 9. xlsx `set_auto_filter` + `top10` — spec extras, report 05 §4.2.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_auto_filter","sheet_name":"Sheet1",
                                "range":"A1:C10","top10":true}]),
            "set_auto_filter",
            vec!["top10"],
        ),
        // 10. xlsx `set_cell_value` + `extraneous` — report 05 §4.2.
        (
            "cjk-text-xlsx-001.xlsx",
            serde_json::json!([{"op":"set_cell_value","cell":"A1","value":"x",
                                "extraneous":1}]),
            "set_cell_value",
            vec!["extraneous"],
        ),
        // 11. pptx `pptx_add_shape` + `widht_pt` — correct: `width_pt`.
        (
            "cjk-text-pptx-001.pptx",
            serde_json::json!([{"op":"pptx_add_shape","slide_id":"0","kind":"textbox",
                                "text":"T","widht_pt":200}]),
            "pptx_add_shape",
            vec!["widht_pt"],
        ),
        // 12. pptx `set_slide_notes` + `notez` — correct: `notes`.
        (
            "cjk-text-pptx-001.pptx",
            serde_json::json!([{"op":"set_slide_notes","slide_id":"0","notes":"N",
                                "notez":"N"}]),
            "set_slide_notes",
            vec!["notez"],
        ),
        // 13. pptx `pptx_add_table` + `rowz` — correct: `rows`.
        (
            "cjk-text-pptx-001.pptx",
            serde_json::json!([{"op":"pptx_add_table","slide_id":"0","rows":2,"cols":2,
                                "rowz":3}]),
            "pptx_add_table",
            vec!["rowz"],
        ),
        // 14. pptx `pptx_add_chart` + `seriez` — correct: `series`.
        (
            "cjk-text-pptx-001.pptx",
            serde_json::json!([{"op":"pptx_add_chart","slide_id":"0",
                                "chart_type":"column_clustered","categories":["a","b"],
                                "seriez":[{"name":"S","values":[1.0,2.0]}]}]),
            "pptx_add_chart",
            vec!["seriez"],
        ),
    ]
}

#[test]
fn test_recorded_misspelling_probes_refuse_with_gp_e_012() {
    for (fixture, ops, variant, bad_keys) in probes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = corpus_fixture(dir.path(), fixture);
        let envelope = apply_json(&path, &ops, &[]);
        assert_refusal(&envelope, variant, &bad_keys);
        let edited = edited_files(dir.path());
        assert!(
            edited.is_empty(),
            "probe {} `{}` must not write an output file, found {:?}",
            fixture,
            variant,
            edited
        );
    }
}

// ---------------------------------------------------------------------------
// Batch atomicity — one valid op + one op with a bogus key → whole batch
// refused; nothing applied (no output file; the source document is
// byte-identical for a non-dry-run apply).
// ---------------------------------------------------------------------------

#[test]
fn test_batch_atomicity_valid_op_plus_bogus_key_refuses_whole_batch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");

    // Non-dry-run apply (--apply): the source must be untouched and no
    // output file written.
    let before = std::fs::read(&path).expect("read source");
    let ops = serde_json::json!([
        {"op":"set_cell_value","cell":"A1","value":"E1-atomic"},
        {"op":"delete","elem":"id-000000000000","bogus_key":1},
    ]);
    let envelope = apply_json(&path, &ops, &["--apply"]);
    assert_refusal(&envelope, "delete", &["bogus_key"]);
    let after = std::fs::read(&path).expect("read source again");
    assert_eq!(
        before, after,
        "a refused batch must not touch the source document"
    );
    let edited = edited_files(dir.path());
    assert!(
        edited.is_empty(),
        "a refused batch must not write an output file, found {:?}",
        edited
    );
}

// ---------------------------------------------------------------------------
// Rhai script surface — the SECOND wired parse site
// (`host_apply_patch_with_doc`): an unknown key refuses with a GP-E-012
// diagnostic (classified out of the generic RHI-E-002 fallback), nothing
// executes, no journal entry, no output.
// ---------------------------------------------------------------------------

#[test]
fn test_script_surface_unknown_key_refuses_with_gp_e_012() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/blobs/cjk-text-docx-001.docx"),
        &src,
    )
    .unwrap();
    // `styl` — a genuinely unknown key for docx_add_paragraph (its valid
    // optional key is `style`).
    let ops_json = serde_json::json!([{
        "op": "docx_add_paragraph", "anchor": "para:0",
        "content": "x", "styl": "Heading1",
    }])
    .to_string();
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let rhai = format!(
        "let id = apply_patch(\"{}\", \"{}\");\nid;\n",
        escape(src.to_str().unwrap()),
        escape(&ops_json)
    );
    std::fs::write(&script, rhai).unwrap();

    let (_code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--direct",
        "--json",
    ]);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        panic!(
            "stdout must be valid JSON ({}): {} stderr={}",
            e, stdout, stderr
        )
    });
    assert_eq!(parsed["success"], false, "the refusal must surface");
    let diags = parsed["diagnostics"].as_array().expect("diagnostics");
    assert!(
        diags.iter().any(|d| {
            d["code"].as_str() == Some("GP-E-012")
                && d["message"].as_str().unwrap_or_default().contains("'styl'")
                && d["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("docx_add_paragraph")
        }),
        "a GP-E-012 diagnostic naming key AND op must surface: {:#?}",
        diags
    );
    assert!(
        parsed["journal_ids"]
            .as_array()
            .expect("journal_ids")
            .is_empty(),
        "no journal entry on refusal"
    );
    assert!(!out.exists(), "no output on refusal");
    let edited: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".edited."))
        .collect();
    assert!(edited.is_empty(), "no sidecar on refusal: {:?}", edited);
}

// ---------------------------------------------------------------------------
// Regression — the SAME ops with correct fields apply successfully and the
// change is verifiable at the byte level (zip part read-back).
// ---------------------------------------------------------------------------

/// Read one entry of a zip file as a string.
fn zip_entry_text(zip_path: &str, entry: &str) -> String {
    let file = std::fs::File::open(zip_path).expect("open output zip");
    let mut archive = zip::ZipArchive::new(file).expect("valid zip");
    let mut buf = String::new();
    archive
        .by_name(entry)
        .unwrap_or_else(|e| panic!("zip entry {}: {}", entry, e))
        .read_to_string(&mut buf)
        .expect("read zip entry");
    buf
}

#[test]
fn test_regressions_valid_ops_apply_and_land() {
    // docx: docx_add_paragraph with the REAL fields applies; the content
    // lands in word/document.xml.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-docx-001.docx");
    let ops = serde_json::json!([
        {"op":"docx_add_paragraph","anchor":"para:0","content":"E1 regression paragraph"},
    ]);
    let envelope = apply_json(&path, &ops, &["--apply", "--direct"]);
    assert_eq!(
        envelope["accepted"].as_bool(),
        Some(true),
        "valid docx op must apply: {:#?}",
        envelope
    );
    let out = dir.path().join("cjk-text-docx-001.edited.docx");
    assert!(out.exists(), "output file must exist");
    let document = zip_entry_text(out.to_str().unwrap(), "word/document.xml");
    assert!(
        document.contains("E1 regression paragraph"),
        "the added paragraph must be in word/document.xml"
    );

    // xlsx: add_sheet with the REAL `position` field applies; the sheet name
    // lands in xl/workbook.xml.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-xlsx-001.xlsx");
    let ops = serde_json::json!([
        {"op":"add_sheet","sheet_name":"E1ExtraSheet","position":0},
    ]);
    let envelope = apply_json(&path, &ops, &["--apply", "--direct"]);
    assert_eq!(
        envelope["accepted"].as_bool(),
        Some(true),
        "valid xlsx op must apply: {:#?}",
        envelope
    );
    let out = dir.path().join("cjk-text-xlsx-001.edited.xlsx");
    assert!(out.exists(), "output file must exist");
    let workbook = zip_entry_text(out.to_str().unwrap(), "xl/workbook.xml");
    assert!(
        workbook.contains("E1ExtraSheet"),
        "the added sheet must be in xl/workbook.xml"
    );

    // pptx: pptx_add_shape with the REAL `width_pt` field applies; the shape
    // text lands in ppt/slides/slide1.xml.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = corpus_fixture(dir.path(), "cjk-text-pptx-001.pptx");
    let ops = serde_json::json!([
        {"op":"pptx_add_shape","slide_id":"0","kind":"textbox",
         "text":"E1 regression shape","width_pt":200,"height_pt":40},
    ]);
    let envelope = apply_json(&path, &ops, &["--apply", "--direct"]);
    assert_eq!(
        envelope["accepted"].as_bool(),
        Some(true),
        "valid pptx op must apply: {:#?}",
        envelope
    );
    let out = dir.path().join("cjk-text-pptx-001.edited.pptx");
    assert!(out.exists(), "output file must exist");
    let slide = zip_entry_text(out.to_str().unwrap(), "ppt/slides/slide1.xml");
    assert!(
        slide.contains("E1 regression shape"),
        "the added shape text must be in ppt/slides/slide1.xml"
    );
}
