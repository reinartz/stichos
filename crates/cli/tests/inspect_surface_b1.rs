// SPDX-License-Identifier: MIT OR Apache-2.0
//! B1 (OD2-C) guard tests: the `inspect` content surface.
//!
//! Contract under test (additive-only, C7 schema 1.9.0):
//! - the default `summary` path emits NO `surface` key (byte-stable goldens +
//!   the C14 §7.4 < 500-token gate);
//! - `--detail full` / `--detail feature` add a format-keyed `surface.<fmt>`
//!   block (core_properties, comments[] with author/text per w:comment (F1/D2),
//!   sections[] with page/margins/paragraphs/tables/headers/footers,
//!   pagination);
//! - `--max-elements` / `--offset` paginate ELEMENTS — one paragraph OR one
//!   table row (0 = unlimited); a table straddling the window is emitted as the
//!   in-window slice with `rows_total` / `rows_emitted` / `rows_offset`;
//! - `truncated` is true only when elements exist BEYOND the emission window
//!   (`window_end < elements_total`) — elements held back by `offset` never set
//!   it, so an offset landing on the last element reports `truncated=false`;
//! - an invalid `--detail` refuses honestly with CLI-E-001 and exit 1;
//! - `--export <file>` writes the FULL (uncapped) surface to the file and keeps
//!   stdout at summary + export metadata only.
//!
//! Corpus fixtures (committed blobs, stable):
//! - `long-tables-docx-001.docx` — order `[para0, table(70×4), para1]` =
//!   2 paragraphs + 70 table rows = **72 pagination elements** (element 0 =
//!   para, elements 1–70 = table rows, element 71 = para).
//! - `headers-fields-docx-002.docx` — 61 paragraphs, 1 header + 1 footer,
//!   US Letter sectPr (612×792 pt); no body table → 61 elements.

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

fn corpus(name: &str) -> String {
    format!("{}/../../corpus/blobs/{}", env!("CARGO_MANIFEST_DIR"), name)
}

fn long_tables() -> String {
    corpus("long-tables-docx-001.docx")
}

fn headers_fields() -> String {
    corpus("headers-fields-docx-002.docx")
}

/// The default summary path must NOT emit a `surface` key — goldens and the
/// C14 §7.4 sub-500-token summary gate depend on this staying byte-stable.
#[test]
fn summary_detail_emits_no_surface() {
    let (code, stdout, stderr) = run_stichos(&["inspect", &long_tables(), "--json"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "summary detail must not emit a surface block (byte-stable goldens)"
    );
    // sanity: the historical summary shape is intact
    assert_eq!(v["tool"].as_str(), Some("inspect_document"));
    assert!(v["total_elements"].is_number());
}

/// `--detail full` adds the format-keyed `surface.docx` block with the B1
/// content surface: core properties, sections (page geometry + paragraphs +
/// tables + headers/footers), and pagination.
#[test]
fn full_detail_emits_docx_surface() {
    let (code, stdout, stderr) =
        run_stichos(&["inspect", &headers_fields(), "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect --detail full failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let surface = v.get("surface").expect("full detail must emit surface");
    let docx = surface
        .get("docx")
        .expect("surface must be keyed by source format (docx)");
    assert!(docx.get("core_properties").is_some(), "core_properties");
    assert!(docx.get("sections").is_some(), "sections");
    let pag = docx.get("pagination").expect("pagination block");
    assert!(pag["elements_total"].is_number());
    assert!(pag["elements_emitted"].is_number());
    assert_eq!(pag["truncated"].as_bool(), Some(false));
    assert_eq!(pag["max_elements"].as_u64(), Some(200), "default cap");

    let sections = docx["sections"].as_array().expect("sections array");
    assert!(!sections.is_empty());
    let sec = &sections[0];
    // B1 routing fix: real-document body-level sectPr → page geometry (twips→pt).
    assert_eq!(sec["page"]["width_pt"].as_f64(), Some(612.0));
    assert_eq!(sec["page"]["height_pt"].as_f64(), Some(792.0));
    assert_eq!(sec["margins_pt"]["top_pt"].as_f64(), Some(72.0));
    // header / footer text surfaces
    assert!(sec.get("headers").is_some(), "header must surface");
    assert!(sec.get("footers").is_some(), "footer must surface");
    let headers = sec["headers"].as_array().unwrap();
    assert_eq!(headers.len(), 1);
    let header_text: String = headers[0]["paragraphs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap_or(""))
        .collect();
    assert!(
        header_text.contains("Page 1 of 1"),
        "header text must surface, got {header_text:?}"
    );
}

/// `--detail feature` is an alias of `full` (same surface subtree).
#[test]
fn feature_detail_is_alias_of_full() {
    let (_, full_out, _) = run_stichos(&["inspect", &long_tables(), "--json", "--detail", "full"]);
    let (_, feat_out, _) =
        run_stichos(&["inspect", &long_tables(), "--json", "--detail", "feature"]);
    let full: serde_json::Value = serde_json::from_str(&full_out).unwrap();
    let feat: serde_json::Value = serde_json::from_str(&feat_out).unwrap();
    assert!(full.get("surface").is_some());
    assert_eq!(full["surface"], feat["surface"], "feature must alias full");
}

/// Table content surfaces as flat cell text (rows[][]). At the default cap the
/// whole table fits, so the row window is complete (offset 0, emitted == total).
#[test]
fn table_cell_text_surfaces() {
    let (code, stdout, stderr) =
        run_stichos(&["inspect", &long_tables(), "--json", "--detail", "full"]);
    assert_eq!(code, 0, "{stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let sections = v["surface"]["docx"]["sections"].as_array().unwrap();
    let tables = sections[0]["tables"].as_array().expect("table");
    assert_eq!(tables.len(), 1);
    let rows = tables[0]["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 70, "70-row grid");
    assert_eq!(rows[0].as_array().unwrap()[0].as_str(), Some("r0c0-alpha"));
    // full table → complete row window
    assert_eq!(tables[0]["rows_total"].as_u64(), Some(70));
    assert_eq!(tables[0]["rows_emitted"].as_u64(), Some(70));
    assert_eq!(tables[0]["rows_offset"].as_u64(), Some(0));
}

/// `--max-elements` caps emitted elements and flips `truncated`; `0` = unlimited.
/// The pagination unit is a paragraph OR a table row, so long-tables (2 paras +
/// 70 rows) has `elements_total == 72`, not 3.
#[test]
fn pagination_max_elements_caps_and_zero_is_unlimited() {
    // cap 2 of 72 elements → emitted 2, truncated true (window_end 2 < 72)
    let (_, out, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--max-elements",
        "2",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let pag = &v["surface"]["docx"]["pagination"];
    assert_eq!(pag["elements_emitted"].as_u64(), Some(2));
    assert_eq!(pag["elements_total"].as_u64(), Some(72));
    assert_eq!(pag["truncated"].as_bool(), Some(true));

    // cap 0 → unlimited: max_elements null, everything emitted, not truncated
    let (_, out0, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--max-elements",
        "0",
    ]);
    let v0: serde_json::Value = serde_json::from_str(&out0).unwrap();
    let pag0 = &v0["surface"]["docx"]["pagination"];
    assert!(
        pag0["max_elements"].is_null(),
        "max_elements 0 must mean unlimited (null)"
    );
    assert_eq!(pag0["elements_emitted"].as_u64(), Some(72));
    assert_eq!(pag0["truncated"].as_bool(), Some(false));
}

/// `--offset` skips elements (pagination cursor). long-tables has 72 elements;
/// offset 1 with the default cap 200 emits the last 71.
#[test]
fn pagination_offset_skips_elements() {
    let (_, out, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--offset",
        "1",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let pag = &v["surface"]["docx"]["pagination"];
    assert_eq!(pag["offset"].as_u64(), Some(1));
    assert_eq!(pag["elements_emitted"].as_u64(), Some(71));
    // offset 1 still leaves window_end (201) >= elements_total (72): the 71
    // elements emitted are the complete tail, so nothing is truncated.
    assert_eq!(pag["truncated"].as_bool(), Some(false));
}

/// B1 refinement #2 guard: `truncated` means "elements exist beyond the emission
/// window that were NOT emitted". An offset landing ON the last element emits it
/// and must report `truncated=false` (the old `elements_emitted < elements_total`
/// formula wrongly said `true` here: 1 < 72).
#[test]
fn pagination_offset_at_last_element_not_truncated() {
    // long-tables element 71 is the last (para1). offset 71, cap 2 → window
    // [71, 73): emits exactly element 71. window_end 73 >= total 72 → not
    // truncated, even though elements_emitted (1) < elements_total (72).
    let (_, out, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--offset",
        "71",
        "--max-elements",
        "2",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let pag = &v["surface"]["docx"]["pagination"];
    assert_eq!(pag["elements_emitted"].as_u64(), Some(1));
    assert_eq!(pag["elements_total"].as_u64(), Some(72));
    assert_eq!(
        pag["truncated"].as_bool(),
        Some(false),
        "offset on the last element must NOT report truncated"
    );
    // the emitted element is the trailing paragraph, not a table row
    let sections = v["surface"]["docx"]["sections"].as_array().unwrap();
    assert_eq!(sections[0]["paragraphs"].as_array().unwrap().len(), 1);
    assert_eq!(
        sections[0]["tables"].as_array().unwrap().len(),
        0,
        "no table rows in this window"
    );

    // offset fully beyond the end → nothing emitted, still not truncated
    let (_, out2, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--offset",
        "100",
    ]);
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    let pag2 = &v2["surface"]["docx"]["pagination"];
    assert_eq!(pag2["elements_emitted"].as_u64(), Some(0));
    assert_eq!(pag2["truncated"].as_bool(), Some(false));
}

/// B1 refinement #1 guard: a table straddling the window is emitted as the
/// in-window row slice and reports its honest row window
/// (`rows_offset` / `rows_emitted` / `rows_total`) so a paging caller can
/// reassemble. offset 5, cap 3 → window [5,8) = table rows 4,5,6.
#[test]
fn pagination_mid_table_slice_reports_row_window() {
    let (_, out, _) = run_stichos(&[
        "inspect",
        &long_tables(),
        "--json",
        "--detail",
        "full",
        "--offset",
        "5",
        "--max-elements",
        "3",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let pag = &v["surface"]["docx"]["pagination"];
    assert_eq!(pag["elements_emitted"].as_u64(), Some(3));
    assert_eq!(pag["truncated"].as_bool(), Some(true)); // window_end 8 < 72

    let sections = v["surface"]["docx"]["sections"].as_array().unwrap();
    let tables = sections[0]["tables"].as_array().expect("table slice");
    assert_eq!(tables.len(), 1);
    let t = &tables[0];
    assert_eq!(t["rows_total"].as_u64(), Some(70), "full table row count");
    assert_eq!(t["rows_emitted"].as_u64(), Some(3), "rows in this window");
    assert_eq!(
        t["rows_offset"].as_u64(),
        Some(4),
        "first emitted row index"
    );
    assert_eq!(t["rows"].as_array().unwrap().len(), 3);
    // no paragraphs in this window (all three elements are table rows)
    assert_eq!(sections[0]["paragraphs"].as_array().unwrap().len(), 0);
}

/// An invalid `--detail` refuses honestly: CLI-E-001 + exit 1 (never silent).
#[test]
fn invalid_detail_refuses_cli_e_001() {
    let (code, stdout, stderr) =
        run_stichos(&["inspect", &long_tables(), "--json", "--detail", "bogus"]);
    assert_eq!(code, 1, "invalid --detail must exit 1");
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("CLI-E-001"),
        "must emit CLI-E-001, got: {combined}"
    );
}

/// `--export <file>.json` writes the FULL (uncapped) surface to the file and
/// keeps stdout at summary + export metadata only (no surface).
#[test]
fn export_json_writes_uncapped_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let export_path = dir.path().join("out.json");
    let export_str = export_path.to_string_lossy().to_string();

    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        &headers_fields(),
        "--json",
        "--export",
        &export_str,
    ]);
    assert_eq!(code, 0, "export failed: {stderr}");

    // stdout: summary + export metadata, NO surface
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "stdout must carry summary only when exporting"
    );
    let export = v.get("export").expect("export metadata");
    assert_eq!(export["format"].as_str(), Some("json"));
    assert_eq!(export["path"].as_str(), Some(export_str.as_str()));
    assert_eq!(export["surface"].as_bool(), Some(true));

    // file: the full inspect result with an uncapped surface
    let file_content = std::fs::read_to_string(&export_path).expect("read export");
    let fv: serde_json::Value = serde_json::from_str(&file_content).expect("valid JSON file");
    let fpag = &fv["surface"]["docx"]["pagination"];
    assert!(
        fpag["max_elements"].is_null(),
        "export surface must be uncapped"
    );
    assert_eq!(fpag["truncated"].as_bool(), Some(false));
    assert!(fv["surface"]["docx"]["sections"].is_array());
    assert!(fv["surface"]["docx"]["core_properties"].is_object());
}

/// `--export <file>.csv` on a Word doc writes the long-form content CSV
/// (provenance comment + column header + rows + budget trailer).
#[test]
fn export_csv_writes_long_form_word_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let export_path = dir.path().join("out.csv");
    let export_str = export_path.to_string_lossy().to_string();

    let (code, stdout, stderr) =
        run_stichos(&["inspect", &headers_fields(), "--export", &export_str]);
    assert_eq!(code, 0, "export csv failed: {stderr}");

    let content = std::fs::read_to_string(&export_path).expect("read export");
    assert!(
        content.starts_with("# stichos inspect export"),
        "long-form CSV provenance comment, got: {:?}",
        &content[..content.len().min(60)]
    );
    assert!(
        content.contains("section,section_kind,element,element_index,row,col,style,text"),
        "column header row"
    );
    assert!(content.contains(",paragraph,"), "paragraph rows");
    assert!(
        content.contains("header_paragraph"),
        "header paragraph rows"
    );
    assert!(content.contains("# budget: rows_total="), "budget trailer");

    // stdout: summary + export metadata (csv), no surface
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(v.get("surface").is_none());
    let export = v.get("export").expect("export metadata");
    assert_eq!(export["format"].as_str(), Some("csv"));
    assert!(export["rows_total"].as_u64().unwrap() > 0);
    assert_eq!(export["truncated"].as_bool(), Some(false));
}

/// Build a minimal docx with one paragraph carrying a bold + colored run
/// (`<w:b/><w:color w:val="FF0000"/>`). The corpus docx files carry no
/// `w:color`/`w:b` in document.xml, so B1's "run props incl. color" acceptance
/// needs a synthetic fixture for the end-to-end surface check.
fn build_docx_with_colored_run() -> Vec<u8> {
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:rPr><w:b/><w:color w:val="FF0000"/><w:sz w:val="28"/></w:rPr><w:t>Red bold run</w:t></w:r></w:p></w:body></w:document>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        doc_rels.to_vec(),
    );

    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

/// Build a 3-section docx: two paragraph-level `w:pPr/w:sectPr` breaks
/// (ECMA-376 §17.2) + the trailing body-level `w:sectPr`. Per-section props
/// differ so the surface split is observable (s0 Letter + header/footer refs,
/// s1 landscape + 2 cols @ 720-twip space, s2 8460×11906 @ 1000 margins).
fn build_multisection_docx() -> Vec<u8> {
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>s0-para-a</w:t></w:r></w:p><w:p><w:pPr><w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/><w:headerReference w:type="default" r:id="rIdH1"/><w:footerReference w:type="default" r:id="rIdF1"/></w:sectPr></w:pPr><w:r><w:t>s0-para-b</w:t></w:r></w:p><w:p><w:r><w:t>s1-para-a</w:t></w:r></w:p><w:p><w:pPr><w:sectPr><w:pgSz w:w="15840" w:h="12240" w:orient="landscape"/><w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720" w:header="360" w:footer="360" w:gutter="0"/><w:cols w:num="2" w:space="720"/></w:sectPr></w:pPr><w:r><w:t>s1-para-b</w:t></w:r></w:p><w:p><w:r><w:t>s2-para-a</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="8460" w:h="11906"/><w:pgMar w:top="1000" w:right="1000" w:bottom="1000" w:left="1000" w:header="500" w:footer="500" w:gutter="0"/></w:sectPr></w:body></w:document>"#;
    let header_part = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:header xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Multi Header</w:t></w:r></w:p></w:header>"#;
    let footer_part = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footer xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>Multi Footer</w:t></w:r></w:p></w:footer>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/><Relationship Id="rIdF1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/></Relationships>"#;

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    parts.insert("word/header1.xml".to_string(), header_part.to_vec());
    parts.insert("word/footer1.xml".to_string(), footer_part.to_vec());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        doc_rels.to_vec(),
    );

    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

/// Multi-section documents surface ONE `sections[]` entry per section with
/// per-section page geometry / margins / columns and their OWN headers /
/// footers (B1 remainder — paragraph-level `w:pPr/w:sectPr` breaks used to
/// collapse to a single section). Pagination stays global across sections.
#[test]
fn multi_section_surface_per_section() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("multi.docx");
    std::fs::write(&path, build_multisection_docx()).expect("write fixture");

    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        path.to_str().unwrap(),
        "--json",
        "--detail",
        "full",
    ]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let sections = v["surface"]["docx"]["sections"]
        .as_array()
        .expect("sections");
    assert_eq!(sections.len(), 3, "2 paragraph breaks + body sectPr = 3");

    // s0: Letter portrait, 72 pt margins, header/footer from its break sectPr
    assert_eq!(sections[0]["page"]["width_pt"].as_f64(), Some(612.0));
    assert_eq!(sections[0]["page"]["height_pt"].as_f64(), Some(792.0));
    assert_eq!(sections[0]["margins_pt"]["top_pt"].as_f64(), Some(72.0));
    assert!(sections[0].get("orientation").is_none());
    let h0 = sections[0]["headers"].as_array().expect("s0 headers");
    assert_eq!(h0.len(), 1);
    assert_eq!(
        h0[0]["paragraphs"][0]["text"].as_str(),
        Some("Multi Header")
    );
    let f0 = sections[0]["footers"].as_array().expect("s0 footers");
    assert_eq!(
        f0[0]["paragraphs"][0]["text"].as_str(),
        Some("Multi Footer")
    );
    // the break paragraph stays in the section it terminates
    let p0: Vec<&str> = sections[0]["paragraphs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap())
        .collect();
    assert_eq!(p0, ["s0-para-a", "s0-para-b"]);

    // s1: landscape, 36 pt margins, 2 columns with 36 pt inter-column space
    assert_eq!(sections[1]["page"]["width_pt"].as_f64(), Some(792.0));
    assert_eq!(sections[1]["page"]["height_pt"].as_f64(), Some(612.0));
    assert_eq!(
        sections[1]["page"]["orientation"].as_str(),
        Some("landscape")
    );
    assert_eq!(sections[1]["margins_pt"]["left_pt"].as_f64(), Some(36.0));
    assert_eq!(sections[1]["columns"]["count"].as_u64(), Some(2));
    assert_eq!(
        sections[1]["columns"]["space_between_pt"].as_f64(),
        Some(36.0),
        "w:space=720 twips = 36 pt (audit §9.5 B1 regression pin)"
    );
    assert!(
        sections[1].get("headers").is_none(),
        "s1 has no header refs"
    );
    assert!(
        sections[1].get("footers").is_none(),
        "s1 has no footer refs"
    );

    // s2: closed by the trailing body-level sectPr
    assert_eq!(sections[2]["page"]["width_pt"].as_f64(), Some(423.0));
    assert_eq!(sections[2]["page"]["height_pt"].as_f64(), Some(595.3));
    assert_eq!(sections[2]["margins_pt"]["top_pt"].as_f64(), Some(50.0));
    assert_eq!(sections[2]["paragraphs"].as_array().unwrap().len(), 1);

    // unique ids + global pagination across sections (5 paragraphs total)
    assert_ne!(sections[0]["id"], sections[1]["id"]);
    assert_ne!(sections[1]["id"], sections[2]["id"]);
    let pag = &v["surface"]["docx"]["pagination"];
    assert_eq!(pag["elements_total"].as_u64(), Some(5));
    assert_eq!(pag["elements_emitted"].as_u64(), Some(5));
}

/// Single-section multi-column doc: `w:cols/@w:space` (twips) surfaces as
/// `space_between_pt` (÷20) and `@w:num` as `count` — the audit §9.5 B1
/// regression pin (pre-fix both were stuck at the 1-col / 12 pt defaults).
#[test]
fn cols_space_between_surfaces_from_w_space() {
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Two columns</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:cols w:num="2" w:space="720"/></w:sectPr></w:body></w:document>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cols.docx");
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        doc_rels.to_vec(),
    );
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    std::fs::write(&path, zip.finish().expect("finish zip").into_inner()).expect("write fixture");

    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        path.to_str().unwrap(),
        "--json",
        "--detail",
        "full",
    ]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let sections = v["surface"]["docx"]["sections"]
        .as_array()
        .expect("sections");
    assert_eq!(sections.len(), 1, "no breaks → one section");
    let cols = &sections[0]["columns"];
    assert_eq!(cols["count"].as_u64(), Some(2), "w:num=2");
    assert_eq!(
        cols["space_between_pt"].as_f64(),
        Some(36.0),
        "w:space=720 twips = 36 pt"
    );
}

/// Run properties — including color (B1 acceptance) — surface on the run.
#[test]
fn run_color_and_props_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("colored.docx");
    std::fs::write(&path, build_docx_with_colored_run()).expect("write fixture");

    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        path.to_str().unwrap(),
        "--json",
        "--detail",
        "full",
    ]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let sections = v["surface"]["docx"]["sections"]
        .as_array()
        .expect("sections");
    let paras = sections[0]["paragraphs"].as_array().expect("paragraphs");
    assert!(!paras.is_empty());
    let runs = paras[0]["runs"].as_array().expect("runs");
    assert!(!runs.is_empty());
    assert_eq!(runs[0]["text"].as_str(), Some("Red bold run"));
    assert_eq!(
        runs[0]["color"].as_str(),
        Some("FF0000"),
        "run color must surface verbatim"
    );
    assert_eq!(
        runs[0]["bold"].as_bool(),
        Some(true),
        "run bold must surface"
    );
    // w:sz is half-points: 28 → 14 pt
    assert_eq!(runs[0]["size_pt"].as_f64(), Some(14.0));
}

/// F1 (D2): `--detail full` emits a `comments[]` block on `surface.docx` —
/// author + text per w:comment, plus `date` / `initials` ONLY when the
/// package carries them (emit-what-is-set). The block is detail-full-only:
/// the default summary path emits no `surface` key at all (C14 discipline —
/// the summary stays small; comments grow the detail surface only).
#[test]
fn comments_surface_with_author_and_text() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("comments.docx");
    std::fs::write(&path, build_docx_with_comments()).expect("write fixture");

    // detail=full: the comments block surfaces author + text (+ date/initials).
    let (code, stdout, stderr) = run_stichos(&[
        "inspect",
        path.to_str().unwrap(),
        "--json",
        "--detail",
        "full",
    ]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let comments = v["surface"]["docx"]["comments"]
        .as_array()
        .expect("surface.docx.comments must be emitted for a docx with comments");
    assert_eq!(comments.len(), 2);

    // Comment 0 carries the full attribute set.
    let c0 = &comments[0];
    assert_eq!(c0["comment_id"].as_str(), Some("0"));
    assert_eq!(c0["author"].as_str(), Some("Probe Author"));
    assert_eq!(c0["text"].as_str(), Some("first comment text"));
    assert_eq!(c0["date"].as_str(), Some("2026-12-27T00:00:00Z"));
    assert_eq!(c0["initials"].as_str(), Some("PA"));
    assert!(
        c0["id"].as_str().is_some_and(|s| !s.is_empty()),
        "stable id"
    );

    // Comment 1 has no date/initials in the package → keys honestly absent.
    let c1 = &comments[1];
    assert_eq!(c1["comment_id"].as_str(), Some("1"));
    assert_eq!(c1["author"].as_str(), Some("Second Author"));
    assert_eq!(c1["text"].as_str(), Some("second comment text"));
    assert!(
        c1.get("date").is_none(),
        "absent w:date must not be fabricated"
    );
    assert!(
        c1.get("initials").is_none(),
        "absent w:initials must not be fabricated"
    );

    // The default summary path emits no surface (and thus no comments) —
    // the block is detail-full-only.
    let (code2, stdout2, stderr2) = run_stichos(&["inspect", path.to_str().unwrap(), "--json"]);
    assert_eq!(code2, 0, "inspect summary failed: {stderr2}");
    let v2: serde_json::Value = serde_json::from_str(&stdout2).expect("valid JSON");
    assert!(
        v2.get("surface").is_none(),
        "summary detail must not emit the comments surface"
    );
}

/// Build a minimal docx carrying two `w:comment`s in `word/comments.xml`:
/// comment 0 with author + initials + date, comment 1 with author only (the
/// emit-what-is-set pin). F1 (D2) surface test fixture.
fn build_docx_with_comments() -> Vec<u8> {
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>commented paragraph</w:t></w:r></w:p></w:body></w:document>"#;
    let comments_part = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Probe Author" w:initials="PA" w:date="2026-12-27T00:00:00Z"><w:p><w:r><w:t>first comment text</w:t></w:r></w:p></w:comment><w:comment w:id="1" w:author="Second Author"><w:p><w:r><w:t>second comment text</w:t></w:r></w:p></w:comment></w:comments>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let doc_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdC1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/></Relationships>"#;

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    parts.insert("word/comments.xml".to_string(), comments_part.to_vec());
    parts.insert(
        "word/_rels/document.xml.rels".to_string(),
        doc_rels.to_vec(),
    );

    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}
