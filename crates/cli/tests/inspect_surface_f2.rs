// SPDX-License-Identifier: MIT OR Apache-2.0
//! F2 guard tests: the xlsx read remainder on the `inspect` content surface —
//! cell data types (`data_type` + `typed_value`) and the sheet-level
//! `auto_filter` criteria block.
//!
//! Contract under test (additive-only, C7 schema 1.9.0 — `surface.xlsx`
//! already existed from B3, so the new keys plug in without a wire change):
//! - cells carry `data_type` in openpyxl-3.1.5 `cell.data_type` semantics
//!   (`s`/`n`/`d`/`b`/`e`/`f`; the formula child wins over the `t` attr);
//! - date-formatted serials resolve to an ISO 8601 `typed_value` string
//!   (openpyxl `from_excel` + `isoformat` parity — custom AND built-in
//!   numFmts, time-only serials, the fake-1900-02-29 compensation);
//! - a serial whose numFmt is NOT a date stays `n` with no `typed_value`
//!   (never fabricated);
//! - boolean cells carry a real JSON bool as `typed_value` (the historical
//!   `"true"`/`"false"` string stays in `value`);
//! - error cells surface `data_type: "e"` with the error text in `value`;
//! - value-less styled cells carry NO `data_type` (nothing to type);
//! - `<workbookPr date1904>` switches the serial epoch (1904 calendar);
//! - sheets with an `<autoFilter>` surface `auto_filter {ref_range,
//!   filter_columns[{col, filters[{operator?, val1, val2?}]}]}` — both the
//!   direct `<filter>` and the `<filters>`-wrapper multi-select layout;
//!   sheets without one emit NO `auto_filter` key (emit-what-is-set);
//! - the default `summary` path still emits no `surface` key (byte-stable
//!   goldens — B3 guard, re-asserted here for the new fields).
//!
//! All fixtures are SYNTHETIC (built in-test), matching the B3 file's
//! discipline (corpus blobs are gitignored; D2 forbids adding fixtures).

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::process::Command;

fn run_stichos(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .output()
        .expect("failed to run stichos");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn write_fixture(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write fixture");
    path.to_string_lossy().to_string()
}

fn build_zip(parts: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

/// The F2 fixture workbook (mirrors the adapters-ooxml reader fixture):
///
/// - styles.xml: custom numFmt 164 ("yyyy-mm-dd h:mm:ss") + 165 ("0.000");
///   cellXfs s=0 General, s=1 custom datetime, s=2 built-in 22, s=3 custom
///   number, s=4 built-in 14;
/// - sharedStrings: index 0 "shared";
/// - Row 1: A1 45000.5 (s=1), B1 45000 (s=2), C1 44927 (s=4), D1 3.14159
///   (s=3, NON-date numFmt), E1 42 (unstyled);
/// - Row 2: A2/B2 t="b", C2 t="e", D2 t="inlineStr", E2 t="str" + formula;
/// - Row 3: A3 0.5 (time-only, s=1), B3 59 (leap-bug compensation, s=1),
///   C3 t="s" (SST), D3 EMPTY styled cell, E3 t="d" (ECMA ISO date);
/// - autoFilter ref A1:E3: colId 0 multi-select (`<filters>` wrapper:
///   apple + banana), colId 2 direct `<filter operator="greaterThan">`.
fn build_f2_fixture(workbook_pr: &str) -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/></Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let workbook = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">{workbook_pr}<sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );

    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="2"><numFmt numFmtId="164" formatCode="yyyy-mm-dd h:mm:ss"/><numFmt numFmtId="165" formatCode="0.000"/></numFmts><fonts count="1"><font><name val="Calibri"/><sz val="11"/></font></fonts><fills count="1"><fill><patternFill/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="5"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/><xf numFmtId="164" fontId="0" fillId="0" borderId="0"/><xf numFmtId="22" fontId="0" fillId="0" borderId="0"/><xf numFmtId="165" fontId="0" fillId="0" borderId="0"/><xf numFmtId="14" fontId="0" fillId="0" borderId="0"/></cellXfs></styleSheet>"#;

    let shared_strings = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="1" uniqueCount="1"><si><t>shared</t></si></sst>"#;

    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" s="1"><v>45000.5</v></c><c r="B1" s="2"><v>45000</v></c><c r="C1" s="4"><v>44927</v></c><c r="D1" s="3"><v>3.14159</v></c><c r="E1"><v>42</v></c></row><row r="2"><c r="A2" t="b"><v>1</v></c><c r="B2" t="b"><v>0</v></c><c r="C2" t="e"><v>#DIV/0!</v></c><c r="D2" t="inlineStr"><is><t>hi</t></is></c><c r="E2" t="str"><f>1+2</f><v>3</v></c></row><row r="3"><c r="A3" s="1"><v>0.5</v></c><c r="B3" s="1"><v>59</v></c><c r="C3" t="s"><v>0</v></c><c r="D3" s="1"/><c r="E3" t="d"><v>2023-03-15T00:00:00</v></c></row></sheetData><autoFilter ref="A1:E3"><filterColumn colId="0"><filters count="2"><filter val="apple"/><filter val="banana"/></filters></filterColumn><filterColumn colId="2"><filter val="30" operator="greaterThan"/></filterColumn></autoFilter></worksheet>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.into_bytes());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/styles.xml".to_string(), styles.to_vec());
    parts.insert("xl/sharedStrings.xml".to_string(), shared_strings.to_vec());
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());
    build_zip(&parts)
}

fn surface_sheet(v: &serde_json::Value) -> serde_json::Value {
    v["surface"]["xlsx"]["sheets"][0].clone()
}

fn cell_by_ref(sheet: &serde_json::Value, r: &str) -> serde_json::Value {
    for row in sheet["rows"].as_array().unwrap() {
        for cell in row["cells"].as_array().unwrap() {
            if cell["ref"].as_str() == Some(r) {
                return cell.clone();
            }
        }
    }
    panic!("cell {r} not found on the surface");
}

/// The default summary path must still emit no `surface` key with the F2
/// fields present in the reader (byte-stable goldens).
#[test]
fn summary_detail_emits_no_surface_xlsx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "f2.xlsx", &build_f2_fixture(""));
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "summary detail must not emit a surface block (byte-stable goldens)"
    );
}

/// Cell data types on the surface: the openpyxl-parity `data_type` tag and
/// the resolved `typed_value` (dates → ISO string, bools → real JSON bool),
/// with the never-fabricated guards (non-date numFmt stays `n`; value-less
/// cells carry no type).
#[test]
fn cell_data_types_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "f2.xlsx", &build_f2_fixture(""));
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);

    // A1 — custom numFmt datetime serial 45000.5.
    let a1 = cell_by_ref(&sheet, "A1");
    assert_eq!(a1["data_type"].as_str(), Some("d"));
    assert_eq!(
        a1["typed_value"].as_str(),
        Some("2023-03-15T12:00:00"),
        "A1 typed_value: {a1}"
    );
    assert_eq!(
        a1["value"].as_str(),
        Some("45000.5"),
        "raw serial stays in value"
    );
    assert_eq!(a1["number_format"].as_str(), Some("yyyy-mm-dd h:mm:ss"));

    // B1 / C1 — built-in numFmtIds 22 / 14.
    assert_eq!(cell_by_ref(&sheet, "B1")["data_type"].as_str(), Some("d"));
    assert_eq!(
        cell_by_ref(&sheet, "B1")["typed_value"].as_str(),
        Some("2023-03-15T00:00:00")
    );
    assert_eq!(cell_by_ref(&sheet, "C1")["data_type"].as_str(), Some("d"));
    assert_eq!(
        cell_by_ref(&sheet, "C1")["typed_value"].as_str(),
        Some("2023-01-01T00:00:00")
    );

    // D1 — a NON-date numFmt on a serial: stays numeric, no typed_value.
    let d1 = cell_by_ref(&sheet, "D1");
    assert_eq!(d1["data_type"].as_str(), Some("n"));
    assert!(
        d1.get("typed_value").is_none(),
        "D1 must not fabricate: {d1}"
    );

    // E1 — bare unstyled number.
    let e1 = cell_by_ref(&sheet, "E1");
    assert_eq!(e1["data_type"].as_str(), Some("n"));
    assert!(e1.get("typed_value").is_none());

    // Row 2 — bools carry a REAL JSON bool; error keeps its text.
    let a2 = cell_by_ref(&sheet, "A2");
    assert_eq!(a2["data_type"].as_str(), Some("b"));
    assert_eq!(a2["typed_value"], serde_json::json!(true));
    assert_eq!(
        a2["value"].as_str(),
        Some("true"),
        "historical string stays"
    );
    let b2 = cell_by_ref(&sheet, "B2");
    assert_eq!(b2["data_type"].as_str(), Some("b"));
    assert_eq!(b2["typed_value"], serde_json::json!(false));
    let c2 = cell_by_ref(&sheet, "C2");
    assert_eq!(c2["data_type"].as_str(), Some("e"));
    assert_eq!(c2["value"].as_str(), Some("#DIV/0!"));
    assert!(c2.get("typed_value").is_none());

    // D2 inlineStr folds to "s"; E2 formula wins over t="str" → "f".
    assert_eq!(cell_by_ref(&sheet, "D2")["data_type"].as_str(), Some("s"));
    let e2 = cell_by_ref(&sheet, "E2");
    assert_eq!(e2["data_type"].as_str(), Some("f"));
    assert_eq!(e2["formula"].as_str(), Some("1+2"));
    assert!(e2.get("typed_value").is_none());

    // Row 3 — time-only, leap-bug compensation, SST string, empty cell,
    // ECMA t="d" pass-through.
    let a3 = cell_by_ref(&sheet, "A3");
    assert_eq!(a3["data_type"].as_str(), Some("d"));
    assert_eq!(a3["typed_value"].as_str(), Some("12:00:00"));
    let b3 = cell_by_ref(&sheet, "B3");
    assert_eq!(b3["data_type"].as_str(), Some("d"));
    assert_eq!(b3["typed_value"].as_str(), Some("1900-02-28T00:00:00"));
    let c3 = cell_by_ref(&sheet, "C3");
    assert_eq!(c3["value"].as_str(), Some("shared"));
    assert_eq!(c3["data_type"].as_str(), Some("s"));
    let d3 = cell_by_ref(&sheet, "D3");
    assert!(
        d3.get("data_type").is_none(),
        "value-less cell must carry no data_type: {d3}"
    );
    let e3 = cell_by_ref(&sheet, "E3");
    assert_eq!(e3["data_type"].as_str(), Some("d"));
    assert_eq!(e3["typed_value"].as_str(), Some("2023-03-15T00:00:00"));
}

/// `<workbookPr date1904>` switches the serial epoch — the same workbook
/// resolves its date cells under the 1904 calendar.
#[test]
fn date1904_switches_epoch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(
        &dir,
        "f2_1904.xlsx",
        &build_f2_fixture(r#"<workbookPr date1904="1"/>"#),
    );
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);

    // A1: 45000.5 under the 1904 epoch (openpyxl: from_excel(45000.5,
    // MAC_EPOCH) → 2027-03-16T12:00:00).
    assert_eq!(
        cell_by_ref(&sheet, "A1")["typed_value"].as_str(),
        Some("2027-03-16T12:00:00")
    );
    // B3: 59 under the 1904 epoch — no compensation, 1904 is a leap year.
    assert_eq!(
        cell_by_ref(&sheet, "B3")["typed_value"].as_str(),
        Some("1904-02-29T00:00:00")
    );
}

/// The sheet-level `auto_filter` block: ref + both `<filter>` layouts, with
/// emit-what-is-set key projection (no `operator` key when absent).
#[test]
fn auto_filter_criteria_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "f2.xlsx", &build_f2_fixture(""));
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);

    let af = &sheet["auto_filter"];
    assert_eq!(af["ref_range"].as_str(), Some("A1:E3"));
    let cols = af["filter_columns"].as_array().expect("filter_columns");
    assert_eq!(cols.len(), 2);

    // colId 0 — the <filters>-wrapper multi-select layout (openpyxl
    // add_filter_column's native encoding).
    let c0 = &cols[0];
    assert_eq!(c0["col"].as_u64(), Some(0));
    let f0 = c0["filters"].as_array().expect("filters");
    assert_eq!(f0.len(), 2);
    assert_eq!(f0[0]["val1"].as_str(), Some("apple"));
    assert!(
        f0[0].get("operator").is_none(),
        "no operator key when absent"
    );
    assert_eq!(f0[1]["val1"].as_str(), Some("banana"));

    // colId 2 — direct single <filter> with an operator.
    let c2 = &cols[1];
    assert_eq!(c2["col"].as_u64(), Some(2));
    let f2 = c2["filters"].as_array().expect("filters");
    assert_eq!(f2.len(), 1);
    assert_eq!(f2[0]["operator"].as_str(), Some("greaterThan"));
    assert_eq!(f2[0]["val1"].as_str(), Some("30"));
}

/// A sheet WITHOUT an autoFilter must emit no `auto_filter` key
/// (emit-what-is-set — the B3 pagination fixture shape).
#[test]
fn no_auto_filter_no_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Minimal workbook: one sheet, one cell, no <autoFilter>.
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Plain" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>plain</t></is></c></row></sheetData></worksheet>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());

    let path = write_fixture(&dir, "plain.xlsx", &build_zip(&parts));
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);
    assert!(
        sheet.get("auto_filter").is_none(),
        "a sheet without <autoFilter> must not emit the key: {sheet}"
    );
    // …and the plain string cell still carries its (folded) type.
    assert_eq!(cell_by_ref(&sheet, "A1")["data_type"].as_str(), Some("s"));
}
