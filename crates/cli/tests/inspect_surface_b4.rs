// SPDX-License-Identifier: MIT OR Apache-2.0
//! B4 chart read-completion guard tests: the `inspect --detail full`
//! `surface.pptx` chart block after the B4 read completion (audit §9.5
//! B4 known-limits closure):
//!
//! - a `<c:strRef>`-linked title WITHOUT a `<c:strCache>` surfaces its link
//!   honestly (`title == ""` + `title_ref == "Sheet1!$B$1"`) — never
//!   fabricated text; a cached strRef title reads its text from the cache;
//!   a rich-text title carries no `title_ref`;
//! - multi-level categories (`<c:multiLvlStrRef>`) surface ALL levels in the
//!   additive `multi_level_categories` field (one array per `<c:lvl>`);
//!   `categories` keeps carrying level 1; single-level charts omit the field;
//! - orphan chart parts (chart parts no slide rel reaches) surface in the
//!   deck-level `orphan_charts` block (same per-chart shape, no `slide_index`
//!   key — they belong to no slide); a deck without orphans emits no
//!   `orphan_charts` key (emit-what-is-set);
//! - the embedded worksheet workbook (`ppt/embeddings/*.xlsx` via the chart
//!   part's package rel) is parsed: `embedded_workbook` carries
//!   `{part_uri, sheets[], referenced_cells[{reference, value?}]}` — the
//!   cells the chart's `c:f` references point at (an absent cell carries the
//!   reference only — honest null, never a fabricated value).
//!
//! Contract additive-only (C7 schema 1.9.0 — the B4 `charts` block already
//! shipped in Wave B; these fields join it the way B2/B3 joined `surface.pptx`
//! without a wire change). All fixtures are SYNTHETIC (built in-test with the
//! adapters-ooxml pptx fixture builders; the corpus chart blobs are
//! gitignored — the corpus-fixture oracles live in harness/pyoracle).

use std::process::Command;

use adapters_ooxml::create_xlsx::create_minimal_xlsx;
use adapters_ooxml::pptx::{
    build_chart_rels_with_package, build_chart_xml, build_chart_xml_multilevel_categories,
    build_chart_xml_strref_title, build_layout_xml, build_master_xml, build_pptx_with_parts,
    build_presentation_xml, build_slide_rels_with_chart, build_slide_with_graphic,
};
use gp_core::ir::{ElementId, Sheet, SheetCell, SheetRow, Spreadsheet, IR_VERSION};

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

fn inspect_surface(bytes: &[u8], dir: &tempfile::TempDir, name: &str) -> serde_json::Value {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write fixture");
    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        &path.to_string_lossy(),
        "--json",
        "--detail",
        "full",
    ]);
    assert_eq!(code, 0, "inspect --detail full failed: {stderr}");
    let result: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let errors: Vec<&serde_json::Value> = result
        .get("diagnostics")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|d| d.get("severity").and_then(|s| s.as_str()) == Some("error"))
                .collect()
        })
        .unwrap_or_default();
    assert!(errors.is_empty(), "error diagnostics: {errors:?}");
    result
        .get("surface")
        .and_then(|s| s.get("pptx"))
        .cloned()
        .expect("surface.pptx block")
}

/// A one-slide deck whose chart part is `chart_xml` (plus any extra parts).
fn deck_with_chart(chart_xml: &[u8], extra_parts: Vec<(&'static str, &[u8])>) -> Vec<u8> {
    let pres_xml = build_presentation_xml(1);
    let slide_xml = build_slide_with_graphic();
    let slide_rels = build_slide_rels_with_chart();
    let layout_xml = build_layout_xml("Blank", "blank");
    let master_xml = build_master_xml("Office Theme");
    let mut parts: Vec<(&str, &[u8])> = vec![
        ("ppt/presentation.xml", &pres_xml),
        ("ppt/slides/slide1.xml", &slide_xml),
        ("ppt/slides/_rels/slide1.xml.rels", &slide_rels),
        ("ppt/charts/chart1.xml", chart_xml),
        ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
        ("ppt/slideMasters/slideMaster1.xml", &master_xml),
    ];
    parts.extend(extra_parts);
    build_pptx_with_parts(parts)
}

/// strRef-linked titles: a pure cell link (no cache) surfaces the link in
/// `title_ref` with the honest empty `title`; a cached strRef title reads its
/// text from the cache; a rich-text title carries no `title_ref`.
#[test]
fn surface_chart_strref_title() {
    let dir = tempfile::TempDir::new().expect("tempdir");

    // No cache: honest empty title + the link.
    let surf = inspect_surface(
        &deck_with_chart(&build_chart_xml_strref_title(None), vec![]),
        &dir,
        "strref-nocache.pptx",
    );
    let charts = surf["charts"].as_array().expect("charts block");
    assert_eq!(charts.len(), 1);
    assert_eq!(charts[0]["title"], serde_json::json!(""));
    assert_eq!(charts[0]["title_ref"], serde_json::json!("Sheet1!$B$1"));

    // With cache: the cached label IS the title text; the link still surfaces.
    let surf = inspect_surface(
        &deck_with_chart(&build_chart_xml_strref_title(Some("Linked Title")), vec![]),
        &dir,
        "strref-cache.pptx",
    );
    let charts = surf["charts"].as_array().expect("charts block");
    assert_eq!(charts[0]["title"], serde_json::json!("Linked Title"));
    assert_eq!(charts[0]["title_ref"], serde_json::json!("Sheet1!$B$1"));

    // Rich-text title (pre-existing path): no title_ref key (emit-what-is-set).
    let surf = inspect_surface(
        &deck_with_chart(&build_chart_xml(), vec![]),
        &dir,
        "rich-title.pptx",
    );
    let charts = surf["charts"].as_array().expect("charts block");
    assert_eq!(charts[0]["title"], serde_json::json!("Quarterly Sales"));
    assert!(charts[0].get("title_ref").is_none());
    // Single-level categories omit the additive field; no orphans → no
    // `orphan_charts` key either.
    assert!(charts[0]["series"][0]
        .get("multi_level_categories")
        .is_none());
    assert!(charts[0].get("embedded_workbook").is_none());
    assert!(surf.get("orphan_charts").is_none());
}

/// Multi-level categories surface ALL levels; `categories` keeps level 1.
#[test]
fn surface_chart_multi_level_categories() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let surf = inspect_surface(
        &deck_with_chart(&build_chart_xml_multilevel_categories(), vec![]),
        &dir,
        "multilevel.pptx",
    );
    let ser = &surf["charts"][0]["series"][0];
    assert_eq!(
        ser["categories"],
        serde_json::json!(["North", "North", "South"]),
        "level 1 keeps flowing through the flat categories field"
    );
    assert_eq!(
        ser["multi_level_categories"],
        serde_json::json!([["North", "North", "South"], ["Q1", "Q2", "Q3"],]),
        "all levels must surface, in document order"
    );
}

/// Orphan chart parts (no slide rel reaches them) surface in the deck-level
/// `orphan_charts` block — same per-chart shape, without `slide_index`.
#[test]
fn surface_chart_orphan_parts() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let orphan_xml = build_chart_xml();
    let extra: Vec<(&'static str, &[u8])> = vec![("ppt/charts/chart2.xml", &orphan_xml)];
    let surf = inspect_surface(
        &deck_with_chart(&build_chart_xml(), extra),
        &dir,
        "orphan.pptx",
    );

    let charts = surf["charts"].as_array().expect("charts block");
    assert_eq!(charts.len(), 1, "the referenced chart stays in charts");
    assert_eq!(charts[0]["name"], serde_json::json!("chart1"));
    assert_eq!(charts[0]["slide_index"], serde_json::json!(0));

    let orphans = surf["orphan_charts"]
        .as_array()
        .expect("orphan_charts block");
    assert_eq!(orphans.len(), 1, "the unreferenced part must surface");
    assert_eq!(orphans[0]["name"], serde_json::json!("chart2"));
    assert!(
        orphans[0].get("slide_index").is_none(),
        "an orphan belongs to no slide — no slide_index key"
    );
    assert_eq!(orphans[0]["type"], serde_json::json!("barChart"));
}

/// The embedded worksheet workbook is parsed: `embedded_workbook` carries the
/// part URI, the sheet names, and the cells the chart's `c:f` references point
/// at (an absent cell carries the reference only — honest null).
#[test]
fn surface_chart_embedded_workbook() {
    let dir = tempfile::TempDir::new().expect("tempdir");

    // A minimal one-sheet workbook backing the chart's references.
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
        rows: vec![
            SheetRow {
                id: ElementId::derive("sheet_row", &["row:0"], &"row:0".to_string()),
                cells: vec![cell(0, 1, "North")],
                ..Default::default()
            },
            SheetRow {
                id: ElementId::derive("sheet_row", &["row:1"], &"row:1".to_string()),
                cells: vec![cell(1, 0, "Q1"), cell(1, 1, "10")],
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let xlsx = create_minimal_xlsx(&Spreadsheet {
        ir_version: IR_VERSION.to_string(),
        ir_version_migration: None,
        sheets: vec![sheet],
        defined_names: vec![],
        properties: None,
        ..Default::default()
    })
    .expect("fixture xlsx");

    // The chart's references: title strRef Sheet1!$B$1 (no cache), series tx
    // Sheet1!$D$1 (absent from the workbook), cat Sheet1!$A$2 (single cell).
    let chart_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <c:chart>
    <c:title><c:tx><c:strRef><c:f>Sheet1!$B$1</c:f></c:strRef></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>
        <c:ser>
          <c:tx><c:strRef><c:f>Sheet1!$D$1</c:f></c:strRef></c:tx>
          <c:cat><c:strRef><c:f>Sheet1!$A$2</c:f></c:strRef></c:cat>
          <c:val><c:numRef><c:f>Sheet1!$B$2</c:f></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#;
    let chart_rels = build_chart_rels_with_package("../embeddings/Microsoft_Excel_Sheet1.xlsx");

    let extra: Vec<(&'static str, &[u8])> = vec![
        ("ppt/charts/_rels/chart1.xml.rels", &chart_rels),
        ("ppt/embeddings/Microsoft_Excel_Sheet1.xlsx", &xlsx),
    ];
    let surf = inspect_surface(&deck_with_chart(chart_xml, extra), &dir, "embedded.pptx");

    let ew = &surf["charts"][0]["embedded_workbook"];
    assert_eq!(
        ew["part_uri"],
        serde_json::json!("ppt/embeddings/Microsoft_Excel_Sheet1.xlsx")
    );
    assert_eq!(ew["sheets"], serde_json::json!(["Sheet1"]));
    let cells = ew["referenced_cells"].as_array().expect("referenced_cells");
    let find = |r: &str| {
        cells
            .iter()
            .find(|c| c["reference"] == serde_json::json!(r))
    };
    assert_eq!(
        find("Sheet1!B1").expect("B1")["value"],
        serde_json::json!("North")
    );
    assert_eq!(
        find("Sheet1!A2").expect("A2")["value"],
        serde_json::json!("Q1")
    );
    assert_eq!(
        find("Sheet1!B2").expect("B2")["value"],
        serde_json::json!("10")
    );
    // The absent D1 reference carries the reference only (honest null value).
    let d1 = find("Sheet1!D1").expect("D1");
    assert!(d1.get("value").is_none(), "absent cell: {d1}");
    // The title link surfaces alongside the workbook.
    assert_eq!(
        surf["charts"][0]["title_ref"],
        serde_json::json!("Sheet1!$B$1")
    );
}
