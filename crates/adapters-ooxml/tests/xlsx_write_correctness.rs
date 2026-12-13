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
                prompt: None,
                prompt_title: None,
                error: None,
                error_title: None,
                show_input_message: None,
                show_error_message: None,
                error_style: None,
            },
            PatchOp::SetDataValidation {
                cell_ref: "A1".into(),
                validation_type: "list".into(),
                formula1: Some("\"x,y,z\"".into()),
                formula2: None,
                operator: None,
                allow_blank: Some(true),
                prompt: None,
                prompt_title: None,
                error: None,
                error_title: None,
                show_input_message: None,
                show_error_message: None,
                error_style: None,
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

// ---------------------------------------------------------------------------
// W4: sheet-level / comment / formula structural ops
// ---------------------------------------------------------------------------

fn apply_xlsx_expect_err(data: &[u8], ops: Vec<PatchOp>, code: &str, context: &str) {
    let pkg = parse_package(data);
    match XlsxPatchWriter::new(&pkg, ops).write() {
        Err(diags) => assert!(
            diags.iter().any(|d| d.code == code),
            "{}: expected {} in {:?}, got {:?}",
            context,
            code,
            diags.iter().map(|d| &d.code).collect::<Vec<_>>(),
            diags
        ),
        Ok(_) => panic!("{}: expected Err({}) but write() succeeded", context, code),
    }
}

/// Two-sheet workbook (Data + Calc) where sheet2 owns a .rels file pointing
/// at an existing internal part (styles.xml) — exercises DeleteSheet's
/// owned-rels cleanup and CopySheet's internal-rels refusal.
fn sample_xlsx_two_sheets() -> Vec<u8> {
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let single = sample_xlsx();
    // Reuse the single-sheet fixture's parts, then extend workbook/rels/CT.
    for (uri, data) in zip_parts(&single) {
        parts.insert(uri, data);
    }
    let ct = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;
    parts.insert("[Content_Types].xml".to_string(), ct.to_vec());
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Calc" sheetId="2" r:id="rId3"/></sheets></workbook>"#;
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#;
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    let sheet2 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>7</v></c></row></sheetData></worksheet>"#;
    parts.insert("xl/worksheets/sheet2.xml".to_string(), sheet2.to_vec());
    let sheet2_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="../styles.xml"/></Relationships>"#;
    parts.insert(
        "xl/worksheets/_rels/sheet2.xml.rels".to_string(),
        sheet2_rels.to_vec(),
    );
    build_zip(&parts)
}

#[test]
fn add_sheet_appends_new_worksheet_with_part_rel_and_ct() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::AddSheet {
            sheet_name: "New".into(),
            position: None,
        }],
        "add_sheet",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(wb.contains(r#"name="New""#), "sheet entry missing: {}", wb);
    assert!(
        wb.contains(r#"sheetId="2""#),
        "sheetId not incremented: {}",
        wb
    );
    // New sheet must come after the existing one (append).
    let data_pos = wb.find(r#"name="Data""#).expect("Data sheet");
    let new_pos = wb.find(r#"name="New""#).expect("New sheet");
    assert!(new_pos > data_pos, "New sheet not appended after Data");
    // Worksheet part exists with minimal CT_Worksheet content.
    let sheet2 = part_text(&out, "xl/worksheets/sheet2.xml");
    assert!(
        sheet2.contains("<sheetData"),
        "sheetData missing: {}",
        sheet2
    );
    assert!(sheet2.contains("<worksheet"), "worksheet root missing");
    // Workbook rel targets the new part.
    let rels = part_text(&out, "xl/_rels/workbook.xml.rels");
    assert!(
        rels.contains(r#"Target="worksheets/sheet2.xml""#),
        "workbook rel missing: {}",
        rels
    );
    // Content-type override added.
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains(r#"PartName="/xl/worksheets/sheet2.xml""#),
        "CT override missing: {}",
        ct
    );
}

#[test]
fn add_sheet_at_position_zero_inserts_first() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::AddSheet {
            sheet_name: "First".into(),
            position: Some(0),
        }],
        "add_sheet_pos0",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    let first_pos = wb.find(r#"name="First""#).expect("First sheet");
    let data_pos = wb.find(r#"name="Data""#).expect("Data sheet");
    assert!(
        first_pos < data_pos,
        "First sheet not inserted before Data: {}",
        wb
    );
}

#[test]
fn add_sheet_position_out_of_range_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::AddSheet {
            sheet_name: "X".into(),
            position: Some(5),
        }],
        "OOX-E-050",
        "add_sheet_oob",
    );
}

#[test]
fn add_sheet_empty_name_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::AddSheet {
            sheet_name: "  ".into(),
            position: None,
        }],
        "OOX-E-050",
        "add_sheet_empty",
    );
}

#[test]
fn delete_sheet_drops_part_rels_and_ct_override() {
    let data = sample_xlsx_two_sheets();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::DeleteSheet {
            sheet_name: "Calc".into(),
        }],
        "delete_sheet",
    );
    let parts = zip_parts(&out);
    assert!(
        !parts.contains_key("xl/worksheets/sheet2.xml"),
        "worksheet part survived DeleteSheet"
    );
    assert!(
        !parts.contains_key("xl/worksheets/_rels/sheet2.xml.rels"),
        "owned .rels survived DeleteSheet"
    );
    assert!(
        parts.contains_key("xl/styles.xml"),
        "unrelated part was dropped"
    );
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(
        !wb.contains("Calc"),
        "sheet entry survived DeleteSheet: {}",
        wb
    );
    let rels = part_text(&out, "xl/_rels/workbook.xml.rels");
    assert!(
        !rels.contains("sheet2"),
        "workbook rel survived DeleteSheet: {}",
        rels
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        !ct.contains("/xl/worksheets/sheet2.xml"),
        "CT override survived DeleteSheet: {}",
        ct
    );
}

#[test]
fn delete_sheet_only_sheet_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::DeleteSheet {
            sheet_name: "Data".into(),
        }],
        "OOX-E-045",
        "delete_only_sheet",
    );
}

#[test]
fn delete_sheet_unknown_name_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::DeleteSheet {
            sheet_name: "Nope".into(),
        }],
        "OOX-E-027",
        "delete_unknown",
    );
}

#[test]
fn rename_sheet_rewrites_name_attribute_only() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::RenameSheet {
            sheet_name: "Data".into(),
            new_name: "Sheet1".into(),
        }],
        "rename_sheet",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(wb.contains(r#"name="Sheet1""#), "rename missing: {}", wb);
    assert!(!wb.contains(r#"name="Data""#), "old name survived: {}", wb);
    // The worksheet part itself is untouched.
    assert_eq!(
        part_text(&out, "xl/worksheets/sheet1.xml"),
        part_text(&data, "xl/worksheets/sheet1.xml"),
        "worksheet part mutated by RenameSheet"
    );
}

#[test]
fn rename_sheet_duplicate_name_refused() {
    let data = sample_xlsx_two_sheets();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::RenameSheet {
            sheet_name: "Data".into(),
            new_name: "Calc".into(),
        }],
        "OOX-E-046",
        "rename_duplicate",
    );
}

#[test]
fn reorder_sheet_moves_entry_to_front() {
    let data = sample_xlsx_two_sheets();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::ReorderSheet {
            sheet_name: "Calc".into(),
            position: 0,
        }],
        "reorder_sheet",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    let calc_pos = wb.find(r#"name="Calc""#).expect("Calc sheet");
    let data_pos = wb.find(r#"name="Data""#).expect("Data sheet");
    assert!(calc_pos < data_pos, "Calc not moved before Data: {}", wb);
}

#[test]
fn reorder_sheet_position_out_of_range_refused() {
    let data = sample_xlsx_two_sheets();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::ReorderSheet {
            sheet_name: "Data".into(),
            position: 9,
        }],
        "OOX-E-050",
        "reorder_oob",
    );
}

#[test]
fn copy_sheet_duplicates_worksheet_part_and_entry() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::CopySheet {
            sheet_name: "Data".into(),
            new_name: "Copy".into(),
        }],
        "copy_sheet",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(wb.contains(r#"name="Copy""#), "copy entry missing: {}", wb);
    let sheet2 = part_text(&out, "xl/worksheets/sheet2.xml");
    let sheet1 = part_text(&out, "xl/worksheets/sheet1.xml");
    assert_eq!(sheet1, sheet2, "copied worksheet content differs");
    let rels = part_text(&out, "xl/_rels/workbook.xml.rels");
    assert!(
        rels.contains(r#"Target="worksheets/sheet2.xml""#),
        "copy rel missing: {}",
        rels
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains(r#"PartName="/xl/worksheets/sheet2.xml""#),
        "copy CT override missing: {}",
        ct
    );
}

#[test]
fn copy_sheet_duplicate_name_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::CopySheet {
            sheet_name: "Data".into(),
            new_name: "Data".into(),
        }],
        "OOX-E-046",
        "copy_duplicate",
    );
}

#[test]
fn copy_sheet_refuses_internal_rels() {
    let data = sample_xlsx_two_sheets();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::CopySheet {
            sheet_name: "Calc".into(),
            new_name: "CalcCopy".into(),
        }],
        "OOX-E-047",
        "copy_internal_rels",
    );
}

#[test]
fn set_workbook_protection_element_at_schema_position() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetWorkbookProtection {
            password: Some("secret".into()),
            protect_structure: Some(true),
            protect_windows: Some(false),
        }],
        "wb_protection",
    );
    let wb = part_text(&out, "xl/workbook.xml");
    assert!(
        wb.contains("<workbookProtection"),
        "workbookProtection missing: {}",
        wb
    );
    assert!(wb.contains(r#"password="secret""#), "password missing");
    assert!(
        wb.contains(r#"lockStructure="1""#),
        "lockStructure missing: {}",
        wb
    );
    assert!(
        wb.contains(r#"lockWindows="0""#),
        "lockWindows missing: {}",
        wb
    );
    // CT_Workbook order: workbookProtection precedes sheets.
    let prot_pos = wb.find("<workbookProtection").expect("protection");
    let sheets_pos = wb.find("<sheets").expect("sheets");
    assert!(
        prot_pos < sheets_pos,
        "workbookProtection not before <sheets>: {}",
        wb
    );
}

#[test]
fn set_cell_comment_creates_comments_part_rel_and_ct() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetCellComment {
            sheet_name: "Data".into(),
            cell_ref: "B2".into(),
            text: "hello & welcome".into(),
            author: None,
        }],
        "cell_comment",
    );
    let comments = part_text(&out, "xl/comments1.xml");
    assert!(
        comments.contains(r#"<comment ref="B2" authorId="0""#) || comments.contains(r#"ref="B2""#),
        "comment entry missing: {}",
        comments
    );
    // W4: comments live in a <commentList> container — the shape openpyxl and
    // LibreOffice read (openpyxl's reader crashes on bare-<comment> parts).
    assert!(
        comments.contains("<commentList>") && comments.contains("</commentList>"),
        "commentList container missing: {}",
        comments
    );
    assert!(
        comments.contains("<author>stichos</author>"),
        "default author missing: {}",
        comments
    );
    assert!(
        comments.contains("hello &amp; welcome"),
        "comment text not escaped: {}",
        comments
    );
    // Worksheet gained a comments relationship.
    let sheet_rels = part_text(&out, "xl/worksheets/_rels/sheet1.xml.rels");
    assert!(
        sheet_rels.contains("relationships/comments"),
        "comments rel missing: {}",
        sheet_rels
    );
    assert!(
        sheet_rels.contains(r#"Target="../comments1.xml""#),
        "comments rel target wrong: {}",
        sheet_rels
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains(r#"PartName="/xl/comments1.xml""#),
        "comments CT override missing: {}",
        ct
    );
}

#[test]
fn set_cell_comment_batch_reuses_single_part_and_rel() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![
            PatchOp::SetCellComment {
                sheet_name: "Data".into(),
                cell_ref: "B2".into(),
                text: "first".into(),
                author: Some("Alice".into()),
            },
            PatchOp::SetCellComment {
                sheet_name: "Data".into(),
                cell_ref: "A1".into(),
                text: "second".into(),
                author: None,
            },
        ],
        "cell_comment_batch",
    );
    let comments = part_text(&out, "xl/comments1.xml");
    assert!(comments.contains("first"), "first comment missing");
    assert!(comments.contains("second"), "second comment missing");
    assert!(
        comments.contains("<author>Alice</author>"),
        "author not appended: {}",
        comments
    );
    let sheet_rels = part_text(&out, "xl/worksheets/_rels/sheet1.xml.rels");
    let hits = sheet_rels.matches("relationships/comments").count();
    assert_eq!(hits, 1, "comments rel duplicated: {}", sheet_rels);
}

#[test]
fn write_formula_replaces_cached_value_and_drops_t_attr() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::WriteFormula {
            cell_ref: "B2".into(),
            formula: "=SUM(A1:A1)".into(),
        }],
        "write_formula",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains("<f>SUM(A1:A1)</f>"),
        "formula child missing: {}",
        sheet
    );
    assert!(
        !sheet.contains("<v>42</v>"),
        "cached value survived WriteFormula: {}",
        sheet
    );
    assert!(
        sheet.contains(r#"<c r="B2"><f>"#),
        "formula cell shape wrong: {}",
        sheet
    );
}

#[test]
fn write_formula_creates_missing_row_and_cell_in_order() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::WriteFormula {
            cell_ref: "C3".into(),
            formula: "=1+1".into(),
        }],
        "write_formula_new_cell",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains(r#"<row r="3"><c r="C3"><f>1+1</f></c></row>"#),
        "row/cell not created in order: {}",
        sheet
    );
}

#[test]
fn write_formula_invalid_ref_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::WriteFormula {
            cell_ref: "A1:B2".into(),
            formula: "=1".into(),
        }],
        "OOX-E-049",
        "formula_range_ref",
    );
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::WriteFormula {
            cell_ref: "123".into(),
            formula: "=1".into(),
        }],
        "OOX-E-049",
        "formula_numeric_ref",
    );
}

#[test]
fn cf_formula_type_writes_formula_child() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "formula".into(),
            formula: Some("A1>5".into()),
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
        "cf_formula",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    // W4: the op-level cf_type "formula" is written as the OOXML ST_CfType
    // "expression" (Excel/openpyxl both use "expression").
    assert!(
        sheet.contains(r#"type="expression""#),
        "cf type missing: {}",
        sheet
    );
    assert!(
        sheet.contains("<formula>A1&gt;5</formula>"),
        "escaped formula child missing: {}",
        sheet
    );
}

#[test]
fn cf_top10_writes_rank_and_bottom_attributes() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "top10".into(),
            formula: None,
            priority: Some(2),
            rank: Some(3),
            bottom: Some(true),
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
        "cf_top10",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains(r#"type="top10""#), "top10 type missing");
    assert!(
        sheet.contains(r#"rank="3""#),
        "rank attr missing: {}",
        sheet
    );
    assert!(
        sheet.contains(r#"bottom="1""#),
        "bottom attr missing: {}",
        sheet
    );
    assert!(
        !sheet.contains("<formula>"),
        "top10 must not carry a formula child: {}",
        sheet
    );
}

#[test]
fn cf_contains_text_writes_operator_text_and_formula() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "A2:A10".into(),
            cf_type: "containsText".into(),
            formula: Some("NOT(ISERROR(SEARCH(\"x\",A2)))".into()),
            priority: Some(1),
            rank: None,
            bottom: None,
            operator: Some("containsText".into()),
            text: Some("x".into()),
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
        "cf_contains_text",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(
        sheet.contains(r#"operator="containsText""#),
        "operator attr missing: {}",
        sheet
    );
    assert!(
        sheet.contains(r#"text="x""#),
        "text attr missing: {}",
        sheet
    );
    assert!(
        sheet.contains("SEARCH(\"x\",A2)"),
        "formula child missing: {}",
        sheet
    );
}

#[test]
fn cf_data_bar_writes_cfvo_children_and_color() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "dataBar".into(),
            formula: None,
            priority: Some(1),
            rank: None,
            bottom: None,
            operator: None,
            text: None,
            color: Some("638EC6".into()),
            min_type: None,
            min_value: None,
            mid_type: None,
            mid_value: None,
            max_type: None,
            max_value: None,
            icon_set: None,
            reverse: None,
        }],
        "cf_data_bar",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains(r#"type="dataBar""#), "dataBar type missing");
    // W4: CT_DataBar nests its cfvo children and carries color as a
    // <color rgb="..."> child (the previous sibling-cfvo + color-attribute
    // shape was invalid OOXML that openpyxl discarded).
    let db = {
        let start = sheet.find("<dataBar>").expect("dataBar child missing") + "<dataBar>".len();
        let end = sheet[start..]
            .find("</dataBar>")
            .map(|i| start + i)
            .expect("dataBar close missing");
        &sheet[start..end]
    };
    assert!(
        db.contains(r#"<cfvo type="min""#),
        "min cfvo missing from dataBar: {}",
        db
    );
    assert!(
        db.contains(r#"<cfvo type="max""#),
        "max cfvo missing from dataBar: {}",
        db
    );
    assert!(
        db.contains(r#"<color rgb="638EC6""#),
        "dataBar color child missing: {}",
        db
    );
}

#[test]
fn cf_icon_set_writes_cfvo_per_icon_and_iconset_child() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2:B10".into(),
            cf_type: "iconSet".into(),
            formula: None,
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
            icon_set: Some("3Arrows".into()),
            reverse: Some(true),
        }],
        "cf_icon_set",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains(r#"type="iconSet""#), "iconSet type missing");
    let cfvo_count = sheet.matches("<cfvo ").count();
    assert_eq!(cfvo_count, 3, "expected 3 cfvo children: {}", sheet);
    // W4: CT_IconSet nests its cfvo children inside the <iconSet> element.
    let is = {
        let start = sheet
            .find(r#"<iconSet iconSet="3Arrows""#)
            .expect("iconSet child missing");
        let end = sheet[start..]
            .find("</iconSet>")
            .map(|i| start + i)
            .expect("iconSet close missing");
        &sheet[start..end]
    };
    assert!(
        is.contains("<cfvo "),
        "cfvo not nested inside iconSet: {}",
        is
    );
    assert!(
        is.contains(r#"reverse="1""#),
        "iconSet reverse attribute missing: {}",
        is
    );
}

#[test]
fn cf_unknown_type_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2".into(),
            cf_type: "slopes".into(),
            formula: None,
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
        "OOX-E-048",
        "cf_unknown_type",
    );
}

#[test]
fn cf_icon_set_without_name_refused() {
    let data = sample_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::SetConditionalFormat {
            sheet_name: "Data".into(),
            sqref: "B2".into(),
            cf_type: "iconSet".into(),
            formula: None,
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
        "OOX-E-050",
        "cf_icon_set_noname",
    );
}

#[test]
fn dv_matrix_writes_all_validation_types() {
    let data = sample_xlsx();
    let mk = |cell: &str, ty: &str| PatchOp::SetDataValidation {
        cell_ref: cell.into(),
        validation_type: ty.into(),
        formula1: None,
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
    };
    let out = apply_xlsx(
        &data,
        vec![
            mk("A1", "whole"),
            mk("A2", "decimal"),
            mk("A3", "list"),
            mk("A4", "date"),
            mk("A5", "time"),
            mk("A6", "textLength"),
            mk("A7", "custom"),
        ],
        "dv_matrix",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    for ty in [
        "whole",
        "decimal",
        "list",
        "date",
        "time",
        "textLength",
        "custom",
    ] {
        assert!(
            sheet.contains(&format!(r#"type="{}""#, ty)),
            "dv type {} missing: {}",
            ty,
            sheet
        );
    }
    assert!(
        sheet.contains("<dataValidations"),
        "dataValidations container missing: {}",
        sheet
    );
}

#[test]
fn dv_writes_prompt_and_error_attributes() {
    let data = sample_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SetDataValidation {
            cell_ref: "B2".into(),
            validation_type: "whole".into(),
            formula1: Some("1".into()),
            formula2: Some("10".into()),
            operator: Some("between".into()),
            allow_blank: Some(true),
            prompt: Some("Enter 1-10".into()),
            prompt_title: Some("Range".into()),
            error: Some("Out of range".into()),
            error_title: Some("Bad value".into()),
            show_input_message: Some(true),
            show_error_message: Some(true),
            error_style: Some("stop".into()),
        }],
        "dv_prompts",
    );
    let sheet = part_text(&out, "xl/worksheets/sheet1.xml");
    for frag in [
        r#"prompt="Enter 1-10""#,
        r#"promptTitle="Range""#,
        r#"error="Out of range""#,
        r#"errorTitle="Bad value""#,
        r#"showInputMessage="1""#,
        r#"showErrorMessage="1""#,
        r#"errorStyle="stop""#,
        r#"allowBlank="1""#,
    ] {
        assert!(sheet.contains(frag), "{} missing: {}", frag, sheet);
    }
    assert!(
        sheet.contains("<formula1>1</formula1>"),
        "formula1 child missing: {}",
        sheet
    );
    assert!(
        sheet.contains("<formula2>10</formula2>"),
        "formula2 child missing: {}",
        sheet
    );
}
