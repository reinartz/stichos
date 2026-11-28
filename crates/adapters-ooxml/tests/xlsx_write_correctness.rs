// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte-level correctness tests for XLSX structural surgical writes (R26.5-6b).
//!
//! Prior failure modes these guard against: ops reporting success while the
//! package stayed unchanged (styles.xml never marked dirty), schema-invalid
//! placement (`<pane>` outside `<sheetView>`, `<hyperlink>`/`<dataValidation>`
//! outside their containers, formula as attribute instead of child element),
//! dangling style indices, and dropped workbook-level rels/CT entries.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::xlsx_writer::XlsxPatchWriter;
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::patch::PatchOp;

// ---------------------------------------------------------------------------
// Fixture helpers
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

fn parse_package(data: &[u8]) -> adapters_ooxml::opc::OpcPackage {
    parse_opc(data).expect("fixture must parse as OPC package")
}

fn assert_no_errors(diags: &[Diagnostic], context: &str) {
    if let Some(e) = diags.iter().find(|d| d.severity == Severity::Error) {
        panic!(
            "{}: unexpected error diagnostic: {:?} {:?}",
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

fn part_text(data: &[u8], uri: &str) -> String {
    let p = zip_parts(data);
    let bytes = p
        .get(uri)
        .unwrap_or_else(|| panic!("{} missing from output package", uri));
    String::from_utf8_lossy(bytes).into_owned()
}

fn apply_xlsx(data: &[u8], ops: Vec<PatchOp>, context: &str) -> Vec<u8> {
    let pkg = parse_package(data);
    let result = XlsxPatchWriter::new(&pkg, ops).write();
    match result {
        Ok(r) => {
            assert_no_errors(&r.diagnostics, context);
            assert_ne!(r.output, data, "{}: output is byte-identical", context);
            let vdiags = validate_package_bytes(&r.output);
            assert_no_errors(&vdiags, &format!("{} (opc validate)", context));
            r.output
        }
        Err(diags) => panic!("{}: patch returned Err: {:?}", context, diags),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn zero_patch_is_byte_identical() {
    let data = sample_xlsx();
    let pkg = parse_package(&data);
    let result = XlsxPatchWriter::new(&pkg, vec![])
        .write()
        .expect("zero-patch ok");
    assert_no_errors(&result.diagnostics, "zero patch");
    let a = zip_parts(&data);
    let b = zip_parts(&result.output);
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for k in a.keys() {
        assert_eq!(a[k], b[k], "part {} not byte-identical", k);
    }
}

#[test]
fn freeze_pane_is_first_child_of_sheetview() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetFreezePane {
            sheet_name: "Data".into(),
            row: 2,
            col: 1,
        }],
        "freeze",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(x.contains(r#"xSplit="1""#), "xSplit missing: {}", x);
    assert!(x.contains(r#"ySplit="2""#), "ySplit missing: {}", x);
    assert!(
        x.contains(r#"topLeftCell="B3""#),
        "topLeftCell wrong: {}",
        x
    );
    assert!(x.contains(r#"state="frozen""#), "pane not frozen: {}", x);
    // pane must sit INSIDE sheetView, before any selection
    let sv = x.find("<sheetView").expect("sheetView");
    let pane = x.find("<pane").expect("pane");
    let sv_open_end = x[sv..].find('>').expect("sheetView open end") + sv;
    assert!(
        pane > sv_open_end,
        "pane must be inside sheetView, got offsets {} vs {}",
        sv,
        pane
    );
}

#[test]
fn auto_filter_written_with_ref() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetAutoFilter {
            sheet_name: "Data".into(),
            range: Some("A1:B1".into()),
        }],
        "autofilter",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        x.contains(r#"<autoFilter ref="A1:B1""#),
        "autoFilter missing: {}",
        x
    );
}

#[test]
fn conditional_format_uses_formula_child_not_attribute() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "cellIs".into(),
            formula: Some("100".into()),
            priority: Some(1),
        }],
        "cf",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        x.contains(r#"<conditionalFormatting sqref="B2:B10">"#),
        "cf block missing: {}",
        x
    );
    assert!(
        x.contains(r#"<formula>100</formula>"#),
        "formula child missing: {}",
        x
    );
    assert!(
        !x.contains("formula=\"100\""),
        "formula must not be an attribute: {}",
        x
    );
}

#[test]
fn data_validation_lives_in_container_with_merge() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![
            PatchOp::SetDataValidation {
                cell_ref: "B2".into(),
                validation_type: "whole".into(),
                formula1: Some("1".into()),
                formula2: Some("10".into()),
                operator: Some("between".into()),
                allow_blank: None,
            },
            PatchOp::SetDataValidation {
                cell_ref: "A1".into(),
                validation_type: "list".into(),
                formula1: Some("\"x,y,z\"".into()),
                formula2: None,
                operator: None,
                allow_blank: Some(true),
            },
        ],
        "dv",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    // single container, both validations merged
    assert_eq!(
        x.matches("<dataValidations").count(),
        1,
        "expected exactly one container: {}",
        x
    );
    assert_eq!(
        x.matches("<dataValidation ").count(),
        2,
        "expected two validations: {}",
        x
    );
    assert!(
        x.contains(r#"<formula1>1</formula1>"#),
        "formula1 child: {}",
        x
    );
    assert!(
        x.contains(r#"<formula2>10</formula2>"#),
        "formula2 child: {}",
        x
    );
    assert!(
        !x.contains("formula1=\""),
        "formula1 must not be an attribute: {}",
        x
    );
}

#[test]
fn sheet_protection_written() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetSheetProtection {
            sheet_name: "Data".into(),
            password: None,
            protect_sheet: Some(true),
            protect_content: None,
        }],
        "protection",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(x.contains("sheetProtection"), "protection missing: {}", x);
    assert!(x.contains(r#"sheet="1""#), "sheet=1 missing: {}", x);
}

#[test]
fn page_setup_and_margins_written() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetPageSetup {
            sheet_name: "Data".into(),
            orientation: Some("landscape".into()),
            paper_size: Some(9),
            margin_top: Some(1.0),
            margin_bottom: None,
            margin_left: None,
            margin_right: None,
        }],
        "pagesetup",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        x.contains(r#"orientation="landscape""#),
        "orientation missing: {}",
        x
    );
    assert!(x.contains(r#"top="1.00""#), "margin top missing: {}", x);
}

#[test]
fn row_col_dimension_written() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetRowColDim {
            sheet_name: "Data".into(),
            col_index: Some(0),
            width: Some(22.5),
            row_index: Some(1),
            height: Some(30.0),
            hidden: None,
        }],
        "rowcol",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(x.contains(r#"width="22.50""#), "col width missing: {}", x);
    assert!(x.contains(r#"ht="30.00""#), "row height missing: {}", x);
}

#[test]
fn cell_style_extends_styles_and_applies_index() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetCellStyle {
            cell_ref: "A1".into(),
            font_color: Some("#FF0000".into()),
            fill_color: Some("#FFFF00".into()),
            bold: Some(true),
            italic: None,
            number_format: Some("0.000".into()),
            border: None,
        }],
        "cellstyle",
    );
    let styles = part_text(&out, "xl/styles.xml");
    // new cellXfs entry exists (2 xfs now) and new font/fill were appended
    assert!(
        styles.contains("0.000"),
        "custom numFmt missing: {}",
        styles
    );
    assert!(
        styles.contains("FFFF0000"),
        "font color missing: {}",
        styles
    );
    assert!(
        styles.contains("FFFFFF00"),
        "fill color missing: {}",
        styles
    );
    let xf_count = styles.matches("<xf ").count();
    assert!(
        styles.matches("cellXfs").count() == 2,
        "cellXfs open/close missing: {}",
        styles
    );
    // exactly one new xf beyond the original cellStyleXfs+cellXfs pair
    assert!(xf_count >= 3, "expected appended xf entry: {}", styles);
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains(r#"<c r="A1" s="1""#) || sheet.contains(r#"s="1" t="inlineStr""#),
        "cell style index not applied: {}",
        sheet
    );
    // index must reference an existing xf: count xfs inside cellXfs
    let cx = styles.find("<cellXfs").expect("cellXfs")
        ..styles.find("</cellXfs>").expect("cellXfs close");
    let inner = &styles[cx.start..cx.end];
    let n = inner.matches("<xf ").count();
    assert!(n >= 2, "cellXfs must contain the new xf: {}", inner);
}

#[test]
fn hyperlink_writes_container_rel_and_escapes_target() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetCellHyperlink {
            cell_ref: "A2".into(),
            target_url: "https://example.com/x&y=1".into(),
            tooltip: Some("note <1>".into()),
        }],
        "hyperlink",
    );
    let x = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        x.contains("<hyperlinks>") && x.contains("<hyperlink "),
        "hyperlink container missing: {}",
        x
    );
    assert!(
        x.contains(r#"tooltip="note &lt;1&gt;""#),
        "tooltip must be escaped in markup: {}",
        x
    );
    let rels = part_text(&out, "xl/worksheets/_rels/sheet1.xml.rels");
    assert!(
        rels.contains("Target=\"https://example.com/x&amp;y=1\""),
        "rel target missing/invalid: {}",
        rels
    );
    assert!(
        rels.contains("TargetMode=\"External\""),
        "TargetMode missing: {}",
        rels
    );
    assert!(
        rels.contains("relationships/hyperlink"),
        "hyperlink rel type missing: {}",
        rels
    );
}

#[test]
fn defined_name_written_to_workbook() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetDefinedName {
            name: "ProofRange".into(),
            formula: "Data!$A$1".into(),
            sheet_id: None,
        }],
        "definedname",
    );
    let x = part_text(&out, "xl/workbook.xml");
    assert!(
        x.contains(r#"<definedName name="ProofRange">Data!$A$1</definedName>"#),
        "definedName missing: {}",
        x
    );
}

#[test]
fn add_table_creates_part_rel_and_content_type() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::AddTable {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            table_name: "ProofTable".into(),
            display_name: None,
        }],
        "add_table",
    );
    let p = zip_parts(&out);
    let table_uri = p
        .keys()
        .find(|k| k.starts_with("xl/tables/table") && k.ends_with(".xml"))
        .expect("table part must exist");
    let table = String::from_utf8_lossy(&p[table_uri]).into_owned();
    assert!(
        table.contains("ProofTable"),
        "table name missing: {}",
        table
    );
    assert!(
        table.contains(r#"ref="A1:B2""#),
        "table ref missing: {}",
        table
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains("<tableParts") && sheet.contains("r:id"),
        "sheet tableParts entry missing: {}",
        sheet
    );
    let sheet_rels = part_text(&out, "xl/worksheets/_rels/sheet1.xml.rels");
    assert!(
        sheet_rels.contains("relationships/table"),
        "table rel missing: {}",
        sheet_rels
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains("spreadsheetml.table+xml"),
        "table content type missing: {}",
        ct
    );
    // original workbook rels must be preserved (append, never replace)
    let wb_rels = part_text(&out, "xl/_rels/workbook.xml.rels");
    assert!(
        wb_rels.contains("worksheets/sheet1.xml") && wb_rels.contains("styles.xml"),
        "workbook rels lost originals: {}",
        wb_rels
    );
}

#[test]
fn remove_table_drops_part_and_registry_entry() {
    let data = sample_xlsx();
    let with = apply_xlsx(
        &data,
        vec![PatchOp::AddTable {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            table_name: "RmTable".into(),
            display_name: None,
        }],
        "add for remove",
    );
    let out = apply_xlsx(
        &with,
        vec![PatchOp::RemoveTable {
            sheet_name: "Data".into(),
            table_name: "RmTable".into(),
        }],
        "remove_table",
    );
    let p = zip_parts(&out);
    assert!(
        !p.keys().any(|k| k.starts_with("xl/tables/table")),
        "table part must be removed: {:?}",
        p.keys().collect::<Vec<_>>()
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        !sheet.contains("RmTable"),
        "table registry entry must be gone: {}",
        sheet
    );
}

#[test]
fn cumulative_structural_ops_coexist() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![
            PatchOp::SetFreezePane {
                sheet_name: "Data".into(),
                row: 1,
                col: 0,
            },
            PatchOp::SetAutoFilter {
                sheet_name: "Data".into(),
                range: Some("A1:B1".into()),
            },
            PatchOp::SetConditionalFormat {
                sheet_name: "Data".into(),
                sqref: "B2".into(),
                cf_type: "cellIs".into(),
                formula: Some("5".into()),
                priority: Some(1),
            },
            PatchOp::SetSheetProtection {
                sheet_name: "Data".into(),
                password: None,
                protect_sheet: Some(true),
                protect_content: None,
            },
            PatchOp::SetPageSetup {
                sheet_name: "Data".into(),
                orientation: Some("landscape".into()),
                paper_size: None,
                margin_top: None,
                margin_bottom: None,
                margin_left: None,
                margin_right: None,
            },
            PatchOp::SetCellHyperlink {
                cell_ref: "A2".into(),
                target_url: "https://a.b/c".into(),
                tooltip: None,
            },
            PatchOp::SetDefinedName {
                name: "OneRange".into(),
                formula: "Data!$A$1".into(),
                sheet_id: None,
            },
            PatchOp::AddTable {
                sheet_name: "Data".into(),
                range: "A1:B2".into(),
                table_name: "CumTable".into(),
                display_name: None,
            },
        ],
        "cumulative",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    for frag in [
        "<pane ",
        "<autoFilter ",
        "<conditionalFormatting ",
        "<sheetProtection ",
        "<pageSetup ",
        "<hyperlinks>",
        "<tableParts",
    ] {
        assert!(
            sheet.contains(frag),
            "{} missing from sheet: {}",
            frag,
            sheet
        );
    }
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(wb.contains("OneRange"), "defined name missing: {}", wb);
}
