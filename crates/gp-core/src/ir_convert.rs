// SPDX-License-Identifier: MIT OR Apache-2.0
//! Spreadsheet and Presentation → IRDocument tagged-tree converters.
//!
//! These functions produce a `TaggedNode` tree suitable for downstream
//! fidelity inspection (C2 — stable IDs) and diff analysis.

use crate::ir::*;
use serde_json::Value as JsonValue;

// ---------------------------------------------------------------------------
// Spreadsheet → TaggedNode
// ---------------------------------------------------------------------------

/// Convert a `Spreadsheet` into an `IRDocument` with a `TaggedNode` tree.
///
/// Tree shape:
/// ```text
/// document (root)
/// └── spreadsheet
///     └── sheet:{name}
///         └── row:{index}
///             └── cell:{row},{col}    [alt_text = display value]
/// ```
pub fn ir_document_from_spreadsheet(spreadsheet: &Spreadsheet) -> IRDocument {
    let spreadsheet_node = build_spreadsheet_node(spreadsheet);
    let doc_root = TaggedNode {
        id: ElementId::content_anchored("document", &["document"], &spreadsheet.ir_version),
        tag: "document".to_string(),
        alt_text: None,
        bbox: None,
        children: vec![spreadsheet_node],
    };
    IRDocument {
        ir_version: spreadsheet.ir_version.clone(),
        root: doc_root,
        resolved_styles: None,
    }
}

fn build_spreadsheet_node(spreadsheet: &Spreadsheet) -> TaggedNode {
    let mut children = Vec::new();
    for (si, sheet) in spreadsheet.sheets.iter().enumerate() {
        let _si = si; // used for ID derivation
        let sheet_node = build_sheet_node(sheet, si);
        children.push(sheet_node);
    }
    // R26.5-4: workbook-level defined names, surfaced as tagged nodes.
    for dn in &spreadsheet.defined_names {
        children.push(TaggedNode {
            id: ElementId::derive("definedname", &["spreadsheet:0", &dn.name], dn),
            tag: format!("definedname:{}", dn.name),
            alt_text: Some(serde_json::to_string(dn).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    TaggedNode {
        id: ElementId::content_anchored("spreadsheet", &["spreadsheet:0"], &spreadsheet.ir_version),
        tag: "spreadsheet".to_string(),
        alt_text: None,
        bbox: None,
        children,
    }
}

fn build_sheet_node(sheet: &Sheet, sheet_idx: usize) -> TaggedNode {
    let mut children = Vec::new();
    for (ri, row) in sheet.rows.iter().enumerate() {
        let row_node = build_row_node(row, ri);
        children.push(row_node);
    }
    if !sheet.merged_ranges.is_empty() {
        let merged_json = serde_json::to_string(
            &sheet
                .merged_ranges
                .iter()
                .map(|m| serde_json::json!([m.start_row, m.start_col, m.end_row, m.end_col]))
                .collect::<Vec<_>>(),
        )
        .unwrap_or_default();
        children.push(TaggedNode {
            id: ElementId::derive(
                "__merged",
                &[&format!("sheet:{}", sheet_idx)],
                &sheet.merged_ranges.len(),
            ),
            tag: "__merged_ranges".to_string(),
            alt_text: Some(merged_json),
            bbox: None,
            children: vec![],
        });
    }
    // B3 (audit R24): surface every cell comment as a `comment:<ref>` tagged
    // node (the inspect `--annots` counter keys on the `comment:` prefix).
    // The node reuses the reader's `SheetComment.id` so tree IDs match the
    // IR — same recipe principle as the docx comment feature nodes.
    for comment in &sheet.comments {
        children.push(TaggedNode {
            id: comment.id.clone(),
            tag: format!("comment:{}", comment.cell_ref),
            alt_text: Some(comment.author.clone()),
            bbox: None,
            children: vec![],
        });
    }
    // R26.5-4: surface every populated Sheet.* family as tagged nodes so the
    // readers' work actually reaches inspect (previously all dropped here).
    let base = format!("sheet:{}", sheet_idx);
    if let Some(ref fp) = sheet.freeze_panes {
        children.push(TaggedNode {
            id: ElementId::derive("sheetview:freeze", &[&base], fp),
            tag: "sheetview:freeze".to_string(),
            alt_text: Some(serde_json::to_string(fp).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    if let Some(ref af) = sheet.auto_filter {
        children.push(TaggedNode {
            id: ElementId::derive("autofilter", &[&base], af),
            tag: "autofilter".to_string(),
            alt_text: Some(serde_json::to_string(af).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for (ci, cf) in sheet.conditional_formats.iter().enumerate() {
        children.push(TaggedNode {
            id: ElementId::derive("cf", &[&base, &cf.sqref], cf),
            tag: format!("cf:{}:{}", ci, cf.r#type),
            alt_text: Some(serde_json::to_string(cf).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for (di, dv) in sheet.data_validations.iter().enumerate() {
        children.push(TaggedNode {
            id: ElementId::derive("dataval", &[&base, &dv.sqref], dv),
            tag: format!("dataval:{}:{}", di, dv.r#type),
            alt_text: Some(serde_json::to_string(dv).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    if let Some(ref prot) = sheet.protection {
        children.push(TaggedNode {
            id: ElementId::derive("sheetprotection", &[&base], prot),
            tag: "sheetprotection".to_string(),
            alt_text: Some(serde_json::to_string(prot).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    if let Some(ref ps) = sheet.page_setup {
        children.push(TaggedNode {
            id: ElementId::derive("pagesetup", &[&base], ps),
            tag: format!(
                "pagesetup:{}",
                ps.orientation.clone().unwrap_or_else(|| "default".into())
            ),
            alt_text: Some(serde_json::to_string(ps).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for (hi, hl) in sheet.hyperlinks.iter().enumerate() {
        children.push(TaggedNode {
            id: ElementId::derive("hyperlink", &[&base, &hi.to_string()], hl),
            tag: format!("hyperlink:{}", hi),
            alt_text: Some(serde_json::to_string(hl).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for tbl in &sheet.tables {
        children.push(TaggedNode {
            id: ElementId::derive("table", &[&base, &tbl.name], tbl),
            tag: format!("table:{}", tbl.name),
            alt_text: Some(serde_json::to_string(tbl).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for cd in &sheet.column_dimensions {
        children.push(TaggedNode {
            id: ElementId::derive("col", &[&base, &cd.min.to_string()], cd),
            tag: format!("col:{}", cd.min),
            alt_text: Some(serde_json::to_string(cd).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    for rd in &sheet.row_dimensions {
        children.push(TaggedNode {
            id: ElementId::derive("rowdim", &[&base, &rd.index.to_string()], rd),
            tag: format!("rowdim:{}", rd.index),
            alt_text: Some(serde_json::to_string(rd).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    if let Some(ref hf) = sheet.header_footer {
        children.push(TaggedNode {
            id: ElementId::derive("headerfooter", &[&base], hf),
            tag: "headerfooter".to_string(),
            alt_text: Some(serde_json::to_string(hf).unwrap_or_default()),
            bbox: None,
            children: vec![],
        });
    }
    let tag = format!("sheet:{}", sheet.name);
    TaggedNode {
        id: ElementId::derive("sheet", &[&format!("sheet:{}", sheet_idx)], sheet),
        tag,
        alt_text: None,
        bbox: None,
        children,
    }
}

fn build_row_node(row: &SheetRow, row_idx: usize) -> TaggedNode {
    let mut children = Vec::new();
    for cell in &row.cells {
        let cell_node = build_cell_node(cell, row_idx);
        children.push(cell_node);
    }
    let tag = format!("row:{}", row_idx);
    TaggedNode {
        id: ElementId::derive("sheet_row", &[&format!("row:{}", row_idx)], row),
        tag,
        alt_text: None,
        bbox: None,
        children,
    }
}

fn build_cell_node(cell: &SheetCell, _row_idx: usize) -> TaggedNode {
    let tag = format!("cell:{},{}", cell.row, cell.col);
    let alt_text = cell_display_value(cell);
    let mut children = vec![];
    // Embed formula/cached_value info for inspect_document element-mode.
    if let Some(ref formula) = cell.formula {
        children.push(TaggedNode {
            id: ElementId::derive("__formula", &[&tag], formula),
            tag: "__formula".to_string(),
            alt_text: Some(formula.clone()),
            bbox: None,
            children: vec![],
        });
    }
    if let Some(ref cv) = cell.cached_value {
        children.push(TaggedNode {
            id: ElementId::derive("__cached_value", &[&tag], cv),
            tag: "__cached_value".to_string(),
            alt_text: Some(cv.clone()),
            bbox: None,
            children: vec![],
        });
    }
    TaggedNode {
        id: ElementId::derive("sheet_cell", &[&tag], cell),
        tag,
        alt_text,
        bbox: None,
        children,
    }
}

/// Return the display value for a cell: `value` → `cached_value` → `formula` → None.
fn cell_display_value(cell: &SheetCell) -> Option<String> {
    cell.value
        .clone()
        .or_else(|| cell.cached_value.clone())
        .or_else(|| cell.formula.clone())
}

// ---------------------------------------------------------------------------
// Presentation → TaggedNode
// ---------------------------------------------------------------------------

/// Convert a `Presentation` into an `IRDocument` with a `TaggedNode` tree.
///
/// Tree shape:
/// ```text
/// document (root)
/// └── presentation
///     ├── layout:{name}              [for each layout]
///     ├── master:{name}              [for each master]
///     └── slide:{index}
///         └── shape:{kind}           [for each slide element]
/// ```
pub fn ir_document_from_presentation(presentation: &Presentation) -> IRDocument {
    let presentation_node = build_presentation_node(presentation);
    let doc_root = TaggedNode {
        id: ElementId::content_anchored("document", &["document"], &presentation.ir_version),
        tag: "document".to_string(),
        alt_text: None,
        bbox: None,
        children: vec![presentation_node],
    };
    IRDocument {
        ir_version: presentation.ir_version.clone(),
        root: doc_root,
        resolved_styles: None,
    }
}

fn build_presentation_node(presentation: &Presentation) -> TaggedNode {
    let mut children = Vec::new();

    // Layouts first
    for (li, layout) in presentation.layouts.iter().enumerate() {
        let layout_node = TaggedNode {
            id: ElementId::derive("layout", &[&format!("layout:{}", li)], layout),
            tag: format!("layout:{}", layout.name),
            alt_text: None,
            bbox: None,
            children: vec![],
        };
        children.push(layout_node);
    }

    // Masters next
    for (mi, master) in presentation.masters.iter().enumerate() {
        let master_node = TaggedNode {
            id: ElementId::derive("master", &[&format!("master:{}", mi)], master),
            tag: format!("master:{}", master.name),
            alt_text: None,
            bbox: None,
            children: vec![],
        };
        children.push(master_node);
    }

    // Surface slide size if present
    if let (Some(w), Some(h)) = (presentation.width_pt, presentation.height_pt) {
        children.push(TaggedNode {
            id: ElementId::derive(
                "slide_size",
                &["presentation:0"],
                &format!("{:.0}x{:.0}", w, h),
            ),
            tag: "slide_size".to_string(),
            alt_text: Some(format!("Slide size: {:.1} x {:.1} pt", w, h)),
            bbox: None,
            children: vec![],
        });
    }

    // Surface theme fonts
    for (fi, tf) in presentation.theme_fonts.iter().enumerate() {
        let key = format!("{}.{}", tf.type_name, tf.panel);
        children.push(TaggedNode {
            id: ElementId::derive(
                "theme_font",
                &[&format!("theme:{}", fi)],
                &format!("{}.{}", tf.panel, tf.type_name),
            ),
            tag: format!("theme_font:{}", key),
            alt_text: Some(format!(
                "{} {} ({}%): {} → {}",
                tf.panel, tf.type_name, tf.scale, tf.major_font, tf.minor_font
            )),
            bbox: None,
            children: vec![],
        });
    }

    // Surface accent colors
    for (ai, color) in presentation.accent_colors.iter().enumerate() {
        children.push(TaggedNode {
            id: ElementId::derive("accent_color", &[&format!("accent:{}", ai)], color),
            tag: format!("accent_color:{}", ai),
            alt_text: Some(color.clone()),
            bbox: None,
            children: vec![],
        });
    }

    // Slides last
    for (si, slide) in presentation.slides.iter().enumerate() {
        let slide_node = build_slide_node(slide, si);
        children.push(slide_node);
    }

    // Surface charts after slides
    for (ci, chart) in presentation.charts.iter().enumerate() {
        let mut chart_node = TaggedNode {
            id: chart.id.clone(),
            tag: format!("chart:{}", chart.name),
            alt_text: Some(format!("{} series", chart.series.len())),
            bbox: None,
            children: vec![],
        };
        for (si, series) in chart.series.iter().enumerate() {
            chart_node.children.push(TaggedNode {
                id: ElementId::derive(
                    "chart_series",
                    &[&format!("chart:{}:series:{}", ci, si)],
                    series,
                ),
                tag: format!("chart_series:{}", series.name),
                alt_text: Some(format!(
                    "{} categories, {} values",
                    series.categories.len(),
                    series.values.len()
                )),
                bbox: None,
                children: vec![],
            });
        }
        children.push(chart_node);
    }

    // Orphan chart parts (B4 read completion): surfaced in the tagged tree
    // too — the tree must not hide them either. Distinct tag so consumers can
    // tell them from slide-referenced charts without a slide_index lookup.
    for chart in presentation.orphan_charts.iter() {
        let mut orphan_node = TaggedNode {
            id: chart.id.clone(),
            tag: format!("orphan_chart:{}", chart.name),
            alt_text: Some(format!(
                "orphan (no slide rel): {} series",
                chart.series.len()
            )),
            bbox: None,
            children: vec![],
        };
        for (si, series) in chart.series.iter().enumerate() {
            orphan_node.children.push(TaggedNode {
                id: ElementId::derive(
                    "chart_series",
                    &[&format!("orphan_chart:{}:series:{}", chart.name, si)],
                    series,
                ),
                tag: format!("chart_series:{}", series.name),
                alt_text: Some(format!(
                    "{} categories, {} values",
                    series.categories.len(),
                    series.values.len()
                )),
                bbox: None,
                children: vec![],
            });
        }
        children.push(orphan_node);
    }

    TaggedNode {
        id: ElementId::content_anchored(
            "presentation",
            &["presentation:0"],
            &presentation.ir_version,
        ),
        tag: "presentation".to_string(),
        alt_text: None,
        bbox: None,
        children,
    }
}

fn build_slide_node(slide: &Slide, slide_idx: usize) -> TaggedNode {
    let mut children = Vec::new();

    // Surface notes if present
    if let Some(ref notes) = slide.notes {
        children.push(TaggedNode {
            id: ElementId::derive("notes", &[&format!("slide:{}", slide_idx)], notes),
            tag: "notes".to_string(),
            alt_text: Some(notes.chars().take(100).collect::<String>()),
            bbox: None,
            children: vec![],
        });
    }

    for el in &slide.elements {
        let kind = el.kind_str();
        let alt_text = el.text.clone();
        let bbox = [el.x_pt, el.y_pt, el.width_pt, el.height_pt]
            .into_iter()
            .any(|v| v.is_some())
            .then(|| {
                [
                    el.x_pt.unwrap_or(0.0),
                    el.y_pt.unwrap_or(0.0),
                    el.width_pt.unwrap_or(0.0),
                    el.height_pt.unwrap_or(0.0),
                ]
            });
        let shape_children: Vec<TaggedNode> = vec![];
        let shape_node = TaggedNode {
            id: ElementId::derive("shape", &[&format!("shape:{}", kind)], el),
            tag: format!("shape:{}", kind),
            alt_text,
            bbox,
            children: shape_children,
        };
        children.push(shape_node);
    }
    let tag = format!("slide:{}", slide_idx);
    TaggedNode {
        id: ElementId::derive("slide", &[&tag], slide),
        tag,
        alt_text: None,
        bbox: None,
        children,
    }
}

// ---------------------------------------------------------------------------
// Structure summary
// ---------------------------------------------------------------------------

/// Walk the TaggedNode tree and extract meaningful counts as a JSON value.
///
/// For presentations: slide_count, layout_count, master_count, shape_count, media_count
/// For spreadsheets: sheet_count, row_count, cell_count, merged_count
/// For documents: section_count, page_count, field_count, comment_count
pub fn build_structure_summary(ir: &IRDocument) -> JsonValue {
    let mut summary = serde_json::Map::new();
    walk_node(&ir.root, &mut summary);
    JsonValue::Object(summary)
}

fn walk_node(node: &TaggedNode, summary: &mut serde_json::Map<String, JsonValue>) {
    match node.tag.as_str() {
        "presentation" => {
            summary.insert(
                "document_type".into(),
                JsonValue::String("presentation".into()),
            );
            let mut slide_count = 0u64;
            let mut layout_count = 0u64;
            let mut master_count = 0u64;
            let mut shape_count = 0u64;
            for child in &node.children {
                if child.tag.starts_with("layout:") {
                    layout_count += 1;
                    walk_node(child, summary);
                } else if child.tag.starts_with("master:") {
                    master_count += 1;
                    walk_node(child, summary);
                } else if child.tag.starts_with("slide:") {
                    slide_count += 1;
                    shape_count += count_children(child, |t| t.starts_with("shape:"));
                    walk_node(child, summary);
                } else {
                    walk_node(child, summary);
                }
            }
            if slide_count > 0 {
                summary.insert("slide_count".into(), JsonValue::Number(slide_count.into()));
            }
            if layout_count > 0 {
                summary.insert(
                    "layout_count".into(),
                    JsonValue::Number(layout_count.into()),
                );
            }
            if master_count > 0 {
                summary.insert(
                    "master_count".into(),
                    JsonValue::Number(master_count.into()),
                );
            }
            if shape_count > 0 {
                summary.insert("shape_count".into(), JsonValue::Number(shape_count.into()));
            }
        }
        "spreadsheet" => {
            summary.insert(
                "document_type".into(),
                JsonValue::String("spreadsheet".into()),
            );
            let mut sheet_count = 0u64;
            let mut row_count = 0u64;
            for child in &node.children {
                if child.tag.starts_with("sheet:") {
                    sheet_count += 1;
                    row_count += count_children(child, |t| t.starts_with("row:"));
                    walk_node(child, summary);
                } else {
                    walk_node(child, summary);
                }
            }
            if sheet_count > 0 {
                summary.insert("sheet_count".into(), JsonValue::Number(sheet_count.into()));
            }
            if row_count > 0 {
                summary.insert("row_count".into(), JsonValue::Number(row_count.into()));
            }
        }
        "document" => {
            // Delegate to children
            for child in &node.children {
                walk_node(child, summary);
            }
        }
        _ => {
            for child in &node.children {
                walk_node(child, summary);
            }
        }
    }
}

fn count_children<F>(node: &TaggedNode, predicate: F) -> u64
where
    F: Fn(&str) -> bool,
{
    node.children.iter().filter(|c| predicate(&c.tag)).count() as u64
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Empty spreadsheet → IRDocument with one sheet child (empty sheet, no rows).
    #[test]
    fn test_empty_spreadsheet() {
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };
        let doc = ir_document_from_spreadsheet(&ss);
        assert_eq!(doc.ir_version, IR_VERSION);
        assert_eq!(doc.root.tag, "document");
        assert_eq!(doc.root.children.len(), 1);
        assert_eq!(doc.root.children[0].tag, "spreadsheet");
        // Spreadheet has no sheet children
        assert!(doc.root.children[0].children.is_empty());
    }

    /// Spreadsheet with one sheet, one row, three cells.
    #[test]
    fn test_spreadsheet_with_sheet_row_cells() {
        let cell_a = SheetCell {
            id: ElementId::content_anchored("cell", &["a"], "v1"),
            row: 0,
            col: 0,
            value: Some("Hello".to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let cell_b = SheetCell {
            id: ElementId::content_anchored("cell", &["b"], "v2"),
            row: 0,
            col: 1,
            value: Some("World".to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let cell_c = SheetCell {
            id: ElementId::content_anchored("cell", &["c"], "v3"),
            row: 0,
            col: 2,
            value: None,
            formula: Some("=A1+B1".to_string()),
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let row = SheetRow {
            id: ElementId::content_anchored("row", &["r0"], ""),
            cells: vec![cell_a, cell_b, cell_c],
            height: None,
            hidden: None,
        };
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["s0"], ""),
            name: "Sheet1".to_string(),
            rows: vec![row],
            merged_ranges: vec![],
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
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };

        let doc = ir_document_from_spreadsheet(&ss);
        // document → spreadsheet → sheet:Sheet1 → row:0 → cell:0,0,0 / cell:1,0,0 / cell:2,0,0
        let spreadsheet_node = &doc.root.children[0];
        assert_eq!(spreadsheet_node.tag, "spreadsheet");
        assert_eq!(spreadsheet_node.children.len(), 1); // just sheet:Sheet1

        let sheet_node = &spreadsheet_node.children[0];
        assert_eq!(sheet_node.tag, "sheet:Sheet1");
        assert_eq!(sheet_node.children.len(), 1);

        let row_node = &sheet_node.children[0];
        assert_eq!(row_node.tag, "row:0");
        assert_eq!(row_node.children.len(), 3);

        // Cell 0: has value "Hello"
        let cell0 = &row_node.children[0];
        assert_eq!(cell0.tag, "cell:0,0");
        assert_eq!(cell0.alt_text, Some("Hello".to_string()));

        // Cell 1: has value "World"
        let cell1 = &row_node.children[1];
        assert_eq!(cell1.tag, "cell:0,1");
        assert_eq!(cell1.alt_text, Some("World".to_string()));

        // Cell 2: value=none, formula="=A1+B1" → alt_text = formula
        let cell2 = &row_node.children[2];
        assert_eq!(cell2.tag, "cell:0,2");
        assert_eq!(cell2.alt_text, Some("=A1+B1".to_string()));
    }

    /// Cell alt-text fallback chain: value → cached_value → formula → None.
    #[test]
    fn test_cell_alt_text_fallback() {
        // value wins
        let cell1 = SheetCell {
            id: ElementId::content_anchored("cell", &["a"], "v"),
            row: 0,
            col: 0,
            value: Some("val".to_string()),
            formula: Some("=1".to_string()),
            cached_value: Some("cached".to_string()),
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        assert_eq!(cell_display_value(&cell1), Some("val".to_string()));

        // cached_value when value is None
        let cell2 = SheetCell {
            id: ElementId::content_anchored("cell", &["b"], "v"),
            row: 0,
            col: 1,
            value: None,
            formula: Some("=2".to_string()),
            cached_value: Some("cached".to_string()),
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        assert_eq!(cell_display_value(&cell2), Some("cached".to_string()));

        // formula when value and cached_value are None
        let cell3 = SheetCell {
            id: ElementId::content_anchored("cell", &["c"], "v"),
            row: 0,
            col: 2,
            value: None,
            formula: Some("=3".to_string()),
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        assert_eq!(cell_display_value(&cell3), Some("=3".to_string()));

        // None when everything is absent
        let cell4 = SheetCell {
            id: ElementId::content_anchored("cell", &["d"], "v"),
            row: 0,
            col: 3,
            value: None,
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        assert_eq!(cell_display_value(&cell4), None);
    }

    /// R26.5-4: Sheet.* feature families must surface as tagged nodes.
    #[test]
    fn sheet_feature_families_are_surfaced() {
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["sheet:0"], "s"),
            name: "Data".into(),
            rows: vec![],
            freeze_panes: Some(FreezePanes {
                y_split: Some(1),
                top_left_cell: Some("A2".into()),
                ..Default::default()
            }),
            auto_filter: Some(AutoFilter {
                ref_range: "A1:C1".into(),
                filter_column: vec![],
            }),
            conditional_formats: vec![ConditionalFormat {
                r#type: "cellIs".into(),
                sqref: "A1:A5".into(),
                ..Default::default()
            }],
            protection: Some(SheetProtection {
                sheet: Some(true),
                ..Default::default()
            }),
            tables: vec![XlsxTable {
                name: "Tbl1".into(),
                display_name: "Tbl1".into(),
                ref_range: "A1:C9".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![DefinedName {
                name: "MyRange".into(),
                ref_formula: "Data!$A$1".into(),
                ..Default::default()
            }],
            properties: None,
            ..Default::default()
        };
        let doc = ir_document_from_spreadsheet(&ss);
        let tags: Vec<String> = doc
            .root
            .children
            .iter()
            .flat_map(|sp| {
                let mut v: Vec<String> = sp
                    .children
                    .iter()
                    .flat_map(|sh| {
                        let mut t = vec![sh.tag.clone()];
                        t.extend(sh.children.iter().map(|c| c.tag.clone()));
                        t
                    })
                    .collect();
                v.extend(sp.children.iter().map(|c| c.tag.clone()));
                v
            })
            .collect();
        assert!(tags.iter().any(|t| t == "sheetview:freeze"), "{:?}", tags);
        assert!(tags.iter().any(|t| t == "autofilter"), "{:?}", tags);
        assert!(
            tags.iter()
                .any(|t| t.starts_with("cf:") && t.contains("cellIs")),
            "{:?}",
            tags
        );
        assert!(tags.iter().any(|t| t == "sheetprotection"), "{:?}", tags);
        assert!(tags.iter().any(|t| t == "table:Tbl1"), "{:?}", tags);
        assert!(
            tags.iter().any(|t| t == "definedname:MyRange"),
            "{:?}",
            tags
        );
    }

    /// Presentation with one slide, two shapes.
    #[test]
    fn test_presentation_with_slide_shapes() {
        let el1 = SlideElement {
            id: ElementId::content_anchored("shape", &["shape:text"], ""),
            kind: SlideElementKind::Text,
            text: None,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            alignment: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            data: None,
            mime_type: None,
            preset: None,
            fill_color: None,
            line_color: None,
            ..Default::default()
        };
        let el2 = SlideElement {
            id: ElementId::content_anchored("shape", &["shape:image"], ""),
            kind: SlideElementKind::Image,
            text: None,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            alignment: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            data: None,
            mime_type: None,
            preset: None,
            fill_color: None,
            line_color: None,
            ..Default::default()
        };
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["slide:0"], ""),
            elements: vec![el1, el2],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };

        let doc = ir_document_from_presentation(&pres);
        assert_eq!(doc.root.tag, "document");
        assert_eq!(doc.root.children.len(), 1);

        let pres_node = &doc.root.children[0];
        assert_eq!(pres_node.tag, "presentation");

        // No layouts or masters, only slide (fabricated __shape_count/__media_count
        // nodes were removed; children are real content only)
        assert_eq!(pres_node.children.len(), 1);
        let slide_node = &pres_node.children[0];
        assert_eq!(slide_node.tag, "slide:0");
        assert_eq!(slide_node.children.len(), 2);

        assert_eq!(slide_node.children[0].tag, "shape:text");
        assert_eq!(slide_node.children[1].tag, "shape:image");
    }

    /// Hostile: empty presentation (no slides) → valid IRDocument.
    #[test]
    fn test_empty_presentation() {
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let doc = ir_document_from_presentation(&pres);
        assert_eq!(doc.ir_version, IR_VERSION);
        assert_eq!(doc.root.tag, "document");
        assert_eq!(doc.root.children.len(), 1);
        let pres_node = &doc.root.children[0];
        assert_eq!(pres_node.tag, "presentation");
        // No slides, layouts, or masters → empty children
        assert!(pres_node.children.is_empty());
    }

    /// Hostile: presentation with layouts/masters but no slides.
    #[test]
    fn test_presentation_layouts_masters_no_slides() {
        let layout = Layout {
            id: ElementId::content_anchored("layout", &["l0"], ""),
            name: "Title Slide".to_string(),
            layout_type: None,
            placeholders: vec![],
        };
        let master = Master {
            id: ElementId::content_anchored("master", &["m0"], ""),
            name: "Office Theme".to_string(),
            background_color: None,
            part_uri: None,
            layouts: vec![],
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![],
            layouts: vec![layout],
            masters: vec![master],
            ..Default::default()
        };

        let doc = ir_document_from_presentation(&pres);
        let pres_node = &doc.root.children[0];
        // layout first, then master, then no slides
        assert_eq!(pres_node.children.len(), 2);
        assert_eq!(pres_node.children[0].tag, "layout:Title Slide");
        assert_eq!(pres_node.children[1].tag, "master:Office Theme");
    }

    /// Presentation with layouts, masters, and slides in correct order.
    #[test]
    fn test_presentation_full_ordering() {
        let layout = Layout {
            id: ElementId::content_anchored("layout", &["l0"], ""),
            name: "Title".to_string(),
            layout_type: None,
            placeholders: vec![],
        };
        let master = Master {
            id: ElementId::content_anchored("master", &["m0"], ""),
            name: "Default".to_string(),
            background_color: None,
            part_uri: None,
            layouts: vec![],
        };
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![SlideElement {
                id: ElementId::content_anchored("shape", &["s0"], ""),
                kind: SlideElementKind::Other("title".to_string()),
                text: None,
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                alignment: None,
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                data: None,
                mime_type: None,
                preset: None,
                fill_color: None,
                line_color: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![layout],
            masters: vec![master],
            ..Default::default()
        };

        let doc = ir_document_from_presentation(&pres);
        let pres_node = &doc.root.children[0];
        assert_eq!(pres_node.children.len(), 3); // layout + master + slide
        assert_eq!(pres_node.children[0].tag, "layout:Title");
        assert_eq!(pres_node.children[1].tag, "master:Default");
        assert_eq!(pres_node.children[2].tag, "slide:0");
    }

    /// Round-trip: Spreadsheet → IRDocument → flatten → verify IDs are stable.
    /// Parse twice, IDs must match.
    #[test]
    fn test_spreadsheet_id_stability() {
        let cell = SheetCell {
            id: ElementId::content_anchored("cell", &["x"], "v"),
            row: 0,
            col: 0,
            value: Some("A1".to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let row = SheetRow {
            id: ElementId::content_anchored("row", &["r0"], ""),
            cells: vec![cell],
            height: None,
            hidden: None,
        };
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["s0"], ""),
            name: "Data".to_string(),
            rows: vec![row],
            merged_ranges: vec![],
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
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };

        let doc1 = ir_document_from_spreadsheet(&ss);
        let doc2 = ir_document_from_spreadsheet(&ss);

        assert_ids_match(&doc1.root, &doc2.root);
    }

    /// Round-trip: Presentation → IRDocument → verify IDs are stable.
    #[test]
    fn test_presentation_id_stability() {
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![
                SlideElement {
                    id: ElementId::content_anchored("shape", &["t"], ""),
                    kind: SlideElementKind::Text,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
                SlideElement {
                    id: ElementId::content_anchored("shape", &["i"], ""),
                    kind: SlideElementKind::Image,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };

        let doc1 = ir_document_from_presentation(&pres);
        let doc2 = ir_document_from_presentation(&pres);

        assert_ids_match(&doc1.root, &doc2.root);
    }

    /// Recursively assert two trees have identical IDs at every node.
    fn assert_ids_match(a: &TaggedNode, b: &TaggedNode) {
        assert_eq!(a.id.as_str(), b.id.as_str());
        assert_eq!(a.tag, b.tag);
        assert_eq!(a.children.len(), b.children.len());
        for (ca, cb) in a.children.iter().zip(b.children.iter()) {
            assert_ids_match(ca, cb);
        }
    }

    /// Multiple sheets with different names.
    #[test]
    fn test_spreadsheet_multiple_sheets() {
        let sheet1 = Sheet {
            id: ElementId::content_anchored("sheet", &["s0"], ""),
            name: "Sheet1".to_string(),
            rows: vec![SheetRow {
                id: ElementId::content_anchored("row", &["r0"], ""),
                cells: vec![SheetCell {
                    id: ElementId::content_anchored("cell", &["x"], "v"),
                    row: 0,
                    col: 0,
                    value: Some("A1".to_string()),
                    formula: None,
                    cached_value: None,
                    style_name: None,
                    number_format: None,
                    rich: None,
                    style: None,
                    data_type: None,
                    typed_value: None,
                }],
                height: None,
                hidden: None,
            }],
            merged_ranges: vec![],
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
        };
        let sheet2 = Sheet {
            id: ElementId::content_anchored("sheet", &["s1"], ""),
            name: "Sheet2".to_string(),
            rows: vec![],
            merged_ranges: vec![],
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
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet1, sheet2],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };

        let doc = ir_document_from_spreadsheet(&ss);
        let pres = &doc.root.children[0];
        assert_eq!(pres.children.len(), 2); // 2 sheets
        assert_eq!(pres.children[0].tag, "sheet:Sheet1");
        assert_eq!(pres.children[1].tag, "sheet:Sheet2");
    }

    /// Multiple slides, multiple shapes.
    #[test]
    fn test_presentation_multiple_slides() {
        let slide1 = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![
                SlideElement {
                    id: ElementId::content_anchored("shape", &["t1"], ""),
                    kind: SlideElementKind::Other("title".to_string()),
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
                SlideElement {
                    id: ElementId::content_anchored("shape", &["t2"], ""),
                    kind: SlideElementKind::Other("body".to_string()),
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let slide2 = Slide {
            id: ElementId::content_anchored("slide", &["s1"], ""),
            elements: vec![SlideElement {
                id: ElementId::content_anchored("shape", &["img1"], ""),
                kind: SlideElementKind::Image,
                text: None,
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                alignment: None,
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                data: None,
                mime_type: None,
                preset: None,
                fill_color: None,
                line_color: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide1, slide2],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };

        let doc = ir_document_from_presentation(&pres);
        let pres_node = &doc.root.children[0];
        assert_eq!(pres_node.children.len(), 2); // 2 slides
        assert_eq!(pres_node.children[0].tag, "slide:0");
        assert_eq!(pres_node.children[1].tag, "slide:1");

        let s0 = &pres_node.children[0];
        assert_eq!(s0.children.len(), 2);
        assert_eq!(s0.children[0].tag, "shape:title");
        assert_eq!(s0.children[1].tag, "shape:body");

        let s1 = &pres_node.children[1];
        assert_eq!(s1.children.len(), 1);
        assert_eq!(s1.children[0].tag, "shape:image");
    }

    /// SlideElement with position data → bbox is set on shape_node.
    #[test]
    fn test_slide_element_bbox_set() {
        let el = SlideElement {
            id: ElementId::content_anchored("shape", &["pos"], ""),
            kind: SlideElementKind::Shape,
            text: None,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            alignment: None,
            x_pt: Some(100.0),
            y_pt: Some(200.0),
            width_pt: Some(500.0),
            height_pt: Some(300.0),
            data: None,
            mime_type: None,
            preset: None,
            fill_color: None,
            line_color: None,
            ..Default::default()
        };
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![el],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let doc = ir_document_from_presentation(&pres);
        let pres_node = &doc.root.children[0];
        let slide_node = &pres_node.children[0];
        let shape = &slide_node.children[0];
        assert_eq!(shape.bbox, Some([100.0, 200.0, 500.0, 300.0]));
    }

    /// SlideElement with text → alt_text is set on shape_node.
    #[test]
    fn test_slide_element_alt_text_set() {
        let el = SlideElement {
            id: ElementId::content_anchored("shape", &["txt"], ""),
            kind: SlideElementKind::Text,
            text: Some("Hello, world!".to_string()),
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            alignment: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            data: None,
            mime_type: None,
            preset: None,
            fill_color: None,
            line_color: None,
            ..Default::default()
        };
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![el],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let doc = ir_document_from_presentation(&pres);
        let pres_node = &doc.root.children[0];
        let slide_node = &pres_node.children[0];
        let shape = &slide_node.children[0];
        assert_eq!(shape.alt_text, Some("Hello, world!".to_string()));
    }

    /// build_structure_summary for presentation extracts counts.
    #[test]
    fn test_structure_summary_presentation() {
        let slide = Slide {
            id: ElementId::content_anchored("slide", &["s0"], ""),
            elements: vec![
                SlideElement {
                    id: ElementId::content_anchored("shape", &["t1"], ""),
                    kind: SlideElementKind::Text,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
                SlideElement {
                    id: ElementId::content_anchored("shape", &["i1"], ""),
                    kind: SlideElementKind::Image,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    data: None,
                    mime_type: Some("image/png".to_string()),
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let pres = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![slide],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let doc = ir_document_from_presentation(&pres);
        let summary = build_structure_summary(&doc);
        assert_eq!(
            summary.get("document_type").unwrap().as_str().unwrap(),
            "presentation"
        );
        assert_eq!(summary.get("slide_count").unwrap().as_u64().unwrap(), 1);
        assert_eq!(summary.get("shape_count").unwrap().as_u64().unwrap(), 2);
    }

    /// build_structure_summary for spreadsheet extracts counts.
    #[test]
    fn test_structure_summary_spreadsheet() {
        let cell = SheetCell {
            id: ElementId::content_anchored("cell", &["x"], "v"),
            row: 0,
            col: 0,
            value: Some("A1".to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let row = SheetRow {
            id: ElementId::content_anchored("row", &["r0"], ""),
            cells: vec![cell],
            height: None,
            hidden: None,
        };
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["s0"], ""),
            name: "Data".to_string(),
            rows: vec![row],
            merged_ranges: vec![crate::ir::MergedRange {
                id: ElementId::content_anchored("merged", &["m0"], ""),
                start_row: 0,
                start_col: 0,
                end_row: 1,
                end_col: 1,
            }],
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
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };
        let doc = ir_document_from_spreadsheet(&ss);
        let summary = build_structure_summary(&doc);
        assert_eq!(
            summary.get("document_type").unwrap().as_str().unwrap(),
            "spreadsheet"
        );
        assert_eq!(summary.get("sheet_count").unwrap().as_u64().unwrap(), 1);
        assert_eq!(summary.get("row_count").unwrap().as_u64().unwrap(), 1);
    }
}
