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
//! synthetic fixture is built (the corpus genuinely lacks docx `w:hyperlink`
//! and pptx notes slides — see the per-probe comments; pptx chart parts exist
//! in the corpus since B4, but `pptx_read_charts` keeps its deterministic
//! synthetic fixture).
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
//!
//! The xlsx `pivots`/`external_links` rows are `None` (F3b, gap X2 —
//! preservation-only). Their invariant has two halves: the
//! `none_rows_have_no_verified_direction` walk above (a none row may have NO
//! probe in either dispatch table), plus the standalone
//! `xlsx_none_pivot_external_link_preservation` test — deliberately NOT in
//! the dispatch — proving the positive honest-absent claim: such parts read
//! cleanly unsurfaced and survive edits byte-identically.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use adapters_ooxml::docx::{docx_feature_nodes, DocxReader};
use adapters_ooxml::docx_writer::DocxPatchWriter;
use adapters_ooxml::executor::OoxmlExecutor;
use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx::{
    build_chart_xml, build_layout_xml, build_layout_xml_with_ph, build_master_rels_to_layout,
    build_master_xml, build_master_xml_with_ph, build_pptx_with_parts, build_presentation_xml,
    build_slide_rels_to_layout, build_slide_rels_with_cell_hyperlink, build_slide_rels_with_chart,
    build_slide_rels_with_hyperlinks, build_slide_with_graphic, build_slide_with_hyperlinks,
    build_slide_with_inheritable_ph, build_slide_with_picture, build_slide_with_placeholder,
    build_slide_with_table_cell_hyperlink, build_slide_with_text, read_pptx,
};
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use adapters_ooxml::xlsx_writer::XlsxPatchWriter;
use gp_core::capability::{FeatureState, CAPABILITIES};
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::executor::{ExecutorConfig, FormatType};
use gp_core::ir::{
    Document, ElementId, Presentation, Sheet, SheetCell, SheetRow, SlideElementKind, Spreadsheet,
    TaggedNode,
};
use gp_core::ir_convert;
use gp_core::patch::{PatchOp, PptxChartSeries, RichRun, XmlPatchAction};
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
        ("docx", "element_delete") => docx_write_element_delete,
        ("docx", "sections") => docx_write_sections,
        ("docx", "lists") => docx_write_lists,
        ("docx", "breaks") => docx_write_breaks,
        ("docx", "headers_footers") => docx_write_headers_footers,
        ("docx", "footnotes_endnotes") => docx_write_notes,
        ("docx", "comments") => docx_write_comments,
        ("docx", "cell_props") => docx_write_cell_props,
        ("docx", "style_ext") => docx_write_style_ext,
        ("docx", "raw_xml") => docx_write_raw_xml,
        ("docx", "core_properties") => docx_write_core_properties,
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
        ("xlsx", "rich_text") => xlsx_write_rich_text,
        ("xlsx", "row_col_shift") => xlsx_write_row_col_shift,
        ("xlsx", "row_col_dims") => xlsx_write_row_col_dims,
        ("xlsx", "sort") => xlsx_write_sort,
        ("xlsx", "workbook_protection") => xlsx_write_workbook_protection,
        ("xlsx", "raw_xml") => xlsx_write_raw_xml,
        ("xlsx", "core_properties") => xlsx_write_core_properties,
        ("pptx", "shape_tree") => pptx_write_shape_tree,
        ("pptx", "placeholders") => pptx_write_placeholders,
        ("pptx", "table_cells") => pptx_write_table_cells,
        ("pptx", "notes") => pptx_write_notes,
        ("pptx", "slide_ops") => pptx_write_slide_ops,
        ("pptx", "shape_ops") => pptx_write_shape_ops,
        ("pptx", "tables") => pptx_write_tables,
        ("pptx", "rich_text") => pptx_write_rich_text,
        ("pptx", "picture_crop") => pptx_write_picture_crop,
        ("pptx", "charts") => pptx_write_charts,
        ("pptx", "hyperlinks") => pptx_write_hyperlinks,
        ("pptx", "raw_xml") => pptx_write_raw_xml,
        ("pptx", "core_properties") => pptx_write_core_properties,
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
        ("docx", "comments") => docx_read_comments,
        ("docx", "core_properties") => docx_read_core_properties,
        ("pptx", "shape_tree") => pptx_read_shape_tree,
        ("pptx", "placeholders") => pptx_read_placeholders,
        ("pptx", "table_cells") => pptx_read_table_cells,
        ("pptx", "notes") => pptx_read_notes,
        ("pptx", "charts") => pptx_read_charts,
        ("pptx", "theme") => pptx_read_theme,
        ("pptx", "slide_size") => pptx_read_slide_size,
        ("pptx", "core_properties") => pptx_read_core_properties,
        ("pptx", "hyperlinks") => pptx_read_hyperlinks,
        ("pptx", "picture_crop") => pptx_read_picture_crop,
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
        ("xlsx", "cell_comments") => xlsx_read_cell_comments,
        ("xlsx", "rich_text") => xlsx_read_rich_text,
        ("xlsx", "core_properties") => xlsx_read_core_properties,
        ("xlsx", "charts") => xlsx_read_charts,
        ("xlsx", "images") => xlsx_read_images,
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

// ---------------------------------------------------------------------------
// C2 (audit V14/R34/W22/C14) core-properties probes — the `core_properties`
// matrix rows (docx/xlsx/pptx ReadWrite).  Write probes drive
// `PatchOp::SetCoreProps` through the real per-format writer over the corpus
// cjk-text files (which carry `docProps/core.xml` with creator=stichos) and
// assert the merge is byte-visible; read probes assert the readers surface
// the core part into the IR (`Document.properties` / `Spreadsheet.properties`
// / `Presentation.core_props`).
// ---------------------------------------------------------------------------

/// A `set_core_props` op with only the given title/creator supplied (every
/// other term `None` — the merge leaves them untouched).
fn core_props_op(title: Option<&str>, creator: Option<&str>) -> PatchOp {
    PatchOp::SetCoreProps {
        title: title.map(str::to_string),
        creator: creator.map(str::to_string),
        subject: None,
        description: None,
        keywords: None,
        category: None,
        last_modified_by: None,
        revision: None,
        created: None,
        modified: None,
        last_printed: None,
        language: None,
    }
}

fn assert_core_write_visible(format: &str, output: &[u8]) {
    let parts = zip_parts(output);
    let core = String::from_utf8_lossy(
        parts
            .get("docProps/core.xml")
            .expect("docProps/core.xml must survive"),
    )
    .to_string();
    assert!(
        core.contains("Guard Title"),
        "{format}.core_properties: title not byte-visible in the output core part"
    );
    assert!(
        core.contains(">Guard<"),
        "{format}.core_properties: creator not byte-visible in the output core part"
    );
    // Merge semantics, both directions: the OLD creator value is gone from
    // dc:creator, and an element the op does NOT touch (cp:lastModifiedBy —
    // every corpus file carries `stichos` there) survives verbatim.
    assert!(
        !core.contains("<dc:creator>stichos<"),
        "{format}.core_properties: dc:creator still carries the old value"
    );
    assert!(
        core.contains("<cp:lastModifiedBy>stichos<"),
        "{format}.core_properties: untouched cp:lastModifiedBy must survive the merge"
    );
}

fn docx_write_core_properties() {
    let output = guard_write(
        "docx",
        &read_blob("cjk-text-docx-001.docx"),
        vec![core_props_op(Some("Guard Title"), Some("Guard"))],
        "docx.core_properties write",
    );
    assert_core_write_visible("docx", &output);
}

fn xlsx_write_core_properties() {
    let output = guard_write(
        "xlsx",
        &read_blob("cjk-text-xlsx-001.xlsx"),
        vec![core_props_op(Some("Guard Title"), Some("Guard"))],
        "xlsx.core_properties write",
    );
    assert_core_write_visible("xlsx", &output);
}

fn pptx_write_core_properties() {
    let output = guard_write(
        "pptx",
        &read_blob("cjk-text-pptx-001.pptx"),
        vec![core_props_op(Some("Guard Title"), Some("Guard"))],
        "pptx.core_properties write",
    );
    assert_core_write_visible("pptx", &output);
}

fn docx_read_core_properties() {
    let bytes = read_blob("cjk-text-docx-001.docx");
    let result = DocxReader::new()
        .read(&bytes)
        .expect("read cjk-text-docx-001");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize Document");
    let props = doc
        .properties
        .expect("docx.core_properties read: properties");
    assert_eq!(
        props.creator.as_deref(),
        Some("stichos"),
        "docx.core_properties: corpus creator not surfaced"
    );
}

fn xlsx_read_core_properties() {
    let pkg = parse_opc(&read_blob("cjk-text-xlsx-001.xlsx")).expect("corpus OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx.core_properties read");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    let props = ss
        .properties
        .expect("xlsx.core_properties read: Spreadsheet.properties (C2 surface)");
    assert_eq!(
        props.creator.as_deref(),
        Some("stichos"),
        "xlsx.core_properties: corpus creator not surfaced"
    );
}

// ---------------------------------------------------------------------------
// F3a (gap X2): xlsx charts + images read probes
// ---------------------------------------------------------------------------
//
// No corpus xlsx fixture carries a chart or an image (the corpus grew the
// pptx chart fixtures in B4, never xlsx ones), so both probes build a
// deterministic synthetic package — the same convention `pptx_read_charts`
// follows: worksheet rels → drawing rels → `xl/charts/chart1.xml` (the
// pptx B4 chart XML, reused verbatim: the chart ML is format-identical) and
// an `<xdr:pic>` anchored on `xl/media/image1.png`.

/// A synthetic xlsx package: one sheet ("Sheet1") whose drawing anchors a
/// clustered-column chart part (`xl/charts/chart1.xml`, the pptx B4 chart XML
/// with two cached series) at B2 and — when `with_image` — a picture
/// (`xl/media/image1.png`, the 1×1 PNG fixture) at D4.
fn build_xlsx_chart_image_package(with_image: bool) -> Vec<u8> {
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#;
    let sheet_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing" Target="../drawings/drawing1.xml"/></Relationships>"#;

    let mut pic_anchor = String::new();
    if with_image {
        pic_anchor = r#"
<xdr:twoCellAnchor>
<xdr:from><xdr:col>3</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>3</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
<xdr:to><xdr:col>6</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>10</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>
<xdr:pic>
<xdr:nvPicPr><xdr:cNvPr id="2" name="Logo" descr="Company logo"/><xdr:cNvPicPr/></xdr:nvPicPr>
<xdr:blipFill><a:blip xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:embed="rId2"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>
<xdr:spPr/>
</xdr:pic>
<xdr:clientData/>
</xdr:twoCellAnchor>"#
        .to_string();
    }
    let drawing = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
<xdr:twoCellAnchor>
<xdr:from><xdr:col>1</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>1</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>
<xdr:to><xdr:col>5</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>8</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:to>
<xdr:graphicFrame macro="">
<a:graphic>
<a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart">
<c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:id="rId1"/>
</a:graphicData>
</a:graphic>
</xdr:graphicFrame>
<xdr:clientData/>
</xdr:twoCellAnchor>{pic_anchor}
</xdr:wsDr>"#
    );

    let mut image_rel = String::new();
    if with_image {
        image_rel =
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/>"#
                .to_string();
    }
    let drawing_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart" Target="../charts/chart1.xml"/>{image_rel}</Relationships>"#
    );

    let content_types = if with_image {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#.as_slice()
    } else {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#
    };
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".into(), content_types.to_vec());
    parts.insert("_rels/.rels".into(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".into(), workbook.to_vec());
    parts.insert("xl/_rels/workbook.xml.rels".into(), workbook_rels.to_vec());
    parts.insert("xl/worksheets/sheet1.xml".into(), sheet1.to_vec());
    parts.insert(
        "xl/worksheets/_rels/sheet1.xml.rels".into(),
        sheet_rels.to_vec(),
    );
    parts.insert("xl/drawings/drawing1.xml".into(), drawing.into_bytes());
    parts.insert(
        "xl/drawings/_rels/drawing1.xml.rels".into(),
        drawing_rels.into_bytes(),
    );
    parts.insert("xl/charts/chart1.xml".into(), build_chart_xml().to_vec());
    if with_image {
        parts.insert("xl/media/image1.png".into(), PNG_1X1.to_vec());
    }
    build_zip(&parts)
}

fn xlsx_read_charts() {
    // F3a: the `charts: Read` claim is chart DATA — the reader must populate
    // `Spreadsheet.charts` from the xl/charts/chartN.xml part the sheet
    // drawing references, with the worksheet anchor attribution.
    let pkg_bytes = build_xlsx_chart_image_package(false);
    let pkg = parse_opc(&pkg_bytes).expect("synthetic xlsx OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx.charts read");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");

    assert!(
        ss.orphan_charts.is_empty(),
        "xlsx.charts: the sheet-referenced chart part was misclassified as an orphan"
    );
    assert_eq!(
        ss.charts.len(),
        1,
        "xlsx.charts: chart part not populated into Spreadsheet.charts"
    );
    let chart = &ss.charts[0];
    assert_eq!(chart.name, "chart1");
    assert_eq!(chart.part_uri, "xl/charts/chart1.xml");
    assert_eq!(chart.sheet_index, Some(0), "xlsx.charts: sheet attribution");
    assert_eq!(
        chart.sheet_name.as_deref(),
        Some("Sheet1"),
        "xlsx.charts: sheet name attribution"
    );
    assert_eq!(
        chart.anchor_cell.as_deref(),
        Some("B2"),
        "xlsx.charts: anchor cell not derived from the drawing anchor"
    );
    assert_eq!(
        chart.chart_type.as_deref(),
        Some("barChart"),
        "xlsx.charts: chart type not parsed"
    );
    assert_eq!(chart.grouping.as_deref(), Some("clustered"));
    assert_eq!(chart.bar_dir.as_deref(), Some("col"));
    assert_eq!(
        chart.title.as_deref(),
        Some("Quarterly Sales"),
        "xlsx.charts: chart title not parsed"
    );
    assert_eq!(chart.has_legend, Some(true));
    assert_eq!(chart.legend_pos.as_deref(), Some("b"));
    assert_eq!(chart.series.len(), 2, "xlsx.charts: series not parsed");
    assert_eq!(chart.series[0].name, "Q1 Sales");
    assert_eq!(chart.series[1].name, "Q2 Sales");
    assert_eq!(
        chart.series[0].categories,
        vec!["North", "South", "East", "West"],
        "xlsx.charts: categories not parsed"
    );
    assert_eq!(
        chart.series[0].values,
        vec!["19.2", "22.3", "26.1", "32.4"],
        "xlsx.charts: values not parsed"
    );
    assert_eq!(chart.series[1].values, vec!["15.1", "18.9", "23.4", "29.8"]);
}

fn xlsx_read_images() {
    // F3a: the `images: Read` claim is image PRESENCE + metadata — the
    // reader must surface the xl/media/* part an `<xdr:pic>` anchor
    // references: part URI, content kind, byte size, PNG IHDR dimensions,
    // the cNvPr name/descr, and the worksheet anchor attribution.
    let pkg_bytes = build_xlsx_chart_image_package(true);
    let pkg = parse_opc(&pkg_bytes).expect("synthetic xlsx OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx.images read");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");

    assert_eq!(
        ss.images.len(),
        1,
        "xlsx.images: anchored image not populated into Spreadsheet.images"
    );
    let img = &ss.images[0];
    assert_eq!(img.part_uri, "xl/media/image1.png");
    assert_eq!(img.format, "png", "xlsx.images: content kind not derived");
    assert_eq!(
        img.width_px,
        Some(1),
        "xlsx.images: PNG IHDR width not parsed"
    );
    assert_eq!(
        img.height_px,
        Some(1),
        "xlsx.images: PNG IHDR height not parsed"
    );
    assert_eq!(
        img.size_bytes,
        PNG_1X1.len() as u64,
        "xlsx.images: byte size not surfaced"
    );
    assert_eq!(img.name.as_deref(), Some("Logo"), "xlsx.images: cNvPr name");
    assert_eq!(
        img.descr.as_deref(),
        Some("Company logo"),
        "xlsx.images: cNvPr descr (alt text)"
    );
    assert_eq!(img.sheet_index, Some(0));
    assert_eq!(img.sheet_name.as_deref(), Some("Sheet1"));
    assert_eq!(
        img.anchor_cell.as_deref(),
        Some("D4"),
        "xlsx.images: anchor cell not derived from the drawing anchor"
    );
    // The chart in the same package still surfaces (one drawing, two anchors).
    assert_eq!(ss.charts.len(), 1, "xlsx.images: sibling chart lost");
}

// ---------------------------------------------------------------------------
// F3b (gap X2): xlsx pivots + external_links honest-absent (None) rows —
// preservation probe
// ---------------------------------------------------------------------------
//
// Deliberately NOT registered in the read/write probe dispatch: the None
// rows' invariant (`none_rows_have_no_verified_direction`) is that a none row
// has NO probe in either table.  This is the positive half of the
// honest-absent claim instead: a synthetic workbook carrying a
// pivotCacheDefinition part and an externalLink part (no corpus xlsx fixture
// has either — the build_xlsx_chart_image_package convention applies) must
// (a) read cleanly with the features unsurfaced — the reader parses neither
// (honest absence) — and (b) survive a cell edit with both parts AND the
// workbook.xml carrying the <pivotCaches>/<externalReferences> registry
// elements byte-identical: the writer's untouched-parts guarantee (the E8
// property the None rows claim — preservation, not transformation).

fn build_xlsx_pivot_external_package() -> Vec<u8> {
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets><externalReferences><externalReference r:id="rId2"/></externalReferences><pivotCaches><pivotCache cacheId="1" r:id="rId3"/></pivotCaches></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink" Target="externalLinks/externalLink1.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheDefinition" Target="pivotCache/pivotCacheDefinition1.xml"/></Relationships>"#;
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#;
    let pivot_cache = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<pivotCacheDefinition xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><cacheSource type="worksheet"><worksheetSource ref="A1:B2" sheet="Sheet1"/></cacheSource></pivotCacheDefinition>"#;
    let external_link = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<externalLink xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><externalBook/></externalLink>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/pivotCache/pivotCacheDefinition1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.pivotCacheDefinition+xml"/><Override PartName="/xl/externalLinks/externalLink1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.externalLink+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".into(), content_types.to_vec());
    parts.insert("_rels/.rels".into(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".into(), workbook.to_vec());
    parts.insert("xl/_rels/workbook.xml.rels".into(), workbook_rels.to_vec());
    parts.insert("xl/worksheets/sheet1.xml".into(), sheet1.to_vec());
    parts.insert(
        "xl/pivotCache/pivotCacheDefinition1.xml".into(),
        pivot_cache.to_vec(),
    );
    parts.insert(
        "xl/externalLinks/externalLink1.xml".into(),
        external_link.to_vec(),
    );
    build_zip(&parts)
}

#[test]
fn xlsx_none_pivot_external_link_preservation() {
    // (a) READ half of the honest-absent claim: the package loads cleanly and
    // the pivot/externalLink features are simply not surfaced (no IR field,
    // no diagnostic) — the sheet data itself still reads.
    let input = build_xlsx_pivot_external_package();
    let pkg = parse_opc(&input).expect("synthetic xlsx OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx pivots/external_links read");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    assert_eq!(ss.sheets.len(), 1, "the workbook sheet must still read");

    // (b) WRITE half: a cell edit (SetCellValue on the existing A1, native
    // ref) produces different, OPC-valid output (guard_write's core asserts)
    // — and every pivot/externalLink part AND the workbook.xml carrying the
    // <pivotCaches>/<externalReferences> registry ride through byte-
    // identically (the untouched-parts guarantee the None rows claim).
    let output = guard_write(
        "xlsx",
        &input,
        vec![PatchOp::SetCellValue {
            // Native-ref A1 sugar (A11/OD3-B): matches the cell's `r` attr.
            cell: gp_core::ir::ElementId::from_str("A1"),
            value: "2".to_string(),
        }],
        "xlsx pivots/external_links preservation edit",
    );
    let in_parts = zip_parts(&input);
    let out_parts = zip_parts(&output);
    for uri in [
        "xl/pivotCache/pivotCacheDefinition1.xml",
        "xl/externalLinks/externalLink1.xml",
        "xl/workbook.xml",
        "xl/_rels/workbook.xml.rels",
    ] {
        assert_eq!(
            out_parts
                .get(uri)
                .unwrap_or_else(|| panic!("{uri} must survive the edit")),
            in_parts.get(uri).expect("input part"),
            "{uri} must ride through the edit byte-identically (None-row preservation)"
        );
    }
    // The edit itself is real: the sheet part changed.
    assert_ne!(
        out_parts
            .get("xl/worksheets/sheet1.xml")
            .expect("sheet part in output"),
        in_parts
            .get("xl/worksheets/sheet1.xml")
            .expect("sheet part in input"),
        "the SetCellValue edit must be byte-visible in the sheet part"
    );
}

fn pptx_read_core_properties() {
    let pres = read_presentation(&read_blob("cjk-text-pptx-001.pptx"));
    let props = pres
        .core_props
        .expect("pptx.core_properties read: core_props");
    assert_eq!(
        props.creator.as_deref(),
        Some("stichos"),
        "pptx.core_properties: corpus creator not surfaced"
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
    // C4 (audit C12): style delete — docx_delete_style removes the w:style
    // element from word/styles.xml (python-docx `style.delete()`; references
    // are NOT rewritten).  The python-docx read-back oracle lives in
    // harness/pyoracle/test_write_parity.py (test_docx_delete_style).
    let out2 = guard_write(
        "docx",
        &out,
        vec![PatchOp::DocxDeleteStyle {
            style_id: "GuardStyle".into(),
        }],
        "docx.styles delete_style write",
    );
    let parts2 = zip_parts(&out2);
    let styles2 = String::from_utf8_lossy(&parts2["word/styles.xml"]);
    assert!(
        !styles2.contains("GuardStyle"),
        "deleted style must be gone: {styles2}"
    );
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
    // Wave C1 (audit C10 / ranked finding 5): paragraph-level direct
    // formatting rides the same matrix row — probe DocxSetParaProps and
    // assert the ECMA-376 CT_PPr schema order the route must emit (wrong
    // order = schema-invalid).  The python-docx read-back oracle lives in
    // harness/pyoracle/test_write_parity.py (D1 doctrine).
    let output = guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxSetParaProps {
            elem: ElementId::from_str("para:1"),
            alignment: Some("center".into()),
            tab_stops: Vec::new(),
            indent_left_pt: Some(36.0),
            indent_right_pt: None,
            first_line_pt: Some(18.0),
            hanging_pt: None,
            spacing_before_pt: Some(6.0),
            spacing_after_pt: None,
            line_spacing: Some(1.5),
            line_rule: None,
            keep_next: Some(true),
            keep_lines: None,
            page_break_before: Some(true),
            shading: Some("FFFF00".into()),
            shading_pattern: None,
            shading_color: None,
        }],
        "docx.paragraphs set_para_props write",
    );
    let parts = zip_parts(&output);
    let doc = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    // The emitted pPr children must appear in CT_PPr schema order:
    // keepNext < pageBreakBefore < shd < spacing < ind < jc.
    let ordered = ["keepNext", "pageBreakBefore", "shd", "spacing", "ind", "jc"];
    let mut last_end = 0usize;
    for name in ordered {
        let needle = format!("<w:{name}");
        let pos = doc
            .find(&needle)
            .unwrap_or_else(|| panic!("docx.paragraphs: <w:{name}> missing from {doc}"));
        assert!(
            pos >= last_end,
            "docx.paragraphs: CT_PPr schema order violated at <w:{name}> in {doc}"
        );
        last_end = pos + needle.len();
    }
    // pPr must be the paragraph's FIRST child (CT_P sequence) — para:1 is
    // the "Second" paragraph; split on "<w:p>" yields [header, para:0 rest,
    // para:1, tail], so the patched paragraph is segment 2 and must open
    // with its pPr.
    let second = doc.split("<w:p>").nth(2).expect("second paragraph present");
    assert!(
        second.starts_with("<w:pPr>"),
        "docx.paragraphs: pPr must lead the paragraph: {second}"
    );
}

fn docx_write_tables() {
    let output = guard_write(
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
            // G5/D3: the style field rides this probe — byte-visible tblStyle.
            // G5b: the styleId form resolves verbatim against the fixture's
            // styles part (name-form resolution lives in the
            // docx_write_correctness suite).
            style: Some("TableGrid".into()),
        }],
        "docx.tables write",
    );
    // G5/D3: docx_add_table{style} must write <w:tblStyle w:val="TableGrid"/>
    // (the python-docx table.style= wire form) — leading the tblPr.
    let parts = zip_parts(&output);
    let doc = parts
        .get("word/document.xml")
        .expect("document part must exist");
    let dxml = String::from_utf8_lossy(doc);
    assert!(
        dxml.contains("<w:tblStyle w:val=\"TableGrid\"/>"),
        "docx_add_table{{style}} must write a tblStyle: {dxml}"
    );
    // C4/A7 close-out (audit §10.5 C4): the vertical merge → split round-trip
    // rides the same matrix row.  The merge writes w:vMerge restart + bare
    // continue; the split (the C4 inverse) must remove w:vMerge from the WHOLE
    // run — byte-visible: no vMerge survives in the output.
    let output = guard_write(
        "docx",
        &output,
        vec![PatchOp::DocxMergeCells {
            table: ElementId::from_str("table:0"),
            row: 0,
            col_start: 0,
            col_end: 0,
            row_end: Some(1),
        }],
        "docx.tables merge_cells write",
    );
    let parts = zip_parts(&output);
    let merged = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    assert!(
        merged.contains("vMerge"),
        "docx.tables: the vertical merge must write w:vMerge: {merged}"
    );
    let output = guard_write(
        "docx",
        &output,
        vec![PatchOp::DocxSplitCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
        }],
        "docx.tables split_cell vertical write",
    );
    let parts = zip_parts(&output);
    let split = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    );
    assert!(
        !split.contains("vMerge"),
        "docx.tables: the split must remove w:vMerge from the whole run: {split}"
    );
    // B5 (workplan 2026-12-30): table-level props ride the same matrix row —
    // byte-visible tblPr children at their ECMA CT_TblPr slots.  The
    // python-docx read-back oracle lives in
    // harness/pyoracle/test_wave_b_final.py.
    let output = guard_write(
        "docx",
        &output,
        vec![PatchOp::DocxSetTableProps {
            table: ElementId::from_str("table:0"),
            alignment: Some("center".into()),
            autofit: Some(false),
            table_direction: Some("rtl".into()),
        }],
        "docx.tables set_table_props write",
    );
    let parts = zip_parts(&output);
    let props = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    let tblpr_start = props.find("<w:tblPr>").expect("tblPr must exist");
    let tblpr = &props[tblpr_start..tblpr_start + 400];
    for (needle, what) in [
        ("<w:bidiVisual/>", "RTL writes the bare bidiVisual"),
        ("<w:jc w:val=\"center\"/>", "alignment rides w:jc"),
        (
            "<w:tblLayout w:type=\"fixed\"/>",
            "autofit=false → type=fixed",
        ),
    ] {
        assert!(
            tblpr.contains(needle),
            "docx.tables set_table_props: {what}: {tblpr}"
        );
    }
    // B6 (workplan 2026-12-30): the nested-table insert rides the same row —
    // the new w:tbl lives inside one w:tc with a trailing empty paragraph,
    // and the outer grid survives (no gridSpan/vMerge churn).  The
    // whole-tree addressing + depth-refusal oracles live in
    // harness/pyoracle/test_wave_b_final.py + the docx_writer unit tests.
    let output = guard_write(
        "docx",
        &output,
        vec![PatchOp::DocxAddNestedTable {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
            rows: 2,
            cols: 2,
            data: Some(vec![
                vec!["x".into(), "y".into()],
                vec!["z".into(), "w".into()],
            ]),
        }],
        "docx.tables add_nested_table write",
    );
    let parts = zip_parts(&output);
    let nested = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    assert!(
        nested.contains("</w:tbl><w:p/></w:tc>"),
        "docx.tables add_nested_table: table + trailing empty paragraph inside the tc: {nested}"
    );
    assert!(
        nested.contains(">x<") && nested.contains(">w<"),
        "docx.tables add_nested_table: nested data rides through: {nested}"
    );
}

/// G8 (OD7, workplan 2026-12-27): element-scoped `delete` — the matrix
/// `element_delete` write row.  Driven through the FULL executor
/// (`guard_executor_write`): the probe proves BOTH legs of the G8 change —
/// the policy gate no longer refuses the element-scoped op (the D1 blanket
/// DeletePart refusal is retired; DeletePart itself stays denied for
/// package-level part removal, pinned in gp-core c10_contract_tests) AND
/// the writer's DeleteNode route now resolves parent-side (the pre-G8 arm
/// searched the matched node's own children, so no delete ever applied).
/// The python-docx read-back oracle lives in
/// harness/pyoracle/test_write_parity.py (test_docx_delete_*).
fn docx_write_element_delete() {
    let base = sample_docx("GuardDelete");

    // 1. Paragraph delete by positional id — the paragraph (and its run)
    //    goes, the neighbour and the sectPr survive.
    let out = guard_executor_write(
        "docx",
        &base,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("para:0"),
        }],
        "docx.element_delete paragraph",
    );
    let doc = String::from_utf8_lossy(&zip_parts(&out)["word/document.xml"]).to_string();
    assert!(
        !doc.contains("GuardDelete"),
        "deleted paragraph text must be gone: {doc}"
    );
    assert!(
        doc.contains("Second"),
        "neighbour paragraph must survive: {doc}"
    );
    assert!(doc.contains("<w:sectPr"), "sectPr must survive: {doc}");

    // 2. Table delete — add a table first, then delete it by positional id;
    //    the whole w:tbl (rows/cells) goes wholesale.
    let with_table = guard_executor_write(
        "docx",
        &base,
        vec![PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 2,
            cols: 2,
            data: Some(vec![
                vec!["g1".into(), "g2".into()],
                vec!["g3".into(), "g4".into()],
            ]),
            style: None,
        }],
        "docx.element_delete fixture table",
    );
    let out2 = guard_executor_write(
        "docx",
        &with_table,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("table:0"),
        }],
        "docx.element_delete table",
    );
    let doc2 = String::from_utf8_lossy(&zip_parts(&out2)["word/document.xml"]).to_string();
    assert!(
        !doc2.contains("<w:tbl"),
        "deleted table must be gone: {doc2}"
    );
    assert!(
        doc2.contains("GuardDelete"),
        "paragraphs must survive the table delete: {doc2}"
    );

    // 3. Last-block policy: deleting EVERY paragraph is allowed (ECMA-376
    //    CT_Body permits an empty block sequence; python-docx reads a
    //    zero-paragraph body) — the body keeps its sectPr.
    let step1 = guard_executor_write(
        "docx",
        &base,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("para:1"),
        }],
        "docx.element_delete last-block step 1",
    );
    let out3 = guard_executor_write(
        "docx",
        &step1,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("para:0"),
        }],
        "docx.element_delete last-block step 2",
    );
    let doc3 = String::from_utf8_lossy(&zip_parts(&out3)["word/document.xml"]).to_string();
    assert!(
        !doc3.contains("<w:p>") && !doc3.contains("<w:p "),
        "every paragraph must be deletable: {doc3}"
    );
    assert!(
        doc3.contains("<w:sectPr"),
        "the body must keep its sectPr: {doc3}"
    );

    // 4. Refusal arms: an unknown id refuses honestly (OOX-E-081, Error —
    //    the executor flips accepted=false; INV-2, never a silent no-op).
    let result = OoxmlExecutor::default().execute(
        &base,
        FormatType::Docx,
        &[PatchOp::Delete {
            elem: ElementId::from_str("id-zznotfound"),
        }],
    );
    assert!(
        !result.accepted,
        "unknown id must refuse: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
        "expected OOX-E-081 Error refusal, got: {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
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
    // C4 (audit C7/P19): section append — docx_add_section.  The sentinel
    // sectPr stays the new last section (gaining the w:type start marker); a
    // clone lands in a fresh paragraph before it.  The python-docx read-back
    // oracle lives in harness/pyoracle/test_write_parity.py
    // (test_docx_add_section*).
    let output = guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxAddSection {
            start_type: Some("continuous".into()),
        }],
        "docx.sections add_section write",
    );
    let parts = zip_parts(&output);
    let doc = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    )
    .to_string();
    assert!(
        doc.contains(r#"w:val="continuous""#),
        "docx.sections: add_section must write the continuous start type: {doc}"
    );
}

fn docx_write_lists() {
    let output = guard_write(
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
    // C1 fix (audit §10.5): on a paragraph without a pPr, the w:pPr is
    // created as the FIRST child of w:p (CT_P sequence) — byte-visible:
    // the paragraph opens with <w:pPr>, before its runs.  The pre-C1 route
    // appended the pPr (and its numPr) at the END of the paragraph.
    let parts = zip_parts(&output);
    let doc = String::from_utf8_lossy(
        parts
            .get("word/document.xml")
            .expect("word/document.xml must survive"),
    );
    assert!(
        doc.contains("<w:p><w:pPr>"),
        "docx.lists: w:pPr must be the first child of w:p (CT_P): {doc}"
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

/// B4 (workplan 2026-12-30): the `docx_add_comment` `date` field — an
/// ISO-8601 ST_DateTime rides through to `w:date` verbatim (python-docx
/// `Comment.timestamp` reads it back); an invalid value refuses
/// pre-mutation (the OOX-E-089 invalid-value class — no comments part is
/// fabricated, INV-2); the omitted field keeps the documented
/// deterministic default `2026-01-01T00:00:00Z`.
#[test]
fn docx_write_comment_date_field() {
    // 1. An explicit date rides through verbatim (guard_write also runs
    //    `validate_package_bytes` — the output must stay schema-clean).
    let output = guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "dated".into(),
            author: None,
            initials: None,
            date: Some("2025-06-15T12:30:00Z".into()),
            runs: None,
        }],
        "docx.comments add write (date field)",
    );
    let parts = zip_parts(&output);
    let cxml = String::from_utf8_lossy(&parts["word/comments.xml"]);
    assert!(
        cxml.contains(r#"w:date="2025-06-15T12:30:00Z""#),
        "the supplied date must ride through to w:date: {cxml}"
    );

    // 2. Invalid value: honest refusal BEFORE any mutation — the output
    //    carries no comments part at all (validation precedes
    //    ensure_comments_part).
    let pkg = parse_opc(&sample_docx("anchor")).expect("sample parses");
    let result = DocxPatchWriter::new(
        &pkg,
        vec![PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "bad".into(),
            author: None,
            initials: None,
            date: Some("June 15".into()),
            runs: None,
        }],
    )
    .write()
    .expect("write returns Ok with diagnostics");
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
        "an invalid date must refuse OOX-E-089, got {:?}",
        result.diagnostics
    );
    assert!(
        !zip_parts(&result.output).contains_key("word/comments.xml"),
        "a refused date must not fabricate the comments part"
    );

    // 3. Omitted field: the documented deterministic default.
    let output = guard_write(
        "docx",
        &sample_docx("anchor"),
        vec![PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "default".into(),
            author: None,
            initials: None,
            date: None,
            runs: None,
        }],
        "docx.comments add write (default date)",
    );
    let parts = zip_parts(&output);
    let cxml = String::from_utf8_lossy(&parts["word/comments.xml"]);
    assert!(
        cxml.contains(r#"w:date="2026-01-01T00:00:00Z""#),
        "an omitted date keeps the documented default: {cxml}"
    );
}

/// Wave A4 (audit §3 contradiction 2): the `docx.comments` Write row must be
/// guarded on the ADD route too — not only the reply route.  The reply probe
/// (corpus fixture) and the add probe (synthetic docx, asserting the comments
/// part, its relationship, the content-type override and the range markup)
/// both run here; the python-docx loadability read-back lives in the pyoracle
/// (`test_docx_add_comment_op_apply` + the CLI/MCP sidecar tests).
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

    let input = sample_docx("anchor");
    let output = guard_write(
        "docx",
        &input,
        vec![PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "guard add probe".into(),
            author: Some("guard".into()),
            initials: Some("GU".into()),
            date: None,
            runs: None,
        }],
        "docx.comments add write",
    );
    let parts = zip_parts(&output);
    let comments = parts
        .get("word/comments.xml")
        .expect("add route must create word/comments.xml");
    let cxml = String::from_utf8_lossy(comments);
    assert!(
        cxml.contains("guard add probe"),
        "comments.xml must carry the added text: {cxml}"
    );
    let rels = parts
        .get("word/_rels/document.xml.rels")
        .expect("document rels must exist");
    assert!(
        String::from_utf8_lossy(rels).contains("relationships/comments"),
        "the comments relationship (what python-docx follows) must exist"
    );
    let doc = parts
        .get("word/document.xml")
        .expect("document part must exist");
    let dxml = String::from_utf8_lossy(doc);
    assert!(dxml.contains("commentRangeStart") && dxml.contains("commentReference"));

    // B8 (workplan 2026-12-30): the rich-runs payload rides the same
    // comments row — one w:r per run inside the comment's paragraph, with
    // the run props byte-visible.  The python-docx read-back oracle lives
    // in harness/pyoracle/test_wave_b_final.py (plain-text Comment.text +
    // XML-level formatting assertions).
    let output = guard_write(
        "docx",
        &input,
        vec![PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "plain".into(),
            author: Some("B8".into()),
            initials: None,
            date: None,
            runs: Some(vec![
                gp_core::patch::RichRun {
                    text: "rich ".into(),
                    bold: true,
                    color: Some("FF0000".into()),
                    ..Default::default()
                },
                gp_core::patch::RichRun {
                    text: "comment".into(),
                    italic: true,
                    ..Default::default()
                },
            ]),
        }],
        "docx.comments add write (runs payload)",
    );
    let parts = zip_parts(&output);
    let cxml = String::from_utf8_lossy(
        parts
            .get("word/comments.xml")
            .expect("the runs add route must create word/comments.xml"),
    );
    assert!(
        cxml.contains("<w:b/>") && cxml.contains(r#"<w:color w:val="FF0000"/>"#),
        "the runs payload must carry run props: {cxml}"
    );
    assert!(
        !cxml.contains(">plain<"),
        "runs REPLACE text (the set_table_cell precedence rule): {cxml}"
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
                style: None,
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
    let output = guard_write(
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
    // C1 fix (audit §10.5): CT_Style child order — the style's w:pPr lands
    // BEFORE its w:rPr (the pre-C1 route appended rPr then pPr at the END,
    // which is schema-invalid).  sample_docx carries a single Normal style,
    // so the first occurrence of each in styles.xml is the one written here.
    let parts = zip_parts(&output);
    let styles = String::from_utf8_lossy(
        parts
            .get("word/styles.xml")
            .expect("word/styles.xml must survive"),
    );
    let ppr = styles
        .find("w:pPr")
        .expect("docx.style_ext: w:pPr must exist");
    let rpr = styles
        .find("w:rPr")
        .expect("docx.style_ext: w:rPr must exist");
    assert!(
        ppr < rpr,
        "docx.style_ext: w:pPr must precede w:rPr (CT_Style order): {styles}"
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

/// B5 (audit §3-2 / contradiction 2): the `docx.comments` ReadWrite row
/// claims the read direction too — the reader surfaces one `comment:<id>`
/// feature node per `w:comment` with the author in `alt_text`
/// (docx.rs `collect_comment_feature_nodes`), AND the IR `Document.comments`
/// carries author + text per comment (F1/D2 — the data behind the CLI
/// `--detail full` `surface.docx.comments[]` block).  Corpus-backed per the
/// doctrine above: comments-annotations-docx-001 carries three comments;
/// the corpus-level per-node author-prefix evidence lives in
/// docx_read_surfacing.rs (`comments_surfaced_with_author`).
fn docx_read_comments() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let bytes = read_blob("comments-annotations-docx-001.docx");
    let pkg = parse_opc(&bytes).expect("comments-annotations-docx-001 must parse as OPC");
    let nodes = docx_feature_nodes(&pkg);
    let comments: Vec<&TaggedNode> = nodes
        .iter()
        .filter(|n| n.tag.starts_with("comment:"))
        .collect();
    assert_eq!(
        comments.len(),
        3,
        "docx.comments: expected 3 comment: nodes, got {:?}",
        comments.iter().map(|n| n.tag.clone()).collect::<Vec<_>>()
    );
    for node in comments {
        let author = node.alt_text.clone().unwrap_or_default();
        assert!(
            !author.is_empty(),
            "docx.comments: {} must carry the author in alt_text",
            node.tag
        );
    }

    // F1/D2: the IR read surface carries author AND text per comment (the
    // feature nodes carry the author only — the body text lives here).
    let result = DocxReader::new().read(&bytes).expect("read comments docx");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
    assert_eq!(
        doc.comments.len(),
        3,
        "docx.comments: expected 3 IR comments, got {}",
        doc.comments.len()
    );
    for c in &doc.comments {
        assert!(
            !c.author.is_empty(),
            "docx.comments: comment {} must carry the author",
            c.comment_id
        );
        let text: String = c
            .content
            .iter()
            .filter_map(|item| match item {
                gp_core::ir::SectionItem::Paragraph(p) => {
                    Some(p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(&format!("Comment {}", c.comment_id)),
            "docx.comments: comment {} must carry its body text, got {:?}",
            c.comment_id,
            text
        );
    }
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
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B2".into()),
            filter_columns: None,
        }],
        "xlsx.autofilter write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet.contains(r#"<autoFilter ref="A1:B2""#),
        "xlsx.autofilter write: autoFilter missing: {sheet}"
    );

    // C6 (audit G10, probe 29): re-setting the range on a sheet WITH
    // filterColumn criteria PRESERVES the criteria — the @ref is repointed
    // and the children survive (the pre-C6 route replaced the whole element).
    let fixture = sample_xlsx_with_filter_criteria();
    let out2 = guard_write(
        "xlsx",
        &fixture,
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B2".into()),
            filter_columns: None,
        }],
        "xlsx.autofilter criteria-preservation write",
    );
    let parts2 = zip_parts(&out2);
    let sheet2 = String::from_utf8_lossy(&parts2["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet2.contains(r#"<autoFilter ref="A1:B2"><filterColumn colId="0"><filters><filter val="keep"/></filters></filterColumn></autoFilter>"#),
        "xlsx.autofilter: criteria destroyed on range re-set: {sheet2}"
    );
    assert_eq!(
        sheet2.matches("<autoFilter ").count(),
        1,
        "xlsx.autofilter: duplicate autoFilter element: {sheet2}"
    );

    // C6-closure tranche (audit §10.5 C6): filter_columns WRITES new
    // criteria — on the create path AND the repoint path (replacing the
    // existing <filterColumn> children; <sortState> survives).
    let out3 = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B3".into()),
            filter_columns: Some(vec![gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec!["keep".into(), "drop".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            }]),
        }],
        "xlsx.autofilter criteria-write",
    );
    let parts3 = zip_parts(&out3);
    let sheet3 = String::from_utf8_lossy(&parts3["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet3.contains(
            r#"<autoFilter ref="A1:B3"><filterColumn colId="0"><filters><filter val="keep"/><filter val="drop"/></filters></filterColumn></autoFilter>"#
        ),
        "xlsx.autofilter criteria-write: criteria missing: {sheet3}"
    );

    let fixture4 = sample_xlsx_with_filter_criteria_and_sortstate();
    let out4 = guard_write(
        "xlsx",
        &fixture4,
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B3".into()),
            filter_columns: Some(vec![gp_core::patch::AutoFilterColumnSpec {
                col_id: 1,
                values: Some(vec!["new".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            }]),
        }],
        "xlsx.autofilter criteria-replace write",
    );
    let parts4 = zip_parts(&out4);
    let sheet4 = String::from_utf8_lossy(&parts4["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet4.contains(
            r#"<autoFilter ref="A1:B3"><filterColumn colId="1"><filters><filter val="new"/></filters></filterColumn><sortState ref="A1:A3"/>"#
        ),
        "xlsx.autofilter criteria-replace: replaced criteria or lost sortState: {sheet4}"
    );
    assert!(
        !sheet4.contains(r#"val="keep""#),
        "xlsx.autofilter criteria-replace: old criteria not replaced: {sheet4}"
    );

    // G4 (Wave G, X3): the customFilters/top10 operands WRITE — the
    // openpyxl FilterColumn(customFilters=/top10=) model (the two
    // non-<filters> CT_FilterColumn choice members).
    let out5 = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B3".into()),
            filter_columns: Some(vec![gp_core::patch::AutoFilterColumnSpec {
                col_id: 1,
                values: None,
                custom_filters: Some(vec![
                    gp_core::patch::AutoFilterCustomFilterSpec {
                        operator: Some("greaterThan".into()),
                        val: "5".into(),
                    },
                    gp_core::patch::AutoFilterCustomFilterSpec {
                        operator: Some("lessThan".into()),
                        val: "25".into(),
                    },
                ]),
                custom_filters_and: Some(true),
                top10: None,
            }]),
        }],
        "xlsx.autofilter customfilters-write",
    );
    let parts5 = zip_parts(&out5);
    let sheet5 = String::from_utf8_lossy(&parts5["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet5.contains(
            r#"<filterColumn colId="1"><customFilters and="1"><customFilter operator="greaterThan" val="5"/><customFilter operator="lessThan" val="25"/></customFilters></filterColumn>"#
        ),
        "xlsx.autofilter customfilters-write: operand missing: {sheet5}"
    );

    let out6 = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B3".into()),
            filter_columns: Some(vec![gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: None,
                custom_filters_and: None,
                top10: Some(gp_core::patch::AutoFilterTop10Spec {
                    top: Some(true),
                    percent: Some(false),
                    val: 2.0,
                    filter_val: None,
                }),
            }]),
        }],
        "xlsx.autofilter top10-write",
    );
    let parts6 = zip_parts(&out6);
    let sheet6 = String::from_utf8_lossy(&parts6["xl/worksheets/sheet1.xml"]);
    assert!(
        sheet6.contains(
            r#"<filterColumn colId="0"><top10 percent="0" top="1" val="2"/></filterColumn>"#
        ),
        "xlsx.autofilter top10-write: operand missing: {sheet6}"
    );

    // Malformed operands refuse honestly (OOX-E-099, INV-2) BEFORE any
    // mutation: duplicate col_id, empty values, col_id outside the span,
    // plus the G4 customFilters/top10 classes.
    let pkg = parse_opc(&fixture).expect("fixture parses");
    let refusals: Vec<(&str, gp_core::patch::AutoFilterColumnSpec)> = vec![
        (
            "duplicate col_id",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec!["a".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "empty values",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec![]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "col_id outside the range span",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 5,
                values: Some(vec!["a".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            },
        ),
        // G4 (Wave G, X3) refusal classes — same code, same INV-2
        // pre-mutation discipline.
        (
            "G4 no criterion kind",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "G4 two criterion kinds (values + top10)",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec!["a".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: Some(gp_core::patch::AutoFilterTop10Spec {
                    top: None,
                    percent: None,
                    val: 5.0,
                    filter_val: None,
                }),
            },
        ),
        (
            "G4 empty custom_filters",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: Some(vec![]),
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "G4 custom_filters_and without custom_filters",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: None,
                custom_filters_and: Some(true),
                top10: None,
            },
        ),
        (
            "G4 unknown operator",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: Some(vec![gp_core::patch::AutoFilterCustomFilterSpec {
                    operator: Some("greaterThanOrEqualTo".into()),
                    val: "5".into(),
                }]),
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "G4 three conditions (maxOccurs=2)",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: Some(vec![
                    gp_core::patch::AutoFilterCustomFilterSpec {
                        operator: None,
                        val: "1".into(),
                    },
                    gp_core::patch::AutoFilterCustomFilterSpec {
                        operator: None,
                        val: "2".into(),
                    },
                    gp_core::patch::AutoFilterCustomFilterSpec {
                        operator: None,
                        val: "3".into(),
                    },
                ]),
                custom_filters_and: None,
                top10: None,
            },
        ),
        (
            "G4 top10 val zero",
            gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: None,
                custom_filters: None,
                custom_filters_and: None,
                top10: Some(gp_core::patch::AutoFilterTop10Spec {
                    top: None,
                    percent: None,
                    val: 0.0,
                    filter_val: None,
                }),
            },
        ),
    ];
    for (what, spec) in refusals {
        let mut cols = vec![spec];
        if what == "duplicate col_id" {
            cols.push(gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec!["b".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            });
        }
        match XlsxPatchWriter::new(
            &pkg,
            vec![PatchOp::SetAutoFilter {
                sheet_name: "Data".into(),
                range: Some("A1:B2".into()),
                filter_columns: Some(cols),
            }],
        )
        .write()
        {
            Err(diags) => assert!(
                diags.iter().any(|d| d.code == "OOX-E-099"),
                "xlsx.autofilter criteria {what}: expected OOX-E-099, got {diags:?}"
            ),
            Ok(_) => panic!("xlsx.autofilter criteria {what}: expected refusal, got Ok"),
        }
    }
}

/// C6-closure tranche fixture: pre-existing <autoFilter> with filterColumn
/// criteria AND a <sortState> sibling (the criteria-replace path must not
/// clobber the sortState).
fn sample_xlsx_with_filter_criteria_and_sortstate() -> Vec<u8> {
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (uri, data) in zip_parts(&sample_xlsx()) {
        parts.insert(uri, data);
    }
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]).into_owned();
    let patched = sheet.replace(
        "</sheetData>",
        concat!(
            "</sheetData>",
            "<autoFilter ref=\"A1:A3\">",
            "<filterColumn colId=\"0\"><filters><filter val=\"keep\"/></filters></filterColumn>",
            "<sortState ref=\"A1:A3\"/>",
            "</autoFilter>"
        ),
    );
    assert_ne!(patched, sheet, "sortstate fixture injection point missing");
    parts.insert("xl/worksheets/sheet1.xml".to_string(), patched.into_bytes());
    build_zip(&parts)
}

/// C6 (audit G10): sample_xlsx with a pre-existing <autoFilter> carrying
/// filterColumn criteria (the audit's probe-29 fixture shape).
fn sample_xlsx_with_filter_criteria() -> Vec<u8> {
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (uri, data) in zip_parts(&sample_xlsx()) {
        parts.insert(uri, data);
    }
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]).into_owned();
    let patched = sheet.replace(
        "</sheetData>",
        concat!(
            "</sheetData>",
            "<autoFilter ref=\"A1:A3\">",
            "<filterColumn colId=\"0\"><filters><filter val=\"keep\"/></filters></filterColumn>",
            "</autoFilter>"
        ),
    );
    assert_ne!(patched, sheet, "autofilter fixture injection point missing");
    parts.insert("xl/worksheets/sheet1.xml".to_string(), patched.into_bytes());
    build_zip(&parts)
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

fn xlsx_write_rich_text() {
    let out = guard_write(
        "xlsx",
        &sample_xlsx(),
        vec![PatchOp::SetCellRich {
            cell: ElementId::from_str("A1"),
            runs: vec![
                gp_core::ir::CellRun {
                    text: "guard ".to_string(),
                    bold: Some(true),
                    color: None,
                    strikethrough: None,
                    size: None,
                },
                gp_core::ir::CellRun {
                    text: "rich".to_string(),
                    bold: None,
                    color: Some("FF0000".to_string()),
                    strikethrough: None,
                    size: None,
                },
            ],
        }],
        "xlsx.rich_text write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    // A5 (audit V5): the cell is rewritten as a single rich <is> — the old
    // content is replaced, never appended to.
    assert!(
        sheet.contains("<b/>"),
        "bold run property not written: {sheet}"
    );
    assert!(sheet.contains("guard "), "run text not written: {sheet}");
    assert!(
        sheet.contains("rgb=\"00FF0000\""),
        "run color not written: {sheet}"
    );
    assert!(
        sheet.contains(">rich</t>"),
        "second run text missing: {sheet}"
    );
    assert!(
        sheet.contains("t=\"inlineStr\""),
        "cell not converted to inlineStr: {sheet}"
    );
    assert!(
        !sheet.contains("Name"),
        "old cell content must be replaced, not kept: {sheet}"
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

/// C6 (audit G15/C10): the `row_col_dims` write row — SetRowColDim writes
/// width/height/hidden PLUS the ECMA-376 grouping attrs (outlineLevel/collapsed)
/// on BOTH the <col> and the <row> target, MERGING into an existing
/// <col>/<row> element (unsupplied attrs survive), and refusing invalid
/// operands honestly (OOX-E-097).  The fixture carries a pre-existing
/// <col min="3"> (width + style) and a pre-existing <row r="2"> (ht) so the
/// merge path is exercised, not just the create path.
fn xlsx_write_row_col_dims() {
    // Fixture: sample_xlsx + a <cols> block with a styled col on C + an
    // existing row-2 height.
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (uri, data) in zip_parts(&sample_xlsx()) {
        parts.insert(uri, data);
    }
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]).into_owned();
    let patched = sheet
        .replace(
            "<sheetFormatPr defaultRowHeight=\"15\"/>",
            "<sheetFormatPr defaultRowHeight=\"15\"/><cols><col min=\"3\" max=\"3\" width=\"11.50\" style=\"7\" customWidth=\"1\"/></cols>",
        )
        .replace(
            "<row r=\"2\">",
            "<row r=\"2\" ht=\"20.00\" customHeight=\"1\">",
        );
    assert_ne!(patched, sheet, "row_col_dims fixture injection failed");
    parts.insert("xl/worksheets/sheet1.xml".to_string(), patched.into_bytes());
    let fixture = build_zip(&parts);

    // col_index=2 (0-BASED → column C) + row_index=1 (0-BASED → row 2):
    // outline_level + collapsed land on the EXISTING <col>/<row> elements
    // and their pre-existing attrs survive the merge.
    let out = guard_write(
        "xlsx",
        &fixture,
        vec![PatchOp::SetRowColDim {
            sheet_name: "Data".into(),
            col_index: Some(2),
            width: None,
            row_index: Some(1),
            height: None,
            hidden: None,
            outline_level: Some(1),
            collapsed: Some(true),
            index_basis: None,
        }],
        "xlsx.row_col_dims write",
    );
    let parts = zip_parts(&out);
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]);
    // 0-based index basis proven: col_index=2 → <col min="3"> (column C).
    assert!(
        sheet.contains(r#"min="3""#),
        "xlsx.row_col_dims: 0-based col_index=2 must address <col min=\"3\">: {sheet}"
    );
    assert!(
        sheet.contains(r#"outlineLevel="1""#),
        "xlsx.row_col_dims: outlineLevel missing: {sheet}"
    );
    assert!(
        sheet.contains(r#"collapsed="1""#),
        "xlsx.row_col_dims: collapsed missing: {sheet}"
    );
    // Merge semantics: the pre-existing col width/style and row height survive.
    assert!(
        sheet.contains(r#"width="11.50""#),
        "xlsx.row_col_dims: pre-existing col width destroyed: {sheet}"
    );
    assert!(
        sheet.contains(r#"style="7""#),
        "xlsx.row_col_dims: pre-existing col style destroyed: {sheet}"
    );
    assert!(
        sheet.contains(r#"ht="20.00""#),
        "xlsx.row_col_dims: pre-existing row height destroyed: {sheet}"
    );

    // Invalid operands refuse honestly (OOX-E-097, INV-2): outline_level > 7,
    // a grid-exceeding index, an unknown index_basis, and a no-target op.
    let pkg = parse_opc(&fixture).expect("fixture parses");
    let refusals: Vec<(&str, PatchOp)> = vec![
        (
            "outline_level 8",
            PatchOp::SetRowColDim {
                sheet_name: "Data".into(),
                col_index: Some(0),
                width: None,
                row_index: None,
                height: None,
                hidden: None,
                outline_level: Some(8),
                collapsed: None,
                index_basis: None,
            },
        ),
        (
            "col_index 16384 (beyond XFD)",
            PatchOp::SetRowColDim {
                sheet_name: "Data".into(),
                col_index: Some(16384),
                width: Some(10.0),
                row_index: None,
                height: None,
                hidden: None,
                outline_level: None,
                collapsed: None,
                index_basis: None,
            },
        ),
        (
            "unknown index_basis",
            PatchOp::SetRowColDim {
                sheet_name: "Data".into(),
                col_index: Some(0),
                width: Some(10.0),
                row_index: None,
                height: None,
                hidden: None,
                outline_level: None,
                collapsed: None,
                index_basis: Some("two".into()),
            },
        ),
        (
            "no target index",
            PatchOp::SetRowColDim {
                sheet_name: "Data".into(),
                col_index: None,
                width: Some(10.0),
                row_index: None,
                height: None,
                hidden: None,
                outline_level: None,
                collapsed: None,
                index_basis: None,
            },
        ),
    ];
    for (what, op) in refusals {
        match XlsxPatchWriter::new(&pkg, vec![op]).write() {
            Err(diags) => assert!(
                diags.iter().any(|d| d.code == "OOX-E-097"),
                "xlsx.row_col_dims {what}: expected OOX-E-097, got {diags:?}"
            ),
            Ok(_) => panic!("xlsx.row_col_dims {what}: expected refusal, got Ok"),
        }
    }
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

    // C6 (audit G14, probe 22): an INVERTED range refuses OOX-E-056 with no
    // mutation — the op docstring has promised this since W4; the pre-C6
    // route silently normalized the endpoints and "sorted" the wrong span.
    let input = sample_xlsx();
    let pkg = parse_opc(&input).expect("fixture parses");
    for inverted in ["ZZ1:AA3", "A5:A1"] {
        match XlsxPatchWriter::new(
            &pkg,
            vec![PatchOp::SortRange {
                sheet_name: "Data".into(),
                range: inverted.into(),
                sort_col: Some(1),
                descending: None,
            }],
        )
        .write()
        {
            Err(diags) => assert!(
                diags.iter().any(|d| d.code == "OOX-E-056"),
                "xlsx.sort inverted {inverted}: expected OOX-E-056, got {diags:?}"
            ),
            Ok(_) => panic!("xlsx.sort inverted {inverted}: expected refusal, got Ok"),
        }
    }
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
        vec![
            PatchOp::PptxAddTable {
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
            },
            // Wave C5 (C5, audit S5/R15): table-property parity — the widths
            // map 1:1 onto the gridCols (100/200/300pt → 1270000/2540000/
            // 3810000 EMU), the style GUID lands in tblPr, and firstRow=false
            // applies python-pptx's default-removal to the attribute the
            // add-table just wrote.
            PatchOp::PptxSetTableProps {
                slide_id: "0".into(),
                shape_id: None,
                table_style_id: Some("{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}".into()),
                first_row: Some(false),
                band_row: Some(true),
                col_widths_pt: Some(vec![100.0, 200.0, 300.0]),
                row_heights_pt: None,
            },
            // C5-remainder (closes the C5 deferral): table-cell paragraph
            // addressing — paragraph-level props land on the (0, 0) cell's
            // paragraph (python-pptx `table.cell(0, 0).text_frame.paragraphs[0]`):
            // alignment + indent level + a buChar bullet, all at
            // CT_TextParagraphProperties order. The added table is the slide's
            // only graphicFrame — cNvPr id 3 (max id 2 + 1).
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "3".into(),
                paragraph_index: 0,
                level: Some(1),
                alignment: Some("center".into()),
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: Some("\u{2022}".into()),
                bullet_none: None,
                table_row: Some(0),
                table_col: Some(0),
            },
        ],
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
    // C5 (audit S5): the table-property writes landed.
    assert!(
        slide.contains(r#"w="1270000""#) && slide.contains(r#"w="3810000""#),
        "C5 column widths missing: {slide}"
    );
    assert!(
        slide.contains("5C22544A-7EE6-4342-B048-85BDC9FD1C3A"),
        "C5 tableStyleId missing: {slide}"
    );
    assert!(
        !slide.contains("firstRow"),
        "C5 firstRow=false should have removed the attribute: {slide}"
    );
    // C5-remainder: the table-cell paragraph props landed on cell (0, 0) —
    // algn/lvl on the cell paragraph's pPr + the buChar bullet (the shape
    // path's buChar assertion lives in pptx_write_rich_text).
    assert!(
        slide.contains(r#"algn="ctr""#),
        "C5-remainder cell paragraph alignment missing: {slide}"
    );
    assert!(
        slide.contains(r#"lvl="1""#),
        "C5-remainder cell paragraph level missing: {slide}"
    );
    assert!(
        slide.contains("<a:buChar char=\"\u{2022}\"/>"),
        "C5-remainder cell paragraph bullet missing: {slide}"
    );
}

/// W5 rich text: one styled run appended to the fixture's "TextBox 1" —
/// sz (hundredths of pt), bold, srgbClr and the run text all land in the
/// slide XML.
fn pptx_write_rich_text() {
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![
            PatchOp::PptxAddRunText {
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
            },
            // Wave C5 (C5, audit S5/G9): paragraph-property parity on the
            // shape's first paragraph — the pPr is created with lvl/algn
            // attributes and the lnSpc/spcBef children at schema order.
            // C5-remainder: the buChar bullet write rides the same op — the
            // bullet element lands at its PPR_ORDER slot (after the spacing
            // children).
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: Some(2),
                alignment: Some("center".into()),
                space_before_pt: Some(6.0),
                space_after_pt: None,
                line_spacing: Some(1.5),
                line_spacing_pt: None,
                bullet_char: Some("\u{2022}".into()),
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
        ],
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
    // C5 (audit S5/G9): the paragraph-property writes landed.
    assert!(
        slide.contains(r#"lvl="2""#),
        "C5 indent level missing: {slide}"
    );
    assert!(
        slide.contains(r#"algn="ctr""#),
        "C5 alignment missing: {slide}"
    );
    assert!(
        slide.contains(r#"spcPct val="150000""#),
        "C5 line spacing missing: {slide}"
    );
    assert!(
        slide.contains(r#"spcPts val="600""#),
        "C5 space-before missing: {slide}"
    );
    // C5-remainder: the buChar bullet write landed at its PPR_ORDER slot
    // (after the spacing children, before tabLst/defRPr — here simply last).
    assert!(
        slide.contains("<a:buChar char=\"\u{2022}\"/>"),
        "C5-remainder buChar missing: {slide}"
    );
    let spc = slide.find("<a:spcBef").expect("spcBef present");
    let bu = slide.find("<a:buChar").expect("buChar present");
    assert!(spc < bu, "buChar must follow the spacing children: {slide}");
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

fn pptx_write_hyperlinks() {
    // C3 (audit W10/R22/G2): the fixture's shape id=2 carries a run with NO
    // rPr, and build_pptx_with_parts creates no slide .rels — so this probe
    // exercises both the rPr-creation path and the rels-Add path at once.
    let out = guard_write(
        "pptx",
        &sample_pptx("Guard"),
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/guard".into(),
            elem: ElementId::from_str("2"),
            tooltip: Some("Guard Tip".into()),
        }],
        "pptx.hyperlinks write",
    );
    let parts = zip_parts(&out);
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        slide.contains("<a:hlinkClick") && slide.contains(r#"tooltip="Guard Tip""#),
        "hlinkClick not written: {slide}"
    );
    // The external hyperlink rel lands on the slide's .rels part (created on
    // demand — the source fixture had none).
    let rels = String::from_utf8_lossy(
        parts
            .get("ppt/slides/_rels/slide1.xml.rels")
            .unwrap_or_else(|| panic!("slide1 rels part missing from output")),
    );
    assert!(
        rels.contains("relationships/hyperlink")
            && rels.contains("https://example.com/guard")
            && rels.contains(r#"TargetMode="External""#),
        "hyperlink rel not written: {rels}"
    );
}

/// §10.5 C3 read completion: the reader parses run-level `<a:hlinkClick>`
/// into `PptxRun.hyperlink`. Synthetic fixture (no corpus pptx carries a
/// hyperlink — verified): one shape with an EXTERNAL-linked run (URL target
/// verbatim + tooltip + r:id), a PLAIN run (honest absence — no hyperlink
/// field, never fabricated), and an INTERNAL slide-jump run (the rel target
/// resolved to its package part URI — the xlsx W7c / docx convention;
/// python-pptx `run.hyperlink.address` surfaces the raw rel target, this
/// reader the unambiguous package URI). Asserts the IR fields directly, the
/// `pptx_read_notes` pattern (notes are IR fields, not tagged nodes).
/// Wave F4 extension (audit §14.5): a second package asserts the
/// TABLE-CELL route — `PptxTable.cell_paragraphs` carries the cell's
/// structured runs with their hyperlinks resolved through the same
/// slide-rels scope (the flat `rows` projection stays unchanged).
fn pptx_read_hyperlinks() {
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_hyperlinks()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_hyperlinks(),
        ),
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
    let element = pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| !e.paragraphs.is_empty())
        .expect("pptx.hyperlinks read: no text shape surfaced");
    let runs = &element.paragraphs[0].runs;
    assert_eq!(runs.len(), 3, "pptx.hyperlinks read: fixture run count");

    // External link: URL verbatim + tooltip + r:id.
    let ext = runs[0]
        .hyperlink
        .as_ref()
        .expect("pptx.hyperlinks read: external-linked run carries no hyperlink");
    assert_eq!(ext.target.as_deref(), Some("https://example.com/hl"));
    assert_eq!(ext.tooltip.as_deref(), Some("HL Tip"));
    assert_eq!(ext.rid.as_deref(), Some("rIdH1"));

    // Plain run: honest absence.
    assert!(
        runs[1].hyperlink.is_none(),
        "pptx.hyperlinks read: a run without hlinkClick must not carry a hyperlink"
    );

    // Internal slide jump: rel target resolved to the package part URI.
    let jump = runs[2]
        .hyperlink
        .as_ref()
        .expect("pptx.hyperlinks read: slide-jump run carries no hyperlink");
    assert_eq!(jump.target.as_deref(), Some("ppt/slides/slide2.xml"));
    assert_eq!(jump.rid.as_deref(), Some("rIdH2"));

    // Wave F4 (audit §14.5): TABLE-CELL runs surface theirs too — the
    // structured cell paragraphs (`PptxTable.cell_paragraphs`, parallel to
    // the flat `rows`) carry the cell's runs with their hyperlinks resolved
    // through the SAME slide-rels scope. Second synthetic package: a 1×2
    // table whose cell (0,0) run is external-linked, cell (0,1) plain.
    let cell_pkg = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_table_cell_hyperlink(),
        ),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_cell_hyperlink(),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let cell_pres = read_presentation(&cell_pkg);
    let table = cell_pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find_map(|e| e.table.as_ref())
        .expect("pptx.hyperlinks read: no table surfaced");
    assert_eq!(
        table.rows.len(),
        table.cell_paragraphs.len(),
        "pptx.hyperlinks read: cell_paragraphs must stay parallel to rows"
    );
    let cell_runs = &table.cell_paragraphs[0][0][0].runs;
    assert_eq!(cell_runs.len(), 1, "pptx.hyperlinks read: cell run count");
    let cell_hl = cell_runs[0]
        .hyperlink
        .as_ref()
        .expect("pptx.hyperlinks read: table-cell run carries no hyperlink");
    assert_eq!(
        cell_hl.target.as_deref(),
        Some("https://example.com/cell-link")
    );
    assert_eq!(cell_hl.tooltip.as_deref(), Some("Cell Tip"));
    assert_eq!(cell_hl.rid.as_deref(), Some("rIdC1"));
    // The flat `rows` projection is unchanged (the cell text still joins).
    assert_eq!(table.rows[0][0], "linked");
    // Plain cell: honest absence.
    assert!(
        table.cell_paragraphs[0][1][0].runs[0].hyperlink.is_none(),
        "pptx.hyperlinks read: a cell run without hlinkClick must not carry a hyperlink"
    );
}

/// Wave F4 (audit §14.5 / P5): picture crop READ — the `picture_crop` row is
/// ReadWrite since F4, so the read direction needs its own probe. Synthetic
/// fixture: one pic with `<a:xfrm rot="2010000">` (33.5°) + `<a:srcRect
/// l="25000" t="10000" r="5000" b="7500"/>` (fractions 0.25/0.1/0.05/0.075 —
/// the W5 write representation ÷ 100 000), and a SECOND pic with neither
/// attribute (honest absence — never python-pptx's implicit 0.0/0.0
/// defaults, the `Chart::legend_pos` precedent). Asserts the IR fields
/// directly (crop/rotation are IR fields, not tagged nodes — the
/// `pptx_read_notes` pattern).
fn pptx_read_picture_crop() {
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_picture(Some(2_010_000), Some((25_000, 10_000, 5_000, 7_500))),
        ),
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
    let pic = pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| matches!(e.kind, gp_core::ir::SlideElementKind::Image))
        .expect("pptx.picture_crop read: no picture surfaced");
    assert_eq!(
        pic.rotation,
        Some(33.5),
        "pptx.picture_crop read: rot 2010000 must read as 33.5 degrees"
    );
    assert_eq!(pic.crop_left, Some(0.25));
    assert_eq!(pic.crop_top, Some(0.1));
    assert_eq!(pic.crop_right, Some(0.05));
    assert_eq!(pic.crop_bottom, Some(0.075));

    // Honest absence: a pic with no @rot and no srcRect carries NONE of the
    // five fields (never fabricated defaults).
    let bare_pkg = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_picture(None, None),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let bare_pres = read_presentation(&bare_pkg);
    let bare_pic = bare_pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| matches!(e.kind, gp_core::ir::SlideElementKind::Image))
        .expect("pptx.picture_crop read: no picture surfaced (bare)");
    assert_eq!(
        bare_pic.rotation, None,
        "bare pic must not fabricate rotation"
    );
    assert_eq!(bare_pic.crop_left, None, "bare pic must not fabricate crop");
    assert_eq!(bare_pic.crop_top, None);
    assert_eq!(bare_pic.crop_right, None);
    assert_eq!(bare_pic.crop_bottom, None);
}

/// Wave F4 bonus (NOT in the dispatch — the F4 round-trip proof): the W5
/// `PptxSetPictureCrop` WRITE route and the F4 READ route round-trip — a
/// written crop fraction reads back as the written fraction (the two ÷ 100
/// 000 representations mirror each other; python-pptx `picture.crop_left`
/// parity on both ends). Synthetic pic fixture (the writer needs only the
/// `<a:blip>` element present — no rel resolution).
#[test]
fn f4_picture_crop_write_read_round_trip() {
    let input = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_picture(None, None),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    // Honest pre-state: no crop before the write.
    let pre = read_presentation(&input);
    let pre_pic = pre
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| matches!(e.kind, gp_core::ir::SlideElementKind::Image))
        .expect("f4 round-trip: no picture surfaced (pre)");
    assert_eq!(pre_pic.crop_left, None);

    let out = guard_write(
        "pptx",
        &input,
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "7".into(),
            crop_left: Some(0.25),
            crop_right: None,
            crop_top: Some(0.1),
            crop_bottom: None,
        }],
        "pptx.picture_crop F4 round-trip",
    );
    let post = read_presentation(&out);
    let post_pic = post
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| matches!(e.kind, gp_core::ir::SlideElementKind::Image))
        .expect("f4 round-trip: no picture surfaced (post)");
    assert_eq!(
        post_pic.crop_left,
        Some(0.25),
        "written crop_left 0.25 must read back as 0.25"
    );
    assert_eq!(
        post_pic.crop_top,
        Some(0.1),
        "written crop_top 0.1 must read back as 0.1"
    );
    assert_eq!(
        post_pic.crop_right, None,
        "unwritten sides stay honestly absent"
    );
    assert_eq!(post_pic.crop_bottom, None);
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

    // Wave F4 (audit §14.5 / P5): placeholder INHERITED geometry — the
    // slide→layout→master chain with provenance. Three synthetic packages:
    //
    // A) LAYOUT stage via TYPE UNIQUENESS: slide ph `<p:ph type="title"/>`
    //    (no idx, NO xfrm) + layout ph `<p:ph type="title" idx="0"/>` WITH
    //    xfrm — the REAL default-template shape (python-pptx clones the slide
    //    title without @idx while the layout title carries idx="0";
    //    python-pptx resolves the pair through its idx-0 library default,
    //    stichos through type uniqueness) → the shape resolves the layout
    //    geometry, `geometry_source == "layout"`.
    // B) MASTER stage: slide ph `<p:ph type="body"/>` (no xfrm) + layout ph
    //    `<p:ph type="body"/>` (idx-less — stage (a) of the type branch)
    //    WITHOUT xfrm + master ph `<p:ph type="body"/>` WITH xfrm (claimed
    //    via the master's slideLayout rel) → the chain continues to the
    //    master, `geometry_source == "master"`.
    // C) HONEST ABSENCE: a BARE `<p:ph/>` (no idx, no type) never matches —
    //    python-pptx's implicit idx-0/OBJECT defaults are library defaults,
    //    not package data (the `Chart::legend_pos` precedent); the shape
    //    honestly carries no geometry and no provenance.
    let layout_pkg = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_inheritable_ph(Some("title"), None, "Guard title"),
        ),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_to_layout("../slideLayouts/slideLayout1.xml"),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml_with_ph(
                Some("title"),
                Some(0),
                Some((457_200, 274_320, 8_229_600, 1_143_000)),
            ),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let layout_pres = read_presentation(&layout_pkg);
    let title_ph = layout_pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| e.placeholder_type.as_deref() == Some("title"))
        .expect("placeholders F4: no title placeholder surfaced");
    assert_eq!(title_ph.geometry_source.as_deref(), Some("layout"));
    // EMU→pt (÷ 12 700, the A8 units): 36.0 / 21.6 / 648.0 / 90.0.
    assert_eq!(title_ph.x_pt, Some(36.0));
    assert_eq!(title_ph.y_pt, Some(21.6));
    assert_eq!(title_ph.width_pt, Some(648.0));
    assert_eq!(title_ph.height_pt, Some(90.0));

    let master_pkg = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_inheritable_ph(Some("body"), None, "Guard body"),
        ),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_to_layout("../slideLayouts/slideLayout1.xml"),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml_with_ph(Some("body"), None, None),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml_with_ph("body", (457_200, 1_600_200, 8_229_600, 3_657_600)),
        ),
        (
            "ppt/slideMasters/_rels/slideMaster1.xml.rels",
            &build_master_rels_to_layout("../slideLayouts/slideLayout1.xml"),
        ),
    ]);
    let master_pres = read_presentation(&master_pkg);
    let body_ph = master_pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| e.placeholder_type.as_deref() == Some("body"))
        .expect("placeholders F4: no body placeholder surfaced");
    assert_eq!(body_ph.geometry_source.as_deref(), Some("master"));
    // 36.0 / 126.0 / 648.0 / 288.0 pt.
    assert_eq!(body_ph.x_pt, Some(36.0));
    assert_eq!(body_ph.y_pt, Some(126.0));
    assert_eq!(body_ph.width_pt, Some(648.0));
    assert_eq!(body_ph.height_pt, Some(288.0));

    let bare_pkg = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        (
            "ppt/slides/slide1.xml",
            &build_slide_with_inheritable_ph(None, None, "Guard bare"),
        ),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_to_layout("../slideLayouts/slideLayout1.xml"),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml_with_ph(
                Some("title"),
                None,
                Some((457_200, 274_320, 8_229_600, 1_143_000)),
            ),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]);
    let bare_pres = read_presentation(&bare_pkg);
    // A TYPELESS `<p:ph>` surfaces with the pre-existing `shape` kind (B2
    // behavior — no `placeholder:` kind without a raw type), so locate it by
    // its cNvPr name.
    let bare_ph = bare_pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .find(|e| e.shape_name.as_deref() == Some("Guard Inherit Ph"))
        .expect("placeholders F4: no placeholder surfaced (bare)");
    assert_eq!(
        bare_ph.geometry_source, None,
        "a bare <p:ph/> must never match the chain (no fabricated idx-0/OBJECT defaults)"
    );
    assert_eq!(
        bare_ph.x_pt, None,
        "bare <p:ph/> must not fabricate geometry"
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
    // B4: the `charts: Read` claim is chart DATA, not just frame surfacing.
    // Synthetic package: a graphicFrame slide whose `.rels` reference a real
    // chart part (clustered column, two named series, four categories,
    // numeric values, title, bottom legend). The reader must populate
    // `Presentation.charts` with all of it — and the graphicFrame must still
    // surface as a slide element.
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        ("ppt/charts/chart1.xml", &build_chart_xml()),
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

    // Frame surfacing (the pre-B4 claim) still holds.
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

    // B4: chart data reaches the IR.
    assert_eq!(
        pres.charts.len(),
        1,
        "pptx.charts: chart part not populated into Presentation.charts"
    );
    let chart = &pres.charts[0];
    assert_eq!(chart.name, "chart1");
    assert_eq!(chart.slide_index, Some(0));
    assert_eq!(
        chart.chart_type.as_deref(),
        Some("barChart"),
        "pptx.charts: chart type not parsed"
    );
    assert_eq!(chart.grouping.as_deref(), Some("clustered"));
    assert_eq!(chart.bar_dir.as_deref(), Some("col"));
    assert_eq!(
        chart.title.as_deref(),
        Some("Quarterly Sales"),
        "pptx.charts: chart title not parsed"
    );
    assert_eq!(
        chart.has_legend,
        Some(true),
        "pptx.charts: legend presence not parsed"
    );
    assert_eq!(chart.legend_pos.as_deref(), Some("b"));
    assert_eq!(chart.series.len(), 2, "pptx.charts: series not parsed");
    assert_eq!(chart.series[0].name, "Q1 Sales");
    assert_eq!(chart.series[1].name, "Q2 Sales");
    assert_eq!(
        chart.series[0].categories,
        vec!["North", "South", "East", "West"],
        "pptx.charts: categories not parsed"
    );
    assert_eq!(
        chart.series[0].values,
        vec!["19.2", "22.3", "26.1", "32.4"],
        "pptx.charts: values not parsed"
    );
    assert_eq!(chart.series[1].values, vec!["15.1", "18.9", "23.4", "29.8"]);
    // C7b read completion: a category chart carries no xVal/bubbleSize, so the
    // additive fields stay None (the reader never fabricates them).
    assert_eq!(chart.series[0].x_values, None);
    assert_eq!(chart.series[0].bubble_sizes, None);

    // C7b read completion — native scatter/bubble fixtures: the reader surfaces
    // the `<c:xVal>`/`<c:yVal>`/`<c:bubbleSize>` caches (yVal feeds `values`;
    // those families carry no `<c:val>`).  This is the read-side counterpart to
    // the write-guard family loop's scatter/bubble round-trip.
    let scatter_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <c:chart><c:plotArea><c:scatterChart><c:scatterStyle val="lineMarker"/><c:varyColors val="0"/>
    <c:ser><c:idx val="0"/><c:order val="0"/>
      <c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>S0</c:v></c:pt></c:strCache></c:strRef></c:tx>
      <c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>1.0</c:v></c:pt><c:pt idx="1"><c:v>2.0</c:v></c:pt></c:numCache></c:numRef></c:xVal>
      <c:yVal><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>3.0</c:v></c:pt><c:pt idx="1"><c:v>4.0</c:v></c:pt></c:numCache></c:numRef></c:yVal>
      <c:smooth val="0"/>
    </c:ser>
    <c:axId val="111111111"/><c:axId val="222222222"/>
  </c:scatterChart></c:plotArea></c:chart>
</c:chartSpace>"#;
    let pres = read_presentation(&build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        ("ppt/charts/chart1.xml", scatter_xml),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]));
    let chart = &pres.charts[0];
    assert_eq!(
        chart.chart_type.as_deref(),
        Some("scatterChart"),
        "pptx.charts: scatter type not parsed"
    );
    let ser = &chart.series[0];
    assert_eq!(ser.categories, Vec::<String>::new());
    assert_eq!(
        ser.x_values,
        Some(vec!["1.0".to_string(), "2.0".to_string()]),
        "pptx.charts: scatter xVal not parsed"
    );
    assert_eq!(ser.values, vec!["3.0", "4.0"]);
    assert_eq!(ser.bubble_sizes, None);

    // B4 read completion — the four additive read fields on the same row:
    // strRef title links (title_ref), multi-level categories, orphan chart
    // parts, and the embedded worksheet workbook.
    // (a) a pure strRef title (no cache) surfaces its link, never text:
    let pres = read_presentation(&build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        (
            "ppt/charts/chart1.xml",
            &adapters_ooxml::pptx::build_chart_xml_strref_title(None),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]));
    let chart = &pres.charts[0];
    assert_eq!(chart.title.as_deref(), Some(""));
    assert_eq!(
        chart.title_ref.as_deref(),
        Some("Sheet1!$B$1"),
        "pptx.charts: strRef title link not surfaced"
    );
    assert_eq!(chart.series[0].multi_level_categories, None);
    assert_eq!(chart.embedded_workbook, None);
    assert!(pres.orphan_charts.is_empty());

    // (b) multi-level categories surface ALL levels:
    let pres = read_presentation(&build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        (
            "ppt/charts/chart1.xml",
            &adapters_ooxml::pptx::build_chart_xml_multilevel_categories(),
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]));
    let ser = &pres.charts[0].series[0];
    assert_eq!(
        ser.multi_level_categories,
        Some(vec![
            vec![
                "North".to_string(),
                "North".to_string(),
                "South".to_string()
            ],
            vec!["Q1".to_string(), "Q2".to_string(), "Q3".to_string()],
        ]),
        "pptx.charts: multi-level categories not surfaced"
    );

    // (c) an unreferenced chart part surfaces as an orphan (slide_index None):
    let pres = read_presentation(&build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        ("ppt/charts/chart1.xml", &build_chart_xml()),
        ("ppt/charts/chart2.xml", &build_chart_xml()),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]));
    assert_eq!(pres.charts.len(), 1);
    assert_eq!(
        pres.orphan_charts.len(),
        1,
        "pptx.charts: orphan chart part not surfaced"
    );
    assert_eq!(pres.orphan_charts[0].name, "chart2");
    assert_eq!(pres.orphan_charts[0].slide_index, None);

    // (d) the embedded worksheet workbook is parsed: presence + sheet names +
    // the cells the chart's c:f references point at.
    let xlsx = {
        use adapters_ooxml::create_xlsx::create_minimal_xlsx;
        let cell = |r: usize, c: usize, v: &str| SheetCell {
            id: ElementId::derive(
                "sheet_cell",
                &[&format!("cell:{}:{}", r, c)],
                &v.to_string(),
            ),
            row: r,
            col: c,
            value: Some(v.to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["sheet:0"], "Sheet1"),
            name: "Sheet1".to_string(),
            rows: vec![SheetRow {
                id: ElementId::derive("sheet_row", &["row:0"], &"row:0".to_string()),
                cells: vec![cell(0, 1, "North")],
                ..Default::default()
            }],
            ..Default::default()
        };
        create_minimal_xlsx(&Spreadsheet {
            ir_version: gp_core::ir::IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        })
        .expect("guard fixture xlsx")
    };
    let pres = read_presentation(&build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &build_slide_with_graphic()),
        (
            "ppt/slides/_rels/slide1.xml.rels",
            &build_slide_rels_with_chart(),
        ),
        (
            "ppt/charts/chart1.xml",
            &adapters_ooxml::pptx::build_chart_xml_strref_title(None),
        ),
        (
            "ppt/charts/_rels/chart1.xml.rels",
            &adapters_ooxml::pptx::build_chart_rels_with_package(
                "../embeddings/Microsoft_Excel_Sheet1.xlsx",
            ),
        ),
        ("ppt/embeddings/Microsoft_Excel_Sheet1.xlsx", &xlsx),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
    ]));
    let ew = pres.charts[0]
        .embedded_workbook
        .as_ref()
        .expect("pptx.charts: embedded workbook not parsed");
    assert_eq!(
        ew.part_uri, "ppt/embeddings/Microsoft_Excel_Sheet1.xlsx",
        "pptx.charts: embedded workbook part URI wrong"
    );
    assert_eq!(ew.sheets, vec!["Sheet1".to_string()]);
    assert!(
        ew.referenced_cells
            .iter()
            .any(|c| c.reference == "Sheet1!B1" && c.value.as_deref() == Some("North")),
        "pptx.charts: referenced cell not resolved in the embedded workbook: {:?}",
        ew.referenced_cells
    );
}

/// Wave C7a (audit 03-python-pptx V11): the WRITE side of `pptx.charts` —
/// `PptxAddChart` creates the chart part, its CT Override, the slide→chart
/// rel, and the `<p:graphicFrame>` carrying `<c:chart r:id>`. The probe
/// asserts the byte-visible structure AND — the load-bearing half — that the
/// generated chart round-trips through the B4 reader (`Presentation.charts`
/// populated from the WRITTEN bytes: type/grouping/bar_dir/title/series/
/// categories/values), which is the same claim the read probe makes for
/// python-pptx-authored charts.
fn pptx_write_charts() {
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
        vec![PatchOp::PptxAddChart {
            slide_id: "0".into(),
            chart_type: "column_clustered".into(),
            title: Some("Guard Chart".into()),
            categories: vec!["Jan".into(), "Feb".into()],
            series: vec![PptxChartSeries {
                name: "Sales".into(),
                values: vec![1.5, 2.0],
                x_values: None,
                bubble_sizes: None,
                color: None,
            }],
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            legend: None,
            legend_position: None,
            category_axis_title: None,
            value_axis_title: None,
        }],
        "pptx.charts write",
    );
    let parts = zip_parts(&out);

    // The chart part exists with the generated content.
    let chart = String::from_utf8_lossy(&parts["ppt/charts/chart1.xml"]);
    assert!(
        chart.contains("<c:barChart>"),
        "pptx.charts: barChart element missing: {chart}"
    );
    assert!(
        chart.contains(r#"<c:barDir val="col"/>"#),
        "pptx.charts: barDir=col missing: {chart}"
    );
    assert!(
        chart.contains(r#"<c:grouping val="clustered"/>"#),
        "pptx.charts: grouping=clustered missing: {chart}"
    );
    assert!(
        chart.contains("<c:v>Sales</c:v>")
            && chart.contains("<c:v>Jan</c:v>")
            && chart.contains("<c:v>Feb</c:v>"),
        "pptx.charts: series name/categories missing: {chart}"
    );
    assert!(
        chart.contains("<c:v>1.5</c:v>") && chart.contains("<c:v>2.0</c:v>"),
        "pptx.charts: values missing (integral 2.0 must print with .0): {chart}"
    );
    assert!(
        chart.contains("Guard Chart"),
        "pptx.charts: title missing: {chart}"
    );

    // CT Override for the chart part.
    let ct = String::from_utf8_lossy(&parts["[Content_Types].xml"]);
    assert!(
        ct.contains("/ppt/charts/chart1.xml") && ct.contains("drawingml.chart+xml"),
        "pptx.charts: CT override missing: {ct}"
    );

    // Slide→chart rel + the graphicFrame's inline-namespaced chart ref.
    let rels = String::from_utf8_lossy(&parts["ppt/slides/_rels/slide1.xml.rels"]);
    assert!(
        rels.contains("relationships/chart") && rels.contains("../charts/chart1.xml"),
        "pptx.charts: slide→chart rel missing: {rels}"
    );
    let slide = String::from_utf8_lossy(&parts["ppt/slides/slide1.xml"]);
    assert!(
        slide.contains("<c:chart ")
            && slide.contains("xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\""),
        "pptx.charts: graphicFrame chart ref missing: {slide}"
    );
    assert!(
        slide.contains("<p:graphicFrame>"),
        "pptx.charts: graphicFrame missing: {slide}"
    );

    // The load-bearing round-trip: the B4 reader populates Presentation.charts
    // from the WRITTEN bytes.
    let pres = read_presentation(&out);
    assert_eq!(
        pres.charts.len(),
        1,
        "pptx.charts: written chart not read back"
    );
    let c = &pres.charts[0];
    assert_eq!(c.chart_type.as_deref(), Some("barChart"));
    assert_eq!(c.grouping.as_deref(), Some("clustered"));
    assert_eq!(c.bar_dir.as_deref(), Some("col"));
    assert_eq!(c.title.as_deref(), Some("Guard Chart"));
    assert_eq!(c.series.len(), 1);
    assert_eq!(c.series[0].name, "Sales");
    assert_eq!(c.series[0].categories, vec!["Jan", "Feb"]);
    assert_eq!(c.series[0].values, vec!["1.5", "2.0"]);

    // C7b: one probe per major plot family — each wire chart_type must generate
    // the correct plot-area element AND round-trip through the B4 reader with
    // the correct raw element type (the reader surfaces the `<c:*Chart>` element
    // name).  scatter/bubble carry `<c:xVal>` (and, for bubble, `<c:bubbleSize>`)
    // instead of `<c:cat>`; the reader surfaces those as x_values/bubble_sizes.
    let family_probes: &[(&str, &str, bool, bool)] = &[
        // (wire chart_type, expected read-back type, needs x_values, needs bubble_sizes)
        ("area", "areaChart", false, false),
        ("three_d_area", "area3DChart", false, false),
        ("bar_clustered", "barChart", false, false),
        ("line", "lineChart", false, false),
        ("pie", "pieChart", false, false),
        ("doughnut", "doughnutChart", false, false),
        ("radar", "radarChart", false, false),
        ("xy_scatter", "scatterChart", true, false),
        ("bubble", "bubbleChart", true, true),
    ];
    for (wire, expected, needs_x, needs_bubble) in family_probes {
        let series = PptxChartSeries {
            name: "S0".into(),
            values: vec![1.5, 2.5, 3.5],
            x_values: if *needs_x {
                Some(vec![1.0, 2.0, 3.0])
            } else {
                None
            },
            bubble_sizes: if *needs_bubble {
                Some(vec![10.0, 20.0, 30.0])
            } else {
                None
            },
            color: None,
        };
        let categories = if *needs_x {
            vec![]
        } else {
            vec!["A".into(), "B".into(), "C".into()]
        };
        let out = guard_write(
            "pptx",
            &deck,
            vec![PatchOp::PptxAddChart {
                slide_id: "0".into(),
                chart_type: wire.to_string(),
                title: Some("Guard".into()),
                categories,
                series: vec![series],
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                legend: None,
                legend_position: None,
                category_axis_title: None,
                value_axis_title: None,
            }],
            &format!("pptx.charts write [{wire}]"),
        );
        let parts = zip_parts(&out);
        let chart = String::from_utf8_lossy(&parts["ppt/charts/chart1.xml"]);
        let elem = format!("<c:{expected}>");
        assert!(
            chart.contains(&elem),
            "pptx.charts [{wire}]: {elem} element missing: {chart}"
        );
        let pres = read_presentation(&out);
        assert_eq!(
            pres.charts.len(),
            1,
            "pptx.charts [{wire}]: written chart not read back"
        );
        let c = &pres.charts[0];
        assert_eq!(
            c.chart_type.as_deref(),
            Some(*expected),
            "pptx.charts [{wire}]: read-back type mismatch"
        );
        if *needs_x {
            assert_eq!(
                c.series[0].x_values,
                Some(vec![
                    "1.0".to_string(),
                    "2.0".to_string(),
                    "3.0".to_string()
                ]),
                "pptx.charts [{wire}]: xVal not surfaced"
            );
        }
        if *needs_bubble {
            assert_eq!(
                c.series[0].bubble_sizes,
                Some(vec![
                    "10.0".to_string(),
                    "20.0".to_string(),
                    "30.0".to_string()
                ]),
                "pptx.charts [{wire}]: bubbleSize not surfaced"
            );
        }
    }
}

/// B5 (audit §3-3): the `pptx.theme` Read row — the reader parses
/// ppt/theme/theme1.xml into `Presentation.theme_fonts`/`accent_colors`
/// (parse_theme) and ir_convert surfaces `theme_font:*` / `accent_color:*`
/// tagged nodes; inspect emits `surface.pptx.theme` (B2).  Synthetic
/// fixture (corpus-independent): a deck carrying a minimal theme part.
fn pptx_read_theme() {
    let theme_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Guard Theme"><a:themeElements><a:fontScheme name="Guard"><a:majorFont><a:latin typeface="GuardMajor"/></a:majorFont><a:minorFont><a:latin typeface="GuardMinor"/></a:minorFont></a:fontScheme><a:clrScheme name="Guard"><a:accent1><a:srgbClr val="1F4E79"/></a:accent1><a:accent2><a:srgbClr val="C00000"/></a:accent2></a:clrScheme></a:themeElements></a:theme>"#;
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", &build_presentation_xml(1)),
        ("ppt/slides/slide1.xml", &pptx_slide_xml("Guard")),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &build_layout_xml("Blank", "blank"),
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &build_master_xml("Office Theme"),
        ),
        ("ppt/theme/theme1.xml", theme_xml),
    ]);
    let pres = read_presentation(&pkg_bytes);
    let fonts: Vec<(&str, &str, &str)> = pres
        .theme_fonts
        .iter()
        .map(|f| {
            (
                f.type_name.as_str(),
                f.panel.as_str(),
                f.minor_font.as_str(),
            )
        })
        .collect();
    assert!(
        fonts.contains(&("major", "latin", "GuardMajor"))
            && fonts.contains(&("minor", "latin", "GuardMinor")),
        "pptx.theme: theme fonts not surfaced: {fonts:?}"
    );
    assert_eq!(
        pres.accent_colors,
        vec!["#1F4E79".to_string(), "#C00000".to_string()],
        "pptx.theme: accent colors not surfaced"
    );
    let ir = ir_convert::ir_document_from_presentation(&pres);
    let tags = ir_tags(&ir);
    assert!(
        tags.iter().any(|t| t.starts_with("theme_font:")),
        "pptx.theme: no theme_font: tagged node in IR tree, got {tags:?}"
    );
    assert!(
        tags.iter().any(|t| t.starts_with("accent_color:")),
        "pptx.theme: no accent_color: tagged node in IR tree, got {tags:?}"
    );
}

/// B5 (audit §3-3): the `pptx.slide_size` Read row — `<p:sldSz>` parses
/// into `Presentation.width_pt`/`height_pt` (EMU→pt, A8 units) and ir_convert
/// surfaces a `slide_size` tagged node; inspect emits
/// `surface.pptx.slide_size` (B2).  Synthetic fixture (corpus-independent):
/// 12192000 x 6858000 EMU = 960 x 540 pt (the standard 4:3 deck size).
fn pptx_read_slide_size() {
    let pres_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId2"/></p:sldLayoutIdLst><p:sldMasterIdLst><p:sldMasterId id="2147483649" r:id="rId3"/></p:sldMasterIdLst></p:presentation>"#;
    let pkg_bytes = build_pptx_with_parts(vec![
        ("ppt/presentation.xml", pres_xml),
        ("ppt/slides/slide1.xml", &pptx_slide_xml("Guard")),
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
    let (w, h) = (
        pres.width_pt.unwrap_or(f64::NAN),
        pres.height_pt.unwrap_or(f64::NAN),
    );
    assert!(
        (w - 960.0).abs() < 0.001 && (h - 540.0).abs() < 0.001,
        "pptx.slide_size: expected 960 x 540 pt, got {w} x {h}"
    );
    let ir = ir_convert::ir_document_from_presentation(&pres);
    let tags = ir_tags(&ir);
    assert!(
        tags.iter().any(|t| t == "slide_size"),
        "pptx.slide_size: no slide_size tagged node in IR tree, got {tags:?}"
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
    // C6-closure tranche: the read arm exercises the criteria round-trip —
    // write filter_columns, then the inspect surface must surface the
    // written criteria (the reader descends into the <filters> wrapper).
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B2".into()),
            filter_columns: Some(vec![gp_core::patch::AutoFilterColumnSpec {
                col_id: 0,
                values: Some(vec!["keep".into()]),
                custom_filters: None,
                custom_filters_and: None,
                top10: None,
            }]),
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

/// B3 (audit R24): cell comments read back end-to-end — write a comment
/// through the real route, re-read the package, and assert the `comment:<ref>`
/// tagged node reaches the IR tree. Synthetic fixture (no corpus dependency):
/// the sample workbook has no comments part, so the write creates one and the
/// B3 reader must discover it via the worksheet rels.
fn xlsx_read_cell_comments() {
    let tags = xlsx_tags_after_ops(
        &sample_xlsx(),
        vec![PatchOp::SetCellComment {
            sheet_name: "Data".into(),
            cell_ref: "B2".into(),
            text: "guard comment".into(),
            author: Some("Guard".into()),
        }],
        "xlsx.cell_comments read",
    );
    assert_tag_contains(&tags, "comment:B2", "xlsx.cell_comments read");
}

/// B3 (audit R11): rich-text runs read back on BOTH encodings:
/// 1. SST rich runs — Excel's native encoding stores per-run formatting
///    inside sharedStrings.xml (`<si><r><rPr>…`); build a minimal package
///    with a rich `<si>` and assert the reader carries the runs through to
///    SheetCell::rich.
/// 2. Inline rich runs — write through the real SetCellRich route (which
///    rewrites the cell as a rich `<is>`), re-read, and assert the runs
///    survive the round-trip.
fn xlsx_read_rich_text() {
    // Part 1 — SST rich runs (synthetic fixture).
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>1</v></c></row></sheetData></worksheet>"#;
    // Index 0 is plain (must stay rich: None); index 1 carries two runs.
    let shared_strings = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2"><si><t>plain</t></si><si><r><rPr><b/><color rgb="FF0000"/></rPr><t>bold</t></r><r><rPr><strike/><sz val="14"/></rPr><t> struck</t></r></si></sst>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());
    parts.insert("xl/sharedStrings.xml".to_string(), shared_strings.to_vec());

    let pkg = parse_opc(&build_zip(&parts)).expect("rich-text fixture OPC parse");
    let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
    assert_no_errors(&rr.diagnostics, "xlsx.rich_text read (SST)");
    let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
    let a1 = &ss.sheets[0].rows[0].cells[0];
    assert_eq!(
        a1.value.as_deref(),
        Some("bold struck"),
        "SST rich text must concatenate"
    );
    let runs = a1
        .rich
        .as_ref()
        .expect("SST rich runs must surface on SheetCell::rich");
    assert_eq!(runs.len(), 2, "expected two SST runs, got {runs:?}");
    assert_eq!(runs[0].text, "bold");
    assert_eq!(runs[0].bold, Some(true));
    // 6-char rgb survives intact (the reader normalizes to 6-digit RGB —
    // the last-6-chars convention, B3).
    assert_eq!(runs[0].color.as_deref(), Some("FF0000"));
    assert_eq!(runs[1].text, " struck");
    assert_eq!(runs[1].strikethrough, Some(true));
    assert_eq!(runs[1].size, Some(14.0));

    // Part 2 — inline rich runs via the real SetCellRich write route.
    let tags_bytes = {
        let out = guard_write(
            "xlsx",
            &sample_xlsx(),
            vec![PatchOp::SetCellRich {
                cell: ElementId::from_str("A1"),
                runs: vec![
                    gp_core::ir::CellRun {
                        text: "guard ".to_string(),
                        bold: Some(true),
                        color: None,
                        strikethrough: None,
                        size: None,
                    },
                    gp_core::ir::CellRun {
                        text: "rich".to_string(),
                        bold: None,
                        color: Some("FF0000".to_string()),
                        strikethrough: None,
                        size: None,
                    },
                ],
            }],
            "xlsx.rich_text read (inline)",
        );
        let pkg = parse_opc(&out).expect("round-trip OPC parse");
        let rr = adapters_ooxml::xlsx::read_xlsx(&pkg).expect("read_xlsx");
        assert_no_errors(&rr.diagnostics, "xlsx.rich_text read (inline)");
        let ss: gp_core::ir::Spreadsheet = serde_json::from_slice(&rr.ir).expect("Spreadsheet IR");
        ss
    };
    let a1 = &tags_bytes.sheets[0].rows[0].cells[0];
    let runs = a1
        .rich
        .as_ref()
        .expect("inline rich runs must survive the round-trip");
    assert_eq!(runs.len(), 2, "expected two inline runs, got {runs:?}");
    assert_eq!(runs[0].text, "guard ");
    assert_eq!(runs[0].bold, Some(true));
    assert_eq!(runs[1].text, "rich");
    assert_eq!(runs[1].color.as_deref(), Some("FF0000"));
}
