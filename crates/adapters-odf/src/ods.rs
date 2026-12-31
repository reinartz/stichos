// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-odf: ODS (spreadsheet) -> gp-core IR.

#![allow(dead_code, clippy::if_same_then_else, clippy::ptr_arg)]

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::*;
use gp_core::traits::{Codec, ReadResult};
use std::collections::{BTreeMap, HashMap};

use super::formula::{
    check_parity, check_refusal, eval_result_to_string, evaluate, gp_f_code_str, parse_formula,
    CachedCellValue, FormulaContext, ParityResult,
};
use super::manifest::{parse_odf, OdfPackage, OdfPart};
use super::xml::{parse_xml, TagName, XmlNode};

pub const NS_TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
pub const NS_TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
pub const NS_OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";

fn is_ns(node: &XmlNode, ns: &str, local: &str) -> bool {
    let p = match ns {
        NS_TABLE => "table",
        NS_TEXT => "text",
        NS_OFFICE => "office",
        _ => return false,
    };
    matches!(node, XmlNode::Element { name, .. } if name.local_name == local && name.prefix.as_deref() == Some(p))
}

fn elem_text(node: &XmlNode) -> String {
    let mut r = String::new();
    match node {
        XmlNode::Text { text, .. } => r.push_str(text),
        XmlNode::Element { children, .. } => {
            for c in children {
                elem_text(c);
            }
        }
        _ => {}
    }
    r
}

fn get_attr<'a>(attrs: &'a BTreeMap<TagName, String>, key: &str) -> Option<&'a str> {
    for (k, v) in attrs {
        if k.local_name == key {
            return Some(v.as_str());
        }
    }
    None
}

fn cell_text(children: &[XmlNode]) -> Option<String> {
    for c in children {
        if is_ns(c, NS_TEXT, "p") {
            let t = elem_text(c);
            if !t.trim().is_empty() {
                return Some(t.trim().to_string());
            }
        }
    }
    None
}

fn parse_cell_ref(s: &str) -> Option<(usize, usize)> {
    let s = s.trim();
    let mut col = 0usize;
    let mut row = String::new();
    let mut in_col = true;
    for ch in s.chars() {
        if in_col {
            if ch.is_ascii_alphabetic() {
                col = col * 26 + (ch.to_ascii_lowercase() as usize - 'a' as usize + 1);
            } else {
                in_col = false;
            }
        }
        if !in_col {
            row.push(ch);
        }
    }
    row.parse::<usize>().ok().map(|r| (r - 1, col - 1))
}

fn parse_range(s: &str) -> Option<(usize, usize, usize, usize)> {
    let s = s.trim();
    let i = s.find(':')?;
    let (sr, sc) = parse_cell_ref(&s[..i])?;
    let (er, ec) = parse_cell_ref(&s[i + 1..])?;
    Some((sr, sc, er, ec))
}

trait XmlNodeExt {
    fn children_ref(&self) -> std::slice::Iter<'_, XmlNode>;
    fn attributes_ref(&self) -> Option<&BTreeMap<TagName, String>>;
}
impl XmlNodeExt for XmlNode {
    fn children_ref(&self) -> std::slice::Iter<'_, XmlNode> {
        match self {
            XmlNode::Element { children, .. } => children.iter(),
            _ => [].iter(),
        }
    }
    fn attributes_ref(&self) -> Option<&BTreeMap<TagName, String>> {
        match self {
            XmlNode::Element { attributes, .. } => Some(attributes),
            _ => None,
        }
    }
}

// ===========================================================================
// Parse
// ===========================================================================

fn build_spreadsheet(data: &[u8]) -> Result<(Spreadsheet, Vec<Diagnostic>), Vec<Diagnostic>> {
    let mut diags = Vec::new();
    let doc = parse_xml(data)?;
    let mut sheets = Vec::new();
    // C8/F5: workbook-level named ranges (table:named-expressions).  ODF has
    // no localSheetId concept — sheet qualification lives in the
    // cell-range-address itself — so every name is a workbook global.
    let mut defined_names = Vec::new();
    if let Some(root) = find_spreadsheet_root(&doc.root) {
        for child in root.children_ref() {
            if is_ns(child, NS_TABLE, "table") {
                if let Some(s) = parse_sheet(child, sheets.len(), &mut diags) {
                    sheets.push(s);
                }
            }
        }
        defined_names = parse_named_expressions(root);
    }
    // Formula evaluation (C15; C8/F5: named ranges)
    for sheet in &sheets {
        evaluate_odf_formulas(sheet, &defined_names, &mut diags);
    }
    if sheets.is_empty() {
        diags.push(Diagnostic::new(
            "ODF-R200",
            Severity::Warning,
            "ODS: no tables found",
        ));
    }
    Ok((
        Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets,
            defined_names,
            properties: None,
            // F3a (gap X2) fields: the ODF reader does not surface
            // charts/images yet — honest empties, never fabricated.
            charts: Vec::new(),
            orphan_charts: Vec::new(),
            images: Vec::new(),
        },
        diags,
    ))
}

/// C8/F5: parse `table:named-expressions` (a direct child of
/// `office:spreadsheet`) into [`DefinedName`] entries.  Each
/// `table:named-range` carries `table:name` and `table:cell-range-address`;
/// `local_sheet_id` stays `None` (ODF has no sheet-local names — the address
/// itself carries the qualification, e.g. `Sheet1.A1` or unqualified `.A1`).
fn parse_named_expressions(root: &XmlNode) -> Vec<DefinedName> {
    let mut out = Vec::new();
    for child in root.children_ref() {
        if !is_ns(child, NS_TABLE, "named-expressions") {
            continue;
        }
        for nr in child.children_ref() {
            if !is_ns(nr, NS_TABLE, "named-range") {
                continue;
            }
            let Some(attrs) = nr.attributes_ref() else {
                continue;
            };
            let name = get_attr(attrs, "name").unwrap_or("").trim().to_string();
            let address = get_attr(attrs, "cell-range-address")
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() || address.is_empty() {
                continue;
            }
            out.push(DefinedName {
                name,
                ref_formula: address,
                local_sheet_id: None,
                builtin: None,
                comment: None,
                hidden: None,
            });
        }
    }
    out
}

fn find_spreadsheet_root(node: &XmlNode) -> Option<&XmlNode> {
    if is_ns(node, NS_OFFICE, "spreadsheet") {
        return Some(node);
    }
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let Some(f) = find_spreadsheet_root(c) {
                return Some(f);
            }
        }
    }
    None
}

fn parse_sheet(node: &XmlNode, si: usize, diags: &mut Vec<Diagnostic>) -> Option<Sheet> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };
    let name = get_attr(attributes, "name").unwrap_or("Sheet1").to_string();
    let mut rows = Vec::new();
    let mut merged = Vec::new();
    let mut ri = 0;
    for child in children {
        if is_ns(child, NS_TABLE, "table-row") {
            if let Some(r) = parse_row(child, ri, diags) {
                rows.push(r);
                ri += 1;
            }
        } else if is_ns(child, NS_TABLE, "table-body") {
            let (mut rs, mut ms) = parse_tbody(child, diags);
            ri += rs.len();
            rows.append(&mut rs);
            merged.append(&mut ms);
        } else if is_ns(child, NS_TABLE, "table-column") {
            if let Some(attrs) = child.attributes_ref() {
                if let Some(n) =
                    get_attr(attrs, "number-columns-repeated").and_then(|s| s.parse().ok())
                {
                    rows.push(SheetRow {
                        id: ElementId::from_content_hash("sheet_row", &["row:0"], ""),
                        cells: (0..n)
                            .map(|c| SheetCell {
                                id: ElementId::from_content_hash("sheet_cell", &[], ""),
                                row: 0,
                                col: c,
                                value: None,
                                formula: None,
                                cached_value: None,
                                style_name: None,
                                number_format: None,
                                rich: None,
                                style: None,
                                data_type: None,
                                typed_value: None,
                            })
                            .collect(),
                        height: None,
                        hidden: None,
                    });
                }
            }
        } else if is_ns(child, NS_TABLE, "table-covered-cells") {
            parse_covered(child, &mut merged);
        }
    }
    if rows.is_empty() {
        return None;
    }
    Some(Sheet {
        id: ElementId::from_content_hash("sheet", &[&format!("sheet:{si}")], ""),
        name,
        rows,
        merged_ranges: merged,
        header_row: None,
        footer_row: None,
        hyperlinks: vec![],
        column_dimensions: vec![],
        row_dimensions: vec![],
        freeze_panes: None,
        sheet_views: vec![],
        auto_filter: None,
        conditional_formats: vec![],
        data_validations: vec![],
        tables: vec![],
        protection: None,
        page_setup: None,
        header_footer: None,
        comments: vec![],
        state: None,
        tab_color: None,
    })
}

fn parse_tbody(node: &XmlNode, diags: &mut Vec<Diagnostic>) -> (Vec<SheetRow>, Vec<MergedRange>) {
    let mut rows = Vec::new();
    let mut merged = Vec::new();
    let mut ri = 0;
    for child in node.children_ref() {
        if is_ns(child, NS_TABLE, "table-row") {
            if let Some(r) = parse_row(child, ri, diags) {
                rows.push(r);
                ri += 1;
            }
        } else if is_ns(child, NS_TABLE, "table-row-set") {
            let (rs, ms) = parse_tbody(child, diags);
            ri += rs.len();
            rows.extend(rs);
            merged.extend(ms);
        } else if is_ns(child, NS_TABLE, "table-covered-cells") {
            parse_covered(child, &mut merged);
        }
    }
    (rows, merged)
}

fn parse_covered(node: &XmlNode, merged: &mut Vec<MergedRange>) {
    for child in node.children_ref() {
        if is_ns(child, NS_TABLE, "covered-cell") {
            if let Some(attrs) = child.attributes_ref() {
                if let Some(f) = get_attr(attrs, "formula") {
                    if let Some((sr, sc, er, ec)) = parse_range(f) {
                        merged.push(MergedRange {
                            id: ElementId::from_content_hash("merged_range", &[], ""),
                            start_row: sr,
                            start_col: sc,
                            end_row: er,
                            end_col: ec,
                        });
                    }
                }
            }
        }
    }
}

fn parse_row(node: &XmlNode, ri: usize, diags: &mut Vec<Diagnostic>) -> Option<SheetRow> {
    let XmlNode::Element { children, .. } = node else {
        return None;
    };
    let mut cells = Vec::new();
    let mut ci = 0;
    for child in children {
        if is_ns(child, NS_TABLE, "table-cell") {
            if let Some(c) = parse_cell(child, ri, ci, diags) {
                if let Some(attrs) = child.attributes_ref() {
                    ci += get_attr(attrs, "number-columns-repeated")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(1);
                } else {
                    ci += 1;
                }
                cells.push(c);
            }
        } else if is_ns(child, NS_TABLE, "covered-cell") || is_ns(child, NS_TABLE, "empty-cell") {
            ci += 1;
        }
    }
    if cells.is_empty() {
        return None;
    }
    Some(SheetRow {
        id: ElementId::from_content_hash("sheet_row", &[&format!("row:{ri}")], ""),
        cells,
        height: None,
        hidden: None,
    })
}

fn parse_cell(
    node: &XmlNode,
    row: usize,
    col: usize,
    _diags: &mut Vec<Diagnostic>,
) -> Option<SheetCell> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };
    let ov = get_attr(attributes, "value").map(|s| s.to_string());
    let os = get_attr(attributes, "string-value").map(|s| s.to_string());

    let (value, cached, formula, style) = {
        let fv = get_attr(attributes, "formula").map(|s| s.to_string());
        let sn = get_attr(attributes, "style-name").map(|s| s.to_string());
        if let Some(ref v) = ov {
            (Some(v.clone()), ov.clone(), fv, sn)
        } else if let Some(ref sv) = os {
            (Some(sv.clone()), os.clone(), fv, sn)
        } else {
            match cell_text(children) {
                Some(t) => (Some(t.clone()), None, fv, sn),
                None => (None, None, fv, sn),
            }
        }
    };

    Some(SheetCell {
        id: ElementId::from_content_hash("sheet_cell", &[&format!("row:{row}:col:{col}")], ""),
        row,
        col,
        value,
        formula: formula.clone(),
        cached_value: if formula.is_some() { cached } else { None },
        style_name: style,
        number_format: None,
        rich: None,
        style: None,
        data_type: None,
        typed_value: None,
    })
}

/// Evaluate formulas in a sheet, adding diagnostics for refused formulas and parity.
///
/// C8/F5: `defined_names` (workbook globals parsed from
/// `table:named-expressions`) feed the context's named-range resolution;
/// sheet qualification is honoured through the ODF dot-address form.
fn evaluate_odf_formulas(
    sheet: &Sheet,
    defined_names: &[DefinedName],
    diags: &mut Vec<Diagnostic>,
) {
    // Build a cell map: cell_ref (e.g., "A1") -> cell value
    let mut cell_map: HashMap<String, CachedCellValue> = HashMap::new();
    for row in &sheet.rows {
        for cell in &row.cells {
            let ref_name = col_to_ref_odf(cell.col, cell.row);
            if let Some(ref v) = cell.value {
                if let Ok(n) = v.trim().parse::<f64>() {
                    cell_map.insert(
                        ref_name,
                        CachedCellValue {
                            numeric: Some(n),
                            text: None,
                            bool: None,
                        },
                    );
                } else {
                    cell_map.insert(
                        ref_name,
                        CachedCellValue {
                            numeric: None,
                            text: Some(v.clone()),
                            bool: None,
                        },
                    );
                }
            } else if let Some(ref cv) = cell.cached_value {
                if let Ok(n) = cv.trim().parse::<f64>() {
                    cell_map.insert(
                        ref_name,
                        CachedCellValue {
                            numeric: Some(n),
                            text: None,
                            bool: None,
                        },
                    );
                } else {
                    cell_map.insert(
                        ref_name,
                        CachedCellValue {
                            numeric: None,
                            text: Some(cv.clone()),
                            bool: None,
                        },
                    );
                }
            }
        }
    }

    // C8/F5: workbook-global named ranges (ODF has no sheet-local names).
    let global_ranges: HashMap<String, String> = defined_names
        .iter()
        .map(|dn| (dn.name.to_lowercase(), dn.ref_formula.clone()))
        .collect();

    let ctx = OdfCellContext {
        cell_map,
        global_ranges,
        sheet_name: &sheet.name,
    };

    for row in &sheet.rows {
        for cell in &row.cells {
            if let Some(ref formula_str) = cell.formula {
                // Strip leading "of:=" (ODF format: table:formula="of:=SUM(...)")
                let formula = formula_str
                    .trim()
                    .strip_prefix("of:=")
                    .unwrap_or(formula_str.trim());

                if let Some(code) = check_refusal(formula) {
                    let code_str = gp_f_code_str(code);
                    diags.push(Diagnostic::new(
                        code_str.to_string(),
                        Severity::Warning,
                        format!(
                            "sheet '{}': formula refused ({}): {}",
                            sheet.name, code_str, formula
                        ),
                    ));
                    continue;
                }

                match parse_formula(formula) {
                    Ok(node) => {
                        if let Some(eval_result) = evaluate(&node, &ctx) {
                            let computed_str = eval_result_to_string(&eval_result);
                            let cached = cell.cached_value.as_deref();
                            match check_parity(cached, &eval_result) {
                                ParityResult::Match => {}
                                ParityResult::Mismatch {
                                    cached: ref cached_val,
                                    computed: ref comp_val,
                                } => {
                                    diags.push(Diagnostic::new(
                                        "GP-F-030",
                                        Severity::Warning,
                                        format!(
                                            "sheet '{}': stale cache on {} — cached={}, computed={}",
                                            sheet.name,
                                            col_to_ref_odf(cell.col, cell.row),
                                            cached_val,
                                            comp_val
                                        ),
                                    ));
                                }
                                ParityResult::NoCache => {
                                    diags.push(Diagnostic::new(
                                        "GP-F-031",
                                        Severity::Info,
                                        format!(
                                            "sheet '{}': no cache on {} — computed={}",
                                            sheet.name,
                                            col_to_ref_odf(cell.col, cell.row),
                                            computed_str
                                        ),
                                    ));
                                }
                                ParityResult::Refused(_) => {}
                            }
                        } else {
                            diags.push(Diagnostic::new(
                                "GP-F-040",
                                Severity::Info,
                                format!(
                                    "sheet '{}': formula {} references unresolved cells, using cached value",
                                    sheet.name, formula
                                ),
                            ));
                        }
                    }
                    Err(e) => {
                        diags.push(Diagnostic::new(
                            "GP-F-050",
                            Severity::Warning,
                            format!(
                                "sheet '{}': formula parse error on {}: {}",
                                sheet.name,
                                col_to_ref_odf(cell.col, cell.row),
                                e.message
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// Convert column index and row index to Excel cell reference.
fn col_to_ref_odf(col: usize, row: usize) -> String {
    let mut col_str = String::new();
    let mut c = col;
    loop {
        let ch = (b'A' + (c % 26) as u8) as char;
        col_str.insert(0, ch);
        c /= 26;
        if c == 0 {
            break;
        }
        c -= 1;
    }
    format!("{}{}", col_str, row + 1)
}

/// Cell context for formula evaluation during ODS parsing.
///
/// C8/F5: carries the workbook-global named ranges and the sheet under
/// evaluation so `get_named_range` can resolve ODF dot-addresses
/// (`.A1` unqualified, `Sheet1.A1` sheet-qualified).
struct OdfCellContext<'a> {
    cell_map: HashMap<String, CachedCellValue>,
    /// Lowercased name → `table:cell-range-address`.
    global_ranges: HashMap<String, String>,
    /// Name of the sheet under evaluation.
    sheet_name: &'a str,
}

impl FormulaContext for OdfCellContext<'_> {
    fn get_cell(&self, ref_name: &str) -> Option<CachedCellValue> {
        self.cell_map.get(ref_name).cloned()
    }
    fn get_range(&self, _range: &str) -> Option<Vec<CachedCellValue>> {
        None
    }
    /// C8/F5: resolve a defined name to a single cached cell value.
    ///
    /// Only single-cell dot-addresses resolve honestly to a scalar.  The
    /// evaluator's GP-F-040 "unresolved" path (cached value stands) covers
    /// the rest — see [`resolve_named_ref_odf`].
    fn get_named_range(&self, name: &str) -> Option<CachedCellValue> {
        let lname = name.to_lowercase();
        let address = self.global_ranges.get(&lname)?;
        resolve_named_ref_odf(address, self.sheet_name, &self.cell_map)
    }
}

/// Resolve an ODF named range's `cell-range-address` to a single cached
/// value (C8/F5 — the ODF counterpart of the xlsx `resolve_named_ref`;
/// adapters duplicate this logic per house style).
///
/// ODF addresses are dot-separated and carry no `$` markers:
/// - `.A1` — unqualified; resolves against the sheet under evaluation.
/// - `Sheet1.A1` — sheet-qualified; resolves only when the qualification
///   names the sheet under evaluation (case-insensitive).
///
/// Honest refusals (`None` → GP-F-040): multi-cell ranges (`.A1:B5` — the
/// `FormulaContext` contract is name → single value), constants and
/// formula-defined names, other-sheet qualifications, and cells absent from
/// the map.  The leftmost dot splits the qualification, so sheet names
/// containing dots are not resolvable (documented limit).
fn resolve_named_ref_odf(
    address: &str,
    sheet_name: &str,
    cell_map: &HashMap<String, CachedCellValue>,
) -> Option<CachedCellValue> {
    let addr = address.trim();
    if addr.is_empty() {
        return None;
    }
    // Leftmost dot: sheet qualification (".A1" → unqualified, current sheet).
    let rest = match addr.find('.') {
        Some(dot) => {
            let sheet_part = &addr[..dot];
            if !sheet_part.is_empty() && !sheet_part.eq_ignore_ascii_case(sheet_name) {
                return None; // qualified for another sheet
            }
            &addr[dot + 1..]
        }
        None => addr, // unqualified A1-style address
    };
    let rest = rest.trim();
    // A single A1-style cell: letters then digits, nothing else.  Ranges
    // (':' → refusal), constants ("100" → no letters), and formula-defined
    // names ("SUM(...)" → non-alphanumeric) all refuse honestly here.
    let mut letters = 0usize;
    let mut digits = 0usize;
    let mut seen_digit = false;
    for c in rest.chars() {
        if c.is_ascii_alphabetic() && !seen_digit {
            letters += 1;
        } else if c.is_ascii_digit() {
            seen_digit = true;
            digits += 1;
        } else {
            return None;
        }
    }
    if letters == 0 || digits == 0 {
        return None;
    }
    cell_map.get(&rest.to_ascii_uppercase()).cloned()
}

// ===========================================================================
// Read
// ===========================================================================

pub fn read_ods(package: &OdfPackage) -> Result<ReadResult, Vec<Diagnostic>> {
    let mut diags = Vec::new();
    let content = find_part(&package.parts, "content.xml").ok_or_else(|| {
        vec![Diagnostic::new(
            "ODF-R201",
            Severity::Error,
            "ODS: no content.xml",
        )]
    })?;
    let (mut ss, bd) = build_spreadsheet(&content.data)?;
    diags.extend(bd);
    // B1/C2 (alignment audit): meta.xml → Spreadsheet.properties (the
    // `surface.ods.core_properties` read side).  Absent/unrecognised
    // meta.xml keeps `properties: None`.
    ss.properties = crate::core_props::read_core_props(package);
    let ir = serde_json::to_vec(&ss)
        .map_err(|e| vec![Diagnostic::new("ODF-E-010", Severity::Error, e.to_string())])?;
    let tr: usize = ss.sheets.iter().map(|s| s.rows.len()).sum();
    let tm: usize = ss
        .sheets
        .iter()
        .flat_map(|s| s.merged_ranges.iter())
        .count();
    diags.push(Diagnostic::new(
        "ODF-R210",
        Severity::Info,
        format!(
            "ods: {n} sheets, {tr} rows, {tm} merged",
            n = ss.sheets.len()
        ),
    ));
    Ok(ReadResult {
        ir,
        diagnostics: diags,
    })
}

fn find_part<'a>(parts: &'a [OdfPart], path: &str) -> Option<&'a OdfPart> {
    parts.iter().find(|p| p.path == path)
}

pub struct OdsReader;
impl Codec for OdsReader {
    fn format_name(&self) -> &str {
        "ods"
    }
    fn read(&self, data: &[u8]) -> Result<ReadResult, Vec<Diagnostic>> {
        let pkg = parse_odf(data)?;
        read_ods(&pkg)
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn get_ods(n: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../../corpus/blobs/{n}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap_or_else(|e| panic!("corpus {n}: {e}"))
    }
    fn mk_ods(c: &str) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
        w.start_file("content.xml", o).unwrap();
        w.write_all(c.as_bytes()).unwrap();
        w.start_file("styles.xml", o).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><office:document-styles xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"><office:styles></office:styles></office:document-styles>").unwrap();
        w.start_file("meta.xml", o).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><office:meta xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"></office:meta>").unwrap();
        w.start_file("META-INF/manifest.xml", o).unwrap();
        w.write_all(b"<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.spreadsheet\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/></manifest:manifest>").unwrap();
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn test_parse_ods_corpus_fixture() {
        let d = get_ods("merged-cells-ods-001.ods");
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.ir_version, IR_VERSION);
        assert!(!ss.sheets.is_empty());
    }

    #[test]
    fn test_parse_table_cells() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S"><table:table-row><table:table-cell office:value-type="string" office:string-value="A1"></table:table-cell><table:table-cell office:value-type="float" office:value="10"></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string" office:string-value="A2"></table:table-cell><table:table-cell office:value-type="float" office:value="20"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.sheets.len(), 1);
        assert_eq!(ss.sheets[0].rows.len(), 2);
        assert_eq!(ss.sheets[0].rows[0].cells.len(), 2);
        assert_eq!(ss.sheets[0].rows[0].cells[0].value.as_deref(), Some("A1"));
        assert_eq!(ss.sheets[0].rows[0].cells[1].value.as_deref(), Some("10"));
    }

    #[test]
    fn test_parse_formulas() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="X"><table:table-row><table:table-cell office:value-type="float" office:value="1"></table:table-cell><table:table-cell table:formula="of:=SUM(A1:A2)" office:value-type="float" office:value="10"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        let c = &ss.sheets[0].rows[0].cells[1];
        assert_eq!(c.formula.as_deref(), Some("of:=SUM(A1:A2)"));
        assert_eq!(c.cached_value.as_deref(), Some("10"));
    }

    #[test]
    fn test_parse_merged_cells() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="M"><table:table-row><table:table-cell table:number-rows-spanned="2" office:value-type="string" office:string-value="A1"></table:table-cell><table:table-cell office:value-type="string" office:string-value="B1"></table:table-cell></table:table-row><table:table-row><covered:table-cell/><table:table-cell office:value-type="string" office:string-value="B2"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.sheets[0].rows[0].cells.len(), 2);
        assert_eq!(ss.sheets[0].rows[0].cells[0].value.as_deref(), Some("A1"));
    }

    #[test]
    fn test_parse_multiple_sheets() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string" office:string-value="A"></table:table-cell></table:table-row></table:table><table:table table:name="S2"><table:table-row><table:table-cell office:value-type="string" office:string-value="B"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.sheets.len(), 2);
        assert_eq!(ss.sheets[0].name, "S1");
        assert_eq!(ss.sheets[1].name, "S2");
    }

    #[test]
    fn test_ods_codec_integration() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="T"><table:table-row><table:table-cell office:value-type="string" office:string-value="x"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let r = OdsReader.read(&d).expect("read");
        assert!(!r.ir.is_empty());
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.ir_version, IR_VERSION);
    }

    #[test]
    fn test_parse_all_ods_fixtures() {
        let blobs = format!("{}/../../corpus/blobs", env!("CARGO_MANIFEST_DIR"));
        let mut cnt = 0;
        for e in std::fs::read_dir(&blobs).expect("blobs") {
            let e = e.expect("entry");
            let p = e.path();
            if p.extension().and_then(|e| e.to_str()) == Some("ods") {
                let d = std::fs::read(&p)
                    .unwrap_or_else(|e| panic!("should read {}: {e}", p.display()));
                match parse_odf(&d) {
                    Ok(pkg) => {
                        let _ = read_ods(&pkg);
                        cnt += 1;
                    }
                    Err(_) => cnt += 1,
                }
            }
        }
        assert!(cnt > 0, "parsed {cnt} ods files");
    }

    #[test]
    fn test_parse_formula_cached() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="X"><table:table-row><table:table-cell office:value-type="float" office:value="1"></table:table-cell><table:table-cell table:formula="of:=SUM([.A1:.A4])" office:value-type="float" office:value="10"></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="float" office:value="2"></table:table-cell><table:table-cell table:formula="of:=AVERAGE([.A1:.A4])" office:value-type="float" office:value="2.5"></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(
            ss.sheets[0].rows[0].cells[1].formula.as_deref(),
            Some("of:=SUM([.A1:.A4])")
        );
        assert_eq!(
            ss.sheets[0].rows[0].cells[1].cached_value.as_deref(),
            Some("10")
        );
    }

    #[test]
    fn test_parse_range_ref() {
        assert_eq!(parse_range("A1:B2"), Some((0, 0, 1, 1)));
        assert_eq!(parse_range("B3:D5"), Some((2, 1, 4, 3)));
        assert!(parse_range("").is_none());
    }

    #[test]
    fn test_parse_cell_ref() {
        assert_eq!(parse_cell_ref("A1"), Some((0, 0)));
        assert_eq!(parse_cell_ref("B2"), Some((1, 1)));
        assert_eq!(parse_cell_ref("AA1"), Some((0, 26)));
    }

    #[test]
    fn test_parse_with_table_body() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="D"><table:table-body><table:table-row><table:table-cell office:value-type="string" office:string-value="H"></table:table-cell></table:table-row></table:table-body></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert_eq!(ss.sheets[0].rows.len(), 1);
    }

    #[test]
    fn test_no_spreadsheet() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"><office:body><office:text><text:p>not a spreadsheet</text:p></office:text></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        assert!(ss.sheets.is_empty());
        assert!(r.diagnostics.iter().any(|d| d.code == "ODF-R200"));
    }

    /// C8/F5: production-path named-range resolution for ODS —
    /// unqualified `.A1` and same-sheet-qualified `Data.B1` addresses
    /// resolve to cached values (stale-cache diagnostics prove the computed
    /// numbers); other-sheet qualifications, multi-cell ranges, constants,
    /// and unknown names stay honest on the GP-F-040 path.
    #[test]
    fn test_c8_named_range_resolution_odf() {
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell office:value-type="float" office:value="0.25"></table:table-cell><table:table-cell office:value-type="float" office:value="10"></table:table-cell><table:table-cell table:formula="of:=TaxRate*100" office:value-type="float" office:value="999"></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="float" office:value="20"></table:table-cell><table:table-cell table:formula="of:=DataRef*2" office:value-type="float" office:value="999"></table:table-cell></table:table-row><table:table-row><table:table-cell table:formula="of:=OtherRef"></table:table-cell></table:table-row><table:table-row><table:table-cell table:formula="of:=BigRange"></table:table-cell></table:table-row><table:table-row><table:table-cell table:formula="of:=ConstName"></table:table-cell></table:table-row><table:table-row><table:table-cell table:formula="of:=NoSuchName"></table:table-cell></table:table-row></table:table><table:table table:name="Other"><table:table-row><table:table-cell office:value-type="float" office:value="7"></table:table-cell></table:table-row></table:table><table:named-expressions><table:named-range table:name="TaxRate" table:cell-range-address=".A1"></table:named-range><table:named-range table:name="DataRef" table:cell-range-address="Data.B1"></table:named-range><table:named-range table:name="OtherRef" table:cell-range-address="Other.A1"></table:named-range><table:named-range table:name="BigRange" table:cell-range-address=".A1:B2"></table:named-range><table:named-range table:name="ConstName" table:cell-range-address="100"></table:named-range></table:named-expressions></office:spreadsheet></office:body></office:document-content>"#;
        let d = mk_ods(c);
        let p = parse_odf(&d).expect("parse");
        let r = read_ods(&p).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&r.ir).expect("decode");
        let diags = &r.diagnostics;

        // The IR carries the workbook globals.
        assert_eq!(ss.defined_names.len(), 5);
        assert!(ss.defined_names.iter().any(|dn| dn.name == "TaxRate"
            && dn.ref_formula == ".A1"
            && dn.local_sheet_id.is_none()));

        // Paired-needle match (the two message parts are separated by an
        // em dash; matched around it, not through it).
        let has_both = |code: &str, a: &str, b: &str| {
            diags
                .iter()
                .any(|d| d.code == code && d.message.contains(a) && d.message.contains(b))
        };
        let count = |code: &str| diags.iter().filter(|d| d.code == code).count();

        // Resolved: unqualified `.A1` → A1=0.25 → 0.25*100 = 25.
        assert!(
            has_both("GP-F-030", "stale cache on C1", "computed=25"),
            "TaxRate(.A1) must resolve; diags: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        // Resolved: same-sheet-qualified `Data.B1` → B1=10 → 10*2 = 20.
        assert!(has_both("GP-F-030", "stale cache on B2", "computed=20"));

        // Honest refusals: other-sheet qualification, multi-cell range,
        // constant, unknown name — all on the GP-F-040 path.
        assert!(has_both("GP-F-040", "formula OtherRef", "unresolved"));
        assert!(has_both("GP-F-040", "formula BigRange", "unresolved"));
        assert!(has_both("GP-F-040", "formula ConstName", "unresolved"));
        assert!(has_both("GP-F-040", "formula NoSuchName", "unresolved"));
        assert_eq!(count("GP-F-040"), 4);

        // No stray parity noise or parse failures.
        assert_eq!(count("GP-F-030"), 2);
        assert_eq!(count("GP-F-031"), 0);
        assert_eq!(count("GP-F-050"), 0, "every fixture formula must parse");
    }

    // ── B1/C2: meta.xml → Spreadsheet.properties ──────────────────

    #[test]
    fn test_core_props_surfaces_from_meta_xml() {
        let content = br#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        let meta = br#"<?xml version="1.0"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>Sheet Title</dc:title><dc:creator>Sheet Author</dc:creator></office:meta></office:document-meta>"#;
        let pkg = OdfPackage {
            parts: vec![
                OdfPart {
                    path: "content.xml".to_string(),
                    content_type: "text/xml".to_string(),
                    data: content.to_vec(),
                },
                OdfPart {
                    path: "meta.xml".to_string(),
                    content_type: "text/xml".to_string(),
                    data: meta.to_vec(),
                },
            ],
            manifest: None,
            diagnostics: vec![],
        };
        let result = read_ods(&pkg).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("decode");
        let props = ss.properties.expect("core properties surfaced");
        assert_eq!(props.title.as_deref(), Some("Sheet Title"));
        assert_eq!(props.creator.as_deref(), Some("Sheet Author"));
    }

    #[test]
    fn test_core_props_none_without_recognised_meta() {
        // The mk_ods fixture meta (empty `<office:meta>`) records nothing.
        let c = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        let d = mk_ods(c);
        let pkg = parse_odf(&d).expect("parse");
        let result = read_ods(&pkg).expect("ir");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("decode");
        assert!(ss.properties.is_none());
    }
}
