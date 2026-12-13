// SPDX-License-Identifier: MIT OR Apache-2.0
//! inspect_document tool: read a document and return structure + IDs + coordinates + fidelity budget.
//!
//! This module implements the `inspect_document` CLI command, which reads a document file
//! (docx, odt, pdf) and returns a JSON summary containing:
//! - Document structure (sections, pages, etc.)
//! - Element IDs with kind/path/id triples (C2 contract)
//! - Coordinate manifest (bounding boxes for PDF)
//! - Fidelity budget (C4 contract)

use gp_core::fidelity::FidelityBudget;
use gp_core::file_access::read_document_bytes;
use gp_core::ir::*;
use gp_core::ir_convert;
use gp_core::traits::Codec;
use serde_json::json;
use std::collections::BTreeMap;

/// Inspect a document and return its IR, element IDs, coordinate manifest, and fidelity budget.
pub fn inspect_document(
    path: &str,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
) -> Result<serde_json::Value, anyhow::Error> {
    let bytes = read_document_bytes(path)
        .map_err(|e| anyhow::anyhow!("failed to read document: {}: {}", path, e))?;

    let ir = parse_document(&bytes, path)?;

    let result = build_inspect_result(&ir, path, styles, media, annots, ids, coords, bboxes);
    Ok(result)
}

/// Parse a document from a path into an IRDocument (public entry point for tabular export).
pub fn parse_document_from_path(path: &str) -> Result<IRDocument, anyhow::Error> {
    let bytes = gp_core::file_access::read_document_bytes(path)
        .map_err(|e| anyhow::anyhow!("failed to read: {}: {}", path, e))?;
    parse_document(&bytes, path)
}

/// Parse a document from bytes based on file extension.
fn parse_document(bytes: &[u8], path: &str) -> Result<IRDocument, anyhow::Error> {
    let ext = path.to_lowercase();

    if ext.ends_with(".docx") {
        let reader = adapters_ooxml::docx::DocxReader::new();
        let result = reader
            .read(bytes)
            .map_err(|diags| anyhow::anyhow!("docx parse failed: {:?}", diags))?;
        let doc: Document = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize docx IR: {}", e))?;
        let mut ir = ir_document_from_document(&doc);
        // R26.5-4: surface comments / revisions / drawings+media / hyperlinks
        // as tagged feature nodes on the document root. Best-effort: if the
        // package cannot be re-opened, the tree stays as the plain body tree.
        if let Ok(pkg) = adapters_ooxml::opc::parse_opc(bytes) {
            ir.root
                .children
                .extend(adapters_ooxml::docx::docx_feature_nodes(&pkg));
        }
        Ok(ir)
    } else if ext.ends_with(".xlsx") {
        let package = adapters_ooxml::opc::parse_opc(bytes)
            .map_err(|diags| anyhow::anyhow!("xlsx OPC parse failed: {:?}", diags))?;
        let result = adapters_ooxml::xlsx::read_xlsx(&package)
            .map_err(|diags| anyhow::anyhow!("xlsx parse failed: {:?}", diags))?;
        let ss: Spreadsheet = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize xlsx IR: {}", e))?;
        Ok(ir_convert::ir_document_from_spreadsheet(&ss))
    } else if ext.ends_with(".pptx") {
        let package = adapters_ooxml::opc::parse_opc(bytes)
            .map_err(|diags| anyhow::anyhow!("pptx OPC parse failed: {:?}", diags))?;
        let result = adapters_ooxml::pptx::read_pptx(&package)
            .map_err(|diags| anyhow::anyhow!("pptx parse failed: {:?}", diags))?;
        let pres: Presentation = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize pptx IR: {}", e))?;
        Ok(ir_convert::ir_document_from_presentation(&pres))
    } else if ext.ends_with(".odt") {
        // W6.3: parse the package once and reuse it for both the IR read and
        // the comment feature nodes (mirrors the docx branch above).
        let package = adapters_odf::manifest::parse_odf(bytes)
            .map_err(|diags| anyhow::anyhow!("odt parse failed: {:?}", diags))?;
        let result = adapters_odf::odt::read_odt(&package)
            .map_err(|diags| anyhow::anyhow!("odt parse failed: {:?}", diags))?;
        let doc: Document = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize odt IR: {}", e))?;
        let mut ir = ir_document_from_document(&doc);
        // W6.3: surface office:annotation comments as tagged feature nodes.
        ir.root
            .children
            .extend(adapters_odf::comments::comment_feature_nodes(&package));
        Ok(ir)
    } else if ext.ends_with(".ods") {
        let package = adapters_odf::manifest::parse_odf(bytes)
            .map_err(|diags| anyhow::anyhow!("ods package parse failed: {:?}", diags))?;
        let result = adapters_odf::ods::read_ods(&package)
            .map_err(|diags| anyhow::anyhow!("ods parse failed: {:?}", diags))?;
        let ss: Spreadsheet = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize ods IR: {}", e))?;
        let mut ir = ir_convert::ir_document_from_spreadsheet(&ss);
        // W6.3: surface office:annotation comments as tagged feature nodes
        // and fold styles.xml into the resolved-styles surface (the ods/odp
        // IR structs carry no styles field; the IRDocument does).
        ir.root
            .children
            .extend(adapters_odf::comments::comment_feature_nodes(&package));
        if ir.resolved_styles.is_none() {
            ir.resolved_styles = adapters_odf::styles::package_style_resolution(&package);
        }
        Ok(ir)
    } else if ext.ends_with(".odp") {
        let package = adapters_odf::manifest::parse_odf(bytes)
            .map_err(|diags| anyhow::anyhow!("odp package parse failed: {:?}", diags))?;
        let result = adapters_odf::odp::read_odp(&package)
            .map_err(|diags| anyhow::anyhow!("odp parse failed: {:?}", diags))?;
        let pres: Presentation = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize odp IR: {}", e))?;
        let mut ir = ir_convert::ir_document_from_presentation(&pres);
        // W6.3: same surfacing as the ods branch.
        ir.root
            .children
            .extend(adapters_odf::comments::comment_feature_nodes(&package));
        if ir.resolved_styles.is_none() {
            ir.resolved_styles = adapters_odf::styles::package_style_resolution(&package);
        }
        Ok(ir)
    } else if ext.ends_with(".pdf") {
        let reader = adapters_pdf::parser::PdfReader::new();
        let result = reader
            .read(bytes)
            .map_err(|diags| anyhow::anyhow!("pdf parse failed: {:?}", diags))?;
        Ok(result)
    } else {
        anyhow::bail!("unsupported format: {}", path);
    }
}

/// Build the inspect result JSON with structure, IDs, coordinates, and fidelity budget.
#[allow(clippy::too_many_arguments)]
fn build_inspect_result(
    ir: &IRDocument,
    path: &str,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
) -> serde_json::Value {
    // Collect element IDs
    let mut all_ids: Vec<serde_json::Value> = Vec::new();
    collect_ids(ir, "", &mut all_ids);

    // Build compact representation: element kind counts + first 5 samples
    let mut kind_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &all_ids {
        if let Some(kind) = entry.get("kind").and_then(|k| k.as_str()) {
            *kind_counts.entry(kind.to_string()).or_insert(0) += 1;
        }
    }
    let sample_len = all_ids.len().min(5);
    let element_ids_sample: Vec<serde_json::Value> = all_ids[..sample_len].to_vec();

    // Build coordinates block conditionally
    let coordinates_value: serde_json::Value = if coords {
        json!(build_coordinate_manifest(ir))
    } else {
        json!([])
    };

    // Build bboxes block conditionally
    let bboxes_value: serde_json::Value = if bboxes {
        json!(build_bboxes(ir))
    } else {
        json!([])
    };

    // Build fidelity budget
    let budget = build_fidelity_budget(ir);

    // Build element_ids block conditionally
    let element_ids_value: serde_json::Value = if ids { json!(all_ids) } else { json!([]) };

    let mut result = json!({
        "tool": "inspect_document",
        "path": path,
        "ir_version": IR_VERSION,
        "document_type": document_type_name(ir),
        "structure": build_structure_summary(ir),
        "element_kinds": kind_counts,
        "element_ids_sample": element_ids_sample,
        "element_ids": element_ids_value,
        "total_elements": all_ids.len(),
        "coordinates": coordinates_value,
        "bboxes": bboxes_value,
        "fidelity_budget": budget,
    });

    if styles {
        if let Some(styles_block) = build_styles_block(ir) {
            result["styles"] = styles_block;
        }
    }
    if media {
        if let Some(media_block) = build_media_block(ir) {
            result["media"] = media_block;
        }
    }
    if annots {
        result["annotations"] = build_annotations_block(ir);
    }

    result
}

/// Create an IRDocument wrapper from a Document.
fn ir_document_from_document(doc: &Document) -> IRDocument {
    let root = build_tagged_root_from_document(doc);
    IRDocument {
        ir_version: doc.ir_version.clone(),
        root,
        resolved_styles: doc.resolved_styles.clone(),
    }
}

/// Collect element IDs from an IRDocument into the result vector.
///
/// Single tagged-tree walk: every element (document, section, paragraph, run,
/// table, cell, drawing, list, ...) gets a `{kind, path, id}` entry exactly
/// once. Previous versions re-walked the same tree via
/// `collect_ids_from_tagged_tree`/`collect_item_from_tagged_node`, roughly
/// doubling `element_ids` (and `id_map` added a third full copy). That extra
/// payload is what pushed `inspect_document` tool results past LLM context
/// windows (see `budget_enforcer::enforce_inspect_budget` for the cap).
fn collect_ids(ir: &IRDocument, prefix: &str, ids: &mut Vec<serde_json::Value>) {
    collect_tagged_node(&ir.root, prefix, ids);
}

/// Recursively collect IDs from a TaggedNode tree.
fn collect_tagged_node(node: &TaggedNode, prefix: &str, ids: &mut Vec<serde_json::Value>) {
    let node_path = if prefix.is_empty() || prefix == "/" {
        format!("/{}", node.tag)
    } else {
        format!("{}/{}", prefix.trim_end_matches('/'), node.tag)
    };
    ids.push(json!({
        "kind": &node.tag,
        "path": &node_path,
        "id": node.id.as_str(),
    }));
    for child in &node.children {
        collect_tagged_node(child, &node_path, ids);
    }
}

/// Build coordinate manifest from PDF pages.
fn build_coordinate_manifest(ir: &IRDocument) -> Vec<serde_json::Value> {
    // Look for a PDF document by checking the tagged tree for page nodes
    let mut result: Vec<serde_json::Value> = Vec::new();

    for node in &ir.root.children {
        if node.tag == "page" {
            // W7 D1: pages now also carry "annotation" child nodes — the
            // coordinate manifest is a TEXT manifest, so only text nodes are
            // collected (and counted).
            let text_children: Vec<&TaggedNode> =
                node.children.iter().filter(|b| b.tag == "text").collect();
            let bboxes: Vec<serde_json::Value> = text_children
                .iter()
                .take(100) // cap for JSON size
                .map(|b| {
                    json!({
                        "id": b.id.as_str(),
                        "text": b.alt_text.as_deref().unwrap_or(""),
                        "bbox_pt": b.bbox,
                        "type": "text",
                    })
                })
                .collect();

            // Try to parse page dimensions from alt_text
            let alt = node.alt_text.as_deref().unwrap_or("");
            let width_pt = alt
                .split('x')
                .next()
                .and_then(|s| s.split_whitespace().last())
                .and_then(|s| {
                    s.trim_end_matches('p')
                        .trim_end_matches('t')
                        .parse::<f64>()
                        .ok()
                })
                .unwrap_or(0.0);
            let height_pt = alt
                .split('x')
                .nth(1)
                .and_then(|s| s.split('p').next())
                .and_then(|s| s.trim_end_matches('t').parse::<f64>().ok())
                .unwrap_or(0.0);

            // Prefer explicit page bbox from the tagged node when present
            let (width_pt, height_pt) = match node.bbox {
                Some([_, _, w, h]) if w > 0.0 && h > 0.0 => (w, h),
                _ => (width_pt, height_pt),
            };

            let page_num: usize = node
                .id
                .as_str()
                .split(':')
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);

            result.push(json!({
                "page": page_num,
                "width_pt": width_pt,
                "height_pt": height_pt,
                "bbox_count": text_children.len(),
                "bboxes": bboxes,
            }));
        }
    }

    if !result.is_empty() {
        return result;
    }

    // For document types: build section-level coordinate info
    let mut doc_result: Vec<serde_json::Value> = Vec::new();
    for child in &ir.root.children {
        if child.tag.starts_with("section:") {
            // Collect drawing coordinates inside this section (drawings carry bbox_pt)
            let drawn: Vec<serde_json::Value> = collect_drawing_coords(child)
                .into_iter()
                .take(100)
                .collect();
            doc_result.push(json!({
                "section": child.id.as_str(),
                "kind": child.tag.replace("section:", ""),
                "drawing_bboxes": drawn,
            }));
        }
    }
    doc_result
}

/// Build bounding box manifest from the tagged tree.
fn build_bboxes(ir: &IRDocument) -> Vec<serde_json::Value> {
    let mut bboxes: Vec<serde_json::Value> = Vec::new();
    collect_bboxes(&ir.root, &mut bboxes);
    bboxes
}

/// Recursively collect bounding boxes from the tagged tree.
fn collect_bboxes(node: &TaggedNode, bboxes: &mut Vec<serde_json::Value>) {
    if let Some(bbox) = node.bbox {
        bboxes.push(json!({
            "id": node.id.as_str(),
            "tag": node.tag,
            "bbox_pt": bbox,
        }));
    }
    for child in &node.children {
        collect_bboxes(child, bboxes);
    }
}

/// Collect drawing bounding boxes from a tagged section subtree.
fn collect_drawing_coords(node: &TaggedNode) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    // R26.5-4: accept prefixed `drawing:<name-or-id>` feature tags too.
    if node.tag == "drawing" || node.tag.starts_with("drawing:") {
        if let Some(bbox_pt) = node.bbox {
            out.push(json!({
                "id": node.id.as_str(),
                "bbox_pt": bbox_pt,
            }));
        }
        return out;
    }
    for child in &node.children {
        out.extend(collect_drawing_coords(child));
    }
    out
}

/// Count features by walking the tagged tree.
fn count_features(nodes: &[TaggedNode]) -> (usize, usize, usize, usize, usize, usize) {
    let mut paragraphs = 0;
    let mut tables = 0;
    let mut drawings = 0;
    let mut lists = 0;
    let mut cells = 0;
    let mut merged = 0;

    for node in nodes {
        match node.tag.as_str() {
            "paragraph" => paragraphs += 1,
            "table" => {
                tables += 1;
                let (p, t, d, l, c, m) = count_features(&node.children);
                paragraphs += p;
                tables += t;
                drawings += d;
                lists += l;
                cells += c;
                merged += m;
            }
            "drawing" | "image" => drawings += 1,
            "list" => lists += 1,
            "cell" => {
                cells += 1;
                if node.tag.starts_with("cell:")
                    || node.children.iter().any(|c| c.tag == "__merged_range")
                {
                    merged += 1;
                }
                let (_p, _t, _d, _l, c2, m) = count_features(&node.children);
                cells += c2;
                merged += m;
            }
            // R26.5-4: docx feature nodes carry the kind in the tag
            // (e.g. `drawing:Picture 1`). (The old `__cell_count` /
            // `__merged_count` pseudo-node arms were dead: those producers
            // were removed at 0035e44.)
            t if t.starts_with("drawing:") => drawings += 1,
            _ => {}
        }
        let (p, t, d, l, c2, m) = count_features(&node.children);
        paragraphs += p;
        tables += t;
        drawings += d;
        lists += l;
        cells += c2;
        merged += m;
    }
    (paragraphs, tables, drawings, lists, cells, merged)
}

/// Build a fidelity budget for the document.
fn build_fidelity_budget(ir: &IRDocument) -> serde_json::Value {
    let (paragraphs, tables, drawings, lists, cells, merged) = count_features(&ir.root.children);

    let total_features = paragraphs + tables + drawings + lists + cells + merged;
    let total = std::cmp::max(1, total_features);

    let mut budget = FidelityBudget::new();

    // Add warnings for features that may need attention
    if drawings > 50 {
        budget = budget.drop_feature("large_media_count", "high image count", drawings);
    }
    if paragraphs > 500 {
        budget = budget.drop_feature("large_document", "very high paragraph count", paragraphs);
    }

    // Confidence is the share of counted features that survive the budget
    // policy: 1.0 when nothing is dropped, lower as drops grow.
    let dropped: usize = budget.dropped_features.iter().map(|d| d.count).sum();
    let confidence = 1.0 - (dropped as f32) / (total as f32);
    let budget = budget.with_confidence(confidence);

    serde_json::to_value(&budget).unwrap_or_default()
}

/// Build styles block from a Document IR.
///
/// R26.5-4 fix: `ir.root` IS the `"document"` node for document-type IRs —
/// the old code scanned `ir.root.children` for a `"document"` tag, never
/// matched, and always returned `None`. We now operate on `ir.root` directly
/// (still recursing via `collect_style_info`). The `resolved_styles` gate
/// keeps `--styles` output byte-identical for formats that never populate it
/// (xlsx/pptx/odt/pdf roots are wrappers or `"pdf"`, so they are unaffected).
fn build_styles_block(ir: &IRDocument) -> Option<serde_json::Value> {
    if ir.root.tag != "document" || ir.resolved_styles.is_none() {
        return None;
    }

    // Walk the tagged tree from the document root, extracting styles info
    let mut style_entries: Vec<serde_json::Value> = Vec::new();
    let mut numbering_entries: Vec<serde_json::Value> = Vec::new();
    let mut doc_props: Option<serde_json::Value> = None;

    // Recursively collect style info from tagged tree
    collect_style_info(
        &ir.root,
        &mut style_entries,
        &mut numbering_entries,
        &mut doc_props,
    );

    // Build result object
    let mut result = serde_json::Map::new();

    // Include resolved styles from the IR (folded style chain)
    if let Some(ref resolved) = ir.resolved_styles {
        let mut resolved_map = serde_json::Map::new();
        if !resolved.para_styles.is_empty() {
            let para_styles: Vec<_> = resolved
                .para_styles
                .iter()
                .map(|(name, style)| {
                    json!({
                        "name": name,
                        "font_family": style.font_family,
                        "font_size_pt": style.font_size_pt,
                        "bold": style.bold,
                        "italic": style.italic,
                        "color": style.color,
                        "fill_color": style.fill_color,
                        "line_color": style.line_color,
                    })
                })
                .collect();
            resolved_map.insert(
                "paragraph_styles".to_string(),
                serde_json::Value::Array(para_styles),
            );
        }
        if !resolved.char_styles.is_empty() {
            let char_styles: Vec<_> = resolved
                .char_styles
                .iter()
                .map(|(name, style)| {
                    json!({
                        "name": name,
                        "font_family": style.font_family,
                        "font_size_pt": style.font_size_pt,
                        "bold": style.bold,
                        "italic": style.italic,
                        "color": style.color,
                        "fill_color": style.fill_color,
                        "line_color": style.line_color,
                    })
                })
                .collect();
            resolved_map.insert(
                "character_styles".to_string(),
                serde_json::Value::Array(char_styles),
            );
        }
        if !resolved_map.is_empty() {
            result.insert(
                "resolved_styles".to_string(),
                serde_json::Value::Object(resolved_map),
            );
        }
    }

    if style_entries.is_empty()
        && numbering_entries.is_empty()
        && doc_props.is_none()
        && result.is_empty()
    {
        return None;
    }

    if !style_entries.is_empty() {
        result.insert(
            "styles".to_string(),
            serde_json::Value::Array(style_entries),
        );
    }
    if !numbering_entries.is_empty() {
        result.insert(
            "numbering".to_string(),
            serde_json::Value::Array(numbering_entries),
        );
    }
    if let Some(props) = doc_props {
        result.insert("doc_props".to_string(), props);
    }
    if result.is_empty() {
        return None;
    }
    Some(serde_json::Value::Object(result))
}

/// Recursively collect style information from tagged tree nodes.
fn collect_style_info(
    node: &TaggedNode,
    styles: &mut Vec<serde_json::Value>,
    numbering: &mut Vec<serde_json::Value>,
    doc_props: &mut Option<serde_json::Value>,
) {
    // Check node content for style indicators
    if let Some(ref alt) = node.alt_text {
        if alt.contains("style:") || alt.contains("Style:") {
            styles.push(json!({
                "tag": node.tag,
                "alt_text": alt,
                "id": node.id.as_str(),
            }));
        }
        if alt.contains("numbering") || alt.contains("Numbering") {
            numbering.push(json!({
                "tag": node.tag,
                "alt_text": alt,
                "id": node.id.as_str(),
            }));
        }
        if alt.contains("docProps") || alt.contains("creator") || alt.contains("title") {
            *doc_props = Some(json!({
                "tag": node.tag,
                "alt_text": alt,
                "id": node.id.as_str(),
            }));
        }
    }

    for child in &node.children {
        collect_style_info(child, styles, numbering, doc_props);
    }
}

/// Build media block from Drawing/Image elements with data/mime_type.
fn build_media_block(ir: &IRDocument) -> Option<serde_json::Value> {
    let mut drawings: Vec<serde_json::Value> = Vec::new();
    let mut total_data_bytes: usize = 0;

    collect_drawings(&ir.root, &mut drawings, &mut total_data_bytes);

    let drawing_count = drawings.len();
    if drawing_count == 0 {
        return None;
    }

    Some(json!({
        "drawings": drawings,
        "image_count": drawing_count,
        "total_data_bytes": total_data_bytes,
    }))
}

/// Recursively collect drawing info from the tagged tree.
fn collect_drawings(
    node: &TaggedNode,
    drawings: &mut Vec<serde_json::Value>,
    total_bytes: &mut usize,
) {
    // R26.5-4: docx feature drawings are tagged `drawing:<name-or-id>`.
    if node.tag == "drawing" || node.tag.starts_with("drawing:") {
        let data_len = node.alt_text.as_deref().map_or(0, |alt| {
            // Parse "mime_typexdata_len" format from alt_text
            alt.split('x')
                .nth(1)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0)
        });
        *total_bytes += data_len;

        drawings.push(json!({
            "id": node.id.as_str(),
            "alt_text": node.alt_text.as_deref().unwrap_or(""),
            "mime_type": extract_mime_type(&node.alt_text),
            "bbox_pt": node.bbox,
            "data_len": data_len,
        }));
    }
    for child in &node.children {
        collect_drawings(child, drawings, total_bytes);
    }
}

/// Extract MIME type from alt_text string.
fn extract_mime_type(alt: &Option<String>) -> String {
    alt.as_deref().map_or("unknown".to_string(), |a| {
        a.split('x').next().unwrap_or("unknown").to_string()
    })
}

/// Build annotations block counting comments, tracked changes, and revisions.
fn build_annotations_block(ir: &IRDocument) -> serde_json::Value {
    let mut comments_count: usize = 0;
    let mut tracked_changes_count: usize = 0;
    let mut revisions_count: usize = 0;

    // Walk the tree to count annotation-related elements
    collect_annotation_counts(
        &ir.root,
        &mut comments_count,
        &mut tracked_changes_count,
        &mut revisions_count,
    );

    json!({
        "comments": comments_count,
        "tracked_changes": tracked_changes_count,
        "revisions": revisions_count,
    })
}

/// Recursively count annotations from the tagged tree.
fn collect_annotation_counts(
    node: &TaggedNode,
    comments: &mut usize,
    tracked_changes: &mut usize,
    revisions: &mut usize,
) {
    match node.tag.as_str() {
        "comment" | "Comment" => *comments += 1,
        "tracked_change" | "TrackedChange" | "insertion" | "deletion" => *tracked_changes += 1,
        "revision" | "Revision" => *revisions += 1,
        // R26.5-4: docx feature nodes embed their identity in the tag
        // (`comment:<id>`, `revision:insert:<id>`, `revision:delete:<id>`).
        t if t.starts_with("comment:") => *comments += 1,
        t if t.starts_with("revision:") => *revisions += 1,
        _ => {}
    }
    for child in &node.children {
        collect_annotation_counts(child, comments, tracked_changes, revisions);
    }
}

/// Get the document type name for the IR.
fn document_type_name(ir: &IRDocument) -> &'static str {
    if ir.root.children.iter().any(|c| c.tag == "page") {
        return "pdf";
    }
    if ir.root.children.iter().any(|c| c.tag == "spreadsheet") {
        return "spreadsheet";
    }
    if ir.root.children.iter().any(|c| c.tag == "presentation") {
        return "presentation";
    }
    if ir
        .root
        .children
        .iter()
        .any(|c| c.tag.starts_with("section:"))
    {
        return "document";
    }
    "unknown"
}

/// Build a structure summary for the IR.
fn build_structure_summary(ir: &IRDocument) -> serde_json::Value {
    if ir.root.children.iter().any(|c| c.tag == "page") {
        let page_count = ir.root.children.iter().filter(|c| c.tag == "page").count();
        return json!({ "pages": page_count });
    }
    if ir.root.children.iter().any(|c| c.tag == "spreadsheet") {
        let sheet_count = ir.root.children[0].children.len();
        return json!({ "sheet_count": sheet_count });
    }
    if ir.root.children.iter().any(|c| c.tag == "presentation") {
        let slide_count = ir.root.children[0]
            .children
            .iter()
            .filter(|c| c.tag.starts_with("slide:"))
            .count();
        let layout_count = ir.root.children[0]
            .children
            .iter()
            .filter(|c| c.tag.starts_with("layout:"))
            .count();
        return json!({ "slide_count": slide_count, "layout_count": layout_count });
    }
    let section_count = ir
        .root
        .children
        .iter()
        .filter(|c| c.tag.starts_with("section:"))
        .count();
    json!({ "sections": section_count })
}

/// Build a tagged tree root from a Document.
fn build_tagged_root_from_document(doc: &Document) -> TaggedNode {
    let children: Vec<TaggedNode> = doc
        .sections
        .iter()
        .map(|section| {
            let section_children: Vec<TaggedNode> =
                section.items.iter().map(section_item_to_tagged).collect();
            TaggedNode {
                id: section.id.clone(),
                tag: format!("section:{}", section_kind_name(&section.kind)),
                alt_text: None,
                bbox: None,
                children: section_children,
            }
        })
        .collect();

    TaggedNode {
        id: ElementId::derive("document", &["document"], &doc.ir_version),
        tag: "document".to_string(),
        alt_text: None,
        bbox: None,
        children,
    }
}

/// Convert a SectionItem to a TaggedNode.
fn section_item_to_tagged(item: &SectionItem) -> TaggedNode {
    match item {
        SectionItem::Paragraph(p) => {
            let children: Vec<TaggedNode> = p
                .runs
                .iter()
                .map(|run| TaggedNode {
                    id: run.id.clone(),
                    tag: "run".to_string(),
                    alt_text: Some(run.text.clone()),
                    bbox: None,
                    children: vec![],
                })
                .collect();
            TaggedNode {
                id: p.id.clone(),
                tag: "paragraph".to_string(),
                alt_text: None,
                bbox: None,
                children,
            }
        }
        SectionItem::Table(t) => {
            let children: Vec<TaggedNode> = t
                .rows
                .iter()
                .flat_map(|row| &row.cells)
                .map(|cell| TaggedNode {
                    id: cell.id.clone(),
                    tag: "cell".to_string(),
                    alt_text: None,
                    bbox: None,
                    children: vec![],
                })
                .collect();
            TaggedNode {
                id: t.id.clone(),
                tag: "table".to_string(),
                alt_text: None,
                bbox: None,
                children,
            }
        }
        SectionItem::Drawing(d) => TaggedNode {
            id: d.id.clone(),
            tag: "drawing".to_string(),
            alt_text: Some(format!("{}x{}", d.mime_type, d.data.len())),
            bbox: d.bbox_pt,
            children: vec![],
        },
        SectionItem::List(l) => {
            let children: Vec<TaggedNode> = l
                .items
                .iter()
                .map(|list_item| TaggedNode {
                    id: list_item.id.clone(),
                    tag: "list_item".to_string(),
                    alt_text: None,
                    bbox: None,
                    children: vec![],
                })
                .collect();
            TaggedNode {
                id: l.id.clone(),
                tag: "list".to_string(),
                alt_text: None,
                bbox: None,
                children,
            }
        }
    }
}

/// Get the name of a section kind.
fn section_kind_name(kind: &SectionKind) -> &'static str {
    match kind {
        SectionKind::Body => "body",
        SectionKind::Header => "header",
        SectionKind::Footer => "footer",
        SectionKind::Footnotes => "footnotes",
        SectionKind::Endnotes => "endnotes",
    }
}

/// Max tabular data rows emitted by a CSV/TSV export before truncation
/// (R26.5-7). Matches the element cap of the JSON inspect path
/// (`budget_enforcer::MAX_INSPECT_ELEMENTS`) so both tabular surfaces obey
/// the same context-budget discipline (C14).
pub const MAX_TABULAR_ROWS: usize = 1000;

/// Export spreadsheet data from an IRDocument as CSV/TSV with a
/// context-budget envelope (R26.5-7).
///
/// Walks the tagged tree looking for spreadsheet nodes, extracts cell values
/// into a 2D grid, and serializes with proper CSV quoting.
///
/// Envelope discipline (C14, mirroring the JSON path's
/// `budget_enforcer::enforce_inspect_budget`): at most
/// [`MAX_TABULAR_ROWS`] data rows are printed; the true row total is always
/// reported. The metadata is emitted as a trailing `#` comment line —
/// `# budget: rows_total=<N> rows_emitted=<M> truncated=<true|false>` —
/// chosen as the least-surprising form because the existing sheet header is
/// already a leading `//` comment line: keeping data rows contiguous after
/// the header preserves naive readers, and a trailing `#` line at EOF is
/// ignored by comment-skipping parsers while making truncation impossible
/// to miss. Documents with no tabular sheet still emit the metadata line
/// (rows_total=0) so the export never fails silently.
pub fn export_tabular(ir: &IRDocument, format: &str) -> Result<String, anyhow::Error> {
    let is_tsv = format == "tsv";
    let delimiter = if is_tsv { '\t' } else { ',' };

    // Find spreadsheet nodes in the tagged tree
    let mut sheets: Vec<(String, Vec<Vec<Option<String>>>)> = Vec::new();

    for child in &ir.root.children {
        if child.tag == "spreadsheet" {
            for sheet_node in &child.children {
                if sheet_node.tag.starts_with("sheet:") {
                    let sheet_name = sheet_node
                        .tag
                        .strip_prefix("sheet:")
                        .unwrap_or("Sheet")
                        .to_string();
                    let grid = extract_sheet_grid(sheet_node);
                    if !grid.is_empty() {
                        sheets.push((sheet_name, grid));
                    }
                }
            }
        }
    }

    let mut output = String::new();
    let (rows_total, rows_emitted) = if let Some((sheet_name, grid)) = sheets.first() {
        // Add sheet name as first line comment
        if !sheet_name.is_empty() {
            output.push_str(&format!("// Sheet: {}\n", sheet_name));
        }
        let total = grid.len();
        let emitted = total.min(MAX_TABULAR_ROWS);
        for row in grid.iter().take(emitted) {
            let mut cells: Vec<String> = Vec::new();
            for cell in row {
                let val = cell.as_deref().unwrap_or("");
                cells.push(csv_quote(val, delimiter));
            }
            output.push_str(&cells.join(&delimiter.to_string()));
            output.push('\n');
        }
        (total, emitted)
    } else {
        (0, 0)
    };

    // Trailing budget metadata (C14 envelope for the tabular path).
    output.push_str(&format!(
        "# budget: rows_total={} rows_emitted={} truncated={}\n",
        rows_total,
        rows_emitted,
        rows_emitted < rows_total
    ));

    Ok(output)
}

/// Extract cell values from a sheet tagged node into a 2D grid.
///
/// The grid is indexed [row][col] where the first row with data becomes row 0.
fn extract_sheet_grid(sheet_node: &TaggedNode) -> Vec<Vec<Option<String>>> {
    let mut max_col: usize = 0;
    let mut cells_by_pos: std::collections::BTreeMap<(usize, usize), String> =
        std::collections::BTreeMap::new();

    for row_node in &sheet_node.children {
        if !row_node.tag.starts_with("row:") {
            continue;
        }
        // Parse row index from tag
        let row_idx: usize = row_node
            .tag
            .strip_prefix("row:")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        for cell_node in &row_node.children {
            if !cell_node.tag.starts_with("cell:") {
                continue;
            }
            // Parse col index from tag "cell:row,col" — col is the part AFTER the comma
            let col_idx = cell_node
                .tag
                .strip_prefix("cell:")
                .and_then(|s| s.find(',').and_then(|pos| s[pos + 1..].parse().ok()))
                .unwrap_or(0);

            if col_idx >= max_col {
                max_col = col_idx + 1;
            }

            // Get value from alt_text if available
            let value = cell_node.alt_text.clone();
            cells_by_pos.insert((row_idx, col_idx), value.unwrap_or_default());
        }
    }

    if cells_by_pos.is_empty() {
        return vec![];
    }

    // Determine number of rows
    let max_row = cells_by_pos.keys().map(|(r, _)| *r).max().unwrap_or(0);

    // Collect merged ranges from __merged_ranges child node (if present)
    let mut merged_ranges: Vec<(usize, usize, usize, usize)> = Vec::new();
    for child in &sheet_node.children {
        if child.tag == "__merged_ranges" {
            if let Some(ref alt) = child.alt_text {
                if let Ok(arr) = serde_json::from_str::<Vec<Vec<usize>>>(alt) {
                    for r in arr {
                        if r.len() >= 4 {
                            merged_ranges.push((r[0], r[1], r[2], r[3]));
                        }
                    }
                }
            }
        }
    }

    // Size the grid to cover both populated cells and any merged range extent.
    let mut needed_cols = max_col;
    let mut needed_rows = max_row + 1;
    for (_, _, er, ec) in &merged_ranges {
        if *ec + 1 > needed_cols {
            needed_cols = *ec + 1;
        }
        if *er + 1 > needed_rows {
            needed_rows = *er + 1;
        }
    }

    // Build grid
    let mut grid = vec![vec![None; needed_cols]; needed_rows];
    for ((row, col), value) in &cells_by_pos {
        if *row < needed_rows && *col < needed_cols {
            grid[*row][*col] = Some(value.clone());
        }
    }

    // Fill merged ranges: propagate top-left cell value into spanned cells.
    for (sr, sc, er, ec) in &merged_ranges {
        let top_left = if *sr < needed_rows && *sc < needed_cols {
            grid[*sr][*sc].clone()
        } else {
            None
        };
        let row_end = (*er + 1).min(needed_rows);
        let col_end = (*ec + 1).min(needed_cols);
        for (r, row) in grid.iter_mut().enumerate().take(row_end).skip(*sr) {
            for (c, cell) in row.iter_mut().enumerate().take(col_end).skip(*sc) {
                if r == *sr && c == *sc {
                    continue;
                }
                if cell.is_none() {
                    *cell = top_left.clone();
                }
            }
        }
    }

    grid
}

/// Quote a cell value for CSV/TSV output with proper escaping.
fn csv_quote(value: &str, delimiter: char) -> String {
    let needs_quoting = value.contains(&['"', '\n', '\r', delimiter][..])
        || !value
            .chars()
            .all(|c| (c as u32) >= 0x20 && (c as u32) != 0x7f || c == '\t');
    if !needs_quoting {
        return value.to_string();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        if c == '"' {
            quoted.push_str("\"\"");
        } else {
            quoted.push(c);
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test_section_kind_name — verify all SectionKind variants.
    #[test]
    fn test_section_kind_name() {
        assert_eq!(section_kind_name(&SectionKind::Body), "body");
        assert_eq!(section_kind_name(&SectionKind::Header), "header");
        assert_eq!(section_kind_name(&SectionKind::Footer), "footer");
        assert_eq!(section_kind_name(&SectionKind::Footnotes), "footnotes");
        assert_eq!(section_kind_name(&SectionKind::Endnotes), "endnotes");
    }

    /// test_build_tagged_root_from_document — verify tagged tree structure.
    #[test]
    fn test_build_tagged_root_from_document() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![
                Section {
                    id: ElementId::derive("section", &["section:0"], &"body"),
                    kind: SectionKind::Body,
                    items: vec![SectionItem::Paragraph(Paragraph {
                        id: ElementId::derive("paragraph", &["para:0"], &"hello"),
                        runs: vec![Run {
                            drawings: vec![],
                            id: ElementId::derive("run", &["run:0"], &"hello"),
                            text: "hello".into(),
                            bold: None,
                            italic: None,
                            font_name: None,
                            font_size_pt: None,
                            underline: None,
                            strikethrough: None,
                            style_name: None,
                        }],
                        page_number: None,
                        style_name: None,
                        numbering_info: None,
                        ..Default::default()
                    })],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
                Section {
                    id: ElementId::derive("section", &["section:1"], &"footer"),
                    kind: SectionKind::Footer,
                    items: vec![],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
            ],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let root = build_tagged_root_from_document(&doc);
        assert_eq!(root.tag, "document");
        assert_eq!(root.children.len(), 2);
        assert_eq!(root.children[0].tag, "section:body");
        assert_eq!(root.children[1].tag, "section:footer");
        // Check paragraph child of first section
        assert_eq!(root.children[0].children.len(), 1);
        assert_eq!(root.children[0].children[0].tag, "paragraph");
    }

    /// test_collect_ids_document — verify ID collection from a document.
    #[test]
    fn test_collect_ids_document() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Paragraph(Paragraph {
                    id: ElementId::derive("paragraph", &["para:0"], &"test"),
                    runs: vec![Run {
                        drawings: vec![],
                        id: ElementId::derive("run", &["run:0"], &"test"),
                        text: "test".into(),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        underline: None,
                        strikethrough: None,
                        style_name: None,
                    }],
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    ..Default::default()
                })],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let mut ids: Vec<serde_json::Value> = Vec::new();
        collect_ids(&ir, "", &mut ids);
        assert!(!ids.is_empty(), "Should have collected some IDs");
        // Check that all IDs have the expected fields
        for entry in &ids {
            assert!(entry["kind"].is_string());
            assert!(entry["path"].is_string());
            assert!(entry["id"].is_string());
        }
    }

    /// test_build_fidelity_budget — verify default fidelity budget serialization.
    #[test]
    fn test_build_fidelity_budget() {
        let budget = build_fidelity_budget(&IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::default(),
                tag: "document".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![],
            },
            resolved_styles: None,
        });
        assert!(budget["confidence"].is_number());
        assert_eq!(budget["confidence"].as_f64().unwrap(), 1.0);
        assert!(budget["dropped_features"].is_array());
        assert!(budget["part_warnings"].is_array());
        assert!(budget["unknown_parts"].is_array());
        assert!(budget["rendered_by"].is_null());
        assert!(!budget["has_potentially_unsafe"].as_bool().unwrap());
    }

    /// test_unsupported_format — verify unsupported format returns error.
    #[test]
    fn test_unsupported_format() {
        let result = parse_document(b"fake", "test.txt");
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(err.to_string().contains("unsupported format"));
    }

    /// test_element_ids_have_valid_format — all collected IDs match the expected pattern.
    #[test]
    fn test_element_ids_have_valid_format() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Paragraph(Paragraph {
                    id: ElementId::derive("paragraph", &["para:0"], &"test"),
                    runs: vec![Run {
                        id: ElementId::derive("run", &["run:0"], &"test"),
                        drawings: vec![],
                        text: "test".into(),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        underline: None,
                        strikethrough: None,
                        style_name: None,
                    }],
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    ..Default::default()
                })],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let mut ids: Vec<serde_json::Value> = Vec::new();
        collect_ids(&ir, "", &mut ids);
        // All IDs should match the ELEMENT_ID_PATTERN: id-[0-9a-f]{12,}
        for entry in &ids {
            let id_str = entry["id"].as_str().expect("id should be string");
            assert!(
                id_str.starts_with("id-"),
                "ID should start with 'id-': {}",
                id_str
            );
            let hex_part = &id_str[3..];
            assert!(
                hex_part.len() >= 12,
                "ID hex part should be at least 12 chars: {}",
                id_str
            );
            assert!(
                hex_part.chars().all(|c| c.is_ascii_hexdigit()),
                "ID hex part should be hex: {}",
                id_str
            );
        }
    }

    /// test_collect_ids_single_walk — each tagged tree node appears exactly once.
    #[test]
    fn test_collect_ids_single_walk() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Paragraph(Paragraph {
                    id: ElementId::derive("paragraph", &["para:0"], &"test"),
                    runs: vec![Run {
                        id: ElementId::derive("run", &["run:0"], &"test"),
                        drawings: vec![],
                        text: "hello".into(),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        underline: None,
                        strikethrough: None,
                        style_name: None,
                    }],
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    ..Default::default()
                })],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let mut ids = Vec::new();
        collect_ids(&ir, "", &mut ids);
        // Exactly 4 nodes: document root, section:body, paragraph, run
        assert_eq!(
            ids.len(),
            4,
            "collect_ids should yield exactly 4 entries, got {}",
            ids.len()
        );
        let paths: Vec<&str> = ids.iter().map(|e| e["path"].as_str().unwrap()).collect();
        assert_eq!(paths[0], "/document");
        assert_eq!(paths[1], "/document/section:body");
        assert_eq!(paths[2], "/document/section:body/paragraph");
        assert_eq!(paths[3], "/document/section:body/paragraph/run");
    }

    /// test_inspect_result_no_id_map — id_map removed (was a third full tree copy).
    #[test]
    fn test_inspect_result_no_id_map() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let result = build_inspect_result(
            &ir,
            "/test/path.docx",
            false,
            false,
            false,
            false,
            false,
            false,
        );
        assert!(
            result.get("id_map").is_none() || result["id_map"].is_null(),
            "id_map must not be present in inspect result to avoid a third full-tree copy"
        );
    }

    /// test_inspect_result_json_shape — verify the full result structure.
    #[test]
    fn test_inspect_result_json_shape() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Paragraph(Paragraph {
                    id: ElementId::derive("paragraph", &["para:0"], &"test"),
                    runs: vec![Run {
                        id: ElementId::derive("run", &["run:0"], &"test"),
                        drawings: vec![],
                        text: "test".into(),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        underline: None,
                        strikethrough: None,
                        style_name: None,
                    }],
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    ..Default::default()
                })],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let result = build_inspect_result(
            &ir,
            "/test/path.docx",
            false,
            false,
            false,
            false,
            false,
            false,
        );

        // Verify top-level fields
        assert_eq!(result["tool"].as_str().unwrap(), "inspect_document");
        assert_eq!(result["path"].as_str().unwrap(), "/test/path.docx");
        assert_eq!(result["ir_version"].as_str().unwrap(), IR_VERSION);
        assert_eq!(result["document_type"].as_str().unwrap(), "document");
        assert!(result["structure"].is_object());
        assert!(result["element_kinds"].is_object());
        assert!(result["element_ids_sample"].is_array());
        assert!(result["total_elements"].is_number());
        assert!(result["coordinates"].is_array());
        assert!(result["fidelity_budget"].is_object());

        // Verify element_ids_sample entries have required fields
        for entry in result["element_ids_sample"].as_array().unwrap() {
            assert!(entry["kind"].is_string(), "Missing kind in: {}", entry);
            assert!(entry["path"].is_string(), "Missing path in: {}", entry);
            assert!(entry["id"].is_string(), "Missing id in: {}", entry);
        }

        // Verify element_kinds counts sum to total_elements
        let total = result["total_elements"].as_u64().unwrap() as usize;
        let kinds_sum: usize = result["element_kinds"]
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_u64().unwrap() as usize)
            .sum();
        assert_eq!(
            total, kinds_sum,
            "element_kinds counts must sum to total_elements"
        );
    }

    /// test_inspect_table_document — verify table ID collection.
    #[test]
    fn test_inspect_table_document() {
        let cell = Cell {
            id: ElementId::derive("cell", &["cell:0"], &"data"),
            contents: vec![],
            colspan: None,
            rowspan: None,
        };
        let row = Row { cells: vec![cell] };
        let table = Table {
            id: ElementId::derive("table", &["table:0"], &"test"),
            rows: vec![row],
        };
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Table(table)],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let mut ids: Vec<serde_json::Value> = Vec::new();
        collect_ids(&ir, "", &mut ids);
        // Should have section, table, cell
        let kinds: Vec<&str> = ids.iter().filter_map(|e| e["kind"].as_str()).collect();
        assert!(
            kinds.contains(&"Table") || kinds.contains(&"table"),
            "Should have Table: {:?}",
            kinds
        );
        assert!(
            kinds.contains(&"Cell") || kinds.contains(&"cell"),
            "Should have Cell: {:?}",
            kinds
        );
    }

    /// test_inspect_list_document — verify list ID collection.
    #[test]
    fn test_inspect_list_document() {
        let list_item = ListItem {
            id: ElementId::derive("listitem", &["item:0"], &"item"),
            content: vec![],
            level: 0,
        };
        let list = List {
            id: ElementId::derive("list", &["list:0"], &"test"),
            kind: ListKind::Numbered,
            items: vec![list_item],
        };
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![SectionItem::List(list)],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let mut ids: Vec<serde_json::Value> = Vec::new();
        collect_ids(&ir, "", &mut ids);
        let kinds: Vec<&str> = ids.iter().filter_map(|e| e["kind"].as_str()).collect();
        assert!(
            kinds.contains(&"List") || kinds.contains(&"list"),
            "Should have List: {:?}",
            kinds
        );
        assert!(
            kinds.contains(&"ListItem") || kinds.contains(&"list_item"),
            "Should have ListItem: {:?}",
            kinds
        );
    }

    /// test_document_type_names — verify document type detection for different IR types.
    #[test]
    fn test_document_type_names() {
        // Document type
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"test"),
                kind: SectionKind::Body,
                items: vec![],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        assert_eq!(document_type_name(&ir), "document");

        // PDF type
        let pdf_ir = IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::derive("pdf", &["pdf:0"], &"test"),
                tag: "pdf".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![TaggedNode {
                    id: ElementId::derive("page", &["page:0"], &"p0"),
                    tag: "page".to_string(),
                    alt_text: Some("Page 0: 612x792pt".to_string()),
                    bbox: None,
                    children: vec![],
                }],
            },
            resolved_styles: None,
        };
        assert_eq!(document_type_name(&pdf_ir), "pdf");

        // Unknown type
        let unknown_ir = IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::default(),
                tag: "unknown".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![],
            },
            resolved_styles: None,
        };
        assert_eq!(document_type_name(&unknown_ir), "unknown");
    }

    /// test_structure_summary — verify structure summary for documents and PDFs.
    #[test]
    fn test_structure_summary() {
        // Document with 2 sections
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![
                Section {
                    id: ElementId::derive("section", &["section:0"], &"s0"),
                    kind: SectionKind::Body,
                    items: vec![],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
                Section {
                    id: ElementId::derive("section", &["section:1"], &"s1"),
                    kind: SectionKind::Body,
                    items: vec![],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
            ],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let summary = build_structure_summary(&ir);
        assert_eq!(summary["sections"].as_u64().unwrap(), 2);

        // PDF with 3 pages
        let pdf_ir = IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::derive("pdf", &["pdf:0"], &"test"),
                tag: "pdf".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![
                    TaggedNode {
                        id: ElementId::derive("page", &["page:0"], &"p0"),
                        tag: "page".to_string(),
                        alt_text: Some("Page 0: 612x792pt".to_string()),
                        bbox: None,
                        children: vec![],
                    },
                    TaggedNode {
                        id: ElementId::derive("page", &["page:1"], &"p1"),
                        tag: "page".to_string(),
                        alt_text: Some("Page 1: 612x792pt".to_string()),
                        bbox: None,
                        children: vec![],
                    },
                    TaggedNode {
                        id: ElementId::derive("page", &["page:2"], &"p2"),
                        tag: "page".to_string(),
                        alt_text: Some("Page 2: 612x792pt".to_string()),
                        bbox: None,
                        children: vec![],
                    },
                ],
            },
            resolved_styles: None,
        };
        let summary = build_structure_summary(&pdf_ir);
        assert_eq!(summary["pages"].as_u64().unwrap(), 3);
    }

    /// test_coordinate_manifest_document — verify coordinate manifest for documents.
    #[test]
    fn test_coordinate_manifest_document() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![
                Section {
                    id: ElementId::derive("section", &["section:0"], &"s0"),
                    kind: SectionKind::Body,
                    items: vec![],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
                Section {
                    id: ElementId::derive("section", &["section:1"], &"s1"),
                    kind: SectionKind::Header,
                    items: vec![],
                    headers: vec![],
                    footers: vec![],
                    footnotes: vec![],
                    endnotes: vec![],
                    ..Default::default()
                },
            ],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let coords = build_coordinate_manifest(&ir);
        assert_eq!(coords.len(), 2);
        assert_eq!(
            coords[0]["section"].as_str().unwrap(),
            ir.root.children[0].id.as_str()
        );
    }

    /// test_coordinate_manifest_pdf — verify coordinate manifest for PDFs.
    #[test]
    fn test_coordinate_manifest_pdf() {
        let pdf_ir = IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::derive("pdf", &["pdf:0"], &"test"),
                tag: "pdf".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![TaggedNode {
                    id: ElementId::derive("page", &["page:0"], &"p0"),
                    tag: "page".to_string(),
                    alt_text: Some("Page 0: 612x792pt".to_string()),
                    bbox: Some([0.0, 0.0, 612.0, 792.0]),
                    children: vec![
                        TaggedNode {
                            id: ElementId::derive("text", &["text:0"], &"hello"),
                            tag: "text".to_string(),
                            alt_text: Some("hello".to_string()),
                            bbox: Some([100.0, 700.0, 150.0, 688.0]),
                            children: vec![],
                        },
                        TaggedNode {
                            id: ElementId::derive("text", &["text:1"], &"world"),
                            tag: "text".to_string(),
                            alt_text: Some("world".to_string()),
                            bbox: Some([160.0, 700.0, 220.0, 688.0]),
                            children: vec![],
                        },
                    ],
                }],
            },
            resolved_styles: None,
        };
        let coords = build_coordinate_manifest(&pdf_ir);
        assert_eq!(coords.len(), 1);
        assert_eq!(coords[0]["page"].as_u64().unwrap(), 0);
        assert_eq!(coords[0]["bbox_count"].as_u64().unwrap(), 2);
        assert_eq!(coords[0]["width_pt"].as_f64().unwrap(), 612.0);
        assert_eq!(coords[0]["height_pt"].as_f64().unwrap(), 792.0);
        // Per-text bbox coordinates are surfaced (actual coordinates, not alt_text only)
        let bboxes = coords[0]["bboxes"].as_array().unwrap();
        assert_eq!(bboxes[0]["text"].as_str().unwrap(), "hello");
        assert_eq!(bboxes[0]["bbox_pt"][0].as_f64().unwrap(), 100.0);
        assert_eq!(bboxes[0]["bbox_pt"][2].as_f64().unwrap(), 150.0);
        assert_eq!(bboxes[0]["type"].as_str().unwrap(), "text");
    }

    /// test_coordinate_manifest_drawing — document drawings carry bbox_pt.
    #[test]
    fn test_coordinate_manifest_drawing() {
        let drawing = Drawing {
            id: ElementId::derive("drawing", &["drawing:0"], &"img"),
            mime_type: "image/png".into(),
            data: "abcd".into(),
            bbox_pt: Some([20.0, 30.0, 220.0, 130.0]),
        };
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"s0"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Drawing(drawing)],
                headers: vec![],
                footers: vec![],
                footnotes: vec![],
                endnotes: vec![],
                ..Default::default()
            }],
            fields: vec![],
            comments: vec![],
            tracked_changes: vec![],
            template: None,
            revisions: vec![],
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let coords = build_coordinate_manifest(&ir);
        assert_eq!(coords.len(), 1);
        let drawn = coords[0]["drawing_bboxes"].as_array().unwrap();
        assert_eq!(drawn.len(), 1, "drawing bbox should be surfaced");
        assert_eq!(drawn[0]["bbox_pt"][0].as_f64().unwrap(), 20.0);
        assert_eq!(drawn[0]["bbox_pt"][3].as_f64().unwrap(), 130.0);
    }

    /// test_export_tabular_columns_and_merged — CSV columns use the real column
    /// index (not the row index) and merged ranges propagate the top-left value.
    #[test]
    fn test_export_tabular_columns_and_merged() {
        let cell = |row: usize, col: usize, value: &str| SheetCell {
            id: ElementId::derive("sheet_cell", &[&format!("{}:{}", row, col)], &value),
            row,
            col,
            value: Some(value.to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
        };
        let sheet = Sheet {
            id: ElementId::derive("sheet", &["sheet:0"], &"Main"),
            name: "Main".into(),
            rows: vec![
                SheetRow {
                    id: ElementId::derive("sheet_row", &["row:0"], &0),
                    cells: vec![cell(0, 0, "a"), cell(0, 2, "c")],
                    height: None,
                    hidden: None,
                },
                SheetRow {
                    id: ElementId::derive("sheet_row", &["row:1"], &1),
                    cells: vec![cell(1, 1, "b")],
                    height: None,
                    hidden: None,
                },
            ],
            merged_ranges: vec![MergedRange {
                id: ElementId::derive("merged", &["merged:0"], &"A1:B1"),
                start_row: 0,
                start_col: 0,
                end_row: 0,
                end_col: 1,
            }],
            ..Default::default()
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
        };
        let ir = ir_convert::ir_document_from_spreadsheet(&ss);
        let csv = export_tabular(&ir, "csv").unwrap();
        // Column indices must be honoured: "c" stays in column C, "b" in column B.
        // R26.5-7: the tabular path now ends with the budget metadata comment.
        assert_eq!(
            csv,
            "// Sheet: Main\na,a,c\n,b,\n# budget: rows_total=2 rows_emitted=2 truncated=false\n"
        );
    }

    /// R26.5-7: CSV export truncates rows beyond MAX_TABULAR_ROWS and reports
    /// the true totals in the trailing budget metadata line.
    #[test]
    fn test_export_tabular_budget_truncation() {
        let cell = |row: usize, value: &str| SheetCell {
            id: ElementId::derive("sheet_cell", &[&row.to_string()], &value),
            row,
            col: 0,
            value: Some(value.to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
        };
        let rows: Vec<SheetRow> = (0..(MAX_TABULAR_ROWS + 250))
            .map(|r| SheetRow {
                id: ElementId::derive("sheet_row", &[&r.to_string()], &r),
                cells: vec![cell(r, &format!("v{}", r))],
                height: None,
                hidden: None,
            })
            .collect();
        let sheet = Sheet {
            id: ElementId::derive("sheet", &["sheet:0"], &"Big"),
            name: "Big".into(),
            rows,
            merged_ranges: vec![],
            ..Default::default()
        };
        let ss = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
        };
        let ir = ir_convert::ir_document_from_spreadsheet(&ss);
        let csv = export_tabular(&ir, "csv").unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        // 1 header comment + MAX_TABULAR_ROWS data rows + 1 budget line.
        assert_eq!(lines.len(), MAX_TABULAR_ROWS + 2);
        let budget = lines.last().unwrap();
        assert!(budget.starts_with("# budget: "), "{budget}");
        assert!(budget.contains(&format!("rows_total={}", MAX_TABULAR_ROWS + 250)));
        assert!(budget.contains(&format!("rows_emitted={}", MAX_TABULAR_ROWS)));
        assert!(budget.contains("truncated=true"));
        assert_eq!(lines[1], "v0");
        assert_eq!(
            lines[MAX_TABULAR_ROWS],
            &format!("v{}", MAX_TABULAR_ROWS - 1)
        );
    }

    /// R26.5-7: a document with no spreadsheet still emits the budget metadata
    /// line (rows_total=0) instead of failing silently.
    #[test]
    fn test_export_tabular_no_sheets_reports_zero_budget() {
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ..Default::default()
        };
        let ir = ir_document_from_document(&doc);
        let csv = export_tabular(&ir, "csv").unwrap();
        assert_eq!(
            csv,
            "# budget: rows_total=0 rows_emitted=0 truncated=false\n"
        );
    }

    // -----------------------------------------------------------------------
    // W7 D4: the new PDF IR nodes (annotations under pages; form_field /
    // outline / diagnostic under root) flow through the budgeted inspect
    // output honestly — counted in element_kinds, preserved in
    // total_elements, and never leaking into the TEXT coordinate manifest.
    // -----------------------------------------------------------------------

    fn synth_pdf_ir(annotation_count: usize) -> IRDocument {
        let mut page_children: Vec<TaggedNode> = Vec::new();
        for i in 0..annotation_count {
            page_children.push(TaggedNode {
                id: ElementId::derive(
                    "annotation",
                    &["annot", &format!("a{}", i)],
                    &format!("a{}", i),
                ),
                tag: "annotation".to_string(),
                alt_text: Some("Highlight: synthetic".to_string()),
                bbox: Some([0.0, 0.0, 10.0, 10.0]),
                children: vec![],
            });
        }
        let page = TaggedNode {
            id: ElementId::derive("page", &["page:0"], &"p0"),
            tag: "page".to_string(),
            alt_text: Some("Page 1: 612x792pt".to_string()),
            bbox: Some([0.0, 0.0, 612.0, 792.0]),
            children: page_children,
        };
        IRDocument {
            ir_version: IR_VERSION.to_string(),
            root: TaggedNode {
                id: ElementId::derive("pdf", &["pdf:0"], &"synth"),
                tag: "pdf".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![page],
            },
            resolved_styles: None,
        }
    }

    /// 50 annotation nodes: kinds sum to total_elements, the annotation kind
    /// counts 50, the coordinate manifest stays text-only (bbox_count 0), and
    /// the stamped envelope carries a positive token estimate.
    #[test]
    fn test_inspect_pdf_annotation_nodes_counted_in_budget() {
        let ir = synth_pdf_ir(50);
        let result = build_inspect_result(
            &ir,
            "/test/synth.pdf",
            false,
            false,
            false,
            false,
            true,
            false,
        );

        // Coordinate manifest: the page has only annotation children, so the
        // text manifest must show zero bboxes (annotations are not text).
        let coords = result["coordinates"].as_array().unwrap();
        assert_eq!(coords.len(), 1);
        assert_eq!(
            coords[0]["bbox_count"].as_u64().unwrap(),
            0,
            "annotation nodes must not leak into the text coordinate manifest"
        );

        let stamped = crate::budget_enforcer::stamp_envelope(result);
        let total = stamped["total_elements"].as_u64().unwrap();
        let kinds = stamped["element_kinds"].as_object().unwrap();
        let kinds_sum: u64 = kinds.values().map(|v| v.as_u64().unwrap()).sum();
        assert_eq!(
            total as usize, kinds_sum as usize,
            "kinds must sum to total_elements"
        );
        assert_eq!(kinds["annotation"].as_u64().unwrap(), 50);
        assert_eq!(kinds["page"].as_u64().unwrap(), 1);
        assert_eq!(kinds["pdf"].as_u64().unwrap(), 1);
        assert!(
            stamped["__budget"]["tokens_est"].as_u64().unwrap() > 0,
            "stamped envelope must carry a positive token estimate"
        );
    }

    /// More than 1000 elements: total_elements preserves the true count while
    /// the compact sample stays capped (build_inspect_result caps at 5; the
    /// enforcer's 1000 cap then has headroom and does not truncate).
    #[test]
    fn test_inspect_pdf_large_element_count_preserved() {
        let ir = synth_pdf_ir(1200);
        let result = build_inspect_result(
            &ir,
            "/test/synth-big.pdf",
            false,
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(
            result["element_ids_sample"].as_array().unwrap().len(),
            5,
            "build_inspect_result caps the compact sample at 5"
        );
        let true_total = result["total_elements"].as_u64().unwrap();
        assert!(
            true_total > 1000,
            "synthetic document must exceed the enforcer cap, got {}",
            true_total
        );

        let enforced = crate::budget_enforcer::enforce_inspect_budget(result)
            .expect("under-enforcer-cap sample passes");
        let enforced = crate::budget_enforcer::stamp_envelope(enforced);
        assert_eq!(
            enforced["total_elements"].as_u64().unwrap(),
            true_total,
            "total_elements must preserve the true count after enforcement"
        );
        assert_eq!(enforced["element_ids_sample"].as_array().unwrap().len(), 5);
    }

    /// Enforcer-level semantics for the 1000 cap itself: a response whose
    /// sample really does exceed the cap is truncated, and total_elements
    /// survives the truncation.
    #[test]
    fn test_enforce_inspect_budget_caps_oversized_sample() {
        let sample: Vec<serde_json::Value> = (0..1500)
            .map(|i| {
                serde_json::json!({"kind": "annotation", "path": "/pdf/page/annotation", "id": format!("a{}", i)})
            })
            .collect();
        let response = serde_json::json!({
            "tool": "inspect_document",
            "element_ids_sample": sample,
            "total_elements": 1502,
        });
        let enforced = crate::budget_enforcer::enforce_inspect_budget(response)
            .expect("truncation is not an error");
        assert_eq!(
            enforced["element_ids_sample"].as_array().unwrap().len(),
            1000
        );
        assert_eq!(enforced["total_elements"].as_u64().unwrap(), 1502);
    }
}
