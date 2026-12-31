// SPDX-License-Identifier: MIT OR Apache-2.0
//! XLSX patch writer — applies IR patch operations to OOXML spreadsheets.
//!
//! Routes patch ops to span mutations on worksheet XML, handles SetCellValue,
//! SetCellRich (A5: content-replacing rich `<is>` write), formula detection,
//! stale cached value tracking, row append, number formats,
//! and XLSX structural operations (freeze pane, auto-filter, conditional formatting,
//! sheet protection, page setup, cell hyperlinks, defined names, data validation, tables,
//! cell styles, row/col dimensions).

#![allow(clippy::all)]
#![allow(unused_variables)]
#![allow(unreachable_patterns)]
#![allow(dead_code)]
#![allow(non_snake_case)]

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::ElementId;
use gp_core::patch::PatchOp;
use std::collections::{BTreeMap, BTreeSet};

use super::opc::OpcPackage;
use super::span_mut::{apply_span_mutations, set_attr, MutationKind, SpanMutation};
use super::writer::{PartMutation, SurgicalWriter};
use super::xlsx_refshift::{
    col_index_to_letters, col_letters_to_index, format_a1_range, parse_a1_cell, parse_a1_range,
    shift_formula_refs, shift_range_token, Shift, ShiftAxis, ShiftOutcome,
};
use super::xml::{
    escape_xml_attr, escape_xml_text, parse_xml, ByteSpan, Namespace, TagName, XmlDocument, XmlNode,
};

// ---------------------------------------------------------------------------
// Namespaces / constants
// ---------------------------------------------------------------------------

const XML_PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const SS_NS: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RELS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
const TABLE_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml";
const REL_TYPE_HYPERLINK: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";
const REL_TYPE_TABLE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/table";
const REL_TYPE_WORKSHEET: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
const REL_TYPE_COMMENTS: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments";
const WORKSHEET_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml";
const COMMENTS_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml";
/// A2 (audit V1): the shared string table part — `t="s"` cells index into it.
const SST_PART_URI: &str = "xl/sharedStrings.xml";
const SST_CONTENT_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml";

/// cf_type values [`create_conditional_format`] knows how to build.
const KNOWN_CF_TYPES: &[&str] = &[
    "cellIs",
    "formula",
    "expression",
    "top10",
    "containsText",
    "dataBar",
    "iconSet",
];

/// CT_Worksheet child element sequence (ECMA-376 Part 1 §18.3.1.99).
/// Elements are inserted at the position dictated by this order (W1).
const WORKSHEET_CHILD_ORDER: &[&str] = &[
    "sheetPr",
    "dimension",
    "sheetViews",
    "sheetFormatPr",
    "cols",
    "sheetData",
    "sheetCalcPr",
    "sheetProtection",
    "protectedRanges",
    "scenarios",
    "autoFilter",
    "sortState",
    "dataConsolidate",
    "customSheetViews",
    "mergeCells",
    "phoneticPr",
    "conditionalFormatting",
    "dataValidations",
    "hyperlinks",
    "printOptions",
    "pageMargins",
    "pageSetup",
    "headerFooter",
    "rowBreaks",
    "colBreaks",
    "customProperties",
    "cellWatches",
    "ignoredErrors",
    "smartTags",
    "drawing",
    "legacyDrawing",
    "legacyDrawingHF",
    "picture",
    "oleObjects",
    "controls",
    "webPublishItems",
    "tableParts",
    "extLst",
];

/// CT_Workbook child sequence (for definedNames placement).
const WORKBOOK_CHILD_ORDER: &[&str] = &[
    "fileVersion",
    "fileSharing",
    "workbookPr",
    "workbookProtection",
    "bookViews",
    "sheets",
    "functionGroups",
    "externalReferences",
    "definedNames",
    "calcPr",
    "oleSize",
    "customWorkbookViews",
    "pivotCaches",
    "smartTagPr",
    "smartTagTypes",
    "webPublishing",
    "fileRecoveryPr",
    "webPublishObjects",
    "extLst",
];

/// CT_StyleSheet child sequence (styles.xml).
const STYLESHEET_CHILD_ORDER: &[&str] = &[
    "numFmts",
    "fonts",
    "fills",
    "borders",
    "cellStyleXfs",
    "cellXfs",
    "cellStyles",
    "dxfs",
    "tableStyles",
    "colors",
    "extLst",
];

/// CT_Font child sequence (ECMA-376 Part 1 §18.8.26).  A10: used to place a
/// synthesized `<b>`/`<i>`/`<color>` at its schema position when a cloned
/// font does not already carry one.
const CT_FONT_CHILD_ORDER: &[&str] = &[
    "b",
    "i",
    "strike",
    "condense",
    "extend",
    "outline",
    "shadow",
    "u",
    "vertAlign",
    "sz",
    "color",
    "name",
    "family",
    "charset",
    "scheme",
];

/// First Text-node span inside a subtree (used for inlineStr `<is><t>`).
fn find_first_text_span_in(nodes: &[XmlNode]) -> Option<ByteSpan> {
    for n in nodes {
        match n {
            XmlNode::Text { span, text } => {
                if !text.is_empty() {
                    return Some(span.clone());
                }
            }
            XmlNode::Element { children, .. } => {
                if let Some(sp) = find_first_text_span_in(children) {
                    return Some(sp);
                }
            }
            _ => {}
        }
    }
    None
}

fn rank_in(order: &[&str], local: &str) -> usize {
    order
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX / 2)
}

// ===========================================================================
// A11 (OD3-B): inspect-id → native-ref mirrored index
// ===========================================================================

/// A11 (OD3-B): does this address string look like an inspect-emitted
/// element id (`id-` + hex)?  Native A1 cell refs (`"A1"`) never look like
/// this, so the shape alone separates the two addressing schemes safely
/// (OD3-B: ambiguity risk negligible).
fn looks_like_element_id(s: &str) -> bool {
    s.starts_with("id-")
}

/// Parse the coordinate part of a `cell:{row},{col}` tag (both 0-based).
fn parse_cell_tag_coords(coords: &str) -> Option<(usize, usize)> {
    let (row, col) = coords.split_once(',')?;
    Some((row.parse().ok()?, col.parse().ok()?))
}

/// A11 (OD3-B): the mirrored reader-id index — inspect-emitted cell
/// `ElementId` strings → (sheet name, native A1 ref).
///
/// The keys are EXACTLY the ids `inspect` emits for xlsx cells, because
/// they are produced by the very same computation: the workbook is parsed
/// with the regular reader (`xlsx::read_xlsx`), the IR converted with
/// `gp_core::ir_convert::ir_document_from_spreadsheet`, and the cell-node
/// ids read off the tagged tree (sheet name from the ancestor `sheet:{name}`
/// node; native ref computed from the cell tag's `cell:{row},{col}`
/// coordinates — the inverse of the reader's `cell_ref_to_coords`).  This
/// follows the W6 ODF precedent (`patch_executor.rs` `build_index` /
/// `alias_ir_tagged_ids`) but with the XLSX-correct id computation:
/// ir_convert's `ElementId::derive("sheet_cell", …, &cell_struct)` over the
/// SERIALIZED SheetCell — NOT the ODF empty-hash pattern, and NOT the
/// reader's own `SheetCell.id` field (which hashes a different string and
/// would never match what inspect emits).
#[derive(Default)]
struct CellIdIndex {
    map: BTreeMap<String, (String, String)>,
}

impl CellIdIndex {
    /// Build the index by mirroring the reader + ir_convert path.  Any
    /// failure (unparseable package, IR mismatch) yields an EMPTY index —
    /// id-shaped addresses then refuse honestly (OOX-E-081), never
    /// silently mis-resolve.
    fn build(package: &OpcPackage) -> Self {
        let mut index = CellIdIndex::default();
        let Ok(result) = super::xlsx::read_xlsx(package) else {
            return index;
        };
        let Ok(ss) = serde_json::from_slice::<gp_core::ir::Spreadsheet>(&result.ir) else {
            return index;
        };
        let doc = gp_core::ir_convert::ir_document_from_spreadsheet(&ss);
        let mut sheet: Option<String> = None;
        index_walk(&doc.root, &mut sheet, &mut index.map);
        index
    }

    /// Build the index ONLY when the batch carries an id-shaped cell
    /// address (perf: ref-only batches pay no workbook re-parse).  One
    /// index per batch — never per op, so batches with many cell ops parse
    /// the workbook exactly once.
    fn maybe_for_ops(package: &OpcPackage, ops: &[PatchOp]) -> Self {
        let needed = ops.iter().any(|op| match op {
            PatchOp::SetCellValue { cell, .. } | PatchOp::SetCellRich { cell, .. } => {
                looks_like_element_id(cell.as_str())
            }
            PatchOp::SetCellStyle { cell_ref, .. }
            | PatchOp::SetCellComment { cell_ref, .. }
            | PatchOp::WriteFormula { cell_ref, .. }
            | PatchOp::SetCellHyperlink { cell_ref, .. }
            | PatchOp::SetDataValidation { cell_ref, .. } => looks_like_element_id(cell_ref),
            PatchOp::MergeCells { range, .. }
            | PatchOp::UnmergeCells { range, .. }
            | PatchOp::SortRange { range, .. } => looks_like_element_id(range),
            _ => false,
        });
        if needed {
            CellIdIndex::build(package)
        } else {
            CellIdIndex::default()
        }
    }

    /// Look up an id-shaped address; `None` = unknown id (caller refuses
    /// with OOX-E-081 — A1 doctrine).
    fn lookup(&self, id: &str) -> Option<(&str, &str)> {
        self.map
            .get(id)
            .map(|(sheet, native)| (sheet.as_str(), native.as_str()))
    }
}

/// Walk the tagged tree recording every cell node's id → (sheet, native
/// ref).  The sheet name comes from the nearest ancestor `sheet:{name}`
/// node; the native ref is `col_index_to_letters(col + 1)` + `row + 1`
/// (the cell tag's coordinates are 0-based, Excel refs are 1-based).
fn index_walk(
    node: &gp_core::ir::TaggedNode,
    sheet: &mut Option<String>,
    out: &mut BTreeMap<String, (String, String)>,
) {
    if let Some(name) = node.tag.strip_prefix("sheet:") {
        *sheet = Some(name.to_string());
    } else if let Some(coords) = node.tag.strip_prefix("cell:") {
        if let (Some(name), Some((row, col))) = (sheet.as_deref(), parse_cell_tag_coords(coords)) {
            let native = format!("{}{}", col_index_to_letters((col as u32) + 1), row + 1);
            out.entry(node.id.as_str().to_string())
                .or_insert_with(|| (name.to_string(), native));
        }
    }
    for child in &node.children {
        index_walk(child, sheet, out);
    }
}

/// A11 (OD3-B) resolution order — NATIVE REF FIRST, then id index.
///
/// A native A1 ref (anything not id-shaped) passes through UNCHANGED — the
/// route's existing `r`-attribute match is the resolver and its behaviour
/// is untouched.  An id-shaped address (`id-…`) resolves through the
/// mirrored index to the native ref of the cell inspect pointed at; a
/// genuinely unknown id refuses with OOX-E-081 (A1 doctrine — never a
/// silent no-op).
fn resolve_cell_address(index: &CellIdIndex, addr: &str) -> Result<String, Diagnostic> {
    if !looks_like_element_id(addr) {
        return Ok(addr.to_string());
    }
    match index.lookup(addr) {
        Some((_sheet, native)) => Ok(native.to_string()),
        None => Err(element_not_found_diag(&ElementId::from_str(addr))),
    }
}

/// A11 (OD3-B): look up an id-shaped address in the mirror index.
/// `None` = not id-shaped OR unknown id (caller refuses with OOX-E-081).
fn id_lookup<'a>(cell_ids: &'a CellIdIndex, addr: &str) -> Option<(&'a str, &'a str)> {
    if looks_like_element_id(addr) {
        cell_ids.lookup(addr)
    } else {
        None
    }
}

/// A11 (OD3-B): resolve a sheet name (from a resolved id) to a worksheet
/// part URI — exact match, then case-insensitive.  No single-sheet
/// fallback: an id names the sheet its cell lives on.
fn sheet_uri_for_name(sheet: &str, sheet_targets: &[(String, String)]) -> Option<String> {
    sheet_targets
        .iter()
        .find(|(n, _)| n == sheet)
        .or_else(|| {
            sheet_targets
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(sheet))
        })
        .map(|(_, u)| u.clone())
}

// ===========================================================================
// Types
// ===========================================================================

/// An XLSX-specific patch writer.
pub struct XlsxPatchWriter<'a> {
    /// The OPC package to patch.
    pub package: &'a OpcPackage,
    /// The patch operations to apply.
    pub ops: Vec<PatchOp>,
}

/// Result of XLSX patch application.
pub struct XlsxPatchResult {
    /// The patched OPC bytes.
    pub output: Vec<u8>,
    /// Which parts were modified.
    pub modified_parts: Vec<String>,
    /// Elements that were changed (by ID).
    pub changed_element_ids: Vec<String>,
    /// Cells with stale cached values (cells that feed formulas).
    pub stale_cached_values: Vec<String>,
    /// Diagnostics from the patch process.
    pub diagnostics: Vec<Diagnostic>,
}

/// A relationship to add to a part's `.rels` file.
#[derive(Debug, Clone)]
struct RelsEntry {
    id: String,
    rel_type: String,
    target: String,
    mode: Option<String>,
}

/// Package-level side effects collected by the structural pass.
#[derive(Default)]
struct StructuralCtx {
    /// source part uri → relationship additions (append, never replace).
    rels_add: BTreeMap<String, Vec<RelsEntry>>,
    /// source part uri → relationship ids to drop.
    rels_remove: BTreeMap<String, Vec<String>>,
    /// new part uri → (content type, data).
    new_parts: BTreeMap<String, (String, Vec<u8>)>,
    /// parts to drop from the output package.
    remove_parts: BTreeSet<String>,
    /// [Content_Types].xml overrides to add: (PartName, ContentType).
    ct_add: Vec<(String, String)>,
    /// [Content_Types].xml overrides to remove: PartName.
    ct_remove: Vec<String>,
    /// worksheet part uri → comments part uri created/patched by this batch
    /// (SetCellComment reuses it across ops so one sheet never gets two
    /// comments parts).
    sheet_comments: BTreeMap<String, String>,
    /// A2 (audit V1): the shared-strings doc when this batch touches a
    /// `t="s"` cell — parsed once and appended across ops so the repointed
    /// `<v>` indices stay unique within the batch; emitted by write() step
    /// 4b into `new_parts`.
    sst: Option<XmlDocument>,
    /// op-level info/warning diagnostics collected during the pass.
    info: Vec<Diagnostic>,
}

/// A3 (audit V1 follow-up): the per-cell decision `set_cell_value` makes for a
/// target cell, derived from the cell's current type (`t`), whether it carries
/// a formula (`<f>`), and whether the incoming value is valid for that type.
/// `route_set_cell_value` acts on `ReplaceText`/`RefuseFormula` and defers the
/// two structural outcomes; the structural pass owns the deferred kinds.  The
/// invariant (D1 loadability): a decision never produces XML the writer knows
/// is unloadable — a value is only ever `ReplaceText`d into a cell whose type
/// accepts it, otherwise the cell is converted to a string type or refused.
#[derive(Debug, Clone)]
enum CellValueDecision {
    /// The value is valid for the cell's current type — replace the `<v>` (or
    /// `<is><t>`) text span in place (the span-mutation pass).
    ReplaceText(ByteSpan),
    /// `t="s"` — append an `<si>` to the shared-strings table and repoint the
    /// `<v>` index (A2; the structural pass).
    SharedString,
    /// The value is NOT valid for the cell's current type (e.g. a string onto
    /// a numeric/boolean/error cell), or the cell is a RICH inlineStr (`<is>`
    /// carrying `<r>` runs — G1/X1: a first-run splice would leave the stale
    /// formatting runs in place) — convert the cell to `t="inlineStr"`
    /// with `<is><t>…</t></is>` (the structural pass, A3).  inlineStr is
    /// chosen over SST-append because it needs no sharedStrings part, so the
    /// conversion works on every workbook (openpyxl-authored files — the bulk
    /// of the corpus — carry no SST at all).
    ConvertToInlineStr,
    /// The cell carries a formula (`<f>`) — refusing is the honest outcome:
    /// replacing the cached `<v>` would silently contradict the formula (and a
    /// string value would corrupt a numeric cache).
    RefuseFormula,
}

/// A5 (audit V5): the per-cell decision `set_cell_rich` makes for a target
/// cell, derived from whether it carries a formula (`<f>`) and whether it
/// carries any content (`<v>`/`<is>`).  Unlike `set_cell_value` there is no
/// in-place span splice: a rich write always rewrites the cell as a single
/// `t="inlineStr"` `<is>` holding `<r>` runs, so every accepted outcome is
/// deferred to the structural pass (`op_set_cell_rich_deferred`).  The
/// invariant (D1 loadability): the cell ends up with EXACTLY ONE `<is>` — the
/// pre-A5 route APPENDED a second `<is>` next to the old content
/// (schema-invalid; openpyxl read the OLD value — audit V5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellRichDecision {
    /// The cell carries content — rewrite it as `t="inlineStr"` with one rich
    /// `<is>`.  `inlineStr` cells keep their type; every other content type
    /// (numeric / boolean / error / str / shared-string / unknown `t`)
    /// converts.  A `t="s"` cell converts rather than appending a rich `<si>`
    /// to the SST because (a) the conversion needs no sharedStrings part (it
    /// works even when the SST is missing or broken — the A2 refusal class)
    /// and (b) the reader only surfaces inline-string runs; SST runs are
    /// flattened on read (audit R11), so an SST write would silently lose the
    /// formatting on read-back.
    WriteInlineRich,
    /// The cell carries a formula (`<f>`) — refusing is the honest outcome,
    /// mirroring `CellValueDecision::RefuseFormula`: rich content would
    /// silently contradict the formula or corrupt its cached result.
    RefuseFormula,
}

impl<'a> XlsxPatchWriter<'a> {
    /// Create a new XLSX patch writer.
    pub fn new(package: &'a OpcPackage, ops: Vec<PatchOp>) -> Self {
        Self { package, ops }
    }

    /// Apply all patch operations, return patched OPC bytes.
    pub fn write(&self) -> Result<XlsxPatchResult, Vec<Diagnostic>> {
        let mut diags = Vec::new();

        // 1. Parse all worksheet parts.
        let mut parts = match self.parse_worksheet_parts() {
            Ok(p) => p,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        // 1b. Workbook-level parts (workbook.xml, styles.xml) for structural
        // ops — SetDefinedName / SetCellStyle route through these (W3).
        let mut wb_parts = self.parse_workbook_parts();

        // 1c. W2: resolve sheet name → worksheet part URI through
        // workbook.xml `<sheet name r:id>` + OPC relationships.
        let sheet_targets = self.build_sheet_targets();

        // 1d. A11 (OD3-B): the inspect-id mirror index — built lazily, ONLY
        // when the batch carries an id-shaped cell address (ref-only
        // batches pay no workbook re-parse).  One index per batch.
        let cell_ids = CellIdIndex::maybe_for_ops(&self.package, &self.ops);

        // 2. Route patch ops to span mutations (cell text / rich text / delete).
        let mutations_by_part = match self.route_ops(&parts, &cell_ids) {
            Ok(m) => m,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        // 3. Apply span mutations to each part.
        let mut modified_parts = Vec::new();
        let mut changed_element_ids = Vec::new();
        let stale_cached_values = self.detect_stale_cached_values(&parts);

        for (part_uri, mutations) in &mutations_by_part {
            if let Some(doc) = parts.get_mut(part_uri) {
                match apply_span_mutations(doc, mutations.clone()) {
                    Ok(result) => {
                        modified_parts.push(part_uri.clone());
                        changed_element_ids.extend(
                            result
                                .changed_spans
                                .iter()
                                .map(|s| format!("span@{}", s.offset)),
                        );
                        *doc = result.document;
                    }
                    Err(e) => {
                        diags.push(e);
                    }
                }
            }
        }

        // 4. Structural ops — schema-correct DOM edits on the worksheet,
        // workbook and styles parts, plus package-level rels/parts/CT effects.
        let mut ctx = StructuralCtx::default();
        for op in &self.ops {
            match self.apply_structural_op(
                op,
                &mut parts,
                &mut wb_parts,
                &sheet_targets,
                &cell_ids,
                &mut ctx,
            ) {
                Ok(Some(id)) => changed_element_ids.push(id),
                Ok(None) => {}
                Err(d) => diags.push(d),
            }
        }
        diags.extend(ctx.info.drain(..));

        // 4b. A2 (audit V1): emit the batch-accumulated shared-strings doc
        // when any op touched a `t="s"` cell (op_set_cell_value_shared
        // appends across ops so the `<v>` indices stay unique).  Step 5c
        // then replaces the part (it always exists here — a `t="s"` cell
        // without an SST part was refused with OOX-E-083).
        if let Some(sst) = ctx.sst.as_mut() {
            sst.mark_dirty();
            let data = sst.to_bytes();
            ctx.new_parts.insert(
                SST_PART_URI.to_string(),
                (SST_CONTENT_TYPE.to_string(), data),
            );
        }

        if diags.iter().any(|d| d.severity == Severity::Error) {
            return Err(diags);
        }

        // 5. Build the PartMutation map. Only re-serialize parts that are dirty;
        // untouched parts pass through byte-identical (zero-patch guarantee).
        let mut mutations: BTreeMap<String, PartMutation> = BTreeMap::new();
        for (uri, doc) in parts.iter_mut() {
            // The span-mutation path (SetCellValue) replaces the doc with a
            // freshly parsed clean tree whose source already holds the spliced
            // bytes; emit those parts even though the dirty flag is off
            // (R26.5-3 sweep found the dirty-only gate dropped them).  A5:
            // SetCellRich no longer routes through the span pass — its write
            // is a structural-pass DOM edit that marks the doc dirty.
            if doc.is_dirty() || modified_parts.contains(uri) {
                let data = doc.to_bytes();
                mutations.insert(
                    uri.clone(),
                    PartMutation::Replace {
                        data,
                        content_type: None,
                    },
                );
                if !modified_parts.contains(uri) {
                    modified_parts.push(uri.clone());
                }
            }
        }
        for (uri, doc) in wb_parts.iter_mut() {
            if doc.is_dirty() {
                let data = doc.to_bytes();
                mutations.insert(
                    uri.clone(),
                    PartMutation::Replace {
                        data,
                        content_type: None,
                    },
                );
                if !modified_parts.contains(uri) {
                    modified_parts.push(uri.clone());
                }
            }
        }

        // 5b. Relationships: append (or drop) entries, preserving all originals.
        let rel_sources: BTreeSet<String> = ctx
            .rels_add
            .keys()
            .chain(ctx.rels_remove.keys())
            .cloned()
            .collect();
        for src in rel_sources {
            let rels_uri = rels_path_for(&src);
            let bytes = self.build_rels_content(
                &src,
                ctx.rels_add.get(&src).map(|v| v.as_slice()).unwrap_or(&[]),
                ctx.rels_remove
                    .get(&src)
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]),
            );
            if self.package.parts.iter().any(|p| p.uri == rels_uri) {
                mutations.insert(
                    rels_uri.clone(),
                    PartMutation::Replace {
                        data: bytes,
                        content_type: Some(RELS_CONTENT_TYPE.to_string()),
                    },
                );
            } else {
                mutations.insert(
                    rels_uri.clone(),
                    PartMutation::Add {
                        uri: rels_uri.clone(),
                        content_type: RELS_CONTENT_TYPE.to_string(),
                        data: bytes,
                        rels: None,
                    },
                );
            }
            if !modified_parts.contains(&rels_uri) {
                modified_parts.push(rels_uri);
            }
        }

        // 5c. New parts (tableN.xml, synthesized styles).
        for (uri, (ct, data)) in ctx.new_parts {
            if self.package.parts.iter().any(|p| p.uri == uri) {
                mutations.insert(
                    uri.clone(),
                    PartMutation::Replace {
                        data,
                        content_type: Some(ct),
                    },
                );
            } else {
                mutations.insert(
                    uri.clone(),
                    PartMutation::Add {
                        uri: uri.clone(),
                        content_type: ct,
                        data,
                        rels: None,
                    },
                );
            }
            if !modified_parts.contains(&uri) {
                modified_parts.push(uri);
            }
        }

        // 5d. Removed parts (RemoveTable: tableN.xml and any rels it owns).
        for uri in ctx.remove_parts {
            mutations.insert(uri.clone(), PartMutation::Remove);
            let owned_rels = rels_path_for(&uri);
            if self.package.parts.iter().any(|p| p.uri == owned_rels) {
                mutations.insert(owned_rels.clone(), PartMutation::Remove);
                if !modified_parts.contains(&owned_rels) {
                    modified_parts.push(owned_rels);
                }
            }
            if !modified_parts.contains(&uri) {
                modified_parts.push(uri);
            }
        }

        // 5e. [Content_Types].xml — surgical Override add/remove.
        if !ctx.ct_add.is_empty() || !ctx.ct_remove.is_empty() {
            match self.edit_content_types(&ctx.ct_add, &ctx.ct_remove) {
                Some(bytes) => {
                    mutations.insert(
                        "[Content_Types].xml".to_string(),
                        PartMutation::Replace {
                            data: bytes,
                            content_type: Some("application/xml".to_string()),
                        },
                    );
                    if !modified_parts.contains(&"[Content_Types].xml".to_string()) {
                        modified_parts.push("[Content_Types].xml".to_string());
                    }
                }
                None => diags.push(Diagnostic::new(
                    "OOX-W-024",
                    Severity::Warning,
                    "Could not edit [Content_Types].xml — new parts may lack a content type"
                        .to_string(),
                )),
            }
        }

        // 6. Write via SurgicalWriter.
        let writer = SurgicalWriter::new(&[]);
        let write_result = match writer.write_from_parts(&self.package.parts, mutations) {
            Ok(r) => r,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        Ok(XlsxPatchResult {
            output: write_result.bytes,
            modified_parts,
            changed_element_ids,
            stale_cached_values,
            diagnostics: diags,
        })
    }

    /// Parse all worksheet parts from the OPC package.
    fn parse_worksheet_parts(&self) -> Result<BTreeMap<String, XmlDocument>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut parts = BTreeMap::new();

        for part in &self.package.parts {
            if part.uri.starts_with("xl/worksheets/") && part.uri.ends_with(".xml") {
                match super::xml::parse_xml(&part.data) {
                    Ok(doc) => {
                        parts.insert(part.uri.clone(), doc);
                    }
                    Err(e) => {
                        diags.push(Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("Failed to parse worksheet {}: {}", part.uri, e[0].message),
                        ));
                    }
                }
            }
        }

        if parts.is_empty() {
            diags.push(Diagnostic::new(
                "OOX-W-022",
                Severity::Warning,
                "No worksheet parts found to patch".to_string(),
            ));
        }

        Ok(parts)
    }

    /// Parse workbook-level parts (workbook.xml, styles.xml) for structural ops.
    ///
    /// Returns a BTreeMap keyed by part URI. Only includes parts that exist
    /// and parse successfully — missing parts are silently skipped.
    fn parse_workbook_parts(&self) -> BTreeMap<String, XmlDocument> {
        let mut parts = BTreeMap::new();

        for part in &self.package.parts {
            let uri = &part.uri;
            let is_workbook = uri == "xl/workbook.xml" || uri.ends_with("/workbook.xml");
            let is_styles = uri == "xl/styles.xml" || uri.ends_with("/styles.xml");

            if (is_workbook || is_styles) && part.uri.starts_with("xl/") {
                if let Ok(doc) = super::xml::parse_xml(&part.data) {
                    parts.insert(part.uri.clone(), doc);
                }
            }
        }

        parts
    }

    // -----------------------------------------------------------------------
    // W2: sheet name → part URI resolution (workbook.xml → r:id → rels → URI)
    // -----------------------------------------------------------------------

    /// Build the ordered (sheet name, worksheet part URI) map from
    /// workbook.xml `<sheet name r:id>` entries resolved through the workbook
    /// relationships — the wiring that `parse_workbook_parts` never had
    /// callers for (W2).
    fn build_sheet_targets(&self) -> Vec<(String, String)> {
        let mut targets: Vec<(String, String)> = Vec::new();
        let Some(wb_part) = self.package.parts.iter().find(|p| {
            p.uri == "xl/workbook.xml"
                || (p.uri.ends_with("/workbook.xml") && p.uri.starts_with("xl/"))
        }) else {
            return targets;
        };
        let Ok(doc) = parse_xml(&wb_part.data) else {
            return targets;
        };
        let XmlNode::Element { children, .. } = &doc.root else {
            return targets;
        };
        for child in children {
            let XmlNode::Element {
                name,
                children: inner,
                ..
            } = child
            else {
                continue;
            };
            if name.local_name != "sheets" {
                continue;
            }
            for s in inner {
                let XmlNode::Element { attributes, .. } = s else {
                    continue;
                };
                let Some(sheet_name) = attr_local(attributes, "name") else {
                    continue;
                };
                let rid = attr_local(attributes, "r:id").or_else(|| attr_local(attributes, "id"));
                let uri = rid
                    .and_then(|rid| {
                        self.package
                            .relationships
                            .get("xl/workbook.xml")
                            .into_iter()
                            .flatten()
                            .find(|r| &r.id == rid)
                    })
                    .map(|rel| resolve_part_uri("xl/workbook.xml", &rel.target))
                    .unwrap_or_else(|| {
                        // No resolvable relationship: fall back to the
                        // positional convention so single-sheet fixtures
                        // still target correctly.
                        let sid = attr_local(attributes, "sheetId")
                            .cloned()
                            .unwrap_or_default();
                        if sid.is_empty() {
                            String::new()
                        } else {
                            format!("xl/worksheets/sheet{}.xml", sid)
                        }
                    });
                if !uri.is_empty() {
                    targets.push((sheet_name.clone(), uri));
                }
            }
        }
        targets
    }

    /// Resolve an op's `sheet_name` to a worksheet part URI.
    ///
    /// Exact match → case-insensitive match → single-sheet fallback (Warning
    /// OOX-W-032; with exactly one sheet the target is unambiguous). Unknown
    /// name in a multi-sheet workbook → Error OOX-E-027 and no mutation (W2).
    fn resolve_sheet_target(
        &self,
        sheet_name: &str,
        targets: &[(String, String)],
        diags: &mut Vec<Diagnostic>,
    ) -> Option<String> {
        if let Some((_, uri)) = targets.iter().find(|(n, _)| n == sheet_name) {
            return Some(uri.clone());
        }
        if let Some((_, uri)) = targets
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(sheet_name))
        {
            return Some(uri.clone());
        }
        if targets.len() == 1 {
            let (name, uri) = &targets[0];
            diags.push(Diagnostic::new(
                "OOX-W-032",
                Severity::Warning,
                format!(
                    "Sheet name '{}' not found; applying to the workbook's only sheet '{}'",
                    sheet_name, name
                ),
            ));
            return Some(uri.clone());
        }
        diags.push(Diagnostic::new(
            "OOX-E-027",
            Severity::Error,
            format!(
                "Sheet '{}' not found in workbook — no mutation applied (sheets: {:?})",
                sheet_name,
                targets.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>()
            ),
        ));
        None
    }

    /// First sheet of the workbook (document order); falls back to the first
    /// worksheet part. Cell-scoped ops (style, hyperlink) target the first
    /// sheet because the op carries only a cell reference.
    fn first_sheet_uri(&self, targets: &[(String, String)]) -> Option<String> {
        targets.first().map(|(_, uri)| uri.clone()).or_else(|| {
            self.package
                .parts
                .iter()
                .find(|p| p.uri.starts_with("xl/worksheets/") && p.uri.ends_with(".xml"))
                .map(|p| p.uri.clone())
        })
    }

    /// Route patch ops to span mutations.
    ///
    /// `cell_ids` is the A11 (OD3-B) inspect-id mirror index — cell-scoped
    /// routes resolve their address through it (native ref first, then id).
    fn route_ops(
        &self,
        parts: &BTreeMap<String, XmlDocument>,
        cell_ids: &CellIdIndex,
    ) -> Result<BTreeMap<String, Vec<SpanMutation>>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut mutations_by_part: BTreeMap<String, Vec<SpanMutation>> = BTreeMap::new();

        for op in &self.ops {
            match op {
                PatchOp::SetCellValue { cell, value } => {
                    match self
                        .route_set_cell_value(cell, value, parts, &mut mutations_by_part, cell_ids)
                    {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::SetCellRich { cell, .. } => {
                    match self.route_set_cell_rich_text(cell, parts, &mut mutations_by_part, cell_ids)
                    {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::ReplaceText { elem, old: _, new } => {
                    match self.route_replace_text(elem, new, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::SetRunProps { .. } => {
                    // Not applicable to xlsx.
                }
                PatchOp::Insert { anchor, kind } => {
                    match self.route_insert_row(anchor, kind, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::Delete { elem } => {
                    match self.route_delete(elem, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::TrackInsert { anchor, kind, .. } => {
                    match self.route_track_insert(anchor, kind, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::TrackDelete { elem, .. } => {
                    match self.route_track_delete(elem, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::SetShapeProps { .. }
                | PatchOp::InsertPicture { .. }
                | PatchOp::SetSlideText { .. }
                | PatchOp::SetTableCellText { .. }
                | PatchOp::SetSlideNotes { .. }
                | PatchOp::PptxAddSlide { .. }
                | PatchOp::PptxDeleteSlide { .. }
                | PatchOp::PptxDuplicateSlide { .. }
                | PatchOp::PptxMoveSlide { .. }
                | PatchOp::PptxAddShape { .. }
                | PatchOp::PptxDeleteShape { .. }
                | PatchOp::PptxAddTable { .. }
                | PatchOp::PptxDeleteTable { .. }
                | PatchOp::PptxAddTableRow { .. }
                | PatchOp::PptxAddTableCol { .. }
                | PatchOp::PptxSetTableCellProps { .. }
                | PatchOp::PptxAddRunText { .. }
                | PatchOp::PptxSetPictureCrop { .. }
                // Wave C5 (audit S5): pptx table/paragraph property parity —
                // PPTX-only, silently not applicable here.
                | PatchOp::PptxSetTableProps { .. }
                | PatchOp::PptxSetParagraphProps { .. }
                // Wave C7a (audit 03-python-pptx V11): pptx chart creation —
                // PPTX-only, silently not applicable here.
                | PatchOp::PptxAddChart { .. }
                | PatchOp::SetStyle { .. }
                | PatchOp::AssignStyle { .. }
                | PatchOp::AddHyperlink { .. } => {
                    // PPTX/DOCX-specific ops — not applicable to xlsx.
                }
                // Structural XLSX ops — applied through apply_structural_op as
                // schema-ordered DOM edits, not span mutations (W1).
                PatchOp::SetCellStyle { .. }
                | PatchOp::SetFreezePane { .. }
                | PatchOp::SetRowColDim { .. }
                | PatchOp::SetAutoFilter { .. }
                | PatchOp::SetConditionalFormat { .. }
                | PatchOp::SetSheetProtection { .. }
                | PatchOp::SetPageSetup { .. }
                | PatchOp::SetCellHyperlink { .. }
                | PatchOp::SetDefinedName { .. }
                | PatchOp::SetDataValidation { .. }
                | PatchOp::AddTable { .. }
                | PatchOp::RemoveTable { .. }
                // W4 sheet-level / comment / formula structural ops.
                | PatchOp::AddSheet { .. }
                | PatchOp::DeleteSheet { .. }
                | PatchOp::RenameSheet { .. }
                | PatchOp::ReorderSheet { .. }
                | PatchOp::CopySheet { .. }
                | PatchOp::SetWorkbookProtection { .. }
                | PatchOp::SetCellComment { .. }
                | PatchOp::WriteFormula { .. }
                // W4 part 2: merge / row-col shift / sort structural ops.
                | PatchOp::MergeCells { .. }
                | PatchOp::UnmergeCells { .. }
                | PatchOp::InsertRows { .. }
                | PatchOp::DeleteRows { .. }
                | PatchOp::InsertCols { .. }
                | PatchOp::DeleteCols { .. }
                | PatchOp::SortRange { .. }
                // C2 (audit R34): core-props merge edit — package-level
                // docProps/core.xml DOM surgery (apply_structural_op).
                | PatchOp::SetCoreProps { .. } => {}
                PatchOp::XmlPatch { .. } => {
                    // W8 escape hatch — already applied by the executor's
                    // package pre-pass before the writer runs; the writer
                    // must never re-apply it.
                }
                // Wave A4 (audit V3): comment-add is DOCX-scoped — honest
                // refusal on xlsx (OOX-E-080), never a silent skip.  The rest
                // of the Docx* family below keeps its pre-existing behaviour.
                PatchOp::DocxAddComment { .. } => {
                    let wire = serde_json::to_value(op)
                        .ok()
                        .and_then(|v| v.get("op").and_then(|o| o.as_str()).map(|s| s.to_string()))
                        .unwrap_or_else(|| "patch_op".to_string());
                    diags.push(Diagnostic::new(
                        "OOX-E-080",
                        Severity::Error,
                        format!(
                            "{} is not routable to the xlsx format — refusing a silent no-op",
                            wire
                        ),
                    ));
                }
                PatchOp::DocxAddParagraph { .. }
                | PatchOp::DocxAddTable { .. }
                | PatchOp::DocxSetTableCell { .. }
                | PatchOp::DocxMergeCells { .. }
                | PatchOp::DocxSplitCell { .. }
                | PatchOp::DocxAddRow { .. }
                | PatchOp::DocxAddCol { .. }
                | PatchOp::DocxSetSectionProps { .. }
                | PatchOp::DocxInsertBreak { .. }
                | PatchOp::DocxSetHeaderFooter { .. }
                | PatchOp::DocxAddNote { .. }
                | PatchOp::DocxReplyComment { .. }
                | PatchOp::DocxResolveComment { .. }
                | PatchOp::DocxSetListProps { .. }
                | PatchOp::DocxSetStyleExt { .. }
                | PatchOp::DocxSetCellProps { .. }
                | PatchOp::DocxSetParaProps { .. }
                // B5/B6 (workplan 2026-12-30): table-level props + nested
                // tables — DOCX-scoped; the family's pre-existing silent-skip
                // behaviour on xlsx (the docx executor routes them; this arm
                // only keeps the match exhaustive).
                | PatchOp::DocxSetTableProps { .. }
                | PatchOp::DocxAddNestedTable { .. }
                // C4 (audit C7/C12): docx section-append + style-delete are
                // DOCX-scoped structural ops — they keep the family's
                // pre-existing silent-skip behaviour on xlsx (the docx executor
                // routes them; this arm only keeps the match exhaustive).
                | PatchOp::DocxAddSection { .. }
                | PatchOp::DocxDeleteStyle { .. } => {}
            }
        }

        if !diags.is_empty() {
            return Err(diags);
        }

        Ok(mutations_by_part)
    }

    /// Route SetCellValue op.
    ///
    /// A1 (INV-2): an unmatched cell id is refused (OOX-E-081) — never a
    /// silent no-op.
    ///
    /// A2 (audit V1): a shared-string (`t="s"`) target is DEFERRED here —
    /// the span-mutation pass can only emit worksheet parts, while the fix
    /// needs `xl/sharedStrings.xml` mutated alongside the sheet (append a
    /// new `<si>`, repoint the cell's `<v>`).  The structural pass
    /// (`apply_structural_op` → `op_set_cell_value_shared`) owns `t="s"`
    /// cells and refuses honestly (OOX-E-083) when the SST is missing or
    /// malformed.  Replacing the `<v>` index-span with literal text while
    /// keeping `t="s"` is what corrupted the workbook pre-A1 (V1).
    ///
    /// A11 (OD3-B): the address resolves BEFORE matching — a native ref
    /// passes through (ref-first order), an inspect-emitted `id-…` resolves
    /// through the mirror index to the native ref of the cell it points at,
    /// and a genuinely unknown id refuses here with OOX-E-081.
    fn route_set_cell_value(
        &self,
        cell: &ElementId,
        value: &str,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
        cell_ids: &CellIdIndex,
    ) -> Result<(), Vec<Diagnostic>> {
        let resolved = match resolve_cell_address(cell_ids, cell.as_str()) {
            Ok(native) => ElementId::from_str(&native),
            Err(d) => return Err(vec![d]),
        };
        for (part_uri, doc) in parts {
            match classify_cell_value(&doc.root, &resolved, value) {
                // The value is valid for the cell's type — splice it in place.
                Some(CellValueDecision::ReplaceText(span)) => {
                    mutations_by_part
                        .entry(part_uri.clone())
                        .or_default()
                        .push(SpanMutation {
                            span,
                            kind: MutationKind::ReplaceText(value.to_string()),
                        });
                    return Ok(());
                }
                // A2/A3: structural outcomes (SST append / inlineStr
                // conversion) — the structural pass owns them; see
                // op_set_cell_value_deferred.
                Some(CellValueDecision::SharedString)
                | Some(CellValueDecision::ConvertToInlineStr) => return Ok(()),
                // A3: a formula cell — honest refusal (INV-2), never a value
                // that silently contradicts the formula or corrupts its cache.
                Some(CellValueDecision::RefuseFormula) => {
                    return Err(vec![formula_cell_refusal_diag(cell)])
                }
                // Not this part (or an empty cell) — keep looking.
                None => continue,
            }
        }
        // A1 (INV-2): unmatched element (or an empty `<c/>` — cell creation is
        // out of scope) — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(cell)])
    }

    /// Route ReplaceText op.
    fn route_replace_text(
        &self,
        elem: &ElementId,
        new: &str,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        for (part_uri, doc) in parts {
            if let Some(span) = self.find_element_span(doc, elem) {
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span,
                        kind: MutationKind::ReplaceText(new.to_string()),
                    });
                return Ok(());
            }
        }
        // A1 (INV-2): unmatched element — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(elem)])
    }

    /// Route Insert op (row append).
    fn route_insert_row(
        &self,
        anchor: &ElementId,
        kind: &str,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        let new_node = self.create_element(kind);
        for (part_uri, doc) in parts {
            if let Some(anchor_span) = self.find_element_span(doc, anchor) {
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span: anchor_span,
                        kind: MutationKind::InsertNode(new_node.clone()),
                    });
                return Ok(());
            }
        }
        // A1 (INV-2): unmatched anchor — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(anchor)])
    }

    /// Route Delete op.
    fn route_delete(
        &self,
        elem: &ElementId,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        for (part_uri, doc) in parts {
            if let Some(span) = self.find_element_span(doc, elem) {
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span,
                        kind: MutationKind::DeleteNode,
                    });
                return Ok(());
            }
        }
        // A1 (INV-2): unmatched element — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(elem)])
    }

    /// Route TrackInsert op.
    fn route_track_insert(
        &self,
        anchor: &ElementId,
        kind: &str,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        let new_node = self.create_element(kind);
        for (part_uri, doc) in parts {
            if let Some(anchor_span) = self.find_element_span(doc, anchor) {
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span: anchor_span,
                        kind: MutationKind::InsertNode(new_node.clone()),
                    });
                return Ok(());
            }
        }
        // A1 (INV-2): unmatched anchor — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(anchor)])
    }

    /// Route TrackDelete op.
    fn route_track_delete(
        &self,
        elem: &ElementId,
        parts: &BTreeMap<String, XmlDocument>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        for (part_uri, doc) in parts {
            if let Some(span) = self.find_element_span(doc, elem) {
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span,
                        kind: MutationKind::DeleteNode,
                    });
                return Ok(());
            }
        }
        // A1 (INV-2): unmatched element — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(elem)])
    }

    /// Route SetCellRich op — A5 (audit V5): the cell's content is REPLACED
    /// by a single rich `<is>` instead of appending a second `<is>` next to
    /// the old `<v>`/`<is>` (the schema-invalid double-`<is>` the pre-A5
    /// route produced; openpyxl read the OLD value).
    ///
    /// The write itself is DOM-level (set `t="inlineStr"`, drop the old
    /// `<v>`/`<is>`, insert one `<is>` with `<r>` runs), so — exactly like
    /// `set_cell_value`'s structural outcomes (A2/A3) — this pass only
    /// CLASSIFIES the target and defers every accepted outcome to the
    /// structural pass (`op_set_cell_rich_deferred`).  Refusals happen here
    /// (INV-2): a formula cell (OOX-E-086) or an unmatched/empty cell
    /// (OOX-E-081 — creating cell content where none exists is out of scope,
    /// mirroring `route_set_cell_value`).
    ///
    /// A11 (OD3-B): the address resolves BEFORE matching (native ref first,
    /// then the mirror index; unknown ids refuse with OOX-E-081) — exactly
    /// like [`Self::route_set_cell_value`].
    fn route_set_cell_rich_text(
        &self,
        cell_id: &ElementId,
        parts: &BTreeMap<String, XmlDocument>,
        _mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
        cell_ids: &CellIdIndex,
    ) -> Result<(), Vec<Diagnostic>> {
        let resolved = match resolve_cell_address(cell_ids, cell_id.as_str()) {
            Ok(native) => ElementId::from_str(&native),
            Err(d) => return Err(vec![d]),
        };
        for (_part_uri, doc) in parts {
            match classify_cell_rich(&doc.root, &resolved) {
                // The structural pass owns the write (it re-classifies at
                // apply time, mirroring op_set_cell_value_deferred).
                Some(CellRichDecision::WriteInlineRich) => return Ok(()),
                // A5: a formula cell — honest refusal (INV-2), mirroring
                // set_cell_value's RefuseFormula (OOX-E-084).
                Some(CellRichDecision::RefuseFormula) => {
                    return Err(vec![rich_formula_cell_refusal_diag(cell_id)])
                }
                // Not this part (or an empty cell) — keep looking.
                None => continue,
            }
        }
        // A1 (INV-2): unmatched cell — honest refusal, never a silent no-op.
        Err(vec![element_not_found_diag(cell_id)])
    }

    /// Detect stale cached values by scanning formula references.
    fn detect_stale_cached_values(&self, parts: &BTreeMap<String, XmlDocument>) -> Vec<String> {
        let stale = Vec::new();
        // In a real implementation, this would:
        // 1. Scan all formula elements (<f> tags) for cell references
        // 2. Check if any referenced cell was modified
        // 3. Add stale cells to the list
        // For now, return empty list.
        let _ = parts;
        stale
    }

    /// Find the XML node span for a given ElementId.
    fn find_element_span(&self, doc: &XmlDocument, elem_id: &ElementId) -> Option<ByteSpan> {
        self.find_node_by_id(&doc.root, elem_id)
            .map(|node| match node {
                XmlNode::Element { span, .. }
                | XmlNode::Text { span, .. }
                | XmlNode::Comment { span, .. }
                | XmlNode::CData { span, .. }
                | XmlNode::ProcessingInstruction { span, .. } => span.clone(),
            })
    }

    /// Recursively find a node by matching its ID attribute.
    fn find_node_by_id<'b>(
        &'b self,
        node: &'b XmlNode,
        target_id: &ElementId,
    ) -> Option<&'b XmlNode> {
        if let XmlNode::Element {
            attributes,
            children,
            ..
        } = node
        {
            if let Some(id_attr) = attributes.get(&TagName::local("w:id")) {
                if id_attr == target_id.as_str() {
                    return Some(node);
                }
            }
            if let Some(id_attr) = attributes.get(&TagName::local("id")) {
                if id_attr == target_id.as_str() {
                    return Some(node);
                }
            }
            for child in children {
                if let Some(found) = self.find_node_by_id(child, target_id) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Create a simple element node.
    fn create_element(&self, kind: &str) -> XmlNode {
        XmlNode::Element {
            name: TagName::local(kind),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        }
    }

    // =========================================================================
    // Structural route handlers for XLSX ops
    // =========================================================================

    /// Create a <pane> element for freeze panes.
    fn create_freeze_pane(&self, row: usize, col: usize) -> XmlNode {
        let mut attrs = BTreeMap::new();
        if row > 0 {
            attrs.insert(TagName::local("ySplit"), row.to_string());
        }
        if col > 0 {
            attrs.insert(TagName::local("xSplit"), col.to_string());
        }
        let topLeft = if row > 0 && col > 0 {
            let col_letter = Self::col_index_to_letter(col + 1);
            format!("{}{}", col_letter, row + 1)
        } else if row > 0 {
            format!("A{}", row + 1)
        } else if col > 0 {
            let col_letter = Self::col_index_to_letter(col + 1);
            format!("{}1", col_letter)
        } else {
            "A1".to_string()
        };
        attrs.insert(TagName::local("topLeftCell"), topLeft);
        attrs.insert(TagName::local("activePane"), "bottomLeft".to_string());
        attrs.insert(TagName::local("state"), "frozen".to_string());

        XmlNode::Element {
            name: TagName::local("pane"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 20,
            },
        }
    }

    /// Find sheetViews span in worksheet XML, optionally matching sheet name.
    fn find_sheet_views_span(
        &self,
        doc: &XmlDocument,
        _sheet_name: &str,
        _part_uri: &str,
    ) -> Option<ByteSpan> {
        // Find the <sheetViews> element by walking the tree
        self.find_element_by_local_name(&doc.root, "sheetViews")
            .map(|node| match node {
                XmlNode::Element { span, .. } => span.clone(),
                _ => ByteSpan {
                    offset: 0,
                    length: 0,
                },
            })
    }

    /// Recursively find an element by local name.
    fn find_element_by_local_name<'b>(
        &'b self,
        node: &'b XmlNode,
        local: &str,
    ) -> Option<&'b XmlNode> {
        if let XmlNode::Element { name, children, .. } = node {
            if name.local_name == local {
                return Some(node);
            }
            for child in children {
                if let Some(found) = self.find_element_by_local_name(child, local) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Convert a 1-based column index to Excel column letters (1 -> A,
    /// 27 -> AA) — shared implementation in [`super::xlsx_refshift`].
    fn col_index_to_letter(idx: usize) -> String {
        super::xlsx_refshift::col_index_to_letters(idx as u32)
    }

    /// Create a <col> element for column dimensions.
    fn create_col_element(
        &self,
        min: usize,
        width: Option<f64>,
        hidden: Option<bool>,
        outline_level: Option<u8>,
        collapsed: Option<bool>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        // min is 0-based; Excel uses 1-based
        attrs.insert(TagName::local("min"), (min + 1).to_string());
        attrs.insert(TagName::local("max"), (min + 1).to_string());
        if let Some(w) = width {
            attrs.insert(TagName::local("width"), format!("{:.2}", w));
        }
        if let Some(h) = hidden {
            attrs.insert(
                TagName::local("hidden"),
                if h { "1" } else { "0" }.to_string(),
            );
        }
        // C6 (audit G15): ECMA-376 grouping attributes on <col>.
        if let Some(ol) = outline_level {
            attrs.insert(TagName::local("outlineLevel"), ol.to_string());
        }
        if let Some(c) = collapsed {
            attrs.insert(
                TagName::local("collapsed"),
                if c { "1" } else { "0" }.to_string(),
            );
        }
        // Default style index
        attrs.insert(TagName::local("style"), "0".to_string());

        XmlNode::Element {
            name: TagName::local("col"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        }
    }

    /// Create a <row> element for row dimensions.
    fn create_row_element(
        &self,
        index: usize,
        height: Option<f64>,
        hidden: Option<bool>,
        outline_level: Option<u8>,
        collapsed: Option<bool>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        // index is 0-based; Excel uses 1-based
        attrs.insert(TagName::local("r"), (index + 1).to_string());
        if let Some(h) = height {
            attrs.insert(TagName::local("ht"), format!("{:.2}", h));
        }
        if let Some(h) = hidden {
            attrs.insert(
                TagName::local("hidden"),
                if h { "1" } else { "0" }.to_string(),
            );
        }
        // C6 (audit G15): ECMA-376 grouping attributes on <row>.
        if let Some(ol) = outline_level {
            attrs.insert(TagName::local("outlineLevel"), ol.to_string());
        }
        if let Some(c) = collapsed {
            attrs.insert(
                TagName::local("collapsed"),
                if c { "1" } else { "0" }.to_string(),
            );
        }

        XmlNode::Element {
            name: TagName::local("row"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        }
    }

    /// Find sheetData span in worksheet XML.
    fn find_sheet_data_span(&self, doc: &XmlDocument) -> Option<ByteSpan> {
        self.find_element_by_local_name(&doc.root, "sheetData")
            .map(|node| match node {
                XmlNode::Element { span, .. } => span.clone(),
                _ => ByteSpan {
                    offset: 0,
                    length: 0,
                },
            })
    }

    /// Create an <autoFilter ref="..."/> element.
    fn create_auto_filter(&self, ref_range: &str) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("ref"), ref_range.to_string());
        XmlNode::Element {
            name: TagName::local("autoFilter"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        }
    }

    /// Build a `<formula>` child element with escaped text.
    fn cf_formula_child(&self, f: &str) -> XmlNode {
        XmlNode::Element {
            name: TagName::local("formula"),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: vec![XmlNode::Text {
                text: escape_xml_text(f),
                span: ByteSpan {
                    offset: 0,
                    length: f.len(),
                },
            }],
            span: ByteSpan {
                offset: 0,
                length: f.len(),
            },
        }
    }

    /// Build a `<cfvo type="..." val="..."/>` child element.
    fn cf_cfvo(&self, cfvo_type: &str, val: Option<&str>) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("type"), escape_xml_attr(cfvo_type));
        if let Some(v) = val {
            attrs.insert(TagName::local("val"), escape_xml_attr(v));
        }
        XmlNode::Element {
            name: TagName::local("cfvo"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 4,
            },
        }
    }

    /// Create a <conditionalFormatting> element with a <cfRule>.
    ///
    /// `cf_type` must be one of [`KNOWN_CF_TYPES`] — the caller validates and
    /// refuses anything else with OOX-E-048 before reaching this builder.
    #[allow(clippy::too_many_arguments)]
    fn create_conditional_format(
        &self,
        sqref: &str,
        cf_type: &str,
        formula: &Option<String>,
        priority: &Option<usize>,
        rank: &Option<usize>,
        bottom: &Option<bool>,
        operator: &Option<String>,
        text: &Option<String>,
        color: &Option<String>,
        min_type: &Option<String>,
        min_value: &Option<String>,
        mid_type: &Option<String>,
        mid_value: &Option<String>,
        max_type: &Option<String>,
        max_value: &Option<String>,
        icon_set: &Option<String>,
        reverse: &Option<bool>,
    ) -> XmlNode {
        let mut cf_rule_attrs = BTreeMap::new();
        // W4: "formula" is the op-level name for the OOXML ST_CfType
        // "expression" (Excel/openpyxl both use "expression"; writing
        // type="formula" produced XML no consumer accepts).
        let xml_type = if cf_type == "formula" {
            "expression"
        } else {
            cf_type
        };
        cf_rule_attrs.insert(TagName::local("type"), escape_xml_attr(xml_type));
        if let Some(p) = priority {
            cf_rule_attrs.insert(TagName::local("priority"), p.to_string());
        }
        // W6: CT_CfRule has NO formula attribute — the formula is only the
        // <formula> CHILD element (writing both made openpyxl crash).

        // Build the cfRule element's children per rule kind (W4).
        let mut inner_children: Vec<XmlNode> = Vec::new();
        match cf_type {
            // cellIs / formula(expression): the formula is the <formula> child
            // (unchanged W1 behavior).
            "cellIs" | "formula" | "expression" => {
                if let Some(ref f) = formula {
                    inner_children.push(self.cf_formula_child(f));
                }
            }
            // top10: rank/bottom attributes, no formula child.
            "top10" => {
                if let Some(r) = rank {
                    cf_rule_attrs.insert(TagName::local("rank"), r.to_string());
                }
                if let Some(b) = bottom {
                    cf_rule_attrs.insert(
                        TagName::local("bottom"),
                        if *b { "1" } else { "0" }.to_string(),
                    );
                }
            }
            // containsText: operator/text attributes + optional formula child.
            "containsText" => {
                if let Some(ref op) = operator {
                    cf_rule_attrs.insert(TagName::local("operator"), escape_xml_attr(op));
                }
                if let Some(ref t) = text {
                    cf_rule_attrs.insert(TagName::local("text"), escape_xml_attr(t));
                }
                if let Some(ref f) = formula {
                    inner_children.push(self.cf_formula_child(f));
                }
            }
            // dataBar: CT_DataBar nests two <cfvo> children and an optional
            // <color rgb="..."> child (W4: the cfvo were previously emitted
            // as cfRule siblings, a shape openpyxl discards and Excel rejects).
            "dataBar" => {
                let mut db_children = vec![
                    self.cf_cfvo(min_type.as_deref().unwrap_or("min"), min_value.as_deref()),
                    self.cf_cfvo(max_type.as_deref().unwrap_or("max"), max_value.as_deref()),
                ];
                if let Some(ref c) = color {
                    let mut color_attrs = BTreeMap::new();
                    color_attrs.insert(TagName::local("rgb"), escape_xml_attr(c));
                    db_children.push(XmlNode::Element {
                        name: TagName::local("color"),
                        attributes: color_attrs,
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 5,
                        },
                    });
                }
                inner_children.push(XmlNode::Element {
                    name: TagName::local("dataBar"),
                    attributes: BTreeMap::new(),
                    namespaces: vec![],
                    children: db_children,
                    span: ByteSpan {
                        offset: 0,
                        length: 7,
                    },
                });
            }
            // iconSet: CT_IconSet nests one <cfvo> per icon implied by the set
            // name's leading digit (3Arrows→3, 4RedToBlack→4, 5Quarters→5;
            // fallback 3), built from min/mid/max when provided (3-icon sets),
            // else evenly spaced percentiles (W4: the cfvo were previously
            // emitted as cfRule siblings, a shape openpyxl discards).
            "iconSet" => {
                let name = icon_set.as_deref().unwrap_or("3Arrows");
                // Leading digit of the set name implies the icon count
                // (3Arrows→3, 4RedToBlack→4, 5Quarters→5); missing or
                // nonsensical digits fall back to 3.
                let n = name
                    .chars()
                    .next()
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as usize)
                    .filter(|d| *d >= 2)
                    .unwrap_or(3);
                let defaults: Vec<String> = if n == 3 {
                    vec!["0".into(), "50".into(), "100".into()]
                } else {
                    (0..n).map(|i| (i * 100 / (n - 1)).to_string()).collect()
                };
                let provided = [
                    min_value.as_deref(),
                    mid_value.as_deref(),
                    max_value.as_deref(),
                ];
                let has_provided = n == 3 && provided.iter().any(|v| v.is_some());
                let types = [
                    min_type.as_deref(),
                    mid_type.as_deref(),
                    max_type.as_deref(),
                ];
                let mut is_children = Vec::new();
                for i in 0..n {
                    let (val, cfvo_type) = if has_provided {
                        let v = provided[i].unwrap_or(defaults[i].as_str());
                        let t = types[i].unwrap_or("percent");
                        (v, t)
                    } else {
                        (defaults[i].as_str(), "percent")
                    };
                    is_children.push(self.cf_cfvo(cfvo_type, Some(val)));
                }
                let mut is_attrs = BTreeMap::new();
                is_attrs.insert(TagName::local("iconSet"), escape_xml_attr(name));
                if reverse == &Some(true) {
                    is_attrs.insert(TagName::local("reverse"), "1".to_string());
                }
                inner_children.push(XmlNode::Element {
                    name: TagName::local("iconSet"),
                    attributes: is_attrs,
                    namespaces: vec![],
                    children: is_children,
                    span: ByteSpan {
                        offset: 0,
                        length: 7,
                    },
                });
            }
            // Unreachable — the caller refuses unknown types with OOX-E-048.
            _ => {
                if let Some(ref f) = formula {
                    inner_children.push(self.cf_formula_child(f));
                }
            }
        }

        // Now build the cfRule element
        let cf_rule_elem = XmlNode::Element {
            name: TagName::local("cfRule"),
            attributes: cf_rule_attrs,
            namespaces: vec![],
            children: inner_children,
            span: ByteSpan {
                offset: 0,
                length: 6,
            },
        };

        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("sqref"), escape_xml_attr(sqref));

        XmlNode::Element {
            name: TagName::local("conditionalFormatting"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![cf_rule_elem],
            span: ByteSpan {
                offset: 0,
                length: 18,
            },
        }
    }

    /// Create a <sheetProtection .../> element.
    fn create_sheet_protection(
        &self,
        password: &Option<String>,
        protect_sheet: &Option<bool>,
        protect_content: &Option<bool>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        if let Some(ref p) = password {
            attrs.insert(TagName::local("password"), p.clone());
        }
        // Default to protecting the sheet if not explicitly set
        if protect_sheet.unwrap_or(true) {
            attrs.insert(TagName::local("sheet"), "1".to_string());
        }
        if let Some(pc) = protect_content {
            attrs.insert(
                TagName::local("objects"),
                if *pc { "0" } else { "1" }.to_string(),
            );
            attrs.insert(
                TagName::local("scenarios"),
                if *pc { "0" } else { "1" }.to_string(),
            );
        }
        XmlNode::Element {
            name: TagName::local("sheetProtection"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 16,
            },
        }
    }

    /// Create a <pageSetup .../> element.
    fn create_page_setup(
        &self,
        orientation: &Option<String>,
        paper_size: &Option<usize>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        if let Some(ref o) = orientation {
            attrs.insert(TagName::local("orientation"), o.clone());
        }
        if let Some(ps) = paper_size {
            attrs.insert(TagName::local("paperSize"), ps.to_string());
        }
        attrs.insert(TagName::local("sheetId"), "1".to_string());
        XmlNode::Element {
            name: TagName::local("pageSetup"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 12,
            },
        }
    }

    /// Create a <pageMargins .../> element.
    fn create_page_margins(
        &self,
        top: &Option<f64>,
        bottom: &Option<f64>,
        left: &Option<f64>,
        right: &Option<f64>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(
            TagName::local("left"),
            format!("{:.2}", left.unwrap_or(0.75)),
        );
        attrs.insert(
            TagName::local("right"),
            format!("{:.2}", right.unwrap_or(0.75)),
        );
        attrs.insert(TagName::local("top"), format!("{:.2}", top.unwrap_or(1.0)));
        attrs.insert(
            TagName::local("bottom"),
            format!("{:.2}", bottom.unwrap_or(1.0)),
        );
        attrs.insert(TagName::local("header"), "0.5".to_string());
        attrs.insert(TagName::local("footer"), "0.5".to_string());
        XmlNode::Element {
            name: TagName::local("pageMargins"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 13,
            },
        }
    }

    /// Create a <hyperlink r:id="..." ref="A1"/> element.
    fn create_hyperlink(&self, cell_ref: &str, rid: &str, tooltip: &Option<String>) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("ref"), escape_xml_attr(cell_ref));
        attrs.insert(TagName::local("r:id"), escape_xml_attr(rid));
        if let Some(ref t) = tooltip {
            attrs.insert(TagName::local("tooltip"), escape_xml_attr(t));
        }

        XmlNode::Element {
            name: TagName::local("hyperlink"),
            attributes: attrs,
            namespaces: vec![Namespace {
                prefix: "r".into(),
                uri: REL_NS.into(),
            }],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        }
    }

    /// Build a single `<dataValidation>` child: per CT_Worksheet it lives
    /// inside a `<dataValidations>` container and
    /// formula1/formula2 are CHILD elements, not attributes (W5).
    ///
    /// `validation_type` is passed through as-is (whole, decimal, list, date,
    /// time, textLength, custom, ...); the W4 prompt/error fields land as
    /// `<dataValidation>` attributes when present.
    #[allow(clippy::too_many_arguments)]
    fn create_data_validation(
        &self,
        cell_ref: &str,
        validation_type: &str,
        formula1: &Option<String>,
        formula2: &Option<String>,
        operator: &Option<String>,
        allow_blank: &Option<bool>,
        prompt: &Option<String>,
        prompt_title: &Option<String>,
        error: &Option<String>,
        error_title: &Option<String>,
        show_input_message: &Option<bool>,
        show_error_message: &Option<bool>,
        error_style: &Option<String>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("sqref"), escape_xml_attr(cell_ref));
        attrs.insert(TagName::local("type"), escape_xml_attr(validation_type));
        if let Some(ref op) = operator {
            attrs.insert(TagName::local("operator"), escape_xml_attr(op));
        }
        if let Some(ab) = allow_blank {
            attrs.insert(
                TagName::local("allowBlank"),
                if *ab { "1" } else { "0" }.to_string(),
            );
        }
        if let Some(ref p) = prompt {
            attrs.insert(TagName::local("prompt"), escape_xml_attr(p));
        }
        if let Some(ref pt) = prompt_title {
            attrs.insert(TagName::local("promptTitle"), escape_xml_attr(pt));
        }
        if let Some(ref e) = error {
            attrs.insert(TagName::local("error"), escape_xml_attr(e));
        }
        if let Some(ref et) = error_title {
            attrs.insert(TagName::local("errorTitle"), escape_xml_attr(et));
        }
        if let Some(ref sim) = show_input_message {
            attrs.insert(
                TagName::local("showInputMessage"),
                if *sim { "1" } else { "0" }.to_string(),
            );
        }
        if let Some(ref sem) = show_error_message {
            attrs.insert(
                TagName::local("showErrorMessage"),
                if *sem { "1" } else { "0" }.to_string(),
            );
        }
        if let Some(ref es) = error_style {
            attrs.insert(TagName::local("errorStyle"), escape_xml_attr(es));
        }
        let formula_child = |tag: &str, val: &str| XmlNode::Element {
            name: TagName::local(tag),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: vec![XmlNode::Text {
                text: escape_xml_text(val),
                span: ByteSpan {
                    offset: 0,
                    length: val.len(),
                },
            }],
            span: ByteSpan {
                offset: 0,
                length: val.len(),
            },
        };
        let mut dv_children = Vec::new();
        if let Some(ref f1) = formula1 {
            dv_children.push(formula_child("formula1", f1));
        }
        if let Some(ref f2) = formula2 {
            dv_children.push(formula_child("formula2", f2));
        }
        let dv = XmlNode::Element {
            name: TagName::local("dataValidation"),
            attributes: attrs,
            namespaces: vec![],
            children: dv_children,
            span: ByteSpan {
                offset: 0,
                length: 16,
            },
        };
        dv
    }

    /// Create a <definedName> element.
    fn create_defined_name(&self, name: &str, formula: &str, sheet_id: &Option<String>) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("name"), name.to_string());
        if let Some(ref sid) = sheet_id {
            attrs.insert(TagName::local("localSheetId"), sid.clone());
        }

        XmlNode::Element {
            name: TagName::local("definedName"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![XmlNode::Text {
                text: formula.to_string(),
                span: ByteSpan {
                    offset: 0,
                    length: formula.len(),
                },
            }],
            span: ByteSpan {
                offset: 0,
                length: 12,
            },
        }
    }

    /// Find <definedNames> or <workbook> span in workbook XML.
    fn find_defined_names_span(&self, doc: &XmlDocument) -> Option<ByteSpan> {
        self.find_element_by_local_name(&doc.root, "definedNames")
            .or_else(|| self.find_element_by_local_name(&doc.root, "workbook"))
            .map(|node| match node {
                XmlNode::Element { span, .. } => span.clone(),
                _ => ByteSpan {
                    offset: 0,
                    length: 0,
                },
            })
    }

    /// Create a <table> element for ListObject.
    fn create_table(
        &self,
        range: &str,
        table_name: &str,
        display_name: &Option<String>,
    ) -> XmlNode {
        let mut attrs = BTreeMap::new();
        attrs.insert(TagName::local("name"), table_name.to_string());
        if let Some(ref dn) = display_name {
            attrs.insert(TagName::local("displayName"), dn.clone());
        }
        attrs.insert(TagName::local("ref"), range.to_string());
        attrs.insert(TagName::local("tableColumnType"), "1".to_string());

        XmlNode::Element {
            name: TagName::local("table"),
            attributes: attrs,
            namespaces: vec![],
            children: vec![
                // <tableColumns> placeholder
                XmlNode::Element {
                    name: TagName::local("tableColumns"),
                    attributes: BTreeMap::new(),
                    namespaces: vec![],
                    children: vec![XmlNode::Element {
                        name: TagName::local("tableColumn"),
                        attributes: BTreeMap::from([(TagName::local("id"), "1".to_string())]),
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 12,
                        },
                    }],
                    span: ByteSpan {
                        offset: 0,
                        length: 12,
                    },
                },
                // <tableStyleInfo> placeholder
                XmlNode::Element {
                    name: TagName::local("tableStyleInfo"),
                    attributes: BTreeMap::from([
                        (TagName::local("name"), "TableStyleMedium9".to_string()),
                        (TagName::local("showFirstColumn"), "0".to_string()),
                        (TagName::local("showLastColumn"), "0".to_string()),
                        (TagName::local("showRowStripes"), "1".to_string()),
                        (TagName::local("showColumnStripes"), "1".to_string()),
                    ]),
                    namespaces: vec![],
                    children: vec![],
                    span: ByteSpan {
                        offset: 0,
                        length: 14,
                    },
                },
            ],
            span: ByteSpan {
                offset: 0,
                length: 6,
            },
        }
    }

    /// Find a <table> element by its name attribute.
    fn find_table_by_name(&self, doc: &XmlDocument, name: &str) -> Option<ByteSpan> {
        self.find_table_by_name_node(&doc.root, name)
            .map(|node| match node {
                XmlNode::Element { span, .. } => span.clone(),
                _ => ByteSpan {
                    offset: 0,
                    length: 0,
                },
            })
    }

    fn find_table_by_name_node<'b>(&'b self, node: &'b XmlNode, name: &str) -> Option<&'b XmlNode> {
        if let XmlNode::Element {
            attributes,
            children,
            ..
        } = node
        {
            if let Some(attr_name) = attributes.get(&TagName::local("name")) {
                if attr_name == name {
                    return Some(node);
                }
            }
            for child in children {
                if let Some(found) = self.find_table_by_name_node(child, name) {
                    return Some(found);
                }
            }
        }
        None
    }

    // =======================================================================
    // R26.5-6b: structural op engine — schema-ordered DOM edits (W1/W2/W3/W4)
    // =======================================================================

    /// Apply one structural op as schema-ordered DOM edits on the worksheet,
    /// workbook and styles parts, plus package-level rels/parts/CT effects.
    /// A11 (OD3-B): resolve a single-cell address for the ops that carry NO
    /// sheet field (SetCellStyle / SetCellHyperlink / SetDataValidation /
    /// WriteFormula) → (worksheet part URI, native cell ref).
    ///
    /// Resolution order: a NATIVE ref passes through to the existing
    /// first-sheet convention UNCHANGED; an id-shaped address resolves
    /// through the mirror index to (the cell's OWN sheet, native ref) — the
    /// op targets the cell inspect actually pointed at, not necessarily the
    /// first sheet.  A genuinely unknown id refuses with OOX-E-081 (A1
    /// doctrine — never a silent no-op, never a wrong-cell write).
    fn resolve_op_cell(
        &self,
        op_name: &str,
        sheet_targets: &[(String, String)],
        cell_ref: &str,
        cell_ids: &CellIdIndex,
    ) -> Result<(String, String), Diagnostic> {
        if let Some((sheet, native)) = id_lookup(cell_ids, cell_ref) {
            let uri = sheet_uri_for_name(sheet, sheet_targets).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-027",
                    Severity::Error,
                    format!(
                        "Cell id '{}' resolves to sheet '{}' which is absent from the workbook's sheet list",
                        cell_ref, sheet
                    ),
                )
            })?;
            return Ok((uri, native.to_string()));
        }
        let uri = self.first_sheet_uri(sheet_targets).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                format!("No worksheet found for {}", op_name),
            )
        })?;
        Ok((uri, cell_ref.to_string()))
    }

    fn apply_structural_op(
        &self,
        op: &PatchOp,
        parts: &mut BTreeMap<String, XmlDocument>,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_targets: &[(String, String)],
        cell_ids: &CellIdIndex,
        ctx: &mut StructuralCtx,
    ) -> Result<Option<String>, Diagnostic> {
        let mut local_diags: Vec<Diagnostic> = Vec::new();
        let result: Result<Option<String>, Diagnostic> = match op {
            PatchOp::SetFreezePane {
                sheet_name,
                row,
                col,
            } => {
                match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => self.op_set_freeze(parts, &u, *row, *col).map(Some),
                    _ => Ok(None),
                }
            }
            PatchOp::SetRowColDim {
                sheet_name,
                col_index,
                width,
                row_index,
                height,
                hidden,
                outline_level,
                collapsed,
                index_basis,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_set_rowcol(
                    parts,
                    &uri,
                    *col_index,
                    *width,
                    *row_index,
                    *height,
                    *hidden,
                    *outline_level,
                    *collapsed,
                    index_basis.as_deref(),
                )
                .map(Some)
            }
            PatchOp::SetAutoFilter {
                sheet_name,
                range,
                filter_columns,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                let range = range.clone().unwrap_or_else(|| "A1".to_string());
                // C6 (audit G10): repoint an existing <autoFilter>'s @ref and
                // PRESERVE its filterColumn/sortState children (the pre-C6
                // route replaced the whole element and destroyed the criteria);
                // insert a bare element only when none exists yet.
                // C6-closure tranche: `filter_columns` REPLACES the element's
                // <filterColumn> children with the new criteria (sortState/
                // extLst still survive); malformed operands refuse OOX-E-099.
                self.op_set_auto_filter(parts, &uri, &range, filter_columns.as_deref())
                    .map(|()| {
                        // Criteria-aware id: ops WITHOUT filter_columns keep
                        // the historical range-only key (no id drift); the
                        // values-kind specs keep the historical C6 key shape
                        // (also no drift). G4 adds key shapes for the
                        // customFilters/top10 kinds (new ids — nothing to
                        // drift from).
                        let key = match filter_columns {
                            None => range.clone(),
                            Some(cols) => {
                                let summary: Vec<String> = cols
                                    .iter()
                                    .map(|c| {
                                        let crit = match (&c.values, &c.custom_filters, &c.top10) {
                                            (Some(vals), None, None) => vals.join("\u{1}"),
                                            (None, Some(cfs), None) => {
                                                let and = c
                                                    .custom_filters_and
                                                    .map(|a| a as u8)
                                                    .unwrap_or(2);
                                                let conds: Vec<String> = cfs
                                                    .iter()
                                                    .map(|f| {
                                                        format!(
                                                            "{}={}",
                                                            f.operator
                                                                .as_deref()
                                                                .unwrap_or("equal"),
                                                            f.val
                                                        )
                                                    })
                                                    .collect();
                                                format!("cf{and}:{}", conds.join("\u{1}"))
                                            }
                                            (None, None, Some(t)) => format!(
                                                "t10:{}:{}:{}:{}",
                                                t.top.map(|b| b as u8).unwrap_or(2),
                                                t.percent.map(|b| b as u8).unwrap_or(2),
                                                t.val,
                                                t.filter_val
                                                    .map(|v| v.to_string())
                                                    .unwrap_or_else(|| "-".to_string())
                                            ),
                                            // Unreachable: op_set_auto_filter
                                            // refuses no/multiple criterion
                                            // kinds up front (OOX-E-099).
                                            _ => "invalid".to_string(),
                                        };
                                        format!("{}:{}", c.col_id, crit)
                                    })
                                    .collect();
                                format!("{}|fc:{}", range, summary.join(";"))
                            }
                        };
                        Some(ElementId::derive("xlsx_autofilter", &[&uri], &key).to_string())
                    })
            }
            PatchOp::SetConditionalFormat {
                sheet_name,
                sqref,
                cf_type,
                formula,
                priority,
                rank,
                bottom,
                operator,
                text,
                color,
                min_type,
                min_value,
                mid_type,
                mid_value,
                max_type,
                max_value,
                icon_set,
                reverse,
            } => {
                // W4: refuse unknown cf_type values honestly (OOX-E-048)
                // instead of passing an unsupported type through.
                if !KNOWN_CF_TYPES.contains(&cf_type.as_str()) {
                    return Err(Diagnostic::new(
                        "OOX-E-048",
                        Severity::Error,
                        format!(
                            "SetConditionalFormat: unsupported cf_type '{}' — expected one of {:?}",
                            cf_type, KNOWN_CF_TYPES
                        ),
                    ));
                }
                // iconSet rules need the set name to build the <iconSet> child.
                if cf_type == "iconSet" && icon_set.is_none() {
                    return Err(Diagnostic::new(
                        "OOX-E-050",
                        Severity::Error,
                        "SetConditionalFormat: cf_type 'iconSet' requires icon_set".to_string(),
                    ));
                }
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                let node = self.create_conditional_format(
                    sqref, cf_type, formula, priority, rank, bottom, operator, text, color,
                    min_type, min_value, mid_type, mid_value, max_type, max_value, icon_set,
                    reverse,
                );
                // Append the conditionalFormatting block (multiple allowed);
                // replace a previous block with the same sqref.
                self.op_append_or_replace_keyed(parts, &uri, node, "sqref", WORKSHEET_CHILD_ORDER)
                    .map(|()| {
                        Some(ElementId::derive("xlsx_cf", &[&uri, sqref], &cf_type).to_string())
                    })
            }
            PatchOp::SetSheetProtection {
                sheet_name,
                password,
                protect_sheet,
                protect_content,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                let node = self.create_sheet_protection(password, protect_sheet, protect_content);
                self.op_simple_child(parts, &uri, node, true, WORKSHEET_CHILD_ORDER)
                    .map(|()| {
                        Some(ElementId::derive("xlsx_protect", &[&uri], &"sheet").to_string())
                    })
            }
            PatchOp::SetPageSetup {
                sheet_name,
                orientation,
                paper_size,
                margin_top,
                margin_bottom,
                margin_left,
                margin_right,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                let pm =
                    self.create_page_margins(margin_top, margin_bottom, margin_left, margin_right);
                self.op_simple_child(parts, &uri, pm, true, WORKSHEET_CHILD_ORDER)?;
                let mut ps = self.create_page_setup(orientation, paper_size);
                if let XmlNode::Element { attributes, .. } = &mut ps {
                    attributes.remove(&TagName::local("sheetId"));
                }
                self.op_simple_child(parts, &uri, ps, true, WORKSHEET_CHILD_ORDER)?;
                Ok(Some(
                    ElementId::derive(
                        "xlsx_pagesetup",
                        &[&uri],
                        &orientation.as_deref().unwrap_or(""),
                    )
                    .to_string(),
                ))
            }
            PatchOp::SetCellHyperlink {
                cell_ref,
                target_url,
                tooltip,
            } => {
                // A11 (OD3-B): resolve the address — a native ref keeps the
                // first-sheet convention; an id-shaped address targets the
                // cell inspect pointed at (including its sheet); an unknown
                // id refuses with OOX-E-081.
                let (uri, cell_ref) = match self.resolve_op_cell(
                    "SetCellHyperlink",
                    sheet_targets,
                    cell_ref,
                    cell_ids,
                ) {
                    Ok(v) => v,
                    Err(d) => return Err(d),
                };
                let rid = next_rid(self.package, &uri, ctx);
                let node = self.create_hyperlink(&cell_ref, &rid, tooltip);
                self.op_in_container(
                    parts,
                    &uri,
                    "hyperlinks",
                    node,
                    "ref",
                    WORKSHEET_CHILD_ORDER,
                    false,
                )?;
                ctx.rels_add
                    .entry(uri.clone())
                    .or_default()
                    .push(RelsEntry {
                        id: rid,
                        rel_type: REL_TYPE_HYPERLINK.to_string(),
                        target: target_url.clone(),
                        mode: Some("External".to_string()),
                    });
                Ok(Some(
                    ElementId::derive("xlsx_hyperlink", &[&uri, cell_ref.as_str()], &target_url)
                        .to_string(),
                ))
            }
            PatchOp::SetDataValidation {
                cell_ref,
                validation_type,
                formula1,
                formula2,
                operator,
                allow_blank,
                prompt,
                prompt_title,
                error,
                error_title,
                show_input_message,
                show_error_message,
                error_style,
            } => {
                // A11 (OD3-B): resolve the address (native ref → first sheet
                // as before; id-shaped address → the cell inspect pointed at,
                // including its sheet; unknown id → OOX-E-081).
                let (uri, cell_ref) = match self.resolve_op_cell(
                    "SetDataValidation",
                    sheet_targets,
                    cell_ref,
                    cell_ids,
                ) {
                    Ok(v) => v,
                    Err(d) => return Err(d),
                };
                let dv = self.create_data_validation(
                    &cell_ref,
                    validation_type,
                    formula1,
                    formula2,
                    operator,
                    allow_blank,
                    prompt,
                    prompt_title,
                    error,
                    error_title,
                    show_input_message,
                    show_error_message,
                    error_style,
                );
                self.op_in_container(
                    parts,
                    &uri,
                    "dataValidations",
                    dv,
                    "sqref",
                    WORKSHEET_CHILD_ORDER,
                    true,
                )
                .map(|()| {
                    Some(
                        ElementId::derive("xlsx_dv", &[&uri, cell_ref.as_str()], &validation_type)
                            .to_string(),
                    )
                })
            }
            PatchOp::SetDefinedName {
                name,
                formula,
                sheet_id,
            } => self
                .op_set_defined_name(wb_parts, name, formula, sheet_id)
                .map(Some),
            PatchOp::SetCellStyle {
                cell_ref,
                font_color,
                fill_color,
                bold,
                italic,
                number_format,
                border,
            } => {
                // A11 (OD3-B): resolve the address (native ref → first sheet
                // as before; id-shaped address → the cell inspect pointed at,
                // including its sheet; unknown id → OOX-E-081).
                let (uri, cell_ref) =
                    match self.resolve_op_cell("SetCellStyle", sheet_targets, cell_ref, cell_ids) {
                        Ok(v) => v,
                        Err(d) => return Err(d),
                    };
                self.op_set_cell_style(
                    parts,
                    wb_parts,
                    &uri,
                    &cell_ref,
                    font_color.as_deref(),
                    fill_color.as_deref(),
                    *bold,
                    *italic,
                    number_format.as_deref(),
                    border.as_deref(),
                )
                .map(Some)
            }
            PatchOp::AddTable {
                sheet_name,
                range,
                table_name,
                display_name,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_add_table(parts, &uri, range, table_name, display_name.as_deref(), ctx)
                    .map(Some)
            }
            PatchOp::RemoveTable {
                sheet_name,
                table_name,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_remove_table(parts, &uri, table_name, ctx).map(Some)
            }
            // ---- W4: sheet-level / comment / formula structural ops -------
            PatchOp::AddSheet {
                sheet_name,
                position,
            } => {
                if sheet_name.trim().is_empty() {
                    return Err(Diagnostic::new(
                        "OOX-E-050",
                        Severity::Error,
                        "AddSheet: sheet_name must not be empty".to_string(),
                    ));
                }
                let sheet_count = sheet_targets.len();
                if let Some(p) = position {
                    if *p > sheet_count {
                        return Err(Diagnostic::new(
                            "OOX-E-050",
                            Severity::Error,
                            format!(
                                "AddSheet: position {} out of range (workbook has {} sheet(s))",
                                p, sheet_count
                            ),
                        ));
                    }
                }
                self.op_add_sheet(wb_parts, sheet_name, *position, ctx)
                    .map(Some)
            }
            PatchOp::DeleteSheet { sheet_name } => {
                // Resolve WITHOUT the single-sheet fallback: deleting the
                // workbook's only sheet is refused (OOX-E-045), and an unknown
                // name is OOX-E-027 — the fallback warning would misreport both.
                let resolved = sheet_targets
                    .iter()
                    .find(|(n, _)| n == sheet_name)
                    .or_else(|| {
                        sheet_targets
                            .iter()
                            .find(|(n, _)| n.eq_ignore_ascii_case(sheet_name))
                    });
                let Some((actual_name, uri)) = resolved else {
                    return Err(Diagnostic::new(
                        "OOX-E-027",
                        Severity::Error,
                        format!(
                            "Sheet '{}' not found in workbook — no mutation applied (sheets: {:?})",
                            sheet_name,
                            sheet_targets
                                .iter()
                                .map(|(n, _)| n.as_str())
                                .collect::<Vec<_>>()
                        ),
                    ));
                };
                if sheet_targets.len() <= 1 {
                    return Err(Diagnostic::new(
                        "OOX-E-045",
                        Severity::Error,
                        format!(
                            "DeleteSheet: '{}' is the workbook's only sheet — refusing to delete",
                            actual_name
                        ),
                    ));
                }
                self.op_delete_sheet(wb_parts, actual_name, uri, ctx)
                    .map(Some)
            }
            PatchOp::RenameSheet {
                sheet_name,
                new_name,
            } => {
                if new_name.trim().is_empty() {
                    return Err(Diagnostic::new(
                        "OOX-E-050",
                        Severity::Error,
                        "RenameSheet: new_name must not be empty".to_string(),
                    ));
                }
                let duplicate = sheet_targets
                    .iter()
                    .any(|(n, _)| n != sheet_name && n.eq_ignore_ascii_case(new_name));
                if duplicate {
                    return Err(Diagnostic::new(
                        "OOX-E-046",
                        Severity::Error,
                        format!("Sheet name '{}' already exists in the workbook", new_name),
                    ));
                }
                // No single-sheet fallback here: an unknown source name is an
                // honest OOX-E-027 from the op itself (renaming "the only
                // sheet" on a wrong name would be a silent no-op).
                self.op_rename_sheet(wb_parts, sheet_name, new_name)
                    .map(Some)
            }
            PatchOp::ReorderSheet {
                sheet_name,
                position,
            } => {
                if *position >= sheet_targets.len() {
                    return Err(Diagnostic::new(
                        "OOX-E-050",
                        Severity::Error,
                        format!(
                            "ReorderSheet: position {} out of range (workbook has {} sheet(s))",
                            position,
                            sheet_targets.len()
                        ),
                    ));
                }
                self.op_reorder_sheet(wb_parts, sheet_name, *position)
                    .map(Some)
            }
            PatchOp::CopySheet {
                sheet_name,
                new_name,
            } => {
                if new_name.trim().is_empty() {
                    return Err(Diagnostic::new(
                        "OOX-E-050",
                        Severity::Error,
                        "CopySheet: new_name must not be empty".to_string(),
                    ));
                }
                let duplicate = sheet_targets
                    .iter()
                    .any(|(n, _)| n.eq_ignore_ascii_case(new_name));
                if duplicate {
                    return Err(Diagnostic::new(
                        "OOX-E-046",
                        Severity::Error,
                        format!("Sheet name '{}' already exists in the workbook", new_name),
                    ));
                }
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_copy_sheet(wb_parts, &uri, new_name, ctx).map(Some)
            }
            PatchOp::SetWorkbookProtection {
                password,
                protect_structure,
                protect_windows,
            } => self
                .op_set_workbook_protection(wb_parts, password, protect_structure, protect_windows)
                .map(Some),
            PatchOp::SetCellComment {
                sheet_name,
                cell_ref,
                text,
                author,
            } => {
                // A11 (OD3-B): an id-shaped address identifies the cell's OWN
                // sheet — the id wins over `sheet_name` (it is the stricter
                // address: a stale/conflicting sheet_name must not attach the
                // comment to the wrong cell); a native ref keeps the existing
                // sheet_name resolution.  Unknown ids refuse with OOX-E-081.
                let (uri, cell_ref) = if let Some((sheet, native)) = id_lookup(cell_ids, cell_ref) {
                    let uri = sheet_uri_for_name(sheet, sheet_targets).ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-027",
                            Severity::Error,
                            format!(
                                "Cell id '{}' resolves to sheet '{}' which is absent from the workbook's sheet list",
                                cell_ref, sheet
                            ),
                        )
                    })?;
                    (uri, native.to_string())
                } else {
                    let uri = match self.resolve_sheet_target_or_collect(
                        sheet_name,
                        sheet_targets,
                        &mut local_diags,
                    ) {
                        Some(Some(u)) => u,
                        _ => return finish_structural(&mut local_diags, Ok(None)),
                    };
                    (uri, cell_ref.clone())
                };
                self.op_set_cell_comment(&uri, &cell_ref, text, author.as_deref(), ctx)
                    .map(Some)
            }
            PatchOp::WriteFormula { cell_ref, formula } => {
                // A11 (OD3-B): resolve the address (native ref → first sheet
                // as before; id-shaped address → the cell inspect pointed at,
                // including its sheet; unknown id → OOX-E-081).
                let (uri, cell_ref) =
                    match self.resolve_op_cell("WriteFormula", sheet_targets, cell_ref, cell_ids) {
                        Ok(v) => v,
                        Err(d) => return Err(d),
                    };
                self.op_write_formula(parts, &uri, &cell_ref, formula)
                    .map(Some)
            }
            // ---- W4 part 2: merge / row-col shift / sort structural ops -----
            PatchOp::MergeCells { sheet_name, range } => {
                // A11 (OD3-B): an id-shaped single-cell range resolves to the
                // native ref of the cell inspect pointed at (multi-cell
                // ranges stay ref-only — documented scope); unknown ids
                // refuse with OOX-E-081.  The sheet selection is unchanged
                // (the op's `sheet_name` field).
                let range = match resolve_cell_address(cell_ids, range) {
                    Ok(r) => r,
                    Err(d) => return Err(d),
                };
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_merge_cells(parts, &uri, &range).map(Some)
            }
            PatchOp::UnmergeCells { sheet_name, range } => {
                // A11 (OD3-B): as MergeCells above.
                let range = match resolve_cell_address(cell_ids, range) {
                    Ok(r) => r,
                    Err(d) => return Err(d),
                };
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_unmerge_cells(parts, &uri, &range).map(Some)
            }
            PatchOp::InsertRows {
                sheet_name,
                at,
                count,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_shift(
                    parts,
                    &uri,
                    sheet_name,
                    sheet_targets,
                    ShiftAxis::Rows,
                    false,
                    *at,
                    *count,
                    ctx,
                )
                .map(Some)
            }
            PatchOp::DeleteRows {
                sheet_name,
                at,
                count,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_shift(
                    parts,
                    &uri,
                    sheet_name,
                    sheet_targets,
                    ShiftAxis::Rows,
                    true,
                    *at,
                    *count,
                    ctx,
                )
                .map(Some)
            }
            PatchOp::InsertCols {
                sheet_name,
                at,
                count,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_shift(
                    parts,
                    &uri,
                    sheet_name,
                    sheet_targets,
                    ShiftAxis::Cols,
                    false,
                    *at,
                    *count,
                    ctx,
                )
                .map(Some)
            }
            PatchOp::DeleteCols {
                sheet_name,
                at,
                count,
            } => {
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_shift(
                    parts,
                    &uri,
                    sheet_name,
                    sheet_targets,
                    ShiftAxis::Cols,
                    true,
                    *at,
                    *count,
                    ctx,
                )
                .map(Some)
            }
            PatchOp::SortRange {
                sheet_name,
                range,
                sort_col,
                descending,
            } => {
                // A11 (OD3-B): an id-shaped single-cell range resolves to the
                // native ref of the cell inspect pointed at (multi-cell
                // ranges stay ref-only — documented scope); unknown ids
                // refuse with OOX-E-081.  The sheet selection is unchanged
                // (the op's `sheet_name` field).
                let range = match resolve_cell_address(cell_ids, range) {
                    Ok(r) => r,
                    Err(d) => return Err(d),
                };
                let uri = match self.resolve_sheet_target_or_collect(
                    sheet_name,
                    sheet_targets,
                    &mut local_diags,
                ) {
                    Some(Some(u)) => u,
                    _ => return finish_structural(&mut local_diags, Ok(None)),
                };
                self.op_sort_range(parts, &uri, &range, *sort_col, *descending)
                    .map(Some)
            }
            // A2/A3 (audit V1): SetCellValue outcomes the span-mutation pass
            // defers — shared-string (`t="s"`) SST append + repoint (A2) and
            // the numeric/boolean/error → inlineStr type conversion (A3).
            // `route_set_cell_value` defers exactly these two kinds; this arm
            // no-ops for cells the span pass owns (ReplaceText) or refuses.
            // A11 (OD3-B): the address re-resolves here (native ref → id) so
            // the deferred structural write targets the same native cell the
            // routing pass matched; an unknown id already refused the batch
            // in route_ops, so this cannot fire for one.
            PatchOp::SetCellValue { cell, value } => {
                let native = resolve_cell_address(cell_ids, cell.as_str())?;
                self.op_set_cell_value_deferred(parts, ctx, &ElementId::from_str(&native), value)
            }
            // A5 (audit V5): SetCellRich — the routing pass classifies and
            // defers (a rich write is DOM-level, never a span splice); this
            // arm owns the write: the cell's content is REPLACED by a single
            // rich `<is>`.  Mirrors the SetCellValue deferral above (A11:
            // same address re-resolution).
            PatchOp::SetCellRich { cell, runs } => {
                let native = resolve_cell_address(cell_ids, cell.as_str())?;
                self.op_set_cell_rich_deferred(parts, &ElementId::from_str(&native), runs)
            }
            // Wave C2 (audit R34): core document properties — merge edit of
            // docProps/core.xml (the part must already exist; a missing/
            // unparseable part refuses OOX-E-090 — this route never
            // fabricates one, the W8 XmlPatch doctrine).  The part rides in
            // `wb_parts` (batch-evolving), so step 5 of write() emits it as a
            // dirty-part Replace; the original content type is preserved by
            // the SurgicalWriter.
            PatchOp::SetCoreProps { .. } => {
                let patch = super::core_props::CorePropsPatch::from_op(op)?;
                if !wb_parts.contains_key(super::core_props::CORE_PART) {
                    let doc = super::core_props::load_core_doc(&self.package)?;
                    wb_parts.insert(super::core_props::CORE_PART.to_string(), doc);
                }
                let doc = wb_parts
                    .get_mut(super::core_props::CORE_PART)
                    .expect("core part inserted above");
                super::core_props::apply_to_dom(doc, &patch)?;
                Ok(None)
            }
            _ => Ok(None),
        };
        finish_structural(&mut local_diags, result)
    }

    /// Resolve a sheet target, routing warnings into the local diag vec.
    fn resolve_sheet_target_or_collect(
        &self,
        sheet_name: &str,
        targets: &[(String, String)],
        diags: &mut Vec<Diagnostic>,
    ) -> Option<Option<String>> {
        Some(self.resolve_sheet_target(sheet_name, targets, diags))
    }

    fn first_sheet_uri_checked(&self, targets: &[(String, String)]) -> Option<String> {
        self.first_sheet_uri(targets)
    }

    /// Replace-or-insert a single child of the worksheet root, respecting
    /// `order` (W1). The worksheet document is marked dirty on success.
    fn op_simple_child(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        node: XmlNode,
        replace: bool,
        order: &[&str],
    ) -> Result<(), Diagnostic> {
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        let prefix = root_prefix(&doc.root);
        let node = reprefix(node, &prefix);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            insert_ordered_children(children, order, node, replace);
        }
        doc.mark_dirty();
        Ok(())
    }

    /// Append a block, replacing a previous sibling of the same tag with an
    /// equal key attribute (sqref/ref) if present.
    fn op_append_or_replace_keyed(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        node: XmlNode,
        key_attr: &str,
        order: &[&str],
    ) -> Result<(), Diagnostic> {
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        let prefix = root_prefix(&doc.root);
        let node = reprefix(node, &prefix);
        let local = node_local(&node);
        let key_val = node_attr_qname(&node, key_attr).cloned();
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let dup = children.iter().position(|c| {
                node_local(c) == local
                    && node_attr_qname(c, key_attr).map(|v| v.as_str()) == key_val.as_deref()
            });
            if let Some(i) = dup {
                children[i] = node;
            } else {
                let rank = rank_in(order, &local);
                let pos = children
                    .iter()
                    .position(|c| rank_in(order, &node_local(c)) > rank)
                    .unwrap_or(children.len());
                children.insert(pos, node);
            }
        }
        doc.mark_dirty();
        Ok(())
    }

    /// Insert `child` into a keyed container element (e.g. `<hyperlink>` into
    /// `<hyperlinks>`), creating the container in schema order when absent and
    /// replacing an existing child with the same `key_attr` value.
    fn op_in_container(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        container_local: &str,
        child: XmlNode,
        key_attr: &str,
        order: &[&str],
        set_count: bool,
    ) -> Result<(), Diagnostic> {
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        let prefix = root_prefix(&doc.root);
        let child = reprefix(child, &prefix);
        let child_local = node_local(&child);
        let key_val = node_attr_qname(&child, key_attr).cloned();
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let cidx = match children
                .iter()
                .position(|c| node_local(c) == container_local)
            {
                Some(i) => i,
                None => {
                    let rank = rank_in(order, container_local);
                    let pos = children
                        .iter()
                        .position(|c| rank_in(order, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(
                        pos,
                        XmlNode::Element {
                            name: mk_tag(container_local, &prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        },
                    );
                    pos
                }
            };
            if let XmlNode::Element {
                attributes: c_attrs,
                children: inner,
                ..
            } = &mut children[cidx]
            {
                let dup = inner.iter().position(|c| {
                    node_local(c) == child_local
                        && node_attr_qname(c, key_attr).map(|v| v.as_str()) == key_val.as_deref()
                });
                match dup {
                    Some(i) => inner[i] = child,
                    None => inner.push(child),
                }
                if set_count {
                    set_attr(c_attrs, "count", inner.len().to_string());
                }
            }
        }
        doc.mark_dirty();
        Ok(())
    }

    /// SetFreezePane: `<pane>` must be the FIRST child of a `<sheetView>`
    /// inside `<sheetViews>` — the exact spot the old span path missed (W1).
    fn op_set_freeze(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        row: usize,
        col: usize,
    ) -> Result<String, Diagnostic> {
        let pane = self.create_freeze_pane(row, col);
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        let prefix = root_prefix(&doc.root);
        let pane = reprefix(pane, &prefix);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            // Find or create sheetViews.
            let sv_idx = match children.iter().position(|c| node_local(c) == "sheetViews") {
                Some(i) => i,
                None => {
                    let sv = XmlNode::Element {
                        name: mk_tag("sheetViews", &prefix),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![XmlNode::Element {
                            name: mk_tag("sheetView", &prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        }],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    };
                    let rank = rank_in(WORKSHEET_CHILD_ORDER, "sheetViews");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKSHEET_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(pos, sv);
                    pos
                }
            };
            // First sheetView inside it.
            if let XmlNode::Element {
                children: sv_children,
                ..
            } = &mut children[sv_idx]
            {
                let view_idx = match sv_children
                    .iter()
                    .position(|c| node_local(c) == "sheetView")
                {
                    Some(i) => i,
                    None => {
                        sv_children.insert(
                            0,
                            XmlNode::Element {
                                name: mk_tag("sheetView", &prefix),
                                attributes: BTreeMap::new(),
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                        0
                    }
                };
                if let XmlNode::Element {
                    children: view_children,
                    ..
                } = &mut sv_children[view_idx]
                {
                    // pane replaces any existing pane and must come first.
                    if let Some(p) = view_children.iter().position(|c| node_local(c) == "pane") {
                        view_children.remove(p);
                    }
                    view_children.insert(0, pane);
                }
            }
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_freeze", &[uri], &(row, col)).to_string())
    }

    /// SetRowColDim: <col> inside <cols> (schema position before sheetData),
    /// and ht/customHeight/hidden/outlineLevel attributes on the target
    /// <row>.
    ///
    /// C6 (audit G15): operand validation UP FRONT (OOX-E-097, INV-2 — never
    /// a silent no-op or a grid-exceeding element): no target index, an index
    /// outside the sheet grid (col > 16384 / row > 1048576 in the selected
    /// basis), outline_level > 7, or an unknown index_basis.  `index_basis`
    /// selects the index convention — `None`/`"zero"` keeps the established
    /// 0-based wire behaviour, `"one"` addresses indices 1-based (the
    /// InsertRows convention) and converts internally.  The <col> path MERGES:
    /// an existing <col> with the same `min` is patched in place (unsupplied
    /// attrs — style/width/span — survive), a new one is created only when
    /// absent (the pre-C6 route rebuilt the element and dropped them).
    #[allow(clippy::too_many_arguments)]
    fn op_set_rowcol(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        col_index: Option<usize>,
        width: Option<f64>,
        row_index: Option<usize>,
        height: Option<f64>,
        hidden: Option<bool>,
        outline_level: Option<u8>,
        collapsed: Option<bool>,
        index_basis: Option<&str>,
    ) -> Result<String, Diagnostic> {
        // ---- C6 operand validation (before ANY mutation) ----
        let one_based = match index_basis {
            None | Some("zero") => false,
            Some("one") => true,
            Some(other) => {
                return Err(Diagnostic::new(
                    "OOX-E-097",
                    Severity::Error,
                    format!(
                        "set_row_col_dim: unknown index_basis '{}' — expected \"zero\" (0-based, the default) or \"one\" (1-based)",
                        other
                    ),
                ))
            }
        };
        if col_index.is_none() && row_index.is_none() {
            return Err(Diagnostic::new(
                "OOX-E-097",
                Severity::Error,
                "set_row_col_dim: no target supplied — col_index and/or row_index is required (a no-field op mutates nothing)".to_string(),
            ));
        }
        if let Some(ol) = outline_level {
            if ol > 7 {
                return Err(Diagnostic::new(
                    "OOX-E-097",
                    Severity::Error,
                    format!(
                        "set_row_col_dim: outline_level {} outside the ECMA-376 range 0..=7 — refusing instead of writing a schema-invalid attribute",
                        ol
                    ),
                ));
            }
        }
        // Convert to the internal 0-based indices, validating the grid bound
        // in whichever basis the caller selected.  A 1-based index must be
        // >= 1; a 0-based index must satisfy index+1 <= grid max.
        let col0 = match col_index {
            Some(v) => {
                let grid = to_grid_number(v, one_based)?;
                if grid > 16384 {
                    return Err(Diagnostic::new(
                        "OOX-E-097",
                        Severity::Error,
                        format!(
                            "set_row_col_dim: col_index {} ({}-based) exceeds the sheet grid — the last Excel column is 16384 (XFD)",
                            v,
                            if one_based { "1" } else { "0" }
                        ),
                    ));
                }
                Some((grid - 1) as usize)
            }
            None => None,
        };
        let row0 = match row_index {
            Some(v) => {
                let grid = to_grid_number(v, one_based)?;
                if grid > 1048576 {
                    return Err(Diagnostic::new(
                        "OOX-E-097",
                        Severity::Error,
                        format!(
                            "set_row_col_dim: row_index {} ({}-based) exceeds the sheet grid — the last Excel row is 1048576",
                            v,
                            if one_based { "1" } else { "0" }
                        ),
                    ));
                }
                Some((grid - 1) as usize)
            }
            None => None,
        };
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        let prefix = root_prefix(&doc.root);
        let mut ids = Vec::new();
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if let Some(ci) = col0 {
                // Ensure <cols> container exists at the schema position.
                let cols_idx = match children.iter().position(|c| node_local(c) == "cols") {
                    Some(i) => i,
                    None => {
                        let rank = rank_in(WORKSHEET_CHILD_ORDER, "cols");
                        let pos = children
                            .iter()
                            .position(|c| rank_in(WORKSHEET_CHILD_ORDER, &node_local(c)) > rank)
                            .unwrap_or(children.len());
                        children.insert(
                            pos,
                            XmlNode::Element {
                                name: mk_tag("cols", &prefix),
                                attributes: BTreeMap::new(),
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                        pos
                    }
                };
                if let XmlNode::Element {
                    children: col_children,
                    attributes: cols_attrs,
                    ..
                } = &mut children[cols_idx]
                {
                    let min_v = (ci + 1).to_string();
                    let dup = col_children.iter().position(|c| {
                        node_attr_qname(c, "min").map(|v| v.as_str()) == Some(min_v.as_str())
                    });
                    match dup {
                        // C6 merge semantics: patch the EXISTING <col> in
                        // place — unsupplied attrs (style/width/span/bestFit)
                        // survive; only the supplied ones are written.
                        Some(i) => {
                            if let XmlNode::Element { attributes, .. } = &mut col_children[i] {
                                if let Some(w) = width {
                                    set_attr(attributes, "width", format!("{:.2}", w));
                                }
                                if let Some(h) = hidden {
                                    set_attr(
                                        attributes,
                                        "hidden",
                                        if h { "1" } else { "0" }.to_string(),
                                    );
                                }
                                if let Some(ol) = outline_level {
                                    set_attr(attributes, "outlineLevel", ol.to_string());
                                }
                                if let Some(c) = collapsed {
                                    set_attr(
                                        attributes,
                                        "collapsed",
                                        if c { "1" } else { "0" }.to_string(),
                                    );
                                }
                            }
                        }
                        None => {
                            let col = reprefix(
                                self.create_col_element(
                                    ci,
                                    width,
                                    hidden,
                                    outline_level,
                                    collapsed,
                                ),
                                &prefix,
                            );
                            col_children.push(col);
                        }
                    }
                    set_attr(cols_attrs, "count", col_children.len().to_string());
                }
                ids.push(format!("col{}", ci));
            }
            if let Some(ri) = row0 {
                let r_attr = (ri + 1).to_string();
                let sd = children.iter_mut().find(|c| node_local(c) == "sheetData");
                match sd {
                    Some(XmlNode::Element { children: rows, .. }) => {
                        let row = rows.iter_mut().find(|c| {
                            node_local(c) == "row"
                                && node_attr_qname(c, "r").map(|v| v.as_str())
                                    == Some(r_attr.as_str())
                        });
                        if let Some(XmlNode::Element { attributes, .. }) = row {
                            if let Some(h) = height {
                                set_attr(attributes, "ht", format!("{:.2}", h));
                                set_attr(attributes, "customHeight", "1".to_string());
                            }
                            if let Some(hd) = hidden {
                                set_attr(
                                    attributes,
                                    "hidden",
                                    if hd { "1" } else { "0" }.to_string(),
                                );
                            }
                            // C6: grouping attrs on the existing <row>.
                            if let Some(ol) = outline_level {
                                set_attr(attributes, "outlineLevel", ol.to_string());
                            }
                            if let Some(c) = collapsed {
                                set_attr(
                                    attributes,
                                    "collapsed",
                                    if c { "1" } else { "0" }.to_string(),
                                );
                            }
                            ids.push(format!("row{}", ri));
                        } else {
                            // Row element absent: create it at the right ordinal.
                            rows.push(reprefix(
                                self.create_row_element(
                                    ri,
                                    height,
                                    hidden,
                                    outline_level,
                                    collapsed,
                                ),
                                &prefix,
                            ));
                            rows.sort_by_key(|c| {
                                node_attr_qname(c, "r")
                                    .and_then(|v| v.parse::<usize>().ok())
                                    .unwrap_or(usize::MAX)
                            });
                            ids.push(format!("row{}", ri));
                        }
                    }
                    // C6 (INV-2): a row target with no sheetData to attach to
                    // is a structural refusal, never a silent no-op.
                    _ => {
                        return Err(unsupported_sheet(
                            uri,
                            "worksheet has no sheetData — cannot set row dimensions",
                        ))
                    }
                }
            }
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_rowcol", &[uri], &ids.join(",")).to_string())
    }

    /// ECMA-376 ST_FilterOperator — the six legal `@operator` values of a
    /// `<customFilter>` (G4 validation; openpyxl's `CustomFilter.operator`
    /// Set carries the same six).
    const CUSTOM_FILTER_OPERATORS: &'static [&'static str] = &[
        "equal",
        "lessThan",
        "lessThanOrEqual",
        "notEqual",
        "greaterThanOrEqual",
        "greaterThan",
    ];

    /// SetAutoFilter (C6, audit G10): repoint an existing <autoFilter>
    /// element's `@ref` and PRESERVE its children (filterColumn criteria,
    /// sortState, extLst); insert a bare <autoFilter ref="..."/> at the
    /// CT_Worksheet schema position only when none exists yet.  The pre-C6
    /// route replaced the whole element (`op_simple_child` replace=true),
    /// which destroyed the criteria on every range re-set (probe 29).
    ///
    /// C6-closure tranche (audit §10.5 C6 — criteria WRITE): `filter_columns`
    /// expresses NEW <filterColumn> criteria.  When supplied, the element's
    /// existing <filterColumn> children are REPLACED by the list (set
    /// semantics — an explicit empty list clears the criteria); the
    /// <sortState>/<extLst> children still survive and the new
    /// <filterColumn> elements sit at the front per the CT_AutoFilter
    /// sequence.  `None` keeps the C6 preservation-only behaviour.
    /// Operand validation runs UP FRONT (OOX-E-099, INV-2 — never a partial
    /// mutation): a duplicate col_id within one op, an empty values list, or
    /// a col_id outside the range's column span (when the range is parseable
    /// as an A1 ref — the op never validated range syntax, so an
    /// unparseable range skips the span check rather than adding a new
    /// refusal class).
    ///
    /// G4 (Wave G, X3): each spec may instead carry a `custom_filters`
    /// (+ `custom_filters_and`) or `top10` operand — the openpyxl
    /// FilterColumn(customFilters=/top10=) model, written as the
    /// <customFilters>/<top10> children of <filterColumn> (exactly one
    /// criterion kind per spec — CT_FilterColumn is a choice; the new
    /// malformed shapes refuse OOX-E-099 alongside the C6 ones).
    fn op_set_auto_filter(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        ref_range: &str,
        filter_columns: Option<&[gp_core::patch::AutoFilterColumnSpec]>,
    ) -> Result<(), Diagnostic> {
        // ---- C6-closure operand validation (before ANY mutation) ----
        if let Some(cols) = filter_columns {
            // The range's column span as 0-based absolute indices; a single
            // cell ref is the degenerate (c, c) span.  None when the range
            // is unparseable — the span check is then skipped.
            let span: Option<(usize, usize)> =
                range_cols(ref_range).or_else(|| parse_a1_ref(ref_range).map(|(c, _)| (c, c)));
            let mut seen: BTreeSet<usize> = BTreeSet::new();
            for spec in cols {
                if !seen.insert(spec.col_id) {
                    return Err(Diagnostic::new(
                        "OOX-E-099",
                        Severity::Error,
                        format!(
                            "set_auto_filter: duplicate col_id {} within one op — Excel keeps one criteria set per column, a duplicate is ambiguous",
                            spec.col_id
                        ),
                    ));
                }
                // ---- G4 (Wave G, X3): customFilters/top10 operand ----
                // validation.  Same code, same INV-2 discipline: every
                // malformed shape refuses BEFORE any mutation.
                if let Some(vals) = &spec.values {
                    if vals.is_empty() {
                        return Err(Diagnostic::new(
                            "OOX-E-099",
                            Severity::Error,
                            format!(
                                "set_auto_filter: filterColumn col_id {} carries an empty values list — a criterion with no values filters nothing (malformed operand)",
                                spec.col_id
                            ),
                        ));
                    }
                }
                if let Some(cfs) = &spec.custom_filters {
                    if cfs.is_empty() {
                        return Err(Diagnostic::new(
                            "OOX-E-099",
                            Severity::Error,
                            format!(
                                "set_auto_filter: filterColumn col_id {} carries an empty custom_filters list — a criterion with no conditions filters nothing (malformed operand)",
                                spec.col_id
                            ),
                        ));
                    }
                    if cfs.len() > 2 {
                        return Err(Diagnostic::new(
                            "OOX-E-099",
                            Severity::Error,
                            format!(
                                "set_auto_filter: filterColumn col_id {} carries {} custom filters — ECMA-376 CT_CustomFilters allows at most 2 (the Excel custom-filter dialog has exactly two condition rows)",
                                spec.col_id,
                                cfs.len()
                            ),
                        ));
                    }
                    for (i, cond) in cfs.iter().enumerate() {
                        if cond.val.is_empty() {
                            return Err(Diagnostic::new(
                                "OOX-E-099",
                                Severity::Error,
                                format!(
                                    "set_auto_filter: custom filter #{} on col_id {} carries an empty val — a condition on no value is a malformed operand",
                                    i + 1,
                                    spec.col_id
                                ),
                            ));
                        }
                        if let Some(op) = &cond.operator {
                            if !Self::CUSTOM_FILTER_OPERATORS.contains(&op.as_str()) {
                                return Err(Diagnostic::new(
                                    "OOX-E-099",
                                    Severity::Error,
                                    format!(
                                        "set_auto_filter: custom filter #{} on col_id {} carries an unknown operator '{}' — ECMA-376 ST_FilterOperator allows equal / lessThan / lessThanOrEqual / notEqual / greaterThanOrEqual / greaterThan",
                                        i + 1,
                                        spec.col_id,
                                        op
                                    ),
                                ));
                            }
                        }
                    }
                }
                if spec.custom_filters_and.is_some() && spec.custom_filters.is_none() {
                    return Err(Diagnostic::new(
                        "OOX-E-099",
                        Severity::Error,
                        format!(
                            "set_auto_filter: filterColumn col_id {} carries custom_filters_and without custom_filters — the @and flag has nothing to join (malformed operand)",
                            spec.col_id
                        ),
                    ));
                }
                if let Some(t) = &spec.top10 {
                    if !(t.val > 0.0) {
                        return Err(Diagnostic::new(
                            "OOX-E-099",
                            Severity::Error,
                            format!(
                                "set_auto_filter: top10 on col_id {} carries val {} — a top/bottom value of zero (or less) keeps nothing and a non-positive value is not a valid rank (malformed operand)",
                                spec.col_id, t.val
                            ),
                        ));
                    }
                }
                // Exactly ONE criterion kind per spec (ECMA-376
                // CT_FilterColumn is a choice: filters / top10 /
                // customFilters / …).
                let kinds = usize::from(spec.values.is_some())
                    + usize::from(spec.custom_filters.is_some())
                    + usize::from(spec.top10.is_some());
                if kinds == 0 {
                    return Err(Diagnostic::new(
                        "OOX-E-099",
                        Severity::Error,
                        format!(
                            "set_auto_filter: filterColumn col_id {} carries no criterion operand (values / custom_filters / top10) — a filterColumn with no criterion filters nothing (malformed operand)",
                            spec.col_id
                        ),
                    ));
                }
                if kinds > 1 {
                    return Err(Diagnostic::new(
                        "OOX-E-099",
                        Severity::Error,
                        format!(
                            "set_auto_filter: filterColumn col_id {} carries {} criterion operands (values / custom_filters / top10) — ECMA-376 CT_FilterColumn is a choice: one criterion kind per column",
                            spec.col_id, kinds
                        ),
                    ));
                }
                if let Some((lo, hi)) = span {
                    // col_id is the 0-based offset WITHIN the range.
                    if spec.col_id > hi - lo {
                        return Err(Diagnostic::new(
                            "OOX-E-099",
                            Severity::Error,
                            format!(
                                "set_auto_filter: col_id {} is outside the column span of filter range '{}' (valid offsets 0..={})",
                                spec.col_id,
                                ref_range,
                                hi - lo
                            ),
                        ));
                    }
                }
            }
        }
        // Pass 1: an existing <autoFilter> gets its @ref repointed; its
        // children (filterColumn criteria, sortState, extLst) survive —
        // unless new criteria are supplied, which replace the
        // <filterColumn> children (sortState/extLst still survive).
        let repointed = {
            let doc = parts
                .get_mut(uri)
                .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
            if !matches!(doc.root, XmlNode::Element { .. }) {
                return Err(unsupported_sheet(uri, "worksheet root is not an element"));
            }
            let mut found = false;
            if let XmlNode::Element { children, .. } = &mut doc.root {
                if let Some(i) = children.iter().position(|c| node_local(c) == "autoFilter") {
                    let prefix = root_prefix(&children[i]);
                    if let XmlNode::Element {
                        attributes,
                        children: af_children,
                        ..
                    } = &mut children[i]
                    {
                        set_attr(attributes, "ref", ref_range.to_string());
                        if let Some(cols) = filter_columns {
                            af_children.retain(|c| node_local(c) != "filterColumn");
                            for (n, spec) in cols.iter().enumerate() {
                                af_children.insert(n, self.create_filter_column(spec, &prefix));
                            }
                        }
                        found = true;
                    }
                }
            }
            if found {
                doc.mark_dirty();
            }
            found
        };
        // Pass 2: no existing element — insert one at the schema position
        // carrying the new criteria (when supplied) as <filterColumn>
        // children (op_simple_child marks the doc dirty itself).
        if !repointed {
            let prefix = {
                let doc = parts
                    .get(uri)
                    .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
                root_prefix(&doc.root)
            };
            let mut node = self.create_auto_filter(ref_range);
            if let (cols, XmlNode::Element { children, .. }) =
                (filter_columns.unwrap_or(&[]), &mut node)
            {
                for spec in cols {
                    children.push(self.create_filter_column(spec, &prefix));
                }
            }
            let node = reprefix(node, &prefix);
            self.op_simple_child(parts, uri, node, false, WORKSHEET_CHILD_ORDER)?;
        }
        Ok(())
    }

    /// Build a <filterColumn colId="N"> element carrying the spec's criterion
    /// operand — EXACTLY ONE (validated up front by [`Self::op_set_auto_filter`],
    /// OOX-E-099):
    /// - `values` → the multi-select `<filters><filter val="…"/>…</filters>`
    ///   wrapper (the ECMA-376 CT_FilterColumn layout openpyxl's
    ///   `add_filter_column` emits);
    /// - `custom_filters` (+ `custom_filters_and`) →
    ///   `<customFilters and="1"><customFilter operator="…" val="…"/>…</customFilters>`
    ///   (the openpyxl `FilterColumn(customFilters=CustomFilters(…))` layout,
    ///   openpyxl-verified: the `and` flag serialises as `and="1"/"0"` and is
    ///   OMITTED when unset; the `operator` attribute is ALWAYS written,
    ///   defaulting to `"equal"` — openpyxl materialises its own default the
    ///   same way, so the read-back is definite);
    /// - `top10` → `<top10 top="…" percent="…" val="…" filterVal="…"/>` (the
    ///   openpyxl `FilterColumn(top10=Top10(…))` layout, openpyxl-verified:
    ///   the rank attribute is ECMA `@val`, NOT `rank`; `top`/`percent`/
    ///   `filterVal` are emit-what-is-set — omitted attributes fall back to
    ///   the ECMA defaults top=true / percent=false, matching openpyxl's
    ///   serialisation of unset `Top10` fields).
    /// Attribute values are XML-escaped (the DOM stores verbatim).
    fn create_filter_column(
        &self,
        spec: &gp_core::patch::AutoFilterColumnSpec,
        prefix: &Option<String>,
    ) -> XmlNode {
        let mut fc_attrs = BTreeMap::new();
        fc_attrs.insert(TagName::local("colId"), spec.col_id.to_string());
        // The criterion child — the defensive empty case is unreachable
        // (op_set_auto_filter refuses a spec with no criterion kind up
        // front); a bare <filterColumn/> would be schema-valid but is
        // never produced.
        let criterion: Vec<XmlNode> = if let Some(vals) = &spec.values {
            let filters_children: Vec<XmlNode> = vals
                .iter()
                .map(|v| {
                    let mut f_attrs = BTreeMap::new();
                    f_attrs.insert(TagName::local("val"), escape_xml_attr(v));
                    XmlNode::Element {
                        name: mk_tag("filter", prefix),
                        attributes: f_attrs,
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    }
                })
                .collect();
            vec![XmlNode::Element {
                name: mk_tag("filters", prefix),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: filters_children,
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            }]
        } else if let Some(cfs) = &spec.custom_filters {
            let mut cf_attrs = BTreeMap::new();
            if let Some(and) = spec.custom_filters_and {
                cf_attrs.insert(
                    TagName::local("and"),
                    if and {
                        "1".to_string()
                    } else {
                        "0".to_string()
                    },
                );
            }
            let conditions: Vec<XmlNode> = cfs
                .iter()
                .map(|cond| {
                    let mut f_attrs = BTreeMap::new();
                    // operator: always written (openpyxl parity — the
                    // ECMA/openpyxl default is "equal").
                    f_attrs.insert(
                        TagName::local("operator"),
                        escape_xml_attr(cond.operator.as_deref().unwrap_or("equal")),
                    );
                    f_attrs.insert(TagName::local("val"), escape_xml_attr(&cond.val));
                    XmlNode::Element {
                        name: mk_tag("customFilter", prefix),
                        attributes: f_attrs,
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    }
                })
                .collect();
            vec![XmlNode::Element {
                name: mk_tag("customFilters", prefix),
                attributes: cf_attrs,
                namespaces: vec![],
                children: conditions,
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            }]
        } else if let Some(t) = &spec.top10 {
            let mut t_attrs = BTreeMap::new();
            if let Some(top) = t.top {
                t_attrs.insert(
                    TagName::local("top"),
                    if top {
                        "1".to_string()
                    } else {
                        "0".to_string()
                    },
                );
            }
            if let Some(percent) = t.percent {
                t_attrs.insert(
                    TagName::local("percent"),
                    if percent {
                        "1".to_string()
                    } else {
                        "0".to_string()
                    },
                );
            }
            // val: the ECMA CT_Top10 @val (the rank/boundary value) —
            // required by the schema, always written. Rust's f64 Display
            // renders 2.0 as "2" and 15.5 as "15.5" (openpyxl-verified
            // attribute spellings).
            t_attrs.insert(TagName::local("val"), t.val.to_string());
            if let Some(fv) = t.filter_val {
                t_attrs.insert(TagName::local("filterVal"), fv.to_string());
            }
            vec![XmlNode::Element {
                name: mk_tag("top10", prefix),
                attributes: t_attrs,
                namespaces: vec![],
                children: vec![],
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            }]
        } else {
            vec![]
        };
        XmlNode::Element {
            name: mk_tag("filterColumn", prefix),
            attributes: fc_attrs,
            namespaces: vec![],
            children: criterion,
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        }
    }

    /// SetDefinedName: <definedNames> in workbook.xml (schema position after
    /// <sheets>), replace-by-name (W3/W2 — the part `parse_workbook_parts`
    /// was never wired for).
    fn op_set_defined_name(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        name: &str,
        formula: &str,
        sheet_id: &Option<String>,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for SetDefinedName".to_string(),
            )
        })?;
        let prefix = root_prefix(&doc.root);
        let dn = reprefix(self.create_defined_name(name, formula, sheet_id), &prefix);
        let dn_name = name.to_string();
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let dn_idx = match children
                .iter()
                .position(|c| node_local(c) == "definedNames")
            {
                Some(i) => i,
                None => {
                    let rank = rank_in(WORKBOOK_CHILD_ORDER, "definedNames");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKBOOK_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(
                        pos,
                        XmlNode::Element {
                            name: mk_tag("definedNames", &prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        },
                    );
                    pos
                }
            };
            if let XmlNode::Element {
                children: dn_children,
                ..
            } = &mut children[dn_idx]
            {
                let dup = dn_children.iter().position(|c| {
                    node_local(c) == "definedName"
                        && node_attr_qname(c, "name").map(|v| v.as_str()) == Some(dn_name.as_str())
                });
                match dup {
                    Some(i) => dn_children[i] = dn,
                    None => dn_children.push(dn),
                }
            }
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_defined_name", &["xl/workbook.xml"], &name).to_string())
    }

    /// SetCellStyle (A10 — audit V7): MERGE semantics.  Resolve the cell's
    /// current `<xf>` (worksheet `s=` attribute → `cellXfs`), then override
    /// ONLY the props the op supplies:
    /// - a supplied font prop (bold/italic/font_color) CLONES the existing
    ///   `<font>` entry and patches `<b>`/`<i>`/`<color>` on the clone — the
    ///   existing name/size/scheme/etc. survive; `bold`/`italic` `Some(false)`
    ///   removes an existing `<b>`/`<i>`;
    /// - a supplied fill_color/border/number_format appends a new entry
    ///   (numFmt reuses an existing formatCode) as before;
    /// - every UNSUPPLIED class inherits the existing xf's id verbatim — no
    ///   reset to 0, no duplicate entry.
    /// The new xf inherits the existing xf's attributes (`xfId`, `apply*`,
    /// `pivotButton`, …) and its `<alignment>`/`<protection>` children, marks
    /// `apply*="1"` for the classes actually overridden, and the cell's `s`
    /// attribute is repointed at it.  A cell with no `s` attribute inherits
    /// cellXfs entry 0 (font 0 / fill 0 / border 0 / numFmt 0) and applies the
    /// supplied props on top.  Cell not found keeps the OOX-W-031 warning
    /// path.  (W3 introduced the route; pre-A10 it was destructive — every
    /// unlisted prop reset to style index 0 / defaults.)
    #[allow(clippy::too_many_arguments)]
    fn op_set_cell_style(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        cell_ref: &str,
        font_color: Option<&str>,
        fill_color: Option<&str>,
        bold: Option<bool>,
        italic: Option<bool>,
        number_format: Option<&str>,
        border: Option<&str>,
    ) -> Result<String, Diagnostic> {
        let styles_uri = "xl/styles.xml";
        let sheet_prefix;
        // A10: read the cell's current `s=` BEFORE styles.xml is touched so
        // the merge can resolve the cell's existing xf — the inherit source.
        // Absent (or unparseable) `s` means the default style: cellXfs entry 0.
        let existing_style_idx: Option<usize> = parts
            .get(sheet_uri)
            .and_then(|doc| find_cell_attr(&doc.root, cell_ref, "s"))
            .and_then(|v| v.trim().parse::<usize>().ok());
        // --- styles.xml edits -----------------------------------------------
        let xf_index = {
            let doc = wb_parts.get_mut(styles_uri).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-027",
                    Severity::Error,
                    "styles.xml not found for SetCellStyle".to_string(),
                )
            })?;
            let prefix = root_prefix(&doc.root);
            let mut font_id: Option<usize> = None;
            let mut fill_id: Option<usize> = None;
            let mut border_id: Option<usize> = None;
            let mut num_fmt_id: Option<usize> = None;
            if let XmlNode::Element { children, .. } = &mut doc.root {
                let append_child =
                    |children: &mut Vec<XmlNode>, local: &str, node: XmlNode| -> usize {
                        match child_idx_static(children, local) {
                            Some(i) => {
                                if let XmlNode::Element {
                                    children: inner, ..
                                } = &mut children[i]
                                {
                                    inner.push(node);
                                    return inner.len() - 1;
                                }
                                0
                            }
                            None => {
                                let rank = rank_in(STYLESHEET_CHILD_ORDER, local);
                                let pos = children
                                    .iter()
                                    .position(|c| {
                                        rank_in(STYLESHEET_CHILD_ORDER, &node_local(c)) > rank
                                    })
                                    .unwrap_or(children.len());
                                children.insert(
                                    pos,
                                    XmlNode::Element {
                                        name: mk_tag(local, &None),
                                        attributes: BTreeMap::new(),
                                        namespaces: vec![],
                                        children: vec![node],
                                        span: ByteSpan {
                                            offset: 0,
                                            length: 0,
                                        },
                                    },
                                );
                                0
                            }
                        }
                    };
                // --- A10: resolve the cell's existing xf — the merge's
                // inherit source.  Everything the op does not supply is
                // inherited from this xf verbatim; nothing resets to 0.
                let mut base_attrs: BTreeMap<TagName, String> = BTreeMap::new();
                let mut xf_children: Vec<XmlNode> = Vec::new();
                if let Some(ci) = child_idx_static(children, "cellXfs") {
                    if let XmlNode::Element { children: xfs, .. } = &children[ci] {
                        let idx = existing_style_idx.unwrap_or(0);
                        if let Some(XmlNode::Element {
                            attributes,
                            children: xfc,
                            ..
                        }) = xfs.get(idx)
                        {
                            base_attrs = attributes.clone();
                            // CT_Xf children are <alignment> then
                            // <protection>; carry both over so neither
                            // resets (the op sets neither).
                            for c in xfc {
                                let local = node_local(c);
                                if local == "alignment" || local == "protection" {
                                    let mut carried = c.clone();
                                    zero_node_spans(&mut carried);
                                    xf_children.push(carried);
                                }
                            }
                        }
                    }
                }
                let inherit_attr = |attr: &str| -> String {
                    attr_local(&base_attrs, attr)
                        .cloned()
                        .unwrap_or_else(|| "0".to_string())
                };
                let inherit_font = inherit_attr("fontId");
                let inherit_fill = inherit_attr("fillId");
                let inherit_border = inherit_attr("borderId");
                let inherit_numfmt = inherit_attr("numFmtId");
                let inherit_xfid = inherit_attr("xfId");
                // numFmts
                if let Some(fmt) = number_format.filter(|f| *f != "General") {
                    let fmt_esc = escape_xml_attr(fmt);
                    // reuse existing numFmt with same formatCode, else append
                    let existing = children
                        .iter()
                        .position(|c| node_local(c) == "numFmts")
                        .and_then(|i| {
                            if let XmlNode::Element { children: nf, .. } = &children[i] {
                                nf.iter().position(|c| {
                                    node_attr_qname(c, "formatCode").map(|v| v.as_str())
                                        == Some(fmt_esc.as_str())
                                })
                            } else {
                                None
                            }
                        });
                    if let Some(i) = existing {
                        let nf_child = &children[children
                            .iter()
                            .position(|c| node_local(c) == "numFmts")
                            .unwrap()];
                        if let XmlNode::Element { children: nf, .. } = nf_child {
                            num_fmt_id =
                                node_attr_qname(&nf[i], "numId").and_then(|v| v.parse().ok());
                        }
                    } else {
                        let next_id = children
                            .iter()
                            .position(|c| node_local(c) == "numFmts")
                            .and_then(|i| {
                                if let XmlNode::Element { children: nf, .. } = &children[i] {
                                    nf.iter()
                                        .filter_map(|c| {
                                            node_attr_qname(c, "numId")
                                                .and_then(|v| v.parse::<u32>().ok())
                                        })
                                        .max()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(163)
                            .max(163)
                            + 1;
                        let node = XmlNode::Element {
                            name: mk_tag("numFmt", &prefix),
                            attributes: BTreeMap::from([
                                (TagName::local("numFmtId"), next_id.to_string()),
                                (TagName::local("formatCode"), fmt_esc),
                            ]),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        };
                        let _ = append_child(children, "numFmts", node);
                        num_fmt_id = Some(next_id as usize);
                    }
                }
                // fonts — A10: clone the existing font entry (the cell's
                // inherited fontId) and override only the supplied props on
                // the clone; with no existing entry (malformed fontId), fall
                // back to building from the supplied props alone.
                if font_color.is_some() || bold.is_some() || italic.is_some() {
                    let mut node = inherit_font
                        .parse::<usize>()
                        .ok()
                        .and_then(|fid| {
                            child_idx_static(children, "fonts").and_then(|fi| {
                                if let XmlNode::Element {
                                    children: fonts, ..
                                } = &children[fi]
                                {
                                    fonts.get(fid).cloned()
                                } else {
                                    None
                                }
                            })
                        })
                        .unwrap_or_else(|| XmlNode::Element {
                            name: mk_tag("font", &prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        });
                    if let XmlNode::Element { children: fc, .. } = &mut node {
                        if bold == Some(true) {
                            override_font_child(fc, "b", empty_elem("b", &prefix));
                        } else if bold == Some(false) {
                            remove_font_child(fc, "b");
                        }
                        if italic == Some(true) {
                            override_font_child(fc, "i", empty_elem("i", &prefix));
                        } else if italic == Some(false) {
                            remove_font_child(fc, "i");
                        }
                        if let Some(fcv) = font_color {
                            let color = XmlNode::Element {
                                name: mk_tag("color", &prefix),
                                attributes: BTreeMap::from([(TagName::local("rgb"), argb(fcv))]),
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            };
                            override_font_child(fc, "color", color);
                        }
                    }
                    zero_node_spans(&mut node);
                    font_id = Some(append_child(children, "fonts", node));
                }
                // fills
                if let Some(flc) = fill_color {
                    let node = XmlNode::Element {
                        name: mk_tag("fill", &prefix),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![XmlNode::Element {
                            name: mk_tag("patternFill", &prefix),
                            attributes: BTreeMap::from([(
                                TagName::local("patternType"),
                                "solid".to_string(),
                            )]),
                            namespaces: vec![],
                            children: vec![
                                XmlNode::Element {
                                    name: mk_tag("fgColor", &prefix),
                                    attributes: BTreeMap::from([(
                                        TagName::local("rgb"),
                                        argb(flc),
                                    )]),
                                    namespaces: vec![],
                                    children: vec![],
                                    span: ByteSpan {
                                        offset: 0,
                                        length: 0,
                                    },
                                },
                                empty_elem("bgColor", &prefix),
                            ],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        }],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    };
                    fill_id = Some(append_child(children, "fills", node));
                }
                // borders
                if border.is_some() {
                    let side = |tag: &str| XmlNode::Element {
                        name: mk_tag(tag, &prefix),
                        attributes: BTreeMap::from([(
                            TagName::local("style"),
                            escape_xml_attr(border.unwrap_or("thin")),
                        )]),
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    };
                    let node = XmlNode::Element {
                        name: mk_tag("border", &prefix),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![side("left"), side("right"), side("top"), side("bottom")],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    };
                    border_id = Some(append_child(children, "borders", node));
                }
                // fix collection counts
                for local in ["numFmts", "fonts", "fills", "borders", "cellXfs"] {
                    if let Some(i) = child_idx_static(children, local) {
                        if let XmlNode::Element {
                            attributes,
                            children: inner,
                            ..
                        } = &mut children[i]
                        {
                            set_attr(attributes, "count", inner.len().to_string());
                        }
                    }
                }
                // cellXfs entry — A10 merge: start from the existing xf's
                // attributes (xfId, apply*, pivotButton, quotePrefix, …),
                // override the four class ids with new-or-inherited values,
                // and mark apply*="1" only for the classes actually
                // overridden (inherited classes keep the existing flag).
                let mut xf_attrs = base_attrs;
                set_attr(
                    &mut xf_attrs,
                    "numFmtId",
                    num_fmt_id
                        .map(|id| id.to_string())
                        .unwrap_or(inherit_numfmt),
                );
                set_attr(
                    &mut xf_attrs,
                    "fontId",
                    font_id.map(|id| id.to_string()).unwrap_or(inherit_font),
                );
                set_attr(
                    &mut xf_attrs,
                    "fillId",
                    fill_id.map(|id| id.to_string()).unwrap_or(inherit_fill),
                );
                set_attr(
                    &mut xf_attrs,
                    "borderId",
                    border_id.map(|id| id.to_string()).unwrap_or(inherit_border),
                );
                set_attr(&mut xf_attrs, "xfId", inherit_xfid);
                for (flag, overridden) in [
                    ("applyNumberFormat", num_fmt_id.is_some()),
                    ("applyFont", font_id.is_some()),
                    ("applyFill", fill_id.is_some()),
                    ("applyBorder", border_id.is_some()),
                ] {
                    if overridden {
                        set_attr(&mut xf_attrs, flag, "1".to_string());
                    }
                }
                let xf = XmlNode::Element {
                    name: mk_tag("xf", &prefix),
                    attributes: xf_attrs,
                    namespaces: vec![],
                    children: xf_children,
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                };
                let xf_index = append_child(children, "cellXfs", xf);
                doc.mark_dirty();
                xf_index
            } else {
                return Err(Diagnostic::new(
                    "OOX-E-027",
                    Severity::Error,
                    "styles.xml root is not an element".to_string(),
                ));
            }
        };
        // --- worksheet cell s= attribute ------------------------------------
        sheet_prefix = root_prefix(
            &parts
                .get(sheet_uri)
                .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?
                .root,
        );
        let _ = sheet_prefix;
        let doc = parts
            .get_mut(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        let found = set_cell_style_attr(&mut doc.root, cell_ref, &xf_index.to_string());
        if !found {
            return Err(Diagnostic::new(
                "OOX-W-031",
                Severity::Warning,
                format!(
                    "SetCellStyle: cell {} not found on {} — style entry created but not applied",
                    cell_ref, sheet_uri
                ),
            ));
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_cell_style", &[sheet_uri, cell_ref], &xf_index).to_string())
    }

    /// AddTable: real xl/tables/tableN.xml part + sheet tableParts entry +
    /// relationship + [Content_Types] Override (W4 — previously an inline
    /// `<table>` element inside the sheet, which is not a ListObject).
    fn op_add_table(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        range: &str,
        table_name: &str,
        display_name: Option<&str>,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        let display = display_name.unwrap_or(table_name);
        // Next tableN part number.
        let next_n = self
            .package
            .parts
            .iter()
            .filter(|p| p.uri.starts_with("xl/tables/table") && p.uri.ends_with(".xml"))
            .filter_map(|p| {
                p.uri
                    .trim_start_matches("xl/tables/table")
                    .trim_end_matches(".xml")
                    .parse::<usize>()
                    .ok()
            })
            .max()
            .map(|m| m + 1)
            .unwrap_or(1);
        let table_part_uri = format!("xl/tables/table{}.xml", next_n);
        let rid = next_rid(self.package, sheet_uri, ctx);
        let table_id = next_n;

        // Column names from the header row of the range.
        let sheet_doc = parts
            .get(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        let columns = header_column_names(sheet_doc, &self.package, range);

        let table_xml = build_table_xml(table_id, table_name, display, range, &columns);
        ctx.new_parts.insert(
            table_part_uri.clone(),
            (TABLE_CONTENT_TYPE.to_string(), table_xml),
        );
        ctx.ct_add.push((
            format!("/{}", table_part_uri),
            TABLE_CONTENT_TYPE.to_string(),
        ));
        ctx.rels_add
            .entry(sheet_uri.to_string())
            .or_default()
            .push(RelsEntry {
                id: rid.clone(),
                rel_type: REL_TYPE_TABLE.to_string(),
                // relative from xl/worksheets/ to xl/tables/
                target: "../tables/table{}.xml"
                    .to_string()
                    .replace("{}", &next_n.to_string()),
                mode: None,
            });

        // tableParts entry in the sheet, schema-correct position (end, before extLst).
        let doc = parts
            .get_mut(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        let prefix = root_prefix(&doc.root);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let tp_idx = match children.iter().position(|c| node_local(c) == "tableParts") {
                Some(i) => i,
                None => {
                    let rank = rank_in(WORKSHEET_CHILD_ORDER, "tableParts");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKSHEET_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(
                        pos,
                        XmlNode::Element {
                            name: mk_tag("tableParts", &prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        },
                    );
                    pos
                }
            };
            if let XmlNode::Element {
                children: tp_children,
                attributes: tp_attrs,
                ..
            } = &mut children[tp_idx]
            {
                let mut r_attrs = BTreeMap::new();
                r_attrs.insert(TagName::local("r:id"), rid.clone());
                tp_children.push(XmlNode::Element {
                    name: mk_tag("tablePart", &prefix),
                    attributes: r_attrs,
                    namespaces: vec![Namespace {
                        prefix: "r".into(),
                        uri: REL_NS.into(),
                    }],
                    children: vec![],
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                });
                set_attr(tp_attrs, "count", tp_children.len().to_string());
            }
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_add_table", &["add_table", sheet_uri], &table_name).to_string())
    }

    /// RemoveTable: remove the tablePart entry, the relationship, the
    /// xl/tables/tableN.xml part and its content-type Override.
    fn op_remove_table(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        table_name: &str,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        let doc = parts
            .get_mut(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        // Which rels of this sheet point at a table part with that name?
        let rels = self
            .package
            .relationships
            .get(sheet_uri)
            .cloned()
            .unwrap_or_default();
        let mut removed_any = false;
        for rel in rels
            .iter()
            .filter(|r| r.relationship_type == REL_TYPE_TABLE)
        {
            let part_uri = resolve_part_uri(sheet_uri, &rel.target);
            let name_matches = self
                .package
                .parts
                .iter()
                .find(|p| p.uri == part_uri)
                .and_then(|p| parse_xml(&p.data).ok())
                .and_then(|d| node_attr_qname(&d.root, "name").cloned())
                .map(|n| n == table_name)
                .unwrap_or(false);
            if !name_matches {
                continue;
            }
            let rid = rel.id.clone();
            if let XmlNode::Element { children, .. } = &mut doc.root {
                if let Some(tp) = children.iter_mut().find(|c| node_local(c) == "tableParts") {
                    if let XmlNode::Element {
                        children: tpc,
                        attributes: tpa,
                        ..
                    } = tp
                    {
                        let before = tpc.len();
                        tpc.retain(|c| {
                            node_attr_qname(c, "r:id").map(|v| v.as_str()) != Some(rid.as_str())
                        });
                        set_attr(tpa, "count", tpc.len().to_string());
                        if tpc.len() != before {
                            removed_any = true;
                        }
                        if tpc.is_empty() {
                            // drop the empty container too
                            let idx = children.iter().position(|c| node_local(c) == "tableParts");
                            if let Some(i) = idx {
                                children.remove(i);
                            }
                        }
                    }
                }
            }
            ctx.rels_remove
                .entry(sheet_uri.to_string())
                .or_default()
                .push(rid);
            ctx.remove_parts.insert(part_uri.clone());
            ctx.ct_remove.push(format!("/{}", part_uri));
        }
        if removed_any {
            doc.mark_dirty();
            Ok(ElementId::derive("xlsx_remove_table", &[sheet_uri], &table_name).to_string())
        } else {
            Err(Diagnostic::new(
                "OOX-W-033",
                Severity::Warning,
                format!(
                    "RemoveTable: no table named '{}' on {}",
                    table_name, sheet_uri
                ),
            ))
        }
    }

    // -----------------------------------------------------------------------
    // W4: sheet-level / comment / formula structural ops
    // -----------------------------------------------------------------------

    /// AddSheet: fresh empty worksheet part + workbook rel + CT override +
    /// `<sheet>` entry at `position` (None = append) (W4).
    fn op_add_sheet(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_name: &str,
        position: Option<usize>,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for AddSheet".to_string(),
            )
        })?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "workbook root is not an element"));
        }
        let prefix = root_prefix(&doc.root);
        let next_n = next_free_part_number(self.package, ctx, "xl/worksheets/sheet", ".xml");
        let sheet_uri = format!("xl/worksheets/sheet{}.xml", next_n);
        let rid = next_rid(self.package, uri, ctx);
        let mut inserted = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            // Find or create the <sheets> container.
            let si = match children.iter().position(|c| node_local(c) == "sheets") {
                Some(i) => i,
                None => {
                    let rank = rank_in(WORKBOOK_CHILD_ORDER, "sheets");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKBOOK_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(pos, empty_elem("sheets", &prefix));
                    pos
                }
            };
            if let XmlNode::Element {
                children: sheets, ..
            } = &mut children[si]
            {
                let next_id = sheets
                    .iter()
                    .filter_map(|c| {
                        node_attr_qname(c, "sheetId").and_then(|v| v.parse::<usize>().ok())
                    })
                    .max()
                    .unwrap_or(0)
                    + 1;
                // position was range-checked by the caller; clamp defensively.
                let pos = position.unwrap_or(sheets.len()).min(sheets.len());
                let mut attrs = BTreeMap::new();
                attrs.insert(TagName::local("name"), escape_xml_attr(sheet_name));
                attrs.insert(TagName::local("sheetId"), next_id.to_string());
                attrs.insert(TagName::local("r:id"), escape_xml_attr(&rid));
                sheets.insert(
                    pos,
                    XmlNode::Element {
                        name: mk_tag("sheet", &prefix),
                        attributes: attrs,
                        namespaces: vec![Namespace {
                            prefix: "r".into(),
                            uri: REL_NS.into(),
                        }],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 5,
                        },
                    },
                );
                inserted = true;
            }
        }
        if !inserted {
            return Err(unsupported_sheet(
                uri,
                "workbook <sheets> container missing",
            ));
        }
        doc.mark_dirty();
        ctx.rels_add
            .entry(uri.to_string())
            .or_default()
            .push(RelsEntry {
                id: rid,
                rel_type: REL_TYPE_WORKSHEET.to_string(),
                // relative from xl/ to xl/worksheets/
                target: format!("worksheets/sheet{}.xml", next_n),
                mode: None,
            });
        ctx.new_parts.insert(
            sheet_uri.clone(),
            (
                WORKSHEET_CONTENT_TYPE.to_string(),
                build_empty_worksheet_xml(),
            ),
        );
        ctx.ct_add.push((
            format!("/{}", sheet_uri),
            WORKSHEET_CONTENT_TYPE.to_string(),
        ));
        Ok(
            ElementId::derive("xlsx_add_sheet", &["add_sheet"], &sheet_name.to_string())
                .to_string(),
        )
    }

    /// DeleteSheet: drop the `<sheet>` entry, every workbook relationship
    /// targeting the part, the worksheet part (+ owned .rels, handled by the
    /// write() remove_parts pass) and its content-type override (W4).
    fn op_delete_sheet(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_name: &str,
        sheet_uri: &str,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for DeleteSheet".to_string(),
            )
        })?;
        let mut removed = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if let Some(si) = children.iter().position(|c| node_local(c) == "sheets") {
                if let XmlNode::Element {
                    children: sheets, ..
                } = &mut children[si]
                {
                    let idx = sheets
                        .iter()
                        .position(|c| {
                            node_attr_qname(c, "name").map(|v| v.as_str()) == Some(sheet_name)
                        })
                        .or_else(|| {
                            sheets.iter().position(|c| {
                                node_attr_qname(c, "name")
                                    .map(|v| v.eq_ignore_ascii_case(sheet_name))
                                    .unwrap_or(false)
                            })
                        });
                    if let Some(i) = idx {
                        sheets.remove(i);
                        removed = true;
                    }
                }
            }
        }
        if !removed {
            return Err(Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                format!(
                    "DeleteSheet: <sheet name='{}'> not found in workbook.xml",
                    sheet_name
                ),
            ));
        }
        doc.mark_dirty();
        // Drop every workbook rel targeting this sheet (normally exactly one;
        // scanning the package rels is more robust than trusting the entry's
        // r:id attribute).
        let wb_rels = self
            .package
            .relationships
            .get(uri)
            .cloned()
            .unwrap_or_default();
        for rel in wb_rels
            .iter()
            .filter(|r| resolve_part_uri(uri, &r.target) == sheet_uri)
        {
            ctx.rels_remove
                .entry(uri.to_string())
                .or_default()
                .push(rel.id.clone());
        }
        // Also drop any rel this batch queued for the sheet (add+delete in
        // one batch must not leave a dangling target).
        if let Some(queued) = ctx.rels_add.get_mut(uri) {
            queued.retain(|r| resolve_part_uri(uri, &r.target) != sheet_uri);
        }
        ctx.remove_parts.insert(sheet_uri.to_string());
        ctx.ct_remove.push(format!("/{}", sheet_uri));
        Ok(ElementId::derive(
            "xlsx_delete_sheet",
            &["delete_sheet"],
            &sheet_name.to_string(),
        )
        .to_string())
    }

    /// RenameSheet: rewrite the `<sheet name>` attribute only — formula and
    /// defined-name references in other sheets are NOT rewritten (v1
    /// limitation, documented on the PatchOp variant) (W4).
    fn op_rename_sheet(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_name: &str,
        new_name: &str,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for RenameSheet".to_string(),
            )
        })?;
        let mut renamed = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if let Some(si) = children.iter().position(|c| node_local(c) == "sheets") {
                if let XmlNode::Element {
                    children: sheets, ..
                } = &mut children[si]
                {
                    let idx = sheets
                        .iter()
                        .position(|c| {
                            node_attr_qname(c, "name").map(|v| v.as_str()) == Some(sheet_name)
                        })
                        .or_else(|| {
                            sheets.iter().position(|c| {
                                node_attr_qname(c, "name")
                                    .map(|v| v.eq_ignore_ascii_case(sheet_name))
                                    .unwrap_or(false)
                            })
                        });
                    if let Some(i) = idx {
                        if let XmlNode::Element { attributes, .. } = &mut sheets[i] {
                            set_attr(attributes, "name", escape_xml_attr(new_name));
                            renamed = true;
                        }
                    }
                }
            }
        }
        if !renamed {
            return Err(Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                format!(
                    "Sheet '{}' not found in workbook — no mutation applied",
                    sheet_name
                ),
            ));
        }
        doc.mark_dirty();
        Ok(ElementId::derive(
            "xlsx_rename_sheet",
            &["rename_sheet", sheet_name],
            &new_name.to_string(),
        )
        .to_string())
    }

    /// ReorderSheet: move the `<sheet>` entry to `position` (0-based; remove
    /// then insert — standard move semantics) inside `<sheets>` (W4).
    fn op_reorder_sheet(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_name: &str,
        position: usize,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for ReorderSheet".to_string(),
            )
        })?;
        let mut moved = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if let Some(si) = children.iter().position(|c| node_local(c) == "sheets") {
                if let XmlNode::Element {
                    children: sheets, ..
                } = &mut children[si]
                {
                    let idx = sheets
                        .iter()
                        .position(|c| {
                            node_attr_qname(c, "name").map(|v| v.as_str()) == Some(sheet_name)
                        })
                        .or_else(|| {
                            sheets.iter().position(|c| {
                                node_attr_qname(c, "name")
                                    .map(|v| v.eq_ignore_ascii_case(sheet_name))
                                    .unwrap_or(false)
                            })
                        });
                    if let Some(i) = idx {
                        let node = sheets.remove(i);
                        let pos = position.min(sheets.len());
                        sheets.insert(pos, node);
                        moved = true;
                    }
                }
            }
        }
        if !moved {
            return Err(Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                format!(
                    "Sheet '{}' not found in workbook — no mutation applied",
                    sheet_name
                ),
            ));
        }
        doc.mark_dirty();
        Ok(ElementId::derive(
            "xlsx_reorder_sheet",
            &["reorder_sheet", sheet_name],
            &position.to_string(),
        )
        .to_string())
    }

    /// CopySheet: duplicate a worksheet — copy the part bytes to a fresh
    /// xl/worksheets/sheetN.xml, clone only EXTERNAL relationships with fresh
    /// r:ids (remapping r:id refs in the copy), add the CT override, the
    /// workbook rel and a trailing `<sheet>` entry (W4). Internal
    /// (non-external) sheet rels are refused: v1 does not clone internal
    /// sheet parts (tables, comments, drawings, ...).
    fn op_copy_sheet(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        new_name: &str,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        // Source part bytes (the package's copy — in-batch mutations of the
        // source sheet are not carried into the duplicate; v1 limitation).
        let data = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?
            .data
            .clone();
        // Refuse internal rels (W4 v1): only external rels are cloned.
        let rels = self
            .package
            .relationships
            .get(sheet_uri)
            .cloned()
            .unwrap_or_default();
        let internal: Vec<String> = rels
            .iter()
            .filter(|r| !r.is_external())
            .map(|r| r.id.clone())
            .collect();
        if !internal.is_empty() {
            return Err(Diagnostic::new(
                "OOX-E-047",
                Severity::Error,
                format!(
                    "CopySheet: source sheet '{}' has {} internal relationship(s) ({:?}) — v1 clones external rels only",
                    sheet_uri,
                    internal.len(),
                    internal
                ),
            ));
        }
        // Fresh part URI + cloned external rels with fresh r:ids.
        let next_n = next_free_part_number(self.package, ctx, "xl/worksheets/sheet", ".xml");
        let new_uri = format!("xl/worksheets/sheet{}.xml", next_n);
        let mut rid_map: Vec<(String, String)> = Vec::new();
        for r in rels.iter().filter(|r| r.is_external()) {
            let new_rid = next_rid(self.package, &new_uri, ctx);
            rid_map.push((r.id.clone(), new_rid.clone()));
            ctx.rels_add
                .entry(new_uri.clone())
                .or_default()
                .push(RelsEntry {
                    id: new_rid,
                    rel_type: r.relationship_type.clone(),
                    target: r.target.clone(),
                    mode: r.target_mode.clone(),
                });
        }
        // Remap r:id refs in the copied sheet when ids shifted.
        let mut data = data;
        if rid_map.iter().any(|(o, n)| o != n) {
            if let Ok(mut cdoc) = parse_xml(&data) {
                remap_rids(&mut cdoc.root, &rid_map);
                cdoc.mark_dirty();
                data = cdoc.to_bytes();
            }
        }
        // Workbook <sheet> entry (appended) + rel + CT override.
        let uri = "xl/workbook.xml";
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for CopySheet".to_string(),
            )
        })?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "workbook root is not an element"));
        }
        let prefix = root_prefix(&doc.root);
        let rid = next_rid(self.package, uri, ctx);
        let mut inserted = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let si = match children.iter().position(|c| node_local(c) == "sheets") {
                Some(i) => i,
                None => {
                    let rank = rank_in(WORKBOOK_CHILD_ORDER, "sheets");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKBOOK_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(pos, empty_elem("sheets", &prefix));
                    pos
                }
            };
            if let XmlNode::Element {
                children: sheets, ..
            } = &mut children[si]
            {
                let next_id = sheets
                    .iter()
                    .filter_map(|c| {
                        node_attr_qname(c, "sheetId").and_then(|v| v.parse::<usize>().ok())
                    })
                    .max()
                    .unwrap_or(0)
                    + 1;
                let mut attrs = BTreeMap::new();
                attrs.insert(TagName::local("name"), escape_xml_attr(new_name));
                attrs.insert(TagName::local("sheetId"), next_id.to_string());
                attrs.insert(TagName::local("r:id"), escape_xml_attr(&rid));
                sheets.push(XmlNode::Element {
                    name: mk_tag("sheet", &prefix),
                    attributes: attrs,
                    namespaces: vec![Namespace {
                        prefix: "r".into(),
                        uri: REL_NS.into(),
                    }],
                    children: vec![],
                    span: ByteSpan {
                        offset: 0,
                        length: 5,
                    },
                });
                inserted = true;
            }
        }
        if !inserted {
            return Err(unsupported_sheet(
                uri,
                "workbook <sheets> container missing",
            ));
        }
        doc.mark_dirty();
        ctx.new_parts
            .insert(new_uri.clone(), (WORKSHEET_CONTENT_TYPE.to_string(), data));
        ctx.ct_add
            .push((format!("/{}", new_uri), WORKSHEET_CONTENT_TYPE.to_string()));
        ctx.rels_add
            .entry(uri.to_string())
            .or_default()
            .push(RelsEntry {
                id: rid,
                rel_type: REL_TYPE_WORKSHEET.to_string(),
                target: format!("worksheets/sheet{}.xml", next_n),
                mode: None,
            });
        Ok(ElementId::derive(
            "xlsx_copy_sheet",
            &["copy_sheet", sheet_uri],
            &new_name.to_string(),
        )
        .to_string())
    }

    /// SetWorkbookProtection: `<workbookProtection .../>` in xl/workbook.xml
    /// at its schema position (W4). Lock flags (`lockStructure`/`lockWindows`)
    /// are spec attributes of CT_WorkbookProtection and are written as-is.
    ///
    /// A `password` operand is REFUSED (OOX-E-087, audit V6): CT_WorkbookProtection
    /// has NO plaintext `password` attribute — the legacy raw-password attribute
    /// exists only on CT_SheetProtection (the sheet-protection path keeps writing
    /// it legally). Emitting `password=` on `<workbookProtection>` makes the whole
    /// workbook unloadable in openpyxl, and a spec-conformant workbook password
    /// requires the hash form (SHA-512 + salt + spin count), which is not
    /// implemented. Refusing is the only honest option: never write non-spec XML,
    /// never apply protection that implies an unstored password (INV-2).
    fn op_set_workbook_protection(
        &self,
        wb_parts: &mut BTreeMap<String, XmlDocument>,
        password: &Option<String>,
        protect_structure: &Option<bool>,
        protect_windows: &Option<bool>,
    ) -> Result<String, Diagnostic> {
        let uri = "xl/workbook.xml";
        if password.is_some() {
            return Err(Diagnostic::new(
                "OOX-E-087",
                Severity::Error,
                "set_workbook_protection: password supplied but workbook password \
                 hashing is not implemented — refusing to write a non-spec `password` \
                 attribute (CT_WorkbookProtection has none) or apply protection that \
                 implies an unstored password"
                    .to_string(),
            ));
        }
        let doc = wb_parts.get_mut(uri).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-027",
                Severity::Error,
                "workbook.xml not found for SetWorkbookProtection".to_string(),
            )
        })?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "workbook root is not an element"));
        }
        let prefix = root_prefix(&doc.root);
        let mut attrs = BTreeMap::new();
        if let Some(ps) = protect_structure {
            attrs.insert(
                TagName::local("lockStructure"),
                if *ps { "1" } else { "0" }.to_string(),
            );
        }
        if let Some(pw) = protect_windows {
            attrs.insert(
                TagName::local("lockWindows"),
                if *pw { "1" } else { "0" }.to_string(),
            );
        }
        let node = XmlNode::Element {
            name: mk_tag("workbookProtection", &prefix),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 18,
            },
        };
        if let XmlNode::Element { children, .. } = &mut doc.root {
            // Singular element: replace any existing workbookProtection and
            // insert at the CT_Workbook schema position.
            insert_ordered_children(children, WORKBOOK_CHILD_ORDER, node, true);
        }
        doc.mark_dirty();
        Ok(ElementId::derive(
            "xlsx_wb_protection",
            &["workbook_protection"],
            &"applied".to_string(),
        )
        .to_string())
    }

    /// SetCellComment: create-or-replace a cell comment in the worksheet's
    /// comments part — reusing an existing comments rel/part when present,
    /// else creating xl/commentsN.xml (next free N) + worksheet rel + CT
    /// override (W4). No VML legacyDrawing is written (documented limitation:
    /// the Excel UI needs it for display; openpyxl and stichos read-back do
    /// not).
    fn op_set_cell_comment(
        &self,
        sheet_uri: &str,
        cell_ref: &str,
        text: &str,
        author: Option<&str>,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        // 1. Resolve the comments part for this sheet (batch reuse first).
        let rels = self
            .package
            .relationships
            .get(sheet_uri)
            .cloned()
            .unwrap_or_default();
        let existing_rel = rels
            .iter()
            .find(|r| r.relationship_type.ends_with("/comments"));
        let comments_uri = if let Some(mapped) = ctx.sheet_comments.get(sheet_uri) {
            mapped.clone()
        } else if let Some(rel) = existing_rel {
            resolve_part_uri(sheet_uri, &rel.target)
        } else {
            let next_n = next_free_part_number(self.package, ctx, "xl/comments", ".xml");
            format!("xl/comments{}.xml", next_n)
        };
        let part_in_package = self.package.parts.iter().any(|p| p.uri == comments_uri);
        // 2. Parse the existing part (package or this batch) or start fresh.
        let existing_bytes = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == comments_uri)
            .map(|p| p.data.clone())
            .or_else(|| ctx.new_parts.get(&comments_uri).map(|(_, d)| d.clone()));
        let mut doc = match existing_bytes {
            Some(b) => parse_xml(&b).map_err(|e| {
                Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!(
                        "Failed to parse comments part {}: {}",
                        comments_uri,
                        e.first()
                            .map(|d| d.message.as_str())
                            .unwrap_or("parse error")
                    ),
                )
            })?,
            None => {
                let skeleton = format!(
                    "{}<comments xmlns=\"{}\"><authors/><commentList/></comments>",
                    XML_PROLOG, SS_NS
                );
                parse_xml(skeleton.as_bytes()).map_err(|e| {
                    Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("comments skeleton failed to parse: {:?}", e),
                    )
                })?
            }
        };
        // 3. Resolve the author (default "stichos") → authorId index.
        let author_name = author.unwrap_or("stichos");
        let author_id = comments_author_id(&mut doc, author_name);
        // 4. Replace-or-append the <comment ref="..."> entry. W4: comments
        //    live in a <commentList> container — the shape openpyxl and
        //    LibreOffice both read and write (a bare-<comment> part is
        //    migrated into the container on write; openpyxl's reader crashes
        //    on bare-<comment> parts).
        let c_prefix = root_prefix(&doc.root);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if !children.iter().any(|c| node_local(c) == "commentList") {
                let mut bare: Vec<XmlNode> = Vec::new();
                let mut kept: Vec<XmlNode> = Vec::new();
                for c in children.drain(..) {
                    if node_local(&c) == "comment" {
                        bare.push(c);
                    } else {
                        kept.push(c);
                    }
                }
                *children = kept;
                let pos = match children.iter().position(|c| node_local(c) == "authors") {
                    Some(i) => i + 1,
                    None => 0,
                };
                children.insert(
                    pos,
                    XmlNode::Element {
                        name: mk_tag("commentList", &c_prefix),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: bare,
                        span: ByteSpan {
                            offset: 0,
                            length: 11,
                        },
                    },
                );
            }
        }
        let list_idx = {
            let children = match &mut doc.root {
                XmlNode::Element { children, .. } => children,
                _ => {
                    return Err(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        "comments root is not an element".to_string(),
                    ))
                }
            };
            match children.iter().position(|c| node_local(c) == "commentList") {
                Some(i) => i,
                None => {
                    return Err(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        "comments part has no <commentList> container".to_string(),
                    ))
                }
            }
        };
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let list = &mut children[list_idx];
            let list_children = match list {
                XmlNode::Element { children, .. } => children,
                _ => {
                    return Err(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        "commentList is not an element".to_string(),
                    ))
                }
            };
            let idx = list_children
                .iter()
                .position(|c| {
                    node_local(c) == "comment"
                        && node_attr_qname(c, "ref").map(|v| v.as_str()) == Some(cell_ref)
                })
                .or_else(|| {
                    list_children.iter().position(|c| {
                        node_local(c) == "comment"
                            && node_attr_qname(c, "ref")
                                .map(|v| v.eq_ignore_ascii_case(cell_ref))
                                .unwrap_or(false)
                    })
                });
            match idx {
                Some(i) => {
                    if let XmlNode::Element {
                        attributes,
                        children: cc,
                        ..
                    } = &mut list_children[i]
                    {
                        // Replace the text; keep the author unless one was given.
                        cc.clear();
                        cc.push(comment_text_element(&c_prefix, text));
                        if author.is_some() {
                            set_attr(attributes, "authorId", author_id.to_string());
                        }
                    }
                }
                None => {
                    let mut attrs = BTreeMap::new();
                    attrs.insert(TagName::local("ref"), escape_xml_attr(cell_ref));
                    attrs.insert(TagName::local("authorId"), author_id.to_string());
                    list_children.push(XmlNode::Element {
                        name: mk_tag("comment", &c_prefix),
                        attributes: attrs,
                        namespaces: vec![],
                        children: vec![comment_text_element(&c_prefix, text)],
                        span: ByteSpan {
                            offset: 0,
                            length: 7,
                        },
                    });
                }
            }
        }
        doc.mark_dirty();
        // 5. Emit the part + package-level effects for a fresh comments part.
        let bytes = doc.to_bytes();
        ctx.new_parts.insert(
            comments_uri.clone(),
            (COMMENTS_CONTENT_TYPE.to_string(), bytes),
        );
        if !part_in_package {
            let part_name = format!("/{}", comments_uri);
            if !ctx.ct_add.iter().any(|(pn, _)| *pn == part_name) {
                ctx.ct_add
                    .push((part_name, COMMENTS_CONTENT_TYPE.to_string()));
            }
        }
        let rel_queued = ctx
            .rels_add
            .get(sheet_uri)
            .map(|v| {
                v.iter()
                    .any(|r| r.rel_type == REL_TYPE_COMMENTS || r.rel_type.ends_with("/comments"))
            })
            .unwrap_or(false);
        if existing_rel.is_none() && !rel_queued {
            let rid = next_rid(self.package, sheet_uri, ctx);
            let file_name = comments_uri.rsplit('/').next().unwrap_or(&comments_uri);
            ctx.rels_add
                .entry(sheet_uri.to_string())
                .or_default()
                .push(RelsEntry {
                    id: rid,
                    rel_type: REL_TYPE_COMMENTS.to_string(),
                    // relative from xl/worksheets/ to xl/
                    target: format!("../{}", file_name),
                    mode: None,
                });
        }
        ctx.sheet_comments
            .insert(sheet_uri.to_string(), comments_uri.clone());
        Ok(ElementId::derive(
            "xlsx_cell_comment",
            &["cell_comment", sheet_uri, cell_ref],
            &"applied".to_string(),
        )
        .to_string())
    }

    /// A2 (audit V1): SetCellValue on a shared-string (`t="s"`) cell — the
    /// multi-part half of the route that `route_set_cell_value` defers
    /// (the span-mutation pass cannot emit a second part).
    ///
    /// Approach (a), Excel-native: append a new `<si><t>…</t></si>` to
    /// `xl/sharedStrings.xml` (bumping `uniqueCount`; `count` counts
    /// `t="s"` cell REFERENCES and repointing one cell does not change it,
    /// so it is left alone), then repoint the cell's `<v>` to the new index.
    /// Always appends — no dedup against existing `<si>` text: a rich `<si>`
    /// with equal concatenated text must not silently adopt the cell, and
    /// always-append keeps the count/uniqueCount semantics trivially right.
    /// The SST doc accumulates in `ctx.sst` across the batch so two ops never
    /// claim the same index.
    ///
    /// Returns `Ok(None)` when the op's first targetable cell is NOT a
    /// shared-string cell — the span-mutation pass owns those (the mirror of
    /// `route_set_cell_value`'s part order keeps the two passes in lockstep).
    /// Refuses with OOX-E-083 when the workbook is genuinely broken: the cell
    /// says `t="s"` but `xl/sharedStrings.xml` is absent or unparseable
    /// (the residual case A1's OOX-E-082 refusal covered; the code stays
    /// registered — contracts are additive-only — but is no longer emitted).
    fn op_set_cell_value_shared(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut StructuralCtx,
        uri: &str,
        cell: &ElementId,
        value: &str,
    ) -> Result<Option<String>, Diagnostic> {
        // The SST must exist and parse — a `t="s"` cell without one is a
        // broken workbook; refusing is the honest outcome (INV-2).  The doc
        // is parsed once per batch (ctx.sst) so consecutive ops append at
        // distinct indices.
        let ss_part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == SST_PART_URI)
            .ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-083",
                    Severity::Error,
                    format!(
                        "set_cell_value: cell '{}' is a shared-string (t=\"s\") cell but the workbook has no {} part — refusing",
                        cell.as_str(),
                        SST_PART_URI
                    ),
                )
            })?;
        if ctx.sst.is_none() {
            let parsed = parse_xml(&ss_part.data).map_err(|e| {
                Diagnostic::new(
                    "OOX-E-083",
                    Severity::Error,
                    format!(
                        "set_cell_value: cell '{}' is a shared-string (t=\"s\") cell but {} failed to parse: {} — refusing",
                        cell.as_str(),
                        SST_PART_URI,
                        e.first()
                            .map(|d| d.message.as_str())
                            .unwrap_or("parse error")
                    ),
                )
            })?;
            ctx.sst = Some(parsed);
        }
        let sst = ctx.sst.as_mut().expect("sst populated above");
        if !matches!(sst.root, XmlNode::Element { .. }) {
            return Err(Diagnostic::new(
                "OOX-E-083",
                Severity::Error,
                format!(
                    "set_cell_value: cell '{}' is a shared-string (t=\"s\") cell but {} root is not an element — refusing",
                    cell.as_str(),
                    SST_PART_URI
                ),
            ));
        }
        let sst_prefix = root_prefix(&sst.root);
        let new_index = match &sst.root {
            XmlNode::Element { children, .. } => {
                children.iter().filter(|c| node_local(c) == "si").count()
            }
            _ => unreachable!("root element checked above"),
        };
        // <si><t>value</t></si> — escaped; xml:space="preserve" when the
        // value carries leading/trailing whitespace (Excel's own encoding).
        let mut t_attrs = BTreeMap::new();
        if !value.is_empty()
            && (value.starts_with(char::is_whitespace) || value.ends_with(char::is_whitespace))
        {
            set_attr(&mut t_attrs, "xml:space", "preserve".to_string());
        }
        let si = XmlNode::Element {
            name: mk_tag("si", &sst_prefix),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: vec![XmlNode::Element {
                name: mk_tag("t", &sst_prefix),
                attributes: t_attrs,
                namespaces: vec![],
                children: vec![XmlNode::Text {
                    text: escape_xml_text(value),
                    span: ByteSpan {
                        offset: 0,
                        length: value.len(),
                    },
                }],
                span: ByteSpan {
                    offset: 0,
                    length: 3,
                },
            }],
            span: ByteSpan {
                offset: 0,
                length: 5,
            },
        };
        if let XmlNode::Element {
            children,
            attributes,
            ..
        } = &mut sst.root
        {
            children.push(si);
            // uniqueCount tracks the <si> count; `count` tracks t="s" cell
            // references — unchanged by a repoint, so it is left alone.
            if attributes.iter().any(|(k, _)| k.qname() == "uniqueCount") {
                set_attr(attributes, "uniqueCount", (new_index + 1).to_string());
            }
        }
        // Repoint the cell's <v> to the new index (t="s" stays).
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !set_shared_string_cell_v(&mut doc.root, cell, new_index) {
            return Err(Diagnostic::new(
                "OOX-E-083",
                Severity::Error,
                format!(
                    "set_cell_value: shared-string cell '{}' vanished from {} between passes — refusing",
                    cell.as_str(),
                    uri
                ),
            ));
        }
        doc.mark_dirty();
        Ok(Some(
            ElementId::derive(
                "xlsx_set_cell_value",
                &[SST_PART_URI, uri, cell.as_str()],
                &value.to_string(),
            )
            .to_string(),
        ))
    }

    /// A2/A3: the structural SetCellValue handler — the exact mirror of
    /// `route_set_cell_value`'s iteration.  It re-classifies the target cell
    /// exactly as the routing pass did and applies the decision the routing
    /// pass deferred (`SharedString` → SST append, `ConvertToInlineStr` →
    /// inlineStr conversion).  When the first part carrying the cell yields
    /// `ReplaceText`/`RefuseFormula` (or no cell matches — the route already
    /// refused with OOX-E-081), the op belongs to the span-mutation pass or
    /// the refusal path and this is a no-op.
    fn op_set_cell_value_deferred(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut StructuralCtx,
        cell: &ElementId,
        value: &str,
    ) -> Result<Option<String>, Diagnostic> {
        // Classify under an immutable borrow; the owned result releases it
        // before the mutable dispatch below.
        let target: Option<(String, CellValueDecision)> = parts.iter().find_map(|(uri, doc)| {
            classify_cell_value(&doc.root, cell, value).map(|decision| (uri.clone(), decision))
        });
        match target {
            Some((uri, CellValueDecision::SharedString)) => {
                self.op_set_cell_value_shared(parts, ctx, &uri, cell, value)
            }
            Some((uri, CellValueDecision::ConvertToInlineStr)) => {
                self.op_convert_cell_to_inline_str(parts, &uri, cell, value)
            }
            // ReplaceText / RefuseFormula are owned by the span pass or the
            // refusal path; None means no cell matched.
            Some((_, _)) | None => Ok(None),
        }
    }

    /// A3: convert a cell whose current type cannot hold `value` (numeric /
    /// boolean / error / unknown-`t`) to `t="inlineStr"` with `<is><t>…</t></is>`.
    /// This is the loadable alternative to splicing a literal into a typed
    /// `<v>` (which would leave the cell unloadable — the audit-V1 corruption
    /// class).  The cell's `r`/`s` attributes are preserved; any `<v>`/`<is>`
    /// children are replaced.  inlineStr needs no sharedStrings part, so the
    /// conversion works on every workbook (openpyxl-authored files carry none).
    fn op_convert_cell_to_inline_str(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        cell: &ElementId,
        value: &str,
    ) -> Result<Option<String>, Diagnostic> {
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        if !convert_cell_to_inline_str(&mut doc.root, cell, value) {
            return Err(Diagnostic::new(
                "OOX-E-081",
                Severity::Error,
                format!(
                    "set_cell_value: cell '{}' vanished from {} between passes — refusing",
                    cell.as_str(),
                    uri
                ),
            ));
        }
        doc.mark_dirty();
        Ok(Some(
            ElementId::derive(
                "xlsx_set_cell_value_inline",
                &[uri, cell.as_str()],
                &value.to_string(),
            )
            .to_string(),
        ))
    }

    /// A5: the structural SetCellRich handler — the exact mirror of
    /// `op_set_cell_value_deferred`.  It re-classifies the target cell exactly
    /// as the routing pass did and applies the deferred `WriteInlineRich`
    /// decision (the cell becomes `t="inlineStr"` with ONE rich `<is>`).
    /// `RefuseFormula` / no-cell outcomes belong to the routing pass's refusal
    /// path (it already refused the batch), so this is a no-op for them.
    fn op_set_cell_rich_deferred(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        cell: &ElementId,
        runs: &[gp_core::ir::CellRun],
    ) -> Result<Option<String>, Diagnostic> {
        // Classify under an immutable borrow; the owned result releases it
        // before the mutable dispatch below.
        let target: Option<(String, CellRichDecision)> = parts.iter().find_map(|(uri, doc)| {
            classify_cell_rich(&doc.root, cell).map(|decision| (uri.clone(), decision))
        });
        match target {
            Some((uri, CellRichDecision::WriteInlineRich)) => {
                self.op_convert_cell_to_inline_rich(parts, &uri, cell, runs)
            }
            // RefuseFormula / no cell: owned by the routing pass's refusal path.
            Some((_, _)) | None => Ok(None),
        }
    }

    /// A5: rewrite a cell as `t="inlineStr"` holding ONE rich `<is>` with the
    /// op's runs.  The `r`/`s` attributes are preserved; any `<v>`/`<is>`
    /// children are REPLACED — never appended to (the audit-V5 defect: the
    /// pre-A5 route appended a second `<is>`, producing schema-invalid output
    /// whose OLD value openpyxl still read).  inlineStr needs no
    /// sharedStrings part, so the conversion works on every workbook —
    /// including `t="s"` targets, whose SST entry is left orphaned (harmless:
    /// SST entries need not be referenced).
    fn op_convert_cell_to_inline_rich(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        cell: &ElementId,
        runs: &[gp_core::ir::CellRun],
    ) -> Result<Option<String>, Diagnostic> {
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        if !convert_cell_to_inline_rich(&mut doc.root, cell, runs) {
            return Err(Diagnostic::new(
                "OOX-E-081",
                Severity::Error,
                format!(
                    "set_cell_rich: cell '{}' vanished from {} between passes — refusing",
                    cell.as_str(),
                    uri
                ),
            ));
        }
        doc.mark_dirty();
        Ok(Some(
            ElementId::derive("xlsx_set_cell_rich", &[uri, cell.as_str()], &runs).to_string(),
        ))
    }

    /// WriteFormula: store a formula on a cell WITHOUT evaluating it — strip
    /// the leading `=`, remove cached `<v>`/`<is>` and the `t` attribute,
    /// de-share a shared `<f>` (strip t/si/ref), and create the row/cell in
    /// schema order when absent (W4).
    fn op_write_formula(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        cell_ref: &str,
        formula: &str,
    ) -> Result<String, Diagnostic> {
        let (_col, row) = parse_a1_ref(cell_ref).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-049",
                Severity::Error,
                format!(
                    "WriteFormula: '{}' is not a valid A1-style cell reference",
                    cell_ref
                ),
            )
        })?;
        // OOXML stores formulas without a leading '='.
        let f = formula.strip_prefix('=').unwrap_or(formula);
        let doc = parts
            .get_mut(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(
                sheet_uri,
                "worksheet root is not an element",
            ));
        }
        let prefix = root_prefix(&doc.root);
        let r_attr = row.to_string();
        let mut done = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            // Find or create <sheetData>.
            let sd_idx = match children.iter().position(|c| node_local(c) == "sheetData") {
                Some(i) => i,
                None => {
                    let rank = rank_in(WORKSHEET_CHILD_ORDER, "sheetData");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKSHEET_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    children.insert(pos, empty_elem("sheetData", &prefix));
                    pos
                }
            };
            if let XmlNode::Element { children: rows, .. } = &mut children[sd_idx] {
                // Find or create the <row r="N"> (rows ascending by r).
                let row_idx = match rows.iter().position(|c| {
                    node_local(c) == "row"
                        && node_attr_qname(c, "r").map(|v| v.as_str()) == Some(r_attr.as_str())
                }) {
                    Some(i) => i,
                    None => {
                        let mut row_node = empty_elem("row", &prefix);
                        if let XmlNode::Element { attributes, .. } = &mut row_node {
                            set_attr(attributes, "r", r_attr.clone());
                        }
                        rows.push(row_node);
                        rows.sort_by_key(|c| {
                            node_attr_qname(c, "r")
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(usize::MAX)
                        });
                        rows.iter()
                            .position(|c| {
                                node_local(c) == "row"
                                    && node_attr_qname(c, "r").map(|v| v.as_str())
                                        == Some(r_attr.as_str())
                            })
                            .expect("row just inserted")
                    }
                };
                if let XmlNode::Element {
                    children: cells, ..
                } = &mut rows[row_idx]
                {
                    // Find or create the <c r="REF"> (cells ascending by column).
                    let cell_idx = match cells.iter().position(|c| {
                        node_local(c) == "c"
                            && node_attr_qname(c, "r").map(|v| v.as_str()) == Some(cell_ref)
                    }) {
                        Some(i) => i,
                        None => {
                            let mut cell_node = empty_elem("c", &prefix);
                            if let XmlNode::Element { attributes, .. } = &mut cell_node {
                                set_attr(attributes, "r", cell_ref.to_string());
                            }
                            cells.push(cell_node);
                            cells.sort_by_key(|c| {
                                node_attr_qname(c, "r")
                                    .and_then(|v| cell_col(v))
                                    .unwrap_or(usize::MAX)
                            });
                            cells
                                .iter()
                                .position(|c| {
                                    node_local(c) == "c"
                                        && node_attr_qname(c, "r").map(|v| v.as_str())
                                            == Some(cell_ref)
                                })
                                .expect("cell just inserted")
                        }
                    };
                    if let XmlNode::Element {
                        attributes,
                        children: cc,
                        ..
                    } = &mut cells[cell_idx]
                    {
                        // A formula cell with no cached value carries neither
                        // a <v>/<is> nor a t attribute.
                        remove_attr_qname(attributes, "t");
                        cc.retain(|c| {
                            let l = node_local(c);
                            l != "v" && l != "is"
                        });
                        // Replace the existing <f> (fresh node: any shared
                        // t/si/ref attributes are gone) or insert one first —
                        // CT_Cell order is f, v, is.
                        let f_idx = cc.iter().position(|c| node_local(c) == "f");
                        let f_node = formula_f_element(&prefix, f);
                        match f_idx {
                            Some(i) => cc[i] = f_node,
                            None => cc.insert(0, f_node),
                        }
                        done = true;
                    }
                }
            }
        }
        if !done {
            return Err(unsupported_sheet(
                sheet_uri,
                "sheetData manipulation failed",
            ));
        }
        doc.mark_dirty();
        Ok(ElementId::derive(
            "xlsx_formula",
            &["write_formula", sheet_uri, cell_ref],
            &f.to_string(),
        )
        .to_string())
    }

    // -----------------------------------------------------------------------
    // W4 part 2: merge / unmerge / row-col shift / sort structural ops
    // -----------------------------------------------------------------------

    /// MergeCells: append a `<mergeCell ref>` to `<mergeCells>` (creating the
    /// container at its CT_Worksheet position when absent) and update `count`.
    /// Refuses single-cell ranges and overlaps with existing merges.
    fn op_merge_cells(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        range: &str,
    ) -> Result<String, Diagnostic> {
        let (c1, r1, c2, r2) = parse_a1_range(range).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-051",
                Severity::Error,
                format!("MergeCells: '{}' is not a valid A1 range", range),
            )
        })?;
        if c1 == c2 && r1 == r2 {
            return Err(Diagnostic::new(
                "OOX-E-051",
                Severity::Error,
                format!(
                    "MergeCells: '{}' is a single cell — Excel forbids single-cell merges",
                    range
                ),
            ));
        }
        let norm = format_a1_range(c1, r1, c2, r2);
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        let prefix = root_prefix(&doc.root);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let mc_idx = children.iter().position(|c| node_local(c) == "mergeCells");
            // Overlap check (read-only) against existing merges.
            if let Some(i) = mc_idx {
                let existing: Vec<String> = match children.get(i) {
                    Some(XmlNode::Element { children: mc, .. }) => mc
                        .iter()
                        .filter(|m| node_local(m) == "mergeCell")
                        .filter_map(|m| node_attr_qname(m, "ref").cloned())
                        .collect(),
                    _ => Vec::new(),
                };
                for r in &existing {
                    if let Some((a1, b1, a2, b2)) = parse_a1_range(r) {
                        if a1_ranges_overlap(c1, r1, c2, r2, a1, b1, a2, b2) {
                            return Err(Diagnostic::new(
                                "OOX-E-052",
                                Severity::Error,
                                format!(
                                    "MergeCells: '{}' overlaps the existing merge '{}'",
                                    norm, r
                                ),
                            ));
                        }
                    }
                }
            }
            match mc_idx {
                Some(i) => {
                    if let Some(XmlNode::Element {
                        children: mc,
                        attributes,
                        ..
                    }) = children.get_mut(i)
                    {
                        let mut attrs = BTreeMap::new();
                        attrs.insert(TagName::local("ref"), norm.clone());
                        mc.push(XmlNode::Element {
                            name: mk_tag("mergeCell", &prefix),
                            attributes: attrs,
                            namespaces: vec![],
                            children: vec![],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        });
                        let n = mc.iter().filter(|m| node_local(m) == "mergeCell").count();
                        set_attr(attributes, "count", n.to_string());
                    }
                }
                None => {
                    let rank = rank_in(WORKSHEET_CHILD_ORDER, "mergeCells");
                    let pos = children
                        .iter()
                        .position(|c| rank_in(WORKSHEET_CHILD_ORDER, &node_local(c)) > rank)
                        .unwrap_or(children.len());
                    let mut attrs = BTreeMap::new();
                    attrs.insert(TagName::local("ref"), norm.clone());
                    let mut count_attrs = BTreeMap::new();
                    count_attrs.insert(TagName::local("count"), "1".to_string());
                    children.insert(
                        pos,
                        XmlNode::Element {
                            name: mk_tag("mergeCells", &prefix),
                            attributes: count_attrs,
                            namespaces: vec![],
                            children: vec![XmlNode::Element {
                                name: mk_tag("mergeCell", &prefix),
                                attributes: attrs,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            }],
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        },
                    );
                }
            }
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_merge_cells", &[uri], &norm).to_string())
    }

    /// UnmergeCells: remove every `<mergeCell>` whose range INTERSECTS the
    /// given range; drop the `mergeCells` element when no merge remains.
    fn op_unmerge_cells(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        range: &str,
    ) -> Result<String, Diagnostic> {
        let (c1, r1, c2, r2) = parse_a1_range(range).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-053",
                Severity::Error,
                format!("UnmergeCells: '{}' is not a valid A1 range", range),
            )
        })?;
        let norm = format_a1_range(c1, r1, c2, r2);
        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        let mut removed_any = false;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let mc_idx = children.iter().position(|c| node_local(c) == "mergeCells");
            if let Some(i) = mc_idx {
                if let Some(XmlNode::Element {
                    children: mc,
                    attributes,
                    ..
                }) = children.get_mut(i)
                {
                    mc.retain(|m| {
                        if node_local(m) != "mergeCell" {
                            return true;
                        }
                        let keep = match node_attr_qname(m, "ref") {
                            Some(r) => match parse_a1_range(r) {
                                Some((a1, b1, a2, b2)) => {
                                    !a1_ranges_overlap(c1, r1, c2, r2, a1, b1, a2, b2)
                                }
                                None => true,
                            },
                            None => true,
                        };
                        if !keep {
                            removed_any = true;
                        }
                        keep
                    });
                    if removed_any {
                        let n = mc.iter().filter(|m| node_local(m) == "mergeCell").count();
                        set_attr(attributes, "count", n.to_string());
                    }
                }
                if removed_any {
                    let empty = match children.get(i) {
                        Some(XmlNode::Element { children: mc, .. }) => {
                            mc.iter().all(|m| node_local(m) != "mergeCell")
                        }
                        _ => true,
                    };
                    if empty {
                        children.remove(i);
                    }
                }
            }
        }
        if !removed_any {
            return Err(Diagnostic::new(
                "OOX-E-053",
                Severity::Error,
                format!(
                    "UnmergeCells: '{}' does not intersect any existing merge",
                    norm
                ),
            ));
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_unmerge_cells", &[uri], &norm).to_string())
    }

    /// InsertRows / DeleteRows / InsertCols / DeleteCols: shift the worksheet
    /// DOM (rows, cells, col entries, formulas, dimension, merge/CF/DV/
    /// hyperlink/autoFilter refs) and update ListObject table refs.
    #[allow(clippy::too_many_arguments)]
    fn op_shift(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        sheet_name: &str,
        sheet_targets: &[(String, String)],
        axis: ShiftAxis,
        delete: bool,
        at: usize,
        count: usize,
        ctx: &mut StructuralCtx,
    ) -> Result<String, Diagnostic> {
        if at < 1 || count < 1 {
            let op_name = match (axis, delete) {
                (ShiftAxis::Rows, false) => "InsertRows",
                (ShiftAxis::Rows, true) => "DeleteRows",
                (ShiftAxis::Cols, false) => "InsertCols",
                (ShiftAxis::Cols, true) => "DeleteCols",
            };
            return Err(Diagnostic::new(
                "OOX-E-054",
                Severity::Error,
                format!(
                    "{}: 'at' and 'count' must be >= 1 (got at={}, count={})",
                    op_name, at, count
                ),
            ));
        }
        let shift = if delete {
            Shift::delete(axis, at as u32, count as u32)
        } else {
            Shift::insert(axis, at as u32, count as u32)
        };
        let actual_name = sheet_targets
            .iter()
            .find(|(_, u)| u == sheet_uri)
            .map(|(n, _)| n.as_str())
            .unwrap_or(sheet_name);

        // Collect this sheet's ListObject tables (guard + ref updates).
        let tables = self.collect_sheet_tables(sheet_uri);

        // Delete guard: refuse the WHOLE op if a table would be fully consumed
        // (OOX-E-055) — before any mutation.
        if delete {
            for (_, turi) in &tables {
                if let Some(tref) = self.read_table_ref(turi, ctx) {
                    if shift_range_token(&tref, &shift) == ShiftOutcome::Remove {
                        let op_name = if axis == ShiftAxis::Rows {
                            "DeleteRows"
                        } else {
                            "DeleteCols"
                        };
                        return Err(Diagnostic::new(
                            "OOX-E-055",
                            Severity::Error,
                            format!(
                                "{}: deleting {}..{} would fully consume the ListObject table '{}' (ref {}) — refusing",
                                op_name,
                                at,
                                at + count - 1,
                                turi,
                                tref
                            ),
                        ));
                    }
                }
            }
        }

        // Mutate the worksheet DOM.
        self.apply_shift_to_worksheet(parts, sheet_uri, &shift, actual_name, ctx)?;

        // Update ListObject table refs (insert always; delete past the guard).
        for (_, turi) in &tables {
            self.update_table_ref(turi, &shift, ctx)?;
        }

        let kind = match (axis, delete) {
            (ShiftAxis::Rows, false) => "xlsx_insert_rows",
            (ShiftAxis::Rows, true) => "xlsx_delete_rows",
            (ShiftAxis::Cols, false) => "xlsx_insert_cols",
            (ShiftAxis::Cols, true) => "xlsx_delete_cols",
        };
        let key = format!("{}:{}", at, count);
        Ok(ElementId::derive(kind, &[sheet_uri], &key).to_string())
    }

    /// Apply a row/col shift to every ref-bearing structure in the worksheet.
    fn apply_shift_to_worksheet(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        sheet_uri: &str,
        shift: &Shift,
        sheet_name: &str,
        ctx: &mut StructuralCtx,
    ) -> Result<(), Diagnostic> {
        let doc = parts
            .get_mut(sheet_uri)
            .ok_or_else(|| unsupported_sheet(sheet_uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(
                sheet_uri,
                "worksheet root is not an element",
            ));
        }
        let prefix = root_prefix(&doc.root);
        if let XmlNode::Element { children, .. } = &mut doc.root {
            self.shift_col_entries(children, shift);
            self.shift_sheet_data(children, shift, &prefix);
            for child in children.iter_mut() {
                self.shift_formulas_in_tree(child, shift, sheet_name);
            }
            self.shift_dimension(children, shift);
            self.shift_merge_cells(children, shift);
            self.shift_conditional_formats(children, shift);
            self.shift_data_validations(children, shift);
            self.shift_hyperlinks(children, sheet_uri, shift, ctx);
            self.shift_auto_filter(children, shift);
        }
        doc.mark_dirty();
        Ok(())
    }

    /// Shift `<col min= max=>` entries on the column axis (no-op for rows).
    fn shift_col_entries(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        if shift.axis != ShiftAxis::Cols {
            return;
        }
        let Some(cols_idx) = children.iter().position(|c| node_local(c) == "cols") else {
            return;
        };
        let Some(XmlNode::Element {
            children: col_elems,
            ..
        }) = children.get_mut(cols_idx)
        else {
            return;
        };
        let at = shift.at;
        let count = shift.count;
        let last = at + count - 1;
        if shift.delete {
            let mut new_cols: Vec<XmlNode> = Vec::with_capacity(col_elems.len());
            for mut c in std::mem::take(col_elems).into_iter() {
                let Some((mn, mx)) = col_min_max(&c) else {
                    new_cols.push(c);
                    continue;
                };
                if mx < at {
                    new_cols.push(c); // entirely before -> unchanged
                } else if mn > last {
                    set_col_min_max(&mut c, mn - count, mx - count);
                    new_cols.push(c); // entirely after -> shift left
                } else if mn >= at && mx <= last {
                    // fully inside -> remove
                } else if mn < at {
                    // starts before the span -> keep the before part [mn, at-1]
                    let nmx = at - 1;
                    if nmx >= mn && nmx >= 1 {
                        set_col_min_max(&mut c, mn, nmx);
                        new_cols.push(c);
                    }
                } else {
                    // starts inside the span, ends after -> keep [at, mx-count]
                    let nmn = at;
                    let nmx = mx - count;
                    if nmx >= nmn {
                        set_col_min_max(&mut c, nmn, nmx);
                        new_cols.push(c);
                    }
                }
            }
            *col_elems = new_cols;
        } else {
            for c in col_elems.iter_mut() {
                let Some((mut mn, mut mx)) = col_min_max(c) else {
                    continue;
                };
                if mn >= at {
                    mn += count;
                    mx += count;
                } else if mx >= at {
                    mx += count; // spans the insert point -> expand far edge
                } else {
                    continue;
                }
                set_col_min_max(c, mn, mx);
            }
        }
    }

    /// Shift `<sheetData>` rows and their cells on the shift axis.
    fn shift_sheet_data(
        &self,
        children: &mut Vec<XmlNode>,
        shift: &Shift,
        prefix: &Option<String>,
    ) {
        let Some(sd_idx) = children.iter().position(|c| node_local(c) == "sheetData") else {
            return;
        };
        let Some(XmlNode::Element { children: rows, .. }) = children.get_mut(sd_idx) else {
            return;
        };
        if shift.axis == ShiftAxis::Rows {
            self.shift_rows(rows, shift, prefix);
        } else {
            self.shift_columns(rows, shift);
        }
    }

    /// Row-axis shift: renumber rows, rewrite their cells' row parts, and add
    /// empty rows on insert / drop in-span rows on delete.
    fn shift_rows(&self, rows: &mut Vec<XmlNode>, shift: &Shift, prefix: &Option<String>) {
        let at = shift.at;
        let count = shift.count;
        if shift.delete {
            let last = at + count - 1;
            rows.retain(|c| {
                if node_local(c) != "row" {
                    return true;
                }
                match node_attr_qname(c, "r").and_then(|v| v.parse::<u32>().ok()) {
                    Some(n) => !(n >= at && n <= last),
                    None => true,
                }
            });
            for row in rows.iter_mut() {
                if node_local(row) != "row" {
                    continue;
                }
                if let Some(n) = node_attr_qname(row, "r").and_then(|v| v.parse::<u32>().ok()) {
                    if n > last {
                        let new_n = n - count;
                        if let XmlNode::Element {
                            attributes,
                            children: cells,
                            ..
                        } = row
                        {
                            set_attr(attributes, "r", new_n.to_string());
                            rewrite_cells_row(cells, new_n);
                        }
                    }
                }
            }
        } else {
            for row in rows.iter_mut() {
                if node_local(row) != "row" {
                    continue;
                }
                if let Some(n) = node_attr_qname(row, "r").and_then(|v| v.parse::<u32>().ok()) {
                    if n >= at {
                        let new_n = n + count;
                        if let XmlNode::Element {
                            attributes,
                            children: cells,
                            ..
                        } = row
                        {
                            set_attr(attributes, "r", new_n.to_string());
                            rewrite_cells_row(cells, new_n);
                        }
                    }
                }
            }
            for i in 0..count {
                let new_r = at + i;
                let mut row_node = empty_elem("row", prefix);
                if let XmlNode::Element { attributes, .. } = &mut row_node {
                    set_attr(attributes, "r", new_r.to_string());
                }
                rows.push(row_node);
            }
            rows.sort_by_key(|c| {
                node_attr_qname(c, "r")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(u32::MAX)
            });
        }
    }

    /// Column-axis shift: rewrite each cell's column letters, dropping cells in
    /// the deleted span. Rows themselves keep their numbers.
    fn shift_columns(&self, rows: &mut Vec<XmlNode>, shift: &Shift) {
        let at = shift.at;
        let count = shift.count;
        let last = at + count - 1;
        for row in rows.iter_mut() {
            if node_local(row) != "row" {
                continue;
            }
            let XmlNode::Element {
                children: cells, ..
            } = row
            else {
                continue;
            };
            if shift.delete {
                cells.retain(|c| {
                    if node_local(c) != "c" {
                        return true;
                    }
                    match node_attr_qname(c, "r").and_then(|r| cell_col_index(r)) {
                        Some(col) => !(col >= at && col <= last),
                        None => true,
                    }
                });
                for cell in cells.iter_mut() {
                    if node_local(cell) != "c" {
                        continue;
                    }
                    if let Some(r) = node_attr_qname(cell, "r").cloned() {
                        if let Some(a1) = parse_a1_cell(&r) {
                            if a1.col > last {
                                let new_r =
                                    format!("{}{}", col_index_to_letters(a1.col - count), a1.row);
                                if let XmlNode::Element { attributes, .. } = cell {
                                    set_attr(attributes, "r", new_r);
                                }
                            }
                        }
                    }
                }
            } else {
                for cell in cells.iter_mut() {
                    if node_local(cell) != "c" {
                        continue;
                    }
                    if let Some(r) = node_attr_qname(cell, "r").cloned() {
                        if let Some(a1) = parse_a1_cell(&r) {
                            if a1.col >= at {
                                let new_r =
                                    format!("{}{}", col_index_to_letters(a1.col + count), a1.row);
                                if let XmlNode::Element { attributes, .. } = cell {
                                    set_attr(attributes, "r", new_r);
                                }
                            }
                        }
                    }
                }
            }
            cells.sort_by_key(|c| {
                node_attr_qname(c, "r")
                    .and_then(|r| cell_col_index(r))
                    .unwrap_or(u32::MAX)
            });
        }
    }

    /// Recursively shift every `<f>` formula's text (and a shared master's
    /// `ref` range) on the shift axis. CF `<formula>` / DV `<formulaN>` are NOT
    /// `<f>` and are left untouched (v1 limitation).
    fn shift_formulas_in_tree(&self, node: &mut XmlNode, shift: &Shift, sheet_name: &str) {
        if let XmlNode::Element {
            name,
            attributes,
            children,
            ..
        } = node
        {
            if name.local_name == "f" {
                for child in children.iter_mut() {
                    if let XmlNode::Text { text, .. } = child {
                        let shifted = shift_formula_refs(text, sheet_name, shift);
                        if shifted != *text {
                            *text = shifted;
                        }
                    }
                }
                if let Some(r) = attr_local(attributes, "ref").cloned() {
                    match shift_range_token(&r, shift) {
                        ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                            set_attr(attributes, "ref", s)
                        }
                        _ => {}
                    }
                }
            }
            for child in children.iter_mut() {
                self.shift_formulas_in_tree(child, shift, sheet_name);
            }
        }
    }

    /// Shift the `<dimension ref>` endpoints on the shift axis (>= at shifts by
    /// count; delete shrinks floored at 1), clamping end >= start.
    fn shift_dimension(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        let Some(dim_idx) = children.iter().position(|c| node_local(c) == "dimension") else {
            return;
        };
        let Some(XmlNode::Element { attributes, .. }) = children.get_mut(dim_idx) else {
            return;
        };
        let Some(r) = attr_local(attributes, "ref").cloned() else {
            return;
        };
        let Some((c1, r1, c2, r2)) = parse_a1_range(&r) else {
            return;
        };
        let f = |x: u32| -> u32 {
            if shift.delete {
                if x >= shift.at {
                    x.saturating_sub(shift.count).max(1)
                } else {
                    x
                }
            } else if x >= shift.at {
                x + shift.count
            } else {
                x
            }
        };
        let (nc1, nr1, nc2, nr2) = if shift.axis == ShiftAxis::Rows {
            (c1, f(r1), c2, f(r2).max(f(r1)))
        } else {
            (f(c1), r1, f(c2).max(f(c1)), r2)
        };
        set_attr(attributes, "ref", format_a1_range(nc1, nr1, nc2, nr2));
    }

    /// Shift every `<mergeCell ref>`; drop the element when no merge remains.
    fn shift_merge_cells(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        let Some(mc_idx) = children.iter().position(|c| node_local(c) == "mergeCells") else {
            return;
        };
        let mut emptied = false;
        if let Some(XmlNode::Element {
            children: mc,
            attributes,
            ..
        }) = children.get_mut(mc_idx)
        {
            for m in mc.iter_mut() {
                if node_local(m) != "mergeCell" {
                    continue;
                }
                if let Some(r) = node_attr_qname(m, "ref").cloned() {
                    match shift_range_token(&r, shift) {
                        ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                            if let XmlNode::Element { attributes: ma, .. } = m {
                                set_attr(ma, "ref", s);
                            }
                        }
                        ShiftOutcome::Remove => {
                            if let XmlNode::Element { attributes: ma, .. } = m {
                                set_attr(ma, "ref", String::new());
                            }
                        }
                        ShiftOutcome::Unchanged => {}
                    }
                }
            }
            mc.retain(|m| {
                if node_local(m) != "mergeCell" {
                    return true;
                }
                match node_attr_qname(m, "ref") {
                    Some(r) => !r.is_empty(),
                    None => true,
                }
            });
            let n = mc.iter().filter(|m| node_local(m) == "mergeCell").count();
            set_attr(attributes, "count", n.to_string());
            emptied = n == 0;
        }
        if emptied {
            if let Some(i) = children.iter().position(|c| node_local(c) == "mergeCells") {
                children.remove(i);
            }
        }
    }

    /// Shift every `<conditionalFormatting sqref>` token list; drop elements
    /// whose sqref empties. CF `<formula>` children are NOT shifted.
    fn shift_conditional_formats(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        for c in children.iter_mut() {
            if node_local(c) != "conditionalFormatting" {
                continue;
            }
            if let XmlNode::Element { attributes, .. } = c {
                if let Some(sq) = attr_local(attributes, "sqref").cloned() {
                    let (new_sq, n) = shift_sqref(&sq, shift);
                    set_attr(
                        attributes,
                        "sqref",
                        if n == 0 { String::new() } else { new_sq },
                    );
                }
            }
        }
        children.retain(|c| {
            if node_local(c) != "conditionalFormatting" {
                return true;
            }
            match node_attr_qname(c, "sqref") {
                Some(s) => !s.is_empty(),
                None => true,
            }
        });
    }

    /// Shift every `<dataValidation sqref>` token list inside `<dataValidations>`;
    /// drop emptied validations, update `count`, drop the container when empty.
    fn shift_data_validations(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        let Some(dv_idx) = children
            .iter()
            .position(|c| node_local(c) == "dataValidations")
        else {
            return;
        };
        let mut emptied = false;
        if let Some(XmlNode::Element {
            children: dvs,
            attributes,
            ..
        }) = children.get_mut(dv_idx)
        {
            for dv in dvs.iter_mut() {
                if node_local(dv) != "dataValidation" {
                    continue;
                }
                if let Some(sq) = node_attr_qname(dv, "sqref").cloned() {
                    let (new_sq, n) = shift_sqref(&sq, shift);
                    if let XmlNode::Element { attributes: da, .. } = dv {
                        set_attr(da, "sqref", if n == 0 { String::new() } else { new_sq });
                    }
                }
            }
            dvs.retain(|dv| {
                if node_local(dv) != "dataValidation" {
                    return true;
                }
                match node_attr_qname(dv, "sqref") {
                    Some(s) => !s.is_empty(),
                    None => true,
                }
            });
            let n = dvs
                .iter()
                .filter(|dv| node_local(dv) == "dataValidation")
                .count();
            set_attr(attributes, "count", n.to_string());
            emptied = n == 0;
        }
        if emptied {
            if let Some(i) = children
                .iter()
                .position(|c| node_local(c) == "dataValidations")
            {
                children.remove(i);
            }
        }
    }

    /// Shift every `<hyperlink ref>`; drop hyperlinks whose ref is removed (and
    /// queue their relationship for removal); drop the container when empty.
    fn shift_hyperlinks(
        &self,
        children: &mut Vec<XmlNode>,
        sheet_uri: &str,
        shift: &Shift,
        ctx: &mut StructuralCtx,
    ) {
        let Some(hl_idx) = children.iter().position(|c| node_local(c) == "hyperlinks") else {
            return;
        };
        let mut emptied = false;
        if let Some(XmlNode::Element { children: hls, .. }) = children.get_mut(hl_idx) {
            let mut new_hls: Vec<XmlNode> = Vec::with_capacity(hls.len());
            for h in std::mem::take(hls).into_iter() {
                if node_local(&h) != "hyperlink" {
                    new_hls.push(h);
                    continue;
                }
                let Some(r) = node_attr_qname(&h, "ref").cloned() else {
                    new_hls.push(h);
                    continue;
                };
                match shift_range_token(&r, shift) {
                    ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                        let mut node = h;
                        if let XmlNode::Element { attributes, .. } = &mut node {
                            set_attr(attributes, "ref", s);
                        }
                        new_hls.push(node);
                    }
                    ShiftOutcome::Remove => {
                        if let XmlNode::Element { attributes, .. } = &h {
                            if let Some(rid) = attr_local(attributes, "r:id").cloned() {
                                ctx.rels_remove
                                    .entry(sheet_uri.to_string())
                                    .or_default()
                                    .push(rid);
                            }
                        }
                    }
                    ShiftOutcome::Unchanged => new_hls.push(h),
                }
            }
            *hls = new_hls;
            emptied = hls.iter().all(|h| node_local(h) != "hyperlink");
        }
        if emptied {
            if let Some(i) = children.iter().position(|c| node_local(c) == "hyperlinks") {
                children.remove(i);
            }
        }
    }

    /// Shift the worksheet-level `<autoFilter ref>`; drop the element when the
    /// ref is removed. (Table autoFilter refs live in tableN.xml.)
    fn shift_auto_filter(&self, children: &mut Vec<XmlNode>, shift: &Shift) {
        let Some(af_idx) = children.iter().position(|c| node_local(c) == "autoFilter") else {
            return;
        };
        let mut remove = false;
        if let Some(XmlNode::Element { attributes, .. }) = children.get_mut(af_idx) {
            if let Some(r) = attr_local(attributes, "ref").cloned() {
                match shift_range_token(&r, shift) {
                    ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                        set_attr(attributes, "ref", s)
                    }
                    ShiftOutcome::Remove => remove = true,
                    ShiftOutcome::Unchanged => {}
                }
            }
        }
        if remove {
            children.remove(af_idx);
        }
    }

    /// (rid, part uri) for every ListObject table relationship of a sheet.
    fn collect_sheet_tables(&self, sheet_uri: &str) -> Vec<(String, String)> {
        let rels = self
            .package
            .relationships
            .get(sheet_uri)
            .cloned()
            .unwrap_or_default();
        rels.iter()
            .filter(|r| r.relationship_type == REL_TYPE_TABLE)
            .map(|r| (r.id.clone(), resolve_part_uri(sheet_uri, &r.target)))
            .collect()
    }

    /// Table part bytes: prefer a version already queued in `ctx.new_parts`
    /// (added by an earlier op in this batch), else the original package part.
    fn read_table_bytes(&self, turi: &str, ctx: &StructuralCtx) -> Option<Vec<u8>> {
        if let Some((_, data)) = ctx.new_parts.get(turi) {
            return Some(data.clone());
        }
        self.package
            .parts
            .iter()
            .find(|p| p.uri == turi)
            .map(|p| p.data.clone())
    }

    /// The root `ref` of a table part, if parseable.
    fn read_table_ref(&self, turi: &str, ctx: &StructuralCtx) -> Option<String> {
        let bytes = self.read_table_bytes(turi, ctx)?;
        let doc = parse_xml(&bytes).ok()?;
        node_attr_qname(&doc.root, "ref").cloned()
    }

    /// Shift a table part's root `ref` and its `autoFilter ref`; re-queue the
    /// part via `ctx.new_parts` when changed. A `Remove` outcome is unreachable
    /// (the delete guard refuses first).
    fn update_table_ref(
        &self,
        turi: &str,
        shift: &Shift,
        ctx: &mut StructuralCtx,
    ) -> Result<(), Diagnostic> {
        let Some(bytes) = self.read_table_bytes(turi, ctx) else {
            return Ok(());
        };
        let mut doc =
            parse_xml(&bytes).map_err(|_| unsupported_sheet(turi, "table part parse failed"))?;
        let mut changed = false;
        if let XmlNode::Element {
            attributes,
            children,
            ..
        } = &mut doc.root
        {
            if let Some(r) = attr_local(attributes, "ref").cloned() {
                match shift_range_token(&r, shift) {
                    ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                        set_attr(attributes, "ref", s);
                        changed = true;
                    }
                    _ => {}
                }
            }
            for c in children.iter_mut() {
                if node_local(c) != "autoFilter" {
                    continue;
                }
                if let XmlNode::Element { attributes: fa, .. } = c {
                    if let Some(r) = attr_local(fa, "ref").cloned() {
                        match shift_range_token(&r, shift) {
                            ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => {
                                set_attr(fa, "ref", s);
                                changed = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if changed {
            doc.mark_dirty();
            let data = doc.to_bytes();
            ctx.new_parts
                .insert(turi.to_string(), (TABLE_CONTENT_TYPE.to_string(), data));
        }
        Ok(())
    }

    /// SortRange: sort the rows within `range` by the key column (a 1-based
    /// offset within the range), moving whole cell records. Empties go last;
    /// ties keep relative order (stable).
    ///
    /// C6 (audit G14): the range is validated STRICTLY — the endpoints must
    /// be in canonical order. An inverted range (`ZZ1:AA3`, `A5:A1`) refuses
    /// OOX-E-056 with no mutation (the pre-C6 route used the ref-shift
    /// engine's normalizing `parse_a1_range` and silently "sorted" the
    /// normalized span). Single-cell and single-row ranges are valid no-ops.
    fn op_sort_range(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        uri: &str,
        range: &str,
        sort_col: Option<usize>,
        descending: Option<bool>,
    ) -> Result<String, Diagnostic> {
        let (c1, r1, c2, r2) = parse_a1_range_as_written(range).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-056",
                Severity::Error,
                format!("SortRange: '{}' is not a valid A1 range", range),
            )
        })?;
        // C6: inverted endpoints are an honest refusal, never a silent
        // normalization (the docstring has promised OOX-E-056 since W4).
        if c2 < c1 || r2 < r1 {
            return Err(Diagnostic::new(
                "OOX-E-056",
                Severity::Error,
                format!(
                    "SortRange: range '{}' is inverted — the end cell precedes the start cell; endpoints must be in canonical order (single-cell ranges are fine)",
                    range
                ),
            ));
        }
        let sort_col = sort_col.unwrap_or(1);
        if sort_col < 1 {
            return Err(Diagnostic::new(
                "OOX-E-056",
                Severity::Error,
                format!(
                    "SortRange: sort_col {} is out of range (must be >= 1)",
                    sort_col
                ),
            ));
        }
        let key_col = c1 + (sort_col as u32) - 1;
        if key_col > c2 {
            return Err(Diagnostic::new(
                "OOX-E-056",
                Severity::Error,
                format!(
                    "SortRange: sort_col {} exceeds the range width ({}..{})",
                    sort_col, c1, c2
                ),
            ));
        }
        let descending = descending.unwrap_or(false);
        let shared = self.load_shared_strings_doc();

        let doc = parts
            .get_mut(uri)
            .ok_or_else(|| unsupported_sheet(uri, "worksheet part not found"))?;
        if !matches!(doc.root, XmlNode::Element { .. }) {
            return Err(unsupported_sheet(uri, "worksheet root is not an element"));
        }
        let prefix = root_prefix(&doc.root);

        // Gather the existing rows inside the range (ascending row order).
        let mut records: Vec<(Vec<XmlNode>, SortKeyValue)> = Vec::new();
        let mut row_nums: Vec<u32> = Vec::new();
        if let XmlNode::Element { children, .. } = &mut doc.root {
            let Some(sd_idx) = children.iter().position(|c| node_local(c) == "sheetData") else {
                return Err(unsupported_sheet(uri, "no sheetData to sort"));
            };
            let Some(XmlNode::Element { children: rows, .. }) = children.get_mut(sd_idx) else {
                return Err(unsupported_sheet(uri, "sheetData is not an element"));
            };
            let mut kept: Vec<XmlNode> = Vec::with_capacity(rows.len());
            for row in std::mem::take(rows).into_iter() {
                if node_local(&row) == "row" {
                    if let Some(n) = node_attr_qname(&row, "r").and_then(|v| v.parse::<u32>().ok())
                    {
                        if n >= r1 && n <= r2 {
                            row_nums.push(n);
                            let cells = match &row {
                                XmlNode::Element { children, .. } => children
                                    .iter()
                                    .filter(|c| node_local(c) == "c")
                                    .cloned()
                                    .collect::<Vec<_>>(),
                                _ => Vec::new(),
                            };
                            let key = key_value_of(&cells, key_col, &shared);
                            records.push((cells, key));
                            continue;
                        }
                    }
                }
                kept.push(row);
            }
            *rows = kept;

            // Row numbers ascending — the in-place sort targets.
            row_nums.sort_unstable();

            // Numeric mode only when every non-empty key parses as a number.
            let numeric = records
                .iter()
                .filter(|(_, k)| !k.is_empty())
                .all(|(_, k)| k.num.is_some());

            // Stable sort by key; empties always last.
            records.sort_by(|a, b| compare_sort_keys(&a.1, &b.1, descending, numeric));

            // Re-assign the sorted records onto the ascending row numbers.
            for (row_num, (cells, _)) in row_nums.iter().copied().zip(records.into_iter()) {
                let mut row_node = empty_elem("row", &prefix);
                if let XmlNode::Element { attributes, .. } = &mut row_node {
                    set_attr(attributes, "r", row_num.to_string());
                }
                if let XmlNode::Element { children: rc, .. } = &mut row_node {
                    let mut renumbered = cells;
                    for cell in renumbered.iter_mut() {
                        if let Some(r) = node_attr_qname(cell, "r").cloned() {
                            if let Some(new_r) = rewrite_cell_row_ref(&r, row_num) {
                                if let XmlNode::Element { attributes, .. } = cell {
                                    set_attr(attributes, "r", new_r);
                                }
                            }
                        }
                    }
                    renumbered.sort_by_key(|c| {
                        node_attr_qname(c, "r")
                            .and_then(|r| cell_col_index(r))
                            .unwrap_or(u32::MAX)
                    });
                    *rc = renumbered;
                }
                rows.push(row_node);
            }
            rows.sort_by_key(|c| {
                node_attr_qname(c, "r")
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(u32::MAX)
            });
        }
        doc.mark_dirty();
        Ok(ElementId::derive("xlsx_sort_range", &[uri], &range).to_string())
    }

    /// Parse xl/sharedStrings.xml (None when absent).
    fn load_shared_strings_doc(&self) -> Option<XmlDocument> {
        let part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == "xl/sharedStrings.xml")?;
        parse_xml(&part.data).ok()
    }

    /// Serialize a part's relationships: all originals (minus `removes`) plus
    /// `adds` — originals are NEVER dropped (rels-append doctrine).
    fn build_rels_content(&self, src: &str, adds: &[RelsEntry], removes: &[String]) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(XML_PROLOG);
        out.push_str(&format!("<Relationships xmlns=\"{}\">", RELS_NS));
        let existing = self
            .package
            .relationships
            .get(src)
            .cloned()
            .unwrap_or_default();
        for r in existing.iter().filter(|r| !removes.contains(&r.id)) {
            out.push_str(&format!(
                "<Relationship Id=\"{}\" Type=\"{}\" Target=\"{}\"{} />",
                escape_xml_attr(&r.id),
                escape_xml_attr(&r.relationship_type),
                escape_xml_attr(&r.target),
                r.target_mode
                    .as_ref()
                    .map(|m| format!(" TargetMode=\"{}\"", escape_xml_attr(m)))
                    .unwrap_or_default()
            ));
        }
        for a in adds {
            out.push_str(&format!(
                "<Relationship Id=\"{}\" Type=\"{}\" Target=\"{}\"{} />",
                escape_xml_attr(&a.id),
                escape_xml_attr(&a.rel_type),
                escape_xml_attr(&a.target),
                a.mode
                    .as_ref()
                    .map(|m| format!(" TargetMode=\"{}\"", escape_xml_attr(m)))
                    .unwrap_or_default()
            ));
        }
        out.push_str("</Relationships>");
        out.into_bytes()
    }

    /// Surgical Override add/remove in [Content_Types].xml.
    fn edit_content_types(&self, adds: &[(String, String)], removes: &[String]) -> Option<Vec<u8>> {
        let part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == "[Content_Types].xml")?;
        let mut doc = parse_xml(&part.data).ok()?;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            children.retain(|c| {
                !(node_local(c) == "Override"
                    && removes.iter().any(|pn| {
                        node_attr_qname(c, "PartName").map(|v| v.as_str()) == Some(pn.as_str())
                    }))
            });
            for (pn, ct) in adds {
                // A part added AND removed in the same batch (AddSheet +
                // DeleteSheet) must not leave a dangling override behind.
                if removes.iter().any(|r| r == pn) {
                    continue;
                }
                children.retain(|c| {
                    !(node_local(c) == "Override"
                        && node_attr_qname(c, "PartName").map(|v| v.as_str()) == Some(pn.as_str()))
                });
                children.push(XmlNode::Element {
                    name: TagName::local("Override"),
                    attributes: BTreeMap::from([
                        (TagName::local("PartName"), escape_xml_attr(pn)),
                        (TagName::local("ContentType"), escape_xml_attr(ct)),
                    ]),
                    namespaces: vec![],
                    children: vec![],
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                });
            }
        }
        doc.mark_dirty();
        Some(doc.to_bytes())
    }
}

// ---------------------------------------------------------------------------
// Structural-op helpers (free functions)
// ---------------------------------------------------------------------------

/// Attribute lookup tolerant of both TagName shapes in the DOM (the parser
/// stores `r:id` unsplit; writers may build prefix+local).
fn attr_local<'x>(attributes: &'x BTreeMap<TagName, String>, qname: &str) -> Option<&'x String> {
    attributes
        .iter()
        .find(|(k, _)| k.qname() == qname)
        .map(|(_, v)| v)
}

/// Part URI -> its relationships part URI.
fn rels_path_for(part_uri: &str) -> String {
    match part_uri.rsplit_once('/') {
        Some((dir, name)) if !dir.is_empty() => format!("{}/_rels/{}.rels", dir, name),
        _ => format!("_rels/{}.rels", part_uri),
    }
}

/// Resolve a relationship target against its source part URI.
fn resolve_part_uri(source_uri: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let base: Vec<&str> = match source_uri.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.split('/').collect(),
        _ => Vec::new(),
    };
    let mut segments: Vec<&str> = base;
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            s => segments.push(s),
        }
    }
    segments.join("/")
}

fn node_local(node: &XmlNode) -> String {
    match node {
        XmlNode::Element { name, .. } => name.local_name.clone(),
        _ => String::new(),
    }
}

fn node_attr_qname<'x>(node: &'x XmlNode, qname: &str) -> Option<&'x String> {
    match node {
        XmlNode::Element { attributes, .. } => attr_local(attributes, qname),
        _ => None,
    }
}

fn root_prefix(node: &XmlNode) -> Option<String> {
    match node {
        XmlNode::Element { name, .. } => name.prefix.clone(),
        _ => None,
    }
}

fn mk_tag(local: &str, prefix: &Option<String>) -> TagName {
    TagName {
        prefix: prefix.clone(),
        local_name: local.to_string(),
        namespace_uri: None,
    }
}

fn empty_elem(local: &str, prefix: &Option<String>) -> XmlNode {
    XmlNode::Element {
        name: mk_tag(local, prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Re-apply the host part's namespace prefix to a synthesized subtree so the
/// new elements land in the same namespace as the rest of the document.
fn reprefix(node: XmlNode, prefix: &Option<String>) -> XmlNode {
    match node {
        XmlNode::Element {
            name,
            attributes,
            namespaces,
            children,
            span,
        } => XmlNode::Element {
            name: TagName {
                prefix: prefix.clone(),
                local_name: name.local_name,
                namespace_uri: None,
            },
            attributes,
            namespaces,
            children: children.into_iter().map(|c| reprefix(c, prefix)).collect(),
            span,
        },
        other => other,
    }
}

fn child_idx_static(children: &[XmlNode], local: &str) -> Option<usize> {
    children.iter().position(|c| node_local(c) == local)
}

/// Insert `node` into `children` at the position dictated by `order`
/// (ECMA-376 child sequence), optionally replacing an existing sibling with
/// the same local name (W1).
fn insert_ordered_children(
    children: &mut Vec<XmlNode>,
    order: &[&str],
    node: XmlNode,
    replace: bool,
) {
    let local = node_local(&node);
    if replace {
        if let Some(i) = child_idx_static(children, &local) {
            children.remove(i);
        }
    }
    let rank = rank_in(order, &local);
    let pos = children
        .iter()
        .position(|c| rank_in(order, &node_local(c)) > rank)
        .unwrap_or(children.len());
    children.insert(pos, node);
}

/// Set `s=` on the worksheet cell with r == cell_ref (recursively).
fn set_cell_style_attr(node: &mut XmlNode, cell_ref: &str, style_id: &str) -> bool {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "c"
            && attr_local(attributes, "r").map(|v| v.as_str()) == Some(cell_ref)
        {
            set_attr(attributes, "s", style_id.to_string());
            return true;
        }
        for child in children.iter_mut() {
            if set_cell_style_attr(child, cell_ref, style_id) {
                return true;
            }
        }
    }
    false
}

/// A10 (audit V7): read `attr` (e.g. `s`) off the worksheet cell with
/// r == cell_ref (recursively) — the merge counterpart of
/// `set_cell_style_attr`, used to resolve a cell's current style BEFORE
/// styles.xml is touched.  Returns None when the cell is absent or carries
/// no such attribute (both mean "no inherited style to read").
fn find_cell_attr(node: &XmlNode, cell_ref: &str, attr: &str) -> Option<String> {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "c"
            && attr_local(attributes, "r").map(|v| v.as_str()) == Some(cell_ref)
        {
            return attr_local(attributes, attr).cloned();
        }
        for child in children.iter() {
            if let Some(v) = find_cell_attr(child, cell_ref, attr) {
                return Some(v);
            }
        }
    }
    None
}

/// A10: set/override a child of a cloned `<font>` — replace an existing child
/// with the same local name IN PLACE (keeping the source document's element
/// order), or insert the new element at its CT_Font rank when absent.
fn override_font_child(children: &mut Vec<XmlNode>, local: &str, node: XmlNode) {
    if let Some(i) = child_idx_static(children, local) {
        children[i] = node;
    } else {
        insert_ordered_children(children, CT_FONT_CHILD_ORDER, node, false);
    }
}

/// A10: remove the first `<font>` child with the given local name (explicit
/// `bold: false` / `italic: false` unsets on the cloned font).
fn remove_font_child(children: &mut Vec<XmlNode>, local: &str) {
    if let Some(i) = child_idx_static(children, local) {
        children.remove(i);
    }
}

/// A10: zero every ByteSpan in a cloned subtree — a clone appended elsewhere
/// in the document must not carry stale source offsets (the dirty
/// re-serialization ignores spans, but stale offsets are a trap for any
/// later span-based pass).
fn zero_node_spans(node: &mut XmlNode) {
    match node {
        XmlNode::Element { children, span, .. } => {
            span.offset = 0;
            span.length = 0;
            for c in children.iter_mut() {
                zero_node_spans(c);
            }
        }
        XmlNode::Text { span, .. }
        | XmlNode::ProcessingInstruction { span, .. }
        | XmlNode::Comment { span, .. }
        | XmlNode::CData { span, .. } => {
            span.offset = 0;
            span.length = 0;
        }
    }
}

fn finish_structural(
    local_diags: &mut Vec<Diagnostic>,
    result: Result<Option<String>, Diagnostic>,
) -> Result<Option<String>, Diagnostic> {
    // Warnings collected during target resolution are surfaced via the caller
    // (StructuralCtx.info) by the write() loop; here we only propagate errors.
    match result {
        Ok(v) => {
            if let Some(first_err) = local_diags
                .iter()
                .position(|d| d.severity == Severity::Error)
            {
                Err(local_diags.remove(first_err))
            } else {
                Ok(v)
            }
        }
        Err(e) => Err(e),
    }
}

/// Next free rIdN for a source part, counting existing package rels and any
/// additions already queued in the structural context.
fn next_rid(package: &OpcPackage, source_uri: &str, ctx: &StructuralCtx) -> String {
    let mut max = 0usize;
    for r in package.relationships.get(source_uri).into_iter().flatten() {
        if let Some(n) = r.id.strip_prefix("rId").and_then(|s| s.parse().ok()) {
            max = max.max(n);
        }
    }
    if let Some(added) = ctx.rels_add.get(source_uri) {
        for r in added {
            if let Some(n) = r.id.strip_prefix("rId").and_then(|s| s.parse().ok()) {
                max = max.max(n);
            }
        }
    }
    format!("rId{}", max + 1)
}

fn unsupported_sheet(uri: &str, why: &str) -> Diagnostic {
    Diagnostic::new("OOX-E-027", Severity::Error, format!("{}: {}", uri, why))
}

/// C6 (audit G15): convert a SetRowColDim index to its 1-based grid number.
/// 0-based inputs map to `v + 1` (overflow refuses); 1-based inputs must be
/// >= 1 (a 1-based 0 is not a grid cell).  Callers compare the result against
/// the grid maxima (16384 cols / 1048576 rows) and subtract 1 for the
/// internal 0-based index.
fn to_grid_number(v: usize, one_based: bool) -> Result<u64, Diagnostic> {
    if one_based {
        if v < 1 {
            return Err(Diagnostic::new(
                "OOX-E-097",
                Severity::Error,
                "set_row_col_dim: index 0 is not a valid 1-based grid cell — 1-based indices start at 1 (the first row/column)".to_string(),
            ));
        }
        Ok(v as u64)
    } else {
        Ok(v as u64 + 1) // usize→u64 is lossless on 64-bit; +1 cannot overflow u64 here
    }
}

/// Next free number for a numbered part family (xl/worksheets/sheetN.xml,
/// xl/commentsN.xml, ...), accounting for parts added by this batch.
fn next_free_part_number(
    package: &OpcPackage,
    ctx: &StructuralCtx,
    prefix: &str,
    suffix: &str,
) -> usize {
    let mut max = 0usize;
    let mut consider = |uri: &str| {
        if let Some(num) = uri
            .strip_prefix(prefix)
            .and_then(|r| r.strip_suffix(suffix))
            .and_then(|r| r.parse::<usize>().ok())
        {
            max = max.max(num);
        }
    };
    for p in &package.parts {
        consider(&p.uri);
    }
    for u in ctx.new_parts.keys() {
        consider(u);
    }
    max + 1
}

/// Minimal CT_Worksheet bytes for a newly added sheet (W4).
fn build_empty_worksheet_xml() -> Vec<u8> {
    let mut s = String::new();
    s.push_str(XML_PROLOG);
    s.push_str(&format!(
        "<worksheet xmlns=\"{}\"><sheetData/></worksheet>",
        SS_NS
    ));
    s.into_bytes()
}

/// Rewrite `r:id` attribute values in a copied worksheet subtree according to
/// an old→new relationship-id map (CopySheet clones external rels with fresh
/// ids, so in-sheet references must follow).
fn remap_rids(node: &mut XmlNode, map: &[(String, String)]) {
    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    {
        for (key, val) in attributes.iter_mut() {
            if key.qname() == "r:id" {
                if let Some((_, new)) = map.iter().find(|(o, _)| o == val) {
                    *val = new.clone();
                }
            }
        }
        for c in children.iter_mut() {
            remap_rids(c, map);
        }
    }
}

/// Concatenated text content of an element's direct Text children.
fn element_text(node: &XmlNode) -> String {
    if let XmlNode::Element { children, .. } = node {
        let mut s = String::new();
        for c in children {
            if let XmlNode::Text { text, .. } = c {
                s.push_str(text);
            }
        }
        return s;
    }
    String::new()
}

/// Resolve (or append) the `<author>` entry for `author_name` inside the
/// comments part's `<authors>` container; returns the authorId index.
fn comments_author_id(doc: &mut XmlDocument, author_name: &str) -> usize {
    let prefix = root_prefix(&doc.root);
    if let XmlNode::Element { children, .. } = &mut doc.root {
        let ai = match children.iter().position(|c| node_local(c) == "authors") {
            Some(i) => i,
            None => {
                children.insert(0, empty_elem("authors", &prefix));
                0
            }
        };
        if let XmlNode::Element {
            children: authors, ..
        } = &mut children[ai]
        {
            if let Some(pos) = authors
                .iter()
                .position(|c| node_local(c) == "author" && element_text(c) == author_name)
            {
                return pos;
            }
            let idx = authors.len();
            authors.push(XmlNode::Element {
                name: mk_tag("author", &prefix),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: vec![XmlNode::Text {
                    text: escape_xml_text(author_name),
                    span: ByteSpan {
                        offset: 0,
                        length: author_name.len(),
                    },
                }],
                span: ByteSpan {
                    offset: 0,
                    length: 6,
                },
            });
            return idx;
        }
    }
    0
}

/// Build the `<text><r><t>…</t></r></text>` child of a `<comment>`.
fn comment_text_element(prefix: &Option<String>, text: &str) -> XmlNode {
    XmlNode::Element {
        name: mk_tag("text", prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![XmlNode::Element {
            name: mk_tag("r", prefix),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: vec![XmlNode::Element {
                name: mk_tag("t", prefix),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: vec![XmlNode::Text {
                    text: escape_xml_text(text),
                    span: ByteSpan {
                        offset: 0,
                        length: text.len(),
                    },
                }],
                span: ByteSpan {
                    offset: 0,
                    length: 1,
                },
            }],
            span: ByteSpan {
                offset: 0,
                length: 1,
            },
        }],
        span: ByteSpan {
            offset: 0,
            length: 4,
        },
    }
}

/// Build a private `<f>` formula element (no shared t/si/ref attributes).
fn formula_f_element(prefix: &Option<String>, f: &str) -> XmlNode {
    XmlNode::Element {
        name: mk_tag("f", prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![XmlNode::Text {
            text: escape_xml_text(f),
            span: ByteSpan {
                offset: 0,
                length: f.len(),
            },
        }],
        span: ByteSpan {
            offset: 0,
            length: 1,
        },
    }
}

/// Parse an A1-style cell reference into (0-based column, 1-based row).
/// Accepts 1–3 leading letters followed by 1+ digits; rejects ranges and
/// sheet-qualified refs. Shared implementation: [`super::xlsx_refshift`].
fn parse_a1_ref(r: &str) -> Option<(usize, usize)> {
    let cell = super::xlsx_refshift::parse_a1_cell(r)?;
    if cell.col_abs || cell.row_abs {
        return None;
    }
    Some(((cell.col - 1) as usize, cell.row as usize))
}

/// Remove an attribute by qualified name (tolerant of both TagName shapes,
/// mirroring `set_attr`).
fn remove_attr_qname(attributes: &mut BTreeMap<TagName, String>, qname: &str) -> bool {
    if let Some(existing) = attributes.keys().find(|k| k.qname() == qname).cloned() {
        attributes.remove(&existing);
        return true;
    }
    false
}

/// "#RRGGBB" or "RRGGBB" -> "FFRRGGBB" ARGB for OOXML color attrs.
fn argb(color: &str) -> String {
    let hex = color.trim_start_matches('#');
    if hex.len() == 6 {
        format!("FF{}", hex.to_uppercase())
    } else {
        color.to_uppercase()
    }
}

/// Convert "A1:C10" to (min_col, max_col) as 0-based indices (None on parse fail).
fn range_cols(range: &str) -> Option<(usize, usize)> {
    let (a, b) = range.split_once(':')?;
    let col_of = |s: &str| -> Option<usize> {
        let letters: String = s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        super::xlsx_refshift::col_letters_to_index(&letters).map(|v| (v - 1) as usize)
    };
    let (mut lo, mut hi) = (col_of(a)?, col_of(b)?);
    if lo > hi {
        std::mem::swap(&mut lo, &mut hi);
    }
    Some((lo, hi))
}

/// Column-letter index (0-based) from a cell ref like "B7".
fn cell_col(ref_str: &str) -> Option<usize> {
    let letters: String = ref_str
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    super::xlsx_refshift::col_letters_to_index(&letters).map(|v| (v - 1) as usize)
}

/// 1-based column index (A=1) from a cell ref like "B7" (W4 shift/sort ops).
fn cell_col_index(r_attr: &str) -> Option<u32> {
    let letters: String = r_attr
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    col_letters_to_index(&letters)
}

/// True when the two normalized A1 ranges (c1,r1)-(c2,r2) and (d1,e1)-(d2,e2)
/// share at least one cell (both axes overlap).
fn a1_ranges_overlap(
    c1: u32,
    r1: u32,
    c2: u32,
    r2: u32,
    d1: u32,
    e1: u32,
    d2: u32,
    e2: u32,
) -> bool {
    c1 <= d2 && d1 <= c2 && r1 <= e2 && e1 <= r2
}

/// `<col min= max=>` 1-based bounds.
fn col_min_max(c: &XmlNode) -> Option<(u32, u32)> {
    let mn = node_attr_qname(c, "min")?.parse().ok()?;
    let mx = node_attr_qname(c, "max")?.parse().ok()?;
    Some((mn, mx))
}

/// Rewrite a `<col>` element's `min`/`max` attributes.
fn set_col_min_max(c: &mut XmlNode, mn: u32, mx: u32) {
    if let XmlNode::Element { attributes, .. } = c {
        set_attr(attributes, "min", mn.to_string());
        set_attr(attributes, "max", mx.to_string());
    }
}

/// Rewrite a cell ref's row part, preserving the (uppercased) column letters:
/// "B7" + row 9 -> "B9". None when the ref has no column letters.
fn rewrite_cell_row_ref(r_attr: &str, new_row: u32) -> Option<String> {
    let letters: String = r_attr
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if letters.is_empty() {
        return None;
    }
    Some(format!("{}{}", letters.to_uppercase(), new_row))
}

/// Rewrite every `<c r>` row part inside a moved row to `new_row`.
fn rewrite_cells_row(cells: &mut Vec<XmlNode>, new_row: u32) {
    for cell in cells.iter_mut() {
        if node_local(cell) != "c" {
            continue;
        }
        if let Some(r) = node_attr_qname(cell, "r").cloned() {
            if let Some(new_r) = rewrite_cell_row_ref(&r, new_row) {
                if let XmlNode::Element { attributes, .. } = cell {
                    set_attr(attributes, "r", new_r);
                }
            }
        }
    }
}

/// Shift a space-separated sqref token list; returns (joined tokens, kept
/// count). Removed tokens drop; a zero kept count means the element empties.
fn shift_sqref(sqref: &str, shift: &Shift) -> (String, usize) {
    let mut kept: Vec<String> = Vec::new();
    for tok in sqref.split_whitespace() {
        match shift_range_token(tok, shift) {
            ShiftOutcome::Shift(s) | ShiftOutcome::Expand(s) => kept.push(s),
            ShiftOutcome::Remove => {}
            ShiftOutcome::Unchanged => kept.push(tok.to_string()),
        }
    }
    let n = kept.len();
    (kept.join(" "), n)
}

/// C6 (audit G14): parse an A1 range WITHOUT normalizing the endpoints —
/// `(col1, row1, col2, row2)` in the order WRITTEN; a single-token range
/// ("A1") yields identical endpoints. `None` on any parse failure.
///
/// `op_sort_range` uses this to refuse INVERTED ranges (end cell before start
/// cell on either axis) with OOX-E-056 instead of silently normalizing them.
/// The ref-shift engine's [`parse_a1_range`] normalizes by design (shift
/// semantics need the min corner) and stays untouched.
fn parse_a1_range_as_written(range: &str) -> Option<(u32, u32, u32, u32)> {
    let s = range.trim();
    let mut it = s.splitn(2, ':');
    let a = parse_a1_cell(it.next()?)?;
    let b = match it.next() {
        Some(rest) => parse_a1_cell(rest)?,
        None => a,
    };
    Some((a.col, a.row, b.col, b.row))
}

/// A SortRange key: the cell's display text plus its numeric value (when the
/// text parses as a number). Empty when the key cell is absent/blank.
struct SortKeyValue {
    text: String,
    num: Option<f64>,
}

impl SortKeyValue {
    fn empty() -> Self {
        Self {
            text: String::new(),
            num: None,
        }
    }
    fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
}

/// Extract the SortRange key from a row's cells: the cell in 1-based column
/// `key_col`, resolved through inline strings / sharedStrings / raw `<v>`.
fn key_value_of(cells: &[XmlNode], key_col: u32, shared: &Option<XmlDocument>) -> SortKeyValue {
    let key_cell = cells.iter().find(|c| {
        node_attr_qname(c, "r")
            .and_then(|r| cell_col_index(r))
            .map(|col| col == key_col)
            .unwrap_or(false)
    });
    let Some(kc) = key_cell else {
        return SortKeyValue::empty();
    };
    let text = extract_cell_text(kc, shared);
    if text.trim().is_empty() {
        return SortKeyValue::empty();
    }
    let num = text.trim().parse::<f64>().ok();
    SortKeyValue { text, num }
}

/// Display text of a cell for SortRange keys: inlineStr via `<is><t>`, shared
/// strings (t="s") resolved through sharedStrings, otherwise the raw `<v>`
/// text (numeric / formula-string / boolean).
fn extract_cell_text(cell: &XmlNode, shared: &Option<XmlDocument>) -> String {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = cell
    else {
        return String::new();
    };
    let t = attr_local(attributes, "t")
        .map(|s| s.as_str())
        .unwrap_or("");
    match t {
        "inlineStr" => find_child(children, "is")
            .map(nested_t_text)
            .unwrap_or_default(),
        "s" => {
            let idx = find_child(children, "v")
                .and_then(direct_text)
                .and_then(|v| v.trim().parse::<usize>().ok());
            match (idx, shared) {
                (Some(i), Some(doc)) => {
                    if let XmlNode::Element { children: sic, .. } = &doc.root {
                        sic.get(i).map(nested_t_text).unwrap_or_default()
                    } else {
                        String::new()
                    }
                }
                _ => String::new(),
            }
        }
        _ => find_child(children, "v")
            .and_then(direct_text)
            .unwrap_or_default(),
    }
}

/// First child element with the given local name.
fn find_child<'a>(children: &'a [XmlNode], local: &str) -> Option<&'a XmlNode> {
    children.iter().find(|c| node_local(c) == local)
}

/// Text of an element's nested `<t>` (e.g. `<is><t>`, `<si><t>`),
/// concatenating rich-text runs (`<r><t>`).
fn nested_t_text(el: &XmlNode) -> String {
    let XmlNode::Element { children, .. } = el else {
        return String::new();
    };
    let mut out = String::new();
    for c in children {
        match node_local(c).as_str() {
            "t" => out.push_str(&direct_text(c).unwrap_or_default()),
            "r" => out.push_str(&nested_t_text(c)),
            _ => {}
        }
    }
    out
}

/// Text of the first non-empty direct Text child (e.g. `<v>10</v>` -> "10").
fn direct_text(el: &XmlNode) -> Option<String> {
    let XmlNode::Element { children, .. } = el else {
        return None;
    };
    children.iter().find_map(|cc| match cc {
        XmlNode::Text { text, .. } if !text.is_empty() => Some(text.clone()),
        _ => None,
    })
}

/// Compare two SortRange keys: empties always last; numeric compare in numeric
/// mode, otherwise case-sensitive string compare; `descending` reverses the
/// non-empty comparison only. Stable sort keeps ties in relative order.
fn compare_sort_keys(
    a: &SortKeyValue,
    b: &SortKeyValue,
    descending: bool,
    numeric: bool,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a.is_empty() && b.is_empty() {
        return Ordering::Equal;
    }
    if a.is_empty() {
        return Ordering::Greater;
    }
    if b.is_empty() {
        return Ordering::Less;
    }
    let ord = if numeric {
        match (a.num, b.num) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            _ => a.text.cmp(&b.text),
        }
    } else {
        a.text.cmp(&b.text)
    };
    if descending {
        ord.reverse()
    } else {
        ord
    }
}

/// Cell text for header names: resolves t="s" through sharedStrings,
/// t="inlineStr" via <is><t>, otherwise the raw <v> text.
fn cell_text(node: &XmlNode, shared: &Option<XmlDocument>) -> Option<String> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };
    let t = attr_local(attributes, "t").cloned().unwrap_or_default();
    let first_text = |n: &XmlNode, tag: &str| -> Option<String> {
        let XmlNode::Element { children, .. } = n else {
            return None;
        };
        children
            .iter()
            .find(|c| node_local(c) == tag)
            .and_then(|c| {
                let XmlNode::Element { children, .. } = c else {
                    return None;
                };
                children.iter().find_map(|cc| match cc {
                    XmlNode::Text { text, .. } => Some(text.clone()),
                    _ => None,
                })
            })
    };
    match t.as_str() {
        "s" => {
            let idx = first_text(node, "v")?.parse::<usize>().ok()?;
            let shared = shared.as_ref()?;
            let XmlNode::Element { children, .. } = &shared.root else {
                return None;
            };
            children.get(idx).and_then(|si| {
                let XmlNode::Element { children, .. } = si else {
                    return None;
                };
                children.iter().find_map(|c| match c {
                    XmlNode::Element { children: tc, .. } if node_local(c) == "t" => {
                        tc.iter().find_map(|cc| match cc {
                            XmlNode::Text { text, .. } => Some(text.clone()),
                            _ => None,
                        })
                    }
                    _ => None,
                })
            })
        }
        "inlineStr" => first_text(node, "is"),
        _ => first_text(node, "v"),
    }
}

/// Header-row column names for a new table; falls back to "Column{i}".
fn header_column_names(sheet_doc: &XmlDocument, package: &OpcPackage, range: &str) -> Vec<String> {
    let (lo, hi) = match range_cols(range) {
        Some(v) => v,
        None => return vec!["Column1".to_string()],
    };
    let shared = package
        .parts
        .iter()
        .find(|p| p.uri == "xl/sharedStrings.xml")
        .and_then(|p| parse_xml(&p.data).ok());
    // First row of the range: find row elements, take the one whose r attr
    // equals the range's start row (default 1).
    let start_row = range
        .split(':')
        .next()
        .and_then(|s| {
            s.chars()
                .skip_while(|c| c.is_ascii_alphabetic())
                .collect::<String>()
                .parse::<usize>()
                .ok()
        })
        .unwrap_or(1);
    let mut names: Vec<String> = Vec::new();
    let mut stack = vec![&sheet_doc.root];
    let mut target_row: Option<&XmlNode> = None;
    while let Some(n) = stack.pop() {
        if let XmlNode::Element {
            name,
            attributes,
            children,
            ..
        } = n
        {
            if name.local_name == "row"
                && attr_local(attributes, "r")
                    .map(|v| v == &start_row.to_string())
                    .unwrap_or(false)
            {
                target_row = Some(n);
                break;
            }
            stack.extend(children.iter().rev());
        }
    }
    if let Some(XmlNode::Element {
        children: cells, ..
    }) = target_row
    {
        for c in cells {
            if node_local(c) != "c" {
                continue;
            }
            if let Some(cell_r) = node_attr_qname(c, "r") {
                if let Some(col) = cell_col(cell_r) {
                    if col >= lo && col <= hi {
                        let text = cell_text(c, &shared)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| format!("Column{}", col + 1));
                        names.push(text);
                    }
                }
            }
        }
    }
    if names.is_empty() {
        names = ((lo + 1)..=(hi + 1))
            .map(|i| format!("Column{}", i))
            .collect();
    }
    // de-duplicate (table column names must be unique)
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for n in names.iter_mut() {
        let mut candidate = n.clone();
        let mut k = 2;
        while !seen.insert(candidate.clone()) {
            candidate = format!("{}_{}", n, k);
            k += 1;
        }
        *n = candidate;
    }
    names
}

/// Full CT_Table part bytes for AddTable.
fn build_table_xml(
    table_id: usize,
    name: &str,
    display_name: &str,
    range: &str,
    columns: &[String],
) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(XML_PROLOG);
    s.push_str(&format!(
        "<table xmlns=\"{}\" id=\"{}\" name=\"{}\" displayName=\"{}\" ref=\"{}\" totalsRowShown=\"0\">",
        SS_NS,
        table_id,
        escape_xml_attr(name),
        escape_xml_attr(display_name),
        escape_xml_attr(range)
    ));
    s.push_str(&format!("<autoFilter ref=\"{}\"/>", escape_xml_attr(range)));
    s.push_str(&format!("<tableColumns count=\"{}\">", columns.len()));
    for (i, cname) in columns.iter().enumerate() {
        s.push_str(&format!(
            "<tableColumn id=\"{}\" name=\"{}\"/>",
            i + 1,
            escape_xml_attr(cname)
        ));
    }
    s.push_str("</tableColumns>");
    s.push_str(
        "<tableStyleInfo name=\"TableStyleLight1\" showFirstColumn=\"0\" showLastColumn=\"0\" showRowStripes=\"0\" showColumnStripes=\"0\"/>",
    );
    s.push_str("</table>");
    s.into_bytes()
}

/// A1 (INV-2): the Error diagnostic for a route whose element target matched
/// nothing — the batch is refused instead of reporting a silent no-op.
fn element_not_found_diag(elem: &ElementId) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-081",
        Severity::Error,
        format!(
            "Element '{}' not found in the target part — refusing a silent no-op",
            elem.as_str()
        ),
    )
}

/// A3: the formula-cell refusal diagnostic (INV-2).  Setting a value on a cell
/// carrying `<f>` would either silently contradict the formula (replacing the
/// cached `<v>`) or corrupt a numeric cache with a string, so the route refuses.
fn formula_cell_refusal_diag(cell: &ElementId) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-084",
        Severity::Error,
        format!(
            "set_cell_value: cell '{}' holds a formula — refusing; a value replacement would silently contradict the formula or corrupt its cached result",
            cell.as_str()
        ),
    )
}

/// A5 (audit V5): the formula-cell refusal diagnostic for `set_cell_rich`
/// (INV-2).  Mirrors [`formula_cell_refusal_diag`] (OOX-E-084): a rich write
/// onto a `<f>`-bearing cell would silently contradict the formula or corrupt
/// its cached result, so the route refuses instead.
fn rich_formula_cell_refusal_diag(cell: &ElementId) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-086",
        Severity::Error,
        format!(
            "set_cell_rich: cell '{}' holds a formula — refusing; rich content would silently contradict the formula or corrupt its cached result",
            cell.as_str()
        ),
    )
}

/// The seven ECMA-376 error literals a `t="e"` cell's `<v>` may hold.
const ERROR_LITERALS: [&str; 7] = [
    "#DIV/0!", "#N/A", "#NAME?", "#NULL!", "#NUM!", "#REF!", "#VALUE!",
];

/// A3: does `value` parse as a number Excel accepts in a `t="n"` `<v>`?
///
/// Deliberately strict and conservative: non-empty, no whitespace anywhere,
/// and a finite `f64` parse.  Accepts "42", "3.14", "-3", "1e5", ".5",
/// "1.5e-3"; rejects " 12 " (whitespace), "0x10" (hex), "1,000" (comma),
/// "inf"/"NaN" (non-finite) and "" (empty).  The conservative direction is
/// safe: a value misread as a string converts to inlineStr (always loadable),
/// whereas a string misread as a number would emit unloadable XML.
fn parses_as_xlsx_number(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && value.parse::<f64>().map_or(false, |f| f.is_finite())
}

/// A3: a `t="b"` cell's `<v>` holds exactly "0" or "1".
fn is_bool_value(value: &str) -> bool {
    value == "0" || value == "1"
}

/// A3: is `value` one of the ECMA-376 error literals (a valid `t="e"` `<v>`)?
fn is_error_literal(value: &str) -> bool {
    ERROR_LITERALS.contains(&value)
}

/// A3: classify the `set_cell_value` decision for cell `cell_id` in worksheet
/// `root`.  `None` when no element carries this reference or the cell is empty
/// (no `<v>`/`<is>`/`<f>`) — the caller then refuses with OOX-E-081 (creating
/// cell content where none exists is out of scope).
fn classify_cell_value(
    root: &XmlNode,
    cell_id: &ElementId,
    value: &str,
) -> Option<CellValueDecision> {
    find_cell_decision(root, cell_id, value)
}

/// Depth-first search for the first element whose `r` attribute is `cell_id`
/// (worksheet cell refs are letter+digit, so they never collide with a row's
/// numeric `r`), then decide.  Mirrors the pre-A3 `find_cell_value_node`
/// matching so the ReplaceText spans stay byte-identical.
fn find_cell_decision(
    node: &XmlNode,
    cell_id: &ElementId,
    value: &str,
) -> Option<CellValueDecision> {
    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    {
        if attributes
            .get(&TagName::local("r"))
            .is_some_and(|r| r == cell_id.as_str())
        {
            return cell_decision(attributes, children, value);
        }
        for child in children {
            if let Some(decision) = find_cell_decision(child, cell_id, value) {
                return Some(decision);
            }
        }
    }
    None
}

/// A3: the decision for a located `<c>` element given its attributes, children
/// and the incoming value.  See [`CellValueDecision`] for the kinds; the
/// invariant is that a value is only spliced into a cell whose type accepts it,
/// otherwise the cell converts to a string type or the op refuses.
fn cell_decision(
    attributes: &BTreeMap<TagName, String>,
    children: &[XmlNode],
    value: &str,
) -> Option<CellValueDecision> {
    let cell_type = attributes.get(&TagName::local("t")).map(|v| v.as_str());
    let mut has_formula = false;
    let mut value_span: Option<ByteSpan> = None;
    let mut inline_span: Option<ByteSpan> = None;
    let mut inline_has_runs = false;
    for child in children {
        let local = node_local(child);
        if local == "f" {
            has_formula = true;
        } else if local == "v" && value_span.is_none() {
            if let XmlNode::Element {
                children: inner, ..
            } = child
            {
                value_span = first_text_child_span(inner);
            }
        } else if local == "is" {
            if let XmlNode::Element {
                children: inner, ..
            } = child
            {
                if inline_span.is_none() {
                    inline_span = find_first_text_span_in(inner);
                }
                // G1 (X1): a rich `<is>` carries `<r>` runs — track it so the
                // value-typed route rewrites the WHOLE `<is>` instead of
                // splicing only the first run's text.
                if !inline_has_runs && inner.iter().any(|c| node_local(c) == "r") {
                    inline_has_runs = true;
                }
            }
        }
    }
    // A formula cell is never touched — honest refusal (INV-2).
    if has_formula {
        return Some(CellValueDecision::RefuseFormula);
    }
    let has_content = value_span.is_some() || inline_span.is_some();
    match cell_type {
        // A2: shared strings — the structural SST append + repoint.
        Some("s") => Some(CellValueDecision::SharedString),
        // inlineStr already holds a string — splice the `<is><t>` text.
        // G1 (X1): a RICH inlineStr (`<is><r>…`) must NOT take the first-text
        // splice — that replaced only the first run's `<t>` and left the
        // remaining formatting runs in place, so the read-back value was the
        // concatenation of the new text and the stale runs.  A value-typed op
        // replaces the whole `<is>` content with one plain run instead (the
        // A3 `ConvertToInlineStr` structural route does exactly that).
        Some("inlineStr") if inline_has_runs && inline_span.is_some() => {
            Some(CellValueDecision::ConvertToInlineStr)
        }
        Some("inlineStr") => inline_span.map(CellValueDecision::ReplaceText),
        // boolean: only "0"/"1" are a valid `<v>`; anything else converts.
        Some("b") => {
            if is_bool_value(value) {
                value_span.map(CellValueDecision::ReplaceText)
            } else if has_content {
                Some(CellValueDecision::ConvertToInlineStr)
            } else {
                None
            }
        }
        // error: only the ECMA-376 literals are a valid `<v>`; else convert.
        Some("e") => {
            if is_error_literal(value) {
                value_span.map(CellValueDecision::ReplaceText)
            } else if has_content {
                Some(CellValueDecision::ConvertToInlineStr)
            } else {
                None
            }
        }
        // t="str" holds a string result — any value splices into `<v>`.
        Some("str") => {
            if let Some(span) = value_span {
                Some(CellValueDecision::ReplaceText(span))
            } else if has_content {
                Some(CellValueDecision::ConvertToInlineStr)
            } else {
                None
            }
        }
        // numeric (untyped default, t="n", or t="d" date serial): a value that
        // parses as a number stays numeric; anything else converts (A3 core).
        Some("n") | None | Some("d") => {
            if let Some(span) = value_span {
                if parses_as_xlsx_number(value) {
                    Some(CellValueDecision::ReplaceText(span))
                } else {
                    Some(CellValueDecision::ConvertToInlineStr)
                }
            } else if has_content {
                Some(CellValueDecision::ConvertToInlineStr)
            } else {
                None
            }
        }
        // Unknown `t` — conservatively convert to a known-good string type.
        Some(_) => {
            if has_content {
                Some(CellValueDecision::ConvertToInlineStr)
            } else {
                None
            }
        }
    }
}

/// The span of the first `<v>` text child — the exact span the pre-A3 route
/// spliced, so ReplaceText output stays byte-identical for valid cases.
fn first_text_child_span(children: &[XmlNode]) -> Option<ByteSpan> {
    for child in children {
        if let XmlNode::Text { span, .. } = child {
            return Some(span.clone());
        }
    }
    None
}

/// A3: rewrite cell `cell` as `t="inlineStr"` holding `value` in
/// `<is><t>…</t></is>`.  The `r`/`s` attributes are preserved; any `<v>`/`<is>`
/// children are replaced.  Returns false when no cell carries this reference
/// (the caller then refuses — INV-2).
fn convert_cell_to_inline_str(root: &mut XmlNode, cell: &ElementId, value: &str) -> bool {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = root
    {
        if attributes
            .get(&TagName::local("r"))
            .is_some_and(|r| r == cell.as_str())
        {
            set_attr(attributes, "t", "inlineStr".to_string());
            children.retain(|c| {
                let local = node_local(c);
                local != "v" && local != "is"
            });
            let mut t_attrs = BTreeMap::new();
            if !value.is_empty()
                && (value.starts_with(char::is_whitespace) || value.ends_with(char::is_whitespace))
            {
                set_attr(&mut t_attrs, "xml:space", "preserve".to_string());
            }
            children.push(XmlNode::Element {
                name: mk_tag("is", &name.prefix),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: vec![XmlNode::Element {
                    name: mk_tag("t", &name.prefix),
                    attributes: t_attrs,
                    namespaces: vec![],
                    children: vec![XmlNode::Text {
                        text: escape_xml_text(value),
                        span: ByteSpan {
                            offset: 0,
                            length: value.len(),
                        },
                    }],
                    span: ByteSpan {
                        offset: 0,
                        length: 3,
                    },
                }],
                span: ByteSpan {
                    offset: 0,
                    length: 5,
                },
            });
            return true;
        }
        for child in children {
            if convert_cell_to_inline_str(child, cell, value) {
                return true;
            }
        }
    }
    false
}

/// A5: classify the `set_cell_rich` decision for cell `cell_id` in worksheet
/// `root`.  `None` when no element carries this reference or the cell is empty
/// (no `<v>`/`<is>`/`<f>`) — the caller then refuses with OOX-E-081 (creating
/// cell content where none exists is out of scope, mirroring
/// [`classify_cell_value`]).
fn classify_cell_rich(root: &XmlNode, cell_id: &ElementId) -> Option<CellRichDecision> {
    find_cell_rich_decision(root, cell_id)
}

/// Depth-first search for the first element whose `r` attribute is `cell_id`
/// (mirrors [`find_cell_decision`]'s matching — worksheet cell refs are
/// letter+digit, so they never collide with a row's numeric `r`).
fn find_cell_rich_decision(node: &XmlNode, cell_id: &ElementId) -> Option<CellRichDecision> {
    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    {
        if attributes
            .get(&TagName::local("r"))
            .is_some_and(|r| r == cell_id.as_str())
        {
            return cell_rich_decision(children);
        }
        for child in children {
            if let Some(decision) = find_cell_rich_decision(child, cell_id) {
                return Some(decision);
            }
        }
    }
    None
}

/// A5: the decision for a located `<c>` element.  A formula cell is refused
/// (INV-2); an empty cell yields `None` (the caller refuses); any cell
/// carrying content converges on [`CellRichDecision::WriteInlineRich`] — the
/// cell becomes `t="inlineStr"` with one rich `<is>` regardless of its current
/// type (see the [`CellRichDecision`] doc for why `t="s"` converts instead of
/// appending to the SST).
fn cell_rich_decision(children: &[XmlNode]) -> Option<CellRichDecision> {
    let mut has_formula = false;
    let mut has_content = false;
    for child in children {
        let local = node_local(child);
        if local == "f" {
            has_formula = true;
        } else if local == "v" || local == "is" {
            has_content = true;
        }
    }
    if has_formula {
        return Some(CellRichDecision::RefuseFormula);
    }
    if !has_content {
        return None;
    }
    Some(CellRichDecision::WriteInlineRich)
}

/// A5: rewrite cell `cell` as `t="inlineStr"` holding ONE `<is>` with rich
/// `<r>` runs built from `runs`.  The `r`/`s` attributes are preserved; any
/// `<v>`/`<is>` children are REPLACED (the audit-V5 fix: the pre-A5 route
/// APPENDED a second `<is>` beside the old content — schema-invalid, and
/// openpyxl read the OLD value).  Returns false when no cell carries this
/// reference (the caller then refuses — INV-2).
fn convert_cell_to_inline_rich(
    root: &mut XmlNode,
    cell: &ElementId,
    runs: &[gp_core::ir::CellRun],
) -> bool {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = root
    {
        if attributes
            .get(&TagName::local("r"))
            .is_some_and(|r| r == cell.as_str())
        {
            set_attr(attributes, "t", "inlineStr".to_string());
            children.retain(|c| {
                let local = node_local(c);
                local != "v" && local != "is"
            });
            children.push(rich_is_element(&name.prefix, runs));
            return true;
        }
        for child in children {
            if convert_cell_to_inline_rich(child, cell, runs) {
                return true;
            }
        }
    }
    false
}

/// A5: build the cell's single `<is>` element holding the op's runs as `<r>`
/// children (CT_R: optional `<rPr>` then `<t>`).  Elements carry the host
/// cell's namespace prefix.
fn rich_is_element(prefix: &Option<String>, runs: &[gp_core::ir::CellRun]) -> XmlNode {
    let children: Vec<XmlNode> = runs
        .iter()
        .map(|run| rich_run_element(prefix, run))
        .collect();
    XmlNode::Element {
        name: mk_tag("is", prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// A5: one `<r>` run — optional `<rPr>` (only when the run carries formatting)
/// followed by `<t>` with the escaped run text.  `xml:space="preserve"` is set
/// on any `<t>` whose text has leading/trailing whitespace (XML would otherwise
/// strip it).
fn rich_run_element(prefix: &Option<String>, run: &gp_core::ir::CellRun) -> XmlNode {
    let mut children: Vec<XmlNode> = Vec::new();
    if let Some(rpr) = rich_run_rpr(prefix, run) {
        children.push(rpr);
    }
    let mut t_attrs: BTreeMap<TagName, String> = BTreeMap::new();
    if !run.text.is_empty()
        && (run.text.starts_with(char::is_whitespace) || run.text.ends_with(char::is_whitespace))
    {
        set_attr(&mut t_attrs, "xml:space", "preserve".to_string());
    }
    children.push(XmlNode::Element {
        name: mk_tag("t", prefix),
        attributes: t_attrs,
        namespaces: vec![],
        children: vec![XmlNode::Text {
            text: escape_xml_text(&run.text),
            span: ByteSpan {
                offset: 0,
                length: run.text.len(),
            },
        }],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    });
    XmlNode::Element {
        name: mk_tag("r", prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// A5: the `<rPr>` for a run, or `None` when the run carries no formatting.
/// Run-schema → rPr mapping (the [`gp_core::ir::CellRun`] schema is the
/// contract): `bold` → `<b/>` / `<b val="0"/>`, `strikethrough` →
/// `<strike/>` / `<strike val="0"/>`, `size` → `<sz val="…"/>`, `color`
/// (6-digit RGB) → `<color rgb="00RRGGBB"/>` (openpyxl's ARGB convention).
/// Element order follows CT_Font (b, strike, sz, color).  Italic and font name
/// are NOT part of the run schema and are never emitted.
fn rich_run_rpr(prefix: &Option<String>, run: &gp_core::ir::CellRun) -> Option<XmlNode> {
    let mut rp_children: Vec<XmlNode> = Vec::new();
    if let Some(bold) = run.bold {
        rp_children.push(bool_prop_element(prefix, "b", bold));
    }
    if let Some(strike) = run.strikethrough {
        rp_children.push(bool_prop_element(prefix, "strike", strike));
    }
    if let Some(size) = run.size {
        let mut attrs: BTreeMap<TagName, String> = BTreeMap::new();
        set_attr(&mut attrs, "val", format_xlsx_points(size));
        rp_children.push(XmlNode::Element {
            name: mk_tag("sz", prefix),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        });
    }
    if let Some(color) = run.color.as_deref() {
        let mut attrs: BTreeMap<TagName, String> = BTreeMap::new();
        set_attr(&mut attrs, "rgb", normalize_xlsx_color(color));
        rp_children.push(XmlNode::Element {
            name: mk_tag("color", prefix),
            attributes: attrs,
            namespaces: vec![],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        });
    }
    if rp_children.is_empty() {
        return None;
    }
    Some(XmlNode::Element {
        name: mk_tag("rPr", prefix),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: rp_children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    })
}

/// A5: a CT_BooleanProperty element — `<b/>` when true, `<b val="0"/>` when
/// explicitly false (openpyxl reads both back; the `val="0"` form preserves
/// the op's explicit-false intent instead of silently dropping it).
fn bool_prop_element(prefix: &Option<String>, local: &str, value: bool) -> XmlNode {
    let mut attrs: BTreeMap<TagName, String> = BTreeMap::new();
    if !value {
        set_attr(&mut attrs, "val", "0".to_string());
    }
    XmlNode::Element {
        name: mk_tag(local, prefix),
        attributes: attrs,
        namespaces: vec![],
        children: vec![],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// A5: format a point size for `<sz val>` — integral values print without a
/// decimal (11.0 → "11"), fractional values use Rust's shortest round-trip
/// representation (12.5 → "12.5").
fn format_xlsx_points(size: f64) -> String {
    if size.is_finite() && size.fract() == 0.0 {
        format!("{}", size as i64)
    } else {
        format!("{}", size)
    }
}

/// A5: normalize a CellRun color to the `<color rgb>` attribute value.  The
/// run schema documents 6-digit RGB; openpyxl's own writer prefixes "00" (its
/// ARGB convention) and its reader returns the 8-digit form, so a 6-digit
/// input becomes "00"+rgb.  An already-8-digit hex value passes through; any
/// other string is emitted verbatim (the schema does not constrain the value
/// beyond being a string).
fn normalize_xlsx_color(color: &str) -> String {
    let all_hex = color.chars().all(|c| c.is_ascii_hexdigit());
    if color.len() == 8 && all_hex {
        color.to_string()
    } else if color.len() == 6 && all_hex {
        format!("00{color}")
    } else {
        color.to_string()
    }
}

/// A2 (audit V1): repoint a shared-string cell's `<v>` text to `index`
/// (the cell keeps `t="s"` — the `<v>` is an SST index, never literal
/// text).  A `<v>` absent from the cell is inserted at the CT_Cell schema
/// position (after any `<f>`, else first).  Returns false when no cell with
/// this reference carries `t="s"` — callers treat that as an internal
/// inconsistency between the two passes and refuse (INV-2).
fn set_shared_string_cell_v(root: &mut XmlNode, cell: &ElementId, index: usize) -> bool {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = root
    {
        if attributes
            .get(&TagName::local("r"))
            .is_some_and(|r| r == cell.as_str())
            && attributes
                .get(&TagName::local("t"))
                .is_some_and(|t| t == "s")
        {
            let text = index.to_string();
            match children.iter().position(|c| node_local(c) == "v") {
                Some(i) => {
                    if let XmlNode::Element { children: vc, .. } = &mut children[i] {
                        vc.clear();
                        vc.push(XmlNode::Text {
                            text,
                            span: ByteSpan {
                                offset: 0,
                                length: 1,
                            },
                        });
                    }
                }
                None => {
                    let pos = children
                        .iter()
                        .position(|c| node_local(c) == "f")
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    children.insert(
                        pos,
                        XmlNode::Element {
                            name: mk_tag("v", &name.prefix),
                            attributes: BTreeMap::new(),
                            namespaces: vec![],
                            children: vec![XmlNode::Text {
                                text,
                                span: ByteSpan {
                                    offset: 0,
                                    length: 1,
                                },
                            }],
                            span: ByteSpan {
                                offset: 0,
                                length: 3,
                            },
                        },
                    );
                }
            }
            return true;
        }
        for child in children {
            if set_shared_string_cell_v(child, cell, index) {
                return true;
            }
        }
    }
    false
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::super::xlsx::test_fixtures;
    use super::*;

    /// Decoded text of one part of a patched output package (A2 tests).
    fn a2_part_str(pkg: &super::super::opc::OpcPackage, uri: &str) -> String {
        String::from_utf8_lossy(
            &pkg.parts
                .iter()
                .find(|p| p.uri == uri)
                .unwrap_or_else(|| panic!("{uri} present in output"))
                .data,
        )
        .into_owned()
    }

    /// test_xlsx_writer_creates.
    #[test]
    fn test_xlsx_writer_creates() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let writer = XlsxPatchWriter::new(&package, Vec::new());
        assert!(writer.ops.is_empty());
    }

    /// test_xlsx_write_empty_ops.
    #[test]
    fn test_xlsx_write_empty_ops() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let writer = XlsxPatchWriter::new(&package, Vec::new());
        let result = writer.write();
        assert!(result.is_ok());
    }

    /// A2 (audit V1, supersedes A1's refusal test): `set_cell_value` on a
    /// `t="s"` (shared-string) cell now WORKS — a new `<si>` is appended to
    /// `xl/sharedStrings.xml` (uniqueCount bumped, `count` untouched: it
    /// counts cell references, and a repoint changes none) and the cell's
    /// `<v>` is repointed to the new index.  A1 refused this case (OOX-E-082)
    /// because the pre-A1 route corrupted the workbook; A2 fixes the route,
    /// so the honest outcome is a correct multi-part mutation.
    #[test]
    fn test_a2_shared_string_cell_updated() {
        let pkg = test_fixtures::create_xlsx_with_formulas_and_merges();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: "world".to_string(),
        };
        let writer = XlsxPatchWriter::new(&package, vec![op]);
        let pr = writer
            .write()
            .expect("t=\"s\" cell must be updated, not refused");
        assert!(
            !pr.diagnostics.iter().any(|d| d.severity == Severity::Error),
            "unexpected diagnostics: {:?}",
            pr.diagnostics
        );
        // Both parts are in the commit's changed set.
        assert!(
            pr.modified_parts
                .iter()
                .any(|u| u == "xl/worksheets/sheet1.xml"),
            "sheet part must be reported changed: {:?}",
            pr.modified_parts
        );
        assert!(
            pr.modified_parts
                .iter()
                .any(|u| u == "xl/sharedStrings.xml"),
            "sharedStrings part must be reported changed: {:?}",
            pr.modified_parts
        );
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sst = a2_part_str(&out, "xl/sharedStrings.xml");
        // The new string is appended; the table grew 4 → 5 entries.
        assert!(
            sst.contains("<si><t>world</t></si>"),
            "new <si> missing: {sst}"
        );
        assert!(sst.contains(r#"uniqueCount="5""#), "uniqueCount: {sst}");
        // `count` counts t="s" cell references — a repoint changes none.
        assert!(sst.contains(r#"count="4""#), "count must stay 4: {sst}");
        assert_eq!(sst.matches("<si>").count(), 5, "si count: {sst}");
        // The cell is repointed to the new index and keeps t="s".
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="A1" t="s"><v>4</v></c>"#),
            "A1 must point at index 4: {sheet}"
        );
        // Untouched cells keep their indices (B1 still si 1 = "Header2").
        assert!(
            sheet.contains(r#"<c r="B1" t="s"><v>1</v></c>"#),
            "B1 must be untouched: {sheet}"
        );
        // The numeric path is untouched.
        assert!(
            sheet.contains(r#"<c r="A2" t="n"><v>10</v></c>"#),
            "numeric cell must be untouched: {sheet}"
        );
    }

    /// A2: two `t="s"` cells in ONE batch get distinct SST indices (the doc
    /// accumulates in the structural context; both ops never claim index N).
    #[test]
    fn test_a2_shared_string_batch_two_cells() {
        let pkg = test_fixtures::create_xlsx_with_formulas_and_merges();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let ops = vec![
            PatchOp::SetCellValue {
                cell: ElementId::from_str("A1"),
                value: "first".to_string(),
            },
            PatchOp::SetCellValue {
                cell: ElementId::from_str("B1"),
                value: "second".to_string(),
            },
        ];
        let writer = XlsxPatchWriter::new(&package, ops);
        let pr = writer.write().expect("batch must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sst = a2_part_str(&out, "xl/sharedStrings.xml");
        assert!(sst.contains("<si><t>first</t></si>"), "sst: {sst}");
        assert!(sst.contains("<si><t>second</t></si>"), "sst: {sst}");
        assert_eq!(sst.matches("<si>").count(), 6, "sst: {sst}");
        assert!(sst.contains(r#"uniqueCount="6""#), "sst: {sst}");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        // A1 → index 4 ("first"), B1 → index 5 ("second"): distinct.
        assert!(
            sheet.contains(r#"<c r="A1" t="s"><v>4</v></c>"#),
            "A1: {sheet}"
        );
        assert!(
            sheet.contains(r#"<c r="B1" t="s"><v>5</v></c>"#),
            "B1: {sheet}"
        );
    }

    /// A2: a value with leading/trailing whitespace lands in an `<si>` whose
    /// `<t>` carries `xml:space="preserve"` (Excel's own encoding).
    #[test]
    fn test_a2_shared_string_whitespace_preserved() {
        let pkg = test_fixtures::create_xlsx_with_formulas_and_merges();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: " padded ".to_string(),
        };
        let writer = XlsxPatchWriter::new(&package, vec![op]);
        let pr = writer.write().expect("must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sst = a2_part_str(&out, "xl/sharedStrings.xml");
        assert!(
            sst.contains(r#"<t xml:space="preserve"> padded </t>"#),
            "whitespace value must keep xml:space=preserve: {sst}"
        );
    }

    /// A2: the appended text is XML-escaped (& < >).
    #[test]
    fn test_a2_shared_string_escaping() {
        let pkg = test_fixtures::create_xlsx_with_formulas_and_merges();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: "a & b <c>".to_string(),
        };
        let writer = XlsxPatchWriter::new(&package, vec![op]);
        let pr = writer.write().expect("must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sst = a2_part_str(&out, "xl/sharedStrings.xml");
        assert!(
            sst.contains("<si><t>a &amp; b &lt;c&gt;</t></si>"),
            "text must be escaped: {sst}"
        );
    }

    /// A2 residual refusal: a `t="s"` cell in a workbook with NO
    /// `xl/sharedStrings.xml` is a broken workbook — honest OOX-E-083
    /// refusal (INV-2), never a silent corruption.
    #[test]
    fn test_a2_shared_string_missing_sst_refused() {
        // Hand-built package: sheet1 has a t="s" cell, no SST part exists.
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        use std::io::Write;
        writer
            .start_file("[Content_Types].xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  </Types>",
            )
            .unwrap();
        writer
            .start_file("_rels/.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/workbook.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
                  </workbook>",
            )
            .unwrap();
        writer
            .start_file("xl/_rels/workbook.xml.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/worksheets/sheet1.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData><row r=\"1\"><c r=\"A1\" t=\"s\"><v>0</v></c></row></sheetData>\
                  </worksheet>",
            )
            .unwrap();
        let pkg = writer.finish().unwrap().into_inner();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: "world".to_string(),
        };
        let writer = XlsxPatchWriter::new(&package, vec![op]);
        match writer.write() {
            Ok(pr) => panic!(
                "t=\"s\" cell without an SST part must be refused with OOX-E-083, got Ok: {:?}",
                pr.diagnostics
            ),
            Err(diags) => assert!(
                diags
                    .iter()
                    .any(|d| d.code == "OOX-E-083" && d.severity == Severity::Error),
                "expected OOX-E-083 Error refusal, got: {:?}",
                diags
                    .iter()
                    .map(|d| (&d.code, &d.message))
                    .collect::<Vec<_>>()
            ),
        }
    }

    /// A2: the numeric/inlineStr span-mutation path is undisturbed — a
    /// numeric cell edit produces NO sharedStrings mutation.
    #[test]
    fn test_a2_numeric_cell_path_untouched() {
        let pkg = test_fixtures::create_xlsx_with_formulas_and_merges();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A2"),
            value: "99".to_string(),
        };
        let writer = XlsxPatchWriter::new(&package, vec![op]);
        let pr = writer.write().expect("numeric cell edit must apply");
        assert!(
            !pr.modified_parts
                .iter()
                .any(|u| u == "xl/sharedStrings.xml"),
            "numeric edit must not touch the SST: {:?}",
            pr.modified_parts
        );
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains("<v>99</v>"), "sheet: {sheet}");
    }

    /// A3: a minimal hand-built workbook carrying one cell of each type the
    /// type matrix needs — A1 numeric (untyped), B1 inlineStr, C1 boolean,
    /// D1 error, E1 formula-string (t="str", no `<f>`), F1 formula (cached
    /// `<v>`), G1 empty.  No sharedStrings part (the `t="s"` path is covered
    /// by the A2 tests against `create_xlsx_with_formulas_and_merges`).
    fn type_matrix_package() -> super::super::opc::OpcPackage {
        single_sheet_package(
            b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData><row r=\"1\">\
              <c r=\"A1\"><v>42</v></c>\
              <c r=\"B1\" t=\"inlineStr\"><is><t>text</t></is></c>\
              <c r=\"C1\" t=\"b\"><v>1</v></c>\
              <c r=\"D1\" t=\"e\"><v>#DIV/0!</v></c>\
              <c r=\"E1\" t=\"str\"><v>result</v></c>\
              <c r=\"F1\"><f>SUM(A2:A3)</f><v>7</v></c>\
              <c r=\"G1\"/>\
              </row></sheetData>\
              </worksheet>",
        )
    }

    /// G1 (X1) fixture: a minimal single-worksheet package around the given
    /// sheet1.xml bytes (Content_Types, package rels, workbook + rels).
    fn single_sheet_package(sheet_xml: &[u8]) -> super::super::opc::OpcPackage {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        use std::io::Write;
        writer
            .start_file("[Content_Types].xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  </Types>",
            )
            .unwrap();
        writer
            .start_file("_rels/.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/workbook.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
                  </workbook>",
            )
            .unwrap();
        writer
            .start_file("xl/_rels/workbook.xml.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/worksheets/sheet1.xml", test_fixtures::opts())
            .unwrap();
        writer.write_all(sheet_xml).unwrap();
        let pkg = writer.finish().unwrap().into_inner();
        super::super::opc::parse_opc(&pkg).expect("single-sheet package parses")
    }

    /// G1 (X1) fixture: A1 is a RICH inlineStr cell — `t="inlineStr"` with an
    /// `<is>` carrying multiple `<r>` runs (the shape openpyxl writes for a
    /// `CellRichText` value), with a style attr to prove preservation.  B1 is
    /// a plain inlineStr (the ReplaceText path must stay undisturbed), C1 is
    /// a formula cell (refusal must stay), D1 is an inlineStr with NO `<is>`
    /// (honest refusal — content creation is out of scope).
    fn rich_inlinestr_package() -> super::super::opc::OpcPackage {
        single_sheet_package(
            b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
              <sheetData><row r=\"1\">\
              <c r=\"A1\" t=\"inlineStr\" s=\"7\"><is><r><rPr><b/></rPr><t>VIA-ID-A1</t></r><r><rPr><i/></rPr><t xml:space=\"preserve\"> red plain</t></r></is></c>\
              <c r=\"B1\" t=\"inlineStr\"><is><t>text</t></is></c>\
              <c r=\"C1\"><f>SUM(A2:A3)</f><v>7</v></c>\
              <c r=\"D1\" t=\"inlineStr\"/>\
              </row></sheetData>\
              </worksheet>",
        )
    }

    /// Apply a single `set_cell_value` to the type-matrix workbook and return
    /// the re-parsed output package (panics with the diagnostics on refusal —
    /// callers that expect refusal use the `…_refused` tests instead).
    fn a3_apply(
        package: &super::super::opc::OpcPackage,
        cell: &str,
        value: &str,
    ) -> super::super::opc::OpcPackage {
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str(cell),
            value: value.to_string(),
        };
        let pr = XlsxPatchWriter::new(package, vec![op])
            .write()
            .unwrap_or_else(|d| {
                panic!(
                    "set_cell_value({cell}, {value:?}) must apply, got: {:?}",
                    d.iter().map(|x| &x.code).collect::<Vec<_>>()
                )
            });
        super::super::opc::parse_opc(&pr.output).expect("output parses")
    }

    /// A3 core fix: a string value onto a numeric (untyped) cell converts it to
    /// `t="inlineStr"` — never `<v>literal</v>` on a `t="n"` cell (the audit-V1
    /// corruption class: openpyxl/Excel read an untyped `<v>` as a number).
    #[test]
    fn test_a3_numeric_cell_string_value_converts() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "A1", "a & b <c>");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="A1" t="inlineStr"><is><t>a &amp; b &lt;c&gt;</t></is></c>"#),
            "A1 must become a loadable, escaped inlineStr: {sheet}"
        );
        assert!(!sheet.contains("<v>42</v>"), "stale numeric <v>: {sheet}");
    }

    /// A3: a numeric-looking value on a numeric cell keeps the numeric path
    /// (ReplaceText `<v>`, no type change, no inlineStr).
    #[test]
    fn test_a3_numeric_cell_numeric_value_stays() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "A1", "99");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="A1"><v>99</v></c>"#),
            "numeric value must stay numeric: {sheet}"
        );
        assert!(
            !sheet.contains(r#"<c r="A1" t="inlineStr""#),
            "must not convert: {sheet}"
        );
    }

    /// A3: inlineStr cells splice their `<is><t>` text in place (no conversion).
    #[test]
    fn test_a3_inlinestr_cell_string_replaces() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "B1", "new");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="B1" t="inlineStr"><is><t>new</t></is></c>"#),
            "inlineStr must splice in place: {sheet}"
        );
    }

    /// G1 (X1): `set_cell_value` on a RICH inlineStr cell (`<is>` with `<r>`
    /// runs) must replace the WHOLE `<is>` content with one plain run — never
    /// splice only the first run's text and leave the stale formatting runs
    /// behind (the read-back value would be the concatenation of the new text
    /// and the leftover runs).
    #[test]
    fn test_g1_rich_inlinestr_whole_is_replaced() {
        let package = rich_inlinestr_package();
        let out = a3_apply(&package, "A1", "requested");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains("<is><t>requested</t></is>"),
            "whole <is> must become one plain run: {sheet}"
        );
        assert!(!sheet.contains("<r>"), "stale rich runs survived: {sheet}");
        assert!(
            !sheet.contains("red plain"),
            "stale run text survived: {sheet}"
        );
        assert!(
            sheet.contains(r#"t="inlineStr""#),
            "cell must stay inlineStr: {sheet}"
        );
        assert!(
            sheet.contains(r#"s="7""#),
            "style attr must be preserved: {sheet}"
        );
        // Untouched cells survive.
        assert!(sheet.contains(r#"<c r="B1" t="inlineStr"><is><t>text</t></is></c>"#));
    }

    /// G1 (X1): the plain-inlineStr splice path is undisturbed by the rich-run
    /// detection (byte-identical in-place ReplaceText, no conversion churn).
    #[test]
    fn test_g1_plain_inlinestr_still_splices() {
        let package = rich_inlinestr_package();
        let out = a3_apply(&package, "B1", "new");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="B1" t="inlineStr"><is><t>new</t></is></c>"#),
            "plain inlineStr must still splice in place: {sheet}"
        );
    }

    /// G1 (X1) edges: a formula cell is still refused (OOX-E-084) and an
    /// inlineStr cell with NO `<is>` content is still an honest refusal
    /// (OOX-E-081 — content creation is out of scope).
    #[test]
    fn test_g1_rich_inlinestr_edges_refuse_honestly() {
        let package = rich_inlinestr_package();
        for (cell, code) in [("C1", "OOX-E-084"), ("D1", "OOX-E-081")] {
            let op = PatchOp::SetCellValue {
                cell: ElementId::from_str(cell),
                value: "x".to_string(),
            };
            let result = XlsxPatchWriter::new(&package, vec![op]).write();
            match result {
                Ok(pr) => panic!(
                    "set_cell_value({cell}) must be refused with {code}, got Ok: {:?}",
                    pr.diagnostics
                ),
                Err(diags) => assert!(
                    diags
                        .iter()
                        .any(|d| d.code == code && d.severity == Severity::Error),
                    "expected {code} for {cell}, got: {:?}",
                    diags.iter().map(|d| &d.code).collect::<Vec<_>>()
                ),
            }
        }
    }

    /// A3: a boolean cell keeps `t="b"` for a valid 0/1 value.
    #[test]
    fn test_a3_bool_cell_valid_value_stays() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "C1", "0");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="C1" t="b"><v>0</v></c>"#),
            "boolean 0 must stay t=\"b\": {sheet}"
        );
    }

    /// A3: a non-boolean value on a boolean cell converts to inlineStr.
    #[test]
    fn test_a3_bool_cell_string_value_converts() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "C1", "yes");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="C1" t="inlineStr"><is><t>yes</t></is></c>"#),
            "boolean cell with a string must convert: {sheet}"
        );
    }

    /// A3: an error cell keeps `t="e"` for a valid ECMA-376 error literal.
    #[test]
    fn test_a3_error_cell_literal_stays() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "D1", "#N/A");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="D1" t="e"><v>#N/A</v></c>"#),
            "error literal must stay t=\"e\": {sheet}"
        );
    }

    /// A3: a non-error value on an error cell converts to inlineStr.
    #[test]
    fn test_a3_error_cell_string_value_converts() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "D1", "oops");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="D1" t="inlineStr"><is><t>oops</t></is></c>"#),
            "error cell with a string must convert: {sheet}"
        );
    }

    /// A3: a t="str" cell (string result, no formula) splices any value into
    /// its `<v>` — the type already accepts strings.
    #[test]
    fn test_a3_str_cell_string_replaces() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "E1", "new");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<c r="E1" t="str"><v>new</v></c>"#),
            "t=\"str\" must splice in place: {sheet}"
        );
    }

    /// A3: a formula cell is refused (OOX-E-084) — replacing its cached `<v>`
    /// would silently contradict the formula (INV-2), never a silent corruption.
    #[test]
    fn test_a3_formula_cell_refused() {
        let package = type_matrix_package();
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("F1"),
            value: "x".to_string(),
        };
        match XlsxPatchWriter::new(&package, vec![op]).write() {
            Ok(pr) => panic!(
                "formula cell must be refused with OOX-E-084, got Ok: {:?}",
                pr.diagnostics
            ),
            Err(diags) => assert!(
                diags
                    .iter()
                    .any(|d| d.code == "OOX-E-084" && d.severity == Severity::Error),
                "expected OOX-E-084 Error refusal, got: {:?}",
                diags
                    .iter()
                    .map(|d| (&d.code, &d.message))
                    .collect::<Vec<_>>()
            ),
        }
    }

    /// A3: an empty `<c/>` is refused (OOX-E-081) — cell creation is out of
    /// scope; the A1 honest-refusal behavior is preserved.
    #[test]
    fn test_a3_empty_cell_refused() {
        let package = type_matrix_package();
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("G1"),
            value: "x".to_string(),
        };
        match XlsxPatchWriter::new(&package, vec![op]).write() {
            Ok(pr) => panic!(
                "empty cell must be refused with OOX-E-081, got Ok: {:?}",
                pr.diagnostics
            ),
            Err(diags) => assert!(
                diags
                    .iter()
                    .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
                "expected OOX-E-081 Error refusal, got: {:?}",
                diags
                    .iter()
                    .map(|d| (&d.code, &d.message))
                    .collect::<Vec<_>>()
            ),
        }
    }

    /// A3: a converted cell's value is XML-escaped and keeps
    /// `xml:space="preserve"` when it carries leading/trailing whitespace.
    #[test]
    fn test_a3_conversion_escaping_and_whitespace() {
        let package = type_matrix_package();
        let out = a3_apply(&package, "A1", " pad & <x> ");
        let sheet = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet.contains(r#"<t xml:space="preserve"> pad &amp; &lt;x&gt; </t>"#),
            "converted value must be escaped + whitespace-preserved: {sheet}"
        );
    }

    /// A3: `parses_as_xlsx_number` is strict — the decided answers for the
    /// ambiguous forms the task calls out ("1e5", "0x10", " 12 ").
    #[test]
    fn test_a3_number_parse_strictness() {
        assert!(parses_as_xlsx_number("42"));
        assert!(parses_as_xlsx_number("3.14"));
        assert!(parses_as_xlsx_number("-3"));
        assert!(parses_as_xlsx_number("1e5")); // scientific notation: valid <v>
        assert!(parses_as_xlsx_number(".5"));
        assert!(!parses_as_xlsx_number("0x10")); // hex: not an Excel <v> number
        assert!(!parses_as_xlsx_number(" 12 ")); // whitespace: not a bare <v> number
        assert!(!parses_as_xlsx_number("12 "));
        assert!(!parses_as_xlsx_number("1,000"));
        assert!(!parses_as_xlsx_number("inf"));
        assert!(!parses_as_xlsx_number("NaN"));
        assert!(!parses_as_xlsx_number(""));
        assert!(!parses_as_xlsx_number("a & b"));
    }

    // =========================================================================
    // A11 (OD3-B): inspect-emitted id addressing — native ref FIRST, then the
    // mirrored id index; a genuinely unknown id refuses with OOX-E-081 (A1
    // doctrine).  The V15 defect: `inspect` emits content-hash cell ids but
    // the write routes matched only the native `r` attribute, so an
    // inspect-emitted id silently no-oped (pre-A1) / refused (post-A1).
    // =========================================================================

    /// The index key for a fixture cell must equal the id ir_convert's
    /// `build_cell_node` computes — i.e. EXACTLY what `inspect` emits.  The
    /// expected id is recomputed here INDEPENDENTLY of the index walk (the
    /// same `ElementId::derive("sheet_cell", &[&tag], &cell_struct)` call the
    /// converter makes, over the reader's SheetCell struct) — this is the
    /// derivation the lead flagged: the reader's own `SheetCell.id` field
    /// hashes a DIFFERENT string and would never match.
    #[test]
    fn test_a11_index_keys_match_ir_convert_derivation() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let index = CellIdIndex::build(&package);
        assert!(!index.map.is_empty(), "index must not be empty");

        // Independent recomputation of the cell:0,0 id (mirrors
        // ir_convert::build_cell_node exactly).
        let result = super::super::xlsx::read_xlsx(&package).expect("read_xlsx");
        let ss: gp_core::ir::Spreadsheet =
            serde_json::from_slice(&result.ir).expect("IR deserializes");
        let cell = &ss.sheets[0].rows[0].cells[0];
        assert_eq!((cell.row, cell.col), (0, 0));
        let expected_id = ElementId::derive(
            "sheet_cell",
            &[&format!("cell:{},{}", cell.row, cell.col)],
            cell,
        );

        let entry = index
            .map
            .get(expected_id.as_str())
            .unwrap_or_else(|| panic!("index must hold the ir_convert-derived id {expected_id:?}"));
        assert_eq!(entry.0, "Sheet1");
        assert_eq!(entry.1, "A1");
        // The reader's own SheetCell.id field does NOT match (the subtlety):
        assert_ne!(cell.id.as_str(), expected_id.as_str());
    }

    /// V15 acceptance: `set_cell_value` with an inspect-emitted id edits the
    /// CORRECT cell (the one the id points at), through the same routes a
    /// native ref uses.
    #[test]
    fn test_a11_id_addressed_set_cell_value() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let index = CellIdIndex::build(&package);
        let (id, (sheet, native)) = index
            .map
            .iter()
            .find(|(_, (_, n))| n == "A1")
            .expect("A1 must be indexed");
        assert_eq!(sheet, "Sheet1");

        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str(id),
            value: "7".to_string(),
        };
        let pr = XlsxPatchWriter::new(&package, vec![op])
            .write()
            .expect("id-addressed set_cell_value must apply");
        assert!(
            !pr.diagnostics.iter().any(|d| d.severity == Severity::Error),
            "unexpected diagnostics: {:?}",
            pr.diagnostics
        );
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sheet_xml = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet_xml.contains(r#"<c r="A1" t="n"><v>7</v></c>"#),
            "A1 must hold the new value: {sheet_xml}"
        );
        // Untouched cells survive.
        assert!(
            sheet_xml.contains(r#"<c r="A2" t="n"><v>100</v></c>"#),
            "A2 must be untouched: {sheet_xml}"
        );
    }

    /// Regression: the native-ref scheme is UNDISTURBED (OD3-B keeps "A1"
    /// canonical).
    #[test]
    fn test_a11_native_ref_regression() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: "8".to_string(),
        };
        let pr = XlsxPatchWriter::new(&package, vec![op])
            .write()
            .expect("native-ref set_cell_value must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sheet_xml = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet_xml.contains(r#"<c r="A1" t="n"><v>8</v></c>"#),
            "A1 must hold the new value: {sheet_xml}"
        );
    }

    /// A11 pairs with A1: a GENUINELY unknown id still refuses honestly
    /// (OOX-E-081) — no sidecar, no silent no-op.
    #[test]
    fn test_a11_unknown_id_refused() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str("id-deadbeef"),
            value: "x".to_string(),
        };
        let result = XlsxPatchWriter::new(&package, vec![op]).write();
        let diags: Vec<Diagnostic> = match result {
            Ok(pr) => panic!(
                "unknown id must be refused, got Ok: {:?}",
                pr.changed_element_ids
            ),
            Err(d) => d,
        };
        assert!(
            diags
                .iter()
                .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
            "expected OOX-E-081 Error refusal, got: {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
    }

    /// A minimal single-sheet package WITH a styles.xml (for the
    /// id-addressed set_cell_style test).
    fn a11_styled_package() -> super::super::opc::OpcPackage {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        use std::io::Write;
        writer
            .start_file("[Content_Types].xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
                  </Types>",
            )
            .unwrap();
        writer
            .start_file("_rels/.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/workbook.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/></sheets>\
                  </workbook>",
            )
            .unwrap();
        writer
            .start_file("xl/_rels/workbook.xml.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
                  <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/styles.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
                  <fills count=\"2\"><fill><patternFill/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
                  <borders count=\"1\"><border/></borders>\
                  <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
                  <cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs>\
                  </styleSheet>",
            )
            .unwrap();
        writer
            .start_file("xl/worksheets/sheet1.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData><row r=\"1\"><c r=\"A1\" t=\"n\"><v>42</v></c></row></sheetData>\
                  </worksheet>",
            )
            .unwrap();
        let pkg = writer.finish().unwrap().into_inner();
        super::super::opc::parse_opc(&pkg).expect("styled package parses")
    }

    /// The id scheme reaches the shared resolution: set_cell_style with an
    /// inspect-emitted id applies the style to the RIGHT cell.
    #[test]
    fn test_a11_id_addressed_set_cell_style() {
        let package = a11_styled_package();
        let index = CellIdIndex::build(&package);
        let id = index
            .map
            .iter()
            .find(|(_, (_, n))| n == "A1")
            .map(|(i, _)| i.clone())
            .expect("A1 must be indexed");

        let op = PatchOp::SetCellStyle {
            cell_ref: id,
            font_color: None,
            fill_color: None,
            bold: Some(true),
            italic: None,
            number_format: None,
            border: None,
        };
        let pr = XlsxPatchWriter::new(&package, vec![op])
            .write()
            .expect("id-addressed set_cell_style must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sheet_xml = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        // The cell gained an s= pointing at the new bold xf (index 1).
        assert!(
            sheet_xml.contains(r#"<c r="A1" s="1""#),
            "A1 must carry the new style: {sheet_xml}"
        );
        let styles = a2_part_str(&out, "xl/styles.xml");
        assert!(
            styles.contains("<b/>"),
            "bold must be in the new font: {styles}"
        );
    }

    /// A two-sheet package: Sheet1 A1=1 (numeric), Data B2=2 (numeric).
    fn a11_two_sheet_package() -> super::super::opc::OpcPackage {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        use std::io::Write;
        writer
            .start_file("[Content_Types].xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
                  <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
                  <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
                  <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  <Override PartName=\"/xl/worksheets/sheet2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\
                  <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\
                  </Types>",
            )
            .unwrap();
        writer
            .start_file("_rels/.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/workbook.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheets><sheet name=\"Sheet1\" sheetId=\"1\" r:id=\"rId1\"/><sheet name=\"Data\" sheetId=\"2\" r:id=\"rId2\"/></sheets>\
                  </workbook>",
            )
            .unwrap();
        writer
            .start_file("xl/_rels/workbook.xml.rels", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                  <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
                  <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet2.xml\"/>\
                  <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
                  </Relationships>",
            )
            .unwrap();
        writer
            .start_file("xl/styles.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <fonts count=\"1\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
                  <fills count=\"2\"><fill><patternFill/></fill><fill><patternFill patternType=\"gray125\"/></fill></fills>\
                  <borders count=\"1\"><border/></borders>\
                  <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
                  <cellXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/></cellXfs>\
                  </styleSheet>",
            )
            .unwrap();
        writer
            .start_file("xl/worksheets/sheet1.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData><row r=\"1\"><c r=\"A1\" t=\"n\"><v>1</v></c></row></sheetData>\
                  </worksheet>",
            )
            .unwrap();
        writer
            .start_file("xl/worksheets/sheet2.xml", test_fixtures::opts())
            .unwrap();
        writer
            .write_all(
                b"<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
                  <sheetData><row r=\"2\"><c r=\"B2\" t=\"n\"><v>2</v></c></row></sheetData>\
                  </worksheet>",
            )
            .unwrap();
        let pkg = writer.finish().unwrap().into_inner();
        super::super::opc::parse_opc(&pkg).expect("two-sheet package parses")
    }

    /// The index carries the cell's OWN sheet: an id pointing at a
    /// non-first-sheet cell must edit THAT cell (the set_cell_value route
    /// scans all parts; the first-sheet-only routes must target the id's
    /// sheet, never silently the first sheet's same ref).
    #[test]
    fn test_a11_id_targets_own_sheet() {
        let package = a11_two_sheet_package();
        let index = CellIdIndex::build(&package);
        let (id, (sheet, native)) = index
            .map
            .iter()
            .find(|(_, (_, n))| n == "B2")
            .expect("B2 must be indexed");
        assert_eq!(sheet, "Data");

        // set_cell_value via the Data!B2 id → Data sheet, B2 cell.
        let op = PatchOp::SetCellValue {
            cell: ElementId::from_str(id),
            value: "20".to_string(),
        };
        let pr = XlsxPatchWriter::new(&package, vec![op])
            .write()
            .expect("id-addressed set_cell_value must apply");
        let out = super::super::opc::parse_opc(&pr.output).expect("output parses");
        let sheet2 = a2_part_str(&out, "xl/worksheets/sheet2.xml");
        assert!(
            sheet2.contains(r#"<c r="B2" t="n"><v>20</v></c>"#),
            "Data!B2 must hold the new value: {sheet2}"
        );
        let sheet1 = a2_part_str(&out, "xl/worksheets/sheet1.xml");
        assert!(
            sheet1.contains(r#"<c r="A1" t="n"><v>1</v></c>"#),
            "Sheet1 must be untouched: {sheet1}"
        );

        // set_cell_style via the same id → the op targets the Data sheet
        // (the id's sheet), NOT the first sheet: the s= lands on Data!B2,
        // and Sheet1 (which has no B2) stays byte-untouched.
        let op2 = PatchOp::SetCellStyle {
            cell_ref: id.clone(),
            font_color: None,
            fill_color: None,
            bold: Some(true),
            italic: None,
            number_format: None,
            border: None,
        };
        let pr2 = XlsxPatchWriter::new(&package, vec![op2])
            .write()
            .expect("id-addressed set_cell_style must apply");
        let out2 = super::super::opc::parse_opc(&pr2.output).expect("output parses");
        let sheet2 = a2_part_str(&out2, "xl/worksheets/sheet2.xml");
        assert!(
            sheet2.contains(r#"<c r="B2" s="1""#),
            "Data!B2 must carry the new style: {sheet2}"
        );
        let sheet1 = a2_part_str(&out2, "xl/worksheets/sheet1.xml");
        assert!(
            !sheet1.contains("s=\"1\""),
            "Sheet1 must be untouched: {sheet1}"
        );
    }

    /// Perf guard: the index is built ONLY for batches carrying id-shaped
    /// cell addresses — a ref-only batch pays no workbook re-parse.
    #[test]
    fn test_a11_index_lazy_for_ref_only_batches() {
        let pkg = test_fixtures::create_xlsx_simple();
        let package = super::super::opc::parse_opc(&pkg).expect("should parse xlsx");
        let ref_ops = vec![PatchOp::SetCellValue {
            cell: ElementId::from_str("A1"),
            value: "7".to_string(),
        }];
        let index = CellIdIndex::maybe_for_ops(&package, &ref_ops);
        assert!(
            index.map.is_empty(),
            "ref-only batch must not build the index"
        );

        let id = CellIdIndex::build(&package)
            .map
            .keys()
            .next()
            .cloned()
            .expect("index non-empty");
        let id_ops = vec![PatchOp::SetCellValue {
            cell: ElementId::from_str(&id),
            value: "7".to_string(),
        }];
        let index = CellIdIndex::maybe_for_ops(&package, &id_ops);
        assert!(
            !index.map.is_empty(),
            "id-addressed batch must build the index"
        );
    }
}
