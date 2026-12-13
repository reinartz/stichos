// SPDX-License-Identifier: MIT OR Apache-2.0
//! W8 integration tests: `stichos script --doc` (the document API end to end).
//!
//! Covers: docx add_paragraph via the CLI executor, xlsx ws.append row
//! tracking, format-mismatch refusal (RHI-E-007), commit refusal (RHI-E-008),
//! and the no-document regression path.

use std::io::{Read, Write};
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

/// Corpus docx path (committed, stable — the inspect tests ride the same file).
fn corpus_docx() -> String {
    format!(
        "{}/../../corpus/blobs/cjk-text-docx-001.docx",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// Minimal two-row xlsx built in-memory (same shape as the adapters-ooxml
/// `create_xlsx_simple` test fixture).
fn write_min_xlsx(path: &std::path::Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut w = zip::ZipWriter::new(file);
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();

    w.start_file("[Content_Types].xml", opts).unwrap();
    w.write_all(
        b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
          <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
          <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
          <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
          <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
          </Types>",
    )
    .unwrap();

    w.start_file("_rels/.rels", opts).unwrap();
    w.write_all(
        b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
          <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
          </Relationships>",
    )
    .unwrap();

    w.start_file("xl/workbook.xml", opts).unwrap();
    w.write_all(
        b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
          <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
          </workbook>",
    )
    .unwrap();

    w.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
    w.write_all(
        b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
          <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
          </Relationships>",
    )
    .unwrap();

    w.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
    w.write_all(
        b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
          <sheetData>\
          <row r=\"1\"><c r=\"A1\"><v>10</v></c><c r=\"B1\"><v>20</v></c></row>\
          <row r=\"2\"><c r=\"A2\"><v>30</v></c></row>\
          </sheetData>\
          </worksheet>",
    )
    .unwrap();
    w.finish().unwrap();
}

fn zip_part_bytes(archive_path: &std::path::Path, part: &str) -> Vec<u8> {
    let file = std::fs::File::open(archive_path).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let mut entry = zip.by_name(part).unwrap();
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).unwrap();
    buf
}

/// W8: doc.add_paragraph + doc.commit() through the CLI writes the paragraph
/// into the output document and journals one entry; the source is untouched.
#[test]
fn test_script_docx_add_paragraph() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(corpus_docx(), &src).unwrap();
    let src_before = std::fs::read(&src).unwrap();
    std::fs::write(
        &script,
        "doc.add_paragraph(\"para:0\", \"W8 added paragraph\");\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--direct",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    let ids = parsed["journal_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 1, "one commit = one journal entry");
    assert!(ids[0].as_str().unwrap().starts_with("script-"));
    assert!(out.exists(), "output document written");
    assert_eq!(
        parsed["output_path"].as_str().unwrap(),
        out.to_str().unwrap()
    );

    // The added text is present in the output package.
    let doc_xml = String::from_utf8_lossy(&zip_part_bytes(&out, "word/document.xml")).to_string();
    assert!(
        doc_xml.contains("W8 added paragraph"),
        "paragraph missing from output"
    );
    // The source document is untouched (output went to --out).
    assert_eq!(std::fs::read(&src).unwrap(), src_before, "source modified!");
}

/// W8: ws.append queues one XmlPatch row; the CLI seeds next_row from the
/// workbook extent (max row 2 → appended row is 3) with typed cells.
#[test]
fn test_script_xlsx_append_row() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.xlsx");
    let out = tmp.path().join("out.xlsx");
    let script = tmp.path().join("s.rhai");
    write_min_xlsx(&src);
    std::fs::write(
        &script,
        "doc.append([\"added\", 42, true]);\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    assert!(out.exists());

    let sheet =
        String::from_utf8_lossy(&zip_part_bytes(&out, "xl/worksheets/sheet1.xml")).to_string();
    assert!(sheet.contains(r#"<row r="3">"#), "row 3 missing: {}", sheet);
    assert!(
        sheet.contains(r#"<c r="A3" t="inlineStr"><is><t>added</t></is></c>"#),
        "string cell missing: {}",
        sheet
    );
    assert!(
        sheet.contains(r#"<c r="B3"><v>42</v></c>"#),
        "int cell missing: {}",
        sheet
    );
    assert!(
        sheet.contains(r#"<c r="C3" t="b"><v>1</v></c>"#),
        "bool cell missing: {}",
        sheet
    );
    // Pre-existing rows are preserved.
    assert!(sheet.contains(r#"<row r="1">"#) && sheet.contains(r#"<row r="2">"#));
}

/// W8: a doc function on the wrong format refuses with RHI-E-007 (JSON
/// success=false; nothing is written).
#[test]
fn test_script_format_mismatch_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.xlsx");
    let out = tmp.path().join("out.xlsx");
    let script = tmp.path().join("s.rhai");
    write_min_xlsx(&src);
    std::fs::write(
        &script,
        "doc.add_paragraph(\"para:0\", \"x\");\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(parsed["success"], false);
    let diags = parsed["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["code"], "RHI-E-007");
    assert!(!out.exists(), "no output on refusal");
}

/// W8: an executor-refused commit surfaces as RHI-E-008 and writes nothing.
/// (A valid zip that is NOT an OPC package — read_document_bytes accepts the
/// PK header, the executor refuses at OPC parse during doc.commit().)
#[test]
fn test_script_commit_refusal() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    {
        let file = std::fs::File::create(&src).unwrap();
        let mut w = zip::ZipWriter::new(file);
        let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
        w.start_file("junk.txt", opts).unwrap();
        w.write_all(b"not an office package").unwrap();
        w.finish().unwrap();
    }
    std::fs::write(
        &script,
        "doc.add_paragraph(\"para:0\", \"x\");\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--direct",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(parsed["success"], false);
    let diags = parsed["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["code"], "RHI-E-008");
    assert!(parsed["journal_ids"].as_array().unwrap().is_empty());
    assert!(!out.exists(), "no output on refused commit");
}

/// Regression: scripts without --doc keep the store-function sandbox behavior.
#[test]
fn test_script_without_doc_sandbox_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let script = tmp.path().join("s.rhai");
    std::fs::write(&script, "let k = store_put(\"hello\");\nstore_get(k)\n").unwrap();
    let (code, stdout, stderr) = run_stichos(&["script", script.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    assert!(parsed["output"].as_str().unwrap().contains("hello"));
    assert!(parsed["output_path"].is_null());
}

/// W8 follow-up: doc.xml_patch queues the raw escape hatch through the script
/// route — append_child on a corpus docx paragraph, committed, read back from
/// the output package.
#[test]
fn test_script_xml_patch_append_child_docx() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(corpus_docx(), &src).unwrap();
    std::fs::write(
        &script,
        r#"doc.xml_patch("word/document.xml", "//w:body/w:p[1]", "append_child", "<w:r><w:t xml:space=\"preserve\"> W8CLIPATCH</w:t></w:r>");
doc.commit();
"#,
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--direct",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    let ids = parsed["journal_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 1);
    assert!(ids[0].as_str().unwrap().starts_with("script-"));
    assert!(out.exists());

    let doc_xml = String::from_utf8_lossy(&zip_part_bytes(&out, "word/document.xml")).to_string();
    assert!(
        doc_xml.contains("W8CLIPATCH"),
        "appended run missing from output"
    );
    // The fragment carried the xml:space attribute through verbatim.
    assert!(doc_xml.contains(r#"xml:space="preserve""#));
}

/// W8 follow-up: doc.xml_patch set_attr through the script route on an xlsx
/// fixture — the marker attribute is byte-visible in the output part.
#[test]
fn test_script_xml_patch_set_attr_xlsx() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.xlsx");
    let out = tmp.path().join("out.xlsx");
    let script = tmp.path().join("s.rhai");
    write_min_xlsx(&src);
    std::fs::write(
        &script,
        "doc.xml_patch(\"xl/workbook.xml\", \"/*\", \"set_attr\", #{ \"zznetGuard\": \"ZZNETCLI\" });\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    assert!(out.exists());

    let wb = String::from_utf8_lossy(&zip_part_bytes(&out, "xl/workbook.xml")).to_string();
    assert!(
        wb.contains(r#"zznetGuard="ZZNETCLI""#),
        "marker attribute missing from output: {}",
        wb
    );
    // Pre-existing sheet markup preserved.
    assert!(wb.contains(r#"name="Sheet1""#));
}

/// W8 follow-up (INV-2): with --doc attached, apply_patch EXECUTES against the
/// attached document — the output sidecar is written and the marker is
/// byte-visible in it.
#[test]
fn test_script_apply_patch_executes_with_doc() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(corpus_docx(), &src).unwrap();
    // The path argument must match the attached document (consistency check).
    // The ops JSON is built with serde and escaped for the Rhai string literal.
    let ops_json = serde_json::json!([{
        "op": "xml_patch",
        "part": "word/document.xml",
        "xpath": "//w:body",
        "action": "set_attr",
        "attrs": { "w:guard": "ZZNETAPPLY" },
    }])
    .to_string();
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let rhai = format!(
        "let id = apply_patch(\"{}\", \"{}\");\nid;\n",
        escape(src.to_str().unwrap()),
        escape(&ops_json)
    );
    std::fs::write(&script, rhai).unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--direct",
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    let ids = parsed["journal_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 1, "one apply_patch = one journal entry");
    assert!(ids[0].as_str().unwrap().starts_with("script-"));
    assert!(out.exists(), "output sidecar written");

    let doc_xml = String::from_utf8_lossy(&zip_part_bytes(&out, "word/document.xml")).to_string();
    assert!(
        doc_xml.contains("ZZNETAPPLY"),
        "marker missing from output: {}",
        &doc_xml[..doc_xml.len().min(400)]
    );
}

/// W8 follow-up (INV-2): an apply_patch path inconsistent with the attached
/// document refuses honestly (RHI-E-007) and writes nothing.
#[test]
fn test_script_apply_patch_path_mismatch_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.docx");
    let out = tmp.path().join("out.docx");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(corpus_docx(), &src).unwrap();
    std::fs::write(&script, "apply_patch(\"some/other.docx\", \"[]\")\n").unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(parsed["success"], false);
    let diags = parsed["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["code"], "RHI-E-007");
    assert!(diags[0]["message"]
        .as_str()
        .unwrap()
        .contains("does not match the attached document"));
    assert!(parsed["journal_ids"].as_array().unwrap().is_empty());
    assert!(!out.exists(), "no output on refusal");
}

/// W8 follow-up (INV-2): xml_patch has no format gate, so an ODF document
/// accepts the op at queue time — and the ODF executor's honest ODF-E-020
/// refusal surfaces at commit as RHI-E-008 (nothing written).
#[test]
fn test_script_xml_patch_odf_refuses_at_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("in.odt");
    let out = tmp.path().join("out.odt");
    let script = tmp.path().join("s.rhai");
    std::fs::copy(
        format!(
            "{}/../../corpus/blobs/cjk-text-odt-001.odt",
            env!("CARGO_MANIFEST_DIR")
        ),
        &src,
    )
    .unwrap();
    std::fs::write(
        &script,
        "doc.xml_patch(\"content.xml\", \"//text:p\", \"remove\");\ndoc.commit();\n",
    )
    .unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(parsed["success"], false);
    let diags = parsed["diagnostics"].as_array().unwrap();
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0]["code"], "RHI-E-008");
    assert!(
        diags[0]["message"].as_str().unwrap().contains("ODF-E-020"),
        "message: {}",
        diags[0]["message"]
    );
    assert!(parsed["journal_ids"].as_array().unwrap().is_empty());
    assert!(!out.exists(), "no output on refusal");
}

/// W8: the default output path (<stem>.edited.<ext> beside the source) is used
/// when --output is omitted.
#[test]
fn test_script_default_output_path() {
    let tmp = tempfile::tempdir().unwrap();
    let src_xlsx = tmp.path().join("book.xlsx");
    write_min_xlsx(&src_xlsx);
    let script = tmp.path().join("s.rhai");
    std::fs::write(&script, "doc.append([7]);\ndoc.commit();\n").unwrap();

    let (code, stdout, stderr) = run_stichos(&[
        "script",
        script.to_str().unwrap(),
        "--doc",
        src_xlsx.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(code, 0, "stderr: {}", stderr);
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(
        parsed["success"], true,
        "diagnostics: {}",
        parsed["diagnostics"]
    );
    let default_out = tmp.path().join("book.edited.xlsx");
    assert!(default_out.exists(), "default output path not used");
    assert_eq!(
        parsed["output_path"].as_str().unwrap(),
        default_out.to_str().unwrap()
    );
}
