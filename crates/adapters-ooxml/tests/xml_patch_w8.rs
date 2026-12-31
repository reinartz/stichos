// SPDX-License-Identifier: MIT OR Apache-2.0
//! W8 integration tests — `PatchOp::XmlPatch` (the raw-XML escape hatch)
//! driven through the FULL executor path (`OoxmlExecutor::execute`), which
//! runs the `xml_patch` package pre-pass before the format writers.
//!
//! Coverage beyond the `capability_guard.rs` raw_xml write probes:
//! * byte-diff honesty — the fold against the ORIGINAL package (the commit
//!   runs against the patched one): `changed_parts`, `byte_diffs` before/after
//!   hashes, `changed_element_ids`;
//! * all three actions (set_attr / append_child / remove) end-to-end;
//! * every refusal code at the executor layer (OOX-E-075…079);
//! * the layering: a policy that passes the base heuristic but fails the
//!   real-part gate still refuses (OOX-E-079 wins inside the pre-pass);
//! * revisions warning (OOX-W-400), dry-run (Wave E4: truthful in-memory
//!   preview — real counts, no writes at this layer), mixed batches
//!   (XmlPatch + writer op), multi-part batches, untouched-part byte equality.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use adapters_ooxml::commit::CommitContext;
use adapters_ooxml::executor::OoxmlExecutor;
use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use gp_core::diagnostics::Severity;
use gp_core::executor::{ExecutorConfig, FormatType};
use gp_core::ir::ElementId;
use gp_core::patch::{PatchOp, XmlPatchAction};
use gp_core::policy::{DeniedAction, EditPolicy};

// ---------------------------------------------------------------------------
// Fixtures (same shapes as capability_guard.rs / docx_write_correctness.rs)
// ---------------------------------------------------------------------------

fn build_zip(uri_map: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (uri, data) in uri_map {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

fn sample_docx(text: &str) -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;

    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        text
    );

    let document_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.into_bytes());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        document_rels.to_vec(),
    );
    parts.insert("word/styles.xml".to_string(), styles.to_vec());
    build_zip(&parts)
}

fn sample_xlsx() -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;

    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#;

    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:B2"/><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="15"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1" t="inlineStr"><is><t>Value</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Alpha</t></is></c><c r="B2"><v>42</v></c></row></sheetData><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/></worksheet>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/styles.xml".to_string(), styles.to_vec());
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());
    build_zip(&parts)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn zip_parts(data: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut zf = zip::ZipArchive::new(Cursor::new(data.to_vec())).expect("output must be a zip");
    let mut out = BTreeMap::new();
    for i in 0..zf.len() {
        let mut f = zf.by_index(i).expect("zip entry");
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).expect("read zip entry");
        out.insert(f.name().to_string(), buf);
    }
    out
}

fn exec(
    bytes: &[u8],
    format: FormatType,
    ops: &[PatchOp],
    config: ExecutorConfig,
) -> gp_core::executor::ExecuteResult {
    OoxmlExecutor::new(config).execute(bytes, format, ops)
}

fn exec_docx(bytes: &[u8], ops: &[PatchOp]) -> gp_core::executor::ExecuteResult {
    exec(bytes, FormatType::Docx, ops, ExecutorConfig::default())
}

fn set_attr_op(part: &str, xpath: &str, name: &str, value: &str) -> PatchOp {
    let mut attrs = BTreeMap::new();
    attrs.insert(name.to_string(), value.to_string());
    PatchOp::XmlPatch {
        part: part.to_string(),
        xpath: xpath.to_string(),
        action: XmlPatchAction::SetAttr,
        xml: None,
        attrs: Some(attrs),
    }
}

fn remove_op(part: &str, xpath: &str) -> PatchOp {
    PatchOp::XmlPatch {
        part: part.to_string(),
        xpath: xpath.to_string(),
        action: XmlPatchAction::Remove,
        xml: None,
        attrs: None,
    }
}

fn assert_refused(res: &gp_core::executor::ExecuteResult, code: &str, what: &str) {
    assert!(
        !res.accepted,
        "{what}: expected refusal, got accepted output"
    );
    assert!(
        res.output.is_empty(),
        "{what}: a refused batch must not emit bytes"
    );
    assert!(
        res.diagnostics.iter().any(|d| d.code == code),
        "{what}: expected {code}, got {:?}",
        res.diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// The derived element id the executor pre-pass reports for one op —
/// mirrors `gp_core::patch::apply_op`'s IR marker.
fn derived_id(part: &str, action: &XmlPatchAction, xpath: &str) -> String {
    ElementId::derive("xml_patch", &[part, action.as_str()], &xpath.to_string())
        .as_str()
        .to_string()
}

// ---------------------------------------------------------------------------
// Acceptance + byte-diff honesty (docx)
// ---------------------------------------------------------------------------

#[test]
fn docx_set_attr_end_to_end_with_honest_diffs() {
    let input = sample_docx("anchor");
    let xpath = "//w:body";
    let res = exec_docx(
        &input,
        &[set_attr_op("word/document.xml", xpath, "w:guard", "1")],
    );
    assert!(
        res.accepted,
        "docx xml_patch refused: {:?}",
        res.diagnostics
    );
    assert!(
        res.diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "unexpected error diagnostics: {:?}",
        res.diagnostics
    );

    // The attribute is byte-visible in the output part.
    let out_parts = zip_parts(&res.output);
    let doc = String::from_utf8_lossy(&out_parts["word/document.xml"]);
    assert!(
        doc.contains("w:guard=\"1\""),
        "set_attr not byte-visible: {doc}"
    );
    // The output package stays OPC-valid.
    let vdiags = validate_package_bytes(&res.output);
    assert!(
        vdiags.iter().all(|d| d.severity != Severity::Error),
        "output failed OPC validation: {vdiags:?}"
    );

    // Byte-diff honesty: the target part reports changed=true with the
    // BEFORE hash taken against the ORIGINAL package (not the patched one
    // the commit ran against) and the AFTER hash of the output bytes.
    let orig_pkg = parse_opc(&input).expect("input parses");
    let orig_doc = orig_pkg
        .parts
        .iter()
        .find(|p| p.uri == "word/document.xml")
        .expect("original part present");
    let diff = res
        .byte_diffs
        .iter()
        .find(|d| d.part_uri == "word/document.xml")
        .expect("byte diff entry for the target part");
    assert!(diff.changed, "target part must report changed=true");
    assert_eq!(
        diff.before_hash.as_deref(),
        Some(CommitContext::sha256(&orig_doc.data).as_str()),
        "before_hash must be the ORIGINAL part hash"
    );
    assert_eq!(
        diff.after_hash.as_deref(),
        Some(CommitContext::sha256(&out_parts["word/document.xml"]).as_str()),
        "after_hash must be the OUTPUT part hash"
    );
    assert!(
        res.changed_parts.iter().any(|p| p == "word/document.xml"),
        "changed_parts must list the target: {:?}",
        res.changed_parts
    );
    assert!(
        !res.unchanged_parts.iter().any(|p| p == "word/document.xml"),
        "the target must not sit in unchanged_parts"
    );

    // Journal-visible element id: the derived xml_patch marker.
    assert!(
        res.changed_element_ids
            .iter()
            .any(|id| id == &derived_id("word/document.xml", &XmlPatchAction::SetAttr, xpath)),
        "changed_element_ids missing the derived marker: {:?}",
        res.changed_element_ids
    );
}

#[test]
fn docx_append_child_end_to_end() {
    let input = sample_docx("anchor");
    let op = PatchOp::XmlPatch {
        part: "word/document.xml".to_string(),
        xpath: "//w:p[1]".to_string(),
        action: XmlPatchAction::AppendChild,
        xml: Some(r#"<w:r><w:t xml:space="preserve"> appended</w:t></w:r>"#.to_string()),
        attrs: None,
    };
    let res = exec_docx(&input, &[op]);
    assert!(res.accepted, "append_child refused: {:?}", res.diagnostics);
    let out_parts = zip_parts(&res.output);
    let doc = String::from_utf8_lossy(&out_parts["word/document.xml"]).to_string();
    assert!(doc.contains("appended"), "appended run missing: {doc}");
    // The appended fragment must not corrupt the package.
    let vdiags = validate_package_bytes(&res.output);
    assert!(
        vdiags.iter().all(|d| d.severity != Severity::Error),
        "output failed OPC validation: {vdiags:?}"
    );
    assert!(
        res.changed_parts.iter().any(|p| p == "word/document.xml"),
        "changed_parts must list the target"
    );
}

#[test]
fn docx_remove_end_to_end() {
    let input = sample_docx("anchor");
    let res = exec_docx(&input, &[remove_op("word/document.xml", "//w:p[2]")]);
    assert!(res.accepted, "remove refused: {:?}", res.diagnostics);
    let out_parts = zip_parts(&res.output);
    let doc = String::from_utf8_lossy(&out_parts["word/document.xml"]).to_string();
    assert!(!doc.contains("Second"), "removed paragraph survived: {doc}");
    assert!(doc.contains("anchor"), "kept paragraph vanished: {doc}");
    let vdiags = validate_package_bytes(&res.output);
    assert!(
        vdiags.iter().all(|d| d.severity != Severity::Error),
        "output failed OPC validation: {vdiags:?}"
    );
}

#[test]
fn untouched_parts_stay_byte_identical() {
    let input = sample_docx("anchor");
    let res = exec_docx(
        &input,
        &[set_attr_op("word/document.xml", "//w:body", "w:guard", "1")],
    );
    assert!(res.accepted);
    let before = zip_parts(&input);
    let after = zip_parts(&res.output);
    assert_eq!(before.len(), after.len(), "part set changed");
    for (uri, data) in &before {
        if uri == "word/document.xml" {
            continue;
        }
        assert_eq!(
            after.get(uri).unwrap_or_else(|| panic!("{uri} vanished")),
            data,
            "untouched part {uri} was re-encoded"
        );
    }
}

#[test]
fn multi_part_batch_patches_both() {
    let input = sample_docx("anchor");
    let res = exec_docx(
        &input,
        &[
            set_attr_op("word/document.xml", "//w:body", "w:guard", "1"),
            set_attr_op("word/styles.xml", "/w:styles", "w:guard", "2"),
        ],
    );
    assert!(
        res.accepted,
        "multi-part batch refused: {:?}",
        res.diagnostics
    );
    let out_parts = zip_parts(&res.output);
    let doc = String::from_utf8_lossy(&out_parts["word/document.xml"]);
    let styles = String::from_utf8_lossy(&out_parts["word/styles.xml"]);
    assert!(doc.contains("w:guard=\"1\""), "document.xml patch missing");
    assert!(styles.contains("w:guard=\"2\""), "styles.xml patch missing");
    for uri in ["word/document.xml", "word/styles.xml"] {
        assert!(
            res.changed_parts.iter().any(|p| p == uri),
            "{uri} missing from changed_parts: {:?}",
            res.changed_parts
        );
    }
}

#[test]
fn mixed_batch_xml_patch_plus_writer_op() {
    let input = sample_docx("anchor");
    let res = exec_docx(
        &input,
        &[
            // Pre-pass first (attribute on the body), writer op second
            // (paragraph insert) — both must land in one commit.
            set_attr_op("word/document.xml", "//w:body", "w:guard", "1"),
            PatchOp::DocxAddParagraph {
                anchor: ElementId::from_str("para:0"),
                content: "added".into(),
                style: None,
                runs: None,
            },
        ],
    );
    assert!(res.accepted, "mixed batch refused: {:?}", res.diagnostics);
    let out_parts = zip_parts(&res.output);
    let doc = String::from_utf8_lossy(&out_parts["word/document.xml"]).to_string();
    assert!(
        doc.contains("w:guard=\"1\""),
        "escape-hatch edit missing: {doc}"
    );
    assert!(doc.contains("added"), "writer op missing: {doc}");
}

// ---------------------------------------------------------------------------
// Acceptance + byte-diff honesty (xlsx)
// ---------------------------------------------------------------------------

#[test]
fn xlsx_set_attr_end_to_end_with_honest_diffs() {
    let input = sample_xlsx();
    let res = exec(
        &input,
        FormatType::Xlsx,
        &[set_attr_op(
            "xl/worksheets/sheet1.xml",
            "//c[@r='A1']",
            "customGuard",
            "yes",
        )],
        ExecutorConfig::default(),
    );
    assert!(
        res.accepted,
        "xlsx xml_patch refused: {:?}",
        res.diagnostics
    );
    let out_parts = zip_parts(&res.output);
    let sheet = String::from_utf8_lossy(&out_parts["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet.contains("customGuard=\"yes\""),
        "set_attr not byte-visible: {sheet}"
    );
    let orig_pkg = parse_opc(&input).expect("input parses");
    let orig_sheet = orig_pkg
        .parts
        .iter()
        .find(|p| p.uri == "xl/worksheets/sheet1.xml")
        .expect("original sheet present");
    let diff = res
        .byte_diffs
        .iter()
        .find(|d| d.part_uri == "xl/worksheets/sheet1.xml")
        .expect("byte diff entry");
    assert!(diff.changed);
    assert_eq!(
        diff.before_hash.as_deref(),
        Some(CommitContext::sha256(&orig_sheet.data).as_str()),
        "before_hash must be the ORIGINAL sheet hash"
    );
}

// ---------------------------------------------------------------------------
// Refusals at the executor layer (INV-2: every refusal carries a code)
// ---------------------------------------------------------------------------

#[test]
fn missing_part_refuses_e075() {
    let input = sample_docx("anchor");
    let res = exec_docx(&input, &[remove_op("word/nope.xml", "//w:p")]);
    assert_refused(&res, "OOX-E-075", "docx missing part");
}

#[test]
fn zero_match_refuses_e076() {
    let input = sample_docx("anchor");
    let res = exec_docx(&input, &[remove_op("word/document.xml", "//w:nope")]);
    assert_refused(&res, "OOX-E-076", "docx zero-match");
}

#[test]
fn malformed_xpath_refuses_e077() {
    let input = sample_docx("anchor");
    let res = exec_docx(&input, &[remove_op("word/document.xml", "w:body")]);
    assert_refused(&res, "OOX-E-077", "docx malformed xpath");
    // Unsupported axis syntax is a parse refusal too — never a silent no-op.
    let res = exec_docx(&input, &[remove_op("word/document.xml", "//w:p/..")]);
    assert_refused(&res, "OOX-E-077", "docx parent axis");
}

#[test]
fn bad_operand_refuses_e078() {
    let input = sample_docx("anchor");
    // set_attr without attrs.
    let op = PatchOp::XmlPatch {
        part: "word/document.xml".to_string(),
        xpath: "//w:body".to_string(),
        action: XmlPatchAction::SetAttr,
        xml: None,
        attrs: None,
    };
    let res = exec_docx(&input, &[op]);
    assert_refused(&res, "OOX-E-078", "docx set_attr without attrs");
    // remove of the document root (tree-corruption guard).
    let res = exec_docx(&input, &[remove_op("word/document.xml", "/w:document")]);
    assert_refused(&res, "OOX-E-078", "docx remove root");
}

#[test]
fn failed_batch_keeps_the_original_package() {
    let input = sample_docx("anchor");
    // One good op + one refusing op → the WHOLE batch fails, no bytes.
    let res = exec_docx(
        &input,
        &[
            set_attr_op("word/document.xml", "//w:body", "w:guard", "1"),
            remove_op("word/document.xml", "//w:nope"),
        ],
    );
    assert_refused(&res, "OOX-E-076", "atomic batch");
}

#[test]
fn policy_passing_the_heuristic_but_not_the_part_gate_refuses_e079() {
    // The base `check_policy` runs over HEURISTIC pseudo-parts ("word/" and
    // friends, from marker strings); this policy allows the "word/" marker
    // but not the real part URI "word/document.xml" — the authoritative C10
    // part-level gate inside the pre-pass must refuse with OOX-E-079 (the
    // layering documented in the xml_patch module docs).
    let input = sample_docx("anchor");
    let policy = EditPolicy {
        allowed_parts: vec!["word/".to_string()],
        denied_actions: vec![],
        max_parts_modified: None,
    };
    let config = ExecutorConfig {
        policy: Some(policy),
        ..ExecutorConfig::default()
    };
    let res = exec(
        &input,
        FormatType::Docx,
        &[set_attr_op("word/document.xml", "//w:body", "w:guard", "1")],
        config,
    );
    assert!(
        !res.accepted,
        "policy-denied part must refuse, got accepted"
    );
    assert!(
        res.diagnostics.iter().any(|d| d.code == "OOX-E-079"),
        "expected OOX-E-079 from the part-level gate, got {:?}",
        res.diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
    // The base layer recorded its heuristic violations alongside.
    assert!(
        !res.policy_violations.is_empty(),
        "base check_policy violations should be recorded"
    );
}

#[test]
fn permissive_policy_allows_the_escape_hatch() {
    // The executor default (policy: None) is permissive for MacroPartWrite;
    // an explicit allow-all policy must behave the same.
    let input = sample_docx("anchor");
    let policy = EditPolicy {
        allowed_parts: vec!["**".to_string()],
        denied_actions: vec![DeniedAction::DeletePart],
        max_parts_modified: None,
    };
    let config = ExecutorConfig {
        policy: Some(policy),
        ..ExecutorConfig::default()
    };
    let res = exec(
        &input,
        FormatType::Docx,
        &[set_attr_op("word/document.xml", "//w:body", "w:guard", "1")],
        config,
    );
    assert!(
        res.accepted,
        "allow-all policy must not refuse: {:?}",
        res.diagnostics
    );
}

// ---------------------------------------------------------------------------
// Revisions warning + dry-run
// ---------------------------------------------------------------------------

#[test]
fn revisions_mode_warns_e0400() {
    let input = sample_docx("anchor");
    let config = ExecutorConfig {
        revisions: true,
        author: Some("tester".to_string()),
        ..ExecutorConfig::default()
    };
    let res = exec(
        &input,
        FormatType::Docx,
        &[set_attr_op("word/document.xml", "//w:body", "w:guard", "1")],
        config,
    );
    assert!(
        res.accepted,
        "revisions-mode batch refused: {:?}",
        res.diagnostics
    );
    assert!(
        res.diagnostics.iter().any(|d| d.code == "OOX-W-400"),
        "revisions mode must warn that raw edits are not revision-tracked: {:?}",
        res.diagnostics
    );
}

/// Wave E4 (defect H4) semantic flip of the old `dry_run_emits_no_bytes`:
/// the dry-run preview now runs the REAL in-memory pipeline, so the result
/// carries the computed output bytes and the TRUTHFUL part counts — nothing
/// is WRITTEN (the executor only computes; the write/journal gating lives in
/// the caller, apply_tool, behind `!dry_run` — covered at the CLI layer by
/// preview_truth_e4.rs).
#[test]
fn dry_run_preview_is_truthful_in_memory() {
    let input = sample_docx("anchor");
    let config = ExecutorConfig {
        dry_run: true,
        ..ExecutorConfig::default()
    };
    let res = exec(
        &input,
        FormatType::Docx,
        &[set_attr_op("word/document.xml", "//w:body", "w:guard", "1")],
        config,
    );
    assert!(
        res.accepted,
        "dry-run must not refuse: {:?}",
        res.diagnostics
    );
    assert!(
        !res.output.is_empty(),
        "the preview computes the output in memory (no writes at this layer)"
    );
    assert_eq!(
        res.changed_parts,
        vec!["word/document.xml".to_string()],
        "the preview must report the REAL changed part"
    );
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.code == "GP-I-001" && d.message == "Dry-run: 1 ops would modify 1 parts"),
        "dry-run must report the TRUTHFUL GP-I-001 counts: {:?}",
        res.diagnostics
    );
}
