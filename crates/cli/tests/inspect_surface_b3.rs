// SPDX-License-Identifier: MIT OR Apache-2.0
//! B3 guard tests: the `inspect` xlsx content surface + the spreadsheet read
//! surface it projects (cell comments, sheet state/tabColor, rich-text runs,
//! resolved cell styles).
//!
//! Contract under test (additive-only, C7 schema 1.9.0 — `surface` was
//! already format-keyed in B1, so `surface.xlsx` plugs in without a wire
//! change):
//! - the default `summary` path emits NO `surface` key (byte-stable goldens);
//! - `--detail full` / `--detail feature` add `surface.xlsx` with
//!   `sheets[]` (name/state/tab_color?/merged_ranges?/comments?/rows[] +
//!   rows_total/rows_emitted/rows_offset) and `pagination`;
//! - the pagination unit is ELEMENT = one sheet ROW, streamed across sheets
//!   in workbook order (`--max-elements` / `--offset`; 0 = unlimited); sheet
//!   level metadata (state/tab_color/comments) is always emitted in full;
//! - `truncated` is true only when elements exist BEYOND the emission window
//!   (`window_end < elements_total`) — the B1 rule;
//! - cell comments surface both in `surface.xlsx` (complete, unpaged) and in
//!   the `--annots` annotation counts (`comment:<ref>` tree nodes);
//! - rich-text runs (SST `<si><r>` AND inline `<is><r>`) surface as `rich[]`;
//! - resolved cell styles surface as `style{font,fill,border,alignment}` +
//!   `number_format` (custom numFmts AND built-in numFmtId fallback);
//! - sheet `state` reports explicitly (OOXML default `visible` when the
//!   workbook omits the attribute); `tab_color` carries the raw rgb value;
//! - an invalid `--detail` refuses honestly with CLI-E-001 and exit 1;
//! - `--export <file>.json` writes the FULL (uncapped) surface and keeps
//!   stdout at summary + export metadata only.
//!
//! All fixtures are SYNTHETIC (built in-test): the corpus xlsx blobs are
//! gitignored and none carries the full B3 feature set (comments + tabColor +
//! state + rich runs + styles) in one workbook, and D2 forbids adding corpus
//! fixtures.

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

/// The comprehensive B3 fixture workbook:
///
/// - Sheet "Data" (sheetId 1, no `state` attr → OOXML default visible) with
///   `<sheetPr><tabColor rgb="FFE2483A"/>`;
/// - Sheet "Hidden" (sheetId 2, `state="hidden"`, no tabColor);
/// - styles.xml: custom numFmt 164 ("0.000"), fonts (default Calibri 11;
///   bold red Arial 14; italic Courier 10), solid yellow fill, thin red
///   bottom border, and five cellXfs entries exercising: default (s=0),
///   built-in percent (s=1, numFmtId 9 → "0%"), bold red font (s=2), the
///   full combination (s=3: custom format + italic + yellow fill + thin
///   bottom border + centered/wrapped alignment), and the built-in 0.00%
///   fallback (s=4, numFmtId 10 — the openpyxl parity case, audit R12);
/// - sharedStrings.xml: index 0 plain "Header"; index 1 RICH (two runs:
///   bold red "Bold" + plain " plain") — the SST rich-run encoding (audit
///   R11);
/// - Data cells: A1 `t="s" s="0"` (plain SST), B1 `t="s" s="2"` (rich SST +
///   bold red style), C1 `s="1"` (numeric, "0%"), A2 `s="3"` (full style),
///   B2 `t="inlineStr" s="4"` (INLINE rich runs + built-in 0.00%);
/// - comments: worksheet rels → `xl/comments/comment1.xml` with two authors
///   (Guard, Bot) and comments anchored on A1 (Guard) and B2 (Bot) — audit
///   R24.
fn build_surface_fixture() -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/><Override PartName="/xl/comments/comment1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml"/></Types>"#;

    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Hidden" sheetId="2" state="hidden" r:id="rId2"/></sheets></workbook>"#;

    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings" Target="sharedStrings.xml"/></Relationships>"#;

    let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="1"><numFmt numFmtId="164" formatCode="0.000"/></numFmts><fonts count="3"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="14"/><color rgb="FFFF0000"/><name val="Arial"/></font><font><i/><sz val="10"/><name val="Courier"/></font></fonts><fills count="3"><fill><patternFill/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/><bgColor rgb="FFFFFFFF"/></patternFill></fill></fills><borders count="2"><border><left/><right/><top/><bottom/><diagonal/></border><border><left/><right/><top/><bottom style="thin"><color rgb="FFFF0000"/></bottom><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="5"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="9" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0"/><xf numFmtId="164" fontId="2" fillId="2" borderId="1" xfId="0"><alignment horizontal="center" vertical="center" wrapText="1"/></xf><xf numFmtId="10" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles></styleSheet>"#;

    // SST index 1 carries two runs (bold red "Bold" + plain " plain").
    let shared_strings = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" count="2" uniqueCount="2"><si><t>Header</t></si><si><r><rPr><b/><color rgb="FFFF0000"/></rPr><t>Bold</t></r><r><t> plain</t></r></si></sst>"#;

    let sheet1 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetPr><tabColor rgb="FFE2483A"/></sheetPr><sheetData><row r="1"><c r="A1" t="s" s="0"><v>0</v></c><c r="B1" t="s" s="2"><v>1</v></c><c r="C1" s="1"><v>0.5</v></c></row><row r="2"><c r="A2" s="3"><v>1.23456</v></c><c r="B2" t="inlineStr" s="4"><is><r><rPr><b/></rPr><t>inline</t></r><r><rPr><color rgb="FFFF0000"/></rPr><t> rich</t></r></is></c></row></sheetData></worksheet>"#;

    let sheet2 = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>hidden sheet</t></is></c></row></sheetData></worksheet>"#;

    let sheet1_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId100" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="../comments/comment1.xml"/></Relationships>"#;

    let comments = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><authors><author>Guard</author><author>Bot</author></authors><commentList><comment ref="A1" authorId="0"><text><t>note one</t></text></comment><comment ref="B2" authorId="1"><text><t>rich note</t></text></comment></commentList></comments>"#;

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/styles.xml".to_string(), styles.to_vec());
    parts.insert("xl/sharedStrings.xml".to_string(), shared_strings.to_vec());
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.to_vec());
    parts.insert("xl/worksheets/sheet2.xml".to_string(), sheet2.to_vec());
    parts.insert(
        "xl/worksheets/_rels/sheet1.xml.rels".to_string(),
        sheet1_rels.to_vec(),
    );
    parts.insert("xl/comments/comment1.xml".to_string(), comments.to_vec());
    build_zip(&parts)
}

/// A single-"Data"-sheet fixture with `rows` rows (two plain inline-string
/// cells each) — for the pagination guards (element = sheet row).
fn build_pagination_fixture(rows: usize) -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

    let mut sheet_rows = String::new();
    for i in 1..=rows {
        sheet_rows.push_str(&format!(
            "<row r=\"{i}\"><c r=\"A{i}\" t=\"inlineStr\"><is><t>r{i}a</t></is></c><c r=\"B{i}\" t=\"inlineStr\"><is><t>r{i}b</t></is></c></row>"
        ));
    }
    let sheet1 = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{sheet_rows}</sheetData></worksheet>"
    );

    let mut parts = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet1.into_bytes());
    build_zip(&parts)
}

/// The default summary path must NOT emit a `surface` key — goldens and the
/// C14 §7.4 sub-500-token summary gate depend on this staying byte-stable.
#[test]
fn summary_detail_emits_no_surface_xlsx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "summary detail must not emit a surface block (byte-stable goldens)"
    );
    assert_eq!(v["tool"].as_str(), Some("inspect_document"));
    assert_eq!(v["document_type"].as_str(), Some("spreadsheet"));
}

/// `--detail full` adds the format-keyed `surface.xlsx` block: sheets[] with
/// the sheet-level window fields + pagination.
#[test]
fn full_detail_emits_xlsx_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect --detail full failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let surface = v.get("surface").expect("full detail must emit surface");
    let xlsx = surface
        .get("xlsx")
        .expect("surface must be keyed by source format (xlsx)");

    let sheets = xlsx["sheets"].as_array().expect("sheets array");
    assert_eq!(
        sheets.len(),
        2,
        "both worksheets surface, in workbook order"
    );
    assert_eq!(sheets[0]["name"].as_str(), Some("Data"));
    assert_eq!(sheets[1]["name"].as_str(), Some("Hidden"));

    // Data: 2 rows; Hidden: 1 row → 3 elements total, under the default cap.
    let pag = xlsx.get("pagination").expect("pagination block");
    assert_eq!(pag["elements_total"].as_u64(), Some(3));
    assert_eq!(pag["elements_emitted"].as_u64(), Some(3));
    assert_eq!(pag["truncated"].as_bool(), Some(false));
    assert_eq!(pag["max_elements"].as_u64(), Some(200), "default cap");
    assert_eq!(pag["offset"].as_u64(), Some(0));

    // Per-sheet row window (complete at the default cap).
    assert_eq!(sheets[0]["rows_total"].as_u64(), Some(2));
    assert_eq!(sheets[0]["rows_emitted"].as_u64(), Some(2));
    assert_eq!(sheets[0]["rows_offset"].as_u64(), Some(0));
    assert_eq!(sheets[1]["rows_total"].as_u64(), Some(1));

    // `--detail feature` is an alias of full (same surface subtree).
    let (_, feat_out, _) = run_stichos(&["inspect", &path, "--json", "--detail", "feature"]);
    let feat: serde_json::Value = serde_json::from_str(&feat_out).unwrap();
    assert_eq!(feat["surface"], v["surface"], "feature must alias full");
}

/// B3/R5: sheet state reports explicitly — the workbook's `state="hidden"`
/// surfaces, and the OOXML default `visible` is reported when the attribute
/// is omitted. B3/R6: tabColor surfaces (raw rgb); a sheet without one omits
/// the key.
#[test]
fn sheet_state_and_tab_color_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "{stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let sheets = v["surface"]["xlsx"]["sheets"].as_array().unwrap();

    // Data: no state attribute → explicit "visible"; tabColor present.
    assert_eq!(
        sheets[0]["state"].as_str(),
        Some("visible"),
        "OOXML default state must report explicitly"
    );
    assert_eq!(
        sheets[0]["tab_color"].as_str(),
        Some("FFE2483A"),
        "tabColor rgb must surface verbatim"
    );
    // Hidden: state="hidden", no tabColor key.
    assert_eq!(sheets[1]["state"].as_str(), Some("hidden"));
    assert!(
        sheets[1].get("tab_color").is_none(),
        "a sheet without tabColor must omit the key"
    );
}

/// B3/R24: cell comments surface in `surface.xlsx` (complete, unpaged — the
/// anchored cell may fall outside the row window) with cell_ref/author/text,
/// AND count in the `--annots` annotation block via the `comment:<ref>` tree
/// nodes. Sheets without comments omit the key.
#[test]
fn cell_comments_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());

    let (code, stdout, stderr) =
        run_stichos(&["inspect", &path, "--json", "--detail", "full", "--annots"]);
    assert_eq!(code, 0, "{stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    let sheets = v["surface"]["xlsx"]["sheets"].as_array().unwrap();
    let comments = sheets[0]["comments"].as_array().expect("Data comments");
    assert_eq!(comments.len(), 2, "both comments surface");
    assert_eq!(comments[0]["cell_ref"].as_str(), Some("A1"));
    assert_eq!(comments[0]["author"].as_str(), Some("Guard"));
    assert_eq!(comments[0]["text"].as_str(), Some("note one"));
    assert_eq!(comments[1]["cell_ref"].as_str(), Some("B2"));
    assert_eq!(comments[1]["author"].as_str(), Some("Bot"));
    assert_eq!(comments[1]["text"].as_str(), Some("rich note"));
    assert!(
        sheets[1].get("comments").is_none(),
        "a sheet without comments must omit the key"
    );

    // --annots: the comment: tree nodes count as comments.
    let annots = v
        .get("annotations")
        .expect("--annots must emit annotations");
    assert_eq!(
        annots["comments"].as_u64(),
        Some(2),
        "xlsx comments must count in the annotation block"
    );
}

/// B3/R11: rich-text runs surface on BOTH encodings — SST `<si><r>` runs
/// (cell B1) and inline `<is><r>` runs (cell B2) — as `rich[]` with the run
/// props that are set. Plain cells omit the key.
#[test]
fn rich_text_runs_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "{stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();

    let cells = v["surface"]["xlsx"]["sheets"][0]["rows"][0]["cells"]
        .as_array()
        .expect("row 1 cells");
    // A1: plain SST cell — no rich key.
    assert_eq!(cells[0]["ref"].as_str(), Some("A1"));
    assert_eq!(cells[0]["value"].as_str(), Some("Header"));
    assert!(cells[0].get("rich").is_none(), "plain cell must omit rich");

    // B1: SST rich runs.
    assert_eq!(cells[1]["ref"].as_str(), Some("B1"));
    assert_eq!(cells[1]["value"].as_str(), Some("Bold plain"));
    let rich = cells[1]["rich"].as_array().expect("SST rich runs");
    assert_eq!(rich.len(), 2);
    assert_eq!(rich[0]["text"].as_str(), Some("Bold"));
    assert_eq!(rich[0]["bold"].as_bool(), Some(true));
    // The IR normalizes colors to 6-digit RGB (alpha stripped).
    assert_eq!(rich[0]["color"].as_str(), Some("FF0000"));
    assert_eq!(rich[1]["text"].as_str(), Some(" plain"));
    assert!(rich[1].get("bold").is_none(), "unset run props are omitted");

    // B2 (row 2): inline rich runs.
    let cells2 = v["surface"]["xlsx"]["sheets"][0]["rows"][1]["cells"]
        .as_array()
        .unwrap();
    let b2 = &cells2[1];
    assert_eq!(b2["ref"].as_str(), Some("B2"));
    let rich2 = b2["rich"].as_array().expect("inline rich runs");
    assert_eq!(rich2.len(), 2);
    assert_eq!(rich2[0]["text"].as_str(), Some("inline"));
    assert_eq!(rich2[0]["bold"].as_bool(), Some(true));
    assert_eq!(rich2[1]["text"].as_str(), Some(" rich"));
    assert_eq!(rich2[1]["color"].as_str(), Some("FF0000"));
}

/// B3/R12: resolved cell styles surface — number_format (custom numFmts AND
/// the built-in numFmtId fallback) plus font/fill/border/alignment sections,
/// each with only the resolved sub-fields. Unstyled cells (no `s` attr) omit
/// the style key entirely.
#[test]
fn cell_styles_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "{stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let rows = v["surface"]["xlsx"]["sheets"][0]["rows"]
        .as_array()
        .unwrap();

    // A1 (s=0): default xf → numFmt "General" + default font; no fill/border
    // pattern beyond the resolved (empty) entries.
    let a1 = &rows[0]["cells"][0];
    assert_eq!(a1["number_format"].as_str(), Some("General"));
    let font = &a1["style"]["font"];
    assert_eq!(font["name"].as_str(), Some("Calibri"));
    assert_eq!(font["size_pt"].as_f64(), Some(11.0));

    // C1 (s=1): built-in numFmtId 9 → "0%".
    assert_eq!(rows[0]["cells"][2]["number_format"].as_str(), Some("0%"));

    // B1 (s=2): bold red Arial 14 font.
    let b1_font = &rows[0]["cells"][1]["style"]["font"];
    assert_eq!(b1_font["bold"].as_bool(), Some(true));
    assert_eq!(b1_font["size_pt"].as_f64(), Some(14.0));
    assert_eq!(b1_font["color"].as_str(), Some("FF0000"));
    assert_eq!(b1_font["name"].as_str(), Some("Arial"));

    // A2 (s=3): the full combination — custom "0.000" + italic Courier 10 +
    // solid yellow fill + thin red bottom border + centered/wrapped align.
    let a2 = &rows[1]["cells"][0];
    assert_eq!(a2["number_format"].as_str(), Some("0.000"));
    let st = &a2["style"];
    assert_eq!(st["font"]["italic"].as_bool(), Some(true));
    assert_eq!(st["font"]["name"].as_str(), Some("Courier"));
    assert_eq!(st["font"]["size_pt"].as_f64(), Some(10.0));
    assert_eq!(st["fill"]["pattern_type"].as_str(), Some("solid"));
    assert_eq!(st["fill"]["fg_color"].as_str(), Some("FFFF00"));
    assert_eq!(st["border"]["bottom"]["style"].as_str(), Some("thin"));
    assert_eq!(st["border"]["bottom"]["color"].as_str(), Some("FF0000"));
    assert_eq!(st["alignment"]["horizontal"].as_str(), Some("center"));
    assert_eq!(st["alignment"]["vertical"].as_str(), Some("center"));
    assert_eq!(st["alignment"]["wrap_text"].as_bool(), Some(true));

    // B2 (s=4): the built-in 0.00% fallback (openpyxl writes this as built-in
    // numFmtId 10 with no custom <numFmt> — audit R12 parity case).
    assert_eq!(rows[1]["cells"][1]["number_format"].as_str(), Some("0.00%"));

    // The Hidden sheet's cell has no `s` attribute → no style, no number_format.
    let hidden_cell = &v["surface"]["xlsx"]["sheets"][1]["rows"][0]["cells"][0];
    assert!(
        hidden_cell.get("style").is_none(),
        "unstyled cell omits style"
    );
    assert!(
        hidden_cell.get("number_format").is_none(),
        "unstyled cell omits number_format"
    );
}

/// Pagination: ELEMENT = one sheet ROW streamed across sheets in workbook
/// order. The default cap (200) truncates a 250-row sheet; `0` = unlimited;
/// `--offset` windows the rows and reports the honest per-sheet row window.
#[test]
fn pagination_sheet_rows_cap_offset() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "many.xlsx", &build_pagination_fixture(250));

    // Default cap 200 of 250 rows → truncated.
    let (_, out, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let pag = &v["surface"]["xlsx"]["pagination"];
    assert_eq!(pag["elements_total"].as_u64(), Some(250));
    assert_eq!(pag["elements_emitted"].as_u64(), Some(200));
    assert_eq!(pag["truncated"].as_bool(), Some(true));
    let sheet = &v["surface"]["xlsx"]["sheets"][0];
    assert_eq!(sheet["rows_total"].as_u64(), Some(250));
    assert_eq!(sheet["rows_emitted"].as_u64(), Some(200));
    assert_eq!(sheet["rows_offset"].as_u64(), Some(0));
    assert_eq!(sheet["rows"].as_array().unwrap().len(), 200);

    // Cap 0 → unlimited.
    let (_, out0, _) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--max-elements",
        "0",
    ]);
    let v0: serde_json::Value = serde_json::from_str(&out0).unwrap();
    let pag0 = &v0["surface"]["xlsx"]["pagination"];
    assert!(pag0["max_elements"].is_null(), "0 must mean unlimited");
    assert_eq!(pag0["elements_emitted"].as_u64(), Some(250));
    assert_eq!(pag0["truncated"].as_bool(), Some(false));

    // Offset 240, cap 20 → the last 10 rows; window_end 260 >= 250 → NOT
    // truncated (the B1 rule: offset-held-back elements never set it).
    let (_, out2, _) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--offset",
        "240",
        "--max-elements",
        "20",
    ]);
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    let pag2 = &v2["surface"]["xlsx"]["pagination"];
    assert_eq!(pag2["elements_emitted"].as_u64(), Some(10));
    assert_eq!(pag2["truncated"].as_bool(), Some(false));
    let sheet2 = &v2["surface"]["xlsx"]["sheets"][0];
    assert_eq!(sheet2["rows_offset"].as_u64(), Some(240));
    assert_eq!(sheet2["rows_emitted"].as_u64(), Some(10));
    let rows2 = sheet2["rows"].as_array().unwrap();
    assert_eq!(rows2.len(), 10);
    // The first emitted row is sheet row 241 (0-based 240) → cell refs A241.
    assert_eq!(rows2[0]["cells"][0]["ref"].as_str(), Some("A241"));

    // Offset mid-sheet, cap 50 → rows_offset 100, rows_emitted 50, truncated.
    let (_, out3, _) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--offset",
        "100",
        "--max-elements",
        "50",
    ]);
    let v3: serde_json::Value = serde_json::from_str(&out3).unwrap();
    let sheet3 = &v3["surface"]["xlsx"]["sheets"][0];
    assert_eq!(sheet3["rows_offset"].as_u64(), Some(100));
    assert_eq!(sheet3["rows_emitted"].as_u64(), Some(50));
    assert_eq!(
        v3["surface"]["xlsx"]["pagination"]["truncated"].as_bool(),
        Some(true)
    );
}

/// An invalid `--detail` refuses honestly: CLI-E-001 + exit 1 (never silent).
#[test]
fn invalid_detail_refuses_cli_e_001_xlsx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "bogus"]);
    assert_eq!(code, 1, "invalid --detail must exit 1");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("CLI-E-001"),
        "must emit CLI-E-001, got: {combined}"
    );
}

/// `--export <file>.json` writes the FULL (uncapped) surface.xlsx to the file
/// and keeps stdout at summary + export metadata only.
#[test]
fn export_json_writes_uncapped_xlsx_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let export_path = dir.path().join("out.json");
    let export_str = export_path.to_string_lossy().to_string();

    let (code, stdout, stderr) =
        run_stichos(&["inspect", &path, "--json", "--export", &export_str]);
    assert_eq!(code, 0, "export failed: {stderr}");

    // stdout: summary + export metadata, NO surface.
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "stdout must carry summary only when exporting"
    );
    let export = v.get("export").expect("export metadata");
    assert_eq!(export["format"].as_str(), Some("json"));
    assert_eq!(
        export["surface"].as_bool(),
        Some(true),
        "xlsx carries a surface"
    );
    assert_eq!(export["elements_total"].as_u64(), Some(3));
    assert_eq!(export["truncated"].as_bool(), Some(false));

    // file: the full inspect result with an uncapped surface.xlsx.
    let file_content = std::fs::read_to_string(&export_path).expect("read export");
    let fv: serde_json::Value = serde_json::from_str(&file_content).expect("valid JSON file");
    let fpag = &fv["surface"]["xlsx"]["pagination"];
    assert!(
        fpag["max_elements"].is_null(),
        "export surface must be uncapped"
    );
    assert_eq!(fpag["truncated"].as_bool(), Some(false));
    assert_eq!(
        fv["surface"]["xlsx"]["sheets"][0]["comments"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "comments survive the export path"
    );
}

/// `--export <file>.csv` on a spreadsheet writes the tabular grid (all
/// sheets, uncapped) with the budget trailer — the pre-B3 xlsx export route
/// must keep working alongside the new JSON surface.
#[test]
fn export_csv_writes_tabular_grid_xlsx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.xlsx", &build_surface_fixture());
    let export_path = dir.path().join("out.csv");
    let export_str = export_path.to_string_lossy().to_string();

    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--export", &export_str]);
    assert_eq!(code, 0, "export csv failed: {stderr}");

    let content = std::fs::read_to_string(&export_path).expect("read export");
    assert!(content.contains("// Sheet: Data"), "sheet header");
    assert!(content.contains("// Sheet: Hidden"), "second sheet header");
    assert!(content.contains("Header"), "cell text");
    assert!(content.contains("# budget: rows_total="), "budget trailer");

    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(v.get("surface").is_none());
    let export = v.get("export").expect("export metadata");
    assert_eq!(export["format"].as_str(), Some("csv"));
    assert_eq!(export["rows_total"].as_u64(), Some(3));
    assert_eq!(export["truncated"].as_bool(), Some(false));
}
