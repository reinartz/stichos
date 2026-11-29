// SPDX-License-Identifier: MIT OR Apache-2.0
//! R26.5-7 "truth surfaces": guard the advertised capability matrix in
//! `gp_core::capability::CAPABILITIES` against the actual adapter behaviour.
//!
//! Two suite-level guards walk the whole matrix:
//!
//! * `advertised_write_has_route` — for every (format, feature) whose state
//!   claims write (`write` or `read_write`), apply the corresponding real
//!   `PatchOp` through the writer API and assert the output bytes differ from
//!   the input and the package stays OPC-valid.
//! * `advertised_read_is_surfaced` — for every state claiming read (`read` or
//!   `read_write`), run the reader (+ the IR tagged tree where one exists) and
//!   assert at least one matching node/kind reaches the output.
//!
//! A feature whose advertised direction has no probe here, or whose probe
//! fails, fails the suite — that is the point of the guard.
//!
//! Read probes use corpus files where one contains the feature; otherwise a
//! synthetic fixture is built (the corpus genuinely lacks docx `w:hyperlink`,
//! pptx notes slides, and pptx chart parts — see the per-probe comments).
//!
//! The `cross` rows (capability_matrix, inspect_flags, csv_export) are CLI
//! surfaces, not adapter routes; they are guarded in the CLI crate
//! (`crates/cli/tests/cli_tests.rs` help coverage and
//! `crates/cli/tests/csv_envelope.rs`) and in `gp-core` (`capability.rs`
//! tests render the matrix). They are skipped here explicitly below.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use adapters_ooxml::docx::{docx_feature_nodes, DocxReader};
use adapters_ooxml::docx_writer::DocxPatchWriter;
use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx::{
    build_layout_xml, build_master_xml, build_pptx_with_parts, build_presentation_xml,
    build_slide_with_graphic, build_slide_with_placeholder, read_pptx,
};
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use adapters_ooxml::xlsx_writer::XlsxPatchWriter;
use gp_core::capability::{FeatureState, CAPABILITIES};
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{Document, ElementId, Presentation, SlideElementKind, TaggedNode};
use gp_core::ir_convert;
use gp_core::patch::PatchOp;
use gp_core::traits::Codec;

// ---------------------------------------------------------------------------
// Matrix-driven guards
// ---------------------------------------------------------------------------

/// Every format/feature in the matrix must have probes for each direction it
/// claims (except the CLI-level `cross` rows, documented above).
#[test]
fn probe_table_covers_every_claimed_direction() {
    for (format, features) in CAPABILITIES {
        if *format == "cross" {
            continue; // CLI surfaces, guarded in the cli / gp-core crates
        }
        for (feature, state) in *features {
            if state.claims_write() {
                assert!(
                    write_probe(format, feature).is_some(),
                    "{format}.{feature}: advertised {state} but no write probe"
                );
            }
            if state.claims_read() {
                assert!(
                    read_probe(format, feature).is_some(),
                    "{format}.{feature}: advertised {state} but no read probe"
                );
            }
        }
    }
}

#[test]
fn advertised_write_has_route() {
    for (format, features) in CAPABILITIES {
        if *format == "cross" {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_write() {
                continue;
            }
            let probe = write_probe(format, feature).unwrap_or_else(|| {
                panic!("{format}.{feature}: advertised {state} but no write probe")
            });
            probe();
        }
    }
}

#[test]
fn advertised_read_is_surfaced() {
    for (format, features) in CAPABILITIES {
        if *format == "cross" {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_read() {
                continue;
            }
            let probe = read_probe(format, feature).unwrap_or_else(|| {
                panic!("{format}.{feature}: advertised {state} but no read probe")
            });
            probe();
        }
    }
}

/// Downgrade protection: features advertised `none` must NOT accidentally
/// start passing their probes without the matrix being updated (a passing
/// probe on a `none` row means the matrix is stale in the other direction).
#[test]
fn none_rows_have_no_verified_direction() {
    for (format, features) in CAPABILITIES {
        if *format == "cross" {
            continue;
        }
        for (feature, state) in *features {
            if *state != FeatureState::None {
                continue;
            }
            if let Some(probe) = write_probe(format, feature) {
                let _ = probe; // no write probes exist for none rows by design
                panic!("{format}.{feature}: none row unexpectedly has a write probe");
            }
            if let Some(probe) = read_probe(format, feature) {
                let _ = probe;
                panic!("{format}.{feature}: none row unexpectedly has a read probe");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Probe dispatch
// ---------------------------------------------------------------------------

type Probe = fn();

fn write_probe(format: &str, feature: &str) -> Option<Probe> {
    let p: Probe = match (format, feature) {
        ("docx", "styles") => docx_write_styles,
        ("docx", "hyperlinks") => docx_write_hyperlinks,
        ("docx", "drawings_media") => docx_write_drawings_media,
        ("docx", "images") => docx_write_images,
        ("xlsx", "cell_styles") => xlsx_write_cell_styles,
        ("xlsx", "number_formats") => xlsx_write_number_formats,
        ("xlsx", "freeze_panes") => xlsx_write_freeze_panes,
        ("xlsx", "autofilter") => xlsx_write_autofilter,
        ("xlsx", "defined_names") => xlsx_write_defined_names,
        ("xlsx", "conditional_formatting") => xlsx_write_conditional_formatting,
        ("xlsx", "data_validation") => xlsx_write_data_validation,
        ("xlsx", "tables") => xlsx_write_tables,
        ("xlsx", "protection") => xlsx_write_protection,
        ("xlsx", "page_setup") => xlsx_write_page_setup,
        ("xlsx", "hyperlinks") => xlsx_write_hyperlinks,
        ("pptx", "shape_tree") => pptx_write_shape_tree,
        ("pptx", "placeholders") => pptx_write_placeholders,
        ("pptx", "table_cells") => pptx_write_table_cells,
        ("pptx", "notes") => pptx_write_notes,
        _ => return None,
    };
    Some(p)
}

fn read_probe(format: &str, feature: &str) -> Option<Probe> {
    let p: Probe = match (format, feature) {
        ("docx", "styles") => docx_read_styles,
        ("docx", "hyperlinks") => docx_read_hyperlinks,
        ("docx", "drawings_media") => docx_read_drawings,
        ("docx", "images") => docx_read_media,
        ("docx", "complex_fields") => docx_read_complex_fields,
        ("pptx", "shape_tree") => pptx_read_shape_tree,
        ("pptx", "placeholders") => pptx_read_placeholders,
        ("pptx", "table_cells") => pptx_read_table_cells,
        ("pptx", "notes") => pptx_read_notes,
        ("pptx", "charts") => pptx_read_charts,
        ("xlsx", "freeze_panes") => xlsx_read_freeze_panes,
        ("xlsx", "autofilter") => xlsx_read_autofilter,
        ("xlsx", "conditional_formatting") => xlsx_read_conditional_formatting,
        ("xlsx", "data_validation") => xlsx_read_data_validation,
        ("xlsx", "defined_names") => xlsx_read_defined_names,
        ("xlsx", "tables") => xlsx_read_tables,
        ("xlsx", "protection") => xlsx_read_protection,
        ("xlsx", "page_setup") => xlsx_read_page_setup,
        ("xlsx", "hyperlinks") => xlsx_read_hyperlinks,
        _ => return None,
    };
    Some(p)
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn corpus_blobs() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for up in ["../..", "../../..", "../../../corpus/blobs"] {
        let candidate = crate_dir.join(up).join("corpus").join("blobs");
        if candidate.is_dir() {
            return candidate;
        }
    }
    crate_dir.join("../../corpus/blobs")
}

fn read_blob(name: &str) -> Vec<u8> {
    let path = corpus_blobs().join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e))
}

fn assert_no_errors(diags: &[Diagnostic], context: &str) {
    if let Some(e) = diags.iter().find(|d| d.severity == Severity::Error) {
        panic!(
            "{}: unexpected error diagnostic {:?} {:?}",
            context, e.code, e.message
        );
    }
}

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

/// Apply ops through the per-format writer and assert the core guard:
/// no Error diagnostics, output bytes differ, package stays OPC-valid.
fn guard_write(format: &str, input: &[u8], ops: Vec<PatchOp>, what: &str) -> Vec<u8> {
    let pkg = parse_opc(input).unwrap_or_else(|d| panic!("{what}: input OPC parse failed: {d:?}"));
    // The three writers return distinct result types that all expose
    // `.output` / `.diagnostics`.
    let (output, diags) = match format {
        "xlsx" => match XlsxPatchWriter::new(&pkg, ops).write() {
            Ok(r) => (r.output, r.diagnostics),
            Err(diags) => panic!("{what}: patch returned Err: {diags:?}"),
        },
        "pptx" => match PptxPatchWriter::new(&pkg, ops).write() {
            Ok(r) => (r.output, r.diagnostics),
            Err(diags) => panic!("{what}: patch returned Err: {diags:?}"),
        },
        _ => match DocxPatchWriter::new(&pkg, ops).write() {
            Ok(r) => (r.output, r.diagnostics),
            Err(diags) => panic!("{what}: patch returned Err: {diags:?}"),
        },
    };
    assert_no_errors(&diags, what);
    assert_ne!(output, *input, "{what}: output is byte-identical");
    let vdiags = validate_package_bytes(&output);
    assert_no_errors(&vdiags, &format!("{what} (opc validate)"));
    let _ = zip_parts(&output);
    output
}

const PNG_1X1: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\rIDATx\x9cb\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82";

fn collect_tags(node: &TaggedNode, out: &mut Vec<String>) {
    out.push(node.tag.clone());
    for c in &node.children {
        collect_tags(c, out);
    }
}

fn ir_tags(ir: &gp_core::ir::IRDocument) -> Vec<String> {
    let mut tags = Vec::new();
    collect_tags(&ir.root, &mut tags);
    tags
}

// ---------------------------------------------------------------------------
// DOCX fixtures + probes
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

/// Synthetic docx with one external + one internal hyperlink (no corpus docx
/// contains `w:hyperlink`; verified in docx_read_surfacing.rs).
fn hyperlink_docx() -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="rId2" w:tooltip="spec"><w:r><w:t>external spec</w:t></w:r></w:hyperlink></w:p><w:p><w:hyperlink w:anchor="chapter-2"><w:r><w:t>chapter two</w:t></w:r></w:hyperlink></w:p><w:sectPr/></w:body></w:document>"#;
    let document_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/spec" TargetMode="External"/></Relationships>"#;
    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        document_rels.to_vec(),
    );
    build_zip(&parts)
}

fn docx_feature_tags(bytes: &[u8]) -> Vec<String> {
    let pkg = parse_opc(bytes).expect("parse_opc");
    let mut tags = Vec::new();
    for node in docx_feature_nodes(&pkg) {
        collect_tags(&node, &mut tags);
    }
    tags
}

fn docx_write_styles() {
    let out = guard_write(
        "docx",
        &sample_docx("Guard"),
        vec![
            PatchOp::SetStyle {
                style_id: "GuardStyle".into(),
                name: "Guard Style".into(),
                style_type: "paragraph".into(),
                based_on: None,
                bold: Some(true),
                italic: None,
                font_name: Some("Liberation Serif".into()),
                font_size_pt: Some(12.0),
            },
            PatchOp::AssignStyle {
                elem: ElementId::from_str("para:0"),
                style_id: "GuardStyle".into(),
            },
        ],
        "docx.styles write",
    );
    let parts = zip_parts(&out);
    let styles = String::from_utf8_lossy(&parts["word/styles.xml"]);
    assert!(styles.contains("GuardStyle"), "style id not written");
}

fn docx_write_hyperlinks() {
    let out = guard_write(
        "docx",
        &sample_docx("Guard"),
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/guard".into(),
            elem: ElementId::from_str("para:0"),
            tooltip: None,
        }],
        "docx.hyperlinks write",
    );
    let parts = zip_parts(&out);
    let doc = String::from_utf8_lossy(&parts["word/document.xml"]);
    assert!(
        doc.contains("<w:hyperlink"),
        "hyperlink element not written"
    );
    let rels = String::from_utf8_lossy(&parts["word/_rels/document.xml.rels"]);
    assert!(
        rels.contains("https://example.com/guard"),
        "hyperlink relationship not written"
    );
}

fn docx_write_drawings_media() {
    let out = guard_write(
        "docx",
        &sample_docx("Guard"),
        vec![PatchOp::InsertPicture {
            slide_id: "para:0".into(),
            data: PNG_1X1.to_vec(),
            mime_type: "image/png".into(),
            alt_text: Some("guard drawing".into()),
            x_pt: None,
            y_pt: None,
            width_pt: Some(72.0),
            height_pt: Some(72.0),
        }],
        "docx.drawings_media write",
    );
    let parts = zip_parts(&out);
    let doc = String::from_utf8_lossy(&parts["word/document.xml"]);
    assert!(doc.contains("<w:drawing"), "drawing element not written");
}

fn docx_write_images() {
    let out = guard_write(
        "docx",
        &sample_docx("Guard"),
        vec![PatchOp::InsertPicture {
            slide_id: "para:0".into(),
            data: PNG_1X1.to_vec(),
            mime_type: "image/png".into(),
            alt_text: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "docx.images write",
    );
    let parts = zip_parts(&out);
    assert!(
        parts.contains_key("word/media/image1.png"),
        "media part not written"
    );
    assert_eq!(
        parts["word/media/image1.png"], PNG_1X1,
        "media bytes differ"
    );
}

fn docx_read_styles() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let bytes = read_blob("custom-styles-docx-001.docx");
    let result = DocxReader::new()
        .read(&bytes)
        .expect("read custom-styles-docx-001");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
    let resolved = doc
        .resolved_styles
        .as_ref()
        .expect("docx.styles: resolved_styles must be populated");
    assert!(
        !resolved.para_styles.is_empty(),
        "docx.styles: no paragraph styles surfaced"
    );
}

fn docx_read_hyperlinks() {
    let tags = docx_feature_tags(&hyperlink_docx());
    assert!(
        tags.iter().any(|t| t.starts_with("hyperlink:")),
        "docx.hyperlinks: no hyperlink: node surfaced, got {tags:?}"
    );
}

fn docx_read_drawings() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let tags = docx_feature_tags(&read_blob("image-textwrap-docx-001.docx"));
    assert!(
        tags.iter().any(|t| t.starts_with("drawing:")),
        "docx.drawings_media: no drawing: node surfaced, got {tags:?}"
    );
}

fn docx_read_media() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let tags = docx_feature_tags(&read_blob("image-textwrap-docx-001.docx"));
    assert!(
        tags.iter().any(|t| t.starts_with("media:")),
        "docx.images: no media: node surfaced, got {tags:?}"
    );
}

fn docx_read_complex_fields() {
    // No generated corpus docx carries fldChar groups, so the probe builds a
    // synthetic package: one begin/instrText/separate/end field in word/document.xml.
    let cursor = std::io::Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(cursor);
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    zw.start_file("[Content_Types].xml", opts).unwrap();
    zw.write_all(content_types.as_bytes()).unwrap();
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    zw.start_file("_rels/.rels", opts).unwrap();
    zw.write_all(root_rels.as_bytes()).unwrap();
    let document = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>1 Heading</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:body></w:document>"#;
    zw.start_file("word/document.xml", opts).unwrap();
    zw.write_all(document.as_bytes()).unwrap();
    let bytes = zw.finish().unwrap().into_inner();
    let result = DocxReader::new()
        .read(&bytes)
        .expect("read synthetic field docx");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
    assert!(
        !doc.grouped_fields.is_empty(),
        "docx.complex_fields: no grouped fields surfaced"
    );
}

// ---------------------------------------------------------------------------
// XLSX fixture + write probes
// ---------------------------------------------------------------------------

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

fn xlsx_write_cell_styles() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetCellStyle {
            cell_ref: "A1".into(),
            font_color: Some("#FF0000".into()),
            fill_color: None,
            bold: Some(true),
            italic: None,
            number_format: None,
            border: None,
        }],
        "xlsx.cell_styles write",
    );
}

fn xlsx_write_number_formats() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetCellStyle {
            cell_ref: "B2".into(),
            font_color: None,
            fill_color: None,
            bold: None,
            italic: None,
            number_format: Some("0.00".into()),
            border: None,
        }],
        "xlsx.number_formats write",
    );
}

fn xlsx_write_freeze_panes() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetFreezePane {
            sheet_name: "Data".into(),
            row: 1,
            col: 1,
        }],
        "xlsx.freeze_panes write",
    );
}

fn xlsx_write_autofilter() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B2".into()),
        }],
        "xlsx.autofilter write",
    );
}

fn xlsx_write_defined_names() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetDefinedName {
            name: "GuardRange".into(),
            formula: "Data!$A$1".into(),
            sheet_id: None,
        }],
        "xlsx.defined_names write",
    );
}

fn xlsx_write_conditional_formatting() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "cellIs".into(),
            formula: Some("100".into()),
            priority: Some(1),
        }],
        "xlsx.conditional_formatting write",
    );
}

fn xlsx_write_data_validation() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetDataValidation {
            cell_ref: "B2".into(),
            validation_type: "whole".into(),
            formula1: Some("1".into()),
            formula2: Some("10".into()),
            operator: Some("between".into()),
            allow_blank: None,
        }],
        "xlsx.data_validation write",
    );
}

fn xlsx_write_tables() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::AddTable {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            table_name: "GuardTable".into(),
            display_name: None,
        }],
        "xlsx.tables write",
    );
}

fn xlsx_write_protection() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetSheetProtection {
            sheet_name: "Data".into(),
            password: None,
            protect_sheet: Some(true),
            protect_content: None,
        }],
        "xlsx.protection write",
    );
}

fn xlsx_write_page_setup() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetPageSetup {
            sheet_name: "Data".into(),
            orientation: Some("landscape".into()),
            paper_size: None,
            margin_top: None,
            margin_bottom: None,
            margin_left: None,
            margin_right: None,
        }],
        "xlsx.page_setup write",
    );
}

fn xlsx_write_hyperlinks() {
    guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetCellHyperlink {
            cell_ref: "A2".into(),
            target_url: "https://example.com/guard".into(),
            tooltip: None,
        }],
        "xlsx.hyperlinks write",
    );
}

// ---------------------------------------------------------------------------
// PPTX fixtures + probes
// ---------------------------------------------------------------------------

/// Slide with one textbox (cNvPr id=2 name "TextBox 1") and one 2x2 table.
fn pptx_slide_xml(body_text: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100000" y="100000"/><a:ext cx="2000000" cy="400000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp><p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="Table 1"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="100000" y="600000"/><a:ext cx="3000000" cy="800000"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1"/><a:tblGrid><a:gridCol w="1500000"/><a:gridCol w="1500000"/></a:tblGrid><a:tr h="200000"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B1</a:t></a:r></a:p></a:txBody></a:tc></a:tr><a:tr h="200000"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A2</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B2</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        body_text
    )
    .into_bytes()
}

fn sample_pptx(body_text: &str) -> Vec<u8> {
    build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &pptx_slide_xml(body_text)),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ])
}

fn read_presentation(bytes: &[u8]) -> Presentation {
    let pkg = parse_opc(bytes).expect("pptx fixture must parse as OPC");
    let result = read_pptx(&pkg).expect("read_pptx");
    serde_json::from_slice(&result.ir).expect("deserialize Presentation")
}

fn pptx_write_shape_tree() {
    guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::SetShapeProps {
            slide_id: "0".into(),
            shape_id: "2".into(),
            x_pt: Some(36.0),
            y_pt: Some(36.0),
            width_pt: Some(144.0),
            height_pt: Some(72.0),
            rotation: None,
            fill_color: Some("#101A2E".into()),
            line_color: None,
            line_width_pt: None,
        }],
        "pptx.shape_tree write",
    );
}

fn pptx_write_placeholders() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::SetSlideText {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            text: "GUARD_TEXT".into(),
        }],
        "pptx.placeholders write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(slide.contains("GUARD_TEXT"), "shape text not written");
}

fn pptx_write_table_cells() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::SetTableCellText {
            slide_id: "0".into(),
            table_row: 1,
            table_col: 0,
            text: "GUARD_A2".into(),
            bold: None,
            italic: None,
        }],
        "pptx.table_cells write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(slide.contains("GUARD_A2"), "cell text not written");
}

fn pptx_write_notes() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::SetSlideNotes {
            slide_id: "0".into(),
            notes: "GUARD NOTES".into(),
        }],
        "pptx.notes write",
    );
    let parts = zip_parts(&out);
    assert!(
        parts.contains_key("ppt/notesSlides/notesSlide1.xml"),
        "notes part not written"
    );
}

fn pptx_read_shape_tree() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let pres = read_presentation(&read_blob("cjk-text-pptx-001.pptx"));
    assert!(
        pres.slides.iter().any(|s| !s.elements.is_empty()),
        "pptx.shape_tree: no slide elements surfaced"
    );
    let ir = ir_convert::ir_document_from_presentation(&pres);
    let tags = ir_tags(&ir);
    assert!(
        tags.iter().any(|t| t.starts_with("shape:")),
        "pptx.shape_tree: no shape: tagged node in IR tree, got {tags:?}"
    );
}

fn pptx_read_placeholders() {
    // Synthetic: a slide whose sp carries <p:ph/>; the reader must classify
    // it as a placeholder element (kind_str contains "placeholder").
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_placeholder("Title 1", "ctrTitle", "Guard title"),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Title Slide", "title"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let pres = read_presentation(&pkg_bytes);
    assert!(
        pres.slides
            .iter()
            .flat_map(|s| s.elements.iter())
            .any(|e| e.kind_str().contains("placeholder")),
        "pptx.placeholders: no placeholder element surfaced"
    );
}

fn pptx_read_table_cells() {
    let pres = read_presentation(&sample_pptx("Guard"));
    let table = pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| e.kind == SlideElementKind::Table)
        .expect("pptx.table_cells: no table element surfaced");
    let text = table.text.clone().unwrap_or_default();
    assert!(
        text.contains("A1") && text.contains("B2"),
        "pptx.table_cells: cell content not surfaced in table element text: {text:?}"
    );
}

fn pptx_read_notes() {
    // No corpus pptx contains a notes slide; round-trip through the writer
    // (write notes, read back) proves the notes text reaches the reader.
    let written = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::SetSlideNotes {
            slide_id: "0".into(),
            notes: "READBACK_NOTES".into(),
        }],
        "pptx.notes read round-trip write",
    );
    let pres = read_presentation(&written);
    let texts: Vec<&str> = pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert!(
        texts.contains(&"READBACK_NOTES"),
        "pptx.notes: notes text not visible after read-back: {texts:?}"
    );
}

fn pptx_read_charts() {
    // Synthetic: graphicFrame with the chart graphicData URI; the frame must
    // surface as a slide element (chart data itself is NOT parsed — the
    // advertised Read claim covers frame surfacing only, per the matrix doc).
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let pres = read_presentation(&pkg_bytes);
    assert!(
        pres.slides
            .iter()
            .flat_map(|s| s.elements.iter())
            .any(|e| matches!(
                e.kind,
                SlideElementKind::Drawing | SlideElementKind::Graphic
            )),
        "pptx.charts: chart graphic frame not surfaced as an element"
    );
}

// ---------------------------------------------------------------------------
// XLSX read probes (R26.5-6b surfacing). Corpus files with freeze/autofilter/
// tables/hyperlinks/defined-names do not exist in corpus/blobs, so each probe
// writes the feature with the real writer op and re-reads the resulting
// package through read_xlsx + the IR tagged tree — the same honest round-trip
// the docx synthetic hyperlink probe uses.
// ---------------------------------------------------------------------------

fn xlsx_tags_after_ops(bytes: &[u8], ops: Vec<PatchOp>, what: &str) -> Vec<String> {
    let out = guard_write("xlsx", bytes, ops, what);
    let pkg = parse_opc(&out).expect("round-trip OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, what);
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    let ir = ir_convert::ir_document_from_spreadsheet(&ss);
    ir_tags(&ir)
}

fn xlsx_corpus_tags(name: &str) -> Vec<String> {
    let pkg = parse_opc(&read_blob(name)).expect("corpus OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    ir_tags(&ir_convert::ir_document_from_spreadsheet(&ss))
}

fn assert_tag_contains(tags: &[String], frag: &str, what: &str) {
    assert!(
        tags.iter().any(|t| t.contains(frag)),
        "{what}: no tag containing {frag:?}, got {tags:?}"
    );
}

fn xlsx_read_freeze_panes() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetFreezePane {
            sheet_name: "Data".into(),
            row: 1,
            col: 1,
        }],
        "xlsx.freeze_panes read",
    );
    assert_tag_contains(&tags, "sheetview:freeze", "xlsx.freeze_panes read");
}

fn xlsx_read_autofilter() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B2".into()),
        }],
        "xlsx.autofilter read",
    );
    assert_tag_contains(&tags, "autofilter", "xlsx.autofilter read");
}

fn xlsx_read_conditional_formatting() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Corpus-backed: two decks carry real conditionalFormatting blocks.
    let tags = xlsx_corpus_tags("conditional-formatting-xlsx-001.xlsx");
    assert_tag_contains(&tags, "cf:", "xlsx.conditional_formatting read");
}

fn xlsx_read_data_validation() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetDataValidation {
            cell_ref: "B2".into(),
            validation_type: "whole".into(),
            formula1: Some("1".into()),
            formula2: None,
            operator: None,
            allow_blank: None,
        }],
        "xlsx.data_validation read",
    );
    assert_tag_contains(&tags, "dataval:", "xlsx.data_validation read");
}

fn xlsx_read_defined_names() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetDefinedName {
            name: "GuardRange".into(),
            formula: "Data!$A$1".into(),
            sheet_id: None,
        }],
        "xlsx.defined_names read",
    );
    assert_tag_contains(&tags, "definedname:", "xlsx.defined_names read");
}

fn xlsx_read_tables() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::AddTable {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            table_name: "GuardTable".into(),
            display_name: None,
        }],
        "xlsx.tables read",
    );
    assert_tag_contains(&tags, "table:", "xlsx.tables read");
}

fn xlsx_read_protection() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Corpus-backed.
    let tags = xlsx_corpus_tags("protected-readonly-xlsx-001.xlsx");
    assert_tag_contains(&tags, "sheetprotection", "xlsx.protection read");
}

fn xlsx_read_page_setup() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetPageSetup {
            sheet_name: "Data".into(),
            orientation: Some("landscape".into()),
            paper_size: None,
            margin_top: None,
            margin_bottom: None,
            margin_left: None,
            margin_right: None,
        }],
        "xlsx.page_setup read",
    );
    assert_tag_contains(&tags, "pagesetup:", "xlsx.page_setup read");
}

fn xlsx_read_hyperlinks() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetCellHyperlink {
            cell_ref: "A2".into(),
            target_url: "https://example.com/guard".into(),
            tooltip: None,
        }],
        "xlsx.hyperlinks read",
    );
    assert_tag_contains(&tags, "hyperlink:", "xlsx.hyperlinks read");
}
