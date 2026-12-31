// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte-level correctness tests for DOCX surgical writes.
//!
//! These tests intentionally assert on serialized XML bytes, not only on
//! accepted patch diagnostics, because the prior failure mode was a patch that
//! reported success while leaving the package unchanged or emitting invalid
//! markup/relationships.

use std::collections::BTreeMap;
use std::io::{Cursor, Write};

use adapters_ooxml::docx_writer::DocxPatchWriter;
use adapters_ooxml::opc::{parse_opc, parse_rels_bytes, OpcPackage, Relationship};
use adapters_ooxml::opc_validate::validate_package_bytes;
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::ElementId;
use gp_core::patch::PatchOp;

const PNG_1X1: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\rIDATx\x9cb\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82";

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
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r></w:p><w:p><w:r><w:t>Third</w:t></w:r></w:p><w:p><w:r><w:t>Fourth</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#,
        xml_escape_text(text)
    );

    let document_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style></w:styles>"#;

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

fn xml_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn parse_package(data: &[u8]) -> OpcPackage {
    parse_opc(data).expect("output should parse as valid OPC")
}

fn part_bytes(pkg: &OpcPackage, uri: &str) -> Vec<u8> {
    pkg.parts
        .iter()
        .find(|p| p.uri == uri)
        .unwrap_or_else(|| panic!("expected part {} in OPC package", uri))
        .data
        .clone()
}

fn part_string(pkg: &OpcPackage, uri: &str) -> String {
    String::from_utf8_lossy(&part_bytes(pkg, uri)).into_owned()
}

fn assert_no_errors(diags: &[Diagnostic], context: &str) {
    let errors: Vec<&Diagnostic> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "{}: patch produced Error diagnostics: {:?}",
        context,
        errors
    );
}

fn assert_valid_package(data: &[u8], context: &str) {
    let diags = validate_package_bytes(data);
    assert_no_errors(&diags, context);
    parse_package(data);
}

fn apply_docx(data: &[u8], ops: Vec<PatchOp>, context: &str) -> Vec<u8> {
    let pkg = parse_package(data);
    let result = DocxPatchWriter::new(&pkg, ops).write();
    let output = match result {
        Ok(r) => {
            assert_no_errors(&r.diagnostics, context);
            r.output
        }
        Err(diags) => panic!("{}: patch returned Err: {:?}", context, diags),
    };
    assert_ne!(output, data, "{}: output is byte-identical", context);
    assert_valid_package(&output, context);
    output
}

fn relationships_before(data: &[u8], rels_uri: &str) -> Vec<Relationship> {
    let pkg = parse_package(data);
    parse_rels_bytes(&part_bytes(&pkg, rels_uri))
}

fn relationships_after(output: &[u8], rels_uri: &str) -> Vec<Relationship> {
    let pkg = parse_package(output);
    parse_rels_bytes(&part_bytes(&pkg, rels_uri))
}

fn assert_preserved_relationships(before: &[Relationship], after: &[Relationship]) {
    for old in before {
        assert!(
            after
                .iter()
                .any(|new| new.id == old.id && new.target == old.target),
            "relationship {} -> {} was not preserved",
            old.id,
            old.target
        );
    }
}

#[test]
fn replace_text_writes_escaped_text_into_document() {
    let data = sample_docx("Original");
    let replacement = r#"New "quoted" & <tag>"#;
    let output = apply_docx(
        &data,
        vec![PatchOp::ReplaceText {
            elem: ElementId::from_str("run:0"),
            old: "Original".to_string(),
            new: replacement.to_string(),
        }],
        "replace_text",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("New \"quoted\" &amp; &lt;tag&gt;"),
        "escaped replacement text missing from document.xml: {}",
        doc
    );
    assert!(
        !doc.contains("&amp;lt;"),
        "replacement text was double-escaped: {}",
        doc
    );
}

#[test]
fn set_style_writes_styles_xml_with_valid_escaped_style() {
    let data = sample_docx("Original");
    let output = apply_docx(
        &data,
        vec![PatchOp::SetStyle {
            style_id: "ProofStyle".to_string(),
            name: "Proof & <Style>".to_string(),
            style_type: "paragraph".to_string(),
            based_on: Some("Normal".to_string()),
            bold: Some(true),
            italic: None,
            font_name: Some("Calibri".to_string()),
            font_size_pt: Some(14.0),
        }],
        "set_style",
    );

    let pkg = parse_package(&output);
    let styles = part_string(&pkg, "word/styles.xml");
    assert!(
        styles.contains("w:styleId=\"ProofStyle\""),
        "style id missing from styles.xml: {}",
        styles
    );
    assert!(
        styles.contains("w:name w:val=\"Proof &amp; &lt;Style&gt;\""),
        "escaped style name missing from styles.xml: {}",
        styles
    );
    assert!(
        styles.contains("<w:b"),
        "bold run property missing from styles.xml: {}",
        styles
    );
    assert!(
        !styles.contains("&amp;amp;"),
        "style name was double-escaped: {}",
        styles
    );
}

#[test]
fn assign_style_inserts_prefixed_ppr_and_pstyle() {
    let data = sample_docx("Original");
    let output = apply_docx(
        &data,
        vec![PatchOp::AssignStyle {
            elem: ElementId::from_str("para:0"),
            style_id: "ProofStyle".to_string(),
        }],
        "assign_style",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("<w:pPr"),
        "paragraph properties missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("<w:pStyle"),
        "paragraph style assignment missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("w:val=\"ProofStyle\""),
        "style id not assigned in document.xml: {}",
        doc
    );
    assert!(
        !doc.contains("<pPr"),
        "unprefixed pPr was written to document.xml: {}",
        doc
    );
    assert!(
        !doc.contains("<pStyle"),
        "unprefixed pStyle was written to document.xml: {}",
        doc
    );
}

#[test]
fn add_hyperlink_preserves_rels_and_marks_external_target() {
    let data = sample_docx("Original");
    let rels_uri = "word/_rels/document.xml.rels";
    let before = relationships_before(&data, rels_uri);
    assert!(
        !before.is_empty(),
        "sample document should have relationships to preserve"
    );

    let output = apply_docx(
        &data,
        vec![PatchOp::AddHyperlink {
            elem: ElementId::from_str("para:0"),
            target: "https://example.com".to_string(),
            tooltip: Some("Example & \"tip\"".to_string()),
        }],
        "add_hyperlink",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("<w:hyperlink"),
        "hyperlink wrapper missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("r:id=\"rId"),
        "hyperlink relationship id missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("w:tooltip=\"Example &amp; &quot;tip&quot;\""),
        "escaped hyperlink tooltip missing from document.xml: {}",
        doc
    );

    let after = relationships_after(&output, rels_uri);
    assert_preserved_relationships(&before, &after);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "exactly one hyperlink relationship should be added"
    );
    let link = after
        .iter()
        .find(|r| r.target == "https://example.com")
        .expect("external hyperlink relationship missing");
    assert_eq!(link.target_mode.as_deref(), Some("External"));
    assert!(
        part_string(&pkg, rels_uri).contains("TargetMode=\"External\""),
        "TargetMode attribute missing from rels"
    );
}

#[test]
fn insert_picture_writes_media_rel_content_type_and_drawing() {
    let data = sample_docx("Original");
    let rels_uri = "word/_rels/document.xml.rels";
    let before = relationships_before(&data, rels_uri);

    let output = apply_docx(
        &data,
        vec![PatchOp::InsertPicture {
            slide_id: "para:0".to_string(),
            data: PNG_1X1.to_vec(),
            mime_type: "image/png".to_string(),
            alt_text: Some("Proof & \"pic\"".to_string()),
            x_pt: Some(72.0),
            y_pt: Some(72.0),
            width_pt: Some(72.0),
            height_pt: Some(72.0),
        }],
        "insert_picture",
    );

    let pkg = parse_package(&output);
    assert!(
        pkg.parts.iter().any(|p| p.uri == "word/media/image1.png"),
        "image media part missing"
    );
    assert_eq!(
        part_bytes(&pkg, "word/media/image1.png"),
        PNG_1X1,
        "media part should contain the supplied PNG bytes"
    );

    let ct = part_string(&pkg, "[Content_Types].xml");
    assert!(
        ct.contains("Extension=\"png\""),
        "png content type default missing from [Content_Types].xml: {}",
        ct
    );

    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("<w:drawing"),
        "drawing element missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("wp:inline"),
        "inline drawing namespace element missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("a:graphicData"),
        "graphic data missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("r:embed=\"rId"),
        "image relationship id missing from document.xml: {}",
        doc
    );
    assert!(
        doc.contains("descr=\"Proof &amp; &quot;pic&quot;\""),
        "escaped image alt text missing from document.xml: {}",
        doc
    );

    let after = relationships_after(&output, rels_uri);
    assert_preserved_relationships(&before, &after);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "exactly one image relationship should be added"
    );
    let image_rel = after
        .iter()
        .find(|r| r.target == "media/image1.png")
        .expect("image relationship missing");
    assert!(
        image_rel
            .relationship_type
            .ends_with("/relationships/image"),
        "image relationship has wrong type: {}",
        image_rel.relationship_type
    );
}

#[test]
fn combined_patch_preserves_existing_relationships_and_writes_all_effects() {
    let data = sample_docx("Original");
    let rels_uri = "word/_rels/document.xml.rels";
    let before = relationships_before(&data, rels_uri);

    let output = apply_docx(
        &data,
        vec![
            PatchOp::SetStyle {
                style_id: "ProofStyle".to_string(),
                name: "Proof & <Style>".to_string(),
                style_type: "paragraph".to_string(),
                based_on: Some("Normal".to_string()),
                bold: Some(true),
                italic: None,
                font_name: Some("Calibri".to_string()),
                font_size_pt: Some(14.0),
            },
            PatchOp::AssignStyle {
                elem: ElementId::from_str("para:0"),
                style_id: "ProofStyle".to_string(),
            },
            PatchOp::ReplaceText {
                elem: ElementId::from_str("run:1"),
                old: "Second".to_string(),
                new: "Combined & <proof>".to_string(),
            },
            PatchOp::AddHyperlink {
                elem: ElementId::from_str("para:2"),
                target: "https://example.com/proof".to_string(),
                tooltip: Some("Proof & \"tip\"".to_string()),
            },
            PatchOp::InsertPicture {
                slide_id: "para:3".to_string(),
                data: PNG_1X1.to_vec(),
                mime_type: "image/png".to_string(),
                alt_text: Some("Proof & \"pic\"".to_string()),
                x_pt: Some(72.0),
                y_pt: Some(72.0),
                width_pt: Some(72.0),
                height_pt: Some(72.0),
            },
        ],
        "combined_patch",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    let styles = part_string(&pkg, "word/styles.xml");
    let ct = part_string(&pkg, "[Content_Types].xml");

    assert!(styles.contains("w:styleId=\"ProofStyle\""));
    assert!(doc.contains("<w:pStyle"));
    assert!(doc.contains("Combined &amp; &lt;proof&gt;"));
    assert!(doc.contains("<w:hyperlink"));
    assert!(doc.contains("<w:drawing"));
    assert!(ct.contains("Extension=\"png\""));
    assert!(pkg.parts.iter().any(|p| p.uri == "word/media/image1.png"));

    let after = relationships_after(&output, rels_uri);
    assert_preserved_relationships(&before, &after);
    assert!(after
        .iter()
        .any(|r| r.target == "https://example.com/proof"));
    assert!(after.iter().any(|r| r.target == "media/image1.png"));
}

/// Regression (lead probe 2026-11-27): assigning a style to a paragraph that
/// ALREADY has a w:pPr/w:pStyle previously produced a start tag with a
/// redefined `w:val` attribute (xmllint: "Attribute w:val redefined").
#[test]
fn assign_style_replaces_existing_pstyle_without_attr_redefinition() {
    let mut parts = {
        let pkg = parse_package(&sample_docx("Original"));
        pkg.parts
            .into_iter()
            .map(|p| (p.uri.clone(), p.data))
            .collect::<BTreeMap<String, Vec<u8>>>()
    };
    let doc = String::from_utf8_lossy(&parts["word/document.xml"]).into_owned();
    let doc = doc.replacen(
        "<w:p><w:r><w:t>Original</w:t></w:r></w:p>",
        "<w:p><w:pPr><w:pStyle w:val=\"OldStyle\"/></w:pPr><w:r><w:t>Original</w:t></w:r></w:p>",
        1,
    );
    parts.insert("word/document.xml".to_string(), doc.into_bytes());
    let data = build_zip(&parts);

    let output = apply_docx(
        &data,
        vec![PatchOp::AssignStyle {
            elem: ElementId::from_str("para:0"),
            style_id: "NewStyle".to_string(),
        }],
        "assign_style_existing_pPr",
    );
    let pkg = parse_package(&output);
    let out_doc = part_string(&pkg, "word/document.xml");
    // exactly one w:val per pStyle start tag, value replaced
    let pstyle_tags: Vec<&str> = out_doc
        .split('<')
        .filter(|s| s.starts_with("w:pStyle"))
        .collect();
    assert_eq!(
        pstyle_tags.len(),
        1,
        "expected exactly one pStyle: {}",
        out_doc
    );
    let tag = pstyle_tags[0].split('>').next().unwrap_or("");
    let val_count = tag.matches("w:val=").count();
    assert_eq!(
        val_count, 1,
        "pStyle start tag must have exactly one w:val attribute, got {}: {}",
        val_count, tag
    );
    assert!(tag.contains("NewStyle"), "style not replaced: {}", tag);
    assert!(
        !out_doc.contains("OldStyle"),
        "old style still present: {}",
        out_doc
    );
    assert_valid_package(&output, "assign_style_existing_pPr");
}

// ---------------------------------------------------------------------------
// G5b (2026-12-30): docx table-style NAME-form resolution + OOX-E-103
// refusal.  The python-docx `table.style = "Table Grid"` wire form names the
// STYLE, not its styleId — the pre-G5b writer copied the value verbatim,
// writing a dangling styleId that python-docx silently reads back as
// "Normal Table" (a mis-apply with no diagnostic).
// ---------------------------------------------------------------------------

#[test]
fn add_table_style_name_form_resolves_to_style_id() {
    // G5b: the NAME wire form resolves to the matching style's styleId —
    // the fixture's "Table Grid" style carries styleId "TableGrid".
    let data = sample_docx("Original");
    let output = apply_docx(
        &data,
        vec![PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 2,
            cols: 2,
            data: Some(vec![vec!["a".into(), "b".into()]]),
            style: Some("Table Grid".to_string()),
        }],
        "add_table_style_name_form",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("<w:tblStyle w:val=\"TableGrid\"/>"),
        "the name form must resolve to the matching styleId: {}",
        doc
    );
    assert!(
        !doc.contains("\"Table Grid\""),
        "the style NAME must never be written as the styleId: {}",
        doc
    );
}

#[test]
fn add_table_style_id_form_stays_verbatim() {
    // G5b back-compat: the styleId form resolves verbatim (the pre-G5b wire
    // bytes are unchanged when the value IS a real styleId).
    let data = sample_docx("Original");
    let output = apply_docx(
        &data,
        vec![PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 1,
            cols: 1,
            data: None,
            style: Some("TableGrid".to_string()),
        }],
        "add_table_style_id_form",
    );

    let pkg = parse_package(&output);
    let doc = part_string(&pkg, "word/document.xml");
    assert!(
        doc.contains("<w:tblStyle w:val=\"TableGrid\"/>"),
        "the styleId form must be written verbatim: {}",
        doc
    );
}

#[test]
fn add_table_unknown_style_refuses_oox_e_103() {
    // G5b: a value matching neither a styleId nor a style name refuses
    // honestly — the op must NOT apply (no table, no dangling tblStyle).
    let data = sample_docx("Original");
    let pkg = parse_package(&data);
    let result = DocxPatchWriter::new(
        &pkg,
        vec![PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 2,
            cols: 2,
            data: None,
            style: Some("No Such Style".to_string()),
        }],
    )
    .write();
    let result = match result {
        Ok(r) => r,
        Err(diags) => panic!("the refusal rides the diagnostics envelope: {diags:?}"),
    };
    let refusal = result
        .diagnostics
        .iter()
        .find(|d| d.code == "OOX-E-103")
        .expect("OOX-E-103 refusal");
    assert_eq!(refusal.severity, Severity::Error);
    // All-or-nothing: the refused op must not leave the table behind.
    let doc = part_string(&parse_package(&result.output), "word/document.xml");
    assert!(
        !doc.contains("<w:tbl"),
        "the refused op must not add the table: {doc}"
    );
    assert!(
        !doc.contains("w:tblStyle"),
        "the refused op must not write a tblStyle: {doc}"
    );
}
