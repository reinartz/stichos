// SPDX-License-Identifier: MIT OR Apache-2.0
//! W6 ODF "truth surfaces": guards the `odt`/`ods`/`odp` rows of
//! `gp_core::capability::CAPABILITIES` against actual adapter behavior.
//!
//! Doctrine (mirrors `crates/adapters-ooxml/tests/capability_guard.rs`):
//! * every row that claims a write direction has a probe that runs the real
//!   `OdfPatchExecutor` and asserts byte-different, re-parseable output;
//! * every row that claims a read direction has a probe that runs the real
//!   reader and asserts the feature reaches the IR;
//! * `Write`-only rows have NO read probe on purpose — the read surface does
//!   not exist (that is what the row advertises);
//! * `None` rows have no probes at all — if one ever grows a route, the
//!   invariant test below fails and the matrix must be updated honestly.
//!
//! The `docx`/`xlsx`/`pptx`/`cross` rows are NOT probed here: they live in
//! `crates/adapters-ooxml/tests/capability_guard.rs` (or the cli/gp-core
//! crates), and the dependency DAG forbids adapters-ooxml from depending on
//! adapters-odf — so each side guards its own formats and skips the other's.

use std::io::{Cursor, Write};

use adapters_odf::comments::comment_feature_nodes;
use adapters_odf::manifest::{parse_odf, OdfPackage};
use adapters_odf::odp::read_odp;
use adapters_odf::ods::read_ods;
use adapters_odf::odt::read_odt;
use adapters_odf::patch_executor::OdfPatchExecutor;
use gp_core::capability::{FeatureState, CAPABILITIES};
use gp_core::diagnostics::Severity;
use gp_core::executor::FormatType;
use gp_core::ir::{Document, ElementId, Presentation, SectionItem, Spreadsheet};
use gp_core::patch::{PatchOp, RunProperties};

type FileOpts = zip::write::FileOptions<'static, ()>;

const MIME_ODT: &str = "application/vnd.oasis.opendocument.text";
const MIME_ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
const MIME_ODP: &str = "application/vnd.oasis.opendocument.presentation";

const ODF_FORMATS: [&str; 3] = ["odt", "ods", "odp"];

// ---------------------------------------------------------------------------
// Fixtures (same builder shape as the patch_executor test module)
// ---------------------------------------------------------------------------

/// Build a minimal ODF package: `mimetype` first (Stored), then the given
/// parts (Deflated), plus a manifest declaring the root media type.
fn build_odf(mime: &str, parts: &[(&str, &str)]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
        let stored: FileOpts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflate: FileOpts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        w.start_file("mimetype", stored).unwrap();
        w.write_all(mime.as_bytes()).unwrap();
        for (path, data) in parts {
            w.start_file(*path, deflate).unwrap();
            w.write_all(data.as_bytes()).unwrap();
        }
        w.start_file("META-INF/manifest.xml", deflate).unwrap();
        let manifest = format!(
            "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"{}\"/><manifest:default manifest:full-path=\"\" manifest:media-type=\"text/xml\"/></manifest:manifest>",
            mime
        );
        w.write_all(manifest.as_bytes()).unwrap();
        w.finish().unwrap();
    }
    buf
}

const ODT_CONTENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:body><office:text><text:p>Guard Anchor</text:p><text:p>Second Para</text:p><text:p><text:span fo:font-weight="bold" fo:font-style="italic" fo:font-name="Inter" fo:font-size="12pt">Spanned</text:span></text:p><table:table><table:table-row><table:table-cell><text:p>CellOne</text:p></table:table-cell><table:table-cell><text:p>CellTwo</text:p></table:table-cell></table:table-row></table:table><text:p>Lead <office:annotation office:name="anno1"><dc:creator>ZZGuard</dc:creator><dc:date>2026-01-01T00:00:00</dc:date><text:p>Annotation text</text:p></office:annotation> tail</text:p></office:text></office:body></office:document-content>"#;

const ODT_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="GP Body" style:family="paragraph"><style:text-properties fo:font-size="12pt"/></style:style></office:styles></office:document-styles>"#;

fn odt_fixture() -> Vec<u8> {
    build_odf(
        MIME_ODT,
        &[("content.xml", ODT_CONTENT), ("styles.xml", ODT_STYLES)],
    )
}

/// Sheet1: two real rows of two cells each (no `table:table-column`, so slot
/// A1 is a real cell).  Calc: a formula cell whose cached value matches (no
/// parity diagnostic) plus an annotated cell.  Grid: 3 columns × 2 rows of
/// plain cells — the merge probe takes a partial-width 2×2 merge (A1:B2) here
/// so no fully-covered row is ever introduced (that refuses ODF-E-022).
const ODS_CONTENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell office:value-type="string" office:string-value="Hello"><text:p>Hello</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="World"><text:p>World</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string" office:string-value="Row2"><text:p>Row2</text:p></table:table-cell><table:table-cell><text:p>B2</text:p></table:table-cell></table:table-row></table:table><table:table table:name="Calc"><table:table-row><table:table-cell office:value-type="float" office:value="2"><text:p>2</text:p></table:table-cell><table:table-cell table:formula="of:=1+1" office:value-type="float" office:value="2"><text:p>2</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="C1"><text:p>C1</text:p><office:annotation office:name="canno"><dc:creator>ZZGuard</dc:creator><text:p>ods annotation</text:p></office:annotation></table:table-cell></table:table-row></table:table><table:table table:name="Grid"><table:table-row><table:table-cell office:value-type="string" office:string-value="GA1"><text:p>GA1</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="GB1"><text:p>GB1</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="GC1"><text:p>GC1</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string" office:string-value="GA2"><text:p>GA2</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="GB2"><text:p>GB2</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="GC2"><text:p>GC2</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;

fn ods_fixture() -> Vec<u8> {
    build_odf(MIME_ODS, &[("content.xml", ODS_CONTENT)])
}

const ODP_CONTENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"><office:presentation><draw:page draw:name="page1" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:frame draw:name="Frame1"><draw:text-box><text:p>Old Shape Text</text:p></draw:text-box></draw:frame></draw:page><draw:page draw:name="page2" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:frame draw:name="Frame2"><draw:text-box><text:p>Second Page</text:p></draw:text-box></draw:frame></draw:page></office:presentation></office:document-content>"#;

fn odp_fixture() -> Vec<u8> {
    build_odf(MIME_ODP, &[("content.xml", ODP_CONTENT)])
}

/// A meta.xml part in the spec shape (terms nested in `<office:meta>`,
/// as pandoc/LibreOffice emit) — the C2 core-properties read fixtures.
const META_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2">
  <office:meta>
    <meta:generator>stichos-guard</meta:generator>
    <dc:title>Guard Meta Title</dc:title>
    <dc:subject>Guard Subject</dc:subject>
    <meta:keyword>guard-keyword</meta:keyword>
    <meta:initial-creator>First Guard</meta:initial-creator>
    <dc:creator>ZZGuardAuthor</dc:creator>
    <meta:creation-date>2026-01-01T00:00:00</meta:creation-date>
    <dc:date>2026-01-02T00:00:00</dc:date>
  </office:meta>
</office:document-meta>"#;

fn odt_meta_fixture() -> Vec<u8> {
    build_odf(
        MIME_ODT,
        &[
            ("content.xml", ODT_CONTENT),
            ("styles.xml", ODT_STYLES),
            ("meta.xml", META_XML),
        ],
    )
}

fn ods_meta_fixture() -> Vec<u8> {
    build_odf(
        MIME_ODS,
        &[("content.xml", ODS_CONTENT), ("meta.xml", META_XML)],
    )
}

fn odp_meta_fixture() -> Vec<u8> {
    build_odf(
        MIME_ODP,
        &[("content.xml", ODP_CONTENT), ("meta.xml", META_XML)],
    )
}

/// A `SetCoreProps` op carrying only the given title/subject operands
/// (the C2 probes; every other operand stays None).
fn set_core_props(title: Option<&str>, subject: Option<&str>) -> PatchOp {
    PatchOp::SetCoreProps {
        title: title.map(str::to_string),
        creator: None,
        subject: subject.map(str::to_string),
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

fn format_type(format: &str) -> FormatType {
    match format {
        "odt" => FormatType::Odt,
        "ods" => FormatType::Ods,
        "odp" => FormatType::Odp,
        other => panic!("unknown ODF format `{other}`"),
    }
}

// ---------------------------------------------------------------------------
// Element-id recipes (mirrors of the executor's index walks — see
// `odt_eid`/`ods_cell_id`/`index_odp` in patch_executor.rs)
// ---------------------------------------------------------------------------

fn odt_para_id(text: &str) -> String {
    ElementId::derive("paragraph", &["para:0"], &text.to_string())
        .as_str()
        .to_string()
}

fn odt_table_id() -> String {
    ElementId::derive("table", &["table:0"], &String::new())
        .as_str()
        .to_string()
}

fn ods_cell_id(ri: usize, ci: usize) -> String {
    ElementId::from_content_hash("sheet_cell", &[&format!("row:{ri}:col:{ci}")], "")
        .as_str()
        .to_string()
}

fn odp_slide_id(si: usize) -> String {
    ElementId::from_content_hash("slide", &[&format!("slide:{si}")], "")
        .as_str()
        .to_string()
}

fn odp_shape_id(local_name: &str) -> String {
    ElementId::from_content_hash(local_name, &[], "")
        .as_str()
        .to_string()
}

// ---------------------------------------------------------------------------
// Executor harness
// ---------------------------------------------------------------------------

fn exec(format: &str, src: &[u8], ops: &[PatchOp]) -> gp_core::executor::ExecuteResult {
    OdfPatchExecutor::new().execute(src, format_type(format), ops)
}

/// Run a write probe: the batch must be accepted, byte-different, and the
/// output must re-parse through the package parser AND the format reader.
fn guard_write(format: &str, src: &[u8], ops: &[PatchOp], what: &str) -> Vec<u8> {
    let res = exec(format, src, ops);
    assert!(res.accepted, "{what}: batch refused: {:?}", res.diagnostics);
    assert!(
        res.diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "{what}: error diagnostics on accepted batch: {:?}",
        res.diagnostics
    );
    assert_ne!(res.output, src, "{what}: output is byte-identical to input");
    let pkg = parse_odf(&res.output)
        .unwrap_or_else(|e| panic!("{what}: output package does not parse: {e:?}"));
    reparse(format, &pkg, what);
    res.output
}

/// The output of every write probe must survive a full reader round-trip.
fn reparse(format: &str, pkg: &OdfPackage, what: &str) {
    match format {
        "odt" => {
            let rr = read_odt(pkg).unwrap_or_else(|e| panic!("{what}: read_odt failed: {e:?}"));
            let _doc: Document = serde_json::from_slice(&rr.ir)
                .unwrap_or_else(|e| panic!("{what}: IR decode failed: {e}"));
        }
        "ods" => {
            let rr = read_ods(pkg).unwrap_or_else(|e| panic!("{what}: read_ods failed: {e:?}"));
            let _ss: Spreadsheet = serde_json::from_slice(&rr.ir)
                .unwrap_or_else(|e| panic!("{what}: IR decode failed: {e}"));
        }
        "odp" => {
            let rr = read_odp(pkg).unwrap_or_else(|e| panic!("{what}: read_odp failed: {e:?}"));
            let _pres: Presentation = serde_json::from_slice(&rr.ir)
                .unwrap_or_else(|e| panic!("{what}: IR decode failed: {e}"));
        }
        other => panic!("unknown ODF format `{other}`"),
    }
}

fn part(out: &[u8], path: &str) -> String {
    let pkg = parse_odf(out).expect("output package parses");
    let data = pkg
        .parts
        .iter()
        .find(|p| p.path == path)
        .unwrap_or_else(|| panic!("part `{path}` missing from output"))
        .data
        .clone();
    String::from_utf8_lossy(&data).into_owned()
}

// ---------------------------------------------------------------------------
// Write probes — one per claimed write direction
// ---------------------------------------------------------------------------

fn probe_odt_paragraphs_write() {
    let src = odt_fixture();
    let pid = odt_para_id("Guard Anchor");
    // replace_text on the anchored paragraph.
    let out = guard_write(
        "odt",
        &src,
        &[PatchOp::ReplaceText {
            elem: ElementId::from_str(&pid),
            old: "Guard".to_string(),
            new: "ZZGuard".to_string(),
        }],
        "odt.paragraphs write (replace_text)",
    );
    let content = part(&out, "content.xml");
    assert!(
        content.contains("ZZGuard Anchor"),
        "replace_text not visible in output: {content}"
    );
    // docx_add_paragraph after the rewritten paragraph (content-anchored id
    // changed with the text — recompute the recipe).
    let out2 = guard_write(
        "odt",
        &out,
        &[PatchOp::DocxAddParagraph {
            anchor: ElementId::from_str(&odt_para_id("ZZGuard Anchor")),
            content: "ZZGuardPara".to_string(),
            style: None,
            runs: None,
        }],
        "odt.paragraphs write (docx_add_paragraph)",
    );
    let content2 = part(&out2, "content.xml");
    assert!(content2.contains("ZZGuardPara"), "{content2}");
    assert_eq!(
        content2.matches("<text:p").count(),
        content.matches("<text:p").count() + 1,
        "paragraph count did not increase"
    );
    // delete the untouched second paragraph (content-anchored id recipe).
    let out3 = guard_write(
        "odt",
        &out2,
        &[PatchOp::Delete {
            elem: ElementId::from_str(&odt_para_id("Second Para")),
        }],
        "odt.paragraphs write (delete)",
    );
    let content3 = part(&out3, "content.xml");
    assert!(
        !content3.contains("Second Para"),
        "deleted paragraph survived: {content3}"
    );
    assert!(content3.contains("ZZGuardPara"), "{content3}");
}

fn probe_odt_styles_write() {
    let src = odt_fixture();
    let out = guard_write(
        "odt",
        &src,
        &[
            PatchOp::SetStyle {
                style_id: "ZZGuardStyle".to_string(),
                name: "ZZ Guard Style".to_string(),
                style_type: "paragraph".to_string(),
                based_on: None,
                bold: Some(true),
                italic: None,
                font_name: Some("Inter".to_string()),
                font_size_pt: Some(12.0),
            },
            PatchOp::AssignStyle {
                elem: ElementId::from_str(&odt_para_id("Guard Anchor")),
                style_id: "ZZGuardStyle".to_string(),
            },
        ],
        "odt.styles write (set_style + assign_style)",
    );
    let styles = part(&out, "styles.xml");
    assert!(styles.contains("ZZGuardStyle"), "{styles}");
    let content = part(&out, "content.xml");
    assert!(
        content.contains("text:style-name=\"ZZGuardStyle\""),
        "assign_style not visible in content.xml: {content}"
    );
}

fn probe_odt_tables_write() {
    let src = odt_fixture();
    let out = guard_write(
        "odt",
        &src,
        &[PatchOp::DocxSetTableCell {
            table: ElementId::from_str(&odt_table_id()),
            row: 0,
            col: 0,
            content: "ZZGuardCell".to_string(),
            runs: None,
        }],
        "odt.tables write (docx_set_table_cell)",
    );
    let content = part(&out, "content.xml");
    assert!(content.contains("ZZGuardCell"), "{content}");
    assert!(
        !content.contains("CellOne"),
        "old cell text survived: {content}"
    );
}

fn probe_odt_rich_text_write() {
    let src = odt_fixture();
    let out = guard_write(
        "odt",
        &src,
        &[PatchOp::SetRunProps {
            elem: ElementId::from_str(&odt_para_id("Guard Anchor")),
            props: RunProperties {
                bold: true,
                italic: false,
                font_name: Some("Inter".to_string()),
                font_size_pt: Some(11.0),
                ..Default::default()
            },
        }],
        "odt.rich_text write (set_run_props)",
    );
    let content = part(&out, "content.xml");
    assert!(content.contains("fo:font-weight=\"bold\""), "{content}");
    assert!(content.contains("fo:font-size=\"11pt\""), "{content}");
    assert!(content.contains("fo:font-name=\"Inter\""), "{content}");
}

fn probe_ods_sheets_write() {
    let src = ods_fixture();
    let out = guard_write(
        "ods",
        &src,
        &[PatchOp::AddSheet {
            sheet_name: "ZZGuardSheet".to_string(),
            position: None,
        }],
        "ods.sheets write (add_sheet)",
    );
    let pkg = parse_odf(&out).expect("output package parses");
    let rr = read_ods(&pkg).expect("read_ods ok");
    let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
    let names: Vec<&str> = ss.sheets.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"ZZGuardSheet"),
        "new sheet missing from IR: {names:?}"
    );
    assert_eq!(names.len(), 4, "sheet count: {names:?}");

    // rename_sheet: Calc -> CalcRenamed.
    let out2 = guard_write(
        "ods",
        &out,
        &[PatchOp::RenameSheet {
            sheet_name: "Calc".to_string(),
            new_name: "CalcRenamed".to_string(),
        }],
        "ods.sheets write (rename_sheet)",
    );
    let content2 = part(&out2, "content.xml");
    assert!(
        content2.contains("table:name=\"CalcRenamed\""),
        "{content2}"
    );
    assert!(
        !content2.contains("table:name=\"Calc\""),
        "old sheet name survived: {content2}"
    );

    // reorder_sheet: Grid -> position 0.
    let out3 = guard_write(
        "ods",
        &out2,
        &[PatchOp::ReorderSheet {
            sheet_name: "Grid".to_string(),
            position: 0,
        }],
        "ods.sheets write (reorder_sheet)",
    );
    let pkg3 = parse_odf(&out3).expect("output package parses");
    let rr3 = read_ods(&pkg3).expect("read_ods ok");
    let ss3: Spreadsheet = serde_json::from_slice(&rr3.ir).expect("spreadsheet");
    let names3: Vec<&str> = ss3.sheets.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names3,
        vec!["Grid", "Sheet1", "CalcRenamed", "ZZGuardSheet"],
        "reorder not visible in IR: {names3:?}"
    );

    // copy_sheet: Sheet1 -> Sheet1Copy (appended).
    let out4 = guard_write(
        "ods",
        &out3,
        &[PatchOp::CopySheet {
            sheet_name: "Sheet1".to_string(),
            new_name: "Sheet1Copy".to_string(),
        }],
        "ods.sheets write (copy_sheet)",
    );
    let pkg4 = parse_odf(&out4).expect("output package parses");
    let rr4 = read_ods(&pkg4).expect("read_ods ok");
    let ss4: Spreadsheet = serde_json::from_slice(&rr4.ir).expect("spreadsheet");
    let names4: Vec<&str> = ss4.sheets.iter().map(|s| s.name.as_str()).collect();
    assert!(names4.contains(&"Sheet1Copy"), "{names4:?}");
    assert_eq!(names4.len(), 5, "sheet count: {names4:?}");

    // delete_sheet: CalcRenamed gone (not the last sheet — legal).
    let out5 = guard_write(
        "ods",
        &out4,
        &[PatchOp::DeleteSheet {
            sheet_name: "CalcRenamed".to_string(),
        }],
        "ods.sheets write (delete_sheet)",
    );
    let pkg5 = parse_odf(&out5).expect("output package parses");
    let rr5 = read_ods(&pkg5).expect("read_ods ok");
    let ss5: Spreadsheet = serde_json::from_slice(&rr5.ir).expect("spreadsheet");
    let names5: Vec<&str> = ss5.sheets.iter().map(|s| s.name.as_str()).collect();
    assert!(
        !names5.contains(&"CalcRenamed"),
        "deleted sheet survived: {names5:?}"
    );
    assert_eq!(names5.len(), 4, "sheet count: {names5:?}");
}

fn probe_ods_cell_values_write() {
    let src = ods_fixture();
    let out = guard_write(
        "ods",
        &src,
        &[PatchOp::SetCellValue {
            cell: ElementId::from_str(&ods_cell_id(0, 0)),
            value: "ZZGuardValue".to_string(),
        }],
        "ods.cell_values write (set_cell_value)",
    );
    let content = part(&out, "content.xml");
    assert!(
        content.contains("office:string-value=\"ZZGuardValue\""),
        "{content}"
    );
    assert!(!content.contains("Hello"), "old value survived: {content}");
}

fn probe_ods_merges_write() {
    let src = ods_fixture();
    let out = guard_write(
        "ods",
        &src,
        &[PatchOp::MergeCells {
            sheet_name: "Grid".to_string(),
            range: "A1:B2".to_string(),
        }],
        "ods.merges write (merge_cells)",
    );
    let content = part(&out, "content.xml");
    assert!(
        content.contains("number-columns-spanned=\"2\""),
        "master spanned attrs missing: {content}"
    );
    assert!(
        content.contains("number-rows-spanned=\"2\""),
        "master spanned attrs missing: {content}"
    );
    assert!(
        content.contains("<table:covered-table-cell"),
        "covered placeholders missing: {content}"
    );
}

fn probe_ods_formulas_write() {
    let src = ods_fixture();
    let out = guard_write(
        "ods",
        &src,
        &[PatchOp::WriteFormula {
            cell_ref: "B2".to_string(),
            formula: "=1+1".to_string(),
        }],
        "ods.formulas write (write_formula)",
    );
    let content = part(&out, "content.xml");
    assert!(
        content.contains("table:formula=\"of:=1+1\""),
        "formula not written: {content}"
    );
}

fn probe_ods_cell_comments_write() {
    let src = ods_fixture();
    let out = guard_write(
        "ods",
        &src,
        &[PatchOp::SetCellComment {
            sheet_name: "Sheet1".to_string(),
            cell_ref: "A1".to_string(),
            text: "ZZGuardNote".to_string(),
            author: Some("ZZGuard".to_string()),
        }],
        "ods.cell_comments write (set_cell_comment)",
    );
    let content = part(&out, "content.xml");
    assert!(content.contains("ZZGuardNote"), "{content}");
    let pkg = parse_odf(&out).expect("output package parses");
    let nodes = comment_feature_nodes(&pkg);
    assert!(
        nodes
            .iter()
            .any(|n| n.alt_text.as_deref() == Some("ZZGuardNote")),
        "annotation feature node missing: {:?}",
        nodes.iter().map(|n| &n.tag).collect::<Vec<_>>()
    );
}

fn probe_odp_shape_ops_write() {
    let src = odp_fixture();
    let out = guard_write(
        "odp",
        &src,
        &[PatchOp::SetShapeProps {
            slide_id: odp_slide_id(0),
            shape_id: odp_shape_id("frame"),
            x_pt: Some(72.0),
            y_pt: Some(36.0),
            width_pt: Some(200.0),
            height_pt: Some(50.0),
            rotation: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "odp.shape_ops write (set_shape_props geometry)",
    );
    let content = part(&out, "content.xml");
    assert!(content.contains("svg:x=\"2.54cm\""), "{content}");
    assert!(content.contains("svg:width=\"7.056cm\""), "{content}");
}

fn probe_odp_text_write() {
    let src = odp_fixture();
    let out = guard_write(
        "odp",
        &src,
        &[PatchOp::SetSlideText {
            slide_id: odp_slide_id(0),
            shape_id: odp_shape_id("frame"),
            text: "ZZGuardSlideText".to_string(),
        }],
        "odp.text write (set_slide_text)",
    );
    let content = part(&out, "content.xml");
    assert!(content.contains("ZZGuardSlideText"), "{content}");
    assert!(
        !content.contains("Old Shape Text"),
        "old shape text survived: {content}"
    );
}

/// C2 core_properties write: the base fixtures carry NO meta.xml, so the
/// first op exercises the CREATE path (part + manifest wiring, spec
/// `<office:meta>` container); the second op exercises the MERGE path on
/// the created part (unrelated terms survive, the first write persists).
fn probe_core_properties_write(format: &str, src: Vec<u8>) {
    let label = format!("{format}.core_properties write");
    let created = guard_write(
        format,
        &src,
        &[set_core_props(Some("ZZGuardTitle"), None)],
        &format!("{label} (create meta.xml)"),
    );
    let meta = part(&created, "meta.xml");
    assert!(
        meta.contains("<dc:title>ZZGuardTitle</dc:title>"),
        "{label} create: {meta}"
    );
    assert!(
        meta.contains("<office:meta>"),
        "{label} create: spec container missing: {meta}"
    );
    let merged = guard_write(
        format,
        &created,
        &[set_core_props(None, Some("ZZGuardSubject"))],
        &format!("{label} (merge meta.xml)"),
    );
    let meta2 = part(&merged, "meta.xml");
    assert!(
        meta2.contains("<dc:subject>ZZGuardSubject</dc:subject>"),
        "{label} merge: {meta2}"
    );
    assert!(
        meta2.contains("<dc:title>ZZGuardTitle</dc:title>"),
        "{label} merge lost the first write: {meta2}"
    );
}

fn probe_odt_core_properties_write() {
    probe_core_properties_write("odt", odt_fixture());
}

fn probe_ods_core_properties_write() {
    probe_core_properties_write("ods", ods_fixture());
}

fn probe_odp_core_properties_write() {
    probe_core_properties_write("odp", odp_fixture());
}

// ---------------------------------------------------------------------------
// Read probes — one per claimed read direction
// ---------------------------------------------------------------------------

fn probe_odt_paragraphs_read() {
    let src = odt_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odt(&pkg).expect("read_odt ok");
    let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
    let texts: Vec<String> = doc
        .sections
        .iter()
        .flat_map(|s| s.items.iter())
        .filter_map(|item| match item {
            SectionItem::Paragraph(p) => Some(
                p.runs
                    .iter()
                    .map(|r| r.text.as_str())
                    .collect::<Vec<_>>()
                    .join(""),
            ),
            _ => None,
        })
        .collect();
    assert!(
        texts.iter().any(|t| t == "Guard Anchor"),
        "paragraph text missing: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == "Second Para"),
        "paragraph text missing: {texts:?}"
    );
}

fn probe_odt_styles_read() {
    let src = odt_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odt(&pkg).expect("read_odt ok");
    let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
    assert!(
        doc.styles.contains_key("GP Body"),
        "styles.xml not folded into Document.styles: {:?}",
        doc.styles.keys().collect::<Vec<_>>()
    );
    assert!(
        doc.resolved_styles.is_some(),
        "resolved_styles not folded (paragraph family present)"
    );
}

fn probe_odt_tables_read() {
    let src = odt_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odt(&pkg).expect("read_odt ok");
    let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
    let tables: Vec<&SectionItem> = doc
        .sections
        .iter()
        .flat_map(|s| s.items.iter())
        .filter(|item| matches!(item, SectionItem::Table(_)))
        .collect();
    assert_eq!(tables.len(), 1, "table missing: {tables:?}");
}

fn probe_odt_rich_text_read() {
    let src = odt_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odt(&pkg).expect("read_odt ok");
    let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
    let runs: Vec<&gp_core::ir::Run> = doc
        .sections
        .iter()
        .flat_map(|s| s.items.iter())
        .filter_map(|item| match item {
            SectionItem::Paragraph(p) => Some(p.runs.iter().collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    let spanned = runs
        .iter()
        .find(|r| r.text == "Spanned")
        .unwrap_or_else(|| panic!("span run missing"));
    assert_eq!(spanned.bold, Some(true), "{spanned:?}");
    assert_eq!(spanned.italic, Some(true), "{spanned:?}");
    assert_eq!(spanned.font_name.as_deref(), Some("Inter"), "{spanned:?}");
    assert!(spanned.font_size_pt.is_some(), "{spanned:?}");
}

fn probe_odt_comments_read() {
    let src = odt_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odt(&pkg).expect("read_odt ok");
    let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
    assert_eq!(
        doc.comments.len(),
        1,
        "office:annotation not surfaced as IR comment: {:?}",
        doc.comments
    );
    assert_eq!(doc.comments[0].author, "ZZGuard");
}

fn probe_ods_sheets_read() {
    let src = ods_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_ods(&pkg).expect("read_ods ok");
    let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
    let names: Vec<&str> = ss.sheets.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["Sheet1", "Calc", "Grid"], "{names:?}");
}

fn probe_ods_cell_values_read() {
    let src = ods_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_ods(&pkg).expect("read_ods ok");
    let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
    let cells: Vec<_> = ss.sheets[0]
        .rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .collect();
    assert_eq!(cells[0].value.as_deref(), Some("Hello"), "{cells:?}");
    assert_eq!(cells[1].value.as_deref(), Some("World"), "{cells:?}");
    assert_eq!(cells[2].value.as_deref(), Some("Row2"), "{cells:?}");
}

fn probe_ods_formulas_read() {
    let src = ods_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_ods(&pkg).expect("read_ods ok");
    let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
    let calc = ss
        .sheets
        .iter()
        .find(|s| s.name == "Calc")
        .expect("Calc sheet");
    let formula_cell = calc
        .rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .find(|c| c.formula.is_some())
        .expect("formula cell");
    assert_eq!(formula_cell.formula.as_deref(), Some("of:=1+1"));
    assert_eq!(formula_cell.cached_value.as_deref(), Some("2"));
}

fn probe_ods_cell_comments_read() {
    let src = ods_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let nodes = comment_feature_nodes(&pkg);
    assert!(
        nodes
            .iter()
            .any(|n| n.alt_text.as_deref() == Some("ods annotation")),
        "office:annotation feature node missing: {:?}",
        nodes.iter().map(|n| &n.tag).collect::<Vec<_>>()
    );
}

fn probe_odp_slides_read() {
    let src = odp_fixture();
    let pkg = parse_odf(&src).expect("package parses");
    let rr = read_odp(&pkg).expect("read_odp ok");
    let pres: Presentation = serde_json::from_slice(&rr.ir).expect("presentation");
    assert_eq!(pres.slides.len(), 2, "slides: {:?}", pres.slides);
    assert!(
        !pres.slides[0].elements.is_empty() && !pres.slides[1].elements.is_empty(),
        "slide shapes missing: {:?}",
        pres.slides
    );
}

/// C2 core_properties read: meta.xml (spec shape — terms nested in
/// `<office:meta>`) surfaces through the format reader's properties.
fn probe_core_properties_read(format: &str) {
    let src = match format {
        "odt" => odt_meta_fixture(),
        "ods" => ods_meta_fixture(),
        "odp" => odp_meta_fixture(),
        other => panic!("unknown ODF format `{other}`"),
    };
    let pkg = parse_odf(&src).expect("package parses");
    let props = match format {
        "odt" => {
            let rr = read_odt(&pkg).expect("read_odt ok");
            let doc: Document = serde_json::from_slice(&rr.ir).expect("document");
            doc.properties
        }
        "ods" => {
            let rr = read_ods(&pkg).expect("read_ods ok");
            let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
            ss.properties
        }
        _ => {
            let rr = read_odp(&pkg).expect("read_odp ok");
            let pres: Presentation = serde_json::from_slice(&rr.ir).expect("presentation");
            pres.core_props
        }
    };
    let props = props.unwrap_or_else(|| panic!("{format}.core_properties read: None"));
    assert_eq!(
        props.title.as_deref(),
        Some("Guard Meta Title"),
        "{props:?}"
    );
    assert_eq!(props.subject.as_deref(), Some("Guard Subject"), "{props:?}");
    // dc:creator wins over meta:initial-creator (collected separately).
    assert_eq!(props.creator.as_deref(), Some("ZZGuardAuthor"), "{props:?}");
    assert_eq!(
        props.keywords.as_deref(),
        Some("guard-keyword"),
        "{props:?}"
    );
    assert_eq!(
        props.created.as_deref(),
        Some("2026-01-01T00:00:00"),
        "{props:?}"
    );
    assert_eq!(
        props.modified.as_deref(),
        Some("2026-01-02T00:00:00"),
        "{props:?}"
    );
}

fn probe_odt_core_properties_read() {
    probe_core_properties_read("odt");
}

fn probe_ods_core_properties_read() {
    probe_core_properties_read("ods");
}

fn probe_odp_core_properties_read() {
    probe_core_properties_read("odp");
}

// ---------------------------------------------------------------------------
// Probe tables
// ---------------------------------------------------------------------------

fn write_probe(format: &str, feature: &str) -> Option<fn()> {
    match (format, feature) {
        ("odt", "paragraphs") => Some(probe_odt_paragraphs_write),
        ("odt", "styles") => Some(probe_odt_styles_write),
        ("odt", "tables") => Some(probe_odt_tables_write),
        ("odt", "rich_text") => Some(probe_odt_rich_text_write),
        ("ods", "sheets") => Some(probe_ods_sheets_write),
        ("ods", "cell_values") => Some(probe_ods_cell_values_write),
        ("ods", "merges") => Some(probe_ods_merges_write),
        ("ods", "formulas") => Some(probe_ods_formulas_write),
        ("ods", "cell_comments") => Some(probe_ods_cell_comments_write),
        ("odp", "shape_ops") => Some(probe_odp_shape_ops_write),
        ("odp", "text") => Some(probe_odp_text_write),
        ("odt", "core_properties") => Some(probe_odt_core_properties_write),
        ("ods", "core_properties") => Some(probe_ods_core_properties_write),
        ("odp", "core_properties") => Some(probe_odp_core_properties_write),
        _ => None,
    }
}

fn read_probe(format: &str, feature: &str) -> Option<fn()> {
    match (format, feature) {
        ("odt", "paragraphs") => Some(probe_odt_paragraphs_read),
        ("odt", "styles") => Some(probe_odt_styles_read),
        ("odt", "tables") => Some(probe_odt_tables_read),
        ("odt", "rich_text") => Some(probe_odt_rich_text_read),
        ("odt", "comments") => Some(probe_odt_comments_read),
        ("ods", "sheets") => Some(probe_ods_sheets_read),
        ("ods", "cell_values") => Some(probe_ods_cell_values_read),
        ("ods", "formulas") => Some(probe_ods_formulas_read),
        ("ods", "cell_comments") => Some(probe_ods_cell_comments_read),
        ("odp", "slides") => Some(probe_odp_slides_read),
        ("odt", "core_properties") => Some(probe_odt_core_properties_read),
        ("ods", "core_properties") => Some(probe_ods_core_properties_read),
        ("odp", "core_properties") => Some(probe_odp_core_properties_read),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Matrix-driven guards
// ---------------------------------------------------------------------------

/// Every odt/ods/odp row in the matrix must have probes for each direction it
/// claims (and no direction it does not claim — the tables above are the
/// contract).
#[test]
fn odf_probe_table_covers_every_claimed_direction() {
    for (format, features) in CAPABILITIES {
        if !ODF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            let has_write = write_probe(format, feature).is_some();
            let has_read = read_probe(format, feature).is_some();
            if state.claims_write() {
                assert!(
                    has_write,
                    "{format}.{feature}: advertised {state} but no write probe"
                );
            } else {
                assert!(
                    !has_write,
                    "{format}.{feature}: {state} but a write probe exists (matrix stale?)"
                );
            }
            if state.claims_read() {
                assert!(
                    has_read,
                    "{format}.{feature}: advertised {state} but no read probe"
                );
            } else {
                assert!(
                    !has_read,
                    "{format}.{feature}: {state} but a read probe exists (matrix stale?)"
                );
            }
        }
    }
}

#[test]
fn odf_advertised_write_has_route() {
    for (format, features) in CAPABILITIES {
        if !ODF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_write() {
                continue;
            }
            let probe = write_probe(format, feature)
                .unwrap_or_else(|| panic!("{format}.{feature}: {state} but no write probe"));
            probe();
        }
    }
}

#[test]
fn odf_advertised_read_is_surfaced() {
    for (format, features) in CAPABILITIES {
        if !ODF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_read() {
                continue;
            }
            let probe = read_probe(format, feature)
                .unwrap_or_else(|| panic!("{format}.{feature}: {state} but no read probe"));
            probe();
        }
    }
}

/// Downgrade protection: `None` rows must not grow routes silently, and
/// write-only rows must not grow read surfaces silently (the odf.merges read
/// side is a documented W6.5 gap — a passing read probe would mean the gap
/// closed and the matrix must move to ReadWrite).
#[test]
fn odf_none_and_write_only_rows_stay_honest() {
    for (format, features) in CAPABILITIES {
        if !ODF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            match state {
                FeatureState::None => {
                    assert!(
                        write_probe(format, feature).is_none()
                            && read_probe(format, feature).is_none(),
                        "{format}.{feature}: none row unexpectedly has a probe"
                    );
                }
                FeatureState::Write => {
                    assert!(
                        read_probe(format, feature).is_none(),
                        "{format}.{feature}: write-only row unexpectedly has a read probe \
                         (gap closed? move the row to ReadWrite and add the probe)"
                    );
                }
                FeatureState::Read | FeatureState::ReadWrite => {}
            }
        }
    }
}
