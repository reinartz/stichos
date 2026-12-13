// SPDX-License-Identifier: MIT OR Apache-2.0
//! W4 part 2 — XLSX edit parity: merge/unmerge, row/col insert/delete and
//! SortRange structural ops.
//!
//! Exercises the schema-ordered DOM edits against a rich fixture (values,
//! anchored / unqualified / cross-sheet / range formulas, two merges, a
//! conditional-format sqref, a data-validation sqref, an external hyperlink,
//! a sheet autoFilter, a `<col>` entry, a dimension and one ListObject table)
//! and checks the byte-level output plus the honest-refusal error codes
//! (OOX-E-051..056).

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

/// Rich two-sheet workbook. Sheet "Data" carries values, four formula flavors
/// (unqualified range, `$`-anchored, current-sheet-qualified, cross-sheet),
/// two merges, a CF sqref, a DV sqref, an external hyperlink, a sheet
/// autoFilter, a `<col>` entry and a ListObject table (A1:D4). Sheet "Calc"
/// is the cross-sheet formula target.
fn rich_xlsx() -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/><Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/></Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Calc" sheetId="2" r:id="rId3"/></sheets></workbook>"#;

    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs></styleSheet>"#;

    // Child order follows CT_Worksheet: dimension, sheetViews, sheetFormatPr,
    // cols, sheetData, autoFilter, mergeCells, conditionalFormatting,
    // dataValidations, hyperlinks, pageMargins, tableParts.
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><dimension ref="A1:D10"/><sheetViews><sheetView workbookViewId="0"/></sheetViews><sheetFormatPr defaultRowHeight="15"/><cols><col min="1" max="2" width="12"/></cols><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1"><v>10</v></c><c r="C1"><v>20</v></c><c r="D1"><f>SUM(B1:C1)</f><v>30</v></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Alpha</t></is></c><c r="B2"><v>5</v></c><c r="C2"><v>15</v></c><c r="D2"><f>SUM($B$2:C2)</f><v>20</v></c></row><row r="3"><c r="A3" t="inlineStr"><is><t>Beta</t></is></c><c r="B3"><v>7</v></c><c r="C3"><v>3</v></c><c r="D3"><f>Data!B3*2</f><v>14</v></c></row><row r="4"><c r="A4" t="inlineStr"><is><t>Gamma</t></is></c><c r="B4"><v>1</v></c><c r="C4"><v>9</v></c><c r="D4"><f>Calc!A1+1</f><v>8</v></c></row></sheetData><autoFilter ref="A1:D4"/><mergeCells count="2"><mergeCell ref="F1:G1"/><mergeCell ref="F6:G7"/></mergeCells><conditionalFormatting sqref="B2:B4"><cfRule type="cellIs" operator="greaterThan" priority="1"><formula>5</formula></cfRule></conditionalFormatting><dataValidations count="1"><dataValidation type="whole" operator="greaterThan" sqref="B2:B4"><formula1>0</formula1></dataValidation></dataValidations><hyperlinks><hyperlink ref="A3" r:id="rId2"/></hyperlinks><pageMargins left="0.7" right="0.7" top="0.75" bottom="0.75" header="0.3" footer="0.3"/><tableParts count="1"><tablePart r:id="rId3"/></tableParts></worksheet>"#;

    let sheet2 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:A1"/><sheetData><row r="1"><c r="A1"><v>7</v></c></row></sheetData></worksheet>"#;

    let sheet1_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="http://example.com" TargetMode="External"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/table" Target="../tables/table1.xml"/></Relationships>"#;

    let table1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" id="1" name="Table1" displayName="Table1" ref="A1:D4" totalsRowShown="0"><autoFilter ref="A1:D4"/><tableColumns count="4"><tableColumn id="1" name="Name"/><tableColumn id="2" name="Col2"/><tableColumn id="3" name="Col3"/><tableColumn id="4" name="Col4"/></tableColumns><tableStyleInfo name="TableStyleMedium2" showFirstColumn="0" showLastColumn="0" showRowStripes="1" showColumnStripes="0"/></table>"#;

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
    parts.insert("xl/worksheets/sheet2.xml".to_string(), sheet2.to_vec());
    parts.insert(
        "xl/worksheets/_rels/sheet1.xml.rels".to_string(),
        sheet1_rels.to_vec(),
    );
    parts.insert("xl/tables/table1.xml".to_string(), table1.to_vec());
    build_zip(&parts)
}

fn parse_package(data: &[u8]) -> adapters_ooxml::opc::OpcPackage {
    parse_opc(data).expect("fixture must parse as OPC package")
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

fn assert_no_errors(diags: &[Diagnostic], context: &str) {
    if let Some(e) = diags.iter().find(|d| d.severity == Severity::Error) {
        panic!(
            "{}: unexpected error diagnostic: {:?} {:?}",
            context, e.code, e.message
        );
    }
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

/// Extract a cell's serialized `<c ...>...</c>` element from a worksheet part
/// by its `r` attribute (deterministic re-serialization makes this stable).
fn cell_element(sheet_xml: &str, cell_ref: &str) -> String {
    let needle = format!(r#"r="{}""#, cell_ref);
    let start = sheet_xml
        .find(&needle)
        .unwrap_or_else(|| panic!("cell {} missing from:\n{}", cell_ref, sheet_xml));
    // Back up to the enclosing `<c `.
    let c_start = sheet_xml[..start].rfind("<c ").expect("enclosing <c");
    let rest = &sheet_xml[c_start..];
    let end = rest
        .find("</c>")
        .map(|i| c_start + i + 4)
        .unwrap_or_else(|| {
            // self-closing <c .../>
            rest.find("/>").map(|i| c_start + i + 2).expect("cell end")
        });
    sheet_xml[c_start..end].to_string()
}

/// First `<t>` (inlineStr) or `<v>` text inside a cell element.
fn cell_text_of(cell_el: &str) -> String {
    for tag in ["<t>", "<v>"] {
        if let Some(i) = cell_el.find(tag) {
            let rest = &cell_el[i + tag.len()..];
            let close = if tag == "<t>" { "</t>" } else { "</v>" };
            if let Some(j) = rest.find(close) {
                return rest[..j].to_string();
            }
        }
    }
    String::new()
}

fn sheet1_of(data: &[u8]) -> String {
    part_text(data, "xl/worksheets/sheet1.xml")
}

// ---------------------------------------------------------------------------
// MergeCells
// ---------------------------------------------------------------------------

#[test]
fn merge_cells_appends_and_updates_count() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::MergeCells {
            sheet_name: "Data".into(),
            range: "F8:G9".into(),
        }],
        "merge_append",
    );
    let s = sheet1_of(&out);
    assert!(s.contains(r#"ref="F8:G9""#), "mergeCell missing:\n{}", s);
    assert!(s.contains(r#"count="3""#), "count not updated:\n{}", s);
    // Schema order: mergeCells stays after sheetData / autoFilter.
    let sd = s.find("<sheetData>").expect("sheetData");
    let mc = s.find("<mergeCells").expect("mergeCells");
    assert!(mc > sd, "mergeCells not after sheetData");
}

#[test]
fn merge_cells_creates_container_when_absent() {
    let data = rich_xlsx();
    // Remove the existing merges first, then merge into a fresh container.
    let out = apply_xlsx(
        &data,
        vec![
            PatchOp::UnmergeCells {
                sheet_name: "Data".into(),
                range: "F1:G7".into(),
            },
            PatchOp::MergeCells {
                sheet_name: "Data".into(),
                range: "A6:B7".into(),
            },
        ],
        "merge_create",
    );
    let s = sheet1_of(&out);
    assert!(
        s.contains("<mergeCells"),
        "mergeCells container missing:\n{}",
        s
    );
    assert!(s.contains(r#"ref="A6:B7""#), "new merge missing:\n{}", s);
    assert!(s.contains(r#"count="1""#), "count should be 1:\n{}", s);
}

#[test]
fn merge_cells_single_cell_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::MergeCells {
            sheet_name: "Data".into(),
            range: "A1".into(),
        }],
        "OOX-E-051",
        "merge_single",
    );
}

#[test]
fn merge_cells_overlap_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::MergeCells {
            sheet_name: "Data".into(),
            range: "F1:G2".into(), // overlaps existing F1:G1
        }],
        "OOX-E-052",
        "merge_overlap",
    );
}

// ---------------------------------------------------------------------------
// UnmergeCells
// ---------------------------------------------------------------------------

#[test]
fn unmerge_cells_removes_intersecting() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::UnmergeCells {
            sheet_name: "Data".into(),
            range: "F1:H2".into(), // intersects F1:G1 only
        }],
        "unmerge_one",
    );
    let s = sheet1_of(&out);
    assert!(
        !s.contains(r#"ref="F1:G1""#),
        "F1:G1 should be removed:\n{}",
        s
    );
    assert!(s.contains(r#"ref="F6:G7""#), "F6:G7 should remain:\n{}", s);
    assert!(s.contains(r#"count="1""#), "count should drop to 1:\n{}", s);
}

#[test]
fn unmerge_cells_drops_empty_container() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::UnmergeCells {
            sheet_name: "Data".into(),
            range: "F1:G7".into(), // intersects both merges
        }],
        "unmerge_all",
    );
    let s = sheet1_of(&out);
    assert!(
        !s.contains("<mergeCells"),
        "empty mergeCells container should be dropped:\n{}",
        s
    );
}

#[test]
fn unmerge_cells_no_intersection_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::UnmergeCells {
            sheet_name: "Data".into(),
            range: "Z1:Z2".into(),
        }],
        "OOX-E-053",
        "unmerge_none",
    );
}

// ---------------------------------------------------------------------------
// InsertRows
// ---------------------------------------------------------------------------

#[test]
fn insert_rows_shifts_rows_and_cells() {
    let data = rich_xlsx();
    // Insert 1 empty row at row 2: old row 2 (Alpha) -> row 3, etc.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 2,
            count: 1,
        }],
        "insert_rows",
    );
    let s = sheet1_of(&out);
    // The inserted row 2 is empty; row 3 now carries Alpha.
    let a3 = cell_element(&s, "A3");
    assert_eq!(
        cell_text_of(&a3),
        "Alpha",
        "Alpha should move to row 3:\n{}",
        s
    );
    // New empty row 2 exists.
    assert!(s.contains(r#"<row r="2""#), "empty row 2 missing:\n{}", s);
    // Rows stay ascending and the old row 4 (Gamma) moved to row 5.
    let a5 = cell_element(&s, "A5");
    assert_eq!(
        cell_text_of(&a5),
        "Gamma",
        "Gamma should move to row 5:\n{}",
        s
    );
}

#[test]
fn insert_rows_shifts_formula_refs() {
    let data = rich_xlsx();
    // Insert 1 row at row 1: everything shifts down by 1.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 1,
            count: 1,
        }],
        "insert_rows_formula",
    );
    let s = sheet1_of(&out);
    // D1 (SUM(B1:C1)) moved to D2; its range shifted to B2:C2.
    let d2 = cell_element(&s, "D2");
    assert!(
        d2.contains("SUM(B2:C2)"),
        "unqualified range should shift to B2:C2:\n{}",
        d2
    );
    // D2 (SUM($B$2:C2)) moved to D3; $B$2 anchored stays, C2 -> C3.
    let d3 = cell_element(&s, "D3");
    assert!(
        d3.contains("SUM($B$2:C3)"),
        "anchored $B$2 kept, C2 -> C3:\n{}",
        d3
    );
    // D3 (Data!B3*2) moved to D4; current-sheet-qualified ref shifts.
    let d4 = cell_element(&s, "D4");
    assert!(
        d4.contains("Data!B4*2"),
        "Data!B3 should shift to B4:\n{}",
        d4
    );
    // D4 (Calc!A1+1) moved to D5; cross-sheet ref must NOT shift.
    let d5 = cell_element(&s, "D5");
    assert!(
        d5.contains("Calc!A1+1"),
        "cross-sheet Calc!A1 must not shift:\n{}",
        d5
    );
}

#[test]
fn insert_rows_updates_dimension() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 3,
            count: 2,
        }],
        "insert_rows_dim",
    );
    let s = sheet1_of(&out);
    // dimension A1:D10 -> endpoint row 10 >= 3 -> 12.
    assert!(
        s.contains(r#"ref="A1:D12""#),
        "dimension should expand to A1:D12:\n{}",
        s
    );
}

#[test]
fn insert_rows_expands_spanning_merge() {
    let data = rich_xlsx();
    // Insert 1 row at row 7: F6:G7 straddles the point -> far edge expands to
    // F6:G8; F1:G1 (entirely above) is unchanged.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 7,
            count: 1,
        }],
        "insert_rows_merge",
    );
    let s = sheet1_of(&out);
    assert!(
        s.contains(r#"ref="F6:G8""#),
        "spanning merge should expand to F6:G8:\n{}",
        s
    );
    assert!(
        s.contains(r#"ref="F1:G1""#),
        "merge above the point should be unchanged:\n{}",
        s
    );
}

#[test]
fn insert_rows_updates_table_ref() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 5,
            count: 2,
        }],
        "insert_rows_table",
    );
    // Table A1:D4 is entirely above the insert point -> unchanged ref, but the
    // op must still succeed and keep the package valid.
    let t = part_text(&out, "xl/tables/table1.xml");
    assert!(t.contains(r#"ref="A1:D4""#), "table ref unchanged:\n{}", t);
    // Now insert INSIDE the table span: A1:D4 -> A1:D6.
    let out2 = apply_xlsx(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 2,
            count: 2,
        }],
        "insert_rows_table2",
    );
    let t2 = part_text(&out2, "xl/tables/table1.xml");
    assert!(
        t2.contains(r#"ref="A1:D6""#),
        "table ref should expand to A1:D6:\n{}",
        t2
    );
}

#[test]
fn insert_rows_at_zero_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 0,
            count: 1,
        }],
        "OOX-E-054",
        "insert_rows_at0",
    );
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Data".into(),
            at: 1,
            count: 0,
        }],
        "OOX-E-054",
        "insert_rows_count0",
    );
}

// ---------------------------------------------------------------------------
// DeleteRows
// ---------------------------------------------------------------------------

#[test]
fn delete_rows_removes_and_shifts_up() {
    let data = rich_xlsx();
    // Delete row 2 (Alpha): row 3 (Beta) -> row 2, row 4 (Gamma) -> row 3.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::DeleteRows {
            sheet_name: "Data".into(),
            at: 2,
            count: 1,
        }],
        "delete_rows",
    );
    let s = sheet1_of(&out);
    assert!(
        !s.contains(">Alpha<"),
        "Alpha row should be deleted:\n{}",
        s
    );
    let a2 = cell_element(&s, "A2");
    assert_eq!(
        cell_text_of(&a2),
        "Beta",
        "Beta should move to row 2:\n{}",
        s
    );
    let a3 = cell_element(&s, "A3");
    assert_eq!(
        cell_text_of(&a3),
        "Gamma",
        "Gamma should move to row 3:\n{}",
        s
    );
}

#[test]
fn delete_rows_removes_merge_in_span() {
    let data = rich_xlsx();
    // F1:G1 is fully inside deleted rows 1-1 -> removed; F6:G7 shifts up.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::DeleteRows {
            sheet_name: "Data".into(),
            at: 1,
            count: 1,
        }],
        "delete_rows_merge",
    );
    let s = sheet1_of(&out);
    assert!(
        !s.contains(r#"ref="F1:G1""#),
        "in-span merge should be removed:\n{}",
        s
    );
    // F6:G7 (rows 6-7) shifts up to F5:G6.
    assert!(
        s.contains(r#"ref="F5:G6""#),
        "F6:G7 should shift up to F5:G6:\n{}",
        s
    );
}

#[test]
fn delete_rows_consumes_table_refused() {
    let data = rich_xlsx();
    // Table is A1:D4; deleting rows 1-4 fully consumes it -> OOX-E-055.
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::DeleteRows {
            sheet_name: "Data".into(),
            at: 1,
            count: 4,
        }],
        "OOX-E-055",
        "delete_rows_table",
    );
}

#[test]
fn delete_rows_partial_table_shrinks() {
    let data = rich_xlsx();
    // Delete rows 1-1: table A1:D4 shrinks to A1:D3 (row 1 consumed, rest up).
    let out = apply_xlsx(
        &data,
        vec![PatchOp::DeleteRows {
            sheet_name: "Data".into(),
            at: 1,
            count: 1,
        }],
        "delete_rows_table_partial",
    );
    let t = part_text(&out, "xl/tables/table1.xml");
    assert!(
        t.contains(r#"ref="A1:D3""#),
        "table should shrink to A1:D3:\n{}",
        t
    );
}

// ---------------------------------------------------------------------------
// InsertCols / DeleteCols
// ---------------------------------------------------------------------------

#[test]
fn insert_cols_shifts_cells() {
    let data = rich_xlsx();
    // Insert 1 column at B (index 2): B -> C, C -> D, D -> E.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertCols {
            sheet_name: "Data".into(),
            at: 2,
            count: 1,
        }],
        "insert_cols",
    );
    let s = sheet1_of(&out);
    // Old B1 (10) moves to C1.
    let c1 = cell_element(&s, "C1");
    assert_eq!(
        cell_text_of(&c1),
        "10",
        "B1 value should move to C1:\n{}",
        s
    );
    // Old A1 (Name) stays.
    let a1 = cell_element(&s, "A1");
    assert_eq!(cell_text_of(&a1), "Name", "A1 should stay:\n{}", s);
}

#[test]
fn delete_cols_removes_cells() {
    let data = rich_xlsx();
    // Delete column A (index 1): B -> A, C -> B, D -> C.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::DeleteCols {
            sheet_name: "Data".into(),
            at: 1,
            count: 1,
        }],
        "delete_cols",
    );
    let s = sheet1_of(&out);
    // Old B1 (10) moves to A1.
    let a1 = cell_element(&s, "A1");
    assert_eq!(
        cell_text_of(&a1),
        "10",
        "B1 value should move to A1:\n{}",
        s
    );
    // Old A1 (Name) is gone.
    assert!(!s.contains(">Name<"), "column A should be deleted:\n{}", s);
}

#[test]
fn insert_cols_updates_col_entry() {
    let data = rich_xlsx();
    // <col min=1 max=2> spans the insert point at col 2 -> far edge expands.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::InsertCols {
            sheet_name: "Data".into(),
            at: 2,
            count: 1,
        }],
        "insert_cols_dim",
    );
    let s = sheet1_of(&out);
    assert!(
        s.contains(r#"min="1" max="3""#) || s.contains(r#"max="3""#),
        "col entry should expand to max=3:\n{}",
        s
    );
}

// ---------------------------------------------------------------------------
// SortRange
// ---------------------------------------------------------------------------

#[test]
fn sort_range_orders_rows_by_key() {
    let data = rich_xlsx();
    // Sort A1:D4 by column A (the names). String order:
    // Alpha < Beta < Gamma < Name.
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SortRange {
            sheet_name: "Data".into(),
            range: "A1:D4".into(),
            sort_col: Some(1),
            descending: Some(false),
        }],
        "sort_range",
    );
    let s = sheet1_of(&out);
    assert_eq!(
        cell_text_of(&cell_element(&s, "A1")),
        "Alpha",
        "A1 should be Alpha after sort:\n{}",
        s
    );
    assert_eq!(
        cell_text_of(&cell_element(&s, "A2")),
        "Beta",
        "A2 should be Beta after sort:\n{}",
        s
    );
    assert_eq!(
        cell_text_of(&cell_element(&s, "A3")),
        "Gamma",
        "A3 should be Gamma after sort:\n{}",
        s
    );
    assert_eq!(
        cell_text_of(&cell_element(&s, "A4")),
        "Name",
        "A4 should be Name after sort:\n{}",
        s
    );
}

#[test]
fn sort_range_descending() {
    let data = rich_xlsx();
    let out = apply_xlsx(
        &data,
        vec![PatchOp::SortRange {
            sheet_name: "Data".into(),
            range: "A1:D4".into(),
            sort_col: Some(1),
            descending: Some(true),
        }],
        "sort_range_desc",
    );
    let s = sheet1_of(&out);
    assert_eq!(
        cell_text_of(&cell_element(&s, "A1")),
        "Name",
        "A1 should be Name (descending):\n{}",
        s
    );
}

#[test]
fn sort_range_invalid_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::SortRange {
            sheet_name: "Data".into(),
            range: "garbage".into(),
            sort_col: None,
            descending: None,
        }],
        "OOX-E-056",
        "sort_range_invalid",
    );
}

#[test]
fn sort_range_sort_col_out_of_width_refused() {
    let data = rich_xlsx();
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::SortRange {
            sheet_name: "Data".into(),
            range: "A1:B2".into(),
            sort_col: Some(5),
            descending: None,
        }],
        "OOX-E-056",
        "sort_range_col_width",
    );
}

// ---------------------------------------------------------------------------
// Cross-cutting: sheet targeting + zero-patch
// ---------------------------------------------------------------------------

#[test]
fn zero_patch_is_byte_identical() {
    let data = rich_xlsx();
    let pkg = parse_package(&data);
    let result = XlsxPatchWriter::new(&pkg, vec![])
        .write()
        .expect("zero-patch ok");
    assert_no_errors(&result.diagnostics, "zero patch");
    let a = zip_parts(&data);
    let b = zip_parts(&result.output);
    assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>());
    for (k, v) in &a {
        assert_eq!(v, b.get(k).unwrap(), "part {} changed", k);
    }
}

#[test]
fn shift_ops_on_unknown_sheet_refused() {
    let data = rich_xlsx();
    // Multi-sheet workbook + unknown name -> honest OOX-E-027, no fallback.
    apply_xlsx_expect_err(
        &data,
        vec![PatchOp::InsertRows {
            sheet_name: "Nope".into(),
            at: 1,
            count: 1,
        }],
        "OOX-E-027",
        "shift_unknown_sheet",
    );
}
