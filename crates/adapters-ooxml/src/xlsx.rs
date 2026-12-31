// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-ooxml: xlsx â†’ gp-core IR (sheets, cells, formulas, cached values, shared strings, styles, merges).
//!
//! Walks a `.xlsx` OPC package, extracts `xl/workbook.xml`, `xl/sharedStrings.xml`,
//! `xl/styles.xml`, and per-sheet `xl/worksheets/sheetN.xml`, then maps ExcelML
//! elements to the gp-core intermediate representation:
//!   * `<sheet>` â†’ Sheet (with name, rows, merged_ranges)
//!   * `<row>` â†’ SheetRow (with cells)
//!   * `<c r="A1" t="n">` â†’ SheetCell with row/col/value
//!   * `<c r="A1" t="s">` â†’ SheetCell resolved from sharedStrings.xml
//!   * `<c r="A1" t="str"><f>=SUM(...)</f><v>10</v></c>` â†’ SheetCell with formula + cached_value
//!   * `<mergeCells><mergeCell ref="A1:B2"/></mergeCells>` â†’ MergedRange

use gp_core::diagnostics::Diagnostic;
use gp_core::diagnostics::Severity;
use gp_core::ir::*;
use gp_core::traits::{Codec, ReadResult};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::formula::{
    check_parity, check_refusal, check_refusal_no_external, embedded_refusal_code,
    eval_result_to_string, evaluate, gp_f_code_str, parse_formula, CachedCellValue, EvalResult,
    FormulaContext, GpFCode, ParityResult,
};
use super::opc::{parse_opc, OpcPackage, Part};
use super::xml::{parse_xml, XmlNode};

// ===========================================================================
// Full style table structs (numFmts, fonts, fills, borders, cellXfs)
// ===========================================================================

/// Parsed <numFmt> from styles.xml — maps formatId → formatCode.
#[derive(Debug, Default, Clone)]
pub struct NumFmt {
    pub format_id: i32,
    pub format_code: String,
}

/// Parsed <font> from styles.xml.
#[derive(Debug, Default, Clone)]
pub struct Font {
    pub name: Option<String>,
    pub sz: Option<f64>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub color: Option<String>,
    pub sz_is_pt: bool,
}

/// Parsed <fill> from styles.xml.
#[derive(Debug, Default, Clone)]
pub struct Fill {
    pub pattern_fill: Option<PatternFill>,
}

/// Parsed <patternFill> from styles.xml.
#[derive(Debug, Default, Clone)]
pub struct PatternFill {
    pub pattern: Option<String>,
    pub fg_color: Option<String>,
    pub bg_color: Option<String>,
}

/// Parsed <border> from styles.xml.
#[derive(Debug, Default, Clone)]
pub struct Border {
    pub left: Option<BorderLine>,
    pub right: Option<BorderLine>,
    pub top: Option<BorderLine>,
    pub bottom: Option<BorderLine>,
    pub diagonal: Option<BorderLine>,
}

/// Parsed <left>/<right>/<top>/<bottom>/<diagonal> from <border>.
#[derive(Debug, Default, Clone)]
pub struct BorderLine {
    pub style: Option<String>,
    pub color: Option<String>,
}

/// Parsed <xf> (cell format) from cellXfs in styles.xml.
#[derive(Debug, Default, Clone)]
pub struct XfFormat {
    pub num_fmt_id: i32,
    pub font_index: i32,
    pub fill_index: i32,
    pub border_index: i32,
    pub alignment: Option<CellStyleAlignment>,
}

/// Parsed <alignment> from an <xf> element.
#[derive(Debug, Default, Clone)]
pub struct CellStyleAlignment {
    pub horizontal: Option<String>,
    pub vertical: Option<String>,
    pub wrap_text: Option<bool>,
    pub text_rotation: Option<i32>,
}

/// Full parsed styles table from styles.xml.
#[derive(Debug, Default, Clone)]
pub struct XlsxStyles {
    pub num_formats: Vec<NumFmt>,
    pub fonts: Vec<Font>,
    pub fills: Vec<Fill>,
    pub borders: Vec<Border>,
    pub cell_xfs: Vec<XfFormat>,
    pub cell_style_props: Vec<BTreeMap<String, String>>,
    pub style_names: Vec<String>,
}

/// Resolved style info for a single cell — the product of looking up
/// a style-index through all style tables.
#[derive(Debug, Default, Clone)]
pub struct CellStyleInfo {
    pub num_format: Option<String>,
    pub font: Option<Font>,
    pub fill: Option<Fill>,
    pub border: Option<Border>,
    pub alignment: Option<CellStyleAlignment>,
}

fn get_attr_str<'a>(
    attrs: &'a BTreeMap<super::xml::TagName, String>,
    key: &str,
) -> Option<&'a String> {
    attrs
        .iter()
        .find(|(k, _)| k.local_name == key)
        .map(|(_, v)| v)
}

// ===========================================================================
// Helper: find a part by URI prefix match in the OPC package.
// ===========================================================================

fn find_part<'a>(package: &'a OpcPackage, uri: &str) -> Result<&'a Part, Vec<Diagnostic>> {
    package
        .parts
        .iter()
        .find(|p| p.uri == uri || p.uri.ends_with(&format!("/{}", uri)))
        .ok_or_else(|| {
            vec![Diagnostic::new(
                "OOX-E-020",
                Severity::Error,
                format!("Part not found: {}", uri),
            )]
        })
}

/// Helper: get an attribute value from a BTreeMap<TagName, String>.
fn get_attr<'a>(attrs: &'a BTreeMap<super::xml::TagName, String>, key: &str) -> Option<&'a String> {
    attrs
        .iter()
        .find(|(k, _)| k.local_name == key)
        .map(|(_, v)| v)
}

// ===========================================================================
// Column coordinate helpers
// ===========================================================================

/// Convert Excel column letter(s) to a zero-based column index.
/// "A" â†’ 0, "Z" â†’ 25, "AA" â†’ 26, "ZZ" â†’ 51, "AAA" â†’ 702
pub fn col_to_index(col: &str) -> usize {
    let mut result: usize = 0;
    for c in col.chars() {
        result = result * 26 + (c as usize - 'A' as usize + 1);
    }
    result - 1
}

/// Convert a cell reference like "A1" to (col, row) zero-based indices.
/// "A1" â†’ (0, 0), "B2" â†’ (1, 1), "AA1" â†’ (26, 0)
pub fn cell_ref_to_coords(ref_str: &str) -> (usize, usize) {
    let mut col_str = String::new();
    let mut row_str = String::new();
    let mut in_col = true;
    for c in ref_str.chars() {
        if in_col {
            if c.is_ascii_alphabetic() {
                col_str.push(c);
            } else {
                in_col = false;
                row_str.push(c);
            }
        } else {
            row_str.push(c);
        }
    }
    (col_to_index(&col_str), row_str.parse().unwrap_or(0) - 1)
}

/// Parse a merged cell range reference like "A1:B2" into (start_row, start_col, end_row, end_col).
pub fn merged_range_ref(ref_str: &str) -> (usize, usize, usize, usize) {
    let parts: Vec<&str> = ref_str.split(':').collect();
    if parts.len() != 2 {
        let (col, row) = cell_ref_to_coords(ref_str);
        return (row, col, row, col);
    }
    let (col_start, row_start) = cell_ref_to_coords(parts[0]);
    let (col_end, row_end) = cell_ref_to_coords(parts[1]);
    (
        row_start.min(row_end),
        col_start.min(col_end),
        row_start.max(row_end),
        col_start.max(col_end),
    )
}

// ===========================================================================
// Shared strings
// ===========================================================================

/// B3 (audit R11): one shared-string table (`<sst>`) entry. Excel's native
/// encoding stores per-run formatting INSIDE the shared-string table
/// (`<si><r><rPr>…</rPr><t>…</t></r>…</si>`); the plain `text` stays the
/// concatenation of the runs (authoritative display value), and `rich`
/// carries the per-run formatting when the `<si>` uses `<r>` runs.
#[derive(Debug, Default, Clone)]
struct SstString {
    text: String,
    /// Rich runs (per-run `rPr`); `None` for plain `<si><t>` entries.
    rich: Option<Vec<gp_core::ir::CellRun>>,
}

/// Parse sharedStrings.xml and return the vector of unique shared strings
/// (plain text + rich runs when the `<si>` carries `<r>` runs — B3).
fn read_shared_strings(package: &OpcPackage) -> Result<Vec<SstString>, Vec<Diagnostic>> {
    let part = find_part(package, "xl/sharedStrings.xml")?;
    let doc = parse_xml(&part.data)?;
    let mut strings: Vec<SstString> = Vec::new();

    if let XmlNode::Element { children, .. } = &doc.root {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "si" {
                    // Same run parser as inline `<is>` cells: `<si>` children
                    // have the identical `<r><rPr>…</rPr><t>…</t></r>` /
                    // `<t>` shape (CT_Rst), so the run extraction is shared.
                    let (text, runs) = parse_rich_runs_from_is(inner);
                    strings.push(SstString {
                        text,
                        rich: if runs.is_empty() { None } else { Some(runs) },
                    });
                }
            }
        }
    }

    Ok(strings)
}

/// Recursively extract all text content from XML children.
fn extract_text_from_children(children: &[XmlNode], out: &mut String) {
    for child in children {
        match child {
            XmlNode::Text { text, .. } => out.push_str(text),
            XmlNode::Element { children: gc, .. } => extract_text_from_children(gc, out),
            _ => {}
        }
    }
}

/// Parse rich text runs from an `<is>` (inline string) element's children.
///
/// Excel rich text in cells uses `<is><r><rPr>...</rPr><t>...</t></r>...</is>` structure.
/// If no `<r>` elements are found, falls back to plain text extraction.
/// Returns (plain_text, rich_runs) where plain_text is the concatenated text and
/// rich_runs contains the per-run formatting (T2 â€” CellRichText).
fn parse_rich_runs_from_is(children: &[XmlNode]) -> (String, Vec<gp_core::ir::CellRun>) {
    let mut plain_text = String::new();
    let mut runs: Vec<gp_core::ir::CellRun> = Vec::new();
    let mut found_r = false;

    for child in children {
        if let XmlNode::Element {
            name,
            children: inner,
            ..
        } = child
        {
            if name.local_name == "r" {
                found_r = true;
                let mut run_text = String::new();
                let mut bold: Option<bool> = None;
                let mut strikethrough: Option<bool> = None;
                let mut color: Option<String> = None;
                let mut size: Option<f64> = None;

                for r_child in inner {
                    if let XmlNode::Element {
                        name: r_child_name,
                        attributes: _,
                        children: r_inner,
                        ..
                    } = r_child
                    {
                        if r_child_name.local_name == "rPr" {
                            for rp_child in r_inner {
                                if let XmlNode::Element {
                                    name: prop_name,
                                    attributes: prop_attrs,
                                    ..
                                } = rp_child
                                {
                                    match prop_name.local_name.as_str() {
                                        "b" => {
                                            bold = Some(true);
                                        }
                                        "i" => {}
                                        "strike" => {
                                            strikethrough = Some(true);
                                        }
                                        "u" => {}
                                        "sz" => {
                                            if let Some(val) = get_attr(prop_attrs, "val") {
                                                if let Ok(s) = val.parse::<f64>() {
                                                    size = Some(s);
                                                }
                                            }
                                        }
                                        "color" => {
                                            if let Some(rgb) = get_attr(prop_attrs, "rgb") {
                                                // B3: last-6-chars (RGB)
                                                // convention — identical to
                                                // the old `[2..]` for 8-char
                                                // ARGB, correct for 6-char.
                                                color = if rgb.len() >= 6 {
                                                    Some(rgb[rgb.len() - 6..].to_string())
                                                } else {
                                                    Some(rgb.clone())
                                                };
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if r_child_name.local_name == "t" {
                            extract_text_from_children(r_inner, &mut run_text);
                        }
                    }
                }

                if !run_text.is_empty() {
                    runs.push(gp_core::ir::CellRun {
                        text: run_text.clone(),
                        color,
                        strikethrough,
                        bold,
                        size,
                    });
                    plain_text.push_str(&run_text);
                }
            }
        }
    }

    // Fallback: no <r> elements found â€” extract plain text from <t> children directly
    if !found_r {
        extract_text_from_children(children, &mut plain_text);
    }

    (plain_text, runs)
}

// ===========================================================================
// Styles
// ===========================================================================

/// Parse styles.xml and return the full style table.
#[allow(clippy::type_complexity)]
fn read_styles(package: &OpcPackage) -> Result<XlsxStyles, Vec<Diagnostic>> {
    let part = find_part(package, "xl/styles.xml")?;
    let doc = parse_xml(&part.data)?;

    let mut num_formats: Vec<NumFmt> = Vec::new();
    let mut fonts: Vec<Font> = Vec::new();
    let mut fills: Vec<Fill> = Vec::new();
    let mut borders: Vec<Border> = Vec::new();
    let mut cell_xfs: Vec<XfFormat> = Vec::new();
    let mut style_names: Vec<String> = Vec::new();
    let mut cell_style_props: Vec<BTreeMap<String, String>> = Vec::new();

    if let XmlNode::Element { children, .. } = &doc.root {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                // --- numFmts ---
                if name.local_name == "numFmts" {
                    for ci in inner {
                        if let XmlNode::Element { attributes, .. } = ci {
                            // OOXML spells the attribute `numFmtId`; older fixtures
                            // sometimes used `formatId`. Accept both (W7d) so custom
                            // ids >= 164 resolve against this table.
                            if let (Some(fid), Some(fcode)) = (
                                get_attr_str(attributes, "numFmtId")
                                    .or_else(|| get_attr_str(attributes, "formatId")),
                                get_attr_str(attributes, "formatCode"),
                            ) {
                                num_formats.push(NumFmt {
                                    format_id: fid.parse().unwrap_or(0),
                                    format_code: fcode.clone(),
                                });
                            }
                        }
                    }
                }

                // --- fonts ---
                if name.local_name == "fonts" {
                    for ci in inner {
                        if let XmlNode::Element {
                            name: _,
                            attributes,
                            children: inner2,
                            ..
                        } = ci
                        {
                            let mut font = Font::default();

                            // Extract direct attributes
                            if let Some(val) = get_attr_str(attributes, "sz") {
                                if let Ok(s) = val.parse::<f64>() {
                                    font.sz = Some(s);
                                    font.sz_is_pt = true;
                                }
                            }
                            if let Some(val) = get_attr_str(attributes, "bold") {
                                font.bold = Some(val == "1" || val.to_lowercase() == "true");
                            }
                            if let Some(val) = get_attr_str(attributes, "italic") {
                                font.italic = Some(val == "1" || val.to_lowercase() == "true");
                            }
                            if let Some(val) = get_attr_str(attributes, "underline") {
                                font.underline =
                                    Some(val != "0" && val != "none" && val != "false");
                            }

                            // Walk children for <name>, <color>, etc.
                            for ci2 in inner2 {
                                if let XmlNode::Element {
                                    name: cn,
                                    attributes: cn_attrs,
                                    children: _inner3,
                                    ..
                                } = ci2
                                {
                                    match cn.local_name.as_str() {
                                        "name" => {
                                            if let Some(val) = get_attr_str(cn_attrs, "val") {
                                                font.name = Some(val.clone());
                                            }
                                        }
                                        "color" => {
                                            if let Some(rgb) = get_attr_str(cn_attrs, "rgb") {
                                                font.color = Some(rgb.clone());
                                            }
                                        }
                                        "sz" => {
                                            if let Some(val) = get_attr_str(cn_attrs, "val") {
                                                if let Ok(s) = val.parse::<f64>() {
                                                    font.sz = Some(s);
                                                    font.sz_is_pt = true;
                                                }
                                            }
                                        }
                                        "b" => {
                                            font.bold = Some(true);
                                        }
                                        "i" => {
                                            font.italic = Some(true);
                                        }
                                        "u" => {
                                            font.underline = Some(true);
                                        }
                                        _ => {}
                                    }
                                }
                            }

                            fonts.push(font);
                        }
                    }
                }

                // --- fills ---
                if name.local_name == "fills" {
                    for ci in inner {
                        if let XmlNode::Element {
                            name: _,
                            attributes: _,
                            children: inner2,
                            ..
                        } = ci
                        {
                            let mut fill = Fill::default();

                            for ci2 in inner2 {
                                if let XmlNode::Element {
                                    name: fill_node,
                                    attributes: fa,
                                    children: pf_children,
                                    ..
                                } = ci2
                                {
                                    if fill_node.local_name == "patternFill" {
                                        let mut pf = PatternFill::default();

                                        if let Some(pat) = get_attr_str(fa, "patternType") {
                                            pf.pattern = Some(pat.clone());
                                        }
                                        // B3 (audit R12): OOXML spells the
                                        // colors as CHILDREN of patternFill —
                                        // `<fgColor rgb="…"/>` /
                                        // `<bgColor rgb="…"/>` — not as
                                        // patternFill attributes. The old
                                        // attribute-only lookup never matched
                                        // real files (latent: the fill result
                                        // was dead code until B3 wired
                                        // resolve_cell_style).
                                        for ci3 in pf_children {
                                            if let XmlNode::Element {
                                                name: cn,
                                                attributes: ca,
                                                ..
                                            } = ci3
                                            {
                                                let rgb = get_attr_str(ca, "rgb");
                                                // Last-6-chars (RGB) convention.
                                                match cn.local_name.as_str() {
                                                    "fgColor" => {
                                                        if let Some(fgc) = rgb {
                                                            if fgc.len() >= 6 {
                                                                pf.fg_color = Some(
                                                                    fgc[fgc.len() - 6..]
                                                                        .to_string(),
                                                                );
                                                            }
                                                        }
                                                    }
                                                    "bgColor" => {
                                                        if let Some(bgc) = rgb {
                                                            if bgc.len() >= 6 {
                                                                pf.bg_color = Some(
                                                                    bgc[bgc.len() - 6..]
                                                                        .to_string(),
                                                                );
                                                            }
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                        }

                                        fill.pattern_fill = Some(pf);
                                    }
                                }
                            }

                            fills.push(fill);
                        }
                    }
                }

                // --- borders ---
                if name.local_name == "borders" {
                    for ci in inner {
                        if let XmlNode::Element {
                            name: _,
                            attributes: _,
                            children: inner2,
                            ..
                        } = ci
                        {
                            let mut border = Border::default();

                            for ci2 in inner2 {
                                if let XmlNode::Element {
                                    name: bn,
                                    attributes: ba,
                                    children: inner3,
                                    ..
                                } = ci2
                                {
                                    let mut line = BorderLine::default();

                                    if let Some(style) = get_attr_str(ba, "style") {
                                        line.style = Some(style.clone());
                                    }

                                    // Extract color
                                    for ci3 in inner3 {
                                        if let XmlNode::Element {
                                            name: cn,
                                            attributes: ca,
                                            ..
                                        } = ci3
                                        {
                                            if cn.local_name == "color" {
                                                if let Some(rgb) = get_attr_str(ca, "rgb") {
                                                    if rgb.len() >= 6 {
                                                        // B3: last-6-chars (RGB) convention — the
                                                        // old leading-strip broke 6-char values;
                                                        // identical to `[2..]` for 8-char ARGB.
                                                        line.color =
                                                            Some(rgb[rgb.len() - 6..].to_string());
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    match bn.local_name.as_str() {
                                        "left" => border.left = Some(line),
                                        "right" => border.right = Some(line),
                                        "top" => border.top = Some(line),
                                        "bottom" => border.bottom = Some(line),
                                        "diagonal" => border.diagonal = Some(line),
                                        _ => {}
                                    }
                                }
                            }

                            borders.push(border);
                        }
                    }
                }

                // --- cellStyleXfs ---
                if name.local_name == "cellStyleXfs" {
                    for ci in inner {
                        if let XmlNode::Element { attributes, .. } = ci {
                            let mut props = BTreeMap::new();
                            for (k, v) in attributes {
                                props.insert(k.local_name.clone(), v.clone());
                            }
                            cell_style_props.push(props);
                        }
                    }
                }

                // --- cellXfs ---
                if name.local_name == "cellXfs" {
                    for ci in inner {
                        if let XmlNode::Element {
                            name: _,
                            attributes,
                            children: inner2,
                            ..
                        } = ci
                        {
                            let mut xf = XfFormat::default();

                            if let Some(val) = get_attr_str(attributes, "numFmtId") {
                                xf.num_fmt_id = val.parse().unwrap_or(0);
                            }
                            if let Some(val) = get_attr_str(attributes, "fontId") {
                                xf.font_index = val.parse().unwrap_or(0);
                            }
                            if let Some(val) = get_attr_str(attributes, "fillId") {
                                xf.fill_index = val.parse().unwrap_or(0);
                            }
                            if let Some(val) = get_attr_str(attributes, "borderId") {
                                xf.border_index = val.parse().unwrap_or(0);
                            }

                            // Check for alignment child
                            for ci2 in inner2 {
                                if let XmlNode::Element {
                                    name: an,
                                    attributes: aa,
                                    ..
                                } = ci2
                                {
                                    if an.local_name == "alignment" {
                                        let mut align = CellStyleAlignment::default();
                                        if let Some(val) = get_attr_str(aa, "horizontal") {
                                            align.horizontal = Some(val.clone());
                                        }
                                        if let Some(val) = get_attr_str(aa, "vertical") {
                                            align.vertical = Some(val.clone());
                                        }
                                        if let Some(val) = get_attr_str(aa, "wrapText") {
                                            align.wrap_text = Some(val == "1" || val == "true");
                                        }
                                        if let Some(val) = get_attr_str(aa, "textRotation") {
                                            align.text_rotation = val.parse().ok();
                                        }
                                        xf.alignment = Some(align);
                                    }
                                }
                            }

                            cell_xfs.push(xf);
                        }
                    }
                }

                // --- cellStyles ---
                if name.local_name == "cellStyles" {
                    for ci in inner {
                        if let XmlNode::Element { attributes, .. } = ci {
                            if let Some(name_val) = get_attr_str(attributes, "name") {
                                style_names.push(name_val.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    if style_names.is_empty() {
        style_names.push("Normal".to_string());
    }

    Ok(XlsxStyles {
        num_formats,
        fonts,
        fills,
        borders,
        cell_xfs,
        cell_style_props,
        style_names,
    })
}

/// Get the style name for a cell based on its s attribute index.
#[allow(dead_code)]
fn get_style_name(
    s_index: Option<&str>,
    style_names: &[String],
    _cell_props: &[BTreeMap<String, String>],
) -> Option<String> {
    if let Some(idx_str) = s_index {
        if let Ok(idx) = idx_str.parse::<usize>() {
            if idx < style_names.len() {
                return Some(style_names[idx].clone());
            }
        }
    }
    None
}

/// Resolve a cell's style index to a full CellStyleInfo struct.
///
/// Wired into [`parse_cell`] since B3 (audit R12): every cell carrying an
/// `s` (cellXfs) index gets its number format + font/fill/border/alignment
/// resolved at read time into the IR (`SheetCell::style` /
/// `SheetCell::number_format`).
pub(crate) fn resolve_cell_style(styles: &XlsxStyles, style_idx: usize) -> CellStyleInfo {
    let mut info = CellStyleInfo::default();

    // Look up the xf format entry
    let xf = if style_idx < styles.cell_xfs.len() {
        styles.cell_xfs[style_idx].clone()
    } else {
        return info;
    };

    // Resolve number format
    if xf.num_fmt_id > 0 {
        // Check built-in format IDs first (0-49)
        let builtin_formats: &[(&str, &str)] = &[
            ("0", "General"),
            ("1", "0"),
            ("2", "0.00"),
            ("3", "#,##0"),
            ("4", "#,##0.00"),
            ("9", "0%"),
            ("10", "0.00%"),
            ("11", "0.00E+00"),
            ("12", "# ?/?"),
            ("13", "# ??/??"),
            ("14", "mm-dd-yy"),
            ("15", "d-mmm-yy"),
            ("16", "d-mmm"),
            ("17", "mmm-yy"),
            ("18", "h:mm AM/PM"),
            ("19", "h:mm:ss AM/PM"),
            ("20", "h:mm"),
            ("21", "h:mm:ss"),
            ("22", "m/d/yy h:mm"),
            ("37", "#,##0 ;(#,##0)"),
            ("38", "#,##0 ;[Red](#,##0)"),
            ("39", "#,##0.00;(#,##0.00)"),
            ("40", "#,##0.00;[Red](#,##0.00)"),
            ("41", r#"mm":"ss".0"#),
            ("45", "yyyy\"年\"m\"月\"d\"日\""),
            ("46", "yyyy\"年\"m\"月\"d\"日\""),
            ("47", "yyyy\"年\"m\"月\"d\"日\""),
        ];

        // Check custom numFmts table first
        let mut found = false;
        for nf in &styles.num_formats {
            if nf.format_id == xf.num_fmt_id {
                info.num_format = Some(nf.format_code.clone());
                found = true;
                break;
            }
        }

        if !found {
            // Fall back to built-in format IDs
            let builtin_id = xf.num_fmt_id.to_string();
            if let Some((_, code)) = builtin_formats.iter().find(|(id, _)| *id == builtin_id) {
                info.num_format = Some((*code).to_string());
            }
        }
    } else {
        // numFmtId == 0 means "General"
        info.num_format = Some("General".to_string());
    }

    // Resolve font
    if xf.font_index >= 0 && (xf.font_index as usize) < styles.fonts.len() {
        info.font = Some(styles.fonts[xf.font_index as usize].clone());
    }

    // Resolve fill
    if xf.fill_index >= 0 && (xf.fill_index as usize) < styles.fills.len() {
        info.fill = Some(styles.fills[xf.fill_index as usize].clone());
    }

    // Resolve border
    if xf.border_index >= 0 && (xf.border_index as usize) < styles.borders.len() {
        info.border = Some(styles.borders[xf.border_index as usize].clone());
    }

    // Resolve alignment (xf-level, or fall back to cell style)
    if let Some(align) = xf.alignment {
        info.alignment = Some(align);
    }

    info
}

// ===========================================================================
// F2 (xlsx read remainder): cell data types — date-format detection +
// serial resolution, ported to openpyxl-3.1.5 reader semantics.
// ===========================================================================

/// Strip the literal and locale groups from a number-format code — the
/// openpyxl `is_date_format` pre-pass: `re.sub(r'".*?"|\[(?!hh?\]|mm?\]|
/// ss?\])[^\]]*\]', "", fmt)`. Quoted literals (`"…"`, non-greedy) and
/// bracketed groups (`[…]`) disappear, EXCEPT the elapsed-time units
/// `[h]`/`[hh]`/`[m]`/`[mm]`/`[s]`/`[ss]` (lowercase only — the regex
/// lookahead is case-sensitive), which survive because they ARE date-ish.
fn strip_format_literal_groups(fmt: &str) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                // `".*?"` — non-greedy up to the next quote; without a
                // closing quote there is no match and the char is kept.
                match (i + 1..chars.len()).find(|&k| chars[k] == '"') {
                    Some(j) => i = j + 1,
                    None => {
                        out.push('"');
                        i += 1;
                    }
                }
            }
            '[' => {
                // `[^\]]*\]` — content up to the FIRST closing bracket.
                match (i + 1..chars.len()).find(|&k| chars[k] == ']') {
                    Some(j) => {
                        let content: String = chars[i + 1..j].iter().collect();
                        let exception =
                            matches!(content.as_str(), "h" | "hh" | "m" | "mm" | "s" | "ss");
                        if exception {
                            out.push('[');
                            i += 1;
                        } else {
                            i = j + 1;
                        }
                    }
                    None => {
                        out.push('[');
                        i += 1;
                    }
                }
            }
            _ => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
    out
}

/// openpyxl-3.1.5 `is_date_format` port: first `;` section, literal/locale
/// groups stripped, then a `[dmhysDMHYS]` token not preceded by `_` or `\`
/// (the regex `(?<![_\\])[dmhysDMHYS]`).
fn is_date_format_code(fmt: &str) -> bool {
    let first = fmt.split(';').next().unwrap_or("");
    let stripped = strip_format_literal_groups(first);
    let chars: Vec<char> = stripped.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if "dmhysDMHYS".contains(*c) {
            let escaped = i > 0 && (chars[i - 1] == '_' || chars[i - 1] == '\\');
            if !escaped {
                return true;
            }
        }
    }
    false
}

/// F2: does this numFmtId denote a date format, in openpyxl's terms?
///
/// Lookup order mirrors [`resolve_cell_style`] (custom `<numFmts>` table
/// first, then built-ins). For built-ins the verdict follows the codes
/// openpyxl's `BUILTIN_FORMATS` actually resolves: 14–22 (`mm-dd-yy` …
/// `m/d/yy h:mm`) and 45–47 (`mm:ss`, `[h]:mm:ss`, `mmss.0`) are dates;
/// every other built-in id (23–36, 48+, including the ECMA date ranges
/// 27–36 / 50–58 / 71–81) resolves to NO format string in openpyxl, so
/// openpyxl does not treat them as dates either — parity wins over the
/// ECMA ideal, and the divergence is documented rather than fabricated.
fn num_fmt_is_date(styles: &XlsxStyles, num_fmt_id: i32) -> bool {
    if num_fmt_id == 0 {
        return false; // General
    }
    if let Some(nf) = styles
        .num_formats
        .iter()
        .find(|nf| nf.format_id == num_fmt_id)
    {
        return is_date_format_code(&nf.format_code);
    }
    (14..=22).contains(&num_fmt_id) || (45..=47).contains(&num_fmt_id)
}

/// Days since the Unix-civil epoch anchor (Howard Hinnant's algorithm) —
/// the date arithmetic behind the serial resolution below.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Format a millisecond-within-day as `HH:MM:SS` (+ `.ffffff` when the
/// milliseconds are not a whole second — Python's `time.isoformat()` /
/// `datetime.isoformat()` time part).
fn format_hms_ms(ms: i64) -> String {
    let h = ms / 3_600_000;
    let mi = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1_000;
    let us = (ms % 1_000) * 1_000;
    let mut out = format!("{:02}:{:02}:{:02}", h, mi, s);
    if us != 0 {
        out.push_str(&format!(".{:06}", us));
    }
    out
}

/// F2: resolve an Excel date serial to the ISO 8601 string openpyxl's
/// `from_excel` + `datetime.isoformat()` / `time.isoformat()` produce.
///
/// Ported semantics (openpyxl 3.1.5 `utils.datetime.from_excel`):
/// - `day = floor(serial)`, `fraction = serial - day` (Python `divmod`);
/// - the fraction resolves to whole MILLISECONDS (`round(frac * 86_400_000)`),
///   with the carry folded into the day count (a rounding-up fraction can
///   roll over to the next day);
/// - time-only serials (`0 ≤ v < 1`, no day carry) surface as `HH:MM:SS`;
/// - the 1900 system compensates serials `0 < v < 60` by one day (the fake
///   1900-02-29 leap bug — serial 60 stays 1900-02-28, 61 is 1900-03-01);
///   the 1904 system (`date1904`) applies no compensation;
/// - epochs: 1899-12-30 (1900) / 1904-01-01 (1904).
///
/// Returns `None` when the result falls outside Python's datetime range
/// (year 1..=9999 — openpyxl raises `OverflowError`/`ValueError` there and
/// its reader downgrades the cell to an error; stichos stays honest: no
/// typed value rather than a fabricated one).
fn excel_serial_to_iso(serial: f64, date1904: bool) -> Option<String> {
    let day_f = serial.floor();
    let frac = serial - day_f;
    let mut day = day_f as i64;
    let mut ms_total = (frac * 86_400_000.0).round() as i64;
    // timedelta carry: a fraction that rounds up to a full day.
    let carry = ms_total.div_euclid(86_400_000);
    ms_total = ms_total.rem_euclid(86_400_000);
    day += carry;

    // Time-only: 0 <= value < 1 and the millisecond diff carried no day.
    if (0.0..1.0).contains(&serial) && carry == 0 {
        return Some(format_hms_ms(ms_total));
    }

    // 1900-system leap-bug compensation (openpyxl: only 0 < value < 60,
    // and only for the Windows epoch).
    if !date1904 && (0.0..60.0).contains(&serial) && serial > 0.0 {
        day += 1;
    }

    let epoch_days = if date1904 {
        days_from_civil(1904, 1, 1)
    } else {
        days_from_civil(1899, 12, 30)
    };
    let days = epoch_days + day;
    if days < days_from_civil(1, 1, 1) || days > days_from_civil(9999, 12, 31) {
        return None;
    }
    let (y, m, d) = civil_from_days(days);
    Some(format!(
        "{:04}-{:02}-{:02}T{}",
        y,
        m,
        d,
        format_hms_ms(ms_total)
    ))
}

/// F2: read `<workbookPr date1904>` from `xl/workbook.xml` — the workbook's
/// date system (openpyxl: `wb.epoch` switches to the 1904 calendar when
/// this is truthy). Missing part / missing attribute / falsy value →
/// `false` (the 1900 default, matching openpyxl).
fn read_date1904(package: &OpcPackage) -> bool {
    let part = match find_part(package, "xl/workbook.xml") {
        Ok(p) => p,
        Err(_) => return false,
    };
    let doc = match parse_xml(&part.data) {
        Ok(d) => d,
        Err(_) => return false,
    };

    fn walk(node: &XmlNode) -> Option<bool> {
        if let XmlNode::Element {
            name,
            attributes,
            children,
            ..
        } = node
        {
            if name.local_name == "workbookPr" {
                if let Some(v) = get_attr(attributes, "date1904") {
                    let v = v.trim();
                    return Some(v == "1" || v.eq_ignore_ascii_case("true"));
                }
            }
            for child in children {
                if let Some(found) = walk(child) {
                    return Some(found);
                }
            }
        }
        None
    }

    walk(&doc.root).unwrap_or(false)
}

// ===========================================================================
// Workbook â†’ sheet names
// ===========================================================================

/// A workbook `<sheet>` entry: `(sheet_name, sheet_id, state)`.
///
/// B3 (audit R5): `state` is the workbook-level `<sheet>` `state` attribute
/// (`visible` / `hidden` / `veryHidden`); `None` when the attribute is absent
/// (Excel's default is `visible`). This is distinct from the view-level
/// `sheetView` state parsed separately in [`parse_sheet_views`].
type SheetMeta = (String, String, Option<String>);

/// Parse workbook.xml and return the [`SheetMeta`] list, in document order.
fn read_sheets(package: &OpcPackage) -> Result<Vec<SheetMeta>, Vec<Diagnostic>> {
    let part = find_part(package, "xl/workbook.xml")?;
    let doc = parse_xml(&part.data)?;
    let mut sheets: Vec<SheetMeta> = Vec::new();

    if let XmlNode::Element { children, .. } = &doc.root {
        for child in children {
            if let XmlNode::Element {
                name: child_name,
                children: inner,
                ..
            } = child
            {
                if child_name.local_name == "sheets" {
                    for si in inner {
                        if let XmlNode::Element {
                            name, attributes, ..
                        } = si
                        {
                            if name.local_name == "sheet" {
                                if let Some(name_val) = get_attr(attributes, "name") {
                                    if let Some(id_val) = get_attr(attributes, "sheetId") {
                                        let state = get_attr(attributes, "state").cloned();
                                        sheets.push((name_val.clone(), id_val.clone(), state));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(sheets)
}

/// Resolve a sheet's worksheet part URI from the workbook relationships.
fn resolve_sheet_part(package: &OpcPackage, sheet_id: &str) -> Result<String, Vec<Diagnostic>> {
    // Find the workbook rels file
    let workbook_rels_uri = "xl/_rels/workbook.xml.rels";
    let part = find_part(package, workbook_rels_uri).ok();

    if let Some(part) = part {
        if let Ok(doc) = parse_xml(&part.data) {
            if let XmlNode::Element { children, .. } = &doc.root {
                for child in children {
                    if let XmlNode::Element {
                        name, attributes, ..
                    } = child
                    {
                        if name.local_name == "Relationship" {
                            // Check if this relationship maps to our sheet
                            if let (Some(target), Some(rel_id)) =
                                (get_attr(attributes, "Target"), get_attr(attributes, "Id"))
                            {
                                // Map sheetId to rId
                                if let Ok(sid) = sheet_id.parse::<usize>() {
                                    // rId1 maps to sheet 1, rId2 to sheet 2, etc.
                                    let expected_rid = format!("rId{}", sid);
                                    if rel_id.as_str() == expected_rid {
                                        // Resolve relative URI
                                        let target = target.as_str();
                                        if target.starts_with("worksheets/")
                                            || target == "worksheets/sheet1.xml"
                                        {
                                            return Ok(target.to_string());
                                        }
                                        if let Some(stripped) = target.strip_prefix("worksheets/") {
                                            return Ok(format!("xl/worksheets/{}", stripped));
                                        }
                                        if let Some(stripped) = target.strip_prefix('/') {
                                            return Ok(stripped.to_string());
                                        }
                                        return Ok(target.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Fallback: default mapping
    if let Ok(sid) = sheet_id.parse::<usize>() {
        let sheet_num = sid;
        return Ok(format!("xl/worksheets/sheet{}.xml", sheet_num));
    }

    Err(vec![Diagnostic::new(
        "OOX-E-021",
        Severity::Error,
        format!("Could not resolve sheet part for sheetId={}", sheet_id),
    )])
}

/// W8 script support: extent of the FIRST sheet (workbook order).
///
/// Returns `(sheet name, worksheet part URI, max 1-based row index)`. The row
/// index is the highest `r` attribute among the sheet's `<row>` elements (0
/// when the sheet has no rows). Read-only — used by the `script` tool's
/// `ws.append` row tracker.
///
/// Part resolution follows the read path (`read_sheets` + `resolve_sheet_part`)
/// so the returned URI is exactly the part `read_xlsx` reads from, normalized
/// to the FULL package part URI (rels targets may be relative — e.g.
/// `worksheets/sheet1.xml` — and the XmlPatch op requires an exact URI).
///
/// Rows without an `r` attribute are not counted (Excel always writes it; v1
/// limitation). Errors: `OOX-E-021` when the workbook has no sheets or the
/// resolved part is missing/ambiguous; parser diagnostics when the part does
/// not parse.
pub fn first_sheet_extent(
    package: &OpcPackage,
) -> Result<(String, String, usize), Vec<Diagnostic>> {
    let sheets = read_sheets(package)?;
    let (name, sheet_id, _state) = sheets.first().cloned().ok_or_else(|| {
        vec![Diagnostic::new(
            "OOX-E-021",
            Severity::Error,
            "workbook has no sheets — cannot resolve a worksheet part",
        )]
    })?;
    let candidate = resolve_sheet_part(package, &sheet_id)?;
    let part_uri = normalize_part_uri(package, &candidate).ok_or_else(|| {
        vec![Diagnostic::new(
            "OOX-E-021",
            Severity::Error,
            format!(
                "worksheet part '{}' resolved but not found in the package",
                candidate
            ),
        )]
    })?;
    let part = find_part(package, &part_uri)?;
    let doc = parse_xml(&part.data)?;
    let mut max_row = 0usize;
    scan_max_row(&doc.root, &mut max_row);
    Ok((name, part_uri, max_row))
}

/// Normalize a candidate part URI to the exact package part URI.
///
/// Exact match wins; otherwise a UNIQUE suffix match (`/<candidate>`) is
/// accepted (rels targets are workbook-relative). Ambiguous or missing → None.
fn normalize_part_uri(package: &OpcPackage, candidate: &str) -> Option<String> {
    if package.parts.iter().any(|p| p.uri == candidate) {
        return Some(candidate.to_string());
    }
    let suffixed = format!("/{}", candidate);
    let mut matches = package
        .parts
        .iter()
        .map(|p| p.uri.as_str())
        .filter(|u| u.ends_with(&suffixed));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None; // ambiguous
    }
    Some(first.to_string())
}

/// Recursively collect the highest `r` attribute among `<row>` elements.
fn scan_max_row(node: &XmlNode, max_row: &mut usize) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "row" {
            if let Some(r) = get_attr(attributes, "r") {
                if let Ok(n) = r.parse::<usize>() {
                    *max_row = (*max_row).max(n);
                }
            }
        }
        for child in children {
            scan_max_row(child, max_row);
        }
    }
}

// ===========================================================================
// Worksheet → Sheet IR
// ===========================================================================

/// Parse sheetViews and freeze_panes from a worksheet XML document.
fn parse_sheet_views(doc: &XmlNode) -> (Vec<SheetView>, Option<FreezePanes>) {
    let mut sheet_views: Vec<SheetView> = Vec::new();
    let mut freeze_panes: Option<FreezePanes> = None;

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "sheetViews" {
                    for sv in inner {
                        if let XmlNode::Element {
                            attributes: sv_attrs,
                            children: sv_inner,
                            ..
                        } = sv
                        {
                            let mut view = SheetView::default();

                            if let Some(wvid) = get_attr(sv_attrs, "workbookViewId") {
                                view.workbook_view_id = wvid.parse().ok();
                            }
                            if let Some(sgl) = get_attr(sv_attrs, "showGridLines") {
                                view.show_grid_lines = Some(sgl == "1" || sgl == "true");
                            }
                            if let Some(srch) = get_attr(sv_attrs, "showRowColHeaders") {
                                view.show_row_col_headers = Some(srch == "1" || srch == "true");
                            }
                            if let Some(zs) = get_attr(sv_attrs, "zoomScale") {
                                view.zoom_scale = zs.parse().ok();
                            }
                            if let Some(st) = get_attr(sv_attrs, "state") {
                                view.state = Some(st.clone());
                            }

                            // Look for pane children (freeze panes)
                            for sv_child in sv_inner {
                                if let XmlNode::Element {
                                    name: pane_name,
                                    attributes: pane_attrs,
                                    ..
                                } = sv_child
                                {
                                    if pane_name.local_name == "pane" {
                                        let mut fp = FreezePanes::default();
                                        if let Some(xs) = get_attr(pane_attrs, "xSplit") {
                                            fp.x_split = xs.parse().ok();
                                        }
                                        if let Some(ys) = get_attr(pane_attrs, "ySplit") {
                                            fp.y_split = ys.parse().ok();
                                        }
                                        if let Some(tlc) = get_attr(pane_attrs, "topLeftCell") {
                                            fp.top_left_cell = Some(tlc.clone());
                                        }
                                        if let Some(ap) = get_attr(pane_attrs, "activePane") {
                                            fp.active_pane = Some(ap.clone());
                                        }
                                        if let Some(st) = get_attr(pane_attrs, "state") {
                                            fp.pane = Some(st.clone());
                                        }
                                        // activeCell is sometimes on the pane element
                                        if let Some(ac) = get_attr(pane_attrs, "activeCell") {
                                            fp.active_cell = Some(ac.clone());
                                        }
                                        freeze_panes = Some(fp);
                                    }
                                }
                            }

                            sheet_views.push(view);
                        }
                    }
                }
            }
        }
    }

    (sheet_views, freeze_panes)
}

/// Parse <cols><col> elements from a worksheet XML document.
fn parse_column_dimensions(doc: &XmlNode) -> Vec<ColumnDimension> {
    let mut cols: Vec<ColumnDimension> = Vec::new();

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "cols" {
                    for col_elem in inner {
                        if let XmlNode::Element { attributes, .. } = col_elem {
                            let mut cd = ColumnDimension::default();
                            if let Some(min) = get_attr(attributes, "min") {
                                cd.min = min.parse().unwrap_or(1);
                            }
                            if let Some(max) = get_attr(attributes, "max") {
                                cd.max = max.parse().unwrap_or(1);
                            }
                            if let Some(w) = get_attr(attributes, "width") {
                                cd.width = w.parse().ok();
                            }
                            if let Some(s) = get_attr(attributes, "style") {
                                cd.style = s.parse().ok();
                            }
                            if let Some(h) = get_attr(attributes, "hidden") {
                                cd.hidden = Some(h == "1" || h == "true");
                            }
                            if let Some(bf) = get_attr(attributes, "bestFit") {
                                cd.best_fit = Some(bf == "1" || bf == "true");
                            }
                            if let Some(ol) = get_attr(attributes, "outlineLevel") {
                                cd.outline_level = ol.parse().ok();
                            }
                            cols.push(cd);
                        }
                    }
                }
            }
        }
    }

    cols
}

/// Parse <row> elements with dimensions (height, hidden, etc.) from sheetData.
/// Requires parallel row_indices array since SheetRow doesn't store its row number.
fn parse_row_dimensions_from_data(rows: &[SheetRow], row_indices: &[usize]) -> Vec<RowDimension> {
    let mut row_dims: Vec<RowDimension> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if row.height.is_some() || row.hidden.is_some() {
            let rd = RowDimension {
                index: row_indices.get(i).copied().unwrap_or(i),
                height: row.height,
                custom_height: Some(row.height.is_some()),
                hidden: row.hidden,
                outline_level: None,
                collapsed: None,
                ph: None,
            };
            row_dims.push(rd);
        }
    }
    row_dims
}

/// Parse row dimension info from <row> elements within <sheetData>.
/// Also returns the list of SheetRows with any dimension info attached.
#[allow(dead_code)]
fn parse_sheet_data_with_dimensions(children: &[XmlNode]) -> Vec<SheetRow> {
    let mut sheet_rows: Vec<SheetRow> = Vec::new();

    for child in children {
        if let XmlNode::Element {
            name,
            children: inner,
            ..
        } = child
        {
            if name.local_name == "sheetData" {
                for row_elem in inner {
                    if let XmlNode::Element {
                        name: row_name,
                        attributes,
                        children: cells,
                        ..
                    } = row_elem
                    {
                        if row_name.local_name == "row" {
                            let row_num = get_attr(attributes, "r")
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(1)
                                - 1;

                            let mut height: Option<f64> = None;
                            let mut hidden: Option<bool> = None;

                            if let Some(h) = get_attr(attributes, "ht") {
                                if let Ok(val) = h.parse::<f64>() {
                                    height = Some(val);
                                }
                            } else if let Some(h) = get_attr(attributes, "height") {
                                if let Ok(val) = h.parse::<f64>() {
                                    height = Some(val);
                                }
                            }

                            if let Some(h) = get_attr(attributes, "hidden") {
                                hidden = Some(h == "1" || h == "true");
                            }

                            let mut row_cells: Vec<SheetCell> = Vec::new();
                            let mut bad_xf_placeholder = std::collections::HashSet::new();
                            for cell_elem in cells {
                                if let Some(cell) = parse_cell(
                                    cell_elem,
                                    &[], // shared_strings placeholder — filled in read_sheet
                                    &XlsxStyles::default(), // styles placeholder
                                    row_num,
                                    &mut Vec::new(), // diags placeholder
                                    &mut bad_xf_placeholder,
                                    false, // date1904 — placeholder path (1900 default)
                                ) {
                                    row_cells.push(cell);
                                }
                            }

                            let row_id = ElementId::derive(
                                "sheet_row",
                                &["sheet_placeholder", &format!("row:{}", row_num)],
                                &format!("row:{}", row_num),
                            );
                            sheet_rows.push(SheetRow {
                                id: row_id,
                                cells: row_cells,
                                height,
                                hidden,
                            });
                        }
                    }
                }
            }
        }
    }

    sheet_rows
}

/// G4 (Wave G): strict parse of an XML boolean attribute — `"1"`/`"true"` →
/// true, `"0"`/`"false"` → false, ANYTHING ELSE → `None` (never fabricate a
/// boolean from an unparseable value; the ECMA defaults then apply on the
/// consumer side).
fn parse_bool_attr(v: &str) -> Option<bool> {
    if v == "1" || v.eq_ignore_ascii_case("true") {
        Some(true)
    } else if v == "0" || v.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// Build a [`FilterRule`] from a `<filter>` element's attributes (the
/// shared val/operator extraction used by the direct- and wrapper-`<filters>`
/// paths of [`parse_auto_filter_from_worksheet`]).
fn filter_rule_from_attrs(attrs: &BTreeMap<super::xml::TagName, String>) -> FilterRule {
    let mut rule = FilterRule::default();
    if let Some(v) = get_attr(attrs, "val") {
        rule.val1 = Some(v.clone());
    }
    if let Some(op) = get_attr(attrs, "operator") {
        rule.operator = Some(op.clone());
    }
    rule
}

/// Parse autoFilter from a worksheet — finds the autoFilter element, extracts its ref attr
/// and any filterColumn children.
fn parse_auto_filter_from_worksheet(doc: &XmlNode) -> Option<AutoFilter> {
    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                attributes,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "autoFilter" {
                    let mut af = AutoFilter::default();

                    // ref attribute is on the autoFilter element itself
                    if let Some(ref_val) = get_attr(attributes, "ref") {
                        af.ref_range = ref_val.clone();
                    }

                    // Parse filterColumn children
                    for fc in inner {
                        if let XmlNode::Element {
                            name: fc_name,
                            attributes: fc_attrs,
                            children: fc_inner,
                            ..
                        } = fc
                        {
                            if fc_name.local_name == "filterColumn" {
                                let mut col = AutoFilterColumn::default();
                                if let Some(cid) = get_attr(fc_attrs, "colId") {
                                    col.col = cid.parse().unwrap_or(0);
                                }

                                // C6-closure tranche (audit §10.5 C6):
                                // the ECMA-376 CT_FilterColumn layout
                                // wraps multi-select <filter> children in
                                // a <filters> element (the layout Excel
                                // and openpyxl emit — and this writer's
                                // filter_columns op produces).  Descend
                                // one level so those criteria surface;
                                // the legacy direct-<filter> tolerance is
                                // kept unchanged.
                                //
                                // G4 (Wave G, X3): the <customFilters> and
                                // <top10> operands (the other two
                                // CT_FilterColumn choice members the writer
                                // emits — openpyxl's
                                // FilterColumn(customFilters=/top10=)
                                // model) are parsed into the additive IR
                                // fields.  Unparseable attribute values
                                // stay None (never fabricated).
                                for fr in fc_inner {
                                    if let XmlNode::Element {
                                        name: fr_name,
                                        attributes: fr_attrs,
                                        children: fr_children,
                                        ..
                                    } = fr
                                    {
                                        if fr_name.local_name == "filter" {
                                            col.filter_rules.push(filter_rule_from_attrs(fr_attrs));
                                        }
                                        if fr_name.local_name == "filters" {
                                            for f in fr_children {
                                                if let XmlNode::Element {
                                                    name: f_name,
                                                    attributes: f_attrs,
                                                    ..
                                                } = f
                                                {
                                                    if f_name.local_name == "filter" {
                                                        col.filter_rules
                                                            .push(filter_rule_from_attrs(f_attrs));
                                                    }
                                                }
                                            }
                                        }
                                        if fr_name.local_name == "dateGroupItem" {
                                            let mut rule = FilterRule::default();
                                            if let Some(v) = get_attr(fr_attrs, "val") {
                                                rule.val1 = Some(v.clone());
                                            }
                                            col.filter_rules.push(rule);
                                        }
                                        if fr_name.local_name == "customFilters" {
                                            let mut cfs = AutoFilterCustomFilters::default();
                                            if let Some(and_v) = get_attr(fr_attrs, "and") {
                                                cfs.r#and = parse_bool_attr(and_v);
                                            }
                                            for cf in fr_children {
                                                if let XmlNode::Element {
                                                    name: cf_name,
                                                    attributes: cf_attrs,
                                                    ..
                                                } = cf
                                                {
                                                    if cf_name.local_name == "customFilter" {
                                                        let mut filt =
                                                            AutoFilterCustomFilter::default();
                                                        if let Some(op) =
                                                            get_attr(cf_attrs, "operator")
                                                        {
                                                            filt.operator = Some(op.clone());
                                                        }
                                                        if let Some(v) = get_attr(cf_attrs, "val") {
                                                            filt.val = v.clone();
                                                        }
                                                        cfs.custom_filter.push(filt);
                                                    }
                                                }
                                            }
                                            col.custom_filters = Some(cfs);
                                        }
                                        if fr_name.local_name == "top10" {
                                            let mut t = AutoFilterTop10::default();
                                            if let Some(v) = get_attr(fr_attrs, "top") {
                                                t.top = parse_bool_attr(v);
                                            }
                                            if let Some(v) = get_attr(fr_attrs, "percent") {
                                                t.percent = parse_bool_attr(v);
                                            }
                                            if let Some(v) = get_attr(fr_attrs, "val") {
                                                t.val = v.parse().ok();
                                            }
                                            if let Some(v) = get_attr(fr_attrs, "filterVal") {
                                                t.filter_val = v.parse().ok();
                                            }
                                            col.top10 = Some(t);
                                        }
                                    }
                                }

                                af.filter_column.push(col);
                            }
                        }
                    }

                    if !af.ref_range.is_empty() || !af.filter_column.is_empty() {
                        return Some(af);
                    }
                }
            }
        }
    }
    None
}

/// Parse conditionalFormatting from a worksheet XML document.
///
/// CT_Worksheet holds `<conditionalFormatting sqref="…">` elements directly as
/// worksheet children (there is no plural `<conditionalFormats>` wrapper).
/// Each block carries one or more `<cfRule>` children; the rule inherits the
/// block's `sqref` (W7a).
fn parse_conditional_formats(doc: &XmlNode) -> Vec<ConditionalFormat> {
    let mut formats: Vec<ConditionalFormat> = Vec::new();

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                // Real worksheets place <conditionalFormatting> at sheet level.
                // The plural wrapper never appears in ECMA-376 but tolerate it.
                let blocks: Vec<&XmlNode> = if name.local_name == "conditionalFormats" {
                    inner
                        .iter()
                        .filter(|c| {
                            matches!(c, XmlNode::Element { name: n, .. } if n.local_name == "conditionalFormatting")
                        })
                        .collect()
                } else if name.local_name == "conditionalFormatting" {
                    vec![child]
                } else {
                    continue;
                };

                for block in blocks {
                    let (block_attrs, block_inner) = match block {
                        XmlNode::Element {
                            attributes,
                            children,
                            ..
                        } => (attributes, children),
                        _ => continue,
                    };
                    let block_sqref = get_attr(block_attrs, "sqref").cloned().unwrap_or_default();

                    for cf in block_inner {
                        if let XmlNode::Element {
                            name: cf_name,
                            attributes: cf_attrs,
                            children: cf_inner,
                            ..
                        } = cf
                        {
                            if cf_name.local_name != "cfRule" {
                                continue;
                            }
                            let mut cf_rule = ConditionalFormat {
                                sqref: block_sqref.clone(),
                                ..Default::default()
                            };

                            if let Some(r#type) = get_attr(cf_attrs, "type") {
                                cf_rule.r#type = r#type.clone();
                            }
                            if let Some(pri) = get_attr(cf_attrs, "priority") {
                                cf_rule.priority = pri.parse().ok();
                            }
                            if let Some(sq) = get_attr(cf_attrs, "sqref") {
                                cf_rule.sqref = sq.clone();
                            }
                            if let Some(di) = get_attr(cf_attrs, "dxfId") {
                                cf_rule.dxf_index = di.parse().ok();
                            }
                            if let Some(st) = get_attr(cf_attrs, "stopIfTrue") {
                                cf_rule.stop_if_true = Some(st == "1" || st == "true");
                            }
                            if let Some(op) = get_attr(cf_attrs, "operator") {
                                cf_rule.content = Some(serde_json::json!({ "operator": op }));
                            }

                            // cfRule children: <formula> (child element only per
                            // CT_CfRule) and composite rule bodies.
                            for cr_child in cf_inner {
                                if let XmlNode::Element {
                                    name: child_name,
                                    children: child_inner,
                                    ..
                                } = cr_child
                                {
                                    match child_name.local_name.as_str() {
                                        "formula" => {
                                            let mut fval = String::new();
                                            extract_text_from_children(child_inner, &mut fval);
                                            if cf_rule.formula.is_none() {
                                                cf_rule.formula = Some(fval);
                                            } else {
                                                // multiple formulas — append
                                                cf_rule.formula = Some(format!(
                                                    "{},{}",
                                                    cf_rule.formula.unwrap_or_default(),
                                                    fval
                                                ));
                                            }
                                        }
                                        "colorScale" | "dataBar" | "iconSet" | "extLst" => {
                                            let kind = child_name.local_name.clone();
                                            let entry = cf_rule
                                                .content
                                                .get_or_insert_with(|| serde_json::json!({}));
                                            if let Some(obj) = entry.as_object_mut() {
                                                obj.insert(kind, serde_json::json!(true));
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }

                            formats.push(cf_rule);
                        }
                    }
                }
            }
        }
    }

    formats
}

/// Parse dataValidation from a worksheet XML document.
fn parse_data_validations(doc: &XmlNode) -> Vec<DataValidation> {
    let mut validations: Vec<DataValidation> = Vec::new();

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "dataValidations" || name.local_name == "dataValidation" {
                    let items = if name.local_name == "dataValidations" {
                        inner
                    } else {
                        // Single dataValidation at sheet level
                        std::slice::from_ref(child)
                    };

                    for dv in items {
                        if let XmlNode::Element {
                            name: dv_name,
                            attributes: dv_attrs,
                            children: dv_inner,
                            ..
                        } = dv
                        {
                            if dv_name.local_name == "dataValidation" {
                                let mut dv_rule = DataValidation::default();

                                if let Some(sqref) = get_attr(dv_attrs, "sqref") {
                                    dv_rule.sqref = sqref.clone();
                                }
                                if let Some(r#type) = get_attr(dv_attrs, "type") {
                                    dv_rule.r#type = r#type.clone();
                                }
                                if let Some(op) = get_attr(dv_attrs, "operator") {
                                    dv_rule.operator = Some(op.clone());
                                }
                                if let Some(sd) = get_attr(dv_attrs, "allowBlank") {
                                    dv_rule.show_dropdown = Some(sd == "1" || sd == "true");
                                }
                                if let Some(se) = get_attr(dv_attrs, "showErrorMessage") {
                                    dv_rule.show_error = Some(se == "1" || se == "true");
                                }
                                if let Some(es) = get_attr(dv_attrs, "errorStyle") {
                                    dv_rule.error_style = Some(es.clone());
                                }
                                if let Some(et) = get_attr(dv_attrs, "errorTitle") {
                                    dv_rule.error_title = Some(et.clone());
                                }
                                if let Some(e) = get_attr(dv_attrs, "error") {
                                    dv_rule.error = Some(e.clone());
                                }
                                if let Some(pt) = get_attr(dv_attrs, "promptTitle") {
                                    dv_rule.prompt_title = Some(pt.clone());
                                }
                                if let Some(p) = get_attr(dv_attrs, "prompt") {
                                    dv_rule.prompt = Some(p.clone());
                                }

                                // Parse formula1 and formula2 children
                                for dv_child in dv_inner {
                                    if let XmlNode::Element {
                                        name: fc_name,
                                        children: fc_children,
                                        ..
                                    } = dv_child
                                    {
                                        let mut fval = String::new();
                                        extract_text_from_children(fc_children, &mut fval);
                                        if fc_name.local_name == "formula1" {
                                            dv_rule.formula1 =
                                                if fval.is_empty() { None } else { Some(fval) };
                                        } else if fc_name.local_name == "formula2" {
                                            dv_rule.formula2 =
                                                if fval.is_empty() { None } else { Some(fval) };
                                        }
                                    }
                                }

                                validations.push(dv_rule);
                            }
                        }
                    }
                }
            }
        }
    }

    validations
}

/// Parse table-related elements from a worksheet XML document.
///
/// `<tableParts><tablePart r:id="rIdN"/></tableParts>` references are resolved
/// through the worksheet's relationship map (r:id → part URI), not by guessing
/// `table{rId}.xml` from the relationship id (W7b).
fn parse_tables(
    doc: &XmlNode,
    package: &OpcPackage,
    ws_rels: &BTreeMap<String, String>,
) -> Vec<XlsxTable> {
    let mut tables: Vec<XlsxTable> = Vec::new();

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "tableParts" {
                    // This is a reference to external table parts
                    // The actual table definitions are in tableN.xml within the package
                    for tp in inner {
                        if let XmlNode::Element { attributes, .. } = tp {
                            // tablePart uses `r:id` (stored unsplit by the parser);
                            // fall back to a bare `id` for hand-written fixtures.
                            let id_attr =
                                get_attr(attributes, "r:id").or_else(|| get_attr(attributes, "id"));
                            let Some(id_attr) = id_attr else {
                                continue;
                            };
                            let table_uri = if let Some(uri) = ws_rels.get(id_attr) {
                                uri.clone()
                            } else {
                                // No relationship entry — guess the canonical path.
                                format!("xl/tables/table{}.xml", id_attr)
                            };
                            if let Ok(table_part) = find_part(package, &table_uri) {
                                if let Ok(table_doc) = parse_xml(&table_part.data) {
                                    if let Some(table) = parse_table_definition(&table_doc.root) {
                                        tables.push(table);
                                    }
                                }
                            }
                        }
                    }
                }
                if name.local_name == "legacyDrawings" {
                    // Skip legacy drawings
                }
            }
        }
    }

    tables
}

/// Parse a table definition from tableN.xml.
///
/// The `<table>` element is the document root of a table part (CT_Table);
/// hand-written fixtures may nest it, so both shapes are accepted.
fn parse_table_definition(doc: &XmlNode) -> Option<XlsxTable> {
    // Direct match: root element is <table>.
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = doc
    {
        if name.local_name == "table" {
            return build_table_from_attrs(attributes, children);
        }
    }
    // Nested fallback.
    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name: table_name,
                attributes: table_attrs,
                children: table_inner,
                ..
            } = child
            {
                if table_name.local_name == "table" {
                    if let Some(tbl) = build_table_from_attrs(table_attrs, table_inner) {
                        return Some(tbl);
                    }
                }
            }
        }
    }
    None
}

fn build_table_from_attrs(
    table_attrs: &BTreeMap<super::xml::TagName, String>,
    table_inner: &[XmlNode],
) -> Option<XlsxTable> {
    {
        let mut tbl = XlsxTable::default();

        if let Some(id) = get_attr(table_attrs, "id") {
            tbl.id = id.clone();
        }
        if let Some(name_val) = get_attr(table_attrs, "name") {
            tbl.name = name_val.clone();
        }
        if let Some(display_name) = get_attr(table_attrs, "displayName") {
            tbl.display_name = display_name.clone();
        }
        if let Some(ref_r) = get_attr(table_attrs, "ref") {
            tbl.ref_range = ref_r.clone();
        }
        if get_attr(table_attrs, "autofilter").is_some() {
            tbl.auto_filter = Some(true);
        }
        if let Some(tots) = get_attr(table_attrs, "totalsRowCount") {
            tbl.totals_row_shown = Some(tots == "1" || tots == "true");
        }

        // Parse tableColumn children.  The standard CT_Table layout nests
        // them inside a `<tableColumns>` wrapper (Excel and the AddTable
        // writer both emit that shape); bare `<tableColumn>` direct children
        // are accepted too (hand-written fixtures), so both resolve.  Missing
        // the nested form left every production table with an empty column
        // list — structured refs (C8/F7) could never resolve a column.
        for tc in table_inner {
            if let XmlNode::Element {
                name: tc_name,
                attributes: tc_attrs,
                children: tc_inner,
                ..
            } = tc
            {
                if tc_name.local_name == "tableColumn" {
                    let mut col = TableColumn::default();
                    if let Some(id) = get_attr(tc_attrs, "id") {
                        col.id = id.parse().unwrap_or(0);
                    }
                    if let Some(name_val) = get_attr(tc_attrs, "name") {
                        col.name = name_val.clone();
                    }
                    tbl.columns.push(col);
                } else if tc_name.local_name == "tableColumns" {
                    for tcc in tc_inner {
                        if let XmlNode::Element {
                            name: tcc_name,
                            attributes: tcc_attrs,
                            ..
                        } = tcc
                        {
                            if tcc_name.local_name == "tableColumn" {
                                let mut col = TableColumn::default();
                                if let Some(id) = get_attr(tcc_attrs, "id") {
                                    col.id = id.parse().unwrap_or(0);
                                }
                                if let Some(name_val) = get_attr(tcc_attrs, "name") {
                                    col.name = name_val.clone();
                                }
                                tbl.columns.push(col);
                            }
                        }
                    }
                }
            }
        }

        // Check for autoFilterElement
        for tc in table_inner {
            if let XmlNode::Element { name: af_name, .. } = tc {
                if af_name.local_name == "autoFilter" {
                    tbl.auto_filter = Some(true);
                }
            }
        }

        if !tbl.id.is_empty() || !tbl.name.is_empty() {
            return Some(tbl);
        }
    }
    None
}

/// Parse sheetProtection from a worksheet XML document.
fn parse_sheet_protection(doc: &XmlNode) -> Option<SheetProtection> {
    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name, attributes, ..
            } = child
            {
                if name.local_name == "sheetProtection" {
                    let mut sp = SheetProtection::default();

                    if let Some(pwd) = get_attr(attributes, "password") {
                        sp.password = Some(pwd.clone());
                    }
                    if let Some(s) = get_attr(attributes, "sheet") {
                        sp.sheet = Some(s == "1" || s == "true");
                    }
                    if let Some(o) = get_attr(attributes, "objects") {
                        sp.objects = Some(o == "1" || o == "true");
                    }
                    if let Some(sc) = get_attr(attributes, "scenarios") {
                        sp.scenarios = Some(sc == "1" || sc == "true");
                    }
                    if let Some(fc) = get_attr(attributes, "formatCells") {
                        sp.format_cells = Some(fc == "1" || fc == "true");
                    }
                    if let Some(fcm) = get_attr(attributes, "formatColumns") {
                        sp.format_columns = Some(fcm == "1" || fcm == "true");
                    }
                    if let Some(fr) = get_attr(attributes, "formatRows") {
                        sp.format_rows = Some(fr == "1" || fr == "true");
                    }
                    if let Some(ic) = get_attr(attributes, "insertColumns") {
                        sp.insert_columns = Some(ic == "1" || ic == "true");
                    }
                    if let Some(ir) = get_attr(attributes, "insertRows") {
                        sp.insert_rows = Some(ir == "1" || ir == "true");
                    }
                    if let Some(ih) = get_attr(attributes, "insertHyperlinks") {
                        sp.insert_hyperlinks = Some(ih == "1" || ih == "true");
                    }
                    if let Some(dc) = get_attr(attributes, "deleteColumns") {
                        sp.delete_columns = Some(dc == "1" || dc == "true");
                    }
                    if let Some(dr) = get_attr(attributes, "deleteRows") {
                        sp.delete_rows = Some(dr == "1" || dr == "true");
                    }
                    if let Some(slc) = get_attr(attributes, "selectLockedCells") {
                        sp.select_locked_cells = Some(slc == "1" || slc == "true");
                    }
                    if let Some(suc) = get_attr(attributes, "selectUnlockCells") {
                        sp.select_unlocked_cells = Some(suc == "1" || suc == "true");
                    }

                    return Some(sp);
                }
            }
        }
    }
    None
}

/// Parse pageSetup from a worksheet XML document.
fn parse_page_setup(doc: &XmlNode) -> Option<PageSetup> {
    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name, attributes, ..
            } = child
            {
                if name.local_name == "pageSetup" {
                    let mut ps = PageSetup::default();

                    if let Some(ps_id) = get_attr(attributes, "paperSize") {
                        ps.paper_size = ps_id.parse().ok();
                    }
                    if let Some(scale) = get_attr(attributes, "scale") {
                        ps.scale = scale.parse().ok();
                    }
                    if let Some(orient) = get_attr(attributes, "orientation") {
                        ps.orientation = Some(orient.clone());
                    }
                    if let Some(fpn) = get_attr(attributes, "firstPageNumber") {
                        ps.first_page_number = fpn.parse().ok();
                    }
                    if let Some(po) = get_attr(attributes, "pageOrder") {
                        ps.page_order = Some(po.clone());
                    }
                    if let Some(fw) = get_attr(attributes, "fitToWidth") {
                        ps.fit_to_width = fw.parse().ok();
                    }
                    if let Some(fh) = get_attr(attributes, "fitToHeight") {
                        ps.fit_to_height = fh.parse().ok();
                    }
                    if let Some(draft) = get_attr(attributes, "draft") {
                        ps.draft = Some(draft == "1" || draft == "true");
                    }
                    if let Some(ud) = get_attr(attributes, "useDefaults") {
                        ps.use_defaults = Some(ud == "1" || ud == "true");
                    }
                    if let Some(hdpi) = get_attr(attributes, "horizontalDpi") {
                        ps.horizontal_dpi = hdpi.parse().ok();
                    }
                    if let Some(vdpi) = get_attr(attributes, "verticalDpi") {
                        ps.vertical_dpi = vdpi.parse().ok();
                    }
                    if let Some(bw) = get_attr(attributes, "blackAndWhite") {
                        ps.black_and_white = Some(bw == "1" || bw == "true");
                    }
                    if let Some(pw) = get_attr(attributes, "pageWidth") {
                        ps.page_width = pw.parse().ok();
                    }
                    if let Some(ph) = get_attr(attributes, "pageHeight") {
                        ps.page_height = ph.parse().ok();
                    }

                    // Only return if we found at least one attribute
                    if ps.paper_size.is_some()
                        || ps.scale.is_some()
                        || ps.orientation.is_some()
                        || ps.first_page_number.is_some()
                        || ps.page_order.is_some()
                    {
                        return Some(ps);
                    }
                }
            }
        }
    }
    None
}

/// Parse printOptions from a worksheet XML document.
#[allow(dead_code)]
fn parse_print_options(doc: &XmlNode) {
    let _ = doc; // Currently collected for completeness, not exposed in Sheet IR yet
}

/// Parse headerFooter from a worksheet XML document.
fn parse_header_footer(doc: &XmlNode) -> Option<HeaderFooter> {
    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                attributes,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "headerFooter" {
                    let mut hf = HeaderFooter::default();

                    if let Some(df) = get_attr(attributes, "differentFirst") {
                        hf.different_first = Some(df == "1" || df == "true");
                    }
                    if let Some(de) = get_attr(attributes, "differentOddEven") {
                        hf.different_odd_even = Some(de == "1" || de == "true");
                    }
                    if let Some(awm) = get_attr(attributes, "alignWithMargins") {
                        hf.align_with_page_margins = Some(awm == "1" || awm == "true");
                    }
                    if let Some(swd) = get_attr(attributes, "scaleWithDoc") {
                        hf.scale_with_doc = Some(swd == "1" || swd == "true");
                    }

                    for hf_child in inner {
                        if let XmlNode::Element {
                            name: hf_child_name,
                            children: hf_children,
                            ..
                        } = hf_child
                        {
                            let mut text = String::new();
                            extract_text_from_children(hf_children, &mut text);
                            match hf_child_name.local_name.as_str() {
                                "oddHeader" => {
                                    hf.odd_header = if text.is_empty() { None } else { Some(text) }
                                }
                                "oddFooter" => {
                                    hf.odd_footer = if text.is_empty() { None } else { Some(text) }
                                }
                                "evenHeader" => {
                                    hf.even_header = if text.is_empty() { None } else { Some(text) }
                                }
                                "evenFooter" => {
                                    hf.even_footer = if text.is_empty() { None } else { Some(text) }
                                }
                                "firstHeader" => {
                                    hf.first_header =
                                        if text.is_empty() { None } else { Some(text) }
                                }
                                "firstFooter" => {
                                    hf.first_footer =
                                        if text.is_empty() { None } else { Some(text) }
                                }
                                _ => {}
                            }
                        }
                    }

                    if hf.odd_header.is_some()
                        || hf.odd_footer.is_some()
                        || hf.even_header.is_some()
                        || hf.even_footer.is_some()
                        || hf.first_header.is_some()
                        || hf.first_footer.is_some()
                    {
                        return Some(hf);
                    }
                }
            }
        }
    }
    None
}

/// Parse pageMargins from a worksheet XML document.
#[allow(dead_code)]
fn parse_page_margins(doc: &XmlNode) {
    let _ = doc; // Collected for completeness, not exposed in Sheet IR yet
}

/// Parse hyperlinks from a worksheet XML document.
fn parse_hyperlinks(doc: &XmlNode, rels: &BTreeMap<String, String>) -> Vec<Hyperlink> {
    let mut hyperlinks: Vec<Hyperlink> = Vec::new();

    if let XmlNode::Element { children, .. } = doc {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "hyperlinks" {
                    for hl in inner {
                        if let XmlNode::Element {
                            name: hl_name,
                            attributes: hl_attrs,
                            ..
                        } = hl
                        {
                            if hl_name.local_name == "hyperlink" {
                                let mut link = Hyperlink::default();

                                if let Some(ref_val) = get_attr(hl_attrs, "ref") {
                                    // Store the cell reference for display
                                    link.display_text = Some(ref_val.clone());
                                }
                                if let Some(r_id) = get_attr(hl_attrs, "r:id") {
                                    link.rid = Some(r_id.clone());
                                    // Resolve the r:id to an actual URL via relationships
                                    // (targets are pre-resolved by parse_worksheet_rels:
                                    // external URLs kept verbatim, part targets
                                    // normalized against xl/worksheets/).
                                    if let Some(target) = rels.get(r_id) {
                                        link.target = Some(target.clone());
                                    }
                                }
                                if let Some(tooltip) = get_attr(hl_attrs, "tooltip") {
                                    link.tooltip = Some(tooltip.clone());
                                }
                                if let Some(loc) = get_attr(hl_attrs, "location") {
                                    link.anchor = Some(loc.clone());
                                }
                                if let Some(anchor) = get_attr(hl_attrs, "anchor") {
                                    if link.anchor.is_none() {
                                        link.anchor = Some(anchor.clone());
                                    }
                                }

                                hyperlinks.push(link);
                            }
                        }
                    }
                }
            }
        }
    }

    hyperlinks
}

/// True when a rel target is a URI (not a package-relative part path) and must
/// be kept verbatim: absolute URLs, fragment anchors, and External rels.
fn is_uri_target(target: &str) -> bool {
    let t = target.trim_start();
    if t.starts_with('#') {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    lower.contains("://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("sms:")
        || lower.starts_with("file:")
        || lower.starts_with("ftp:")
}

/// Resolve a relative relationship `target` against the directory of
/// `base_uri` (the source part), producing a package part URI (W7c).
fn resolve_part_uri(base_uri: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let dir = match base_uri.rfind('/') {
        Some(p) => &base_uri[..p],
        None => "",
    };
    let mut stack: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            s => stack.push(s),
        }
    }
    stack.join("/")
}

/// Parse worksheet relationships for resolving r:id references (hyperlinks, drawings, etc.)
///
/// The rels part for `xl/worksheets/sheet1.xml` is `xl/worksheets/_rels/sheet1.xml.rels`.
/// Relative targets are resolved against the worksheet directory; URI-style and
/// `TargetMode="External"` targets are kept verbatim (W7c).
fn parse_worksheet_rels(package: &OpcPackage, sheet_uri: &str) -> BTreeMap<String, String> {
    let mut rels: BTreeMap<String, String> = BTreeMap::new();

    let rels_uri = match sheet_uri.rfind('/') {
        Some(pos) => format!("{}/_rels/{}.rels", &sheet_uri[..pos], &sheet_uri[pos + 1..]),
        None => format!("_rels/{}.rels", sheet_uri),
    };

    if let Ok(part) = find_part(package, &rels_uri) {
        if let Ok(doc) = parse_xml(&part.data) {
            if let XmlNode::Element { children, .. } = &doc.root {
                for child in children {
                    if let XmlNode::Element {
                        name, attributes, ..
                    } = child
                    {
                        if name.local_name == "Relationship" {
                            if let (Some(id), Some(target)) =
                                (get_attr(attributes, "Id"), get_attr(attributes, "Target"))
                            {
                                let mode = get_attr(attributes, "TargetMode")
                                    .map(|s| s.as_str())
                                    .unwrap_or("");
                                let resolved = if mode.eq_ignore_ascii_case("External")
                                    || is_uri_target(target)
                                {
                                    target.clone()
                                } else {
                                    resolve_part_uri(sheet_uri, target)
                                };
                                rels.insert(id.clone(), resolved);
                            }
                        }
                    }
                }
            }
        }
    }

    rels
}

/// Parse definedNames from workbook.xml.
fn parse_defined_names(package: &OpcPackage) -> Vec<DefinedName> {
    let mut defined_names: Vec<DefinedName> = Vec::new();

    let part = match find_part(package, "xl/workbook.xml") {
        Ok(p) => p,
        Err(_) => return defined_names,
    };

    let doc = match parse_xml(&part.data) {
        Ok(d) => d,
        Err(_) => return defined_names,
    };

    if let XmlNode::Element { children, .. } = &doc.root {
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "definedNames" {
                    for dn in inner {
                        if let XmlNode::Element {
                            name: dn_name,
                            attributes: dn_attrs,
                            children: dn_inner,
                            ..
                        } = dn
                        {
                            if dn_name.local_name == "definedName" {
                                let mut defined = DefinedName::default();

                                if let Some(name_val) = get_attr(dn_attrs, "name") {
                                    defined.name = name_val.clone();
                                }
                                if let Some(ref_formula) = get_attr(dn_attrs, "localSheetId") {
                                    defined.local_sheet_id = ref_formula.parse().ok();
                                }
                                if let Some(builtin) = get_attr(dn_attrs, "builtin") {
                                    defined.builtin = Some(builtin == "1" || builtin == "true");
                                }
                                if let Some(comment) = get_attr(dn_attrs, "comment") {
                                    defined.comment = Some(comment.clone());
                                }
                                if let Some(hidden) = get_attr(dn_attrs, "hidden") {
                                    defined.hidden = Some(hidden == "1" || hidden == "true");
                                }

                                // The ref formula is the text content of the element
                                let mut ref_formula = String::new();
                                extract_text_from_children(dn_inner, &mut ref_formula);
                                defined.ref_formula = if ref_formula.is_empty() {
                                    String::new()
                                } else {
                                    ref_formula
                                };

                                if !defined.name.is_empty() && !defined.ref_formula.is_empty() {
                                    defined_names.push(defined);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    defined_names
}

// ===========================================================================
// B3 (audit R5/R6/R24): sheet state, tabColor, and cell comments
// ===========================================================================

/// Find the comments part URI declared by a worksheet's relationships.
///
/// The comments relationship type ends with `/comments`
/// (`…/officeDocument/2006/relationships/comments`). The target is resolved
/// relative to the worksheet part — this handles both the Excel form
/// (`../comments1.xml`) and the absolute form openpyxl writes
/// (`/xl/comments/comment1.xml`). Returns `None` when the worksheet declares
/// no comments relationship (the common case — most sheets carry no
/// comments) or when the target is external.
fn find_comments_part_uri(package: &OpcPackage, sheet_uri: &str) -> Option<String> {
    let rels_uri = match sheet_uri.rfind('/') {
        Some(pos) => format!("{}/_rels/{}.rels", &sheet_uri[..pos], &sheet_uri[pos + 1..]),
        None => format!("_rels/{}.rels", sheet_uri),
    };
    let part = find_part(package, &rels_uri).ok()?;
    let doc = parse_xml(&part.data).ok()?;
    if let XmlNode::Element { children, .. } = &doc.root {
        for child in children {
            if let XmlNode::Element {
                name, attributes, ..
            } = child
            {
                if name.local_name == "Relationship" {
                    let is_comments = get_attr(attributes, "Type")
                        .map(|t| t.ends_with("/comments"))
                        .unwrap_or(false);
                    if !is_comments {
                        continue;
                    }
                    if let Some(target) = get_attr(attributes, "Target") {
                        let mode = get_attr(attributes, "TargetMode")
                            .map(|s| s.as_str())
                            .unwrap_or("");
                        if mode.eq_ignore_ascii_case("External") || is_uri_target(target) {
                            return None;
                        }
                        return Some(resolve_part_uri(sheet_uri, target));
                    }
                }
            }
        }
    }
    None
}

/// Parse a worksheet's comments part into [`SheetComment`]s (B3 — audit R24).
///
/// Part shape: `<comments><authors><author>…</author></authors><commentList>
/// <comment ref="A1" authorId="0"><text><t>…</t></text></comment>…</commentList>
/// </comments>`. Rich runs inside `<text>` flatten to plain text (v1 scope —
/// [`extract_text_from_children`] walks `<t>` and `<r><t>` alike).
///
/// No comments relationship → empty vec, no diagnostics (normal case).
/// Malformed input produces diagnostics, never silent wrong values (INV-2):
/// * the rels-declared part missing from the package → `OOX-W-020`;
/// * the part not parsing → the parser's own diagnostics;
/// * a `<comment>` without `ref` → skipped with `OOX-W-020`;
/// * an `authorId` that does not resolve → empty author + `OOX-W-020`
///   (once per distinct bad index).
fn parse_sheet_comments(
    package: &OpcPackage,
    sheet_uri: &str,
    sheet_name: &str,
    diags: &mut Vec<Diagnostic>,
) -> Vec<SheetComment> {
    let mut comments: Vec<SheetComment> = Vec::new();
    let Some(uri) = find_comments_part_uri(package, sheet_uri) else {
        return comments;
    };
    let part = match find_part(package, &uri) {
        Ok(p) => p,
        Err(_) => {
            diags.push(Diagnostic::new(
                "OOX-W-020",
                Severity::Warning,
                format!(
                    "sheet '{}': comments part '{}' declared by worksheet rels but missing from package",
                    sheet_name, uri
                ),
            ));
            return comments;
        }
    };
    let doc = match parse_xml(&part.data) {
        Ok(d) => d,
        Err(mut e) => {
            diags.append(&mut e);
            return comments;
        }
    };

    // Authors table (document order = authorId index).
    let mut authors: Vec<String> = Vec::new();
    collect_comment_authors(&doc.root, &mut authors);

    // Comments, in document order.
    let mut bad_author_seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    collect_sheet_comments(
        &doc.root,
        sheet_name,
        &authors,
        &mut bad_author_seen,
        diags,
        &mut comments,
    );
    comments
}

/// Recursively collect `<author>` texts (the comments part authors table).
fn collect_comment_authors(node: &XmlNode, out: &mut Vec<String>) {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == "author" {
            let mut text = String::new();
            extract_text_from_children(children, &mut text);
            out.push(text);
        }
        for child in children {
            collect_comment_authors(child, out);
        }
    }
}

/// Recursively collect `<comment ref=… authorId=…>` entries into `out`.
fn collect_sheet_comments(
    node: &XmlNode,
    sheet_name: &str,
    authors: &[String],
    bad_author_seen: &mut std::collections::HashSet<String>,
    diags: &mut Vec<Diagnostic>,
    out: &mut Vec<SheetComment>,
) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "comment" {
            let ordinal = out.len();
            if let Some(cell_ref) = get_attr(attributes, "ref") {
                let author_id = get_attr(attributes, "authorId").cloned();
                let author = match author_id.as_deref().and_then(|s| s.parse::<usize>().ok()) {
                    Some(idx) => authors.get(idx).cloned().unwrap_or_default(),
                    None => String::new(),
                };
                // INV-2: an unresolvable authorId is a defect — warn once per
                // distinct index, keep the comment (empty author is honest).
                if let Some(aid) = author_id.as_deref() {
                    let resolves = aid.parse::<usize>().ok().is_some_and(|i| i < authors.len());
                    if !resolves && bad_author_seen.insert(aid.to_string()) {
                        diags.push(Diagnostic::new(
                            "OOX-W-020",
                            Severity::Warning,
                            format!(
                                "sheet '{}': comment on {} has unresolvable authorId '{}' ({} authors)",
                                sheet_name,
                                cell_ref,
                                aid,
                                authors.len()
                            ),
                        ));
                    }
                }
                let mut text = String::new();
                for child in children {
                    if let XmlNode::Element {
                        name: cn,
                        children: ci,
                        ..
                    } = child
                    {
                        if cn.local_name == "text" {
                            extract_text_from_children(ci, &mut text);
                        }
                    }
                }
                out.push(SheetComment {
                    id: ElementId::derive(
                        "comment",
                        &[sheet_name, cell_ref.as_str(), &ordinal.to_string()],
                        &author,
                    ),
                    cell_ref: cell_ref.clone(),
                    author,
                    text,
                });
            } else {
                // INV-2: a comment without an anchor cell is malformed —
                // skip it, but say so.
                diags.push(Diagnostic::new(
                    "OOX-W-020",
                    Severity::Warning,
                    format!(
                        "sheet '{}': comment element without ref attribute skipped",
                        sheet_name
                    ),
                ));
            }
        }
        for child in children {
            collect_sheet_comments(child, sheet_name, authors, bad_author_seen, diags, out);
        }
    }
}

/// Parse the worksheet `<sheetPr><tabColor>` element (B3 — audit R6).
///
/// Returns the raw `rgb` attribute value (typically 8-digit ARGB, e.g.
/// `"FFE2483A"`) verbatim. A `<tabColor>` using the `indexed`/`theme` form
/// carries no hex string and yields `None` (v1 limitation — documented).
///
/// COLOR CONVENTION (B3 audit §9.5 — INCONSISTENT BY DESIGN, documented):
/// font/fill colors surface as 6-char RGB (alpha stripped in
/// `cell_style_info_to_ir` / the patternFill path — the IR's documented
/// convention, same as `CellRun::color`), while `tab_color` surfaces the
/// raw 8-char ARGB verbatim because tabColor is NOT part of the cell-style
/// normalization path — it is a raw-attribute pass-through.  Unifying
/// either way would change surface output (golden CONTENT drift + a
/// breaking change for consumers of one of the two conventions), so the
/// split is kept and documented rather than silently "unified".
fn parse_tab_color(root: &XmlNode) -> Option<String> {
    let mut found: Option<String> = None;
    fn walk(node: &XmlNode, found: &mut Option<String>) {
        if found.is_some() {
            return;
        }
        if let XmlNode::Element {
            name, attributes, ..
        } = node
        {
            if name.local_name == "tabColor" {
                if let Some(rgb) = get_attr(attributes, "rgb") {
                    *found = Some(rgb.clone());
                    return;
                }
            }
        }
        if let XmlNode::Element { children, .. } = node {
            for child in children {
                walk(child, found);
            }
        }
    }
    walk(root, &mut found);
    found
}

/// Convert a resolved [`CellStyleInfo`] into the IR [`SheetCellStyle`],
/// normalizing every color to the IR's 6-digit RGB convention (alpha
/// stripped — the same convention as [`CellRun::color`]).
fn cell_style_info_to_ir(info: &CellStyleInfo) -> gp_core::ir::SheetCellStyle {
    fn strip_alpha(rgb: &str) -> String {
        if rgb.len() >= 8 {
            rgb[rgb.len() - 6..].to_string()
        } else {
            rgb.to_string()
        }
    }
    fn line_to_ir(l: &Option<BorderLine>) -> Option<gp_core::ir::SheetBorderLine> {
        l.as_ref().map(|line| gp_core::ir::SheetBorderLine {
            style: line.style.clone(),
            color: line.color.as_deref().map(strip_alpha),
        })
    }
    let mut style = gp_core::ir::SheetCellStyle::default();
    if let Some(f) = &info.font {
        style.font = Some(gp_core::ir::SheetCellFont {
            name: f.name.clone(),
            size_pt: f.sz,
            bold: f.bold,
            italic: f.italic,
            underline: f.underline,
            color: f.color.as_deref().map(strip_alpha),
        });
    }
    if let Some(fill) = &info.fill {
        style.fill = fill
            .pattern_fill
            .as_ref()
            .map(|pf| gp_core::ir::SheetCellFill {
                pattern_type: pf.pattern.clone(),
                fg_color: pf.fg_color.as_deref().map(strip_alpha),
                bg_color: pf.bg_color.as_deref().map(strip_alpha),
            });
    }
    if let Some(b) = &info.border {
        style.border = Some(gp_core::ir::SheetCellBorder {
            left: line_to_ir(&b.left),
            right: line_to_ir(&b.right),
            top: line_to_ir(&b.top),
            bottom: line_to_ir(&b.bottom),
            diagonal: line_to_ir(&b.diagonal),
        });
    }
    if let Some(a) = &info.alignment {
        style.alignment = Some(gp_core::ir::SheetCellAlignment {
            horizontal: a.horizontal.clone(),
            vertical: a.vertical.clone(),
            wrap_text: a.wrap_text,
            text_rotation: a.text_rotation,
        });
    }
    style
}

/// Parse a single sheet's worksheet XML into a Sheet IR.
///
/// C8: `sheet_position` is the sheet's 0-based position in the workbook
/// (matches `localSheetId` on defined names — Excel convention) and
/// `defined_names` are the workbook's defined names, both consumed by
/// formula evaluation (F5 named ranges).
///
/// C8: `diags` is the CALLER's diagnostic vector — sheet-level diagnostics
/// (formula GP-F-0xx parity/refusal findings, per-sheet OOX-R020, style and
/// comment warnings) used to die in a function-local vec that `Ok(Sheet)`
/// dropped, so `ReadResult.diagnostics` never carried them (caught by
/// `test_c8_named_range_and_structured_ref_production_resolution`).
#[allow(clippy::too_many_arguments)]
fn read_sheet(
    package: &OpcPackage,
    sheet_name: &str,
    sheet_id: &str,
    state: Option<String>,
    sheet_position: usize,
    defined_names: &[DefinedName],
    shared_strings: &[SstString],
    styles: &XlsxStyles,
    date1904: bool,
    diags: &mut Vec<Diagnostic>,
) -> Result<Sheet, Vec<Diagnostic>> {
    // Resolve worksheet part URI
    let sheet_uri = resolve_sheet_part(package, sheet_id)?;
    let part = find_part(package, &sheet_uri)?;

    let doc = parse_xml(&part.data)?;

    // Parse worksheet relationships for r:id resolution
    let ws_rels = parse_worksheet_rels(package, &sheet_uri);

    // B3 (audit R6/R24): tab color + cell comments.
    let tab_color = parse_tab_color(&doc.root);
    let comments = parse_sheet_comments(package, &sheet_uri, sheet_name, &mut *diags);
    // B3: dedupe key for out-of-range cellXfs warnings (once per distinct
    // bad index per sheet — never per cell).
    let mut bad_xf_seen: std::collections::HashSet<usize> = std::collections::HashSet::new();

    // Look for sheetData
    let mut sheet_rows: Vec<SheetRow> = Vec::new();
    let mut row_indices: Vec<usize> = Vec::new();
    let mut merged_ranges: Vec<MergedRange> = Vec::new();

    if let XmlNode::Element { children, .. } = &doc.root {
        // First, parse mergeCells
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "mergeCells" {
                    for mc in inner {
                        if let XmlNode::Element {
                            name: mc_name,
                            attributes,
                            ..
                        } = mc
                        {
                            if mc_name.local_name == "mergeCell" {
                                if let Some(ref_val) = get_attr(attributes, "ref") {
                                    let (sr, sc, er, ec) = merged_range_ref(ref_val);
                                    let merge_path = format!(
                                        "merged:{}:{}-{}-{}-{}",
                                        sheet_name, sr, sc, er, ec
                                    );
                                    merged_ranges.push(MergedRange {
                                        id: ElementId::derive(
                                            "merged_range",
                                            &[&merge_path],
                                            &ref_val,
                                        ),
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
        }

        // Then parse sheetData â†’ rows â†’ cells
        for child in children {
            if let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            {
                if name.local_name == "sheetData" {
                    for row_elem in inner {
                        if let XmlNode::Element {
                            name: row_name,
                            attributes,
                            children: cells,
                            ..
                        } = row_elem
                        {
                            if row_name.local_name == "row" {
                                let row_num = get_attr(attributes, "r")
                                    .and_then(|v| v.parse::<usize>().ok())
                                    .unwrap_or(1)
                                    - 1;

                                let mut height: Option<f64> = None;
                                row_indices.push(row_num);

                                let mut hidden: Option<bool> = None;

                                if let Some(h) = get_attr(attributes, "ht") {
                                    if let Ok(val) = h.parse::<f64>() {
                                        height = Some(val);
                                    }
                                } else if let Some(h) = get_attr(attributes, "height") {
                                    if let Ok(val) = h.parse::<f64>() {
                                        height = Some(val);
                                    }
                                }

                                if let Some(h) = get_attr(attributes, "hidden") {
                                    hidden = Some(h == "1" || h == "true");
                                }

                                // Parse cells in this row
                                let mut row_cells: Vec<SheetCell> = Vec::new();
                                for cell_elem in cells {
                                    if let Some(cell) = parse_cell(
                                        cell_elem,
                                        shared_strings,
                                        styles,
                                        row_num,
                                        &mut *diags,
                                        &mut bad_xf_seen,
                                        date1904,
                                    ) {
                                        row_cells.push(cell);
                                    }
                                }

                                let row_id = ElementId::derive(
                                    "sheet_row",
                                    &[sheet_name, &format!("row:{}", row_num)],
                                    &format!("row:{}", row_num),
                                );
                                sheet_rows.push(SheetRow {
                                    id: row_id,
                                    cells: row_cells,
                                    height,
                                    hidden,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    // Parse row dimensions from sheetData rows that have height/hidden
    let row_dimensions = parse_row_dimensions_from_data(&sheet_rows, &row_indices);

    // Parse sheetViews and freeze_panes
    let (sheet_views, freeze_panes) = parse_sheet_views(&doc.root);

    // Parse column dimensions
    let column_dimensions = parse_column_dimensions(&doc.root);

    // Parse autoFilter
    let auto_filter = parse_auto_filter_from_worksheet(&doc.root);

    // Parse conditionalFormatting
    let conditional_formats = parse_conditional_formats(&doc.root);

    // Parse dataValidation
    let data_validations = parse_data_validations(&doc.root);

    // Parse table parts / tables (r:id resolved through worksheet rels)
    let tables = parse_tables(&doc.root, package, &ws_rels);

    // Parse sheetProtection
    let protection = parse_sheet_protection(&doc.root);

    // Parse pageSetup
    let page_setup = parse_page_setup(&doc.root);

    // Parse headerFooter
    let header_footer = parse_header_footer(&doc.root);

    // Parse hyperlinks
    let hyperlinks = parse_hyperlinks(&doc.root, &ws_rels);

    // Formula evaluation (C15; C8/F5+F7: named ranges + structured refs)
    evaluate_sheet_formulas(
        &sheet_rows,
        sheet_name,
        sheet_position,
        defined_names,
        &tables,
        &mut *diags,
    );

    diags.push(Diagnostic::new(
        "OOX-R020",
        Severity::Info,
        format!(
            "sheet '{}': {} rows, {} merged ranges",
            sheet_name,
            sheet_rows.len(),
            merged_ranges.len()
        ),
    ));

    let sheet_id_elem = ElementId::derive("sheet", &[sheet_name], &sheet_name);
    Ok(Sheet {
        id: sheet_id_elem,
        name: sheet_name.to_string(),
        state,
        tab_color,
        comments,
        rows: sheet_rows,
        merged_ranges,
        header_row: None,
        footer_row: None,
        hyperlinks,
        column_dimensions,
        row_dimensions,
        freeze_panes,
        sheet_views,
        auto_filter,
        conditional_formats,
        data_validations,
        tables,
        protection,
        page_setup,
        header_footer,
    })
}

/// Parse a single cell element into a SheetCell.
///
/// `bad_xf_seen` collects the out-of-range cellXfs indices already reported
/// for this sheet, so the INV-2 warning fires once per distinct bad index
/// instead of once per cell (B3).
///
/// F2: `date1904` is the workbook's date system (`workbook.xml`
/// `<workbookPr date1904>`) — it selects the epoch for resolving
/// date-formatted serials into [`SheetCell::typed_value`].
fn parse_cell(
    cell_elem: &XmlNode,
    shared_strings: &[SstString],
    styles: &XlsxStyles,
    row_num: usize,
    diags: &mut Vec<Diagnostic>,
    bad_xf_seen: &mut std::collections::HashSet<usize>,
    date1904: bool,
) -> Option<SheetCell> {
    let XmlNode::Element {
        name: _,
        attributes,
        children,
        ..
    } = cell_elem
    else {
        return None;
    };

    // Get cell reference (e.g., "A1")
    let ref_val = get_attr(attributes, "r").map(|s| s.as_str())?;
    let (col, row) = cell_ref_to_coords(ref_val);

    // Get cell type
    let cell_type = get_attr(attributes, "t").map(|s| s.as_str()).unwrap_or("n");

    // Get style index
    let style_idx = get_attr(attributes, "s").map(|s| s.as_str());
    let style_name = style_idx.and_then(|si| {
        if let Ok(idx) = si.parse::<usize>() {
            if idx < styles.style_names.len() {
                return Some(styles.style_names[idx].clone());
            }
        }
        None
    });

    // B3: resolve the FULL cell style (number format + font/fill/border/
    // alignment) through the styles.xml tables when the cell carries an `s`
    // (cellXfs) index. Resolution happens at READ time — the lookup is a
    // bounded table index plus small-struct clone per styled cell, and the
    // B3 scope requires the resolved values in the IR. Unstyled cells (no
    // `s` attribute) stay `None`: they inherit the workbook defaults
    // (cellXfs[0]), which are not repeated per cell.
    //
    // The number-format resolution gains the built-in numFmtId fallback
    // (resolve_cell_style): openpyxl writes e.g. "0.00%" as built-in id 10
    // with no custom <numFmt>, which the old custom-table-only lookup
    // missed (audit R12 parity).
    let resolved_style = match style_idx.and_then(|si| si.parse::<usize>().ok()) {
        Some(idx) if idx < styles.cell_xfs.len() => Some(resolve_cell_style(styles, idx)),
        Some(idx) => {
            // INV-2: an unresolvable style index is a real defect — report
            // it once per distinct index per sheet, never silently.
            if bad_xf_seen.insert(idx) {
                diags.push(Diagnostic::new(
                    "OOX-W-020",
                    Severity::Warning,
                    format!(
                        "sheet cell {} style index {} out of range ({} cellXfs); cell style unresolved",
                        ref_val,
                        idx,
                        styles.cell_xfs.len()
                    ),
                ));
            }
            None
        }
        None => None,
    };
    let number_format = resolved_style.as_ref().and_then(|r| r.num_format.clone());
    let cell_style = resolved_style.as_ref().map(cell_style_info_to_ir);

    // Extract values and formulas
    let mut value: Option<String> = None;
    let mut formula: Option<String> = None;
    let mut cached_value: Option<String> = None;
    let mut cell_rich: Option<Vec<gp_core::ir::CellRun>> = None;

    for child in children {
        if let XmlNode::Element {
            name: child_name,
            children: inner,
            ..
        } = child
        {
            // <v> - value
            if child_name.local_name == "v" {
                if let XmlNode::Element {
                    children: v_children,
                    ..
                } = child
                {
                    let mut text = String::new();
                    extract_text_from_children(v_children, &mut text);
                    cached_value = if text.is_empty() {
                        None
                    } else {
                        Some(text.clone())
                    };

                    // For t="n" cells, value == cached_value
                    if cell_type == "n" {
                        value = Some(text.clone());
                    }

                    // For t="s" cells, <v> contains the shared string INDEX.
                    //
                    // DELIBERATE SEMANTICS (B3 audit §9.5 — documented, not
                    // "fixed"): `value` is the RESOLVED string (via SST) and
                    // `cached_value` keeps the RAW <v> text — the SST index.
                    // This is honest raw-cache semantics: `cached_value` is
                    // the literal cache payload a consumer would diff against
                    // the SST, and the display chain prefers `value` anyway
                    // (ir_convert: value → cached_value → formula), so the
                    // surface never shows a bare index for a resolvable
                    // t="s" cell.  Resolving cached_value here would destroy
                    // the raw-cache meaning and mislead SST-diffing
                    // consumers; the blemish is documentation-only.
                    if cell_type == "s" {
                        if let Ok(idx) = text.trim().parse::<usize>() {
                            if idx < shared_strings.len() {
                                let entry = &shared_strings[idx];
                                value = Some(entry.text.clone());
                                // B3 (audit R11): Excel's native encoding
                                // stores per-run formatting inside the SST —
                                // carry the runs through when present.
                                if entry.rich.is_some() {
                                    cell_rich = entry.rich.clone();
                                }
                            } else {
                                diags.push(Diagnostic::new(
                                    "OOX-W-020",
                                    Severity::Warning,
                                    format!(
                                        "shared string index {} out of range ({} strings)",
                                        idx,
                                        shared_strings.len()
                                    ),
                                ));
                            }
                        }
                    }
                }
            }

            // <f> - formula
            if child_name.local_name == "f" {
                if let XmlNode::Element {
                    children: f_children,
                    ..
                } = child
                {
                    let mut text = String::new();
                    extract_text_from_children(f_children, &mut text);
                    formula = if text.is_empty() { None } else { Some(text) };
                }
            }

            // <is> - inline string with optional rich runs (t="inlineStr")
            if child_name.local_name == "is" {
                let (plain, rich) = parse_rich_runs_from_is(inner);
                if !plain.is_empty() {
                    value = Some(plain);
                }
                if !rich.is_empty() {
                    cell_rich = Some(rich);
                }
            }

            // <t> - string result (t="str")
            if child_name.local_name == "t" {
                if let XmlNode::Text { text, .. } = child {
                    if cell_type == "str" {
                        // String formula result
                        value = if text.is_empty() {
                            None
                        } else {
                            Some(text.clone())
                        };
                    }
                }
            }
        }
    }

    // For t="b" (boolean), value is "TRUE" or "FALSE"
    if cell_type == "b" {
        if let Some(cv) = &cached_value {
            value = if cv == "1" {
                Some("true".to_string())
            } else {
                Some("false".to_string())
            };
        }
    }

    // For t="e" (error), value is the error text
    if cell_type == "e" {
        if let Some(cv) = &cached_value {
            value = Some(cv.clone());
        }
    }

    // If no value but there's a formula, use cached_value as value
    let final_value = if value.is_some() {
        value
    } else {
        cached_value.clone()
    };

    // F2 (xlsx read remainder): the cell's data type + typed value, in
    // openpyxl-3.1.5 reader semantics (see [`SheetCell::data_type`] /
    // [`SheetCell::typed_value`] in the IR for the full mapping).  The
    // precedence mirrors openpyxl's `parse_cell`: a `<f>` child wins over
    // the `t` attribute (formula cells are `f`), then the `t` dispatch
    // (s/inlineStr/str fold to `s`; b → real bool; e keeps the error text
    // as `value`), then the numeric family — where a DATE numFmt resolves
    // the serial to an ISO 8601 `typed_value` (the raw serial stays in
    // `value`; a non-date numFmt stays `n`, never fabricated).  Cells with
    // neither value nor formula carry no data type (nothing to type).
    let mut data_type: Option<String> = None;
    let mut typed_value: Option<serde_json::Value> = None;
    if final_value.is_some() || formula.is_some() {
        if formula.is_some() {
            data_type = Some("f".to_string());
        } else {
            match cell_type {
                "s" | "inlineStr" | "str" => data_type = Some("s".to_string()),
                "b" => {
                    data_type = Some("b".to_string());
                    typed_value = Some(serde_json::Value::Bool(
                        cached_value.as_deref() == Some("1"),
                    ));
                }
                "e" => data_type = Some("e".to_string()),
                "d" => {
                    // ECMA ISO-8601 date cell: the <v> text is already ISO
                    // 8601; openpyxl parses and re-formats it, stichos keeps
                    // the raw text as the typed value (no re-formatting).
                    data_type = Some("d".to_string());
                    typed_value = final_value.clone().map(serde_json::Value::String);
                }
                "n" => {
                    let serial = final_value
                        .as_deref()
                        .and_then(|v| v.trim().parse::<f64>().ok());
                    let num_fmt_id = style_idx
                        .and_then(|si| si.parse::<usize>().ok())
                        .and_then(|idx| styles.cell_xfs.get(idx).map(|xf| xf.num_fmt_id));
                    let is_date = num_fmt_id.map(|id| num_fmt_is_date(styles, id)) == Some(true);
                    match (serial, is_date) {
                        (Some(v), true) => {
                            data_type = Some("d".to_string());
                            typed_value =
                                excel_serial_to_iso(v, date1904).map(serde_json::Value::String);
                        }
                        _ => data_type = Some("n".to_string()),
                    }
                }
                // Malformed / extension `t` value: surface it verbatim —
                // never silently re-typed (openpyxl passes unknown types
                // through the same way).
                other => data_type = Some(other.to_string()),
            }
        }
    }

    // Use a simplified ID path
    let cell_path = format!("{}:{}", ref_val, row_num);
    let cell_id = ElementId::derive("sheet_cell", &[&cell_path], &cell_path);

    Some(SheetCell {
        id: cell_id,
        row,
        col,
        value: final_value,
        formula,
        cached_value,
        style_name,
        number_format,
        rich: cell_rich,
        style: cell_style,
        data_type,
        typed_value,
    })
}

/// Evaluate formulas across all cells in a sheet, adding diagnostics for
/// refused formulas and parity mismatches.
///
/// C8: the evaluation context additionally resolves workbook defined names
/// (single-cell refs only — `localSheetId` matches the sheet's 0-based
/// position per the Excel convention, and sheet-local names win over
/// workbook-global ones) and structured table references (`Table1[Col]`,
/// current-row `[Col]` / `[@Col]`) against this sheet's tables.  Anything
/// unresolvable stays on the honest GP-F-040 / GP-F-023 paths — no
/// fabricated values.
fn evaluate_sheet_formulas(
    rows: &[SheetRow],
    sheet_name: &str,
    sheet_position: usize,
    defined_names: &[DefinedName],
    tables: &[XlsxTable],
    diags: &mut Vec<Diagnostic>,
) {
    // Build a cell map: cell_ref (e.g., "A1") -> cell value
    let mut cell_map: HashMap<String, CachedCellValue> = HashMap::new();
    for row in rows {
        for cell in &row.cells {
            let ref_name = col_to_ref(cell.col, cell.row);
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

    // C8/F5: partition defined names — this sheet's locals (localSheetId ==
    // 0-based sheet position, Excel convention) and workbook globals.
    // Names local to OTHER sheets are not visible here.
    let mut local_ranges: HashMap<String, String> = HashMap::new();
    let mut global_ranges: HashMap<String, String> = HashMap::new();
    for dn in defined_names {
        match dn.local_sheet_id {
            Some(id) if id == sheet_position as i32 => {
                local_ranges.insert(dn.name.to_lowercase(), dn.ref_formula.clone());
            }
            None => {
                global_ranges.insert(dn.name.to_lowercase(), dn.ref_formula.clone());
            }
            _ => {}
        }
    }

    // Build context
    let ctx = XlsxCellContext {
        cell_map,
        local_ranges,
        global_ranges,
        tables,
        sheet_name,
        current: std::cell::Cell::new(None),
    };

    // Evaluate each formula
    for row in rows {
        for cell in &row.cells {
            if let Some(ref formula_str) = cell.formula {
                // Strip leading '=' if present
                let formula = formula_str.trim_start_matches('=');

                // Step 1: Check for hostile/unrefused formulas
                //
                // C8/F7: the external-workbook bracket rule is exempted
                // only when the brackets are the SOLE refusal trigger and
                // the formula parses cleanly — i.e. it is a structured
                // table reference (Table1[Col], [Col], [@Col]).  Real
                // external references ([Book.xlsx]Sheet1!A1) fail to
                // parse and stay refused (GP-F-001); the exemption is
                // strictly narrower than the status quo.
                if let Some(code) = check_refusal(formula) {
                    let structured_ref = code == GpFCode::ExternalWorkbook
                        && check_refusal_no_external(formula).is_none()
                        && parse_formula(formula).is_ok();
                    if !structured_ref {
                        let code_str = gp_f_code_str(code);
                        diags.push(Diagnostic::new(
                            code_str.to_string(),
                            Severity::Warning,
                            format!(
                                "sheet '{}': formula refused ({}): {}",
                                sheet_name, code_str, formula
                            ),
                        ));
                        // Use cached value only - already in cell
                        continue;
                    }
                }

                // Step 2: Parse and evaluate
                match parse_formula(formula) {
                    Ok(node) => {
                        // C8/F7: position the context at the formula cell
                        // (current-row structured refs [Col] / [@Col]).
                        ctx.set_current(cell.row, cell.col);
                        // Try to evaluate with available cell context
                        if let Some(eval_result) = evaluate(&node, &ctx) {
                            // C8/F7: engine refusals (GP-F-022/023 embedded
                            // in the error message) surface as honest
                            // diagnostics carrying the engine's code; the
                            // cached value stands (parity is not meaningful
                            // for a refusal).
                            if let EvalResult::Error(ref msg) = eval_result {
                                if let Some(code) = embedded_refusal_code(msg) {
                                    diags.push(Diagnostic::new(
                                        code,
                                        Severity::Warning,
                                        format!(
                                            "sheet '{}': formula {} — {}",
                                            sheet_name, formula, msg
                                        ),
                                    ));
                                    continue;
                                }
                            }
                            let computed_str = eval_result_to_string(&eval_result);
                            let cached = cell.cached_value.as_deref();

                            // Step 3: Parity check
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
                                            "sheet '{}': stale cache on {} â€” cached={}, computed={}",
                                            sheet_name,
                                            col_to_ref(cell.col, cell.row),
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
                                            "sheet '{}': no cache on {} â€” computed={}",
                                            sheet_name,
                                            col_to_ref(cell.col, cell.row),
                                            computed_str
                                        ),
                                    ));
                                }
                                ParityResult::Refused(_) => {
                                    // Already handled above
                                }
                            }
                        } else {
                            // Evaluation returned None â€” cell references not in context
                            diags.push(Diagnostic::new(
                                "GP-F-040",
                                Severity::Info,
                                format!(
                                    "sheet '{}': formula {} references unresolved cells, using cached value",
                                    sheet_name, formula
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
                                sheet_name,
                                col_to_ref(cell.col, cell.row),
                                e.message
                            ),
                        ));
                    }
                }
            }
        }
    }
}

/// Convert column index and row index to Excel cell reference (e.g., (0,0) -> "A1").
fn col_to_ref(col: usize, row: usize) -> String {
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

/// Cell context for formula evaluation during xlsx parsing.
///
/// C8/F5+F7: beyond the cell map, the context resolves defined names
/// (single-cell refs only — see `resolve_named_ref`) and structured table
/// references (`Table1[Col]`, current-row `[Col]` / `[@Col]`).  Every
/// unresolvable lookup returns `None`, which the evaluator turns into the
/// honest GP-F-040 / GP-F-023 paths — never a fabricated value.
struct XlsxCellContext<'a> {
    cell_map: HashMap<String, CachedCellValue>,
    /// Sheet-local defined names for the sheet under evaluation,
    /// lowercased name → ref_formula.  Win over global names on their
    /// sheet (Excel semantics).
    local_ranges: HashMap<String, String>,
    /// Workbook-global defined names (no localSheetId),
    /// lowercased name → ref_formula.
    global_ranges: HashMap<String, String>,
    /// Tables defined on this sheet (structured-ref resolution).
    tables: &'a [XlsxTable],
    /// Name of the sheet under evaluation (sheet-qualified name refs).
    sheet_name: &'a str,
    /// Position (0-based row, col) of the formula cell being evaluated —
    /// set per cell before each `evaluate` call (single-threaded; interior
    /// mutability through `Cell`).  `None` = unset.
    current: std::cell::Cell<Option<(usize, usize)>>,
}

impl<'a> XlsxCellContext<'a> {
    /// Point the context at the formula cell currently being evaluated
    /// (current-row structured refs resolve against this position).
    fn set_current(&self, row: usize, col: usize) {
        self.current.set(Some((row, col)));
    }
}

impl FormulaContext for XlsxCellContext<'_> {
    fn get_cell(&self, ref_name: &str) -> Option<CachedCellValue> {
        self.cell_map.get(ref_name).cloned()
    }

    fn get_range(&self, _range: &str) -> Option<Vec<CachedCellValue>> {
        // Range lookups require full grid awareness; return None
        // The evaluator will treat this as "unresolved" and use cached value
        None
    }

    /// C8/F5: resolve a defined name to a single cached cell value.
    ///
    /// Only single-cell references resolve honestly to a scalar (the
    /// `NamedRangeContext` contract is name → single value).  Multi-cell
    /// ranges, constants, formula-defined names, other-sheet qualifications,
    /// and empty target cells return `None` → the evaluator's GP-F-040
    /// "unresolved" path (cached value stands).
    fn get_named_range(&self, name: &str) -> Option<CachedCellValue> {
        let lname = name.to_lowercase();
        let ref_formula = self
            .local_ranges
            .get(&lname)
            .or_else(|| self.global_ranges.get(&lname))?;
        resolve_named_ref(ref_formula, self.sheet_name, &self.cell_map)
    }

    /// C8/F7: resolve a structured table reference.
    ///
    /// - `Table1[Col]` (table non-empty): the full data column — header row
    ///   excluded, totals row excluded when `totals_row_shown` (documented
    ///   heuristic: the IR carries the flag, not per-row markers), empty
    ///   cells skipped (matches Excel SUM/COUNT/COUNTIF blank handling).
    /// - `[Col]` / `[@Col]` (table empty): current-row form — resolved
    ///   against the table containing the formula cell's own position.
    ///
    /// Unknown table/column, header- or totals-row positions, and
    /// data-less tables return `None` → the evaluator's honest GP-F-023
    /// path.  Table/column names match case-insensitively (Excel semantics).
    fn get_structured_ref(&self, table: &str, column: &str) -> Option<Vec<CachedCellValue>> {
        let col_l = column.to_lowercase();
        if table.is_empty() {
            // Current-row form: [Col] / [@Col].
            let (row, col) = self.current.get()?;
            let tbl = self.tables.iter().find(|t| {
                parse_table_ref(&t.ref_range)
                    .map(|(sr, sc, er, ec)| row >= sr && row <= er && col >= sc && col <= ec)
                    .unwrap_or(false)
            })?;
            let (sr, sc, er, _) = parse_table_ref(&tbl.ref_range)?;
            let idx = table_column_index(tbl, &col_l)?;
            let sheet_col = sc + idx;
            // The formula cell must sit in a data row (header row excluded;
            // totals row excluded when shown).
            let last_data_row = if tbl.totals_row_shown == Some(true) {
                er.saturating_sub(1)
            } else {
                er
            };
            if row <= sr || row > last_data_row {
                return None;
            }
            self.cell_map
                .get(&col_to_ref(sheet_col, row))
                .cloned()
                .map(|v| vec![v])
        } else {
            // Table1[Col] form — the full data column.
            let tbl = self.tables.iter().find(|t| {
                t.name.eq_ignore_ascii_case(table)
                    || (!t.display_name.is_empty() && t.display_name.eq_ignore_ascii_case(table))
            })?;
            let (sr, sc, er, _) = parse_table_ref(&tbl.ref_range)?;
            let idx = table_column_index(tbl, &col_l)?;
            let sheet_col = sc + idx;
            let last_data_row = if tbl.totals_row_shown == Some(true) {
                er.saturating_sub(1)
            } else {
                er
            };
            if last_data_row <= sr {
                // Header-only table: no data rows — refuse honestly.
                return None;
            }
            let mut values = Vec::new();
            for row in (sr + 1)..=last_data_row {
                if let Some(v) = self.cell_map.get(&col_to_ref(sheet_col, row)) {
                    values.push(v.clone());
                }
            }
            if values.is_empty() {
                None
            } else {
                Some(values)
            }
        }
    }
}

/// Parse a table's ref_range ("A1:D11") into 0-based
/// (start_row, start_col, end_row, end_col).  A table reference must be a
/// range; a degenerate single-cell ref is rejected (honest `None`).
fn parse_table_ref(ref_range: &str) -> Option<(usize, usize, usize, usize)> {
    if !ref_range.contains(':') {
        return None;
    }
    let (sr, sc, er, ec) = merged_range_ref(ref_range);
    Some((sr, sc, er, ec))
}

/// Positional index of a lowercased column name in a table's column list.
/// The reader leaves `column_index` unset, so the positional (left-to-right)
/// order in the sheet is the resolution.
fn table_column_index(tbl: &XlsxTable, column_lower: &str) -> Option<usize> {
    tbl.columns
        .iter()
        .position(|c| c.name.to_lowercase() == column_lower)
}

/// Resolve a defined name's ref_formula to a single cached cell value.
///
/// C8/F5: handles sheet-qualified refs (`Sheet1!$A$1`, `'Quoted
/// Sheet'!$A$1` — resolving only when the qualification names the sheet
/// under evaluation), strips `$` absolute markers, and resolves A1-style
/// single-cell refs against `cell_map` (case-insensitive, Excel semantics).
///
/// Honest refusals (`None`): multi-cell ranges (`$A$1:$A$5` — the
/// `NamedRangeContext` contract is name → single value, and implicit
/// intersection depends on the formula cell's position), constants and
/// formula-defined names, other-sheet qualifications, and cells absent
/// from the map.
fn resolve_named_ref(
    ref_formula: &str,
    sheet_name: &str,
    cell_map: &HashMap<String, CachedCellValue>,
) -> Option<CachedCellValue> {
    let mut rest = ref_formula.trim();
    if rest.is_empty() {
        return None;
    }
    // Sheet-qualified ref: Sheet!ref or 'Quoted Sheet'!ref.
    if let Some(bang) = rest.rfind('!') {
        let sheet_part = rest[..bang].trim().trim_matches('\'');
        if !sheet_part.eq_ignore_ascii_case(sheet_name) {
            return None;
        }
        rest = rest[bang + 1..].trim();
    }
    // Strip absolute-reference markers.
    let cell_ref: String = rest.chars().filter(|c| *c != '$').collect();
    // An A1-style single cell: letters then digits, nothing else.  Ranges
    // (':' → refusal), constants ("100" → no letters), and formula-defined
    // names ("SUM(...)" → non-alphanumeric) all refuse honestly here.
    let mut letters = 0usize;
    let mut digits = 0usize;
    let mut seen_digit = false;
    for c in cell_ref.chars() {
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
    cell_map.get(&cell_ref.to_ascii_uppercase()).cloned()
}

// ===========================================================================
// Public API: read_xlsx
// ===========================================================================

/// Read a .xlsx file into gp-core IR.
///
/// Parses workbook.xml for sheet names, sharedStrings.xml for text content,
/// styles.xml for style info, and each sheet's worksheet XML for cell data.
pub fn read_xlsx(package: &OpcPackage) -> Result<ReadResult, Vec<Diagnostic>> {
    let mut diags: Vec<Diagnostic> = Vec::new();

    // 1. Parse workbook.xml â†’ sheet names
    let sheets_meta = {
        let s = read_sheets(package)?;
        diags.push(Diagnostic::new(
            "OOX-R020",
            Severity::Info,
            format!("workbook: {} sheets found", s.len()),
        ));
        s
    };

    // 2. Parse sharedStrings.xml â†’ shared string table
    let shared_strings = match read_shared_strings(package) {
        Ok(s) => {
            diags.push(Diagnostic::new(
                "OOX-R021",
                Severity::Info,
                format!("sharedStrings: {} strings found", s.len()),
            ));
            s
        }
        Err(_) => {
            diags.push(Diagnostic::new(
                "OOX-W-021",
                Severity::Warning,
                "sharedStrings.xml not found; using inline strings only".to_string(),
            ));
            Vec::new()
        }
    };

    // 3. Parse styles.xml → full style table
    let styles = match read_styles(package) {
        Ok(s) => {
            diags.push(Diagnostic::new(
                "OOX-R022",
                Severity::Info,
                format!(
                    "styles.xml: {} numFmts, {} fonts, {} fills, {} borders, {} cellXfs, {} named styles",
                    s.num_formats.len(),
                    s.fonts.len(),
                    s.fills.len(),
                    s.borders.len(),
                    s.cell_xfs.len(),
                    s.style_names.len(),
                ),
            ));
            s
        }
        Err(_) => {
            diags.push(Diagnostic::new(
                "OOX-W-022",
                Severity::Warning,
                "styles.xml not found; using default styles".to_string(),
            ));
            XlsxStyles::default()
        }
    };

    // 3b. Parse definedNames from workbook.xml.  C8/F5: formula evaluation
    // resolves defined names, so the parse must happen BEFORE the sheet
    // loop; the OOX-R025 diagnostic keeps its historical position below
    // (diagnostic ordering is observable).
    let defined_names = parse_defined_names(package);

    // 3c. F2: the workbook date system (`<workbookPr date1904>`) — selects
    // the epoch for resolving date-formatted serials into typed cell values.
    let date1904 = read_date1904(package);

    // 4. Parse each sheet → Sheet with rows/cells.  C8: sheet-level
    // diagnostics (formula parity/refusal findings, per-sheet info, style
    // and comment warnings) flow into the caller's `diags` — they used to
    // die in read_sheet's local vec on the Ok path.
    let mut sheet_ir_vec: Vec<Sheet> = Vec::new();
    for (sheet_position, (sheet_name, sheet_id, state)) in sheets_meta.iter().enumerate() {
        match read_sheet(
            package,
            sheet_name,
            sheet_id,
            state.clone(),
            sheet_position,
            &defined_names,
            &shared_strings,
            &styles,
            date1904,
            &mut diags,
        ) {
            Ok(sheet) => {
                sheet_ir_vec.push(sheet);
            }
            Err(e) => {
                diags.extend(e);
                diags.push(Diagnostic::new(
                    "OOX-W-023",
                    Severity::Warning,
                    format!(
                        "Failed to parse sheet '{}': sheetId={}",
                        sheet_name, sheet_id
                    ),
                ));
            }
        }
    }

    // 5. definedNames were parsed at step 3b (C8/F5); report the count.
    if !defined_names.is_empty() {
        diags.push(Diagnostic::new(
            "OOX-R025",
            Severity::Info,
            format!("definedNames: {} names found", defined_names.len()),
        ));
    }

    // 5b. Parse docProps/core.xml → core document properties (C2/audit R34:
    // the xlsx reader never parsed the part before).  CORE terms only —
    // openpyxl's `wb.properties` surface; the extended app.xml properties are
    // not part of this IR field.  Missing/unparseable part → honest `None`.
    let properties = super::docx::read_doc_core_props(package);

    // 5c. F3a (gap X2): charts + images read surface — `xl/charts/chartN.xml`
    // parts reached through worksheet rels → drawing rels → chart part, and
    // `xl/media/*` parts reached the same way through `<xdr:pic>` anchors.
    // Chart-part parse failures are HARD refusals (INV-2, pptx B4 precedent):
    // the surface never quietly omits a chart part the reader saw.
    let (charts, orphan_charts, images) =
        read_charts_and_images(package, &sheets_meta, &mut diags)?;
    if !charts.is_empty() || !orphan_charts.is_empty() || !images.is_empty() {
        diags.push(Diagnostic::new(
            "OOX-R031",
            Severity::Info,
            format!(
                "charts: {} (+ {} orphan), images: {}",
                charts.len(),
                orphan_charts.len(),
                images.len()
            ),
        ));
    }

    // 6. Build Spreadsheet IR
    let spreadsheet = Spreadsheet {
        ir_version: IR_VERSION.to_string(),
        ir_version_migration: None,
        sheets: sheet_ir_vec,
        defined_names,
        properties,
        charts,
        orphan_charts,
        images,
    };

    // 6. Serialize to JSON
    let ir_bytes = serde_json::to_vec(&spreadsheet).map_err(|e| {
        vec![Diagnostic::new(
            "OOX-E-010",
            Severity::Error,
            format!("Failed to serialize IR: {}", e),
        )]
    })?;

    diags.push(Diagnostic::new(
        "OOX-R030",
        Severity::Info,
        format!(
            "xlsx: IR produced with {} sheets, {} rows total, {} merged ranges, {} diagnostics",
            spreadsheet.sheets.len(),
            spreadsheet
                .sheets
                .iter()
                .map(|s| s.rows.len())
                .sum::<usize>(),
            spreadsheet
                .sheets
                .iter()
                .map(|s| s.merged_ranges.len())
                .sum::<usize>(),
            diags.len(),
        ),
    ));

    Ok(ReadResult {
        ir: ir_bytes,
        diagnostics: diags,
    })
}

// ===========================================================================
// F3a (gap X2): charts + images read surface
// ===========================================================================
//
// Charts and images live in `xl/charts/chartN.xml` / `xl/media/*` parts,
// reached through the chain: worksheet part → worksheet rels (`drawing`
// relationship type) → `xl/drawings/drawingN.xml` → anchor → chart rel
// (`<xdr:graphicFrame>` graphicData) or image rel (`<xdr:pic>` blip). The
// chart ML inside `xl/charts/chartN.xml` is format-identical to the pptx
// chart ML, so the parse is REUSED from the pptx B4 reader
// (`super::pptx::parse_chart_part`) — same cache semantics, same honesty
// rules (INV-2):
//
// * a chart part that fails to parse is a HARD refusal (the accumulated
//   diagnostics refuse the whole read) — never a silent drop;
// * chart VALUES come from the chart part's own caches; openpyxl-authored
//   charts carry NO caches, so their series surface with empty
//   categories/values (honest nulls, never fabricated);
// * orphan chart parts (no worksheet drawing reaches them) surface in
//   `Spreadsheet::orphan_charts` (pptx `Presentation::orphan_charts`
//   precedent) instead of being silently ignored.
//
// Known limits (documented, not silently dropped):
// * images are surfaced per `<xdr:pic>` PLACEMENT that is a DIRECT child of
//   a sheet-drawing anchor — pictures inside group shapes (`<xdr:grpSp>`)
//   or shapes (`<xdr:sp>` with a blipFill) are NOT parsed;
// * pixel dimensions are parsed for PNG (IHDR) and JPEG (SOF) only — other
//   formats surface with `width_px`/`height_px` = None (honest null);
// * `XlsxChart` deliberately drops the pptx `embedded_workbook`/`title_ref`
//   fields: xlsx chart `<c:f>` references point into the HOST workbook the
//   reader already surfaces, not a `ppt/embeddings/*.xlsx` package rel.

/// Relationship type for worksheet drawing parts (F3a).
const XLSX_REL_DRAWING: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing";
/// Relationship type for xlsx chart parts (F3a — same type URI as pptx).
const XLSX_REL_CHART: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart";
/// Relationship type for image parts (F3a).
const XLSX_REL_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
/// The `<a:graphicData @uri>` of a chart graphic frame (F3a).
const CHART_GRAPHIC_DATA_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";

/// Soft-warning code for F3a drawing/image read failures (a missing or
/// unparseable drawing part, an unresolved blip reference — the sheet data
/// itself is intact, so these warn, never refuse).
const OOX_W_024_DRAWING: &str = "OOX-W-024";

/// Get a namespaced attribute value (F3a): the XML parser stores prefixed
/// attribute names VERBATIM (e.g. `r:id` — `prefix` stays `None`), so this
/// matches the bare key OR a `*:key` suffix — the same semantics the pptx
/// reader's attribute helper applies (its `r:id` chart lookups).
fn get_attr_ns<'a>(
    attrs: &'a BTreeMap<super::xml::TagName, String>,
    key: &str,
) -> Option<&'a String> {
    attrs
        .iter()
        .find(|(k, _)| k.local_name == key || k.local_name.ends_with(&format!(":{}", key)))
        .map(|(_, v)| v)
}

/// F3a soft warning for a drawing-part read failure (the sheet data itself is
/// intact — these warn, never refuse).
fn warn_drawing(diags: &mut Vec<Diagnostic>, drawing_uri: &str, msg: String) {
    diags.push(Diagnostic::new(
        OOX_W_024_DRAWING,
        Severity::Warning,
        format!("Drawing part '{}': {}", drawing_uri, msg),
    ));
}

/// The chart/image read triple [`read_charts_and_images`] produces:
/// (sheet-referenced charts, orphan charts, anchored images).
type ChartsImagesResult = (Vec<XlsxChart>, Vec<XlsxChart>, Vec<XlsxImage>);

/// Parse the workbook's charts + images (F3a read surface).
///
/// `sheets` is the `(name, sheetId, state)` list from [`read_sheets`], in
/// workbook order — the same order [`Spreadsheet::sheets`] carries, so the
/// `sheet_index` attributions line up. Hard chart-part failures (INV-2)
/// return `Err`; drawing/image soft failures warn into `diags`.
fn read_charts_and_images(
    package: &OpcPackage,
    sheets: &[(String, String, Option<String>)],
    diags: &mut Vec<Diagnostic>,
) -> Result<ChartsImagesResult, Vec<Diagnostic>> {
    let mut charts: Vec<XlsxChart> = Vec::new();
    let mut images: Vec<XlsxImage> = Vec::new();
    let mut hard_diags: Vec<Diagnostic> = Vec::new();
    let mut referenced_charts: BTreeSet<String> = BTreeSet::new();

    for (sheet_index, (sheet_name, sheet_id, _state)) in sheets.iter().enumerate() {
        // resolve_sheet_part may return a RELATIVE rels target (e.g.
        // `worksheets/sheet1.xml`); normalize to the package part URI so the
        // relationships lookup (keyed by full part URI) hits.
        let sheet_uri = match resolve_sheet_part(package, sheet_id)
            .ok()
            .and_then(|u| find_part(package, &u).ok().map(|p| p.uri.clone()))
        {
            Some(u) => u,
            None => continue, // the sheet itself already surfaced its failure
        };
        let rels = match package.relationships.get(&sheet_uri) {
            Some(r) => r,
            None => continue,
        };
        for rel in rels {
            if rel.relationship_type != XLSX_REL_DRAWING || rel.is_external() {
                continue;
            }
            let drawing_uri = resolve_part_uri(&sheet_uri, &rel.target);
            read_drawing_charts_images(
                package,
                &drawing_uri,
                sheet_index,
                sheet_name,
                &mut charts,
                &mut images,
                &mut hard_diags,
                &mut referenced_charts,
                diags,
            );
        }
    }

    // Orphan chart parts (pptx B4 read-completion precedent): every
    // `xl/charts/*.xml` part plus the target of every internal chart rel from
    // ANY part, minus the ones a sheet drawing reached. Deterministic order
    // (sorted part URIs). Unparseable orphans are HARD refusals like
    // sheet-referenced charts (INV-2).
    let mut all_chart_uris: BTreeSet<String> = BTreeSet::new();
    for part in &package.parts {
        if part.uri.starts_with("xl/charts/") && part.uri.ends_with(".xml") {
            all_chart_uris.insert(part.uri.clone());
        }
    }
    for (src, rels) in &package.relationships {
        for rel in rels {
            if rel.relationship_type == XLSX_REL_CHART && !rel.is_external() {
                all_chart_uris.insert(resolve_part_uri(src, &rel.target));
            }
        }
    }
    let mut orphan_charts: Vec<XlsxChart> = Vec::new();
    for uri in all_chart_uris.difference(&referenced_charts) {
        match parse_xlsx_chart_part(package, uri, None, None, None, diags) {
            Ok(chart) => orphan_charts.push(chart),
            Err(mut e) => hard_diags.append(&mut e),
        }
    }

    if !hard_diags.is_empty() {
        return Err(hard_diags);
    }
    Ok((charts, orphan_charts, images))
}

/// Walk one sheet-drawing part: every anchor's `<xdr:pic>` (image) and
/// `<xdr:graphicFrame>` chart reference (F3a). Soft failures (missing /
/// unparseable drawing part, unresolved blip or chart rel) warn into `diags`;
/// chart-part parse failures flow into `hard_diags` (INV-2).
#[allow(clippy::too_many_arguments)]
fn read_drawing_charts_images(
    package: &OpcPackage,
    drawing_uri: &str,
    sheet_index: usize,
    sheet_name: &str,
    charts: &mut Vec<XlsxChart>,
    images: &mut Vec<XlsxImage>,
    hard_diags: &mut Vec<Diagnostic>,
    referenced_charts: &mut BTreeSet<String>,
    diags: &mut Vec<Diagnostic>,
) {
    let part = match find_part(package, drawing_uri) {
        Ok(p) => p,
        Err(e) => {
            warn_drawing(
                diags,
                drawing_uri,
                format!(
                    "missing: {}",
                    e.first().map(|d| d.message.as_str()).unwrap_or("unknown")
                ),
            );
            return;
        }
    };
    let doc = match parse_xml(&part.data) {
        Ok(d) => d,
        Err(e) => {
            warn_drawing(
                diags,
                drawing_uri,
                format!(
                    "XML parse failed: {}",
                    e.first()
                        .map(|d| d.message.as_str())
                        .unwrap_or("unknown XML error")
                ),
            );
            return;
        }
    };

    // The drawing part's rels: rId -> (relationship type, resolved target).
    let mut drawing_rels: BTreeMap<String, (String, String)> = BTreeMap::new();
    if let Some(rels) = package.relationships.get(drawing_uri) {
        for rel in rels {
            if !rel.is_external() {
                drawing_rels.insert(
                    rel.id.clone(),
                    (
                        rel.relationship_type.clone(),
                        resolve_part_uri(drawing_uri, &rel.target),
                    ),
                );
            }
        }
    }

    let root_children: &[XmlNode] = match &doc.root {
        XmlNode::Element { children, .. } => children,
        _ => return,
    };
    for anchor in root_children {
        let XmlNode::Element { name, children, .. } = anchor else {
            continue;
        };
        // The three anchor kinds (absoluteAnchor carries no <xdr:from>).
        if !matches!(
            name.local_name.as_str(),
            "twoCellAnchor" | "oneCellAnchor" | "absoluteAnchor"
        ) {
            continue;
        }
        let anchor_cell = anchor_from_cell(children);
        for child in children {
            let XmlNode::Element {
                name: cname,
                children: cchildren,
                ..
            } = child
            else {
                continue;
            };
            match cname.local_name.as_str() {
                "pic" => {
                    if let Some(img) = parse_drawing_pic(
                        package,
                        drawing_uri,
                        cchildren,
                        &drawing_rels,
                        sheet_index,
                        sheet_name,
                        anchor_cell.as_deref(),
                        diags,
                    ) {
                        images.push(img);
                    }
                }
                "graphicFrame" => {
                    // <a:graphic>/<a:graphicData @uri=chart>/<c:chart r:id>.
                    let graphic_data = find_first_descendant(cchildren, &|n| {
                        matches!(n, XmlNode::Element { name, attributes, .. }
                            if name.local_name == "graphicData"
                                && get_attr_ns(attributes, "uri").map(|u| u == CHART_GRAPHIC_DATA_URI).unwrap_or(false))
                    });
                    let chart_ref = graphic_data.and_then(|gd| {
                        find_first_descendant(node_children_of(gd), &|n| {
                            matches!(n, XmlNode::Element { name, .. } if name.local_name == "chart")
                        })
                    });
                    let rid = chart_ref.and_then(|c| match c {
                        XmlNode::Element { attributes, .. } => {
                            get_attr_ns(attributes, "id").cloned()
                        }
                        _ => None,
                    });
                    match rid {
                        Some(rid) => {
                            let resolved = drawing_rels
                                .get(&rid)
                                .filter(|(ty, _)| ty == XLSX_REL_CHART);
                            match resolved {
                                Some((_, chart_uri)) => {
                                    // Recorded BEFORE the parse: a hard chart
                                    // failure must not re-classify the part as
                                    // an orphan on the way out.
                                    referenced_charts.insert(chart_uri.clone());
                                    match parse_xlsx_chart_part(
                                        package,
                                        chart_uri,
                                        Some(sheet_index),
                                        Some(sheet_name),
                                        anchor_cell.as_deref(),
                                        diags,
                                    ) {
                                        Ok(chart) => charts.push(chart),
                                        Err(mut e) => hard_diags.append(&mut e),
                                    }
                                }
                                None => warn_drawing(
                                    diags,
                                    drawing_uri,
                                    format!(
                                        "chart graphicFrame references unknown/non-chart relationship '{}'",
                                        rid
                                    ),
                                ),
                            }
                        }
                        None => warn_drawing(
                            diags,
                            drawing_uri,
                            "chart graphicFrame carries no <c:chart r:id> reference".to_string(),
                        ),
                    }
                }
                _ => {}
            }
        }
    }
}

/// Children of an XmlNode when it is an element (empty slice otherwise).
fn node_children_of(node: &XmlNode) -> &[XmlNode] {
    match node {
        XmlNode::Element { children, .. } => children,
        _ => &[],
    }
}

/// The first element (pre-order, document order) satisfying `pred`, searched
/// among `nodes` and their descendants (the top-level nodes ARE tested).
fn find_first_descendant<'a, F: Fn(&XmlNode) -> bool>(
    nodes: &'a [XmlNode],
    pred: &F,
) -> Option<&'a XmlNode> {
    for node in nodes {
        if let XmlNode::Element { children, .. } = node {
            if pred(node) {
                return Some(node);
            }
            if let Some(found) = find_first_descendant(children, pred) {
                return Some(found);
            }
        }
    }
    None
}

/// The anchor's approximate cell: the `<xdr:from>` `<xdr:col>`/`<xdr:row>`
/// pair (both 0-based) as an A1 reference (`B2` for col 1 / row 1). `None`
/// when the anchor carries no parseable `<xdr:from>` (e.g. an absolute
/// anchor) — never fabricated.
fn anchor_from_cell(children: &[XmlNode]) -> Option<String> {
    let from = children
        .iter()
        .find(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "from"))?;
    let fc = node_children_of(from);
    let num = |local: &str| -> Option<u32> {
        fc.iter().find_map(|c| match c {
            XmlNode::Element { name, children, .. } if name.local_name == local => {
                children.iter().find_map(|t| {
                    if let XmlNode::Text { text, .. } = t {
                        text.trim().parse::<u32>().ok()
                    } else {
                        None
                    }
                })
            }
            _ => None,
        })
    };
    let col = num("col")?;
    let row = num("row")?;
    // <xdr:col>/<xdr:row> are 0-based; col_index_to_letters is 1-based.
    let letters = super::xlsx_refshift::col_index_to_letters(col + 1);
    if letters.is_empty() {
        return None;
    }
    Some(format!("{}{}", letters, row + 1))
}

/// Parse one `<xdr:pic>` into an [`XlsxImage`] (F3a). `None` (with a warning
/// in `diags`) when the blip reference is missing or does not resolve to an
/// internal image rel — never a silent drop.
#[allow(clippy::too_many_arguments)]
fn parse_drawing_pic(
    package: &OpcPackage,
    drawing_uri: &str,
    pic_children: &[XmlNode],
    drawing_rels: &BTreeMap<String, (String, String)>,
    sheet_index: usize,
    sheet_name: &str,
    anchor_cell: Option<&str>,
    diags: &mut Vec<Diagnostic>,
) -> Option<XlsxImage> {
    let mut warn = |msg: String| {
        diags.push(Diagnostic::new(
            OOX_W_024_DRAWING,
            Severity::Warning,
            format!("Drawing part '{}': {}", drawing_uri, msg),
        ));
    };

    // <xdr:cNvPr @name @descr> (authoring name + alt text).
    let cnv_pr = find_first_descendant(
        pic_children,
        &|n| matches!(n, XmlNode::Element { name, .. } if name.local_name == "cNvPr"),
    );
    let (pic_name, pic_descr) = match cnv_pr {
        Some(XmlNode::Element { attributes, .. }) => (
            get_attr(attributes, "name").cloned(),
            get_attr(attributes, "descr").cloned(),
        ),
        _ => (None, None),
    };

    // <a:blip r:embed="rIdN"> — the image relationship.
    let blip = find_first_descendant(
        pic_children,
        &|n| matches!(n, XmlNode::Element { name, .. } if name.local_name == "blip"),
    );
    let embed_id = blip.and_then(|b| match b {
        XmlNode::Element { attributes, .. } => get_attr_ns(attributes, "embed").cloned(),
        _ => None,
    });
    let embed_id = match embed_id {
        Some(id) => id,
        None => {
            warn("picture carries no <a:blip r:embed> reference".to_string());
            return None;
        }
    };
    let (rel_type, image_uri) = match drawing_rels.get(&embed_id) {
        Some((ty, target)) => (ty.clone(), target.clone()),
        None => {
            warn(format!(
                "picture blip references unknown relationship '{}'",
                embed_id
            ));
            return None;
        }
    };
    if rel_type != XLSX_REL_IMAGE {
        warn(format!(
            "picture blip references non-image relationship '{}' (type {})",
            embed_id, rel_type
        ));
        return None;
    }

    let part = match find_part(package, &image_uri) {
        Ok(p) => p,
        Err(e) => {
            warn(format!(
                "image part '{}' missing: {}",
                image_uri,
                e.first().map(|d| d.message.as_str()).unwrap_or("unknown")
            ));
            return None;
        }
    };

    let (width_px, height_px) = image_dimensions(&part.data);
    Some(XlsxImage {
        id: ElementId::content_anchored(
            "xlsx_image",
            &["image_part"],
            &format!("{}@{}", image_uri, anchor_cell.unwrap_or("")),
        ),
        part_uri: part.uri.clone(),
        format: image_format(part),
        width_px,
        height_px,
        size_bytes: part.data.len() as u64,
        name: pic_name,
        descr: pic_descr,
        sheet_index: Some(sheet_index),
        sheet_name: Some(sheet_name.to_string()),
        anchor_cell: anchor_cell.map(|s| s.to_string()),
    })
}

/// Parse an `xl/charts/chartN.xml` part through the pptx B4 parser (the chart
/// ML is format-identical) and map the result onto [`XlsxChart`] with the
/// worksheet anchor attribution. `sheet_index`/`sheet_name` are `None` for an
/// orphan chart part. `title_ref`/`embedded_workbook` are deliberately
/// dropped (see the section header).
fn parse_xlsx_chart_part(
    package: &OpcPackage,
    chart_uri: &str,
    sheet_index: Option<usize>,
    sheet_name: Option<&str>,
    anchor_cell: Option<&str>,
    soft_diags: &mut Vec<Diagnostic>,
) -> Result<XlsxChart, Vec<Diagnostic>> {
    let chart = super::pptx::parse_chart_part(package, chart_uri, None, soft_diags)?;
    Ok(XlsxChart {
        id: ElementId::content_anchored("xlsx_chart", &["chart_part"], chart_uri),
        name: chart.name,
        part_uri: chart_uri.to_string(),
        sheet_index,
        sheet_name: sheet_name.map(|s| s.to_string()),
        anchor_cell: anchor_cell.map(|s| s.to_string()),
        chart_type: chart.chart_type,
        grouping: chart.grouping,
        bar_dir: chart.bar_dir,
        title: chart.title,
        has_legend: chart.has_legend,
        legend_pos: chart.legend_pos,
        series: chart.series,
    })
}

/// The image content-kind token for a media part (F3a): the file extension
/// (lowercased; `jpg`/`jpeg` fold to `jpeg`), falling back to the
/// `[Content_Types].xml` subtype when the part carries no extension, and
/// finally `"unknown"` — raw package data, never a guess from the bytes.
fn image_format(part: &Part) -> String {
    if let Some((_, ext)) = part.uri.rsplit_once('.') {
        let ext = ext.to_ascii_lowercase();
        if !ext.is_empty() {
            return if ext == "jpg" {
                "jpeg".to_string()
            } else {
                ext
            };
        }
    }
    if let Some(sub) = part.content_type.strip_prefix("image/") {
        if !sub.is_empty() {
            return sub.to_string();
        }
    }
    "unknown".to_string()
}

/// Pixel dimensions of an image part (F3a): PNG via the IHDR chunk, JPEG via
/// the first SOF marker. `None` for formats this reader does not parse (honest
/// null — the part is still surfaced with its byte size) and for malformed
/// headers (never fabricated).
fn image_dimensions(data: &[u8]) -> (Option<u32>, Option<u32>) {
    // PNG: 8-byte signature, then the IHDR chunk — width/height are the
    // first two big-endian u32s of the IHDR data (bytes 16..24).
    if data.len() >= 24
        && data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        && &data[12..16] == b"IHDR"
    {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return (Some(w), Some(h));
    }
    // JPEG: walk the marker segments from byte 2 to the first SOF.
    if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        return jpeg_sof_dimensions(data);
    }
    (None, None)
}

/// JPEG SOF walk: scan marker segments for the first start-of-frame marker
/// (SOF0–SOF2, SOF5–SOF7, SOF9–SOF11, SOF13–SOF15 — NOT C4/C8/CC) and read
/// its height/width (big-endian u16s after the segment length + precision
/// byte). `None` when no SOF is found or the segment is truncated — never a
/// guess.
fn jpeg_sof_dimensions(data: &[u8]) -> (Option<u32>, Option<u32>) {
    let mut i = 2usize;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        i += 2;
        // Standalone markers without a segment payload.
        if marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        let is_sof = matches!(marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF);
        if is_sof && i + 7 <= data.len() {
            let h = u16::from_be_bytes([data[i + 3], data[i + 4]]) as u32;
            let w = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            return (Some(w), Some(h));
        }
        i += seg_len;
    }
    (None, None)
}

// ===========================================================================
// XlsxReader (Codec trait)
// ===========================================================================

/// Reader for .xlsx files (Excel Spreadsheet ML).
///
/// Implements the `Codec` trait to parse xlsx â†’ gp-core Spreadsheet IR.
pub struct XlsxReader;

impl XlsxReader {
    pub fn new() -> Self {
        Self
    }
}

impl Default for XlsxReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Codec for XlsxReader {
    fn format_name(&self) -> &str {
        "xlsx"
    }

    fn read(&self, data: &[u8]) -> Result<ReadResult, Vec<Diagnostic>> {
        match parse_opc(data) {
            Ok(pkg) => read_xlsx(&pkg),
            Err(diags) => Err(diags),
        }
    }
}

// Re-export PartInfo for backward compatibility
pub use super::opc::PartInfo;

// ===========================================================================
// Synthetic test fixture builder
// ===========================================================================

#[cfg(test)]
pub(crate) mod test_fixtures {
    use std::io::Write;

    /// Type alias for default file options with no extension.
    type FileOpts = zip::write::FileOptions<'static, ()>;

    /// Returns default file options.
    pub fn opts() -> FileOpts {
        zip::write::FileOptions::default()
    }

    /// Creates a minimal valid xlsx with shared strings, formulas, and merged cells.
    pub fn create_xlsx_with_formulas_and_merges() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        // [Content_Types].xml
        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
              <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>\
              <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              </Types>",
        ).unwrap();

        // _rels/.rels
        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        // xl/sharedStrings.xml
        writer.start_file("xl/sharedStrings.xml", opts()).unwrap();
        writer.write_all(
            b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"4\" uniqueCount=\"4\">\
              <si><t>Header1</t></si>\
              <si><t>Header2</t></si>\
              <si><t>Row1Col1</t></si>\
              <si><t>Row2Col1</t></si>\
              </sst>",
        ).unwrap();

        // xl/styles.xml
        writer.start_file("xl/styles.xml", opts()).unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <cellXfs count=\"2\">\
              <xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              <xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              </cellXfs>\
              </styleSheet>",
            )
            .unwrap();

        // xl/workbook.xml
        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets>\
              <sheet name=\"Data\" sheetId=\"1\" r:id=\"rId1\"/>\
              <sheet name=\"Summary\" sheetId=\"2\" r:id=\"rId2\"/>\
              </sheets>\
              </workbook>",
            )
            .unwrap();

        // xl/_rels/workbook.xml.rels
        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet2.xml\"/>\
              </Relationships>",
        ).unwrap();

        // xl/worksheets/sheet1.xml
        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\">\
              <c r=\"A1\" t=\"s\"><v>0</v></c>\
              <c r=\"B1\" t=\"s\"><v>1</v></c>\
              </row>\
              <row r=\"2\">\
              <c r=\"A2\" t=\"n\"><v>10</v></c>\
              <c r=\"B2\" t=\"str\"><f>SUM(A2:A3)</f><v>30</v></c>\
              </row>\
              <row r=\"3\">\
              <c r=\"A3\" t=\"n\"><v>20</v></c>\
              <c r=\"B3\" t=\"str\"><f>15</f><v>15</v></c>\
              </row>\
              </sheetData>\
              <mergeCells count=\"1\"><mergeCell ref=\"A1:B1\"/></mergeCells>\
              </worksheet>",
            )
            .unwrap();

        // xl/worksheets/sheet2.xml
        writer
            .start_file("xl/worksheets/sheet2.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
              <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\">\
              <c r=\"A1\" t=\"s\"><v>2</v></c>\
              <c r=\"B1\" t=\"n\"><v>42</v></c>\
              </row>\
              </sheetData>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// Creates a minimal xlsx with only numeric values (no formulas).
    pub fn create_xlsx_simple() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets>\
              <sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/>\
              </sheets>\
              </workbook>",
            )
            .unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\"><c r=\"A1\" t=\"n\"><v>42</v></c><c r=\"B1\"><v>3.14</v></c></row>\
              <row r=\"2\"><c r=\"A2\" t=\"n\"><v>100</v></c></row>\
              </sheetData>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// Creates a minimal xlsx with boolean and error cells.
    pub fn create_xlsx_with_types() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets><sheet name=\"Types\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
              </workbook>",
            )
            .unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\">\
              <c r=\"A1\" t=\"b\"><v>1</v></c>\
              <c r=\"B1\" t=\"b\"><v>0</v></c>\
              <c r=\"C1\" t=\"e\"><v>#DIV/0!</v></c>\
              </row>\
              </sheetData>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// F2: creates an xlsx exercising every cell data type + an autoFilter
    /// with both filter layouts:
    ///
    /// - styles.xml: custom numFmt 164 ("yyyy-mm-dd h:mm:ss") + 165
    ///   ("0.000"); cellXfs: s=0 General, s=1 custom datetime, s=2 built-in
    ///   22 (m/d/yy h:mm), s=3 custom number, s=4 built-in 14 (mm-dd-yy);
    /// - sharedStrings: index 0 "shared";
    /// - Row 1: A1 date serial 45000.5 (s=1), B1 45000 (built-in 22),
    ///   C1 44927 (built-in 14), D1 3.14159 with a NON-date numFmt (s=3 —
    ///   must stay `n`, never fabricated), E1 bare 42;
    /// - Row 2: A2/B2 t="b" (1/0), C2 t="e" (#DIV/0!), D2 t="inlineStr",
    ///   E2 t="str" formula cell (formula wins → `f`);
    /// - Row 3: A3 time-only serial 0.5 (s=1), B3 serial 59 (s=1 — the
    ///   1900 leap-bug compensation case), C3 t="s" (SST index 0), D3 EMPTY
    ///   styled cell (no value/formula → no data type), E3 t="d" (ECMA
    ///   ISO-8601 date);
    /// - autoFilter ref A1:E3 with a `<filters>`-wrapper multi-select column
    ///   (colId 0: apple + banana) and a direct single-`<filter>` column
    ///   (colId 2: greaterThan 30).
    pub fn create_xlsx_data_types() -> Vec<u8> {
        create_xlsx_data_types_inner(None)
    }

    /// F2: the same workbook with `<workbookPr date1904="1"/>` — the 1904
    /// date system switches the serial-resolution epoch.
    pub fn create_xlsx_data_types_1904() -> Vec<u8> {
        create_xlsx_data_types_inner(Some(b"<workbookPr date1904=\"1\"/>"))
    }

    fn create_xlsx_data_types_inner(workbook_pr: Option<&[u8]>) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
              <Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        let mut workbook: Vec<u8> =
            b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">"
                .to_vec();
        if let Some(pr) = workbook_pr {
            workbook.extend_from_slice(pr);
        }
        workbook.extend_from_slice(
            b"<sheets><sheet name=\"Types\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
        );
        writer.write_all(&workbook).unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/styles.xml", opts()).unwrap();
        writer.write_all(
            b"<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <numFmts count=\"2\">\
              <numFmt numFmtId=\"164\" formatCode=\"yyyy-mm-dd h:mm:ss\"/>\
              <numFmt numFmtId=\"165\" formatCode=\"0.000\"/>\
              </numFmts>\
              <fonts count=\"1\"><font><name val=\"Calibri\"/><sz val=\"11\"/></font></fonts>\
              <fills count=\"1\"><fill><patternFill/></fill></fills>\
              <borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
              <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
              <cellXfs count=\"5\">\
              <xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              <xf numFmtId=\"164\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              <xf numFmtId=\"22\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              <xf numFmtId=\"165\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              <xf numFmtId=\"14\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/>\
              </cellXfs>\
              </styleSheet>",
        ).unwrap();

        writer.start_file("xl/sharedStrings.xml", opts()).unwrap();
        writer.write_all(
            b"<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"1\" uniqueCount=\"1\">\
              <si><t>shared</t></si>\
              </sst>",
        ).unwrap();

        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\">\
              <c r=\"A1\" s=\"1\"><v>45000.5</v></c>\
              <c r=\"B1\" s=\"2\"><v>45000</v></c>\
              <c r=\"C1\" s=\"4\"><v>44927</v></c>\
              <c r=\"D1\" s=\"3\"><v>3.14159</v></c>\
              <c r=\"E1\"><v>42</v></c>\
              </row>\
              <row r=\"2\">\
              <c r=\"A2\" t=\"b\"><v>1</v></c>\
              <c r=\"B2\" t=\"b\"><v>0</v></c>\
              <c r=\"C2\" t=\"e\"><v>#DIV/0!</v></c>\
              <c r=\"D2\" t=\"inlineStr\"><is><t>hi</t></is></c>\
              <c r=\"E2\" t=\"str\"><f>1+2</f><v>3</v></c>\
              </row>\
              <row r=\"3\">\
              <c r=\"A3\" s=\"1\"><v>0.5</v></c>\
              <c r=\"B3\" s=\"1\"><v>59</v></c>\
              <c r=\"C3\" t=\"s\"><v>0</v></c>\
              <c r=\"D3\" s=\"1\"/>\
              <c r=\"E3\" t=\"d\"><v>2023-03-15T00:00:00</v></c>\
              </row>\
              </sheetData>\
              <autoFilter ref=\"A1:E3\">\
              <filterColumn colId=\"0\">\
              <filters count=\"2\"><filter val=\"apple\"/><filter val=\"banana\"/></filters>\
              </filterColumn>\
              <filterColumn colId=\"2\">\
              <filter val=\"30\" operator=\"greaterThan\"/>\
              </filterColumn>\
              </autoFilter>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// G4 (Wave G, X3) fixture: one worksheet whose <autoFilter> carries the
    /// customFilters and top10 operands — the openpyxl FilterColumn model's
    /// two non-<filters> criterion kinds — plus a bare-attribute <top10/>
    /// edge case (val only; booleans/filterVal absent).
    pub fn create_xlsx_autofilter_g4() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets><sheet name=\"Data\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
            )
            .unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData><row r=\"1\"><c r=\"A1\"><v>1</v></c></row></sheetData>\
              <autoFilter ref=\"A1:E3\">\
              <filterColumn colId=\"0\">\
              <customFilters and=\"1\">\
              <customFilter operator=\"greaterThan\" val=\"5\"/>\
              <customFilter operator=\"equal\" val=\"25\"/>\
              </customFilters>\
              </filterColumn>\
              <filterColumn colId=\"1\">\
              <top10 top=\"0\" percent=\"1\" val=\"10\" filterVal=\"15.5\"/>\
              </filterColumn>\
              <filterColumn colId=\"2\">\
              <top10 val=\"7\"/>\
              </filterColumn>\
              </autoFilter>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// Creates an xlsx with no worksheet parts (empty workbook).
    pub fn create_xlsx_empty_worksheets() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets></sheets>\
              </workbook>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// Creates an xlsx with merged cells only.
    pub fn create_xlsx_merged_only() -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
              <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
              <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
              </Types>",
        ).unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheets><sheet name=\"Merged\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
              </workbook>",
            )
            .unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              </Relationships>",
        ).unwrap();

        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData>\
              <row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>MergedCell</t></is></c></row>\
              </sheetData>\
              <mergeCells count=\"2\">\
              <mergeCell ref=\"A1:B2\"/>\
              <mergeCell ref=\"D3:E4\"/>\
              </mergeCells>\
              </worksheet>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use gp_core::ir::Visit;
    use gp_core::traits::Codec;
    use test_fixtures::*;

    /// test_parse_xlsx_corpus_fixture â€” parse formulas-cached-xlsx-001.xlsx and verify IR.
    #[test]
    fn test_parse_xlsx_corpus_fixture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/formulas-cached-xlsx-001.xlsx"
        );
        let data = std::fs::read(path).expect("formulas-cached-xlsx-001.xlsx should exist");
        let result = XlsxReader::new()
            .read(&data)
            .expect("should parse formulas-cached-xlsx-001.xlsx");

        // Deserialize IR
        let ss: Spreadsheet =
            serde_json::from_slice(&result.ir).expect("should deserialize Spreadsheet");
        assert_eq!(ss.ir_version, IR_VERSION);
        assert!(!ss.sheets.is_empty(), "should have at least one sheet");

        // Verify sheet name
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.name, "Calc");

        // Verify row count (5 data rows)
        assert_eq!(sheet.rows.len(), 5, "should have 5 rows");

        // Verify cell values
        // Row 1: A1="sum"(inlineStr), B1 has formula SUM(D1:D5) cached_value="30", D1 has value=2
        // Row 2: A2="average"(inlineStr), B2 has formula AVERAGE(D1:D5) cached_value="6", D2 has value=4
        assert_eq!(sheet.rows[0].cells.len(), 3, "row 1 should have 3 cells");

        // Check A1 inlineStr
        let a1 = &sheet.rows[0].cells[0];
        assert_eq!(a1.row, 0);
        assert_eq!(a1.col, 0);
        assert_eq!(a1.value.as_deref(), Some("sum"));

        // Check B1 formula
        let b1 = &sheet.rows[0].cells[1];
        assert_eq!(b1.formula.as_deref(), Some("SUM(D1:D5)"));
        assert_eq!(b1.cached_value.as_deref(), Some("30"));
    }

    /// test_parse_cell_values â€” t="n" â†’ cached_value
    #[test]
    fn test_parse_cell_values() {
        let data = create_xlsx_simple();
        let result = XlsxReader::new()
            .read(&data)
            .expect("should parse simple xlsx");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];
        assert_eq!(sheet.name, "Sheet1");

        // Row 1: A1=42, B1=3.14
        assert_eq!(sheet.rows[0].cells[0].value.as_deref(), Some("42"));
        assert_eq!(sheet.rows[0].cells[0].cached_value.as_deref(), Some("42"));
        assert_eq!(sheet.rows[0].cells[1].value.as_deref(), Some("3.14"));

        // Row 2: A2=100
        assert_eq!(sheet.rows[1].cells[0].value.as_deref(), Some("100"));
    }

    /// test_parse_formulas â€” <f>=SUM(...)</f> â†’ formula
    #[test]
    fn test_parse_formulas() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new()
            .read(&data)
            .expect("should parse xlsx with formulas");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // Sheet1 row 2 B2 has formula
        let sheet = &ss.sheets[0];
        let b2 = &sheet.rows[1].cells[1];
        assert_eq!(b2.formula.as_deref(), Some("SUM(A2:A3)"));

        // Sheet1 row 3 B3 has formula
        let b3 = &sheet.rows[2].cells[1];
        assert_eq!(b3.formula.as_deref(), Some("15"));
    }

    /// test_parse_cached_values_with_formulas â€” formula + cached value both present
    #[test]
    fn test_parse_cached_values_with_formulas() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];

        // B2: formula=SUM(A2:A3), cached_value=30
        let b2 = &sheet.rows[1].cells[1];
        assert_eq!(b2.formula.as_deref(), Some("SUM(A2:A3)"));
        assert_eq!(b2.cached_value.as_deref(), Some("30"));

        // B3: formula=15, cached_value=15
        let b3 = &sheet.rows[2].cells[1];
        assert_eq!(b3.formula.as_deref(), Some("15"));
        assert_eq!(b3.cached_value.as_deref(), Some("15"));
    }

    /// test_parse_shared_strings â€” t="s" â†’ resolved string from sharedStrings.xml
    #[test]
    fn test_parse_shared_strings() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // A1 t="s" v="0" â†’ "Header1"
        // B1 t="s" v="1" â†’ "Header2"
        let sheet = &ss.sheets[0];
        let a1 = &sheet.rows[0].cells[0];
        assert_eq!(a1.value.as_deref(), Some("Header1"));
        let b1 = &sheet.rows[0].cells[1];
        assert_eq!(b1.value.as_deref(), Some("Header2"));

        // Sheet2: A1 t="s" v="2" â†’ "Row1Col1"
        let sheet2 = &ss.sheets[1];
        let a1_s2 = &sheet2.rows[0].cells[0];
        assert_eq!(a1_s2.value.as_deref(), Some("Row1Col1"));
    }

    /// test_parse_merged_ranges â€” mergeCells â†’ MergedRange list
    #[test]
    fn test_parse_merged_ranges() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // Sheet1 has 1 merged range: A1:B1
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.merged_ranges.len(), 1);
        let mr = &sheet.merged_ranges[0];
        assert_eq!(mr.start_row, 0);
        assert_eq!(mr.start_col, 0);
        assert_eq!(mr.end_row, 0);
        assert_eq!(mr.end_col, 1);
    }

    /// test_parse_styles â€” styles.xml â†’ style_name on cells
    #[test]
    fn test_parse_styles() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // In this fixture, styles are minimal (default)
        let sheet = &ss.sheets[0];

        // B1 has no explicit style, so no style_name
        let b1 = &sheet.rows[0].cells[1];
        assert_eq!(b1.style_name, None);
    }

    /// test_parse_multiple_sheets â€” workbook with multiple sheets
    #[test]
    fn test_parse_multiple_sheets() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(ss.sheets.len(), 2);
        assert_eq!(ss.sheets[0].name, "Data");
        assert_eq!(ss.sheets[1].name, "Summary");

        // Data sheet has 3 rows, Summary has 1
        assert_eq!(ss.sheets[0].rows.len(), 3);
        assert_eq!(ss.sheets[1].rows.len(), 1);
    }

    /// test_xlsx_codec_integration â€” XlsxReader.read() produces valid IR
    #[test]
    fn test_xlsx_codec_integration() {
        let reader = XlsxReader::new();
        assert_eq!(reader.format_name(), "xlsx");

        let data = create_xlsx_with_formulas_and_merges();
        let result = reader.read(&data).expect("should read valid xlsx");

        assert!(!result.ir.is_empty(), "IR should not be empty");

        // Should be valid JSON that deserializes to Spreadsheet
        let ss: Spreadsheet =
            serde_json::from_slice(&result.ir).expect("IR should be valid JSON for Spreadsheet");
        assert_eq!(ss.ir_version, IR_VERSION);
        assert!(!ss.sheets.is_empty());

        // Should have diagnostics
        assert!(!result.diagnostics.is_empty());
    }

    /// test_parse_all_xlsx_fixtures â€” all xlsx files parse successfully
    #[test]
    fn test_parse_all_xlsx_fixtures() {
        let blobs_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/blobs");
        let mut parsed = 0;

        for entry in std::fs::read_dir(blobs_dir).expect("corpus/blobs/ should be readable") {
            let entry = entry.expect("should read directory entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("xlsx") {
                let data = std::fs::read(&path)
                    .unwrap_or_else(|_| panic!("should read {}", path.display()));
                let result = XlsxReader::new().read(&data);
                match result {
                    Ok(r) => {
                        let ss: Spreadsheet = serde_json::from_slice(&r.ir).unwrap_or_else(|_| {
                            panic!(
                                "should deserialize Spreadsheet from {}",
                                path.file_name().unwrap().to_string_lossy()
                            )
                        });
                        assert_eq!(ss.ir_version, IR_VERSION);
                        parsed += 1;
                    }
                    Err(diags) => {
                        let has_fatal = diags.iter().any(|d| d.severity == Severity::Fatal);
                        assert!(
                            !has_fatal,
                            "Fatal diagnostic for {}: {:?}",
                            path.display(),
                            diags
                        );
                        parsed += 1;
                    }
                }
            }
        }

        assert!(
            parsed > 0,
            "Should have parsed at least one xlsx fixture (parsed {})",
            parsed
        );
    }

    /// test_formula_cell_has_both â€” formula cell has both formula and cached_value
    #[test]
    fn test_formula_cell_has_both() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];

        // B2 has both formula and cached_value
        let b2 = &sheet.rows[1].cells[1];
        assert!(b2.formula.is_some(), "B2 should have formula");
        assert!(b2.cached_value.is_some(), "B2 should have cached_value");
        assert_ne!(
            b2.formula.as_deref().unwrap(),
            "",
            "formula should not be empty"
        );

        // B3 has both formula and cached_value
        let b3 = &sheet.rows[2].cells[1];
        assert!(b3.formula.is_some(), "B3 should have formula");
        assert!(b3.cached_value.is_some(), "B3 should have cached_value");
    }

    /// test_merged_range_count_vs_manifest â€” matches expected merged count
    #[test]
    fn test_merged_range_count_vs_manifest() {
        let data = create_xlsx_merged_only();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // Fixture has 2 merged ranges: A1:B2 and D3:E4
        assert_eq!(ss.sheets.len(), 1);
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.merged_ranges.len(), 2);

        // Check A1:B2
        let mr0 = &sheet.merged_ranges[0];
        assert_eq!(mr0.start_row, 0);
        assert_eq!(mr0.start_col, 0);
        assert_eq!(mr0.end_row, 1);
        assert_eq!(mr0.end_col, 1);

        // Check D3:E4
        let mr1 = &sheet.merged_ranges[1];
        assert_eq!(mr1.start_row, 2);
        assert_eq!(mr1.start_col, 3);
        assert_eq!(mr1.end_row, 3);
        assert_eq!(mr1.end_col, 4);
    }

    /// test_parse_cell_coordinate â€” "A1"â†’(0,0), "B2"â†’(1,1), "AA1"â†’(26,0)
    #[test]
    fn test_parse_cell_coordinate() {
        assert_eq!(cell_ref_to_coords("A1"), (0, 0));
        assert_eq!(cell_ref_to_coords("B2"), (1, 1));
        assert_eq!(cell_ref_to_coords("AA1"), (26, 0));
        assert_eq!(cell_ref_to_coords("Z1"), (25, 0));
        assert_eq!(cell_ref_to_coords("AB3"), (27, 2));
        assert_eq!(cell_ref_to_coords("A100"), (0, 99));
        assert_eq!(col_to_index("A"), 0);
        assert_eq!(col_to_index("Z"), 25);
        assert_eq!(col_to_index("AA"), 26);
        assert_eq!(col_to_index("ZZ"), 701);
        assert_eq!(col_to_index("AAA"), 702);
    }

    /// test_parse_boolean_cells â€” t="b" â†’ boolean value (+ F2: the real
    /// bool `typed_value` and the `b`/`e` data types)
    #[test]
    fn test_parse_boolean_cells() {
        let data = create_xlsx_with_types();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];
        // A1 t="b" v="1" â†’ true
        let a1 = &sheet.rows[0].cells[0];
        assert_eq!(a1.value.as_deref(), Some("true"));
        assert_eq!(a1.data_type.as_deref(), Some("b"));
        assert_eq!(a1.typed_value, Some(serde_json::Value::Bool(true)));

        // B1 t="b" v="0" â†’ false
        let b1 = &sheet.rows[0].cells[1];
        assert_eq!(b1.value.as_deref(), Some("false"));
        assert_eq!(b1.data_type.as_deref(), Some("b"));
        assert_eq!(b1.typed_value, Some(serde_json::Value::Bool(false)));

        // C1 t="e" v="#DIV/0!" â†’ error text
        let c1 = &sheet.rows[0].cells[2];
        assert_eq!(c1.value.as_deref(), Some("#DIV/0!"));
        assert_eq!(c1.data_type.as_deref(), Some("e"));
        assert_eq!(c1.typed_value, None);
    }

    /// F2: the full data-type matrix on one fixture — date serials resolve
    /// to openpyxl `from_excel` ISO strings (custom + built-in numFmts),
    /// a non-date numFmt stays `n`, bools carry a real JSON bool, errors
    /// keep their text, formula wins over `t`, strings fold from
    /// s/inlineStr/str, ECMA t="d" passes its ISO text through, and a
    /// value-less styled cell carries no type.
    #[test]
    fn test_parse_cell_data_types() {
        let data = create_xlsx_data_types();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");
        let sheet = &ss.sheets[0];
        let cell = |r: usize, c: usize| -> &SheetCell { &sheet.rows[r].cells[c] };

        // Row 1 — dates (serial → ISO, openpyxl from_excel parity).
        let a1 = cell(0, 0); // s=1 custom "yyyy-mm-dd h:mm:ss", 45000.5
        assert_eq!(a1.data_type.as_deref(), Some("d"));
        assert_eq!(
            a1.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("2023-03-15T12:00:00")
        );
        assert_eq!(a1.value.as_deref(), Some("45000.5")); // raw serial stays
        assert_eq!(a1.number_format.as_deref(), Some("yyyy-mm-dd h:mm:ss"));

        let b1 = cell(0, 1); // s=2 built-in 22, 45000
        assert_eq!(b1.data_type.as_deref(), Some("d"));
        assert_eq!(
            b1.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("2023-03-15T00:00:00")
        );

        let c1 = cell(0, 2); // s=4 built-in 14, 44927
        assert_eq!(c1.data_type.as_deref(), Some("d"));
        assert_eq!(
            c1.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("2023-01-01T00:00:00")
        );

        // D1 — a NON-date numFmt on a serial: stays numeric, never fabricated.
        let d1 = cell(0, 3);
        assert_eq!(d1.data_type.as_deref(), Some("n"));
        assert_eq!(d1.typed_value, None);
        assert_eq!(d1.number_format.as_deref(), Some("0.000"));

        // E1 — bare number, no style.
        let e1 = cell(0, 4);
        assert_eq!(e1.data_type.as_deref(), Some("n"));
        assert_eq!(e1.typed_value, None);

        // Row 2 — bools, error, inlineStr, formula.
        assert_eq!(cell(1, 0).data_type.as_deref(), Some("b"));
        assert_eq!(cell(1, 0).typed_value, Some(serde_json::Value::Bool(true)));
        assert_eq!(cell(1, 1).data_type.as_deref(), Some("b"));
        assert_eq!(cell(1, 1).typed_value, Some(serde_json::Value::Bool(false)));
        assert_eq!(cell(1, 2).data_type.as_deref(), Some("e"));
        assert_eq!(cell(1, 3).data_type.as_deref(), Some("s")); // inlineStr folds to s
                                                                // E2 t="str" WITH a formula: the formula wins (openpyxl parity).
        let e2 = cell(1, 4);
        assert_eq!(e2.data_type.as_deref(), Some("f"));
        assert_eq!(e2.formula.as_deref(), Some("1+2"));
        assert_eq!(e2.typed_value, None);

        // Row 3 — time-only, leap-bug compensation, SST, empty, ECMA t="d".
        let a3 = cell(2, 0); // 0.5 → time-only
        assert_eq!(a3.data_type.as_deref(), Some("d"));
        assert_eq!(
            a3.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("12:00:00")
        );
        let b3 = cell(2, 1); // 59 → the fake-1900-02-29 compensation case
        assert_eq!(b3.data_type.as_deref(), Some("d"));
        assert_eq!(
            b3.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("1900-02-28T00:00:00")
        );
        let c3 = cell(2, 2); // t="s" SST index 0
        assert_eq!(c3.value.as_deref(), Some("shared"));
        assert_eq!(c3.data_type.as_deref(), Some("s"));
        let d3 = cell(2, 3); // EMPTY styled cell — nothing to type
        assert_eq!(d3.value, None);
        assert_eq!(d3.data_type, None);
        assert_eq!(d3.typed_value, None);
        let e3 = cell(2, 4); // ECMA t="d" — ISO text passes through verbatim
        assert_eq!(e3.data_type.as_deref(), Some("d"));
        assert_eq!(
            e3.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("2023-03-15T00:00:00")
        );
    }

    /// F2: `<workbookPr date1904="1"/>` switches the serial epoch to the
    /// 1904 calendar (openpyxl `wb.epoch` parity) — and applies no
    /// 1900 leap-bug compensation.
    #[test]
    fn test_parse_cell_data_types_1904() {
        let data = create_xlsx_data_types_1904();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");
        let sheet = &ss.sheets[0];

        // A1: 45000.5 under the 1904 epoch → 2027-03-16T12:00:00
        // (openpyxl-verified: from_excel(45000.5, MAC_EPOCH)).
        let a1 = &sheet.rows[0].cells[0];
        assert_eq!(a1.data_type.as_deref(), Some("d"));
        assert_eq!(
            a1.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("2027-03-16T12:00:00")
        );
        // B3: 59 under the 1904 epoch — NO compensation (1904-01-01 + 59d,
        // and 1904 IS a leap year) → 1904-02-29.
        let b3 = &sheet.rows[2].cells[1];
        assert_eq!(
            b3.typed_value.as_ref().and_then(|v| v.as_str()),
            Some("1904-02-29T00:00:00")
        );
    }

    /// F2: the parsed autoFilter criteria (ref + both `<filter>` layouts)
    /// survive into the Sheet IR — the read surface projects them (F2).
    #[test]
    fn test_parse_auto_filter_criteria() {
        let data = create_xlsx_data_types();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");
        let af = ss.sheets[0]
            .auto_filter
            .as_ref()
            .expect("autoFilter should parse");
        assert_eq!(af.ref_range, "A1:E3");
        assert_eq!(af.filter_column.len(), 2);

        // colId 0 — the <filters>-wrapper multi-select layout.
        let c0 = &af.filter_column[0];
        assert_eq!(c0.col, 0);
        assert_eq!(c0.filter_rules.len(), 2);
        assert_eq!(c0.filter_rules[0].val1.as_deref(), Some("apple"));
        assert_eq!(c0.filter_rules[0].operator, None);
        assert_eq!(c0.filter_rules[1].val1.as_deref(), Some("banana"));

        // colId 2 — the direct single-<filter> layout with an operator.
        let c2 = &af.filter_column[1];
        assert_eq!(c2.col, 2);
        assert_eq!(c2.filter_rules.len(), 1);
        assert_eq!(c2.filter_rules[0].val1.as_deref(), Some("30"));
        assert_eq!(c2.filter_rules[0].operator.as_deref(), Some("greaterThan"));
    }

    /// G4 (Wave G, X3): the `<customFilters>` and `<top10>` operands parse
    /// into the additive IR fields (the openpyxl `FilterColumn` model —
    /// `customFilters._and`/`customFilter` list, `top10.top/percent/val/
    /// filterVal`).  Unparseable attribute values stay None (never
    /// fabricated); absent operands stay None (emit-what-is-set on the
    /// surface side).
    #[test]
    fn test_parse_auto_filter_g4_operands() {
        let data = create_xlsx_autofilter_g4();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");
        let af = ss.sheets[0]
            .auto_filter
            .as_ref()
            .expect("autoFilter should parse");
        assert_eq!(af.ref_range, "A1:E3");
        assert_eq!(af.filter_column.len(), 3);

        // colId 0 — <customFilters and="1"> with two <customFilter> children.
        let c0 = &af.filter_column[0];
        assert_eq!(c0.col, 0);
        assert!(c0.filter_rules.is_empty());
        assert!(c0.top10.is_none());
        let cfs = c0.custom_filters.as_ref().expect("customFilters parsed");
        assert_eq!(cfs.r#and, Some(true));
        assert_eq!(cfs.custom_filter.len(), 2);
        assert_eq!(
            cfs.custom_filter[0].operator.as_deref(),
            Some("greaterThan")
        );
        assert_eq!(cfs.custom_filter[0].val, "5");
        assert_eq!(cfs.custom_filter[1].operator.as_deref(), Some("equal"));
        assert_eq!(cfs.custom_filter[1].val, "25");

        // colId 1 — <top10 top="0" percent="1" val="10" filterVal="15.5"/>.
        let c1 = &af.filter_column[1];
        assert_eq!(c1.col, 1);
        assert!(c1.custom_filters.is_none());
        let t = c1.top10.as_ref().expect("top10 parsed");
        assert_eq!(t.top, Some(false));
        assert_eq!(t.percent, Some(true));
        assert_eq!(t.val, Some(10.0));
        assert_eq!(t.filter_val, Some(15.5));

        // colId 2 — a <top10/> with NO attributes but val: booleans absent
        // (None — the ECMA defaults apply on the consumer side, never
        // fabricated); filterVal absent stays None.
        let c2 = &af.filter_column[2];
        assert_eq!(c2.col, 2);
        let t2 = c2.top10.as_ref().expect("bare top10 parsed");
        assert_eq!(t2.top, None);
        assert_eq!(t2.percent, None);
        assert_eq!(t2.val, Some(7.0));
        assert_eq!(t2.filter_val, None);
    }

    /// F2: the openpyxl `is_date_format` port — literal/locale stripping +
    /// the `[dmhysDMHYS]` token scan with the `_`/`\` escape lookbehind.
    /// Cases cross-checked against openpyxl 3.1.5 itself.
    #[test]
    fn test_is_date_format_code() {
        // date formats
        for f in [
            "mm-dd-yy",
            "yyyy-mm-dd h:mm:ss",
            "[h]:mm:ss",
            "mm:ss",
            "mmss.0",
            "m/d/yy h:mm",
            "yyyy\"年\"m\"月\"d\"日\"",
            "d-mmm-yy",
        ] {
            assert!(is_date_format_code(f), "is_date_format_code({:?})", f);
        }
        // non-date formats (openpyxl-verified)
        for f in [
            "General",
            "General;mm-dd-yy", // ONLY the first section is examined
            "0.00",
            "#,##0",
            "0.00%",
            "0.00E+00",
            "[Red]",
            "[<=100]0",
            "\"yyyy\"",
            "_(* #,##0_)",
            "",
        ] {
            assert!(!is_date_format_code(f), "is_date_format_code({:?})", f);
        }
        // escape lookbehind: a token preceded by _ or \ does not count
        assert!(!is_date_format_code(r"\m"));
        assert!(!is_date_format_code("_d"));
        // but an unescaped token elsewhere in the first section still counts
        assert!(is_date_format_code(r"\m d"));
    }

    /// F2: the serial → ISO resolution port (openpyxl `from_excel` and
    /// `isoformat` parity — every expectation below cross-checked
    /// against openpyxl 3.1.5).
    #[test]
    fn test_excel_serial_to_iso() {
        let iso = |v: f64, d1904: bool| {
            excel_serial_to_iso(v, d1904).unwrap_or_else(|| "<None>".to_string())
        };
        assert_eq!(iso(45000.5, false), "2023-03-15T12:00:00");
        assert_eq!(iso(45000.0, false), "2023-03-15T00:00:00");
        assert_eq!(iso(44927.0, false), "2023-01-01T00:00:00");
        assert_eq!(iso(45678.0, false), "2025-01-21T00:00:00");
        // time-only serials
        assert_eq!(iso(0.5, false), "12:00:00");
        assert_eq!(iso(0.0, false), "00:00:00");
        // the fake-1900-02-29 leap-bug compensation (0 < v < 60 only)
        assert_eq!(iso(1.0, false), "1900-01-01T00:00:00");
        assert_eq!(iso(59.0, false), "1900-02-28T00:00:00");
        assert_eq!(iso(60.0, false), "1900-02-28T00:00:00");
        assert_eq!(iso(61.0, false), "1900-03-01T00:00:00");
        // fractional days → milliseconds (openpyxl rounds to ms)
        assert_eq!(iso(45000.25, false), "2023-03-15T06:00:00");
        assert_eq!(iso(45000.0005, false), "2023-03-15T00:00:43.200000");
        assert_eq!(iso(12.5, false), "1900-01-12T12:00:00");
        // the 1904 epoch — no compensation
        assert_eq!(iso(45000.0, true), "2027-03-16T00:00:00");
        assert_eq!(iso(59.0, true), "1904-02-29T00:00:00");
        assert_eq!(iso(0.5, true), "12:00:00");
        // negative serials stay honest (openpyxl resolves -1 → 1899-12-29)
        assert_eq!(iso(-1.0, false), "1899-12-29T00:00:00");
        // out of the datetime range → None (openpyxl raises OverflowError)
        assert!(excel_serial_to_iso(2958465.0, false).is_some()); // 9999-12-31
        assert_eq!(excel_serial_to_iso(2958466.0, false), None);
        assert_eq!(excel_serial_to_iso(-1000000.0, false), None);
        assert_eq!(excel_serial_to_iso(3000000.0, false), None);
    }

    /// F2: built-in vs custom numFmt date detection — the openpyxl parity
    /// rule (custom table first; built-ins 14–22 + 45–47 only).
    #[test]
    fn test_num_fmt_is_date() {
        let styles = XlsxStyles {
            num_formats: vec![
                NumFmt {
                    format_id: 164,
                    format_code: "yyyy-mm-dd h:mm:ss".into(),
                },
                NumFmt {
                    format_id: 165,
                    format_code: "0.000".into(),
                },
            ],
            ..Default::default()
        };
        assert!(num_fmt_is_date(&styles, 164)); // custom date code
        assert!(!num_fmt_is_date(&styles, 165)); // custom number code
        assert!(!num_fmt_is_date(&styles, 0)); // General
        for id in 14..=22 {
            assert!(
                num_fmt_is_date(&styles, id),
                "built-in {} should be a date",
                id
            );
        }
        for id in 45..=47 {
            assert!(
                num_fmt_is_date(&styles, id),
                "built-in {} should be a date",
                id
            );
        }
        // openpyxl resolves no format string for these → not dates (parity)
        for id in [23, 30, 36, 41, 44, 48, 49, 50, 58, 71, 81] {
            assert!(
                !num_fmt_is_date(&styles, id),
                "built-in {} should NOT be a date",
                id
            );
        }
    }

    /// test_merged_range_ref â€” parse merged range references
    #[test]
    fn test_merged_range_ref() {
        let (sr, sc, er, ec) = merged_range_ref("A1:B2");
        assert_eq!((sr, sc, er, ec), (0, 0, 1, 1));

        let (sr, sc, er, ec) = merged_range_ref("D3:E4");
        assert_eq!((sr, sc, er, ec), (2, 3, 3, 4));

        let (sr, sc, er, ec) = merged_range_ref("A1:A1");
        assert_eq!((sr, sc, er, ec), (0, 0, 0, 0));

        let (sr, sc, er, ec) = merged_range_ref("A1");
        assert_eq!((sr, sc, er, ec), (0, 0, 0, 0));
    }

    /// test_spreadsheet_visit_ids â€” Visit impl for Spreadsheet
    #[test]
    fn test_spreadsheet_visit_ids() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let id_map = ss.collect_ids();
        assert!(
            !id_map.is_empty(),
            "IdMap should not be empty for spreadsheet with sheets"
        );

        // Should contain at least spreadsheet, sheets, rows, cells, merged ranges
        let kinds = id_map.kinds();
        assert!(
            kinds.contains("spreadsheet"),
            "Should have spreadsheet kind"
        );
        assert!(kinds.contains("sheet"), "Should have sheet kind");
        assert!(kinds.contains("sheet_row"), "Should have sheet_row kind");
    }

    /// test_parse_merged_cells_corpus â€” merged-cells-xlsx-001.xlsx
    #[test]
    fn test_parse_merged_cells_corpus() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/merged-cells-xlsx-001.xlsx"
        );
        let data = std::fs::read(path).expect("merged-cells-xlsx-001.xlsx should exist");
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(ss.sheets.len(), 1);
        let sheet = &ss.sheets[0];

        // Has merged range A1:B3
        assert_eq!(sheet.merged_ranges.len(), 1);
        let mr = &sheet.merged_ranges[0];
        assert_eq!(mr.start_row, 0);
        assert_eq!(mr.start_col, 0);
        assert_eq!(mr.end_row, 2);
        assert_eq!(mr.end_col, 1);
    }

    /// test_parse_merged_cells_corpus_multi â€” merged-cells-xlsx-002.xlsx (2 merged ranges)
    #[test]
    fn test_parse_merged_cells_corpus_multi() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/merged-cells-xlsx-002.xlsx"
        );
        let data = std::fs::read(path).expect("merged-cells-xlsx-002.xlsx should exist");
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(ss.sheets.len(), 1);
        let sheet = &ss.sheets[0];

        // Has 2 merged ranges
        assert_eq!(sheet.merged_ranges.len(), 2);
    }

    /// test_parse_merged_cells_corpus_3 â€” merged-cells-xlsx-003.xlsx (1 merged range)
    #[test]
    fn test_parse_merged_cells_corpus_3() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/merged-cells-xlsx-003.xlsx"
        );
        let data = std::fs::read(path).expect("merged-cells-xlsx-003.xlsx should exist");
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];
        assert_eq!(sheet.merged_ranges.len(), 1);
    }

    /// test_parse_formulas_corpus_002 â€” formulas-cached-xlsx-002.xlsx
    #[test]
    fn test_parse_formulas_corpus_002() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/formulas-cached-xlsx-002.xlsx"
        );
        let data = std::fs::read(path).expect("formulas-cached-xlsx-002.xlsx should exist");
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // This fixture has 2 sheets: Data and Refs with simple numeric values and inline strings
        assert_eq!(ss.sheets.len(), 2);
        assert_eq!(ss.sheets[0].name, "Data");
        assert!(!ss.sheets[0].rows.is_empty());
    }

    /// test_parse_formulas_corpus_003 â€” formulas-cached-xlsx-003.xlsx (formula + style)
    #[test]
    fn test_parse_formulas_corpus_003() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/formulas-cached-xlsx-003.xlsx"
        );
        let data = std::fs::read(path).expect("formulas-cached-xlsx-003.xlsx should exist");
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        let sheet = &ss.sheets[0];

        // Row 1: A1=50(n), B1 has formula IF(...), cached_value="big"
        let a1 = &sheet.rows[0].cells[0];
        assert_eq!(a1.value.as_deref(), Some("50"));
        assert_eq!(a1.formula, None);

        let b1 = &sheet.rows[0].cells[1];
        assert_eq!(
            b1.formula.as_deref(),
            Some("IF(A1&gt;40,\"big\",\"small\")")
        );
        assert_eq!(b1.cached_value.as_deref(), Some("big"));
        // B3 has style s="1"
        let b3 = &sheet.rows[2].cells[0];
        assert_eq!(b3.row, 2);
        assert_eq!(b3.formula.as_deref(), Some("A1/100"));
        assert_eq!(b3.cached_value.as_deref(), Some("0.5"));
    }

    /// test_parse_empty_worksheet â€” xlsx with no sheet parts produces empty sheets list
    #[test]
    fn test_parse_empty_worksheet() {
        let data = create_xlsx_empty_worksheets();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(ss.sheets.len(), 0);
    }

    /// test_row_values_in_sheet â€” verify row values exist for each sheet in multi-sheet xlsx
    #[test]
    fn test_row_values_in_sheet() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");

        // Sheet "Data" row 2: A2=10, B2=formula
        let data_sheet = &ss.sheets[0];
        let a2 = &data_sheet.rows[1].cells[0];
        assert_eq!(a2.value.as_deref(), Some("10"));

        // Sheet "Summary" row 1: A1="Row1Col1", B1=42
        let summary_sheet = &ss.sheets[1];
        let b1 = &summary_sheet.rows[0].cells[1];
        assert_eq!(b1.value.as_deref(), Some("42"));
    }

    /// test_rich_plain_inline_string — plain inlineStr has no rich runs
    #[test]
    fn test_rich_plain_inline_string() {
        let data = create_xlsx_with_formulas_and_merges();
        let result = XlsxReader::new().read(&data).expect("should parse");
        let ss: Spreadsheet = serde_json::from_slice(&result.ir).expect("should deserialize");
        let sheet = &ss.sheets[0];
        let a1 = &sheet.rows[0].cells[0];
        // Plain inline string should parse without error; rich may be None or Some
        assert!(a1.value.is_some() || a1.rich.is_none());
    }

    /// test_rich_json_serializes — CellRun serializes/deserializes correctly
    #[test]
    fn test_rich_json_serializes() {
        use gp_core::ir::CellRun;
        let runs = vec![
            CellRun {
                text: "Hello ".to_string(),
                bold: Some(true),
                color: Some("FF0000".to_string()),
                strikethrough: None,
                size: Some(11.0),
            },
            CellRun {
                text: "World".to_string(),
                strikethrough: Some(true),
                color: None,
                bold: None,
                size: None,
            },
        ];
        let json = serde_json::to_string(&runs).expect("serialize");
        let back: Vec<CellRun> = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(runs.len(), back.len());
        assert_eq!(runs[0].text, back[0].text);
        assert_eq!(runs[0].bold, back[0].bold);
        assert_eq!(runs[1].strikethrough, back[1].strikethrough);
    }

    /// W8: first_sheet_extent resolves the first sheet's part URI (normalized
    /// to the full package URI) and scans the max 1-based row index.
    #[test]
    fn first_sheet_extent_simple() {
        let data = create_xlsx_simple();
        let pkg = parse_opc(&data).expect("parse");
        let (name, part_uri, max_row) = first_sheet_extent(&pkg).expect("extent");
        assert_eq!(name, "Sheet1");
        assert_eq!(part_uri, "xl/worksheets/sheet1.xml");
        assert_eq!(max_row, 2);
    }

    /// W8: a workbook with no sheets refuses with OOX-E-021 (never a silent
    /// default).
    #[test]
    fn first_sheet_extent_no_sheets_refuses() {
        let data = create_xlsx_empty_worksheets();
        let pkg = parse_opc(&data).expect("parse");
        let err = first_sheet_extent(&pkg).expect_err("must refuse");
        assert_eq!(err[0].code, "OOX-E-021");
        assert!(
            err[0].message.contains("no sheets"),
            "msg: {}",
            err[0].message
        );
    }

    // ========================================================================
    // C8/F5+F7: production-path named-range + structured-ref resolution
    // ========================================================================

    /// Builds a raw-zip xlsx fixture exercising every C8 resolution path
    /// through the PRODUCTION read path (`read_xlsx`):
    ///
    /// - definedNames: `TaxRate` (global, `Data!$B$1`), `LocalOnly`
    ///   (sheet-local, `localSheetId="0"` = first-sheet position,
    ///   `Data!$B$2`), `BigRange` (global multi-cell), `OtherSheet` (global,
    ///   other sheet), `ConstName` (global constant).
    /// - `Table1` (A5:C8, no totals row) + `Table2` (E5:G8,
    ///   `totalsRowCount="1"`).
    /// - Formula cells carry stale/missing caches so the computed values are
    ///   observable through GP-F-030/031/040/023/001 diagnostics.
    fn create_xlsx_c8_resolution_fixture() -> Vec<u8> {
        use std::io::Write;
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);

        writer.start_file("[Content_Types].xml", opts()).unwrap();
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                  <Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>\
                  <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  <Override PartName=\"/xl/tables/table1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml\"/>\
                  <Override PartName=\"/xl/tables/table2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml\"/>\
                  </Types>",
            )
            .unwrap();

        writer.start_file("_rels/.rels", opts()).unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
                  </Relationships>",
            )
            .unwrap();

        writer.start_file("xl/sharedStrings.xml", opts()).unwrap();
        writer
            .write_all(
                b"<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"0\" uniqueCount=\"0\"/>",
            )
            .unwrap();

        writer.start_file("xl/styles.xml", opts()).unwrap();
        writer
            .write_all(
                b"<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"/>",
            )
            .unwrap();

        // workbook.xml — two sheets + five defined names.
        writer.start_file("xl/workbook.xml", opts()).unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                  <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
                  <sheets>\
                  <sheet name=\"Data\" sheetId=\"1\" r:id=\"rId1\"/>\
                  <sheet name=\"Other\" sheetId=\"2\" r:id=\"rId2\"/>\
                  </sheets>\
                  <definedNames>\
                  <definedName name=\"TaxRate\">Data!$B$1</definedName>\
                  <definedName name=\"LocalOnly\" localSheetId=\"0\">Data!$B$2</definedName>\
                  <definedName name=\"BigRange\">Data!$A$1:$A$3</definedName>\
                  <definedName name=\"OtherSheet\">Other!$A$1</definedName>\
                  <definedName name=\"ConstName\">100</definedName>\
                  </definedNames>\
                  </workbook>",
            )
            .unwrap();

        writer
            .start_file("xl/_rels/workbook.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
              <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet2.xml\"/>\
              </Relationships>",
        ).unwrap();

        // sheet1 rels — the two table parts.  The rels part for
        // xl/worksheets/sheet1.xml lives at xl/worksheets/_rels/sheet1.xml.rels
        // (parse_worksheet_rels convention).
        writer
            .start_file("xl/worksheets/_rels/sheet1.xml.rels", opts())
            .unwrap();
        writer.write_all(
            b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
              <Relationship Id=\"rIdT1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/table\" Target=\"../tables/table1.xml\"/>\
              <Relationship Id=\"rIdT2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/table\" Target=\"../tables/table2.xml\"/>\
              </Relationships>",
        ).unwrap();

        // sheet1 (Data): values, two tables, and the probe formulas.
        //   L1 =SUM(Table1[Price])        → 60   (no cache → GP-F-031)
        //   L2 =SUM(Table2[Price2])       → 21   (totals row excluded; stale → GP-F-030)
        //   L3 =TaxRate*100               → 25   (global name, sheet-qualified, $ stripped)
        //   L4 =LocalOnly*100             → 50   (sheet-local name, localSheetId=0)
        //   L5 =NoSuchName+1              → GP-F-040 (unknown name)
        //   L6 =BigRange                  → GP-F-040 (multi-cell ref refuses
        //                                   honestly; bare form — SUM would
        //                                   swallow the unresolved arg to 0)
        //   L7 =OtherSheet                → GP-F-040 (other-sheet qualification)
        //   L8 =ConstName                 → GP-F-040 (constant refuses honestly)
        //   L9 =SUM([Book.xlsx]Sheet1!A1) → GP-F-001 (external ref stays refused)
        //   L10 =Table9[Price]            → GP-F-023 (missing table; bare form —
        //                                   SUM swallows the engine error to 0)
        //   L11 =Table1[NoSuchCol]        → GP-F-023 (missing column)
        //   C6 =[@Price]*2                → 20   (current-row @ form; stale → GP-F-030)
        //   C7 =[Price]*2                 → 40   (current-row bare-bracket form)
        //   C8 =Price                     → 30   (bare-identifier fallthrough, frozen engine chain)
        writer
            .start_file("xl/worksheets/sheet1.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                  <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData>\
                  <row r=\"1\"><c r=\"A1\" t=\"n\"><v>10</v></c><c r=\"B1\" t=\"n\"><v>0.25</v></c><c r=\"L1\" t=\"str\"><f>SUM(Table1[Price])</f></c></row>\
                  <row r=\"2\"><c r=\"A2\" t=\"n\"><v>20</v></c><c r=\"B2\" t=\"n\"><v>0.5</v></c><c r=\"L2\" t=\"str\"><f>SUM(Table2[Price2])</f><v>999</v></c></row>\
                  <row r=\"3\"><c r=\"A3\" t=\"n\"><v>30</v></c><c r=\"L3\" t=\"str\"><f>TaxRate*100</f><v>999</v></c></row>\
                  <row r=\"4\"><c r=\"L4\" t=\"str\"><f>LocalOnly*100</f><v>999</v></c></row>\
                  <row r=\"5\"><c r=\"A5\" t=\"inlineStr\"><is><t>Item</t></is></c><c r=\"B5\" t=\"inlineStr\"><is><t>Price</t></is></c><c r=\"C5\" t=\"inlineStr\"><is><t>Qty</t></is></c><c r=\"E5\" t=\"inlineStr\"><is><t>Item2</t></is></c><c r=\"F5\" t=\"inlineStr\"><is><t>Price2</t></is></c><c r=\"G5\" t=\"inlineStr\"><is><t>Qty2</t></is></c><c r=\"L5\" t=\"str\"><f>NoSuchName+1</f></c></row>\
                  <row r=\"6\"><c r=\"A6\" t=\"inlineStr\"><is><t>Widget</t></is></c><c r=\"B6\" t=\"n\"><v>10</v></c><c r=\"C6\" t=\"str\"><f>[@Price]*2</f><v>999</v></c><c r=\"E6\" t=\"inlineStr\"><is><t>X</t></is></c><c r=\"F6\" t=\"n\"><v>5</v></c><c r=\"G6\" t=\"n\"><v>1</v></c><c r=\"L6\" t=\"str\"><f>BigRange</f></c></row>\
                  <row r=\"7\"><c r=\"A7\" t=\"inlineStr\"><is><t>Gadget</t></is></c><c r=\"B7\" t=\"n\"><v>20</v></c><c r=\"C7\" t=\"str\"><f>[Price]*2</f><v>999</v></c><c r=\"E7\" t=\"inlineStr\"><is><t>Y</t></is></c><c r=\"F7\" t=\"n\"><v>16</v></c><c r=\"G7\" t=\"n\"><v>2</v></c><c r=\"L7\" t=\"str\"><f>OtherSheet</f></c></row>\
                  <row r=\"8\"><c r=\"A8\" t=\"inlineStr\"><is><t>Total</t></is></c><c r=\"B8\" t=\"n\"><v>30</v></c><c r=\"C8\" t=\"str\"><f>Price</f><v>999</v></c><c r=\"E8\" t=\"inlineStr\"><is><t>Total2</t></is></c><c r=\"F8\" t=\"n\"><v>21</v></c><c r=\"G8\" t=\"n\"><v>3</v></c><c r=\"L8\" t=\"str\"><f>ConstName</f></c></row>\
                  <row r=\"9\"><c r=\"L9\" t=\"str\"><f>SUM([Book.xlsx]Sheet1!A1)</f></c></row>\
                  <row r=\"10\"><c r=\"L10\" t=\"str\"><f>Table9[Price]</f></c></row>\
                  <row r=\"11\"><c r=\"L11\" t=\"str\"><f>Table1[NoSuchCol]</f></c></row>\
                  </sheetData>\
                  <tableParts count=\"2\"><tablePart r:id=\"rIdT1\"/><tablePart r:id=\"rIdT2\"/></tableParts>\
                  </worksheet>",
            )
            .unwrap();

        // sheet2 (Other): the other-sheet name target (never resolved from Data).
        writer
            .start_file("xl/worksheets/sheet2.xml", opts())
            .unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                  <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData>\
                  <row r=\"1\"><c r=\"A1\" t=\"n\"><v>7</v></c></row>\
                  </sheetData>\
                  </worksheet>",
            )
            .unwrap();

        // Table1: A5:C8, no totals row.  Price column (positional idx 1 → B).
        writer.start_file("xl/tables/table1.xml", opts()).unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                  <table xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" id=\"1\" name=\"Table1\" displayName=\"Table1\" ref=\"A5:C8\">\
                  <tableColumns count=\"3\">\
                  <tableColumn id=\"1\" name=\"Item\"/>\
                  <tableColumn id=\"2\" name=\"Price\"/>\
                  <tableColumn id=\"3\" name=\"Qty\"/>\
                  </tableColumns>\
                  </table>",
            )
            .unwrap();

        // Table2: E5:G8, totalsRowCount=1 (row 8 is the totals row → excluded
        // from data-column resolution).  Price2 column (positional idx 1 → F).
        writer.start_file("xl/tables/table2.xml", opts()).unwrap();
        writer
            .write_all(
                b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                  <table xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" id=\"2\" name=\"Table2\" displayName=\"Table2\" ref=\"E5:G8\" totalsRowCount=\"1\">\
                  <tableColumns count=\"3\">\
                  <tableColumn id=\"1\" name=\"Item2\"/>\
                  <tableColumn id=\"2\" name=\"Price2\"/>\
                  <tableColumn id=\"3\" name=\"Qty2\"/>\
                  </tableColumns>\
                  </table>",
            )
            .unwrap();

        writer.finish().unwrap().into_inner()
    }

    /// C8/F5+F7: the production read path resolves named ranges and
    /// structured table refs, and stays honest (GP-F-040/023/001) everywhere
    /// else — asserted through the emitted diagnostics of `read_xlsx`.
    #[test]
    fn test_c8_named_range_and_structured_ref_production_resolution() {
        let data = create_xlsx_c8_resolution_fixture();
        let pkg = parse_opc(&data).expect("parse c8 fixture");
        let result = read_xlsx(&pkg).expect("read c8 fixture");
        let diags = &result.diagnostics;

        let has = |code: &str, needle: &str| {
            diags
                .iter()
                .any(|d| d.code == code && d.message.contains(needle))
        };
        // Paired-needle match (the legacy GP-F-030/031 messages carry a
        // pre-existing mojibake dash between the two parts — matched around
        // it, not through it).
        let has_both = |code: &str, a: &str, b: &str| {
            diags
                .iter()
                .any(|d| d.code == code && d.message.contains(a) && d.message.contains(b))
        };
        let count = |code: &str| diags.iter().filter(|d| d.code == code).count();

        // Resolved: full data column (header row excluded), totals row
        // excluded via totalsRowCount.
        assert!(
            has_both("GP-F-031", "no cache on L1", "computed=60"),
            "SUM(Table1[Price]) must compute 60 (10+20+30), diags: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        assert!(
            has_both("GP-F-030", "stale cache on L2", "computed=21"),
            "SUM(Table2[Price2]) must compute 21 (5+16, totals row excluded)"
        );
        // Resolved: global name, sheet-qualified + $-stripped ref.
        assert!(has_both("GP-F-030", "stale cache on L3", "computed=25"));
        // Resolved: sheet-local name (localSheetId=0 = first-sheet position).
        assert!(has_both("GP-F-030", "stale cache on L4", "computed=50"));
        // Resolved: current-row structured refs + bare-identifier fallthrough.
        assert!(has_both("GP-F-030", "stale cache on C6", "computed=20"));
        assert!(has_both("GP-F-030", "stale cache on C7", "computed=40"));
        assert!(has_both("GP-F-030", "stale cache on C8", "computed=30"));

        // Honest refusals: unknown name / multi-cell range / other sheet /
        // constant all stay on the GP-F-040 path (cached value stands).
        assert!(has("GP-F-040", "formula NoSuchName+1"));
        assert!(has("GP-F-040", "formula BigRange"));
        assert!(has("GP-F-040", "formula OtherSheet"));
        assert!(has("GP-F-040", "formula ConstName"));
        assert_eq!(count("GP-F-040"), 4, "exactly the four GP-F-040 paths");

        // Engine refusals surface with the engine's code (not parity noise).
        assert!(has("GP-F-023", "Table9[Price]"));
        assert!(has("GP-F-023", "Table1[NoSuchCol]"));
        assert_eq!(count("GP-F-023"), 2);

        // External workbook references stay refused (the bracket exemption
        // is parse-gated; this formula does not parse).
        assert!(has("GP-F-001", "SUM([Book.xlsx]Sheet1!A1)"));
        assert_eq!(count("GP-F-001"), 1);

        // No stray parity noise beyond the six designed stale-cache cells.
        assert_eq!(count("GP-F-030"), 6);
        assert_eq!(count("GP-F-031"), 1);
        assert_eq!(count("GP-F-050"), 0, "every fixture formula must parse");
    }

    /// F3a: image dimension parsing (PNG IHDR / JPEG SOF) — the honest
    /// width/height the xlsx image read surface carries.
    #[test]
    fn test_image_dimensions_png_and_jpeg() {
        // PNG: 8x6 IHDR (hand-rolled header; the reader never checks CRCs).
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0, 0, 0, 13]); // IHDR length
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&8u32.to_be_bytes());
        png.extend_from_slice(&6u32.to_be_bytes());
        png.extend_from_slice(&[0; 8]); // rest of the IHDR (not parsed)
        assert_eq!(image_dimensions(&png), (Some(8), Some(6)));

        // JPEG: SOI + APP0 (payload) + SOF0 with height 6 / width 8.
        let mut jpg: Vec<u8> = vec![0xFF, 0xD8];
        jpg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]); // APP0, len 4
        jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]); // SOF0, len 17, precision 8
        jpg.extend_from_slice(&6u16.to_be_bytes()); // height
        jpg.extend_from_slice(&8u16.to_be_bytes()); // width
        assert_eq!(jpeg_sof_dimensions(&jpg), (Some(8), Some(6)));
        assert_eq!(image_dimensions(&jpg), (Some(8), Some(6)));

        // Non-image bytes and a truncated JPEG (no SOF): honest (None, None)
        // — never a guess.
        assert_eq!(image_dimensions(b"not an image at all!!"), (None, None));
        assert_eq!(
            image_dimensions(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x02]),
            (None, None)
        );
    }
}
