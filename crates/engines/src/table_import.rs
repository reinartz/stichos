// SPDX-License-Identifier: MIT OR Apache-2.0
//! Tabular source import for creation (W2.1).
//!
//! Converts CSV and Markdown pipe tables into a `gp_core::ir::Spreadsheet`
//! with a header row, inferred per-column value types, and number formats.
//! The resulting IR is consumed by the native xlsx/ods creation paths — and
//! since A3 (workplan 2026-12-30) by the native pptx creation path too, which
//! renders the first sheet's grid (one slide per sheet) as a real DrawingML
//! table.
//!
//! Delimiter sniffing (A3): the `csv` source type sniffs comma vs tab from
//! the first non-empty line — tabs and no commas → tab-delimited — because
//! `--source-content` carries no extension and there is no `tsv` source type.
//! A comma anywhere on the first line pins the comma delimiter (embedded
//! tabs are then data). This applies uniformly to every route consuming
//! `parse_csv` (xlsx, ods, pptx).

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{ElementId, FreezePanes, Sheet, SheetCell, SheetRow, Spreadsheet};

/// Parse CSV bytes into a single-sheet `Spreadsheet`.
pub fn parse_csv(content: &[u8]) -> Result<Spreadsheet, Vec<Diagnostic>> {
    let text = std::str::from_utf8(content).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-020",
            Severity::Error,
            format!("CSV input is not valid UTF-8: {e}"),
        )]
    })?;
    let rows = parse_csv_rows(text, sniff_delimiter(text));
    if rows.is_empty() {
        return Err(vec![Diagnostic::new(
            "ENG-E-021",
            Severity::Error,
            "CSV input is empty".to_string(),
        )]);
    }
    Ok(spreadsheet_from_rows(vec![("Sheet1".to_string(), rows)]))
}

/// Parse Markdown pipe tables into a `Spreadsheet` (one sheet per table).
pub fn parse_markdown_table(content: &[u8]) -> Result<Spreadsheet, Vec<Diagnostic>> {
    let text = std::str::from_utf8(content).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-020",
            Severity::Error,
            format!("markdown-table input is not valid UTF-8: {e}"),
        )]
    })?;
    let tables = parse_pipe_tables(text);
    if tables.is_empty() {
        return Err(vec![Diagnostic::new(
            "ENG-E-021",
            Severity::Error,
            "markdown-table input contains no pipe tables".to_string(),
        )]);
    }
    let sheets = tables
        .into_iter()
        .enumerate()
        .map(|(i, rows)| (format!("Table{}", i + 1), rows))
        .collect();
    Ok(spreadsheet_from_rows(sheets))
}

/// Build a spreadsheet IR from named row matrices.
fn spreadsheet_from_rows(sheets: Vec<(String, Vec<Vec<String>>)>) -> Spreadsheet {
    let mut out_sheets = Vec::new();
    for (sheet_idx, (name, rows)) in sheets.into_iter().enumerate() {
        let column_formats = infer_column_formats(&rows);
        let mut sheet_rows = Vec::new();
        for (row_idx, row) in rows.into_iter().enumerate() {
            let mut cells = Vec::new();
            for (col_idx, value) in row.into_iter().enumerate() {
                if value.is_empty() {
                    continue;
                }
                let style_name = if row_idx == 0 {
                    Some("header".to_string())
                } else {
                    None
                };
                let number_format = if row_idx == 0 {
                    None
                } else {
                    column_formats.get(col_idx).cloned().flatten()
                };
                cells.push(SheetCell {
                    id: ElementId::derive(
                        "cell",
                        &[
                            &format!("sheet:{sheet_idx}"),
                            &format!("row:{row_idx}"),
                            &format!("col:{col_idx}"),
                        ],
                        &value,
                    ),
                    row: row_idx,
                    col: col_idx,
                    value: Some(value),
                    formula: None,
                    cached_value: None,
                    style_name,
                    number_format,
                    rich: None,
                    style: None,
                    data_type: None,
                    typed_value: None,
                });
            }
            if !cells.is_empty() {
                sheet_rows.push(SheetRow {
                    id: ElementId::derive("row", &[&format!("sheet:{sheet_idx}")], &row_idx),
                    cells,
                    height: None,
                    hidden: None,
                });
            }
        }
        out_sheets.push(Sheet {
            id: ElementId::derive("sheet", &["import"], &name),
            name,
            rows: sheet_rows,
            merged_ranges: Vec::new(),
            header_row: Some(0),
            footer_row: None,
            hyperlinks: Vec::new(),
            column_dimensions: Vec::new(),
            row_dimensions: Vec::new(),
            freeze_panes: Some(FreezePanes {
                x_split: None,
                y_split: Some(1),
                active_pane: Some("bottomLeft".to_string()),
                top_left_cell: Some("A2".to_string()),
                active_cell: None,
                pane: None,
            }),
            sheet_views: Vec::new(),
            auto_filter: None,
            conditional_formats: Vec::new(),
            data_validations: Vec::new(),
            tables: Vec::new(),
            protection: None,
            page_setup: None,
            header_footer: None,
            comments: vec![],
            state: None,
            tab_color: None,
        });
    }

    Spreadsheet {
        ir_version: gp_core::ir::IR_VERSION.to_string(),
        ir_version_migration: None,
        sheets: out_sheets,
        defined_names: Vec::new(),
        // C2: CSV/markdown-table imports carry no docProps/core.xml source —
        // an honest null (the native create_xlsx path fills properties from
        // the CLI flags instead).
        properties: None,
        // F3a (gap X2): CSV/markdown-table imports carry no charts/images —
        // honest empties.
        charts: Vec::new(),
        orphan_charts: Vec::new(),
        images: Vec::new(),
    }
}

/// Infer a number format for each column from its data rows (header excluded).
fn infer_column_formats(rows: &[Vec<String>]) -> Vec<Option<String>> {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut formats = Vec::with_capacity(width);
    for col in 0..width {
        let values: Vec<&str> = rows
            .iter()
            .skip(1)
            .filter_map(|r| r.get(col))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        formats.push(infer_format(&values));
    }
    formats
}

fn infer_format(values: &[&str]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    if values.iter().all(|v| is_integer(v)) {
        return Some("0".to_string());
    }
    if values.iter().all(|v| is_percent(v)) {
        return Some("0.00%".to_string());
    }
    if values.iter().all(|v| is_number(v)) {
        return Some("0.00".to_string());
    }
    if values.iter().all(|v| is_iso_date(v)) {
        return Some("yyyy-mm-dd".to_string());
    }
    None
}

fn is_integer(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.chars()
            .enumerate()
            .all(|(i, c)| c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+')))
        && t.parse::<i64>().is_ok()
}

fn is_number(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && t.parse::<f64>().is_ok()
        && t.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
}

fn is_percent(s: &str) -> bool {
    s.trim().strip_suffix('%').is_some_and(is_number)
}

fn is_iso_date(s: &str) -> bool {
    let t = s.trim();
    let bytes = t.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..].iter().all(u8::is_ascii_digit)
}

/// Sniff the field delimiter from the first non-empty line: a tab on that
/// line with no comma selects the tab delimiter (TSV); anything else stays
/// comma (RFC 4180).  One-line content sniff — `--source-content` carries no
/// extension and the CLI has no `tsv` source type.
fn sniff_delimiter(text: &str) -> char {
    let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    if first_line.contains('\t') && !first_line.contains(',') {
        '\t'
    } else {
        ','
    }
}

/// Minimal RFC 4180 CSV parser (quoted fields, doubled quotes, CRLF).
/// `delim` is the field separator (`sniff_delimiter` picks `,` or `\t`).
fn parse_csv_rows(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => in_quotes = true,
                c if c == delim => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    // Drop trailing fully-empty rows.
    while rows
        .last()
        .is_some_and(|r| r.iter().all(|f| f.trim().is_empty()))
    {
        rows.pop();
    }
    rows
}

/// Extract all Markdown pipe tables (header + data rows, separator dropped).
fn parse_pipe_tables(text: &str) -> Vec<Vec<Vec<String>>> {
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut current: Vec<Vec<String>> = Vec::new();

    for line in text.lines() {
        let trimmed = line.trim();
        let is_row = trimmed.starts_with('|') && trimmed.contains('|');
        if !is_row {
            if current.len() >= 2 {
                tables.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            continue;
        }
        let cells = split_pipe_row(trimmed);
        if is_separator_row(&cells) {
            continue;
        }
        current.push(cells);
    }
    if current.len() >= 2 {
        tables.push(current);
    }
    tables
}

fn split_pipe_row(line: &str) -> Vec<String> {
    let mut s = line;
    if let Some(stripped) = s.strip_prefix('|') {
        s = stripped;
    }
    if let Some(stripped) = s.strip_suffix('|') {
        s = stripped;
    }
    s.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| matches!(ch, '-' | ':' | ' ')) && t.contains('-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_header_types_and_formats() {
        let ss =
            parse_csv(b"name,age,score,when\nAda,36,91.5,2026-01-02\nBob,41,88.0,2026-02-03\n")
                .unwrap();
        assert_eq!(ss.sheets.len(), 1);
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.header_row, Some(0));
        let header = &sheet.rows[0];
        assert_eq!(header.cells[0].value.as_deref(), Some("name"));
        assert_eq!(header.cells[0].style_name.as_deref(), Some("header"));
        // age -> integer, score -> 2dp, when -> date
        assert_eq!(sheet.rows[1].cells[1].number_format.as_deref(), Some("0"));
        assert_eq!(
            sheet.rows[1].cells[2].number_format.as_deref(),
            Some("0.00")
        );
        assert_eq!(
            sheet.rows[1].cells[3].number_format.as_deref(),
            Some("yyyy-mm-dd")
        );
    }

    #[test]
    fn csv_quoted_fields_and_crlf() {
        let ss = parse_csv(b"a,b\r\n\"x,y\",\"he said \"\"hi\"\"\"\r\n").unwrap();
        let row = &ss.sheets[0].rows[1];
        assert_eq!(row.cells[0].value.as_deref(), Some("x,y"));
        assert_eq!(row.cells[1].value.as_deref(), Some("he said \"hi\""));
    }

    // A3 (workplan 2026-12-30): the csv source type sniffs the delimiter from
    // the first line — tabs and no commas → tab-delimited.  Without the sniff
    // a TSV source silently collapsed to a single column with embedded tabs
    // (the same silent-mis-parse class the pptx create route fixes).

    #[test]
    fn tsv_delimiter_sniffed_from_first_line() {
        let ss = parse_csv(b"name\tscore\nalice\t42\nbob\t17\n").unwrap();
        assert_eq!(ss.sheets.len(), 1);
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.rows[0].cells[0].value.as_deref(), Some("name"));
        assert_eq!(sheet.rows[0].cells[1].value.as_deref(), Some("score"));
        assert_eq!(sheet.rows[1].cells[0].value.as_deref(), Some("alice"));
        assert_eq!(sheet.rows[1].cells[1].value.as_deref(), Some("42"));
    }

    #[test]
    fn csv_with_tabs_in_a_field_stays_comma_delimited() {
        // A comma on the first line pins the delimiter: embedded tabs are data.
        let ss = parse_csv(b"a,b\tc\nx\ty,z\n").unwrap();
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.rows[0].cells[0].value.as_deref(), Some("a"));
        assert_eq!(sheet.rows[0].cells[1].value.as_deref(), Some("b\tc"));
        assert_eq!(sheet.rows[1].cells[0].value.as_deref(), Some("x\ty"));
        assert_eq!(sheet.rows[1].cells[1].value.as_deref(), Some("z"));
    }

    #[test]
    fn tsv_quoted_field_with_tab_survives() {
        let ss = parse_csv(b"a\tb\n\"x\ty\"\tz\n").unwrap();
        let row = &ss.sheets[0].rows[1];
        assert_eq!(row.cells[0].value.as_deref(), Some("x\ty"));
        assert_eq!(row.cells[1].value.as_deref(), Some("z"));
    }

    #[test]
    fn markdown_table_multiple_tables() {
        let md = b"intro\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n| c | d |\n| - | - |\n| 3 | 4 |\n";
        let ss = parse_markdown_table(md).unwrap();
        assert_eq!(ss.sheets.len(), 2);
        assert_eq!(ss.sheets[0].name, "Table1");
        assert_eq!(ss.sheets[1].name, "Table2");
        assert_eq!(ss.sheets[0].rows[1].cells[0].value.as_deref(), Some("1"));
        assert_eq!(ss.sheets[1].rows[1].cells[1].value.as_deref(), Some("4"));
    }

    #[test]
    fn markdown_table_without_table_errors() {
        assert!(parse_markdown_table(b"no table here").is_err());
    }

    #[test]
    fn percent_inference() {
        let ss = parse_csv(b"rate\n12%\n3.5%\n").unwrap();
        assert_eq!(
            ss.sheets[0].rows[1].cells[0].number_format.as_deref(),
            Some("0.00%")
        );
    }
}
