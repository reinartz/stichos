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
//!
//! The `odt`/`ods`/`odp` rows are guarded in
//! `crates/adapters-odf/tests/capability_guard.rs` and skipped here: this
//! crate is adapters-ooxml, and the dependency DAG forbids depending on
//! adapters-odf from it. The invariant below stays honest for every
//! NON-skipped format: each claims_write/claims_read row still has a probe.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use adapters_ooxml::docx::{docx_feature_nodes, DocxReader};
use adapters_ooxml::docx_writer::DocxPatchWriter;
use adapters_ooxml::executor::OoxmlExecutor;
use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx::{
    build_layout_xml, build_master_xml, build_pptx_with_parts, build_presentation_xml,
    build_slide_with_graphic, build_slide_with_placeholder, build_slide_with_text, read_pptx,
};
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use adapters_ooxml::xlsx_writer::XlsxPatchWriter;
use gp_core::capability::{FeatureState, CAPABILITIES};
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::executor::{ExecutorConfig, FormatType};
use gp_core::ir::{Document, ElementId, Presentation, SlideElementKind, TaggedNode};
use gp_core::ir_convert;
use gp_core::patch::{PatchOp, RichRun, XmlPatchAction};
use gp_core::traits::Codec;

// ---------------------------------------------------------------------------
// Matrix-driven guards
// ---------------------------------------------------------------------------

/// Formats this guard does NOT probe: `cross` rows are CLI surfaces (guarded
/// in the cli / gp-core crates), the W6 ODF rows live in
/// `crates/adapters-odf/tests/capability_guard.rs` (adapters-ooxml must not
/// depend on adapters-odf — dependency DAG), and the W7 pdf rows live in
/// `crates/adapters-pdf/tests/capability_guard.rs` (adapters-ooxml has no
/// PDF route at all).
fn is_skipped_format(format: &str) -> bool {
    matches!(format, "cross" | "odt" | "ods" | "odp" | "pdf")
}

/// Every format/feature in the matrix must have probes for each direction it
/// claims (except the skipped formats, documented above).
#[test]
fn probe_table_covers_every_claimed_direction() {
    for (format, features) in CAPABILITIES {
        if is_skipped_format(format) {
            continue;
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
        if is_skipped_format(format) {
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
        if is_skipped_format(format) {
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
        if is_skipped_format(format) {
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
        ("docx", "paragraphs") => docx_write_paragraphs,
        ("docx", "tables") => docx_write_tables,
        ("docx", "sections") => docx_write_sections,
        ("docx", "lists") => docx_write_lists,
        ("docx", "breaks") => docx_write_breaks,
        ("docx", "headers_footers") => docx_write_headers_footers,
        ("docx", "footnotes_endnotes") => docx_write_notes,
        ("docx", "comments") => docx_write_comments,
        ("docx", "cell_props") => docx_write_cell_props,
        ("docx", "style_ext") => docx_write_style_ext,
        ("docx", "raw_xml") => docx_write_raw_xml,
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
        ("xlsx", "sheets") => xlsx_write_sheets,
        ("xlsx", "merges") => xlsx_write_merges,
        ("xlsx", "formulas") => xlsx_write_formulas,
        ("xlsx", "cell_comments") => xlsx_write_cell_comments,
        ("xlsx", "row_col_shift") => xlsx_write_row_col_shift,
        ("xlsx", "sort") => xlsx_write_sort,
        ("xlsx", "workbook_protection") => xlsx_write_workbook_protection,
        ("xlsx", "raw_xml") => xlsx_write_raw_xml,
        ("pptx", "shape_tree") => pptx_write_shape_tree,
        ("pptx", "placeholders") => pptx_write_placeholders,
        ("pptx", "table_cells") => pptx_write_table_cells,
        ("pptx", "notes") => pptx_write_notes,
        ("pptx", "slide_ops") => pptx_write_slide_ops,
        ("pptx", "shape_ops") => pptx_write_shape_ops,
        ("pptx", "tables") => pptx_write_tables,
        ("pptx", "rich_text") => pptx_write_rich_text,
        ("pptx", "picture_crop") => pptx_write_picture_crop,
        ("pptx", "raw_xml") => pptx_write_raw_xml,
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
        ("xlsx", "sheets") => xlsx_read_sheets,
        ("xlsx", "merges") => xlsx_read_merges,
        ("xlsx", "formulas") => xlsx_read_formulas,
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

/// W8: apply ops through the FULL executor path (`OoxmlExecutor::execute`),
/// which runs the raw-XML escape-hatch package pre-pass before the writers.
/// The direct-writer helper above cannot carry `PatchOp::XmlPatch` — the
/// writers treat it as already applied — so the raw_xml rows are guarded
/// here, at the layer that owns the route.  Same core assertions: accepted,
/// no Error diagnostics, output bytes differ, package stays OPC-valid.
fn guard_executor_write(format: &str, input: &[u8], ops: Vec<PatchOp>, what: &str) -> Vec<u8> {
    let fmt = match format {
        "docx" => FormatType::Docx,
        "xlsx" => FormatType::Xlsx,
        "pptx" => FormatType::Pptx,
        other => panic!("{what}: unknown format {other}"),
    };
    let result = OoxmlExecutor::new(ExecutorConfig::default()).execute(input, fmt, &ops);
    assert!(
        result.accepted,
        "{what}: executor refused the batch: {:?}",
        result.diagnostics
    );
    assert_no_errors(&result.diagnostics, what);
    assert_ne!(result.output, *input, "{what}: output is byte-identical");
    let vdiags = validate_package_bytes(&result.output);
    assert_no_errors(&vdiags, &format!("{what} (opc validate)"));
    result.output
}

/// W8 raw-XML escape-hatch probes (matrix `raw_xml` write rows).  Each one
/// drives `PatchOp::XmlPatch` through the executor pre-pass and asserts the
/// attribute is byte-visible in the target part.
fn docx_write_raw_xml() {
    let mut attrs = BTreeMap::new();
    attrs.insert("w:guard".to_string(), "1".to_string());
    let output = guard_executor_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }],
        "docx.raw_xml write",
    );
    let parts = zip_parts(&output);
    let doc = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    assert!(
        doc.contains("w:guard=\"1\""),
        "docx.raw_xml: set_attr not byte-visible in the output part"
    );
}

fn xlsx_write_raw_xml() {
    let mut attrs = BTreeMap::new();
    attrs.insert("customGuard".to_string(), "yes".to_string());
    let output = guard_executor_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::XmlPatch {
            part: "xl/worksheets/sheet1.xml".into(),
            xpath: "//c[@r='A1']".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }],
        "xlsx.raw_xml write",
    );
    let parts = zip_parts(&output);
    let sheet = String::from_utf8_lossy(
        parts
            .get("xl/worksheets/sheet1.xml")
            .expect("xl/worksheets/sheet1.xml must survive"),
    )
    .to_string();
    assert!(
        sheet.contains("customGuard=\"yes\""),
        "xlsx.raw_xml: set_attr not byte-visible in the output part"
    );
}

fn pptx_write_raw_xml() {
    let mut attrs = BTreeMap::new();
    attrs.insert("customGuard".to_string(), "yes".to_string());
    let output = guard_executor_write(
        "pptx",
        &sample_pptx("anchor"),
        vec![PatchOp::XmlPatch {
            part: "ppt/slides/slide1.xml".into(),
            xpath: "//p:cSld".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }],
        "pptx.raw_xml write",
    );
    let parts = zip_parts(&output);
    let slide = String::from_utf8_lossy(
        parts
            .get("ppt/slides/slide1.xml")
            .expect("ppt/slides/slide1.xml must survive"),
    )
    .to_string();
    assert!(
        slide.contains("customGuard=\"yes\""),
        "pptx.raw_xml: set_attr not byte-visible in the output part"
    );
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

fn docx_write_paragraphs() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxAddParagraph {
            anchor: ElementId::from_str("para:0"),
            content: "added".into(),
            style: None,
            runs: None,
        }],
        "docx.paragraphs write",
    );
}

fn docx_write_tables() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 2,
            cols: 2,
            data: Some(vec![
                vec!["a".into(), "b".into()],
                vec!["c".into(), "d".into()],
            ]),
        }],
        "docx.tables write",
    );
}

fn docx_write_sections() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxSetSectionProps {
            section_index: Some(0),
            orientation: Some("landscape".into()),
            page_width_pt: None,
            page_height_pt: None,
            margin_top_pt: Some(36.0),
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
            columns: Some(2),
        }],
        "docx.sections write",
    );
}

fn docx_write_lists() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxSetListProps {
            elem: ElementId::from_str("para:0"),
            level: Some(1),
            list_type: Some("bullet".into()),
            num_id: None,
            restart: true,
        }],
        "docx.lists write",
    );
}

fn docx_write_breaks() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxInsertBreak {
            anchor: ElementId::from_str("para:0"),
            break_type: "page".into(),
        }],
        "docx.breaks write",
    );
}

fn docx_write_headers_footers() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxSetHeaderFooter {
            kind: "header".into(),
            variant: "default".into(),
            content: "header".into(),
            remove: false,
        }],
        "docx.headers_footers write",
    );
}

fn docx_write_notes() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    guard_write(
        "docx",
        &read_blob("footnotes-endnotes-docx-001.docx"),
        vec![PatchOp::DocxAddNote {
            note_type: "footnote".into(),
            anchor: ElementId::from_str("para:0"),
            content: "note".into(),
        }],
        "docx.footnotes_endnotes write",
    );
}

fn docx_write_comments() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    guard_write(
        "docx",
        &read_blob("comments-annotations-docx-001.docx"),
        vec![PatchOp::DocxReplyComment {
            comment: ElementId::from_str("comment:0"),
            content: "reply".into(),
            author: Some("guard".into()),
        }],
        "docx.comments write",
    );
}

fn docx_write_cell_props() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![
            PatchOp::DocxAddTable {
                anchor: ElementId::from_str("para:0"),
                rows: 1,
                cols: 1,
                data: None,
            },
            PatchOp::DocxSetCellProps {
                table: ElementId::from_str("table:0"),
                row: 0,
                col: 0,
                shading: Some("FFFF00".into()),
                valign: Some("center".into()),
                margin_top_pt: None,
                margin_bottom_pt: None,
                margin_left_pt: None,
                margin_right_pt: None,
                width_pt: None,
            },
        ],
        "docx.cell_props write",
    );
}

fn docx_write_style_ext() {
    guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxSetStyleExt {
            style_id: "Normal".into(),
            name: None,
            style_type: None,
            based_on: None,
            bold: Some(true),
            italic: None,
            font_name: None,
            font_size_pt: None,
            color: None,
            underline: None,
            alignment: None,
            spacing_before_pt: None,
            spacing_after_pt: None,
            line_spacing: None,
            border_color: None,
            numbering_id: None,
        }],
        "docx.style_ext write",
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
            rank: None,
            bottom: None,
            operator: None,
            text: None,
            color: None,
            min_type: None,
            min_value: None,
            mid_type: None,
            mid_value: None,
            max_type: None,
            max_value: None,
            icon_set: None,
            reverse: None,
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
            prompt: None,
            prompt_title: None,
            error: None,
            error_title: None,
            show_input_message: None,
            show_error_message: None,
            error_style: None,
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

fn xlsx_write_sheets() {
    // The writer validates each batch against the ORIGINAL workbook snapshot
    // (v1), so chained sheet ops run one batch per invocation: add at 0,
    // copy, reorder the copy, delete the copy, rename the added sheet.
    let s1 = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::AddSheet {
            sheet_name: "GuardAdded".into(),
            position: Some(0),
        }],
        "xlsx.sheets write add",
    );
    let s2 = guard_write(
        "xlsx",
        &s1,
        vec![PatchOp::CopySheet {
            sheet_name: "Data".into(),
            new_name: "DataCopy".into(),
        }],
        "xlsx.sheets write copy",
    );
    let s3 = guard_write(
        "xlsx",
        &s2,
        vec![PatchOp::ReorderSheet {
            sheet_name: "DataCopy".into(),
            position: 0,
        }],
        "xlsx.sheets write reorder",
    );
    let s4 = guard_write(
        "xlsx",
        &s3,
        vec![PatchOp::DeleteSheet {
            sheet_name: "DataCopy".into(),
        }],
        "xlsx.sheets write delete",
    );
    let s5 = guard_write(
        "xlsx",
        &s4,
        vec![PatchOp::RenameSheet {
            sheet_name: "GuardAdded".into(),
            new_name: "GuardRenamed".into(),
        }],
        "xlsx.sheets write rename",
    );
    let parts = zip_parts(&s5);
    let wb = String::from_utf8_lossy(&parts["xl/workbook.xml"]);
    assert!(wb.contains("GuardRenamed"), "renamed sheet missing: {wb}");
    assert!(wb.contains("Data"), "original sheet missing: {wb}");
    assert!(
        !wb.contains("DataCopy"),
        "deleted sheet still present: {wb}"
    );
    // The added sheet's part must survive (the copy's part was removed).
    assert!(
        parts.contains_key("xl/worksheets/sheet2.xml"),
        "added sheet part missing: {:?}",
        parts.keys().collect::<Vec<_>>()
    );
}

fn xlsx_write_merges() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::MergeCells {
            sheet_name: "Data".into(),
            range: "D3:E4".into(),
        }],
        "xlsx.merges write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet.contains(r#"<mergeCell ref="D3:E4""#),
        "mergeCell entry not written: {sheet}"
    );
}

fn xlsx_write_formulas() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::WriteFormula {
            cell_ref: "C3".into(),
            formula: "=1+1".into(),
        }],
        "xlsx.formulas write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet.contains("<f>1+1</f>"),
        "formula child not written: {sheet}"
    );
}

fn xlsx_write_cell_comments() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetCellComment {
            sheet_name: "Data".into(),
            cell_ref: "B2".into(),
            text: "guard comment".into(),
            author: Some("Guard".into()),
        }],
        "xlsx.cell_comments write",
    );
    let parts = zip_parts(&out);
    let comments = parts
        .iter()
        .find(|(name, _)| name.contains("comments"))
        .unwrap_or_else(|| {
            panic!(
                "no comments part written; parts: {:?}",
                parts.keys().collect::<Vec<_>>()
            )
        })
        .1;
    let text = String::from_utf8_lossy(comments);
    assert!(
        text.contains("<commentList>"),
        "commentList container missing: {text}"
    );
    assert!(
        text.contains("guard comment"),
        "comment text missing: {text}"
    );
}

fn xlsx_write_row_col_shift() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![
            PatchOp::InsertRows {
                sheet_name: "Data".into(),
                at: 1,
                count: 1,
            },
            PatchOp::InsertCols {
                sheet_name: "Data".into(),
                at: 1,
                count: 1,
            },
        ],
        "xlsx.row_col_shift write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    // The original A1 cell ("Name") must have moved to B2 after the
    // row-1 + column-1 inserts.
    assert!(
        sheet.contains(r#"r="B2""#),
        "shifted cell refs missing: {sheet}"
    );
}

fn xlsx_write_sort() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SortRange {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            sort_col: Some(1),
            descending: None,
        }],
        "xlsx.sort write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    // Ascending sort on column A moves "Alpha" (row 2) above "Name" (row 1).
    let alpha_pos = sheet.find("Alpha").expect("Alpha cell missing");
    let name_pos = sheet.find("Name").expect("Name cell missing");
    assert!(
        alpha_pos < name_pos,
        "sort order wrong: Alpha must precede Name"
    );
}

fn xlsx_write_workbook_protection() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetWorkbookProtection {
            password: None,
            protect_structure: Some(true),
            protect_windows: None,
        }],
        "xlsx.workbook_protection write",
    );
    let parts = zip_parts(&out);
    let wb = String::from_utf8_lossy(&parts["xl/workbook.xml"]);
    assert!(
        wb.contains("<workbookProtection"),
        "workbookProtection element missing: {wb}"
    );
    assert!(
        wb.contains(r#"lockStructure="1""#),
        "lockStructure attribute missing: {wb}"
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

/// W5 slide lifecycle: add a slide from the fixture's Blank layout — a second
/// slide part appears and `sldIdLst` carries two entries. (guard_write already
/// enforced the OPC validation.)
fn pptx_write_slide_ops() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: None,
        }],
        "pptx.slide_ops write",
    );
    let parts = zip_parts(&out);
    assert!(
        parts.contains_key("ppt/slides/slide2.xml"),
        "added slide part missing: {:?}",
        parts.keys().collect::<Vec<_>>()
    );
    let pres = String::from_utf8_lossy(&parts["ppt/presentation.xml"]);
    assert_eq!(
        pres.matches("<p:sldId ").count(),
        2,
        "sldIdLst must carry two sldId entries: {pres}"
    );
}

/// W5 shape surgery: add a textbox with text (txBox marker + text + default
/// name), then add+delete in ONE batch — shapes resolve against the live
/// batch DOM, so the deleted shape's text must be absent from the output
/// while the original fixture content survives.
fn pptx_write_shape_ops() {
    let added = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "textbox".into(),
            preset: None,
            text: Some("GUARD SHAPE".into()),
            runs: None,
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "pptx.shape_ops write add",
    );
    let parts = zip_parts(&added);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        slide.contains(r#"txBox="1""#),
        "textbox marker not written: {slide}"
    );
    assert!(
        slide.contains("GUARD SHAPE"),
        "textbox text not written: {slide}"
    );
    // The added shape takes cNvPr id 4 (fixture max is 3) and the default
    // name "TextBox 4".
    assert!(
        slide.contains(r#"name="TextBox 4""#),
        "default shape name not written: {slide}"
    );

    // Add + delete in one batch: the delete resolves the shape the add just
    // created (live batch DOM — an original-snapshot resolution would refuse
    // "TextBox 4" with OOX-E-041). The net slide keeps the fixture content
    // only. A cancel-out batch re-serializes to the ORIGINAL bytes (the
    // writer's zero-patch property), so this leg asserts semantics + validity
    // rather than a byte diff.
    let batch = {
        let pkg = parse_opc(&sample_pptx("Guard")).expect("input OPC parse");
        match PptxPatchWriter::new(
            &pkg,
            vec![
                PatchOp::PptxAddShape {
                    slide_id: "0".into(),
                    kind: "textbox".into(),
                    preset: None,
                    text: Some("GUARD SHAPE".into()),
                    runs: None,
                    name: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    fill_color: None,
                    line_color: None,
                    line_width_pt: None,
                },
                PatchOp::PptxDeleteShape {
                    slide_id: "0".into(),
                    shape_id: "TextBox 4".into(),
                },
            ],
        )
        .write()
        {
            Ok(r) => {
                assert_no_errors(&r.diagnostics, "pptx.shape_ops write add+delete");
                let vdiags = validate_package_bytes(&r.output);
                assert_no_errors(&vdiags, "pptx.shape_ops add+delete (opc validate)");
                r.output
            }
            Err(diags) => panic!("pptx.shape_ops add+delete: patch returned Err: {diags:?}"),
        }
    };
    let parts = zip_parts(&batch);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        !slide.contains("GUARD SHAPE"),
        "deleted shape text still present: {slide}"
    );
    assert!(
        !slide.contains(r#"name="TextBox 4""#),
        "deleted shape still present: {slide}"
    );
    assert!(
        slide.contains("Guard"),
        "the original shape must survive the delete: {slide}"
    );

    // The delete leg with a byte-diff enforcement: removing the shape the
    // first batch added must produce byte-different, OPC-valid output with
    // the text gone.
    let removed = guard_write(
        "pptx",
        &added,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "TextBox 4".into(),
        }],
        "pptx.shape_ops write delete",
    );
    let parts = zip_parts(&removed);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        !slide.contains("GUARD SHAPE"),
        "deleted shape text still present: {slide}"
    );
    assert!(
        slide.contains("Guard"),
        "the original shape must survive the delete: {slide}"
    );
}

/// W5 table creation: a 2x3 table with data — `<a:tbl>` present, exactly three
/// gridCols (the fixture slide carries no table), and the data tokens written.
fn pptx_write_tables() {
    let deck = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_text(&["Guard"])),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let out = guard_write(
        "pptx",
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 2,
            cols: 3,
            data: Some(vec![
                vec!["ZZGTA".into(), "ZZGTB".into(), "ZZGTC".into()],
                vec!["ZZGDA".into(), "ZZGDB".into(), "ZZGDC".into()],
            ]),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "pptx.tables write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        slide.contains("<a:tbl>"),
        "table element not written: {slide}"
    );
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        3,
        "three gridCols expected: {slide}"
    );
    assert!(slide.contains("ZZGTB"), "data token missing: {slide}");
}

/// W5 rich text: one styled run appended to the fixture's "TextBox 1" —
/// sz (hundredths of pt), bold, srgbClr and the run text all land in the
/// slide XML.
fn pptx_write_rich_text() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::PptxAddRunText {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            runs: vec![RichRun {
                text: "GUARDRICH".into(),
                bold: true,
                italic: false,
                underline: None,
                font_name: None,
                font_size_pt: Some(18.0),
                color: Some("E2483A".into()),
            }],
            replace: None,
        }],
        "pptx.rich_text write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(slide.contains(r#"sz="1800""#), "run size missing: {slide}");
    assert!(slide.contains(r#"b="1""#), "run bold missing: {slide}");
    assert!(
        slide.contains(r#"srgbClr val="E2483A""#),
        "run color missing: {slide}"
    );
    assert!(slide.contains("GUARDRICH"), "run text missing: {slide}");
}

/// W5 picture crop: srcRect on a real corpus picture (image-textwrap-pptx-001
/// slide 1 "Picture 1", id=2). crop_left 0.25 → l="25000" (thousandths of
/// percent). Skipped gracefully when the corpus blobs are absent.
fn pptx_write_picture_crop() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let out = guard_write(
        "pptx",
        &read_blob("image-textwrap-pptx-001.pptx"),
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "2".into(),
            crop_left: Some(0.25),
            crop_right: None,
            crop_top: None,
            crop_bottom: None,
        }],
        "pptx.picture_crop write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        slide.contains("<a:srcRect") && slide.contains(r#"l="25000""#),
        "srcRect crop not written: {slide}"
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
    // Notes are surfaced on Slide.notes (the IR field), not as a slide element.
    let notes_texts: Vec<&str> = pres
        .slides
        .iter()
        .filter_map(|s| s.notes.as_deref())
        .collect();
    assert!(
        notes_texts.contains(&"READBACK_NOTES"),
        "pptx.notes: notes text not visible after read-back: {notes_texts:?}"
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
            prompt: None,
            prompt_title: None,
            error: None,
            error_title: None,
            show_input_message: None,
            show_error_message: None,
            error_style: None,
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

fn xlsx_read_sheets() {
    // The reader surfaces one `sheet:{name}` tagged node per worksheet; the
    // synthetic sample carries a single "Data" sheet (no corpus dependency).
    let pkg = parse_opc(&sample_xlsx()).expect("sample OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx.sheets read");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    let tags = ir_tags(&ir_convert::ir_document_from_spreadsheet(&ss));
    assert_tag_contains(&tags, "sheet:Data", "xlsx.sheets read");
}

fn xlsx_read_merges() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Corpus-backed: merged-cells-xlsx-001 carries real <mergeCell> entries;
    // the IR surfaces them as a __merged_ranges tagged node.
    let tags = xlsx_corpus_tags("merged-cells-xlsx-001.xlsx");
    assert_tag_contains(&tags, "__merged_ranges", "xlsx.merges read");
}

fn xlsx_read_formulas() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Corpus-backed: formulas-cached-xlsx-001 carries real <f> formulas; the
    // IR surfaces each as a __formula tagged node.
    let tags = xlsx_corpus_tags("formulas-cached-xlsx-001.xlsx");
    assert_tag_contains(&tags, "__formula", "xlsx.formulas read");
}
