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

/// B1 (OD2-C): inspect detail levels.
///
/// - [`DetailLevel::Summary`] — the historical structure-only shape: byte-
///   stable goldens + the C14 §7.4 gate (`summary` < 500 tokens). Unchanged.
/// - [`DetailLevel::Full`] — adds the document content surface
///   (`surface.<format>`, see [`build_word_surface`]) behind pagination caps
///   ([`SurfaceOptions`]).
///
/// Wire-level mapping (documented per OD2-C): the CLI `--detail` flag accepts
/// `summary` (default), `full`, and `feature` (alias of `full` for this
/// tranche). The MCP `inspect_document` `detail` param additionally accepts
/// the legacy levels `ids` (structure + element IDs, no surface) and
/// `detailed` (alias of `full`); an unrecognized level degrades to summary
/// WITH a `GP-W-317` warning diagnostic — never silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailLevel {
    #[default]
    Summary,
    Full,
}

impl DetailLevel {
    /// Parse a `detail` level string. Accepts `summary`, `full`, `feature`
    /// (the CLI flag surface). Returns `None` for unrecognized levels so the
    /// caller can refuse or warn honestly (INV-2).
    pub fn parse(level: &str) -> Option<DetailLevel> {
        match level {
            "summary" => Some(DetailLevel::Summary),
            "full" | "feature" => Some(DetailLevel::Full),
            _ => None,
        }
    }
}

/// Default cap for the `detail=full` content surface (B1/OD2-C): the number
/// of ELEMENTS emitted before pagination kicks in. An element is one paragraph
/// OR one table row OR one spreadsheet sheet row, so the cap bounds output on
/// pathological tables/sheets (a 100k-row table or sheet emits at most this
/// many rows, never all 100k). Rationale: the largest corpus docx body carries
/// 61 paragraphs, so 200 covers essentially every real-world small-to-medium
/// document in full while bounding the large ones. Override with
/// `--max-elements` / `max_elements`; `0` means unlimited (the `diff
/// --max-ops` convention).
pub const DEFAULT_FULL_SURFACE_ELEMENTS: usize = 200;

/// B1 (OD2-C): options controlling `detail=full` surface emission.
#[derive(Debug, Clone, Default)]
pub struct SurfaceOptions {
    /// Emit `surface.<format>` alongside the summary fields.
    pub enabled: bool,
    /// Element cap. An element is one paragraph OR one table row OR one
    /// spreadsheet sheet row (so the cap bounds output on large tables/sheets).
    /// `None` = [`DEFAULT_FULL_SURFACE_ELEMENTS`], `Some(0)` = unlimited (the
    /// export path uses this).
    pub max_elements: Option<usize>,
    /// Elements to skip before emitting; an element is one paragraph OR one
    /// table row OR one spreadsheet sheet row (pagination cursor).
    pub offset: usize,
}

impl SurfaceOptions {
    /// Effective cap (`None` → default, `Some(0)` → unlimited).
    fn effective_cap(&self) -> usize {
        match self.max_elements {
            None => DEFAULT_FULL_SURFACE_ELEMENTS,
            Some(0) => usize::MAX,
            Some(n) => n,
        }
    }
}

/// A parsed document: the tagged-tree IR plus the format-specific source IR
/// the content surface is built from.
///
/// B1 ships the Word-family source (`docx`/`odt` → [`Document`]); B3 adds the
/// spreadsheet source (`xlsx` → [`Spreadsheet`]); B2 adds the presentation
/// source (`pptx` → [`Presentation`]). The response shape is a format-keyed
/// `surface` object so those plug in without a wire change.
pub struct ParsedDocument {
    /// The tagged-tree IR (summary/ids/coords/bboxes surfaces).
    pub ir: IRDocument,
    /// The Word-processing IR when the source is docx/odt — the B1 content
    /// surface source. `None` for other formats.
    pub word_document: Option<Document>,
    /// The spreadsheet IR when the source is xlsx/ods — the B3 content
    /// surface source. `None` for other formats.
    pub spreadsheet: Option<Spreadsheet>,
    /// The presentation IR when the source is pptx/odp — the B2 content
    /// surface source. `None` for other formats.
    pub presentation: Option<Presentation>,
    /// Format key for the `surface` object (`"docx"`, `"odt"`, `"xlsx"`,
    /// `"pptx"`, …).
    pub format: Option<String>,
}

/// Inspect a document and return its IR, element IDs, coordinate manifest, and fidelity budget.
#[allow(clippy::too_many_arguments)]
pub fn inspect_document(
    path: &str,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
    surface: &SurfaceOptions,
) -> Result<serde_json::Value, anyhow::Error> {
    let bytes = read_document_bytes(path)
        .map_err(|e| anyhow::anyhow!("failed to read document: {}: {}", path, e))?;

    let parsed = parse_document_with_source(&bytes, path)?;

    let result = build_inspect_result(
        &parsed, path, styles, media, annots, ids, coords, bboxes, surface,
    );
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
    parse_document_with_source(bytes, path).map(|parsed| parsed.ir)
}

/// Parse a document from bytes, retaining the format-specific source IR
/// ([`ParsedDocument`]). The docx/odt branches keep the Word `Document` IR
/// for the B1 content surface; other branches carry `word_document: None`
/// (B2/B3 will populate their own sources).
fn parse_document_with_source(bytes: &[u8], path: &str) -> Result<ParsedDocument, anyhow::Error> {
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
        Ok(ParsedDocument {
            ir,
            word_document: Some(doc),
            spreadsheet: None,
            presentation: None,
            format: Some("docx".to_string()),
        })
    } else if ext.ends_with(".xlsx") {
        let package = adapters_ooxml::opc::parse_opc(bytes)
            .map_err(|diags| anyhow::anyhow!("xlsx OPC parse failed: {:?}", diags))?;
        let result = adapters_ooxml::xlsx::read_xlsx(&package)
            .map_err(|diags| anyhow::anyhow!("xlsx parse failed: {:?}", diags))?;
        let ss: Spreadsheet = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize xlsx IR: {}", e))?;
        // B3: the Spreadsheet IR is the xlsx content-surface source.
        Ok(ParsedDocument {
            ir: ir_convert::ir_document_from_spreadsheet(&ss),
            word_document: None,
            spreadsheet: Some(ss),
            presentation: None,
            format: Some("xlsx".to_string()),
        })
    } else if ext.ends_with(".pptx") {
        let package = adapters_ooxml::opc::parse_opc(bytes)
            .map_err(|diags| anyhow::anyhow!("pptx OPC parse failed: {:?}", diags))?;
        let result = adapters_ooxml::pptx::read_pptx(&package)
            .map_err(|diags| anyhow::anyhow!("pptx parse failed: {:?}", diags))?;
        let pres: Presentation = serde_json::from_slice(&result.ir)
            .map_err(|e| anyhow::anyhow!("failed to deserialize pptx IR: {}", e))?;
        // B2: the Presentation IR is the pptx content-surface source.
        Ok(ParsedDocument {
            ir: ir_convert::ir_document_from_presentation(&pres),
            word_document: None,
            spreadsheet: None,
            presentation: Some(pres),
            format: Some("pptx".to_string()),
        })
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
        // B1: odt shares the Word `Document` IR, so the content surface
        // applies here too (keyed `odt`).
        Ok(ParsedDocument {
            ir,
            word_document: Some(doc),
            spreadsheet: None,
            presentation: None,
            format: Some("odt".to_string()),
        })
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
        // C2 (alignment-audit §9.5 B1): the Spreadsheet IR is the ods
        // content-surface source (same surface family as xlsx, keyed `ods`),
        // so core_properties read-back surfaces here too.
        Ok(ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: Some(ss),
            presentation: None,
            format: Some("ods".to_string()),
        })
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
        // C2 (alignment-audit §9.5 B1): the Presentation IR is the odp
        // content-surface source (same surface family as pptx, keyed `odp`),
        // so core_properties read-back surfaces here too.
        Ok(ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: None,
            presentation: Some(pres),
            format: Some("odp".to_string()),
        })
    } else if ext.ends_with(".pdf") {
        let reader = adapters_pdf::parser::PdfReader::new();
        let result = reader
            .read(bytes)
            .map_err(|diags| anyhow::anyhow!("pdf parse failed: {:?}", diags))?;
        Ok(ParsedDocument {
            ir: result,
            word_document: None,
            spreadsheet: None,
            presentation: None,
            format: None,
        })
    } else {
        anyhow::bail!("unsupported format: {}", path);
    }
}

/// Build the inspect result JSON with structure, IDs, coordinates, and fidelity budget.
///
/// B1 (OD2-C): when `surface.enabled` and the parsed document carries a
/// Word-family source, a format-keyed `surface` object is added alongside
/// the historical summary fields (additive — the summary shape is unchanged,
/// goldens stay byte-stable).
#[allow(clippy::too_many_arguments)]
fn build_inspect_result(
    parsed: &ParsedDocument,
    path: &str,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
    surface: &SurfaceOptions,
) -> serde_json::Value {
    let ir = &parsed.ir;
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

    // B1 (OD2-C): the detail=full content surface, format-keyed so B2/B3 can
    // add `surface.pptx` / `surface.xlsx` without a wire change. B3 adds the
    // xlsx source (`surface.xlsx`); B2 adds the pptx source (`surface.pptx`).
    if surface.enabled {
        if let Some(fmt) = parsed.format.as_deref() {
            if let Some(doc) = parsed.word_document.as_ref() {
                result["surface"] = json!({ fmt: build_word_surface(doc, surface) });
            } else if let Some(ss) = parsed.spreadsheet.as_ref() {
                result["surface"] = json!({ fmt: build_xlsx_surface(ss, surface) });
            } else if let Some(pres) = parsed.presentation.as_ref() {
                result["surface"] = json!({ fmt: build_pptx_surface(pres, surface) });
            }
        }
    }

    result
}

/// Build the B1 content surface for a Word-family document (docx/odt).
///
/// Additive wire shape (C7 schema 1.9.0), keyed by source format under
/// `surface.<format>`. Carries, behind pagination caps:
///
/// - `core_properties` — docProps (creator/title/…; only non-null fields),
/// - `comments?` — every comment on the document (F1/D2):
///   `{id, comment_id, author, text}` plus `date?` / `initials?` when the
///   package carries them (see [`surface_comment`]). COMPLETE and UNPAGINATED
///   — comments are bounded in practice and are not body-flow elements (same
///   precedent as the xlsx sheet-level comment lists); emitted only when the
///   document has comments.
/// - `footnotes?` — every `w:footnote` entry of `word/footnotes.xml` (B3,
///   workplan 2026-12-30): `{id, note_id, type, text}` (see
///   [`surface_footnote`]). COMPLETE and UNPAGINATED, the comments-block
///   precedent; emitted only when the document carries footnotes. The
///   entries include Word's machinery rows — `type` distinguishes
///   `separator` / `continuationSeparator` from normal footnotes.
/// - `sections[]` — per section: `id`, `kind`, `page` (width/height/orientation
///   in pt), `margins_pt`, `columns`, `paragraphs[]` (each `{id, style, text,
///   runs[]}` with run `{id, text, bold, italic, size_pt, color, font, …}`),
///   `tables[]` (each `{id, rows[][], rows_total, rows_emitted, rows_offset}`),
///   and — for the body section — `headers[]` / `footers[]` (full text, not
///   paginated),
/// - `pagination` — `{offset, max_elements, elements_total, elements_emitted,
///   truncated}`.
///
/// **Pagination unit = element = one paragraph OR one table row** (B1
/// refinement, OD2-C). Table rows are the unit — not whole tables — so the cap
/// actually bounds output size on pathological tables (a 100k-row table emits
/// at most `max_elements` rows, never all 100k). Elements stream in document
/// order across sections: each paragraph is one element; each table contributes
/// `rows.len()` consecutive elements (its rows, in order). A table whose rows
/// straddle the window boundary is emitted as the in-window slice and reports
/// `rows_total` (the table's full row count), `rows_emitted` (rows in this
/// window), and `rows_offset` (index of the first emitted row within the table)
/// so a caller paging through can reassemble unambiguously.
///
/// `max_elements` `Some(0)` means unlimited (the export path). `truncated` is
/// true only when elements exist BEYOND the emission window that were NOT
/// emitted (`window_end < elements_total`) — elements skipped by `offset` are
/// held back by request, not truncation, so they never set `truncated`.
/// Headers/footers are emitted in full (not paginated); lists/drawings are not
/// pagination elements (they remain visible via `element_kinds` / `--media`).
fn build_word_surface(doc: &Document, opts: &SurfaceOptions) -> serde_json::Value {
    let cap = opts.effective_cap();
    let offset = opts.offset;
    // Window end (exclusive), saturating so an unlimited cap cannot overflow.
    let window_end = offset.saturating_add(cap);

    // True element total (paragraphs + table rows) across all sections, in
    // document order — the honest denominator for `pagination`.
    let mut elements_total = 0usize;
    for section in &doc.sections {
        for item in &section.items {
            match item {
                SectionItem::Paragraph(_) => elements_total += 1,
                SectionItem::Table(t) => elements_total += t.rows.len(),
                SectionItem::Drawing(_) | SectionItem::List(_) => {}
            }
        }
    }

    let mut sections_out: Vec<serde_json::Value> = Vec::new();
    let mut elements_emitted = 0usize;
    let mut global_index = 0usize;

    for section in &doc.sections {
        let mut paragraphs_out: Vec<serde_json::Value> = Vec::new();
        let mut tables_out: Vec<serde_json::Value> = Vec::new();

        for item in &section.items {
            match item {
                SectionItem::Paragraph(p) => {
                    if global_index >= offset && global_index < window_end {
                        paragraphs_out.push(surface_paragraph(p));
                        elements_emitted += 1;
                    }
                    global_index += 1;
                }
                SectionItem::Table(t) => {
                    // The table occupies element indices
                    // [global_index, global_index + rows.len()). Emit the slice
                    // that overlaps the window [offset, window_end).
                    let rows_total = t.rows.len();
                    let table_start = global_index;
                    let overlap_start = table_start.max(offset);
                    let overlap_end = (table_start + rows_total).min(window_end);
                    if overlap_start < overlap_end {
                        let rows_offset = overlap_start - table_start;
                        let rows_emitted = overlap_end - overlap_start;
                        let emitted_rows: Vec<Vec<String>> = t.rows
                            [rows_offset..rows_offset + rows_emitted]
                            .iter()
                            .map(|row| row.cells.iter().map(surface_cell_text).collect())
                            .collect();
                        elements_emitted += rows_emitted;
                        tables_out.push(json!({
                            "id": t.id.as_str(),
                            "rows": emitted_rows,
                            "rows_total": rows_total,
                            "rows_emitted": rows_emitted,
                            "rows_offset": rows_offset,
                        }));
                    }
                    global_index += rows_total;
                }
                // Drawings/lists are not pagination elements (see docs).
                SectionItem::Drawing(_) | SectionItem::List(_) => {}
            }
        }

        let mut sec = json!({
            "id": section.id.as_str(),
            "kind": section_kind_name(&section.kind),
        });

        // Section page geometry (margins / orientation / page size), in points.
        if let Some(info) = section.info.as_ref() {
            let mut page = serde_json::Map::new();
            if let Some(w) = info.page_width {
                page.insert("width_pt".to_string(), json!(w));
            }
            if let Some(h) = info.page_height {
                page.insert("height_pt".to_string(), json!(h));
            }
            if let Some(o) = info.orientation.as_ref() {
                page.insert("orientation".to_string(), json!(o));
            }
            if !page.is_empty() {
                sec["page"] = serde_json::Value::Object(page);
            }
            if let Some(m) = info.margins.as_ref() {
                let mut mm = serde_json::Map::new();
                if let Some(v) = m.top {
                    mm.insert("top_pt".to_string(), json!(v));
                }
                if let Some(v) = m.bottom {
                    mm.insert("bottom_pt".to_string(), json!(v));
                }
                if let Some(v) = m.left {
                    mm.insert("left_pt".to_string(), json!(v));
                }
                if let Some(v) = m.right {
                    mm.insert("right_pt".to_string(), json!(v));
                }
                if let Some(v) = m.header {
                    mm.insert("header_pt".to_string(), json!(v));
                }
                if let Some(v) = m.footer {
                    mm.insert("footer_pt".to_string(), json!(v));
                }
                if let Some(v) = m.gutter {
                    mm.insert("gutter_pt".to_string(), json!(v));
                }
                if !mm.is_empty() {
                    sec["margins_pt"] = serde_json::Value::Object(mm);
                }
            }
            if let Some(c) = info.columns.as_ref() {
                let mut cc = serde_json::Map::new();
                if let Some(v) = c.count {
                    cc.insert("count".to_string(), json!(v));
                }
                if let Some(v) = c.space_between {
                    cc.insert("space_between_pt".to_string(), json!(v));
                }
                if let Some(v) = c.equal_width {
                    cc.insert("equal_width".to_string(), json!(v));
                }
                if let Some(v) = c.unequal_widths.as_ref() {
                    cc.insert("widths_pt".to_string(), json!(v));
                }
                if !cc.is_empty() {
                    sec["columns"] = serde_json::Value::Object(cc);
                }
            }
        }

        sec["paragraphs"] = serde_json::Value::Array(paragraphs_out);
        sec["tables"] = serde_json::Value::Array(tables_out);

        // Headers / footers: full text, not paginated (bounded by structure).
        if !section.headers.is_empty() {
            sec["headers"] = json!(section
                .headers
                .iter()
                .map(surface_header)
                .collect::<Vec<_>>());
        }
        if !section.footers.is_empty() {
            sec["footers"] = json!(section
                .footers
                .iter()
                .map(surface_footer)
                .collect::<Vec<_>>());
        }

        sections_out.push(sec);
    }

    let mut out = serde_json::Map::new();

    // Core properties (docProps) — only the fields that are present.
    if let Some(props) = doc.properties.as_ref() {
        out.insert(
            "core_properties".to_string(),
            surface_core_properties(props),
        );
    }

    // Comments (F1/D2): author + text (+ date/initials when the package
    // carries them) for every w:comment (docx) / office:annotation (odt).
    // Complete and unpaginated — comments are bounded in practice and are not
    // body-flow pagination elements (same precedent as the xlsx sheet-level
    // comment lists). Emitted only when the document has comments, so the
    // summary path (no surface) and comment-free documents are unchanged.
    if !doc.comments.is_empty() {
        out.insert(
            "comments".to_string(),
            json!(doc.comments.iter().map(surface_comment).collect::<Vec<_>>()),
        );
    }

    // Footnotes (B3, workplan 2026-12-30): id + numeric note id + type + text
    // for every w:footnote of word/footnotes.xml.  COMPLETE and UNPAGINATED —
    // footnotes are bounded in practice and are not body-flow pagination
    // elements (the comments-block precedent).  Emitted only when the
    // document carries footnotes, so the summary path (no surface) and
    // footnote-free documents are unchanged.  The reader attaches the
    // document-scoped footnotes part to the first body section; the surface
    // aggregates every section, so the placement is invisible here.
    let footnotes: Vec<&gp_core::ir::Footnote> = doc
        .sections
        .iter()
        .flat_map(|s| s.footnotes.iter())
        .collect();
    if !footnotes.is_empty() {
        out.insert(
            "footnotes".to_string(),
            json!(footnotes
                .iter()
                .map(|f| surface_footnote(f))
                .collect::<Vec<_>>()),
        );
    }

    out.insert(
        "sections".to_string(),
        serde_json::Value::Array(sections_out),
    );

    out.insert(
        "pagination".to_string(),
        json!({
            "offset": offset,
            "max_elements": if cap == usize::MAX { serde_json::Value::Null } else { json!(cap) },
            "elements_total": elements_total,
            "elements_emitted": elements_emitted,
            // truncated == elements exist beyond the emission window that were
            // NOT emitted. Elements skipped by `offset` are held back by request
            // (not truncation), so they never set this flag.
            "truncated": window_end < elements_total,
        }),
    );

    serde_json::Value::Object(out)
}

/// Build the B3 content surface for a spreadsheet document (xlsx).
///
/// Additive wire shape (C7 schema 1.9.0 — `surface` was already format-keyed
/// in B1, so `surface.xlsx` plugs in without a wire change), keyed by source
/// format under `surface.xlsx`. Carries, behind pagination caps:
///
/// - `sheets[]` — one entry per worksheet, in workbook order:
///   - `name` — the sheet title;
///   - `state` — the workbook sheet visibility state (`visible` / `hidden` /
///     `veryHidden`, B3/audit R5). The OOXML default `visible` is reported
///     explicitly when the workbook omits the attribute;
///   - `tab_color?` — the raw `<sheetPr><tabColor rgb>` value when present
///     (B3/audit R6);
///   - `merged_ranges?` — 0-based `[start_row, start_col, end_row, end_col]`
///     quadruples (R14), emitted only when the sheet has merges;
///   - `comments?` — every cell comment on the sheet (B3/audit R24):
///     `{cell_ref, author, text}`. COMPLETE and UNPAGINATED — comments are
///     bounded in practice and an anchored cell may fall outside the row
///     window, so the sheet-level list is the honest complete record;
///   - `rows[]` — the in-window slice of the sheet's rows; each row is
///     `{cells[]}` and each cell `{ref, value?, formula?, cached_value?,
///     style_name?, number_format?, data_type?, typed_value?, rich?[],
///     style?{font?, fill?, border?, alignment?}}` (B3/audit R11/R12; F2
///     adds `data_type`/`typed_value` — the openpyxl-parity type tag and
///     the resolved typed value for date / boolean cells);
///   - `auto_filter?` — F2: the sheet's `<autoFilter>` block, emitted only
///     when the worksheet carries one: `{ref_range, filter_columns[]}` with
///     each column `{col, filters[], blank?}` and each filter
///     `{operator?, val1, val2?}` (emit-what-is-set). `col` is the ECMA
///     0-based `colId`; `filters` carries the parsed `<filter>` criteria
///     (direct or `<filters>`-wrapper multi-select layout). G4 (Wave G, X3)
///     adds the other two criterion operands per column, emit-what-is-set:
///     `custom_filters[]` (`{operator?, val}`) + `custom_filters_and` (bool)
///     for a `<customFilters>` wrapper, and `top10` (`{top?, percent?, val?,
///     filter_val?}` — `val` is the ECMA CT_Top10 `@val`, the top/bottom
///     value, not a "rank" field) for a `<top10/>`. A column whose criterion
///     is a customFilters/top10 operand carries an empty `filters` array
///     alongside it (CT_FilterColumn is a choice — one criterion kind per
///     column);
///   - `rows_total` / `rows_emitted` / `rows_offset` — the sheet's row window
///     (the same reassembly contract as B1's table rows).
/// - `core_properties?` — docProps core fields (creator/title/…; only
///   non-null fields), emitted when the package carries `docProps/core.xml`
///   (C2/audit R34 — the reader never parsed the part before).  Same shape
///   as `surface.docx.core_properties`.
/// - `pagination` — `{offset, max_elements, elements_total, elements_emitted,
///   truncated}`.
///
/// **Pagination unit = element = one sheet row**, streamed across sheets in
/// workbook order (a 5 000-row sheet emits at most `max_elements` rows, never
/// all 5 000). Sheet-level metadata (name/state/tab_color/merged_ranges/
/// comments/auto_filter) is always emitted in full — it is bounded by the
/// sheet count, not the cell count. `max_elements` `Some(0)` means unlimited
/// (the export path). `truncated` follows the B1 rule: true only when elements exist
/// BEYOND the emission window that were NOT emitted (`window_end <
/// elements_total`); elements held back by `offset` never set it.
///
/// Cell `ref` values are recomputed canonically from the cell's 0-based
/// row/col indices (the IR stores indices, not the original ref string).
fn build_xlsx_surface(ss: &Spreadsheet, opts: &SurfaceOptions) -> serde_json::Value {
    let cap = opts.effective_cap();
    let offset = opts.offset;
    // Window end (exclusive), saturating so an unlimited cap cannot overflow.
    let window_end = offset.saturating_add(cap);

    // True element total: one per sheet row, across all sheets, in workbook
    // order — the honest denominator for `pagination`.
    let elements_total: usize = ss.sheets.iter().map(|s| s.rows.len()).sum();

    let mut sheets_out: Vec<serde_json::Value> = Vec::new();
    let mut elements_emitted = 0usize;
    let mut global_index = 0usize;

    for sheet in &ss.sheets {
        let rows_total = sheet.rows.len();
        let sheet_start = global_index;
        // The sheet occupies element indices [sheet_start, sheet_start +
        // rows_total). Emit the slice that overlaps [offset, window_end).
        let overlap_start = sheet_start.max(offset);
        let overlap_end = (sheet_start + rows_total).min(window_end);
        let rows_offset = overlap_start.saturating_sub(sheet_start).min(rows_total);
        let rows_emitted = overlap_end.saturating_sub(overlap_start);

        let mut rows_out: Vec<serde_json::Value> = Vec::new();
        if overlap_start < overlap_end {
            for row in &sheet.rows[rows_offset..rows_offset + rows_emitted] {
                rows_out.push(json!({
                    "cells": row.cells.iter().map(surface_xlsx_cell).collect::<Vec<_>>(),
                }));
            }
            elements_emitted += rows_emitted;
        }
        global_index += rows_total;

        let mut sh = serde_json::Map::new();
        sh.insert("name".to_string(), json!(sheet.name));
        // B3/R5: report the state explicitly; the OOXML default is visible.
        sh.insert(
            "state".to_string(),
            json!(sheet.state.as_deref().unwrap_or("visible")),
        );
        if let Some(tc) = sheet.tab_color.as_ref() {
            sh.insert("tab_color".to_string(), json!(tc));
        }
        if !sheet.merged_ranges.is_empty() {
            sh.insert(
                "merged_ranges".to_string(),
                json!(sheet
                    .merged_ranges
                    .iter()
                    .map(|m| json!([m.start_row, m.start_col, m.end_row, m.end_col]))
                    .collect::<Vec<_>>()),
            );
        }
        if !sheet.comments.is_empty() {
            sh.insert(
                "comments".to_string(),
                json!(sheet
                    .comments
                    .iter()
                    .map(|c| json!({
                        "cell_ref": c.cell_ref,
                        "author": c.author,
                        "text": c.text,
                    }))
                    .collect::<Vec<_>>()),
            );
        }
        // F2: the sheet's autoFilter criteria (the reader parsed them since
        // C6; they never reached the inspect surface before). Emit-what-is-set
        // at every level. G4 (Wave G, X3): the `custom_filters` /
        // `custom_filters_and` / `top10` keys join the block when the
        // worksheet carries those operands (the reader parses them since G4)
        // — an empty `filters` array alongside them means "no <filter>
        // criteria; the column's criterion is the customFilters/top10
        // operand shown next to it".
        if let Some(af) = sheet.auto_filter.as_ref() {
            let mut afj = serde_json::Map::new();
            afj.insert("ref_range".to_string(), json!(af.ref_range));
            afj.insert(
                "filter_columns".to_string(),
                json!(af
                    .filter_column
                    .iter()
                    .map(|c| {
                        let mut co = serde_json::Map::new();
                        co.insert("col".to_string(), json!(c.col));
                        co.insert(
                            "filters".to_string(),
                            json!(c
                                .filter_rules
                                .iter()
                                .map(|r| {
                                    let mut ro = serde_json::Map::new();
                                    if let Some(o) = r.operator.as_ref() {
                                        ro.insert("operator".to_string(), json!(o));
                                    }
                                    if let Some(v) = r.val1.as_ref() {
                                        ro.insert("val1".to_string(), json!(v));
                                    }
                                    if let Some(v) = r.val2.as_ref() {
                                        ro.insert("val2".to_string(), json!(v));
                                    }
                                    serde_json::Value::Object(ro)
                                })
                                .collect::<Vec<_>>()),
                        );
                        // G4: the customFilters operand — emit-what-is-set
                        // (keys absent when the worksheet carries none;
                        // per-condition `operator` absent when the XML
                        // attribute is absent — the ECMA default applies).
                        if let Some(cfs) = c.custom_filters.as_ref() {
                            co.insert(
                                "custom_filters".to_string(),
                                json!(cfs
                                    .custom_filter
                                    .iter()
                                    .map(|f| {
                                        let mut fo = serde_json::Map::new();
                                        if let Some(o) = f.operator.as_ref() {
                                            fo.insert("operator".to_string(), json!(o));
                                        }
                                        fo.insert("val".to_string(), json!(f.val));
                                        serde_json::Value::Object(fo)
                                    })
                                    .collect::<Vec<_>>()),
                            );
                            if let Some(and) = cfs.r#and {
                                co.insert("custom_filters_and".to_string(), json!(and));
                            }
                        }
                        // G4: the top10 operand — emit-what-is-set per field
                        // (`val` is the ECMA CT_Top10 @val — the top/bottom
                        // value, NOT a "rank" field).
                        if let Some(t) = c.top10.as_ref() {
                            let mut to = serde_json::Map::new();
                            if let Some(v) = t.top {
                                to.insert("top".to_string(), json!(v));
                            }
                            if let Some(v) = t.percent {
                                to.insert("percent".to_string(), json!(v));
                            }
                            if let Some(v) = t.val {
                                to.insert("val".to_string(), json!(v));
                            }
                            if let Some(v) = t.filter_val {
                                to.insert("filter_val".to_string(), json!(v));
                            }
                            co.insert("top10".to_string(), serde_json::Value::Object(to));
                        }
                        if let Some(b) = c.blank {
                            co.insert("blank".to_string(), json!(b));
                        }
                        serde_json::Value::Object(co)
                    })
                    .collect::<Vec<_>>()),
            );
            sh.insert("auto_filter".to_string(), serde_json::Value::Object(afj));
        }
        sh.insert("rows".to_string(), serde_json::Value::Array(rows_out));
        sh.insert("rows_total".to_string(), json!(rows_total));
        sh.insert("rows_emitted".to_string(), json!(rows_emitted));
        sh.insert("rows_offset".to_string(), json!(rows_offset));
        sheets_out.push(serde_json::Value::Object(sh));
    }

    let mut out = serde_json::Map::new();
    // C2 (audit R34): core document properties (docProps/core.xml) — same
    // shape as surface.docx/pptx `core_properties` (only non-null fields).
    // Honest null: a package without the part omits the key entirely.
    if let Some(props) = ss.properties.as_ref() {
        out.insert(
            "core_properties".to_string(),
            surface_core_properties(props),
        );
    }
    out.insert("sheets".to_string(), serde_json::Value::Array(sheets_out));
    // F3a (gap X2): chart + image read surface — emit-what-is-set at block
    // level (no `charts`/`orphan_charts`/`images` key when the package
    // carries none), full data per entry (never paginated — charts/images are
    // workbook-level structural fields like the pptx B4 `charts[]` block, and
    // the part sizes already bound them).
    if !ss.charts.is_empty() {
        out.insert(
            "charts".to_string(),
            json!(ss.charts.iter().map(surface_xlsx_chart).collect::<Vec<_>>()),
        );
    }
    if !ss.orphan_charts.is_empty() {
        out.insert(
            "orphan_charts".to_string(),
            json!(ss
                .orphan_charts
                .iter()
                .map(surface_xlsx_chart)
                .collect::<Vec<_>>()),
        );
    }
    if !ss.images.is_empty() {
        out.insert(
            "images".to_string(),
            json!(ss.images.iter().map(surface_xlsx_image).collect::<Vec<_>>()),
        );
    }
    out.insert(
        "pagination".to_string(),
        json!({
            "offset": offset,
            "max_elements": if cap == usize::MAX { serde_json::Value::Null } else { json!(cap) },
            "elements_total": elements_total,
            "elements_emitted": elements_emitted,
            // truncated == elements exist beyond the emission window that
            // were NOT emitted (B1 rule — offset-held-back elements never
            // set this flag).
            "truncated": window_end < elements_total,
        }),
    );

    serde_json::Value::Object(out)
}

/// Surface one xlsx chart (F3a): `{id, name, part_uri, sheet_index?,
/// sheet_name?, anchor_cell?, type?, grouping?, bar_dir?, title?,
/// has_legend?, legend_pos?, series[]}` — emit-what-is-set for the optional
/// fields; `series` is always emitted (possibly empty), each entry
/// `{name, categories[], values[], x_values?, bubble_sizes?,
/// multi_level_categories?}` with the FULL cached data (the same series
/// shape as the pptx B4 chart surface; values are the raw `<c:v>` cache
/// strings). `type` is the raw plot-area element name (`barChart`,
/// `pieChart`, …) — never a fabricated enum. Deliberately absent vs the
/// pptx shape: `embedded_workbook`/`title_ref` (xlsx chart `<c:f>`
/// references resolve against the host workbook this surface already
/// carries — see [`gp_core::ir::XlsxChart`]).
fn surface_xlsx_chart(chart: &XlsxChart) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(chart.id.as_str()));
    obj.insert("name".to_string(), json!(chart.name));
    obj.insert("part_uri".to_string(), json!(chart.part_uri));
    if let Some(si) = chart.sheet_index {
        obj.insert("sheet_index".to_string(), json!(si));
    }
    if let Some(sn) = chart.sheet_name.as_ref() {
        obj.insert("sheet_name".to_string(), json!(sn));
    }
    if let Some(ac) = chart.anchor_cell.as_ref() {
        obj.insert("anchor_cell".to_string(), json!(ac));
    }
    if let Some(t) = chart.chart_type.as_ref() {
        obj.insert("type".to_string(), json!(t));
    }
    if let Some(g) = chart.grouping.as_ref() {
        obj.insert("grouping".to_string(), json!(g));
    }
    if let Some(d) = chart.bar_dir.as_ref() {
        obj.insert("bar_dir".to_string(), json!(d));
    }
    if let Some(t) = chart.title.as_ref() {
        obj.insert("title".to_string(), json!(t));
    }
    if let Some(hl) = chart.has_legend {
        obj.insert("has_legend".to_string(), json!(hl));
    }
    if let Some(lp) = chart.legend_pos.as_ref() {
        obj.insert("legend_pos".to_string(), json!(lp));
    }
    obj.insert(
        "series".to_string(),
        json!(chart
            .series
            .iter()
            .map(surface_xlsx_chart_series)
            .collect::<Vec<_>>()),
    );
    serde_json::Value::Object(obj)
}

/// Surface one xlsx chart series (F3a) — the same series shape as the pptx
/// B4 chart surface (shared [`gp_core::ir::ChartSeries`] IR).
fn surface_xlsx_chart_series(s: &ChartSeries) -> serde_json::Value {
    let mut ser = serde_json::Map::new();
    ser.insert("name".to_string(), json!(s.name));
    ser.insert("categories".to_string(), json!(s.categories));
    ser.insert("values".to_string(), json!(s.values));
    if let Some(xv) = s.x_values.as_ref() {
        ser.insert("x_values".to_string(), json!(xv));
    }
    if let Some(bs) = s.bubble_sizes.as_ref() {
        ser.insert("bubble_sizes".to_string(), json!(bs));
    }
    if let Some(ml) = s.multi_level_categories.as_ref() {
        ser.insert("multi_level_categories".to_string(), json!(ml));
    }
    serde_json::Value::Object(ser)
}

/// Surface one xlsx anchored image (F3a): `{id, part_uri, format,
/// width_px?, height_px?, size_bytes, name?, descr?, sheet_index?,
/// sheet_name?, anchor_cell?}` — emit-what-is-set for the optional fields.
/// `width_px`/`height_px` are parsed from the image bytes where the format
/// carries them (PNG IHDR / JPEG SOF); other formats honestly omit them.
fn surface_xlsx_image(img: &XlsxImage) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(img.id.as_str()));
    obj.insert("part_uri".to_string(), json!(img.part_uri));
    obj.insert("format".to_string(), json!(img.format));
    if let Some(w) = img.width_px {
        obj.insert("width_px".to_string(), json!(w));
    }
    if let Some(h) = img.height_px {
        obj.insert("height_px".to_string(), json!(h));
    }
    obj.insert("size_bytes".to_string(), json!(img.size_bytes));
    if let Some(n) = img.name.as_ref() {
        obj.insert("name".to_string(), json!(n));
    }
    if let Some(d) = img.descr.as_ref() {
        obj.insert("descr".to_string(), json!(d));
    }
    if let Some(si) = img.sheet_index {
        obj.insert("sheet_index".to_string(), json!(si));
    }
    if let Some(sn) = img.sheet_name.as_ref() {
        obj.insert("sheet_name".to_string(), json!(sn));
    }
    if let Some(ac) = img.anchor_cell.as_ref() {
        obj.insert("anchor_cell".to_string(), json!(ac));
    }
    serde_json::Value::Object(obj)
}

/// Build the B2 content surface for a presentation (pptx).
///
/// Additive wire shape (C7 schema 1.9.0), keyed `surface.pptx`. Carries,
/// behind pagination caps:
///
/// - `slide_size` — `{width_pt, height_pt}` from `<p:sldSz>`,
/// - `core_properties` — docProps (creator/title/…; only non-null fields),
/// - `theme` — `{fonts: [{type_name, panel, typeface}], accent_colors}`,
/// - `slides[]` — per slide: `index`, `id`, `layout?` (`{part_uri, name?}`),
///   `notes?` (full text, not paginated), `shapes[]` (only shapes with ≥1
///   element in the window), `shapes_total`,
/// - `masters[]` — B2 remainder (only when the package carries masters):
///   per master `{name, part_uri?, layouts[]}` with each layout
///   `{part_uri, name?}` (see [`surface_pptx_master`]); master count = array
///   length,
/// - `charts[]` — B4 chart data (only when the package carries chart parts):
///   per chart `{id, name, slide_index?, type?, grouping?, bar_dir?, title?,
///   title_ref?, embedded_workbook?, has_legend?, legend_pos?, series[]}` with
///   each series `{name, categories[], values[], multi_level_categories?}` in
///   full (see [`surface_pptx_chart`]),
/// - `orphan_charts[]` — chart parts no slide rel reaches (only when the
///   package carries them; same per-chart shape without `slide_index`),
/// - `pagination` — `{offset, max_elements, elements_total, elements_emitted,
///   truncated}`.
///
/// **Pagination unit = element.** The element stream runs across slides in deck
/// order and, within a slide, across shapes in tree order. A table shape
/// contributes `table.rows.len()` elements (its rows, in order); a text shape
/// contributes `paragraphs.len()` elements (its paragraphs, in order); any other
/// shape contributes one element. Only shapes with at least one in-window
/// element are emitted (so the cap bounds shape objects), and each emitted shape
/// carries `paragraphs_total/paragraphs_emitted/paragraphs_offset` or
/// `rows_total/rows_emitted/rows_offset`. ALL slides are always emitted
/// (structural, bounded by deck size), each with `shapes_total`; notes and
/// deck-level fields are emitted in full (never paginated).
///
/// `max_elements` `Some(0)` means unlimited (the export path). `truncated` is
/// true only when elements exist BEYOND the emission window that were NOT
/// emitted (`window_end < elements_total`) — elements skipped by `offset` are
/// held back by request, not truncation.
///
/// B4: chart data ships as a deck-level `charts[]` block (emitted only when
/// the package carries chart parts; full series/categories/values, never
/// paginated — charts are deck-level structural fields like notes/theme, and
/// the chart-part size already bounds them). The per-slide shape loop is NOT
/// the attach point: charts are discovered through slide relationships in the
/// reader, and a chart part orphaned from every graphicFrame still belongs to
/// `Presentation.charts`. Each chart carries `slide_index` so callers can tie
/// it back to the slide that references it.
fn build_pptx_surface(pres: &Presentation, opts: &SurfaceOptions) -> serde_json::Value {
    let cap = opts.effective_cap();
    let offset = opts.offset;
    let window_end = offset.saturating_add(cap);

    // True element total: the global element stream across all slides.
    let elements_total: usize = pres
        .slides
        .iter()
        .flat_map(|s| s.elements.iter())
        .map(pptx_shape_element_count)
        .sum();

    let mut slides_out: Vec<serde_json::Value> = Vec::new();
    let mut elements_emitted = 0usize;
    let mut global_index = 0usize;

    for (slide_idx, slide) in pres.slides.iter().enumerate() {
        let shapes_total = slide.elements.len();
        let mut shapes_out: Vec<serde_json::Value> = Vec::new();

        for el in &slide.elements {
            let n = pptx_shape_element_count(el);
            let shape_start = global_index;
            // The shape occupies element indices [shape_start, shape_start + n).
            // Emit the slice that overlaps [offset, window_end).
            let overlap_start = shape_start.max(offset);
            let overlap_end = (shape_start + n).min(window_end);
            let emitted = overlap_end.saturating_sub(overlap_start);
            global_index += n;

            if emitted == 0 {
                continue; // no in-window element — shape is not emitted
            }
            let el_offset = overlap_start.saturating_sub(shape_start).min(n);
            elements_emitted += emitted;
            shapes_out.push(surface_pptx_shape(
                el,
                el_offset,
                emitted,
                &pres.accent_colors,
            ));
        }

        let mut sl = serde_json::Map::new();
        sl.insert("index".to_string(), json!(slide_idx));
        sl.insert("id".to_string(), json!(slide.id.as_str()));
        // Slide→layout link (emit-what-is-set): `part_uri` from the slide part's
        // `.rels`, `name` from the layout part's root `<p:sldLayout @name>`.
        if let Some(uri) = slide.layout_ref.as_ref() {
            let mut lo = serde_json::Map::new();
            lo.insert("part_uri".to_string(), json!(uri));
            if let Some(nm) = slide.layout_name.as_ref() {
                lo.insert("name".to_string(), json!(nm));
            }
            sl.insert("layout".to_string(), serde_json::Value::Object(lo));
        }
        if let Some(notes) = slide.notes.as_ref() {
            sl.insert("notes".to_string(), json!(notes));
        }
        sl.insert("shapes".to_string(), serde_json::Value::Array(shapes_out));
        sl.insert("shapes_total".to_string(), json!(shapes_total));
        slides_out.push(serde_json::Value::Object(sl));
    }

    let mut out = serde_json::Map::new();
    if pres.width_pt.is_some() || pres.height_pt.is_some() {
        let mut sz = serde_json::Map::new();
        if let Some(w) = pres.width_pt {
            sz.insert("width_pt".to_string(), json!(w));
        }
        if let Some(h) = pres.height_pt {
            sz.insert("height_pt".to_string(), json!(h));
        }
        out.insert("slide_size".to_string(), serde_json::Value::Object(sz));
    }
    if let Some(props) = pres.core_props.as_ref() {
        let cp = surface_core_properties(props);
        // Only emit when at least one property resolved (avoid `{}` noise).
        if cp.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            out.insert("core_properties".to_string(), cp);
        }
    }
    if !pres.theme_fonts.is_empty() || !pres.accent_colors.is_empty() {
        let mut th = serde_json::Map::new();
        th.insert(
            "fonts".to_string(),
            json!(pres
                .theme_fonts
                .iter()
                .map(surface_pptx_theme_font)
                .collect::<Vec<_>>()),
        );
        // Surface accent hex without the leading `#` — the B1/B3 color convention
        // (6-digit RGB), so the palette and resolved run colors agree.
        th.insert(
            "accent_colors".to_string(),
            json!(pres
                .accent_colors
                .iter()
                .map(|c| c.trim_start_matches('#'))
                .collect::<Vec<_>>()),
        );
        out.insert("theme".to_string(), serde_json::Value::Object(th));
    }
    out.insert("slides".to_string(), serde_json::Value::Array(slides_out));
    // B2 remainder (multi-master read surface): masters[] — emit-what-is-set
    // at block level (no `masters` key when the package carries no masters).
    // Per master: name + part URI + its layouts (part URI + `<p:cSld @name>`),
    // read from the master part's `slideLayout` relationships — the same
    // source python-pptx `master.slide_layouts` reads. Master count = the
    // array length; layout count/names = each master's `layouts[]`.
    if !pres.masters.is_empty() {
        out.insert(
            "masters".to_string(),
            json!(pres
                .masters
                .iter()
                .map(surface_pptx_master)
                .collect::<Vec<_>>()),
        );
    }
    // B4: chart data — emit-what-is-set at block level (no `charts` key when
    // the package carries no chart parts), full data per chart.
    if !pres.charts.is_empty() {
        out.insert(
            "charts".to_string(),
            json!(pres
                .charts
                .iter()
                .map(surface_pptx_chart)
                .collect::<Vec<_>>()),
        );
    }
    // B4 read completion: orphan chart parts (no slide rel reaches them) —
    // surfaced honestly instead of silently ignored; each entry carries the
    // same chart shape WITHOUT `slide_index` (it belongs to no slide).
    // `validate` reports OPC orphans separately; the surfaces do not
    // duplicate each other's claims.
    if !pres.orphan_charts.is_empty() {
        out.insert(
            "orphan_charts".to_string(),
            json!(pres
                .orphan_charts
                .iter()
                .map(surface_pptx_chart)
                .collect::<Vec<_>>()),
        );
    }
    out.insert(
        "pagination".to_string(),
        json!({
            "offset": offset,
            "max_elements": if cap == usize::MAX { serde_json::Value::Null } else { json!(cap) },
            "elements_total": elements_total,
            "elements_emitted": elements_emitted,
            // truncated == elements exist beyond the emission window that were
            // NOT emitted (B1 rule — offset-held-back elements never set this).
            "truncated": window_end < elements_total,
        }),
    );

    serde_json::Value::Object(out)
}

/// Surface one slide master (B2 remainder — the multi-master read surface):
/// `{name, part_uri?, layouts[]}` where each layout entry is
/// `{part_uri, name?}` (`name` = the layout's `<p:cSld @name>`, honestly
/// omitted when absent — never a fabricated fallback). The layouts are the
/// master part's `slideLayout` relationships in rels order — the same source
/// python-pptx `master.slide_layouts` reads. The master count is the
/// `masters[]` array length (structural, never paginated — like slides/notes).
fn surface_pptx_master(m: &Master) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("name".to_string(), json!(m.name));
    if let Some(uri) = m.part_uri.as_ref() {
        obj.insert("part_uri".to_string(), json!(uri));
    }
    obj.insert(
        "layouts".to_string(),
        json!(m
            .layouts
            .iter()
            .map(|l| {
                let mut lo = serde_json::Map::new();
                lo.insert("part_uri".to_string(), json!(l.part_uri));
                if let Some(nm) = l.name.as_ref() {
                    lo.insert("name".to_string(), json!(nm));
                }
                serde_json::Value::Object(lo)
            })
            .collect::<Vec<_>>()),
    );
    serde_json::Value::Object(obj)
}

/// Surface one pptx chart (B4): `{id, name, slide_index?, type?, grouping?,
/// bar_dir?, title?, title_ref?, embedded_workbook?, has_legend?,
/// legend_pos?, series[]}` — emit-what-is-set for the optional fields;
/// `series` is always emitted (possibly empty), each entry
/// `{name, categories[], values[], x_values?, bubble_sizes?,
/// multi_level_categories?}` with the FULL cached data (values are the raw
/// `<c:v>` cache strings). `type` is the raw plot-area element name
/// (`barChart`, `pieChart`, `scatterChart`, …) — never a fabricated enum;
/// `has_legend` is `<c:legend>` element presence; `legend_pos` the raw
/// `<c:legendPos @val>` (absent → omitted, never python-pptx's implicit RIGHT
/// default). C7b: `x_values`/`bubble_sizes` are emitted only for the
/// scatter/bubble families (`<c:xVal>`/`<c:bubbleSize>` caches); for those
/// families `values` carries the `<c:yVal>` cache. B4 read completion:
/// `title_ref` is the `<c:f>` cell-link of a strRef-linked title (a no-cache
/// strRef title keeps its honest empty `title`); `multi_level_categories`
/// carries ALL levels of a multi-level category axis (`categories` keeps
/// level 1); `embedded_workbook` is
/// `{part_uri, sheets[], referenced_cells[{reference, value?}]}` — the
/// chart's `ppt/embeddings/*.xlsx` parsed through the crate's own xlsx reader
/// (only the cells the chart's `c:f` references point at, never the whole
/// workbook).
fn surface_pptx_chart(chart: &Chart) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(chart.id.as_str()));
    obj.insert("name".to_string(), json!(chart.name));
    if let Some(si) = chart.slide_index {
        obj.insert("slide_index".to_string(), json!(si));
    }
    if let Some(t) = chart.chart_type.as_ref() {
        obj.insert("type".to_string(), json!(t));
    }
    if let Some(g) = chart.grouping.as_ref() {
        obj.insert("grouping".to_string(), json!(g));
    }
    if let Some(d) = chart.bar_dir.as_ref() {
        obj.insert("bar_dir".to_string(), json!(d));
    }
    if let Some(t) = chart.title.as_ref() {
        obj.insert("title".to_string(), json!(t));
    }
    // B4 read completion: the strRef title's cell-link (emit-what-is-set).
    if let Some(tr) = chart.title_ref.as_ref() {
        obj.insert("title_ref".to_string(), json!(tr));
    }
    // B4 read completion: the embedded worksheet workbook (presence + sheet
    // names + the cells the chart's c:f references point at).
    if let Some(ew) = chart.embedded_workbook.as_ref() {
        let mut ewo = serde_json::Map::new();
        ewo.insert("part_uri".to_string(), json!(ew.part_uri));
        ewo.insert("sheets".to_string(), json!(ew.sheets));
        ewo.insert(
            "referenced_cells".to_string(),
            json!(ew
                .referenced_cells
                .iter()
                .map(|c| {
                    let mut co = serde_json::Map::new();
                    co.insert("reference".to_string(), json!(c.reference));
                    // emit-what-is-set: an absent/empty cell carries the
                    // reference only (honest null value, never fabricated).
                    if let Some(v) = c.value.as_ref() {
                        co.insert("value".to_string(), json!(v));
                    }
                    serde_json::Value::Object(co)
                })
                .collect::<Vec<_>>()),
        );
        obj.insert(
            "embedded_workbook".to_string(),
            serde_json::Value::Object(ewo),
        );
    }
    if let Some(hl) = chart.has_legend {
        obj.insert("has_legend".to_string(), json!(hl));
    }
    if let Some(lp) = chart.legend_pos.as_ref() {
        obj.insert("legend_pos".to_string(), json!(lp));
    }
    obj.insert(
        "series".to_string(),
        json!(chart
            .series
            .iter()
            .map(|s| {
                let mut ser = serde_json::Map::new();
                ser.insert("name".to_string(), json!(s.name));
                ser.insert("categories".to_string(), json!(s.categories));
                ser.insert("values".to_string(), json!(s.values));
                // C7b read completion: emit-what-is-set xVal/bubbleSize for the
                // scatter/bubble families (None for category charts → omitted).
                if let Some(xv) = s.x_values.as_ref() {
                    ser.insert("x_values".to_string(), json!(xv));
                }
                if let Some(bs) = s.bubble_sizes.as_ref() {
                    ser.insert("bubble_sizes".to_string(), json!(bs));
                }
                // B4 read completion: emit-what-is-set ALL levels of a
                // multi-level category axis (None single-level → omitted;
                // `categories` keeps level 1 either way).
                if let Some(ml) = s.multi_level_categories.as_ref() {
                    ser.insert("multi_level_categories".to_string(), json!(ml));
                }
                serde_json::Value::Object(ser)
            })
            .collect::<Vec<_>>()),
    );
    serde_json::Value::Object(obj)
}

/// The number of pagination elements one pptx shape contributes: a table shape
/// contributes its row count, a text shape its paragraph count, anything else
/// contributes one.
fn pptx_shape_element_count(el: &SlideElement) -> usize {
    if let Some(t) = el.table.as_ref() {
        t.rows.len()
    } else if !el.paragraphs.is_empty() {
        el.paragraphs.len()
    } else {
        1
    }
}

/// Surface one pptx shape with its in-window content slice: `{id, kind, name?,
/// placeholder_idx?, placeholder_type?, x_pt?, y_pt?, width_pt?, height_pt?,
/// rotation?, crop_left?, crop_right?, crop_top?, crop_bottom?,
/// geometry_source?, paragraphs?[] | table?}`. `placeholder_type` is the raw
/// `<p:ph @type>` (B2 remainder), emitted only when the shape's `<p:ph>`
/// carries one — a typeless placeholder honestly carries NO type (the
/// inherited type is not package data; never python-pptx's implicit `OBJECT`
/// default). Wave F4 additions (emit-what-is-set): `rotation` (degrees,
/// `<a:xfrm @rot>` ÷ 60 000), the `crop_*` picture-crop fractions
/// (`<a:srcRect>` ÷ 100 000), and `geometry_source` (`"layout"`/`"master"` —
/// present only when the shape's geometry was resolved from the
/// layout/master placeholder chain). Text shapes carry
/// `paragraphs_total/emitted/offset`; table shapes carry
/// `rows_total/emitted/offset` (plus `col_widths_pt?`, `style_id?`,
/// `first_row?`, `band_row?`, and Wave F4's `cells?[][]` — the structured
/// cell paragraphs parallel to `rows`). Only emit-what-is-set fields.
fn surface_pptx_shape(
    el: &SlideElement,
    el_offset: usize,
    emitted: usize,
    accents: &[String],
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(el.id.as_str()));
    obj.insert("kind".to_string(), json!(el.kind_str()));
    if let Some(nm) = el.shape_name.as_ref() {
        obj.insert("name".to_string(), json!(nm));
    }
    if let Some(idx) = el.placeholder_idx {
        obj.insert("placeholder_idx".to_string(), json!(idx));
    }
    // B2 remainder: the raw `<p:ph @type>` — emit-what-is-set (a typeless
    // `<p:ph>` honestly carries no type; never python-pptx's OBJECT default).
    if let Some(pt) = el.placeholder_type.as_ref() {
        obj.insert("placeholder_type".to_string(), json!(pt));
    }
    if let Some(x) = el.x_pt {
        obj.insert("x_pt".to_string(), json!(x));
    }
    if let Some(y) = el.y_pt {
        obj.insert("y_pt".to_string(), json!(y));
    }
    if let Some(w) = el.width_pt {
        obj.insert("width_pt".to_string(), json!(w));
    }
    if let Some(h) = el.height_pt {
        obj.insert("height_pt".to_string(), json!(h));
    }
    // Wave F4 read surface (emit-what-is-set): rotation in degrees
    // (`<a:xfrm @rot>` ÷ 60 000), picture crop fractions (`<a:srcRect>`
    // ÷ 100 000), and the placeholder inherited-geometry provenance
    // (`"layout"` / `"master"` — present only when the geometry was resolved
    // from the layout/master chain, never for the shape's own `<a:xfrm>`).
    if let Some(r) = el.rotation {
        obj.insert("rotation".to_string(), json!(r));
    }
    if let Some(c) = el.crop_left {
        obj.insert("crop_left".to_string(), json!(c));
    }
    if let Some(c) = el.crop_right {
        obj.insert("crop_right".to_string(), json!(c));
    }
    if let Some(c) = el.crop_top {
        obj.insert("crop_top".to_string(), json!(c));
    }
    if let Some(c) = el.crop_bottom {
        obj.insert("crop_bottom".to_string(), json!(c));
    }
    if let Some(gs) = el.geometry_source.as_ref() {
        obj.insert("geometry_source".to_string(), json!(gs));
    }

    if let Some(t) = el.table.as_ref() {
        let mut to = serde_json::Map::new();
        if !t.col_widths_pt.is_empty() {
            to.insert("col_widths_pt".to_string(), json!(t.col_widths_pt));
        }
        if let Some(sid) = t.style_id.as_ref() {
            to.insert("style_id".to_string(), json!(sid));
        }
        if let Some(fr) = t.first_row {
            to.insert("first_row".to_string(), json!(fr));
        }
        if let Some(br) = t.band_row {
            to.insert("band_row".to_string(), json!(br));
        }
        let end = (el_offset + emitted).min(t.rows.len());
        to.insert(
            "rows".to_string(),
            json!(t.rows[el_offset.min(t.rows.len())..end]),
        );
        to.insert("rows_total".to_string(), json!(t.rows.len()));
        to.insert("rows_emitted".to_string(), json!(emitted));
        to.insert("rows_offset".to_string(), json!(el_offset));
        // Wave F4: the structured cell paragraphs — PARALLEL to `rows`
        // (same row window, `cells[row][col]` → that cell's paragraph
        // objects with their runs, hyperlink included), emitted only when
        // the table carries them (emit-what-is-set).
        if !t.cell_paragraphs.is_empty() {
            let c_end = (el_offset + emitted).min(t.cell_paragraphs.len());
            to.insert(
                "cells".to_string(),
                json!(
                    t.cell_paragraphs[el_offset.min(t.cell_paragraphs.len())..c_end]
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|cell| {
                                    serde_json::Value::Array(
                                        cell.iter()
                                            .map(|p| surface_pptx_paragraph(p, accents))
                                            .collect(),
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                        .collect::<Vec<_>>()
                ),
            );
        }
        obj.insert("table".to_string(), serde_json::Value::Object(to));
    } else if !el.paragraphs.is_empty() {
        let end = (el_offset + emitted).min(el.paragraphs.len());
        obj.insert(
            "paragraphs".to_string(),
            json!(el.paragraphs[el_offset.min(el.paragraphs.len())..end]
                .iter()
                .map(|p| surface_pptx_paragraph(p, accents))
                .collect::<Vec<_>>()),
        );
        obj.insert("paragraphs_total".to_string(), json!(el.paragraphs.len()));
        obj.insert("paragraphs_emitted".to_string(), json!(emitted));
        obj.insert("paragraphs_offset".to_string(), json!(el_offset));
    }
    serde_json::Value::Object(obj)
}

/// Surface one pptx paragraph: `{text, runs[], alignment?, level?,
/// line_spacing?, line_spacing_pt?, space_before_pt?, space_after_pt?,
/// bullet_char?, bullet_autonum_type?, bullet_none?, bullet_size_pct?}` where
/// `text` is the concatenation of its runs' text. An `<a:br>` line break is
/// carried in `runs[]` as an entry with `text: "\n"` + `line_break: true`
/// (B2 remainder — python-pptx renders the same break as `"\v"` inside
/// `paragraph.text`), so `text` keeps the break at its exact position. The
/// four `bullet_*` keys are the Wave F4 read-back (emit-what-is-set;
/// `bullet_none: true` ONLY when the paragraph carries `<a:buNone/>` — an
/// explicit "no bullet", distinct from the key's absence). `accents`
/// resolves `scheme:<name>` run colors to theme hex where possible.
fn surface_pptx_paragraph(p: &PptxParagraph, accents: &[String]) -> serde_json::Value {
    let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
    let mut obj = serde_json::Map::new();
    obj.insert("text".to_string(), json!(text));
    obj.insert(
        "runs".to_string(),
        json!(p
            .runs
            .iter()
            .map(|r| surface_pptx_run(r, accents))
            .collect::<Vec<_>>()),
    );
    if let Some(al) = p.alignment.as_ref() {
        obj.insert("alignment".to_string(), json!(al));
    }
    if let Some(lv) = p.level {
        obj.insert("level".to_string(), json!(lv));
    }
    // Wave C5 read surface: emit-what-is-set (C5).
    if let Some(ls) = p.line_spacing {
        obj.insert("line_spacing".to_string(), json!(ls));
    }
    if let Some(lsp) = p.line_spacing_pt {
        obj.insert("line_spacing_pt".to_string(), json!(lsp));
    }
    if let Some(sb) = p.space_before_pt {
        obj.insert("space_before_pt".to_string(), json!(sb));
    }
    if let Some(sa) = p.space_after_pt {
        obj.insert("space_after_pt".to_string(), json!(sa));
    }
    // Wave F4 read-back (alignment-audit §14.5): the bullet group —
    // emit-what-is-set. `bullet_char` (the `<a:buChar @char>` verbatim),
    // `bullet_autonum_type` (the raw `<a:buAutoNum @type>`), `bullet_none`
    // (`true` ONLY when the paragraph carries `<a:buNone/>` — an explicit
    // "no bullet", distinct from the key's absence, which means
    // unspecified/inherited), and `bullet_size_pct` (`<a:buSzPct @val>` ÷
    // 1000). A paragraph with no bullet element at all carries NONE of the
    // four keys.
    if let Some(bc) = p.bullet_char.as_ref() {
        obj.insert("bullet_char".to_string(), json!(bc));
    }
    if let Some(ba) = p.bullet_autonum_type.as_ref() {
        obj.insert("bullet_autonum_type".to_string(), json!(ba));
    }
    if let Some(bn) = p.bullet_none {
        obj.insert("bullet_none".to_string(), json!(bn));
    }
    if let Some(bs) = p.bullet_size_pct {
        obj.insert("bullet_size_pct".to_string(), json!(bs));
    }
    serde_json::Value::Object(obj)
}

/// Surface one pptx run: `{text, <only the props that are set>}` — mirrors
/// [`surface_run`]'s emit-what-is-set convention (`font`/`size_pt`/`color`).
/// An `<a:br>` line-break entry (B2 remainder) additionally carries
/// `line_break: true` (its `text` is the `"\n"` representation). A run whose
/// `<a:rPr>` carries `<a:hlinkClick>` additionally carries a `hyperlink`
/// object (`{target, tooltip?, rid?}` — C3 read side, emit-what-is-set).
fn surface_pptx_run(r: &PptxRun, accents: &[String]) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("text".to_string(), json!(r.text));
    if let Some(lb) = r.line_break {
        obj.insert("line_break".to_string(), json!(lb));
    }
    if let Some(b) = r.bold {
        obj.insert("bold".to_string(), json!(b));
    }
    if let Some(i) = r.italic {
        obj.insert("italic".to_string(), json!(i));
    }
    if let Some(u) = r.underline {
        obj.insert("underline".to_string(), json!(u));
    }
    if let Some(f) = r.font_name.as_ref() {
        obj.insert("font".to_string(), json!(f));
    }
    if let Some(sz) = r.font_size_pt {
        obj.insert("size_pt".to_string(), json!(sz));
    }
    if let Some(c) = r.color.as_ref() {
        obj.insert("color".to_string(), json!(resolve_pptx_color(c, accents)));
    }
    // C3 read side (alignment-audit §10.5): the run's `<a:hlinkClick>`
    // target, resolved against the slide part's rels by the reader. Emit-
    // what-is-set: the `hyperlink` key appears only when the run carries an
    // hlinkClick (a run without one honestly carries no hyperlink field);
    // inside, `target`/`tooltip`/`rid` appear only when set — `target` is the
    // URL verbatim for an external rel, the resolved package part URI for an
    // internal slide-jump rel (python-pptx `run.hyperlink.address` parity:
    // the same target; python-pptx surfaces the RAW rel target for internal
    // jumps, this surface the unambiguous package URI). An hlinkClick whose
    // r:id resolves to no rel surfaces with `rid` but NO `target` (honest
    // absence of a target — never fabricated).
    if let Some(hl) = r.hyperlink.as_ref() {
        let mut h = serde_json::Map::new();
        if let Some(t) = hl.target.as_ref() {
            h.insert("target".to_string(), json!(t));
        }
        if let Some(tt) = hl.tooltip.as_ref() {
            h.insert("tooltip".to_string(), json!(tt));
        }
        if let Some(rid) = hl.rid.as_ref() {
            h.insert("rid".to_string(), json!(rid));
        }
        obj.insert("hyperlink".to_string(), serde_json::Value::Object(h));
    }
    serde_json::Value::Object(obj)
}

/// Resolve a reader-stored run color to a surface value. Convention: 6-digit
/// RGB **without** a leading `#`, matching the B1 (docx) and B3 (xlsx) surfaces
/// and python-pptx's `str(RGBColor)`. `scheme:accent<N>` → the theme accent hex
/// with its leading `#` stripped when present (else the honest `scheme:<name>`);
/// an sRGB value → the reader-stored raw `val` verbatim. Never fabricates.
fn resolve_pptx_color(raw: &str, accents: &[String]) -> String {
    if let Some(name) = raw.strip_prefix("scheme:") {
        if let Some(idx) = pptx_accent_index(name) {
            if let Some(hex) = accents.get(idx) {
                return hex.trim_start_matches('#').to_string();
            }
        }
        return format!("scheme:{}", name);
    }
    // sRGB: the reader stores the raw `val` (e.g. "FF0000"); surface verbatim.
    raw.trim_start_matches('#').to_string()
}

/// Map a theme scheme color name to its `accent_colors` index (accent1–accent6
/// → 0–5). Other scheme names (dk1/lt1/hlink/…) have no accent slot → `None`.
fn pptx_accent_index(name: &str) -> Option<usize> {
    match name {
        "accent1" => Some(0),
        "accent2" => Some(1),
        "accent3" => Some(2),
        "accent4" => Some(3),
        "accent5" => Some(4),
        "accent6" => Some(5),
        _ => None,
    }
}

/// Surface one theme font: `{type_name, panel, typeface}`. The reader stores the
/// typeface in `minor_font` (leaving `major_font` empty) for both major and
/// minor schemes, so the typeface is the first non-empty of the two.
fn surface_pptx_theme_font(tf: &ThemeFont) -> serde_json::Value {
    let typeface = if !tf.major_font.is_empty() {
        tf.major_font.clone()
    } else {
        tf.minor_font.clone()
    };
    json!({
        "type_name": tf.type_name,
        "panel": tf.panel,
        "typeface": typeface,
    })
}

/// Surface one spreadsheet cell: `{ref, value?, formula?, cached_value?,
/// style_name?, number_format?, data_type?, typed_value?, rich?[], style?}` —
/// only the fields that are present (B3; F2 adds `data_type` + `typed_value`
/// — the openpyxl-parity type tag and the resolved typed value for date /
/// boolean cells, see [`SheetCell::data_type`] in the IR).
fn surface_xlsx_cell(cell: &SheetCell) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "ref".to_string(),
        json!(format!(
            "{}{}",
            col_index_to_letters(cell.col),
            cell.row + 1
        )),
    );
    if let Some(v) = cell.value.as_ref() {
        obj.insert("value".to_string(), json!(v));
    }
    if let Some(f) = cell.formula.as_ref() {
        obj.insert("formula".to_string(), json!(f));
    }
    if let Some(cv) = cell.cached_value.as_ref() {
        obj.insert("cached_value".to_string(), json!(cv));
    }
    if let Some(sn) = cell.style_name.as_ref() {
        obj.insert("style_name".to_string(), json!(sn));
    }
    if let Some(nf) = cell.number_format.as_ref() {
        obj.insert("number_format".to_string(), json!(nf));
    }
    // F2: the openpyxl-parity data type + the typed value (date cells carry
    // an ISO 8601 string, boolean cells a real JSON bool — emit-what-is-set).
    if let Some(dt) = cell.data_type.as_ref() {
        obj.insert("data_type".to_string(), json!(dt));
    }
    if let Some(tv) = cell.typed_value.as_ref() {
        obj.insert("typed_value".to_string(), tv.clone());
    }
    if let Some(rich) = cell.rich.as_ref() {
        obj.insert(
            "rich".to_string(),
            json!(rich.iter().map(surface_xlsx_cell_run).collect::<Vec<_>>()),
        );
    }
    if let Some(st) = cell.style.as_ref() {
        let styled = surface_xlsx_cell_style(st);
        // Omit the key entirely when every section filtered out (an `s`
        // index that resolved to nothing worth reporting).
        if styled.as_object().map(|o| !o.is_empty()).unwrap_or(false) {
            obj.insert("style".to_string(), styled);
        }
    }
    serde_json::Value::Object(obj)
}

/// Surface one spreadsheet rich-text run: `{text, <only the props that are
/// set>}` (B3 — mirrors [`surface_run`]'s emit-what-is-set convention).
fn surface_xlsx_cell_run(r: &CellRun) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("text".to_string(), json!(r.text));
    if let Some(b) = r.bold {
        obj.insert("bold".to_string(), json!(b));
    }
    if let Some(c) = r.color.as_ref() {
        obj.insert("color".to_string(), json!(c));
    }
    if let Some(s) = r.strikethrough {
        obj.insert("strikethrough".to_string(), json!(s));
    }
    if let Some(sz) = r.size {
        obj.insert("size_pt".to_string(), json!(sz));
    }
    serde_json::Value::Object(obj)
}

/// Surface a resolved cell style: `{font?, fill?, border?, alignment?}` —
/// only the sections that resolved to SOMETHING (B3). Colors carry the IR's
/// 6-digit RGB convention; `tab_color` at sheet level carries the raw XML
/// value.
///
/// Empty sections are filtered out (B1 emit-what-is-set convention): Excel
/// and openpyxl always write empty `<border><left/>…` / `<patternFill/>`
/// children, so an unfiltered projection drowns real values in `{}` noise.
/// A section is emitted when at least one of its fields is set; border lines
/// with neither style nor color are dropped individually.
fn surface_xlsx_cell_style(st: &SheetCellStyle) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    if let Some(f) = st.font.as_ref() {
        let has_any = f.name.is_some()
            || f.size_pt.is_some()
            || f.bold.is_some()
            || f.italic.is_some()
            || f.underline.is_some()
            || f.color.is_some();
        if has_any {
            let mut fo = serde_json::Map::new();
            if let Some(n) = f.name.as_ref() {
                fo.insert("name".to_string(), json!(n));
            }
            if let Some(sz) = f.size_pt {
                fo.insert("size_pt".to_string(), json!(sz));
            }
            if let Some(b) = f.bold {
                fo.insert("bold".to_string(), json!(b));
            }
            if let Some(i) = f.italic {
                fo.insert("italic".to_string(), json!(i));
            }
            if let Some(u) = f.underline {
                fo.insert("underline".to_string(), json!(u));
            }
            if let Some(c) = f.color.as_ref() {
                fo.insert("color".to_string(), json!(c));
            }
            obj.insert("font".to_string(), serde_json::Value::Object(fo));
        }
    }
    if let Some(fi) = st.fill.as_ref() {
        let has_any = fi.pattern_type.is_some() || fi.fg_color.is_some() || fi.bg_color.is_some();
        if has_any {
            let mut fio = serde_json::Map::new();
            if let Some(p) = fi.pattern_type.as_ref() {
                fio.insert("pattern_type".to_string(), json!(p));
            }
            if let Some(c) = fi.fg_color.as_ref() {
                fio.insert("fg_color".to_string(), json!(c));
            }
            if let Some(c) = fi.bg_color.as_ref() {
                fio.insert("bg_color".to_string(), json!(c));
            }
            obj.insert("fill".to_string(), serde_json::Value::Object(fio));
        }
    }
    if let Some(b) = st.border.as_ref() {
        let mut bo = serde_json::Map::new();
        for (key, line) in [
            ("left", b.left.as_ref()),
            ("right", b.right.as_ref()),
            ("top", b.top.as_ref()),
            ("bottom", b.bottom.as_ref()),
            ("diagonal", b.diagonal.as_ref()),
        ] {
            if let Some(l) = line {
                // Drop lines with neither style nor color (empty `<left/>`
                // children Excel/openpyxl always write).
                if l.style.is_none() && l.color.is_none() {
                    continue;
                }
                let mut lo = serde_json::Map::new();
                if let Some(s) = l.style.as_ref() {
                    lo.insert("style".to_string(), json!(s));
                }
                if let Some(c) = l.color.as_ref() {
                    lo.insert("color".to_string(), json!(c));
                }
                bo.insert(key.to_string(), serde_json::Value::Object(lo));
            }
        }
        if !bo.is_empty() {
            obj.insert("border".to_string(), serde_json::Value::Object(bo));
        }
    }
    if let Some(a) = st.alignment.as_ref() {
        let has_any = a.horizontal.is_some()
            || a.vertical.is_some()
            || a.wrap_text.is_some()
            || a.text_rotation.is_some();
        if has_any {
            let mut ao = serde_json::Map::new();
            if let Some(h) = a.horizontal.as_ref() {
                ao.insert("horizontal".to_string(), json!(h));
            }
            if let Some(v) = a.vertical.as_ref() {
                ao.insert("vertical".to_string(), json!(v));
            }
            if let Some(w) = a.wrap_text {
                ao.insert("wrap_text".to_string(), json!(w));
            }
            if let Some(t) = a.text_rotation {
                ao.insert("text_rotation".to_string(), json!(t));
            }
            obj.insert("alignment".to_string(), serde_json::Value::Object(ao));
        }
    }
    serde_json::Value::Object(obj)
}

/// Convert a zero-based column index to Excel column letters (0 → "A",
/// 25 → "Z", 26 → "AA"). Mirrors adapters-ooxml's `col_to_ref` column half
/// for the surface's canonical cell refs (B3).
fn col_index_to_letters(col: usize) -> String {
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
    col_str
}

/// Surface a paragraph: `{id, style?, text, runs[]}`. `text` is the
/// concatenation of run texts (matches python-docx `paragraph.text`).
fn surface_paragraph(p: &Paragraph) -> serde_json::Value {
    let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(p.id.as_str()));
    if let Some(style) = p.style_name.as_ref() {
        obj.insert("style".to_string(), json!(style));
    }
    obj.insert("text".to_string(), json!(text));
    obj.insert(
        "runs".to_string(),
        json!(p.runs.iter().map(surface_run).collect::<Vec<_>>()),
    );
    serde_json::Value::Object(obj)
}

/// Surface a single run: `{id, text, <only the props that are set>}`.
fn surface_run(r: &Run) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(r.id.as_str()));
    obj.insert("text".to_string(), json!(r.text));
    if let Some(b) = r.bold {
        obj.insert("bold".to_string(), json!(b));
    }
    if let Some(i) = r.italic {
        obj.insert("italic".to_string(), json!(i));
    }
    if let Some(sz) = r.font_size_pt {
        obj.insert("size_pt".to_string(), json!(sz));
    }
    if let Some(c) = r.color.as_ref() {
        obj.insert("color".to_string(), json!(c));
    }
    if let Some(f) = r.font_name.as_ref() {
        obj.insert("font".to_string(), json!(f));
    }
    if let Some(u) = r.underline {
        obj.insert("underline".to_string(), json!(u));
    }
    if let Some(s) = r.strikethrough {
        obj.insert("strikethrough".to_string(), json!(s));
    }
    if let Some(sn) = r.style_name.as_ref() {
        obj.insert("style".to_string(), json!(sn));
    }
    serde_json::Value::Object(obj)
}

/// Surface a table in full: `{id, rows[][], rows_total, rows_emitted,
/// rows_offset}` — each cell is its flat text. Used for headers/footers, which
/// are emitted whole (never paginated), so `rows_total == rows_emitted` and
/// `rows_offset == 0`. Keeps the table-object shape identical to the paginated
/// body tables emitted by `build_word_surface`.
fn surface_table(t: &Table) -> serde_json::Value {
    let rows: Vec<Vec<String>> = t
        .rows
        .iter()
        .map(|row| row.cells.iter().map(surface_cell_text).collect())
        .collect();
    let n = rows.len();
    json!({
        "id": t.id.as_str(),
        "rows": rows,
        "rows_total": n,
        "rows_emitted": n,
        "rows_offset": 0,
    })
}

/// Surface a comment (F1/D2): `{id, comment_id, author, text}` plus `date` /
/// `initials` ONLY when the package carries them (emit-what-is-set — the
/// surface's discipline). `text` is the comment body's paragraph texts joined
/// by newlines (the comment-body counterpart of [`surface_cell_text`]).
/// Used by `build_word_surface` for the `--detail full` `comments[]` block —
/// the shipped read surface for comment author/text (the `comment:<id>`
/// feature nodes carry the author in `alt_text` but no body text).
fn surface_comment(c: &Comment) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(c.id.as_str()));
    obj.insert("comment_id".to_string(), json!(c.comment_id));
    obj.insert("author".to_string(), json!(c.author));
    obj.insert("text".to_string(), json!(surface_comment_text(&c.content)));
    if let Some(d) = c.date.as_ref() {
        obj.insert("date".to_string(), json!(d));
    }
    if let Some(i) = c.initials.as_ref() {
        obj.insert("initials".to_string(), json!(i));
    }
    serde_json::Value::Object(obj)
}

/// Flat text of a comment body: the paragraph texts joined by newlines
/// (mirrors [`surface_cell_text`]). Tables/lists inside a comment body are
/// not emitted — comment bodies are paragraph-only in practice, and an
/// honest paragraph-text subset beats a speculative table shape here.
fn surface_comment_text(content: &[SectionItem]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for item in content {
        if let SectionItem::Paragraph(p) = item {
            let t: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            parts.push(t);
        }
    }
    parts.join("\n")
}

/// B3 (workplan 2026-12-30): the docx footnotes block entry — id + numeric
/// note id + type + flat body text (the [`surface_comment`] mirror for
/// `word/footnotes.xml`).  `type` carries the raw `w:type` attribute when
/// the entry declares one (Word's `separator` / `continuationSeparator`
/// machinery rows) and the literal `"footnote"` otherwise — the ECMA
/// default when the attribute is absent.
fn surface_footnote(f: &gp_core::ir::Footnote) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(f.id.as_str()));
    obj.insert(
        "note_id".to_string(),
        json!(f.reference_id.clone().unwrap_or_default()),
    );
    obj.insert(
        "type".to_string(),
        json!(f
            .note_type
            .clone()
            .unwrap_or_else(|| "footnote".to_string())),
    );
    obj.insert("text".to_string(), json!(surface_comment_text(&f.content)));
    serde_json::Value::Object(obj)
}

/// Flat text of a table cell: the cell's paragraph texts joined by newlines.
fn surface_cell_text(cell: &Cell) -> String {
    let mut parts: Vec<String> = Vec::new();
    for item in &cell.contents {
        if let SectionItem::Paragraph(p) = item {
            let t: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            parts.push(t);
        }
    }
    parts.join("\n")
}

/// Shared header/footer surfacing (Header and Footer are distinct IR types
/// with identical shape): `{id, is_even_page, paragraphs[], tables?[]}`.
fn surface_hf_common(
    id: &ElementId,
    is_even_page: bool,
    content: &[SectionItem],
) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), json!(id.as_str()));
    obj.insert("is_even_page".to_string(), json!(is_even_page));
    let mut paragraphs_out: Vec<serde_json::Value> = Vec::new();
    let mut tables_out: Vec<serde_json::Value> = Vec::new();
    for item in content {
        match item {
            SectionItem::Paragraph(p) => paragraphs_out.push(surface_paragraph(p)),
            SectionItem::Table(t) => tables_out.push(surface_table(t)),
            SectionItem::Drawing(_) | SectionItem::List(_) => {}
        }
    }
    obj.insert(
        "paragraphs".to_string(),
        serde_json::Value::Array(paragraphs_out),
    );
    if !tables_out.is_empty() {
        obj.insert("tables".to_string(), serde_json::Value::Array(tables_out));
    }
    serde_json::Value::Object(obj)
}

/// Surface a header: `{id, is_even_page, paragraphs[], tables?[]}`.
fn surface_header(h: &Header) -> serde_json::Value {
    surface_hf_common(&h.id, h.is_even_page, &h.content)
}

/// Surface a footer: `{id, is_even_page, paragraphs[], tables?[]}`.
fn surface_footer(f: &Footer) -> serde_json::Value {
    surface_hf_common(&f.id, f.is_even_page, &f.content)
}

/// Surface core document properties: only the non-null fields, snake_case.
fn surface_core_properties(props: &Properties) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    macro_rules! put {
        ($field:ident) => {
            if let Some(v) = props.$field.as_ref() {
                obj.insert(stringify!($field).to_string(), json!(v));
            }
        };
    }
    put!(creator);
    put!(title);
    put!(subject);
    put!(description);
    put!(keywords);
    put!(category);
    put!(comments);
    put!(last_modified_by);
    if let Some(v) = props.revision {
        obj.insert("revision".to_string(), json!(v));
    }
    put!(created);
    put!(modified);
    put!(last_printed);
    put!(company);
    put!(manager);
    put!(language);
    put!(version);
    if let Some(v) = props.hyperlinks_based_on {
        obj.insert("hyperlinks_based_on".to_string(), json!(v));
    }
    serde_json::Value::Object(obj)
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
            // The ids surface covers CELL CONTENTS (paragraphs, runs, nested
            // tables, …): the reader indexes them (`walk_ir_items` recurses
            // `cell.contents`, and `parse_table` parses `w:tbl` inside
            // `w:tc`), so a flat cell row here would leave nested tables and
            // in-cell paragraphs discoverable-but-unaddressable in the tagged
            // tree — the two id schemes must agree (the B6 whole-tree
            // addressing discipline).  Additive for every consumer (they
            // filter by kind/path); the committed docx goldens carry no
            // tables, so their `element_kinds` counts are untouched.
            let children: Vec<TaggedNode> = t
                .rows
                .iter()
                .flat_map(|row| &row.cells)
                .map(|cell| TaggedNode {
                    id: cell.id.clone(),
                    tag: "cell".to_string(),
                    alt_text: None,
                    bbox: None,
                    children: cell.contents.iter().map(section_item_to_tagged).collect(),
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
/// context-budget envelope (R26.5-7), capped at [`MAX_TABULAR_ROWS`] rows.
///
/// See [`export_tabular_capped`] for the full envelope description.
pub fn export_tabular(ir: &IRDocument, format: &str) -> Result<String, anyhow::Error> {
    export_tabular_capped(ir, format, Some(MAX_TABULAR_ROWS))
}

/// All-sheets tabular export with an explicit row cap (B1).
///
/// Walks the tagged tree looking for spreadsheet nodes, extracts cell values
/// into 2D grids, and serializes every sheet (each preceded by its
/// `// Sheet: <name>` comment) with proper CSV quoting.
///
/// `row_cap`: `Some(n)` caps the emitted data rows at `n` across all sheets
/// (the stdout path uses [`MAX_TABULAR_ROWS`]); `None` means unlimited (the
/// `--export` file path — the full surface is the point of an export).
///
/// Envelope discipline (C14, mirroring the JSON path's
/// `budget_enforcer::enforce_inspect_budget`): the true row total (all sheets)
/// is always reported. The metadata is emitted as a trailing `#` comment line
/// — `# budget: rows_total=<N> rows_emitted=<M> truncated=<true|false>` —
/// chosen as the least-surprising form because the sheet header is already a
/// leading `//` comment line: keeping data rows contiguous after the header
/// preserves naive readers, and a trailing `#` line at EOF is ignored by
/// comment-skipping parsers while making truncation impossible to miss.
/// Documents with no tabular sheet still emit the metadata line (rows_total=0)
/// so the export never fails silently.
///
/// Single-sheet workbooks produce byte-identical output to the pre-B1
/// `export_tabular` (goldens/csv-envelope contract); multi-sheet workbooks now
/// export every sheet instead of only the first.
pub fn export_tabular_capped(
    ir: &IRDocument,
    format: &str,
    row_cap: Option<usize>,
) -> Result<String, anyhow::Error> {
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

    let cap = row_cap.unwrap_or(usize::MAX);
    let mut output = String::new();
    let mut rows_total = 0usize;
    let mut rows_emitted = 0usize;

    for (sheet_name, grid) in &sheets {
        let total = grid.len();
        rows_total += total;
        if rows_emitted >= cap {
            // Cap reached: this sheet is omitted entirely; its rows still
            // count toward rows_total so truncation stays honest.
            continue;
        }
        // Add sheet name as a leading comment line
        if !sheet_name.is_empty() {
            output.push_str(&format!("// Sheet: {}\n", sheet_name));
        }
        let room = cap - rows_emitted;
        let emitted = total.min(room);
        for row in grid.iter().take(emitted) {
            let mut cells: Vec<String> = Vec::new();
            for cell in row {
                let val = cell.as_deref().unwrap_or("");
                cells.push(csv_quote(val, delimiter));
            }
            output.push_str(&cells.join(&delimiter.to_string()));
            output.push('\n');
        }
        rows_emitted += emitted;
    }

    // Trailing budget metadata (C14 envelope for the tabular path).
    output.push_str(&format!(
        "# budget: rows_total={} rows_emitted={} truncated={}\n",
        rows_total,
        rows_emitted,
        rows_emitted < rows_total
    ));

    Ok(output)
}

/// B1 (OD2-C): export the full content surface of a document to a file.
///
/// Parses the document once and writes the *full* content to `export_path`
/// (never budget-truncated — an export is meant to be complete), then returns
/// the normal summary inspect result plus an `export` metadata object so the
/// stdout response stays small (C14 context budget). The file format is
/// derived from the extension of `export_path`:
///
/// - `.json` (default): the full inspect result with an uncapped
///   `surface.<format>` block (same styles/media/annots/ids/coords/bboxes
///   flags as the invocation), stamped with the `__budget` envelope.
/// - `.csv` / `.tsv`: a tabular grid for spreadsheet IRs (all sheets,
///   uncapped) or a long-form content CSV for Word IRs (docx/odt).
///
/// Honest refusals (INV-2, never a silent no-op): a format with no tabular or
/// content mapping (e.g. pptx/pdf → csv) refuses with `CLI-E-001`; a write
/// failure refuses with `CLI-E-002`.
#[allow(clippy::too_many_arguments)]
pub fn export_document(
    path: &str,
    export_path: &str,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
) -> Result<serde_json::Value, anyhow::Error> {
    let bytes = read_document_bytes(path)
        .map_err(|e| anyhow::anyhow!("failed to read document: {}: {}", path, e))?;
    let parsed = parse_document_with_source(&bytes, path)?;

    // Derive the export file format from the export path extension. Unknown
    // extensions default to JSON (the least-surprising, lossless form).
    let exp = export_path.to_lowercase();
    let file_fmt: &str = if exp.ends_with(".csv") {
        "csv"
    } else if exp.ends_with(".tsv") {
        "tsv"
    } else {
        "json"
    };

    let export_meta = if file_fmt == "json" {
        // Full inspect result with an uncapped surface, stamped for honesty.
        let full_surface = SurfaceOptions {
            enabled: true,
            max_elements: Some(0), // unlimited — an export is complete
            offset: 0,
        };
        let full = build_inspect_result(
            &parsed,
            path,
            styles,
            media,
            annots,
            ids,
            coords,
            bboxes,
            &full_surface,
        );
        let full = crate::budget_enforcer::stamp_envelope(full);
        let text = serde_json::to_string_pretty(&full)?;
        write_export_file(export_path, &text)?;

        // Export metadata from the surface pagination block when present;
        // otherwise fall back to the summary element count (no surface).
        let (elements_total, elements_emitted, truncated) =
            match surface_pagination(&full, parsed.format.as_deref()) {
                Some(p) => (
                    p.get("elements_total")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize,
                    p.get("elements_emitted")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize,
                    p.get("truncated")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                ),
                None => {
                    let total = full
                        .get("total_elements")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as usize;
                    (total, total, false)
                }
            };
        json!({
            "format": "json",
            "path": export_path,
            "surface": parsed.word_document.is_some()
                || parsed.spreadsheet.is_some()
                || parsed.presentation.is_some(),
            "elements_total": elements_total,
            "elements_emitted": elements_emitted,
            "truncated": truncated,
        })
    } else {
        // CSV / TSV: tabular grid for spreadsheets, long-form rows for Word.
        let is_spreadsheet = parsed
            .ir
            .root
            .children
            .iter()
            .any(|c| c.tag == "spreadsheet");
        let csv = if is_spreadsheet {
            // All sheets, uncapped (an export is complete).
            export_tabular_capped(&parsed.ir, file_fmt, None)?
        } else if let Some(doc) = parsed.word_document.as_ref() {
            build_word_long_csv(doc, file_fmt == "tsv")
        } else {
            // Honest refusal (INV-2): no tabular grid and no Word content
            // source for this format (e.g. pptx/pdf). Never a silent no-op.
            anyhow::bail!(
                "CLI-E-001: {} export is not supported for this document format (no tabular grid or Word content surface); use --export <path>.json instead",
                file_fmt
            );
        };
        write_export_file(export_path, &csv)?;
        let (rows_total, rows_emitted, truncated) = parse_budget_trailer(&csv);
        json!({
            "format": file_fmt,
            "path": export_path,
            "rows_total": rows_total,
            "rows_emitted": rows_emitted,
            "truncated": truncated,
        })
    };

    // stdout response: summary (no surface) + export metadata. The full
    // content went to the file; stdout stays within the C14 context budget.
    let result = build_inspect_result(
        &parsed,
        path,
        styles,
        media,
        annots,
        ids,
        coords,
        bboxes,
        &SurfaceOptions::default(), // surface disabled on stdout
    );
    let result = crate::budget_enforcer::enforce_inspect_budget(result).unwrap_or_else(|f| f);
    let mut result = crate::budget_enforcer::stamp_envelope(result);
    result["export"] = export_meta;
    Ok(result)
}

/// Write `content` to `export_path`, refusing honestly with `CLI-E-002` on
/// any I/O failure (INV-2 — never a silent no-op).
fn write_export_file(export_path: &str, content: &str) -> Result<(), anyhow::Error> {
    std::fs::write(export_path, content).map_err(|e| {
        anyhow::anyhow!(
            "CLI-E-002: failed to write export file '{}': {}",
            export_path,
            e
        )
    })
}

/// Read the `surface.<fmt>.pagination` block out of a built result, if present.
fn surface_pagination(
    result: &serde_json::Value,
    format: Option<&str>,
) -> Option<serde_json::Value> {
    let fmt = format?;
    result
        .get("surface")
        .and_then(|s| s.get(fmt))
        .and_then(|s| s.get("pagination"))
        .cloned()
}

/// Parse the trailing `# budget: rows_total=N rows_emitted=M truncated=B`
/// comment line emitted by the tabular/long-form CSV exporters.
fn parse_budget_trailer(csv: &str) -> (usize, usize, bool) {
    let line = csv
        .lines()
        .rev()
        .find(|l| l.starts_with("# budget:"))
        .unwrap_or("");
    let mut rows_total = 0usize;
    let mut rows_emitted = 0usize;
    let mut truncated = false;
    for token in line.trim_start_matches("# budget:").split_whitespace() {
        if let Some(v) = token.strip_prefix("rows_total=") {
            rows_total = v.parse().unwrap_or(0);
        } else if let Some(v) = token.strip_prefix("rows_emitted=") {
            rows_emitted = v.parse().unwrap_or(0);
        } else if let Some(v) = token.strip_prefix("truncated=") {
            truncated = v == "true";
        }
    }
    (rows_total, rows_emitted, truncated)
}

/// Build the long-form content CSV/TSV for a Word-family document (B1 export).
///
/// One row per content element, in document order:
/// `section,section_kind,element,element_index,row,col,style,text` where
/// `element` ∈ `paragraph` | `table_cell` | `header_paragraph` |
/// `footer_paragraph`. `element_index` is the global block index (paragraphs +
/// tables, matching the JSON surface pagination) for body elements, and the
/// header/footer ordinal within the section for header/footer paragraphs.
/// Uncapped (an export is complete); a leading `#` provenance comment, a real
/// column header row, and a trailing `# budget:` line keep naive readers and
/// comment-skipping parsers (pandas `comment='#'`) both happy.
fn build_word_long_csv(doc: &Document, is_tsv: bool) -> String {
    let delimiter = if is_tsv { '\t' } else { ',' };
    let mut out = String::new();
    out.push_str("# stichos inspect export — long-form Word content (B1)\n");
    out.push_str(
        &[
            "section",
            "section_kind",
            "element",
            "element_index",
            "row",
            "col",
            "style",
            "text",
        ]
        .join(&delimiter.to_string()),
    );
    out.push('\n');

    let mut rows_total = 0usize;
    let mut global_index = 0usize;

    for section in &doc.sections {
        let sec_id = section.id.as_str();
        let sec_kind = section_kind_name(&section.kind);

        for item in &section.items {
            match item {
                SectionItem::Paragraph(p) => {
                    let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                    out.push_str(
                        &[
                            csv_quote(sec_id, delimiter),
                            csv_quote(sec_kind, delimiter),
                            csv_quote("paragraph", delimiter),
                            csv_quote(&global_index.to_string(), delimiter),
                            csv_quote("", delimiter),
                            csv_quote("", delimiter),
                            csv_quote(p.style_name.as_deref().unwrap_or(""), delimiter),
                            csv_quote(&text, delimiter),
                        ]
                        .join(&delimiter.to_string()),
                    );
                    out.push('\n');
                    rows_total += 1;
                    global_index += 1;
                }
                SectionItem::Table(t) => {
                    let table_index = global_index;
                    global_index += 1;
                    for (ri, row) in t.rows.iter().enumerate() {
                        for (ci, cell) in row.cells.iter().enumerate() {
                            let text = surface_cell_text(cell);
                            out.push_str(
                                &[
                                    csv_quote(sec_id, delimiter),
                                    csv_quote(sec_kind, delimiter),
                                    csv_quote("table_cell", delimiter),
                                    csv_quote(&table_index.to_string(), delimiter),
                                    csv_quote(&ri.to_string(), delimiter),
                                    csv_quote(&ci.to_string(), delimiter),
                                    csv_quote("", delimiter),
                                    csv_quote(&text, delimiter),
                                ]
                                .join(&delimiter.to_string()),
                            );
                            out.push('\n');
                            rows_total += 1;
                        }
                    }
                }
                SectionItem::Drawing(_) | SectionItem::List(_) => {
                    // Not tabular content rows; still consume a block index so
                    // element_index stays aligned with the JSON surface.
                    global_index += 1;
                }
            }
        }

        // Headers / footers: their paragraphs as header_paragraph /
        // footer_paragraph rows (element_index = header/footer ordinal).
        for (hi, hf) in section.headers.iter().enumerate() {
            emit_hf_paragraphs(
                &mut out,
                sec_id,
                "header",
                hi,
                &hf.content,
                delimiter,
                &mut rows_total,
            );
        }
        for (fi, f) in section.footers.iter().enumerate() {
            emit_hf_paragraphs(
                &mut out,
                sec_id,
                "footer",
                fi,
                &f.content,
                delimiter,
                &mut rows_total,
            );
        }
    }

    out.push_str(&format!(
        "# budget: rows_total={} rows_emitted={} truncated=false\n",
        rows_total, rows_total
    ));
    out
}

/// Emit the paragraph rows of a header/footer into the long-form CSV.
fn emit_hf_paragraphs(
    out: &mut String,
    sec_id: &str,
    hf_kind: &str,
    hf_index: usize,
    content: &[SectionItem],
    delimiter: char,
    rows_total: &mut usize,
) {
    let element = if hf_kind == "header" {
        "header_paragraph"
    } else {
        "footer_paragraph"
    };
    for item in content {
        if let SectionItem::Paragraph(p) = item {
            let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            out.push_str(
                &[
                    csv_quote(sec_id, delimiter),
                    csv_quote(hf_kind, delimiter),
                    csv_quote(element, delimiter),
                    csv_quote(&hf_index.to_string(), delimiter),
                    csv_quote("", delimiter),
                    csv_quote("", delimiter),
                    csv_quote(p.style_name.as_deref().unwrap_or(""), delimiter),
                    csv_quote(&text, delimiter),
                ]
                .join(&delimiter.to_string()),
            );
            out.push('\n');
            *rows_total += 1;
        }
    }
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

    /// B3 (workplan 2026-12-30): the docx surface carries `footnotes[]` —
    /// id + numeric note id + type + flat text, complete and unpaginated
    /// (the F1 comments-block precedent); footnote-free documents emit
    /// nothing (the key is absent, not an empty array).
    #[test]
    fn test_word_surface_footnotes_block() {
        let mk = |note_id: &str, note_type: Option<&str>, text: &str| gp_core::ir::Footnote {
            id: ElementId::derive("footnote", &["footnote", note_id], &note_id),
            content: vec![SectionItem::Paragraph(Paragraph {
                id: ElementId::derive("paragraph", &["p:fn"], &text),
                runs: vec![Run {
                    color: None,
                    drawings: vec![],
                    id: ElementId::derive("run", &["run:0"], &text),
                    text: text.to_string(),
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
            reference_id: Some(note_id.to_string()),
            note_type: note_type.map(|t| t.to_string()),
        };
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"body"),
                kind: SectionKind::Body,
                items: vec![],
                footnotes: vec![
                    mk("-1", Some("separator"), ""),
                    mk("2", None, " Footnote text about alpha."),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let opts = SurfaceOptions {
            enabled: true,
            max_elements: Some(0),
            offset: 0,
        };
        let surface = build_word_surface(&doc, &opts);
        let entries = surface["footnotes"].as_array().expect("footnotes block");
        assert_eq!(entries.len(), 2, "both entries surface");
        assert_eq!(entries[0]["note_id"], "-1");
        assert_eq!(entries[0]["type"], "separator");
        assert_eq!(entries[0]["text"], "");
        assert!(entries[0]["id"].is_string(), "element id surfaces");
        assert_eq!(entries[1]["note_id"], "2");
        assert_eq!(entries[1]["type"], "footnote", "absent w:type defaults");
        assert!(
            entries[1]["text"].as_str().unwrap().contains("alpha"),
            "body text surfaces: {:?}",
            entries[1]["text"]
        );
        // Footnote-free documents: the key is ABSENT (summary path unchanged).
        let empty = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"body"),
                kind: SectionKind::Body,
                items: vec![],
                ..Default::default()
            }],
            ..Default::default()
        };
        let surface = build_word_surface(&empty, &opts);
        assert!(
            surface.get("footnotes").is_none(),
            "footnote-free documents must not emit a footnotes block"
        );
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
                            color: None,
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
                        color: None,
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

    /// test_collect_ids_cell_contents — the ids surface covers cell contents
    /// (the B6 discoverability contract): a cell's paragraphs AND the nested
    /// table inside it appear as tagged-tree descendants of the cell, so the
    /// whole-tree `table:N` ordinal and the reader's `id-…` both resolve the
    /// nested table through `inspect --ids` exactly as the writer's IrIndex
    /// (`walk_ir_items` recurses `cell.contents`) and the docx reader
    /// (`parse_table` parses `w:tbl` inside `w:tc`) enumerate them.
    #[test]
    fn test_collect_ids_cell_contents() {
        let cell_para = Paragraph {
            id: ElementId::derive("paragraph", &["cell-para"], &"nested"),
            runs: vec![Run {
                color: None,
                drawings: vec![],
                id: ElementId::derive("run", &["cell-run"], &"nested"),
                text: "in-cell".into(),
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
        };
        let nested = Table {
            id: ElementId::derive("table", &["nested"], &"nested"),
            rows: vec![Row {
                cells: vec![Cell {
                    id: ElementId::derive("cell", &["nested-cell"], &"nested"),
                    contents: vec![],
                    colspan: None,
                    rowspan: None,
                }],
            }],
        };
        let cell = Cell {
            id: ElementId::derive("cell", &["outer-cell"], &"nested"),
            contents: vec![
                SectionItem::Paragraph(cell_para),
                SectionItem::Table(nested),
            ],
            colspan: None,
            rowspan: None,
        };
        let doc = Document {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sections: vec![Section {
                id: ElementId::derive("section", &["section:0"], &"body"),
                kind: SectionKind::Body,
                items: vec![SectionItem::Table(Table {
                    id: ElementId::derive("table", &["outer"], &"nested"),
                    rows: vec![Row { cells: vec![cell] }],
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
        let paths: Vec<String> = ids
            .iter()
            .filter_map(|e| e["path"].as_str().map(|p| p.to_string()))
            .collect();
        // The in-cell paragraph and the nested table (plus the nested cell)
        // are descendants of the outer cell in the pre-order walk.
        for expected in [
            "/document/section:body/table/cell/paragraph",
            "/document/section:body/table/cell/paragraph/run",
            "/document/section:body/table/cell/table",
            "/document/section:body/table/cell/table/cell",
        ] {
            assert!(
                paths.contains(&expected.to_string()),
                "missing {expected} in {paths:?}"
            );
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
                        color: None,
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
                        color: None,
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
        let parsed = ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: None,
            presentation: None,
            format: None,
        };
        let result = build_inspect_result(
            &parsed,
            "/test/path.docx",
            false,
            false,
            false,
            false,
            false,
            false,
            &SurfaceOptions::default(),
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
                        color: None,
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
        let parsed = ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: None,
            presentation: None,
            format: None,
        };
        let result = build_inspect_result(
            &parsed,
            "/test/path.docx",
            false,
            false,
            false,
            false,
            false,
            false,
            &SurfaceOptions::default(),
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
            style: None,
            data_type: None,
            typed_value: None,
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
            properties: None,
            ..Default::default()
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
            style: None,
            data_type: None,
            typed_value: None,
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
            properties: None,
            ..Default::default()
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
        let parsed = ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: None,
            presentation: None,
            format: None,
        };
        let result = build_inspect_result(
            &parsed,
            "/test/synth.pdf",
            false,
            false,
            false,
            false,
            true,
            false,
            &SurfaceOptions::default(),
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
        let parsed = ParsedDocument {
            ir,
            word_document: None,
            spreadsheet: None,
            presentation: None,
            format: None,
        };
        let result = build_inspect_result(
            &parsed,
            "/test/synth-big.pdf",
            false,
            false,
            false,
            false,
            false,
            false,
            &SurfaceOptions::default(),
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
