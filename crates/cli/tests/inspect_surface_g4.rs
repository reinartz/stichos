// SPDX-License-Identifier: MIT OR Apache-2.0
//! G4 guard tests (Wave G, finding X3): the `surface.xlsx` `auto_filter`
//! block's customFilters/top10 projection — the two non-`<filters>`
//! CT_FilterColumn criterion operands, additive to the F2 block shape.
//!
//! Contract under test (additive-only, C7 schema 1.9.0 — the F2
//! `auto_filter` block gains keys, never changes shape):
//! - a `<customFilters>` column surfaces `custom_filters[]`
//!   (`{operator?, val}` per condition — `operator` absent when the XML
//!   attribute is absent) + `custom_filters_and` (bool, absent when the
//!   `@and` attribute is absent — emit-what-is-set);
//! - a `<top10/>` column surfaces `top10 {top?, percent?, val?, filter_val?}`
//!   (each field absent when the attribute is absent; `val` is the ECMA
//!   CT_Top10 `@val` — the top/bottom value, never a "rank" field);
//! - a `<filters>`-criteria column (F2 layout) carries NO `custom_filters`
//!   / `top10` keys (emit-what-is-set);
//! - the default `summary` path still emits no `surface` key (byte-stable
//!   goldens — F2 guard, re-asserted here).
//!
//! All fixtures are SYNTHETIC (built in-test), matching the B3/F2 files'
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

/// The G4 fixture workbook: one sheet, three data rows, and an `<autoFilter>`
/// carrying ALL FOUR criterion layouts side by side:
/// - colId 0 — `<filters>` multi-select (the F2 layout — must carry NO G4
///   keys);
/// - colId 1 — `<customFilters and="1">` with two `<customFilter>` children
///   (both with `operator`);
/// - colId 2 — `<customFilters>` WITHOUT `@and` and one `<customFilter>`
///   WITHOUT `@operator` (emit-what-is-set edge case);
/// - colId 3 — `<top10 top="0" percent="1" val="10" filterVal="15.5"/>`
///   (full operand) … plus a second top10 column with `val` only.
fn build_g4_fixture() -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;

    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c><c r="C1"><v>3</v></c><c r="D1"><v>4</v></c></row><row r="2"><c r="A2"><v>5</v></c><c r="B2"><v>6</v></c><c r="C2"><v>7</v></c><c r="D2"><v>8</v></c></row><row r="3"><c r="A3"><v>9</v></c><c r="B3"><v>10</v></c><c r="C3"><v>11</v></c><c r="D3"><v>12</v></c></row></sheetData><autoFilter ref="A1:D3"><filterColumn colId="0"><filters><filter val="keep"/></filters></filterColumn><filterColumn colId="1"><customFilters and="1"><customFilter operator="greaterThan" val="5"/><customFilter operator="lessThan" val="25"/></customFilters></filterColumn><filterColumn colId="2"><customFilters><customFilter val="42"/></customFilters></filterColumn><filterColumn colId="3"><top10 top="0" percent="1" val="10" filterVal="15.5"/></filterColumn></autoFilter></worksheet>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());
    build_zip(&parts)
}

fn surface_sheet(v: &serde_json::Value) -> serde_json::Value {
    v["surface"]["xlsx"]["sheets"][0].clone()
}

/// The G4 projection: customFilters (with/without `@and`, with/without
/// per-condition `@operator`) and top10 (full operand) surface as additive
/// keys on the F2 `auto_filter.filter_columns[]` entries; the `<filters>`
/// column carries none of them.
#[test]
fn auto_filter_g4_operands_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "g4.xlsx", &build_g4_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);

    let af = &sheet["auto_filter"];
    assert_eq!(af["ref_range"].as_str(), Some("A1:D3"));
    let cols = af["filter_columns"].as_array().expect("filter_columns");
    assert_eq!(cols.len(), 4);

    // colId 0 — the F2 <filters> layout: NO G4 keys (emit-what-is-set).
    let c0 = &cols[0];
    assert_eq!(c0["col"].as_u64(), Some(0));
    assert_eq!(
        c0["filters"].as_array().unwrap()[0]["val1"].as_str(),
        Some("keep")
    );
    assert!(
        c0.get("custom_filters").is_none() && c0.get("custom_filters_and").is_none(),
        "a <filters> column must not carry G4 keys: {c0}"
    );
    assert!(
        c0.get("top10").is_none(),
        "a <filters> column must not carry top10: {c0}"
    );

    // colId 1 — <customFilters and="1"> with two operated conditions.
    let c1 = &cols[1];
    assert_eq!(c1["col"].as_u64(), Some(1));
    assert!(
        c1["filters"].as_array().unwrap().is_empty(),
        "a customFilters column carries no <filter> rules: {c1}"
    );
    assert_eq!(c1["custom_filters_and"].as_bool(), Some(true));
    let cfs1 = c1["custom_filters"].as_array().expect("custom_filters");
    assert_eq!(cfs1.len(), 2);
    assert_eq!(cfs1[0]["operator"].as_str(), Some("greaterThan"));
    assert_eq!(cfs1[0]["val"].as_str(), Some("5"));
    assert_eq!(cfs1[1]["operator"].as_str(), Some("lessThan"));
    assert_eq!(cfs1[1]["val"].as_str(), Some("25"));
    assert!(c1.get("top10").is_none());

    // colId 2 — <customFilters> WITHOUT @and and a <customFilter> WITHOUT
    // @operator: emit-what-is-set (no custom_filters_and key, no operator
    // key — the ECMA defaults apply, never fabricated).
    let c2 = &cols[2];
    assert_eq!(c2["col"].as_u64(), Some(2));
    assert!(
        c2.get("custom_filters_and").is_none(),
        "an absent @and must not surface the key: {c2}"
    );
    let cfs2 = c2["custom_filters"].as_array().expect("custom_filters");
    assert_eq!(cfs2.len(), 1);
    assert_eq!(cfs2[0]["val"].as_str(), Some("42"));
    assert!(
        cfs2[0].get("operator").is_none(),
        "an absent @operator must not surface the key: {c2}"
    );

    // colId 3 — the full <top10/> operand.  `val` is the ECMA CT_Top10
    // @val (the top/bottom value), surfaced as `val` — not "rank".
    let c3 = &cols[3];
    assert_eq!(c3["col"].as_u64(), Some(3));
    let t = &c3["top10"];
    assert_eq!(t["top"].as_bool(), Some(false));
    assert_eq!(t["percent"].as_bool(), Some(true));
    assert_eq!(t["val"].as_f64(), Some(10.0));
    assert_eq!(t["filter_val"].as_f64(), Some(15.5));
    assert!(
        t.get("rank").is_none(),
        "top10 must not fabricate a rank field: {t}"
    );
}

/// A val-only `<top10/>` surfaces just `val` (top/percent/filterVal absent —
/// emit-what-is-set per field).
#[test]
fn auto_filter_top10_minimal_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Reuse the G4 fixture shape with a single minimal-top10 column.
    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData><autoFilter ref="A1:B2"><filterColumn colId="1"><top10 val="7"/></filterColumn></autoFilter></worksheet>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());

    let path = write_fixture(&dir, "g4_min.xlsx", &build_zip(&parts));
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sheet = surface_sheet(&v);
    let cols = sheet["auto_filter"]["filter_columns"]
        .as_array()
        .expect("filter_columns");
    assert_eq!(cols.len(), 1);
    let t = &cols[0]["top10"];
    assert_eq!(t["val"].as_f64(), Some(7.0));
    assert!(
        t.get("top").is_none() && t.get("percent").is_none() && t.get("filter_val").is_none(),
        "emit-what-is-set per top10 field: {t}"
    );
}

/// The default summary path must still emit no `surface` key with the G4
/// fields present in the reader (byte-stable goldens — F2 guard).
#[test]
fn summary_detail_emits_no_surface_xlsx_g4() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "g4.xlsx", &build_g4_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "summary detail must not emit a surface block (byte-stable goldens)"
    );
}
