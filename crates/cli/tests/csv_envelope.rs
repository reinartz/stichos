// SPDX-License-Identifier: MIT OR Apache-2.0
//! R26.5-7: `inspect --output-format csv|tsv` must apply the same C14
//! context-budget discipline as the JSON path: rows are capped and the
//! output carries budget metadata (`# budget: rows_total=… rows_emitted=…
//! truncated=…`) as a trailing comment line.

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

fn build_xlsx(row_count: usize) -> Vec<u8> {
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let workbook = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let workbook_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;

    let mut sheet = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
    );
    for r in 1..=row_count {
        sheet.push_str(&format!(
            r#"<row r="{r}"><c r="A{r}" t="inlineStr"><is><t>row{r}</t></is></c></row>"#
        ));
    }
    sheet.push_str("</sheetData></worksheet>");

    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("xl/workbook.xml".to_string(), workbook.to_vec());
    parts.insert(
        "xl/_rels/workbook.xml.rels".to_string(),
        workbook_rels.to_vec(),
    );
    parts.insert("xl/worksheets/sheet1.xml".to_string(), sheet.into_bytes());

    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

/// Tiny document: every row is emitted, metadata says truncated=false.
#[test]
fn csv_export_small_file_is_complete_with_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("small.xlsx");
    std::fs::write(&path, build_xlsx(5)).expect("write fixture");

    let (code, stdout, stderr) =
        run_stichos(&["inspect", path.to_str().unwrap(), "--output-format", "csv"]);
    assert_eq!(code, 0, "inspect csv failed: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    // header comment + 5 data rows + budget line
    assert_eq!(lines[0], "// Sheet: Data");
    assert_eq!(lines[1], "row1");
    assert_eq!(lines[5], "row5");
    assert_eq!(lines.len(), 7);
    assert_eq!(
        lines.last().unwrap(),
        &"# budget: rows_total=5 rows_emitted=5 truncated=false"
    );
}

/// Large document (cap is MAX_TABULAR_ROWS = 1000): rows are truncated and
/// the metadata line reports the true total.
#[test]
fn csv_export_large_file_is_truncated_with_metadata() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("big.xlsx");
    std::fs::write(&path, build_xlsx(1200)).expect("write fixture");

    let (code, stdout, stderr) =
        run_stichos(&["inspect", path.to_str().unwrap(), "--output-format", "csv"]);
    assert_eq!(code, 0, "inspect csv failed: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    // header comment + 1000 data rows + budget line
    assert_eq!(lines.len(), 1002, "unexpected line count: {}", lines.len());
    let budget = lines.last().unwrap();
    assert!(budget.starts_with("# budget: "), "{budget}");
    assert!(budget.contains("rows_total=1200"), "{budget}");
    assert!(budget.contains("rows_emitted=1000"), "{budget}");
    assert!(budget.contains("truncated=true"), "{budget}");
}

/// Non-tabular document (docx): export no longer fails silently — the
/// metadata line with rows_total=0 is still emitted.
#[test]
fn csv_export_non_tabular_reports_zero_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A minimal zip that parses as docx with one paragraph.
    let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>hi</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
    let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#;
    let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    parts.insert("[Content_Types].xml".to_string(), content_types.to_vec());
    parts.insert("_rels/.rels".to_string(), root_rels.to_vec());
    parts.insert("word/document.xml".to_string(), document.to_vec());
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (uri, data) in &parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    let path = dir.path().join("plain.docx");
    std::fs::write(&path, zip.finish().expect("finish zip").into_inner()).expect("write fixture");

    let (code, stdout, stderr) =
        run_stichos(&["inspect", path.to_str().unwrap(), "--output-format", "csv"]);
    assert_eq!(code, 0, "inspect csv failed: {stderr}");
    assert_eq!(
        stdout,
        "# budget: rows_total=0 rows_emitted=0 truncated=false\n"
    );
}
