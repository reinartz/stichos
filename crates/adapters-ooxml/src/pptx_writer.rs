// SPDX-License-Identifier: MIT OR Apache-2.0
//! PPTX patch writer — applies IR patch operations to OOXML presentations.
//!
//! Text-replacement ops (ReplaceText / Insert / Delete / Track*) route to span
//! mutations on slide XML. The structural PPTX ops (SetSlideText,
//! SetTableCellText, SetSlideNotes, SetShapeProps, InsertPicture — R26.5-6c)
//! go through schema-correct DOM edits: parse → mutate → `mark_dirty`, so only
//! touched parts are re-serialized (zero-patch byte identity). Relationships
//! are APPENDED (all originals preserved), new parts are registered in
//! [Content_Types].xml via Override, and notesSlide wiring hangs from the
//! SLIDE part's rels (never from presentation.xml). Unresolvable
//! `slide_id`/`shape_id` targets produce Error diagnostics — never a silent
//! no-op.

#![allow(clippy::all)]
#![allow(unused_variables)]
#![allow(unreachable_patterns)]
#![allow(dead_code)]

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{ElementId, Presentation, Slide, SlideElement};
use gp_core::patch::{PatchOp, PptxChartSeries};
use std::collections::{BTreeMap, BTreeSet};

use super::opc::OpcPackage;
use super::pptx::{extract_text_recursive, REL_CHART, REL_LAYOUT, REL_NOTES, REL_SLIDE};
use super::span_mut::{apply_span_mutations, set_attr, MutationKind, SpanMutation};
use super::writer::{PartMutation, SurgicalWriter};
use super::xml::{
    escape_xml_attr, escape_xml_text, parse_xml, ByteSpan, Namespace, TagName, XmlDocument, XmlNode,
};

// ===========================================================================
// Constants
// ===========================================================================

const XML_PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RELS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
pub(crate) const NOTES_SLIDE_CT: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml";
/// Content type of a slide part (W5: CT override for added/duplicated slides).
const SLIDE_CT: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
/// The presentation part URI (W5 lifecycle ops edit its sldIdLst).
const PRESENTATION_URI: &str = "ppt/presentation.xml";
const REL_TYPE_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_TYPE_NOTES_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster";
/// C3 (audit W10/R22/G2): the hyperlink relationship type (ECMA-376 Part 1
/// §19.2.1.17 / python-pptx `RT.HYPERLINK` — the same URI the xlsx writer
/// uses for cell hyperlinks).
const REL_TYPE_HYPERLINK: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";
/// The relationships namespace (`r:` prefix) — declared on the slide root
/// when a synthesized `r:id` attribute needs it and the source part never
/// declared it.
const REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
/// EMU per point (ECMA-376: 1pt = 12700 EMU).
const EMU_PER_PT: f64 = 12700.0;
/// Change units of rotation per degree (CT_Transform2D/@rot).
const CDEG_PER_DEG: f64 = 60000.0;
/// DrawingML table namespace (CT_GraphicData uri for `<a:tbl>`).
const TABLE_DATA_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/table";
/// Default row height of a python-pptx-added table (EMU).
const DEFAULT_TABLE_ROW_H_EMU: i64 = 370205;
/// Default total table width (6in, EMU) — split evenly across the columns.
const DEFAULT_TABLE_W_EMU: i64 = 5486400;
/// Default added-column width for PptxAddTableCol: 96pt (EMU).
const DEFAULT_ADDED_COL_W_EMU: i64 = 1219200;
/// Default `<a:ln w>` when PptxAddShape gets a line_color but no width (1pt).
const DEFAULT_LINE_W_EMU: i64 = 12700;

// ---------------------------------------------------------------------------
// Wave C7a (audit 03-python-pptx V11): chart creation constants.
// ---------------------------------------------------------------------------

/// Content type of a chart part (`ppt/charts/chartN.xml`), written as a CT
/// Override — python-pptx emits an Override for every chart part even though
/// the `.xml` Default exists (the Override is what makes the part a chart).
const CHART_CT: &str = "application/vnd.openxmlformats-officedocument.drawingml.chart+xml";
/// CT_GraphicData uri for a chart graphicFrame (ECMA-376 Part 1 §21.2.3 —
/// python-pptx `GRAPHIC_DATA_URI_CHART`).
const CHART_DATA_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
/// Chart ML namespace URI — declared inline on the graphicFrame's `<c:chart>`
/// (python-pptx emits it there; slides never carry it on the root).
const NS_CHART_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
/// DrawingML namespace URI for the chart title's `<a:*>` rich-text body.
const NS_DRAWING_URI: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
/// Default chart frame position/size (points) — documented on the op variant:
/// a 6in × 3.5in chart at (1in, 1in) fits the default 10×7.5in slide.
const DEFAULT_CHART_X_PT: f64 = 72.0;
const DEFAULT_CHART_Y_PT: f64 = 72.0;
const DEFAULT_CHART_W_PT: f64 = 432.0;
const DEFAULT_CHART_H_PT: f64 = 252.0;
/// Deterministic `<c:axId>` pair for the generated catAx/valAx (python-pptx
/// itself uses fixed template values per chart type; any consistent pair is
/// schema-valid — stichos uses one fixed pair for every axis-bearing family).
const CHART_CAT_AX_ID: &str = "111111111";
const CHART_VAL_AX_ID: &str = "222222222";

/// CT_TableCellProperties child sequence (ECMA-376 Part 1 §21.1.2.1.9):
/// the six border lines, then the fill group, then headers/extLst.
const TC_PR_ORDER: &[&str] = &[
    "lnL",
    "lnR",
    "lnT",
    "lnB",
    "lnTlToBr",
    "lnBlToTr",
    "noFill",
    "solidFill",
    "gradFill",
    "blipFill",
    "pattFill",
    "grpFill",
    "headers",
    "extLst",
];

/// CT_TextParagraphProperties child sequence (ECMA-376 Part 1 §21.1.2.3.13,
/// the order python-pptx's own `_tag_seq` emits): the three spacing elements
/// first, then the bullet group, tabLst, defRPr, extLst.
const PPR_ORDER: &[&str] = &[
    "lnSpc",
    "spcBef",
    "spcAft",
    "buClrTx",
    "buClr",
    "buSzTx",
    "buSzPct",
    "buSzPts",
    "buFontTx",
    "buFont",
    "buNone",
    "buAutoNum",
    "buChar",
    "buBlip",
    "tabLst",
    "defRPr",
    "extLst",
];

/// Wave C5: python-pptx 1.0.2's measured acceptance bound for the Length-
/// shaped spacing fields (line_spacing_pt / space_before_pt / space_after_pt):
/// `ST_TextSpacingPoint.validate` caps the value at 20116800 (EMU), i.e.
/// 1584 pt.  Out-of-range values refuse `OOX-E-096` — never a silent clamp.
const MAX_SPACING_PT: f64 = 1584.0;
/// Wave C5: python-pptx's measured bound for the float (multiple) form of
/// line spacing (`ST_TextSpacingPercentOrPercentString`): 0.0..132.0
/// inclusive → `a:spcPct/@val` = multiple × 100000.
const MAX_LINE_SPACING_MULTIPLE: f64 = 132.0;

/// CT_TextCharacterProperties child sequence (ECMA-376 Part 1 §21.1.2.3.7,
/// flattened): ln?, fill group, effects, highlight, underline, latin, …
const RPR_ORDER: &[&str] = &[
    "ln",
    "noFill",
    "solidFill",
    "gradFill",
    "blipFill",
    "pattFill",
    "grpFill",
    "effectLst",
    "effectDag",
    "highlight",
    "uLn",
    "uFill",
    "latin",
    "ea",
    "cs",
    "sym",
    "hlinkClick",
    "hlinkMouseOver",
    "rtl",
    "extLst",
];

// ===========================================================================
// Types
// ===========================================================================

/// A new OPC part to be added during patch application.
#[derive(Debug, Clone)]
pub struct NewPart {
    /// The URI of the new part (e.g., "ppt/media/image1.png").
    pub uri: String,
    /// The content type (e.g., "image/png").
    pub content_type: String,
    /// The raw bytes of the part.
    pub data: Vec<u8>,
}

/// A relationship update for an existing part.
#[derive(Debug, Clone)]
pub struct RelUpdate {
    /// The source part URI (e.g., "ppt/presentation.xml").
    pub source_uri: String,
    /// The relationship ID (e.g., "rId3").
    pub rel_id: String,
    /// The target part URI (e.g., "ppt/notesSlides/notesSlide1.xml").
    pub target_uri: String,
    /// The relationship type (e.g., ".../relationships/notesSlide").
    pub rel_type: String,
}

/// A relationship to add to a part's `.rels` file (append-only).
#[derive(Debug, Clone)]
struct RelsEntry {
    id: String,
    rel_type: String,
    target: String,
    mode: Option<String>,
}

/// Package-level side effects collected by the structural pass.
#[derive(Default)]
struct PkgCtx {
    /// source part uri → relationship additions (append, never replace).
    rels_add: BTreeMap<String, Vec<RelsEntry>>,
    /// source part uri → relationship ids to drop (PptxDeleteSlide, W5).
    rels_remove: BTreeMap<String, Vec<String>>,
    /// new part uri → (content type, data).
    new_parts: BTreeMap<String, (String, Vec<u8>)>,
    /// parts to drop from the output package (W5 slide deletion cascade).
    remove_parts: BTreeSet<String>,
    /// [Content_Types].xml overrides to add: (PartName, ContentType).
    ct_add: Vec<(String, String)>,
    /// [Content_Types].xml overrides to remove: PartName (W5).
    ct_remove: Vec<String>,
    /// op-level info/warning diagnostics collected during the pass.
    info: Vec<Diagnostic>,
}

/// A PPTX-specific patch writer.
pub struct PptxPatchWriter<'a> {
    /// The OPC package to patch.
    pub package: &'a OpcPackage,
    /// The patch operations to apply.
    pub ops: Vec<PatchOp>,
}

/// Collector for new parts and relationship updates discovered during routing.
pub struct NewPartsCollector {
    /// New parts to be added.
    pub new_parts: Vec<NewPart>,
    /// Relationship updates for existing parts.
    pub rel_updates: Vec<RelUpdate>,
}

impl NewPartsCollector {
    pub fn new() -> Self {
        Self {
            new_parts: Vec::new(),
            rel_updates: Vec::new(),
        }
    }
}

/// Result of PPTX patch application.
pub struct PptxPatchResult {
    /// The patched OPC bytes.
    pub output: Vec<u8>,
    /// Which parts were modified.
    pub modified_parts: Vec<String>,
    /// Elements that were changed (by ID).
    pub changed_element_ids: Vec<String>,
    /// Diagnostics from the patch process.
    pub diagnostics: Vec<Diagnostic>,
}

/// A1 (INV-2): the Error diagnostic for an op that cannot be routed to the
/// target format — the writer refuses the batch instead of skipping silently.
/// The op is named by its serde wire name (what the caller wrote in `--ops`).
fn unroutable_op_diag(op: &PatchOp, format: &str) -> Diagnostic {
    let wire = serde_json::to_value(op)
        .ok()
        .and_then(|v| v.get("op").and_then(|o| o.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "patch_op".to_string());
    Diagnostic::new(
        "OOX-E-080",
        Severity::Error,
        format!(
            "{} is not routable to the {} format — refusing a silent no-op",
            wire, format
        ),
    )
}

// ---------------------------------------------------------------------------
// Local DOM/OPC helpers. The equivalents in xlsx_writer.rs are private there,
// so small local copies live here instead of refactoring shared code.
// ---------------------------------------------------------------------------

/// Attribute lookup tolerant of both TagName shapes in the DOM (the parser
/// stores `r:id` unsplit with `prefix: None`; writers may build prefix+local).
fn attr_local<'x>(attributes: &'x BTreeMap<TagName, String>, qname: &str) -> Option<&'x String> {
    attributes
        .iter()
        .find(|(k, _)| k.qname() == qname)
        .map(|(_, v)| v)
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

/// DrawingML tag (`a:` prefix) — PPTX slide/notesSlide parts always declare
/// `xmlns:a=`, so synthesized DrawingML children mirror their siblings.
fn a_tag(local: &str) -> TagName {
    TagName {
        prefix: Some("a".into()),
        local_name: local.to_string(),
        namespace_uri: None,
    }
}

/// Build an element node. Attribute names are stored UNSPLIT (matching the
/// parser: `r:embed` lives in `local_name`), so they serialize verbatim.
fn elem(name: TagName, attributes: Vec<(&str, String)>, children: Vec<XmlNode>) -> XmlNode {
    let mut attrs = BTreeMap::new();
    for (k, v) in attributes {
        attrs.insert(TagName::local(k), v);
    }
    XmlNode::Element {
        name,
        attributes: attrs,
        namespaces: vec![],
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

fn children_mut(node: &mut XmlNode) -> Option<&mut Vec<XmlNode>> {
    match node {
        XmlNode::Element { children, .. } => Some(children),
        _ => None,
    }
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

/// Relative target from `from_uri`'s directory to `to_uri`.
fn rel_target_between(from_uri: &str, to_uri: &str) -> String {
    let from_dir: Vec<&str> = match from_uri.rsplit_once('/') {
        Some((d, _)) if !d.is_empty() => d.split('/').collect(),
        _ => Vec::new(),
    };
    let to_parts: Vec<&str> = to_uri.split('/').collect();
    let mut common = 0usize;
    while common < from_dir.len() && common < to_parts.len() && from_dir[common] == to_parts[common]
    {
        common += 1;
    }
    let mut segs: Vec<String> = Vec::new();
    for _ in common..from_dir.len() {
        segs.push("..".to_string());
    }
    for p in &to_parts[common..] {
        segs.push((*p).to_string());
    }
    segs.join("/")
}

/// Next free rIdN for a source part, counting existing package rels and any
/// additions already queued in the context.
fn next_rid(package: &OpcPackage, source_uri: &str, ctx: &PkgCtx) -> String {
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

/// Unqueue a batch-added part (W5 delete cascade): drop its pending Add,
/// its CT override add, and any rels queued FOR it (its back-rels part).
/// The part never existed in the source package, so there is nothing else
/// to undo — the output simply never sees it.
fn dequeue_batch_part(ctx: &mut PkgCtx, uri: &str) {
    ctx.new_parts.remove(uri);
    ctx.rels_add.remove(uri);
    let part_name = format!("/{}", uri);
    ctx.ct_add.retain(|(pn, _)| *pn != part_name);
}

/// Serialize a part's relationships: all originals (minus the `removes` ids)
/// plus `adds`. Originals are NEVER dropped except for the explicit rel ids a
/// delete op queued (W5 rels-remove doctrine — mirrors xlsx_writer).
fn build_rels_content(
    package: &OpcPackage,
    src: &str,
    adds: &[RelsEntry],
    removes: &[String],
) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(XML_PROLOG);
    out.push_str(&format!("<Relationships xmlns=\"{}\">", RELS_NS));
    let existing = package.relationships.get(src).cloned().unwrap_or_default();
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

// ---------------------------------------------------------------------------
// Diagnostic constructors
// ---------------------------------------------------------------------------

fn unresolvable_slide(slide_id: &str, op: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-040",
        Severity::Error,
        format!(
            "{}: slide_id '{}' could not be resolved (tried sldIdLst ordinal, slideN part name, and IR element id)",
            op, slide_id
        ),
    )
}

fn unresolvable_shape(shape_id: &str, op: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-041",
        Severity::Error,
        format!(
            "{}: shape_id '{}' could not be resolved on the target slide (tried cNvPr/@id, cNvPr/@name, and IR element id)",
            op, shape_id
        ),
    )
}

/// W5: `layout_ref` of PptxAddSlide could not be resolved (OOX-E-057).
fn unresolvable_layout(layout_ref: &str, op: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-057",
        Severity::Error,
        format!(
            "{}: layout_ref '{}' could not be resolved (tried IR layout ordinal, slideLayoutN part name, full part URI, and IR element id)",
            op, layout_ref
        ),
    )
}

/// W5: PptxDeleteSlide refused — the deck's only slide (OOX-E-058, mirrors
/// the xlsx DeleteSheet "only sheet" refusal).
fn delete_last_slide(slide_uri: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-058",
        Severity::Error,
        format!(
            "PptxDeleteSlide: '{}' is the presentation's only slide — refusing to delete",
            slide_uri
        ),
    )
}

/// W5: PptxMoveSlide position out of range (OOX-E-059).
fn move_position_out_of_range(position: usize, slide_count: usize) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-059",
        Severity::Error,
        format!(
            "PptxMoveSlide: position {} out of range (presentation has {} slide(s))",
            position, slide_count
        ),
    )
}

/// W5: slide-lifecycle surgery impossible — `ppt/presentation.xml` is missing
/// or unparsable, or carries no `<p:sldIdLst>` (OOX-E-060). Shared by all four
/// lifecycle ops: they all edit sldIdLst.
fn presentation_unusable(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-060",
        Severity::Error,
        format!(
            "pptx slide lifecycle: ppt/presentation.xml {} — cannot edit sldIdLst",
            detail
        ),
    )
}

/// W5: PptxMoveSlide target slide part is not wired into sldIdLst — nothing
/// to reorder (OOX-E-061, honest refusal per INV-2).
fn move_slide_not_in_order(slide_uri: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-061",
        Severity::Error,
        format!(
            "PptxMoveSlide: '{}' is not present in sldIdLst (unwired slide part) — nothing to move",
            slide_uri
        ),
    )
}

fn slide_not_parsed(slide_uri: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-044",
        Severity::Error,
        format!("slide part '{}' is missing or unparsable", slide_uri),
    )
}

/// (slide_id, shape_id) an op carries for slide-target resolution. Shared by
/// `load_ir_presentation`'s needs-IR probe and the A2 batch-sequential
/// honesty checks in `write()` so the two can never drift.
fn pptx_op_slide_shape_ids(op: &PatchOp) -> (&str, Option<&str>) {
    match op {
        PatchOp::SetSlideText {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id)),
        PatchOp::SetShapeProps {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id)),
        PatchOp::SetTableCellText { slide_id, .. } => (slide_id, None),
        PatchOp::SetSlideNotes { slide_id, .. } => (slide_id, None),
        PatchOp::InsertPicture { slide_id, .. } => (slide_id, None),
        PatchOp::PptxDeleteSlide { slide_id, .. } => (slide_id, None),
        PatchOp::PptxDuplicateSlide { slide_id, .. } => (slide_id, None),
        PatchOp::PptxMoveSlide { slide_id, .. } => (slide_id, None),
        // W5 part 2: shape/table/text ops.
        PatchOp::PptxAddShape { slide_id, .. } => (slide_id, None),
        PatchOp::PptxDeleteShape {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id)),
        PatchOp::PptxAddTable { slide_id, .. } => (slide_id, None),
        PatchOp::PptxDeleteTable {
            slide_id, shape_id, ..
        } => (slide_id, shape_id.as_deref()),
        PatchOp::PptxAddTableRow {
            slide_id, shape_id, ..
        } => (slide_id, shape_id.as_deref()),
        PatchOp::PptxAddTableCol {
            slide_id, shape_id, ..
        } => (slide_id, shape_id.as_deref()),
        PatchOp::PptxSetTableCellProps {
            slide_id, shape_id, ..
        } => (slide_id, shape_id.as_deref()),
        PatchOp::PptxAddRunText {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id)),
        PatchOp::PptxSetPictureCrop {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id)),
        // Wave C5 (audit S5): table/paragraph property parity.
        PatchOp::PptxSetTableProps {
            slide_id, shape_id, ..
        } => (slide_id, shape_id.as_deref()),
        PatchOp::PptxSetParagraphProps {
            slide_id, shape_id, ..
        } => (slide_id, Some(shape_id.as_str())),
        // Wave C7a: chart creation — slide_id may be an IR element id.
        PatchOp::PptxAddChart { slide_id, .. } => (slide_id, None),
        // C3 (audit W10/R22/G2): run hyperlink — the `elem` may be an
        // IR element id (`id-…`), which needs the IR to resolve.
        PatchOp::AddHyperlink { elem, .. } => ("", Some(elem.as_str())),
        // G2 (P1): generic ReplaceText — the `elem` may be a
        // reader-minted id (surface or tagged-tree system), which
        // needs the IR mirrored reader-id index to resolve.
        PatchOp::ReplaceText { elem, .. } => ("", Some(elem.as_str())),
        _ => ("", None),
    }
}

/// The `slideN.xml` part-name fallback candidate for a decimal `slide_id`
/// (the `resolve_slide` out-of-range branch). A2: shared with the
/// batch-level warning check in `write()` so the two cannot drift.
fn slide_part_fallback_candidate(slide_id: &str) -> Option<String> {
    let sid = slide_id.trim();
    if sid.is_empty() || !sid.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n: usize = sid.parse().unwrap_or(usize::MAX);
    Some(format!("ppt/slides/slide{}.xml", n))
}

/// A2 (carried G12 / audit 06 N5): a decimal `slide_id` that fell out of the
/// CURRENT deck's range and resolved via the slideN part-name convention
/// against the batch-start part map, after an earlier op in the same batch
/// already restructured the slide list (OOX-W-401).
fn snapshot_fallback_warning(slide_id: &str, candidate: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-W-401",
        Severity::Warning,
        format!(
            "slide_id '{}' resolved to '{}' via the slideN part-name fallback against the batch-start deck — an earlier op in this batch restructured the slide list, so ordinals address the post-mutation deck and this ordinal was out of range; address slides by id-… or part name for deterministic targeting",
            slide_id, candidate
        ),
    )
}

/// A2 honesty net: an op resolved (ordinal, part name, or id-…) to a slide
/// part an earlier op in the same batch deleted — the edit would be silently
/// discarded by the removal pass, so the batch refuses (OOX-E-104; INV-2:
/// never a silent no-op).
fn ghost_target_refused(uri: &str, op: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-104",
        Severity::Error,
        format!(
            "{}: slide target resolved to '{}' — a part an earlier op in this batch deleted; the edit would apply to nothing, so the batch refuses (address a surviving slide by ordinal, part name, or id-…)",
            op, uri
        ),
    )
}

/// A2: an op resolved to a slide part the batch itself CREATED (add/duplicate)
/// that is not a package-level lifecycle op — the part's bytes are queued for
/// commit and cannot be part-edited in-batch (chain batches), so the batch
/// refuses instead of the pre-A2 silent wrong-slide resolution (OOX-E-105).
fn batch_created_slide_target(uri: &str, op: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-105",
        Severity::Error,
        format!(
            "{}: slide target resolved to '{}' — a slide this batch created; batch-created slide parts are queued for commit and cannot be addressed by part-level ops until then (chain batches: create in one, edit in the next)",
            op, uri
        ),
    )
}

/// Re-derive the IR TaggedNode id `ir_convert::build_slide_node` builds for a
/// SlideElement — `ElementId::derive("shape", ["shape:{kind}"], el)` — and
/// report whether it equals `target`.
fn shape_derived_id(el: &SlideElement, target: &str) -> bool {
    let kind = el.kind_str();
    ElementId::derive("shape", &[&format!("shape:{}", kind)], el).to_string() == target
}

// ---------------------------------------------------------------------------
// DOM walkers / mutators
// ---------------------------------------------------------------------------

/// True for the DrawingML fill-group element local names
/// (CT_ShapeProperties EG_FillProperties + noFill).
fn is_fill_local(local: &str) -> bool {
    matches!(
        local,
        "noFill" | "solidFill" | "gradFill" | "blipFill" | "pattFill" | "grpFill"
    )
}

fn ordered_rank(order: &[&str], local: &str) -> usize {
    order
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX / 2)
}

/// CT_ShapeProperties child sequence (ECMA-376 Part 1 §21.1.3.6, with the
/// EG_Geometry / EG_FillProperties groups flattened).
const SP_PR_ORDER: &[&str] = &[
    "xfrm",
    "custGeom",
    "prstGeom",
    "noFill",
    "gradFill",
    "blipFill",
    "pattFill",
    "grpFill",
    "solidFill",
    "ln",
    "effectLst",
    "effectDag",
    "scene3d",
    "sp3d",
    "extLst",
];

/// Find or create a child element in a children list (by local name),
/// inserting it at the position dictated by `order` (schema sequence).
fn ensure_child_in_vec<'x>(
    ch: &'x mut Vec<XmlNode>,
    local: &str,
    order: &[&str],
    prefix: &Option<String>,
) -> &'x mut XmlNode {
    if let Some(i) = ch.iter().position(|c| node_local(c) == local) {
        return &mut ch[i];
    }
    let rank = ordered_rank(order, local);
    let pos = ch
        .iter()
        .position(|c| ordered_rank(order, &node_local(c)) > rank)
        .unwrap_or_else(|| ch.len());
    ch.insert(pos, elem(mk_tag(local, prefix), vec![], vec![]));
    &mut ch[pos]
}

/// Find or create a child element (by local name), inserting it at the
/// position dictated by `order` (schema sequence).
fn ensure_child_ordered<'x>(
    parent: &'x mut XmlNode,
    local: &str,
    order: &[&str],
    prefix: &Option<String>,
) -> Option<&'x mut XmlNode> {
    let ch = children_mut(parent)?;
    Some(ensure_child_in_vec(ch, local, order, prefix))
}

/// Locate (or create) the `spPr`/`grpSpPr` child of a shape node.
fn ensure_sp_pr<'x>(shape: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    let prefix = root_prefix(shape);
    {
        let ch = children_mut(shape)?;
        if !ch
            .iter()
            .any(|c| node_local(c) == "spPr" || node_local(c) == "grpSpPr")
        {
            let node = elem(mk_tag("spPr", &prefix), vec![], vec![]);
            // CT_Shape sequence: nvSpPr, spPr, style?, txBody — insert before
            // the first txBody when present so the shape stays schema-valid.
            let pos = ch
                .iter()
                .position(|c| node_local(c) == "txBody")
                .unwrap_or_else(|| ch.len());
            ch.insert(pos, node);
        }
    }
    let ch = children_mut(shape)?;
    let idx = ch
        .iter()
        .position(|c| node_local(c) == "spPr" || node_local(c) == "grpSpPr")?;
    Some(&mut ch[idx])
}

/// Locate (or create) the `txBody` child of a shape / table cell.
fn ensure_txbody<'x>(shape: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    let prefix = root_prefix(shape);
    ensure_child_ordered(shape, "txBody", &["txBody"], &prefix)
}

/// Number of paragraphs in a shape's text frame — the DIRECT `a:p` children
/// of its `txBody` (the python-pptx `text_frame.paragraphs` indexing; a
/// shape without a txBody has zero). Wave C5.
fn frame_paragraph_count(shape: &XmlNode) -> usize {
    if let XmlNode::Element { children, .. } = shape {
        if let Some(tx) = children.iter().find(|c| node_local(c) == "txBody") {
            if let XmlNode::Element { children: tc, .. } = tx {
                return tc.iter().filter(|c| node_local(c) == "p").count();
            }
        }
    }
    0
}

/// The paragraph node at `index` among the DIRECT `a:p` children of the
/// shape's `txBody`. None when the shape carries no txBody or the index is
/// out of range (the caller validates first). Wave C5.
fn find_frame_paragraph_mut<'x>(shape: &'x mut XmlNode, index: usize) -> Option<&'x mut XmlNode> {
    let children = children_mut(shape)?;
    let tx = children.iter_mut().find(|c| node_local(c) == "txBody")?;
    let tc = children_mut(tx)?;
    let mut i = 0usize;
    for c in tc.iter_mut() {
        if node_local(c) != "p" {
            continue;
        }
        if i == index {
            return Some(c);
        }
        i += 1;
    }
    None
}

/// Replace the entire text content of a `txBody`: keeps `bodyPr`/`lstStyle`,
/// reuses the first original paragraph's `pPr` and the first run's `rPr`,
/// then writes one new paragraph per `\n`-separated line. Injected text is
/// XML-escaped.
fn set_txbody_text(tx: &mut XmlNode, text: &str) {
    let Some(children) = children_mut(tx) else {
        return;
    };
    let body_pr = children
        .iter()
        .position(|c| node_local(c) == "bodyPr")
        .map(|i| children[i].clone());
    let lst_style = children
        .iter()
        .position(|c| node_local(c) == "lstStyle")
        .map(|i| children[i].clone());

    let mut saved_ppr: Option<XmlNode> = None;
    let mut saved_rpr: Option<XmlNode> = None;
    for c in children.iter() {
        if node_local(c) != "p" {
            continue;
        }
        let Some(pcs) = (|| match c {
            XmlNode::Element { children, .. } => Some(children.clone()),
            _ => None,
        })() else {
            continue;
        };
        if saved_ppr.is_none() {
            saved_ppr = pcs.iter().find(|x| node_local(x) == "pPr").cloned();
        }
        if saved_rpr.is_none() {
            if let Some(r) = pcs.iter().find(|x| node_local(x) == "r") {
                if let Some(rcs) = (|| match r {
                    XmlNode::Element { children, .. } => Some(children.clone()),
                    _ => None,
                })() {
                    saved_rpr = rcs.iter().find(|x| node_local(x) == "rPr").cloned();
                }
            }
        }
        if saved_ppr.is_some() && saved_rpr.is_some() {
            break;
        }
    }

    let mut new_children: Vec<XmlNode> = Vec::new();
    new_children.push(match body_pr {
        Some(bp) => bp,
        None => elem(a_tag("bodyPr"), vec![], vec![]),
    });
    if let Some(ls) = lst_style {
        new_children.push(ls);
    }
    for (i, line) in text.split('\n').enumerate() {
        let mut pchildren: Vec<XmlNode> = Vec::new();
        if i == 0 {
            if let Some(pp) = &saved_ppr {
                pchildren.push(pp.clone());
            }
        }
        if !line.is_empty() {
            let mut rchildren: Vec<XmlNode> = Vec::new();
            if let Some(rp) = &saved_rpr {
                rchildren.push(rp.clone());
            }
            rchildren.push(XmlNode::Element {
                name: a_tag("t"),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: vec![XmlNode::Text {
                    text: escape_xml_text(line),
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                }],
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            });
            pchildren.push(elem(a_tag("r"), vec![], rchildren));
        }
        new_children.push(elem(a_tag("p"), vec![], pchildren));
    }
    *children = new_children;
}

/// Set bold/italic (`b`/`i` attributes of the first run's `rPr`, per
/// CT_TextCharacterProperties) on the runs of a cell/shape txBody subtree.
fn apply_run_bold_italic(root: &mut XmlNode, bold: bool, italic: bool) {
    if let Some(r) = first_descendant_mut(root, "r") {
        if let Some(ch) = children_mut(r) {
            if !ch.iter().any(|c| node_local(c) == "rPr") {
                ch.insert(0, elem(a_tag("rPr"), vec![], vec![]));
            }
            if let Some(idx) = ch.iter().position(|c| node_local(c) == "rPr") {
                if let XmlNode::Element { attributes, .. } = &mut ch[idx] {
                    set_attr(attributes, "b", if bold { "1" } else { "0" }.to_string());
                    set_attr(attributes, "i", if italic { "1" } else { "0" }.to_string());
                }
            }
        }
    }
}

/// First descendant element with the given local name (pre-order, `self`
/// included when it matches).
fn first_descendant_mut<'x>(node: &'x mut XmlNode, local: &str) -> Option<&'x mut XmlNode> {
    if node_local(node) == local {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = first_descendant_mut(c, local) {
                return Some(f);
            }
        }
    }
    None
}

/// First `spTree` element in the tree.
fn find_sp_tree_mut<'x>(node: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    if node_local(node) == "spTree" {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = find_sp_tree_mut(c) {
                return Some(f);
            }
        }
    }
    None
}

/// First `a:tbl` descendant.
fn find_first_tbl_mut<'x>(node: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    if node_local(node) == "tbl" {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = find_first_tbl_mut(c) {
                return Some(f);
            }
        }
    }
    None
}

/// The (row, col) cell — raw `a:tr` / `a:tc` child indices, the same indexing
/// python-pptx's `table.cell(row_idx, col_idx)` uses (`CT_Table.tc`).
fn find_cell_mut<'x>(tbl: &'x mut XmlNode, row: usize, col: usize) -> Option<&'x mut XmlNode> {
    let ch = children_mut(tbl)?;
    let mut r = 0usize;
    for tr in ch.iter_mut() {
        if node_local(tr) != "tr" {
            continue;
        }
        if r == row {
            let tcs = children_mut(tr)?;
            let mut c = 0usize;
            for tc in tcs.iter_mut() {
                if node_local(tc) != "tc" {
                    continue;
                }
                if c == col {
                    return Some(tc);
                }
                c += 1;
            }
            return None;
        }
        r += 1;
    }
    None
}

/// (rows, max cols) of a table — for out-of-range diagnostics.
fn table_dims(tbl: &XmlNode) -> (usize, usize) {
    let mut rows = 0usize;
    let mut cols = 0usize;
    if let XmlNode::Element { children, .. } = tbl {
        for tr in children {
            if node_local(tr) != "tr" {
                continue;
            }
            rows += 1;
            let mut c = 0usize;
            if let XmlNode::Element { children: tcs, .. } = tr {
                for tc in tcs {
                    if node_local(tc) == "tc" {
                        c += 1;
                    }
                }
            }
            cols = cols.max(c);
        }
    }
    (rows, cols)
}

/// Walk shapes in the exact order `pptx::parse_sp_tree_elements` pushes IR
/// elements (sp / flattened grpSp-sp / graphicFrame / tbl under the first
/// cSld/spTree), returning the `target`-th node.
fn nth_shape_mut<'x>(
    node: &'x mut XmlNode,
    count: &mut usize,
    target: usize,
) -> Option<&'x mut XmlNode> {
    if node_local(node) == "cSld" {
        if let Some(ch) = children_mut(node) {
            for gc in ch.iter_mut() {
                if node_local(gc) == "spTree" {
                    if let Some(f) = walk_shape_tree(gc, count, target) {
                        return Some(f);
                    }
                }
            }
        }
        return None;
    }
    if let Some(ch) = children_mut(node) {
        for gc in ch.iter_mut() {
            if let Some(f) = nth_shape_mut(gc, count, target) {
                return Some(f);
            }
        }
    }
    None
}

fn walk_shape_tree<'x>(
    node: &'x mut XmlNode,
    count: &mut usize,
    target: usize,
) -> Option<&'x mut XmlNode> {
    if node_local(node) == "spTree" || node_local(node) == "grpSp" {
        let ch = children_mut(node)?;
        for c in ch.iter_mut() {
            let local = node_local(c);
            if local == "sp" || local == "graphicFrame" || local == "tbl" {
                if *count == target {
                    return Some(c);
                }
                *count += 1;
            } else if local == "grpSp" {
                if let Some(f) = walk_shape_tree(c, count, target) {
                    return Some(f);
                }
            }
        }
    }
    None
}

/// Immutable mirror of `nth_shape_mut` — C3 (audit W10/R22/G2) Phase-1 scan.
fn nth_shape<'x>(node: &'x XmlNode, count: &mut usize, target: usize) -> Option<&'x XmlNode> {
    if node_local(node) == "cSld" {
        if let XmlNode::Element { children, .. } = node {
            for gc in children {
                if node_local(gc) == "spTree" {
                    if let Some(f) = walk_shape_tree_imm(gc, count, target) {
                        return Some(f);
                    }
                }
            }
        }
        return None;
    }
    if let XmlNode::Element { children, .. } = node {
        for gc in children {
            if let Some(f) = nth_shape(gc, count, target) {
                return Some(f);
            }
        }
    }
    None
}

/// Immutable mirror of `walk_shape_tree` — C3 (audit W10/R22/G2) Phase-1 scan.
fn walk_shape_tree_imm<'x>(
    node: &'x XmlNode,
    count: &mut usize,
    target: usize,
) -> Option<&'x XmlNode> {
    if node_local(node) == "spTree" || node_local(node) == "grpSp" {
        if let XmlNode::Element { children, .. } = node {
            for c in children {
                let local = node_local(c);
                if local == "sp" || local == "graphicFrame" || local == "tbl" {
                    if *count == target {
                        return Some(c);
                    }
                    *count += 1;
                } else if local == "grpSp" {
                    if let Some(f) = walk_shape_tree_imm(c, count, target) {
                        return Some(f);
                    }
                }
            }
        }
    }
    None
}

/// True when `node` is a shape (`sp`/`pic`/`graphicFrame`/`grpSp`/`cxnSp`)
/// whose nv-property `cNvPr` has `@id`/`@name` equal to `val` (immutable test
/// so the caller can return the mutable borrow).
fn is_shape_with_cnvpr(node: &XmlNode, attr: &str, val: &str) -> bool {
    if let XmlNode::Element { name, children, .. } = node {
        let shape_like = matches!(
            name.local_name.as_str(),
            "sp" | "pic" | "graphicFrame" | "grpSp" | "cxnSp"
        );
        return shape_like
            && children.iter().any(|c| {
                let l = node_local(c);
                matches!(
                    l.as_str(),
                    "nvSpPr" | "nvPicPr" | "nvGraphicFramePr" | "nvGrpSpPr" | "nvCxnSpPr"
                )
            })
            && children.iter().any(|c| {
                if let XmlNode::Element { children: nvc, .. } = c {
                    nvc.iter().any(|cc| {
                        node_local(cc) == "cNvPr"
                            && node_attr_qname(cc, attr).map(|v| v.as_str()) == Some(val)
                    })
                } else {
                    false
                }
            });
    }
    false
}

/// Locate a shape whose `cNvPr` has any of `attrs` equal to `val` (first
/// attribute wins per node, then tree order).
fn find_shape_by_attrs_mut<'x>(
    node: &'x mut XmlNode,
    attrs: &[&str],
    val: &str,
) -> Option<&'x mut XmlNode> {
    if attrs.iter().any(|a| is_shape_with_cnvpr(node, a, val)) {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = find_shape_by_attrs_mut(c, attrs, val) {
                return Some(f);
            }
        }
    }
    None
}

/// Immutable mirror of `find_shape_by_attrs_mut` — C3 (audit W10/R22/G2)
/// Phase-1 scan: locate the target slide without holding a mutable borrow of
/// the part map (the mutable resolution then happens once, via the `_mut`
/// twin, so the borrow checker sees a single `parts.get_mut`).
fn find_shape_by_attrs<'x>(node: &'x XmlNode, attrs: &[&str], val: &str) -> Option<&'x XmlNode> {
    if attrs.iter().any(|a| is_shape_with_cnvpr(node, a, val)) {
        return Some(node);
    }
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let Some(f) = find_shape_by_attrs(c, attrs, val) {
                return Some(f);
            }
        }
    }
    None
}

/// True when `sp` is a shape whose `nvSpPr/nvPr/p:ph` has `@type="body"`.
fn is_notes_body_sp(node: &XmlNode) -> bool {
    if let XmlNode::Element { name, children, .. } = node {
        return name.local_name == "sp" && has_ph_body(children);
    }
    false
}

/// The notes body placeholder: `p:sp` whose `nvSpPr/nvPr/p:ph` has
/// `@type="body"` (python-pptx resolves the notes text frame the same way).
fn find_notes_body_sp_mut<'x>(node: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    if is_notes_body_sp(node) {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = find_notes_body_sp_mut(c) {
                return Some(f);
            }
        }
    }
    None
}

fn has_ph_body(children: &[XmlNode]) -> bool {
    children.iter().any(|c| {
        if node_local(c) != "nvSpPr" {
            return false;
        }
        if let XmlNode::Element { children: nvc, .. } = c {
            return nvc.iter().any(|cc| {
                if node_local(cc) != "nvPr" {
                    return false;
                }
                if let XmlNode::Element { children: nprc, .. } = cc {
                    return nprc.iter().any(|ph| {
                        node_local(ph) == "ph"
                            && node_attr_qname(ph, "type").map(|v| v.as_str()) == Some("body")
                    });
                }
                false
            });
        }
        false
    })
}

/// Max decimal `cNvPr/@id` in a slide (for allocating a fresh shape id).
fn max_cnvpr_id(node: &XmlNode) -> i64 {
    let mut max = 0i64;
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "cNvPr" {
            if let Some(id) = attr_local(attributes, "id").and_then(|v| v.parse::<i64>().ok()) {
                max = max.max(id);
            }
        }
        for c in children {
            max = max.max(max_cnvpr_id(c));
        }
    }
    max
}

// ---------------------------------------------------------------------------
// W5 part 2: shape/table/text DOM helpers
// ---------------------------------------------------------------------------

/// True when `node` is a shape whose `cNvPr` has ANY of `attrs` equal to
/// `val` (the immutable twin of the `find_shape_by_attrs_mut` predicate).
fn matches_any_cnvpr(node: &XmlNode, attrs: &[&str], val: &str) -> bool {
    attrs.iter().any(|a| is_shape_with_cnvpr(node, a, val))
}

/// A resolved shape-removal target — the two resolution forms
/// `resolve_shape_mut` accepts, kept separate so the node can be validated
/// BEFORE it is removed (borrow-safe check-then-remove).
enum ShapeTarget {
    /// IR element id → ordinal in the IR slide element list.
    Ordinal(usize),
    /// cNvPr attribute match (numeric ids also fall back to names).
    Attrs(&'static [&'static str], String),
}

/// Resolve a `shape_id` to a [`ShapeTarget`]; unresolvable → OOX-E-041.
fn shape_target(
    shape_id: &str,
    ir_slide: Option<&Slide>,
    op: &str,
) -> Result<ShapeTarget, Diagnostic> {
    let sid = shape_id.trim();
    if sid.is_empty() {
        return Err(unresolvable_shape(shape_id, op));
    }
    if sid.starts_with("id-") {
        if let Some(slide) = ir_slide {
            if let Some(ord) = slide
                .elements
                .iter()
                .position(|el| shape_derived_id(el, sid) || el.id.to_string() == sid)
            {
                return Ok(ShapeTarget::Ordinal(ord));
            }
        }
        return Err(unresolvable_shape(shape_id, op));
    }
    let by_id = sid.chars().all(|c| c.is_ascii_digit());
    let attrs: &'static [&'static str] = if by_id { &["id", "name"] } else { &["name"] };
    Ok(ShapeTarget::Attrs(attrs, sid.to_string()))
}

/// Remove the shape node matching `target` from its spTree/grpSp parent
/// (pre-order; groups are recursed into), returning the removed node.
/// Returns `None` when nothing matches.
fn remove_shape_node(root: &mut XmlNode, target: &ShapeTarget) -> Option<XmlNode> {
    let tree = find_sp_tree_mut(root)?;
    match target {
        ShapeTarget::Ordinal(ord) => remove_at_ordinal(tree, *ord),
        ShapeTarget::Attrs(attrs, val) => remove_by_cnvpr(tree, attrs, val),
    }
}

/// Remove the shape at IR walk ordinal `target` — the SAME counting order
/// `walk_shape_tree` / `pptx::parse_sp_tree_elements` use (sp / graphicFrame /
/// tbl under spTree and grpSp, groups recursed into).
fn remove_at_ordinal(node: &mut XmlNode, target: usize) -> Option<XmlNode> {
    let local = node_local(node);
    if local != "spTree" && local != "grpSp" {
        return None;
    }
    let mut count = 0usize;
    remove_ordinal_inner(node, target, &mut count)
}

fn remove_ordinal_inner(node: &mut XmlNode, target: usize, count: &mut usize) -> Option<XmlNode> {
    let ch = children_mut(node)?;
    for i in 0..ch.len() {
        let local = node_local(&ch[i]);
        if local == "sp" || local == "graphicFrame" || local == "tbl" {
            if *count == target {
                return Some(ch.remove(i));
            }
            *count += 1;
        } else if local == "grpSp" {
            if let Some(r) = remove_ordinal_inner(&mut ch[i], target, count) {
                return Some(r);
            }
        }
    }
    None
}

/// Remove the first shape whose cNvPr matches (pre-order DFS under `node`,
/// groups recursed into — mirrors `find_shape_by_attrs_mut`'s traversal).
fn remove_by_cnvpr(node: &mut XmlNode, attrs: &[&str], val: &str) -> Option<XmlNode> {
    let ch = children_mut(node)?;
    for i in 0..ch.len() {
        if matches_any_cnvpr(&ch[i], attrs, val) {
            return Some(ch.remove(i));
        }
        if node_local(&ch[i]) == "grpSp" {
            if let Some(r) = remove_by_cnvpr(&mut ch[i], attrs, val) {
                return Some(r);
            }
        }
    }
    None
}

/// Remove the first `p:graphicFrame` (pre-order, groups recursed into) whose
/// subtree carries an `a:tbl` — the PptxDeleteTable default target.
fn remove_graphic_frame_with_tbl(node: &mut XmlNode) -> Option<XmlNode> {
    let ch = children_mut(node)?;
    for i in 0..ch.len() {
        let local = node_local(&ch[i]);
        if local == "graphicFrame" {
            if find_first_tbl_mut(&mut ch[i]).is_some() {
                return Some(ch.remove(i));
            }
        } else if local == "grpSp" {
            if let Some(r) = remove_graphic_frame_with_tbl(&mut ch[i]) {
                return Some(r);
            }
        }
    }
    None
}

/// Collect every `r:embed` rel id carried by an `<a:blip>` in the subtree
/// rooted at `node` (pre-order — group subtrees included).
fn collect_blip_rids(node: &XmlNode, out: &mut Vec<String>) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "blip" {
            if let Some(rid) = attr_local(attributes, "r:embed") {
                out.push(rid.clone());
            }
        }
        for c in children {
            collect_blip_rids(c, out);
        }
    }
}

/// Wave C7a: collect every `r:id` rel id carried by a `<c:chart>` element in
/// the subtree rooted at `node` (pre-order — group subtrees included). The
/// PptxDeleteShape chart-cascade counterpart of [`collect_blip_rids`]: a
/// removed chart graphicFrame's chart rel must go with it (W6 delete_shape
/// doctrine — rels + unreferenced parts cascade together).
fn collect_chart_rids(node: &XmlNode, out: &mut Vec<String>) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "chart" && name.prefix.as_deref() == Some("c") {
            if let Some(rid) = attr_local(attributes, "r:id") {
                out.push(rid.clone());
            }
        }
        for c in children {
            collect_chart_rids(c, out);
        }
    }
}

/// Apply `f` to every `<a:r>` element in the subtree (pre-order).
fn for_each_run_mut(node: &mut XmlNode, f: &mut dyn FnMut(&mut XmlNode)) {
    if node_local(node) == "r" {
        f(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            for_each_run_mut(c, f);
        }
    }
}

/// CT_TableCell sequence is txBody?, tcPr?, extLst? (ECMA-376 Part 1
/// §21.1.2.1.8 — txBody BEFORE tcPr; python-pptx `_tag_seq` and every
/// PowerPoint-written file agree). Locate the cell's `tcPr`, creating it
/// after the txBody (before extLst) when absent.
fn ensure_cell_tcpr(cell: &mut XmlNode) -> Option<&mut XmlNode> {
    let ch = children_mut(cell)?;
    if let Some(i) = ch.iter().position(|c| node_local(c) == "tcPr") {
        return Some(&mut ch[i]);
    }
    let pos = ch
        .iter()
        .position(|c| node_local(c) == "extLst")
        .unwrap_or(ch.len());
    ch.insert(pos, elem(a_tag("tcPr"), vec![], vec![]));
    Some(&mut ch[pos])
}

/// Reset a table cell's txBody to one empty paragraph (bodyPr + lstStyle +
/// `<a:p/>`), preserving the cell's tcPr. Creates the txBody (before tcPr)
/// when the cell lacks one.
fn reset_tc_txbody(tc: &mut XmlNode) {
    let Some(ch) = children_mut(tc) else {
        return;
    };
    let idx = match ch.iter().position(|c| node_local(c) == "txBody") {
        Some(i) => i,
        None => {
            let pos = ch
                .iter()
                .position(|c| matches!(node_local(c).as_str(), "tcPr" | "extLst"))
                .unwrap_or(ch.len());
            ch.insert(pos, elem(a_tag("txBody"), vec![], vec![]));
            pos
        }
    };
    if let XmlNode::Element { children: txc, .. } = &mut ch[idx] {
        *txc = vec![
            elem(a_tag("bodyPr"), vec![], vec![]),
            elem(a_tag("lstStyle"), vec![], vec![]),
            elem(a_tag("p"), vec![], vec![]),
        ];
    }
}

/// Write `text` as one plain run into the cell's first paragraph (the
/// python-pptx `cell.text = …` shape: `<a:r><a:t>…</a:t></a:r>`, no rPr).
fn set_tc_cell_text(tc: &mut XmlNode, text: &str) {
    let Some(ch) = children_mut(tc) else {
        return;
    };
    let Some(tx_idx) = ch.iter().position(|c| node_local(c) == "txBody") else {
        return;
    };
    let Some(XmlNode::Element { children: txc, .. }) = ch.get_mut(tx_idx) else {
        return;
    };
    let Some(p_idx) = txc.iter().position(|c| node_local(c) == "p") else {
        return;
    };
    if let XmlNode::Element { children: pc, .. } = &mut txc[p_idx] {
        pc.push(elem(a_tag("r"), vec![], vec![text_node(text)]));
    }
}

/// An `<a:t>` text node (XML-escaped) — the shared leaf builder.
fn text_node(text: &str) -> XmlNode {
    XmlNode::Element {
        name: a_tag("t"),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![XmlNode::Text {
            text: escape_xml_text(text),
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        }],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// One `<a:r>` run element from a [`gp_core::patch::RichRun`] (W5 part 2):
/// `<a:rPr lang="en-US" [sz] [b="1"] [i="1"] [u="sng"]>{solidFill}{latin}</a:rPr><a:t>…</a:t>`.
/// sz is hundredths-of-pt; `b`/`i` are written only when true; solidFill
/// precedes latin (CT_TextCharacterProperties sequence).
fn build_run_element(run: &gp_core::patch::RichRun) -> XmlNode {
    let mut rpr_attrs: Vec<(&str, String)> = vec![("lang", "en-US".to_string())];
    if let Some(sz) = run.font_size_pt {
        rpr_attrs.push(("sz", (((sz as f64) * 100.0).round() as i64).to_string()));
    }
    if run.bold {
        rpr_attrs.push(("b", "1".to_string()));
    }
    if run.italic {
        rpr_attrs.push(("i", "1".to_string()));
    }
    if run.underline == Some(true) {
        rpr_attrs.push(("u", "sng".to_string()));
    }
    let mut rpr_children: Vec<XmlNode> = Vec::new();
    if let Some(color) = &run.color {
        rpr_children.push(solid_fill_elem(color));
    }
    if let Some(font) = &run.font_name {
        rpr_children.push(elem(
            a_tag("latin"),
            vec![("typeface", escape_xml_attr(font))],
            vec![],
        ));
    }
    elem(
        a_tag("r"),
        vec![],
        vec![
            elem(a_tag("rPr"), rpr_attrs, rpr_children),
            text_node(&run.text),
        ],
    )
}

/// Split `total` EMU into `n` even integer parts; the remainder lands on the
/// LAST part (the total is preserved exactly).
fn split_emu_evenly(total: i64, n: usize) -> Vec<i64> {
    let n = n.max(1);
    let base = total / n as i64;
    let mut v = vec![base; n];
    let rem = total - base * n as i64;
    if let Some(last) = v.last_mut() {
        *last += rem;
    }
    v
}

/// Column count of a table: the `a:tblGrid/a:gridCol` count when present,
/// else the max tc count across rows (table_dims).
fn table_col_count(tbl: &XmlNode) -> usize {
    if let XmlNode::Element { children, .. } = tbl {
        if let Some(grid) = children.iter().find(|c| node_local(c) == "tblGrid") {
            if let XmlNode::Element { children: gc, .. } = grid {
                let n = gc.iter().filter(|c| node_local(c) == "gridCol").count();
                if n > 0 {
                    return n;
                }
            }
        }
    }
    table_dims(tbl).1
}

/// Index in `tbl`'s children vec at which to insert the `row_index`-th row
/// (insert BEFORE the current row_index-th `a:tr`; when row_index is at or
/// beyond the row count, after the LAST `a:tr`). None when the table has no
/// rows at all.
fn tr_insert_index(tbl: &XmlNode, row_index: usize) -> Option<usize> {
    let XmlNode::Element { children, .. } = tbl else {
        return None;
    };
    let mut r = 0usize;
    let mut after_last: Option<usize> = None;
    for (i, c) in children.iter().enumerate() {
        if node_local(c) == "tr" {
            if r == row_index {
                return Some(i);
            }
            r += 1;
            after_last = Some(i + 1);
        }
    }
    if r == 0 {
        None
    } else {
        after_last
    }
}

/// The `a:tblGrid` children vec of a table, creating the `tblGrid` (after
/// tblPr, before the first tr — CT_Table sequence) when absent.
fn tbl_grid_children_mut(tbl: &mut XmlNode) -> Option<&mut Vec<XmlNode>> {
    let ch = children_mut(tbl)?;
    if !ch.iter().any(|c| node_local(c) == "tblGrid") {
        let pos = ch
            .iter()
            .position(|c| node_local(c) == "tr")
            .unwrap_or(ch.len());
        ch.insert(pos, elem(a_tag("tblGrid"), vec![], vec![]));
    }
    let idx = ch.iter().position(|c| node_local(c) == "tblGrid")?;
    children_mut(&mut ch[idx])
}

/// The W5 part-2 "shape carries no table" refusal (OOX-E-066).
fn shape_has_no_table(shape_id: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-066",
        Severity::Error,
        format!(
            "Pptx table op: target shape '{}' carries no table (a:tbl)",
            shape_id
        ),
    )
}

/// The W5 part-2 "no spTree" refusal (reuses OOX-E-044, InsertPicture's code).
fn no_sp_tree(op: &str, slide_uri: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-044",
        Severity::Error,
        format!("{}: no spTree found on {}", op, slide_uri),
    )
}

// ---------------------------------------------------------------------------
// Wave C5 helpers (audit S5/R15/R17/G9): table-frame resolution, tableStyleId
// GUID validation, paragraph alignment mapping, tblPr/pPr schema-order
// inserts, and the two operand-refusal diagnostics (OOX-E-095 / OOX-E-096).
// ---------------------------------------------------------------------------

/// True when `node` has an `<a:tbl>` descendant (immutable containment test —
/// mirrors [`find_first_tbl_mut`]'s search without the mutable borrow).
fn contains_tbl_imm(node: &XmlNode) -> bool {
    if node_local(node) == "tbl" {
        return true;
    }
    if let XmlNode::Element { children, .. } = node {
        return children.iter().any(contains_tbl_imm);
    }
    false
}

/// The first `<p:graphicFrame>` (document order) carrying an `<a:tbl>`
/// descendant — the node that owns a table for the frame-extent update
/// (python-pptx's `Column.width` / `Row.height` setters keep the owning
/// graphicFrame's `<p:xfrm>/<a:ext>` in sync with the grid: `@cx` = sum of
/// column widths, `@cy` = sum of row heights).
fn find_first_table_frame_mut<'x>(node: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    if node_local(node) == "graphicFrame" && contains_tbl_imm(node) {
        return Some(node);
    }
    if let Some(ch) = children_mut(node) {
        for c in ch.iter_mut() {
            if let Some(f) = find_first_table_frame_mut(c) {
                return Some(f);
            }
        }
    }
    None
}

/// The `<a:tblPr>` node of a table, creating it when absent (CT_Table:
/// `tblPr?` is the FIRST child — before tblGrid/tr).
fn ensure_tblpr_mut<'x>(tbl: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    let ch = children_mut(tbl)?;
    if !ch.iter().any(|c| node_local(c) == "tblPr") {
        ch.insert(0, elem(a_tag("tblPr"), vec![], vec![]));
    }
    let idx = ch.iter().position(|c| node_local(c) == "tblPr")?;
    Some(&mut ch[idx])
}

/// The `<a:pPr>` node of a paragraph, creating it when absent (CT_TextParagraph:
/// `pPr?` is the FIRST child — before the run content).
fn ensure_ppr_mut<'x>(p: &'x mut XmlNode) -> Option<&'x mut XmlNode> {
    let ch = children_mut(p)?;
    if !ch.iter().any(|c| node_local(c) == "pPr") {
        ch.insert(0, elem(a_tag("pPr"), vec![], vec![]));
    }
    let idx = ch.iter().position(|c| node_local(c) == "pPr")?;
    Some(&mut ch[idx])
}

/// python-pptx `OptionalAttribute` default-removal semantics: `Some(true)`
/// writes `"1"`, `Some(false)` REMOVES the attribute (the default is absent),
/// `None` leaves it untouched.
fn set_boolean_attr(attrs: &mut BTreeMap<TagName, String>, name: &str, value: Option<bool>) {
    match value {
        Some(true) => set_attr(attrs, name, "1".to_string()),
        Some(false) => attrs.retain(|k, _| k.qname() != name),
        None => {}
    }
}

/// Validate + normalize a `tableStyleId` operand (Wave C5). Accepts the
/// braced `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` GUID form and the bare
/// form; returns the braced spelling (the python-pptx template form —
/// `{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}`). The case is preserved (a GUID
/// is case-insensitive; stichos writes what was given). Malformed →
/// `OOX-E-095`.
fn validate_table_style_guid(raw: &str) -> Result<String, Diagnostic> {
    let refusal = |reason: String| {
        Diagnostic::new(
            "OOX-E-095",
            Severity::Error,
            format!("PptxSetTableProps: refusing — {}", reason),
        )
    };
    let trimmed = raw.trim();
    let core = if let Some(rest) = trimmed.strip_prefix('{') {
        match rest.strip_suffix('}') {
            Some(c) => c,
            None => {
                return Err(refusal(format!(
                    "malformed tableStyleId '{}' — the opening brace has no closing brace",
                    raw
                )))
            }
        }
    } else if trimmed.ends_with('}') {
        return Err(refusal(format!(
            "malformed tableStyleId '{}' — a closing brace without an opening brace",
            raw
        )));
    } else {
        trimmed
    };
    let groups: Vec<&str> = core.split('-').collect();
    let widths = [8usize, 4, 4, 4, 12];
    let well_formed = groups.len() == widths.len()
        && groups.iter().zip(widths.iter()).all(|(g, n)| {
            g.len() == *n && !g.is_empty() && g.chars().all(|c| c.is_ascii_hexdigit())
        });
    if !well_formed {
        return Err(refusal(format!(
            "malformed tableStyleId '{}' — expected XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX (8-4-4-4-12 hex digits, braces optional)",
            raw
        )));
    }
    Ok(format!("{{{}}}", core))
}

/// Map a paragraph-alignment operand to its `<a:pPr/@algn>` value (Wave C5).
/// Accepts the python-pptx `PP_PARAGRAPH_ALIGNMENT` friendly names AND the
/// OOXML attribute values, case-insensitive (`thai_distribute`/`thaidist`
/// → `thaiDist`, `justify_low`/`justlow` → `justLow`). Unknown → None (the
/// caller refuses `OOX-E-096`).
fn map_paragraph_alignment(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" | "l" => Some("l"),
        "center" | "ctr" => Some("ctr"),
        "right" | "r" => Some("r"),
        "justify" | "just" => Some("just"),
        "distribute" | "dist" => Some("dist"),
        "thai_distribute" | "thaidistribute" | "thaidist" => Some("thaiDist"),
        "justify_low" | "justifylow" | "justlow" => Some("justLow"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Element builders
// ---------------------------------------------------------------------------

/// `#RRGGBB` / `RRGGBB` → uppercase 6-digit hex for `a:srgbClr/@val`.
fn srgb_val(color: &str) -> String {
    color.trim_start_matches('#').to_uppercase()
}

/// `<a:solidFill><a:srgbClr val="RRGGBB"/></a:solidFill>` (text-escaped attr).
fn solid_fill_elem(color: &str) -> XmlNode {
    elem(
        a_tag("solidFill"),
        vec![],
        vec![elem(
            a_tag("srgbClr"),
            vec![("val", escape_xml_attr(&srgb_val(color)))],
            vec![],
        )],
    )
}

/// Schema-correct `p:pic` element for InsertPicture.
fn build_pic_element(
    pic_id: i64,
    rid: &str,
    alt_text: Option<&str>,
    x_emu: i64,
    y_emu: i64,
    w_emu: i64,
    h_emu: i64,
) -> XmlNode {
    let mut cnv_attrs: Vec<(&str, String)> = vec![
        ("id", pic_id.to_string()),
        ("name", format!("Picture {}", pic_id)),
    ];
    if let Some(alt) = alt_text {
        if !alt.is_empty() {
            cnv_attrs.push(("descr", escape_xml_attr(alt)));
        }
    }
    elem(
        mk_tag("pic", &Some("p".into())),
        vec![],
        vec![
            elem(
                mk_tag("nvPicPr", &Some("p".into())),
                vec![],
                vec![
                    elem(p_tag("cNvPr"), cnv_attrs, vec![]),
                    elem(
                        mk_tag("cNvPicPr", &Some("p".into())),
                        vec![],
                        vec![elem(
                            a_tag("picLocks"),
                            vec![("noChangeAspect", "1".into())],
                            vec![],
                        )],
                    ),
                    elem(mk_tag("nvPr", &Some("p".into())), vec![], vec![]),
                ],
            ),
            elem(
                p_tag("blipFill"),
                vec![],
                vec![
                    elem(
                        a_tag("blip"),
                        vec![("r:embed", escape_xml_attr(rid))],
                        vec![],
                    ),
                    elem(
                        a_tag("stretch"),
                        vec![],
                        vec![elem(a_tag("fillRect"), vec![], vec![])],
                    ),
                ],
            ),
            elem(
                mk_tag("spPr", &Some("p".into())),
                vec![],
                vec![
                    elem(
                        a_tag("xfrm"),
                        vec![],
                        vec![
                            elem(
                                a_tag("off"),
                                vec![("x", x_emu.to_string()), ("y", y_emu.to_string())],
                                vec![],
                            ),
                            elem(
                                a_tag("ext"),
                                vec![("cx", w_emu.to_string()), ("cy", h_emu.to_string())],
                                vec![],
                            ),
                        ],
                    ),
                    elem(
                        a_tag("prstGeom"),
                        vec![("prst", "rect".into())],
                        vec![elem(a_tag("avLst"), vec![], vec![])],
                    ),
                ],
            ),
        ],
    )
}

/// PresentationML-namespaced (`p:`) tag — slide siblings like `p:cNvPr` use
/// the `p:` prefix; mirror that.
fn p_tag(local: &str) -> TagName {
    mk_tag(local, &Some("p".into()))
}

/// A minimal notes body placeholder shape (`ph type="body" idx="1"`) with the
/// notes text — appended when an existing notesSlide has no body placeholder.
fn build_notes_body_sp(notes: &str) -> XmlNode {
    let mut paragraphs: Vec<XmlNode> = Vec::new();
    for line in notes.split('\n') {
        if line.is_empty() {
            paragraphs.push(elem(a_tag("p"), vec![], vec![]));
            continue;
        }
        paragraphs.push(elem(
            a_tag("p"),
            vec![],
            vec![elem(
                a_tag("r"),
                vec![],
                vec![
                    elem(a_tag("rPr"), vec![("lang", "en-US".into())], vec![]),
                    elem(
                        a_tag("t"),
                        vec![],
                        vec![XmlNode::Text {
                            text: escape_xml_text(line),
                            span: ByteSpan {
                                offset: 0,
                                length: 0,
                            },
                        }],
                    ),
                ],
            )],
        ));
    }
    elem(
        mk_tag("sp", &Some("p".into())),
        vec![],
        vec![
            elem(
                mk_tag("nvSpPr", &Some("p".into())),
                vec![],
                vec![
                    elem(
                        mk_tag("cNvPr", &Some("p".into())),
                        vec![("id", "2".into()), ("name", "Notes Placeholder".into())],
                        vec![],
                    ),
                    elem(
                        mk_tag("cNvSpPr", &Some("p".into())),
                        vec![],
                        vec![elem(a_tag("spLocks"), vec![("noGrp", "1".into())], vec![])],
                    ),
                    elem(
                        mk_tag("nvPr", &Some("p".into())),
                        vec![],
                        vec![elem(
                            mk_tag("ph", &Some("p".into())),
                            vec![("type", "body".into()), ("idx", "1".into())],
                            vec![],
                        )],
                    ),
                ],
            ),
            elem(mk_tag("spPr", &Some("p".into())), vec![], vec![]),
            elem(mk_tag("txBody", &Some("p".into())), vec![], {
                let mut tx: Vec<XmlNode> = vec![
                    elem(a_tag("bodyPr"), vec![], vec![]),
                    elem(a_tag("lstStyle"), vec![], vec![]),
                ];
                tx.extend(paragraphs);
                tx
            }),
        ],
    )
}

/// Full notesSlide part bytes (ECMA-376 §19.3.3 CT_NotesSlide content model:
/// cSld/spTree with a body placeholder carrying the notes text).
///
/// `pub(crate)`: the create route (`create_pptx.rs`, G3/P3) emits the SAME
/// bytes for IR slide notes — one encoding, two call sites.
pub(crate) fn build_notes_slide_bytes(notes: &str) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(XML_PROLOG);
    s.push_str("<p:notes xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    s.push_str("<p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>");
    let sp = build_notes_body_sp(notes);
    s.push_str(&String::from_utf8_lossy(&sp.to_bytes()));
    s.push_str("</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:notes>");
    s.into_bytes()
}

/// First node (depth-first) whose local name is `spTree`.
fn find_sp_tree<'n>(node: &'n XmlNode) -> Option<&'n XmlNode> {
    if node_local(node) == "spTree" {
        return Some(node);
    }
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let Some(found) = find_sp_tree(c) {
                return Some(found);
            }
        }
    }
    None
}

/// True when the node carries a `<p:ph/>` (local name "ph") descendant.
fn has_ph_descendant(node: &XmlNode) -> bool {
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if node_local(c) == "ph" || has_ph_descendant(c) {
                return true;
            }
        }
    }
    false
}

/// Direct `<p:sp>` children of a layout's spTree that carry a placeholder
/// (`<p:ph/>` descendant), cloned VERBATIM — python-pptx
/// `clone_layout_placeholders` semantics; cloned cNvPr ids are left as-is
/// (python-pptx tolerates the layout id space, and PowerPoint renumbers on
/// open).
fn layout_placeholder_shapes(root: &XmlNode) -> Vec<XmlNode> {
    let mut out = Vec::new();
    if let Some(tree) = find_sp_tree(root) {
        if let XmlNode::Element { children, .. } = tree {
            for c in children.iter() {
                if node_local(c) == "sp" && has_ph_descendant(c) {
                    out.push(c.clone());
                }
            }
        }
    }
    out
}

/// Minimal valid CT_PresentationSlide bytes for an added slide (W5): p/a/r
/// namespace declarations, cSld/spTree with the standard group properties
/// (nvGrpSpPr cNvPr id=1 + grpSpPr xfrm off/ext 0 — the pattern PowerPoint
/// emits), the cloned layout placeholders, and clrMapOvr.
fn build_new_slide_bytes(placeholders: &[XmlNode]) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(XML_PROLOG);
    s.push_str("<p:sld xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    s.push_str("<p:cSld><p:spTree>");
    s.push_str("<p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>");
    s.push_str("<p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>");
    for ph in placeholders {
        s.push_str(&String::from_utf8_lossy(&ph.to_bytes()));
    }
    s.push_str("</p:spTree></p:cSld>");
    s.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    s.push_str("</p:sld>");
    s.into_bytes()
}

// ---------------------------------------------------------------------------
// Wave C7a (audit 03-python-pptx V11): chart part XML generator. Extended by
// Wave C7b (full XL_CHART_TYPE matrix — see `PlotFamily`/`ChartSpec` below —
// plus axes/legend/series formatting).
//
// The emitted <c:chartSpace> mirrors the python-pptx 1.0.2 golden references
// (measured — `pptx/chart/xmlwriter.py` templates + the packed reference
// decks). C7b adds `<c:legend>` (opt-in via the `legend`/`legend_position`
// fields), axis titles (`category_axis_title`/`value_axis_title`), and series
// colors. It still deliberately omits `<c:txPr>` and — unlike a native
// python-pptx chart — `<c:externalData>` / an embedded worksheet workbook
// (`ppt/embeddings/*.xlsx`): that is a C7b deferral, not an oversight. Rationale
// (docs/alignment-audit-2026-12-13.md §9.5): (1) it is not in C7b's acceptance
// criteria; (2) a chart part WITHOUT externalData/rels is loadable by
// python-pptx (measured) — the `<c:numCache>`/`<c:strCache>` caches carry the
// data python-pptx reads back; (3) shipping one correctly needs a full valid
// xlsx blob + chart rels + CT override + `<c:externalData>` wiring AND a delete
// cascade that sees batch-queued rels (`cascade_chart_part` currently reads the
// COMMITTED package rels), which would touch shared delete logic. The `c:f`
// formula refs are still emitted (schema-required) and are inert without the
// workbook.
// ---------------------------------------------------------------------------

/// The plot family of a generated chart — the `<c:*Chart>` element python-pptx
/// 1.0.2's `PlotFactory` recognises (C7b). Each family maps to one or more
/// `XL_CHART_TYPE` members via [`ChartSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlotFamily {
    /// `<c:areaChart>`
    Area,
    /// `<c:area3DChart>` (python-pptx can READ but not create it)
    Area3D,
    /// `<c:barChart>` (barDir col or bar)
    Bar,
    /// `<c:lineChart>`
    Line,
    /// `<c:pieChart>`
    Pie,
    /// `<c:doughnutChart>`
    Doughnut,
    /// `<c:radarChart>`
    Radar,
    /// `<c:scatterChart>`
    Scatter,
    /// `<c:bubbleChart>`
    Bubble,
}

/// How a chart's series carry their data (drives the `<c:ser>` shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeriesData {
    /// Category charts: `<c:cat>` (shared categories) + `<c:val>`.
    Category,
    /// Scatter: per-series `<c:xVal>` + `<c:yVal>`.
    Xy,
    /// Bubble: `<c:xVal>` + `<c:yVal>` + `<c:bubbleSize>`.
    Bubble,
}

/// Which axes a plot family carries in its `<c:plotArea>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AxesKind {
    /// `<c:catAx>` + `<c:valAx>` (area/bar/line/radar/area3D).
    CatVal,
    /// No axes (pie/doughnut).
    None,
    /// Two `<c:valAx>` (scatter/bubble: x + y value axes).
    TwoVal,
}

/// The per-series `<c:marker>` decoration (the element python-pptx's
/// `PlotTypeInspector` reads to separate LINE from LINE_MARKERS and RADAR from
/// RADAR_MARKERS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SerMarker {
    /// No `<c:marker>` element.
    None,
    /// `<c:marker><c:symbol val="none"/></c:marker>`.
    SymbolNone,
}

/// The full decoration spec for one chart type (C7b). Built by
/// [`parse_chart_spec`]; consumed by the `<c:ser>` / plot / axes / part
/// builders. Every field is the measured python-pptx 1.0.2 golden shape.
#[derive(Debug, Clone, Copy)]
struct ChartSpec {
    family: PlotFamily,
    data: SeriesData,
    axes: AxesKind,
    /// `<c:grouping @val>` (area/bar/line/area3D); `None` for the rest.
    grouping: Option<&'static str>,
    /// `<c:barDir @val>` (bar family only: `col` / `bar`).
    bar_dir: Option<&'static str>,
    /// `<c:varyColors @val>`; `None` omits the element (bar family).
    vary_colors: Option<&'static str>,
    /// `<c:radarStyle @val>` (radar family only).
    radar_style: Option<&'static str>,
    /// `<c:scatterStyle @val>` (scatter family only).
    scatter_style: Option<&'static str>,
    /// Per-series marker decoration.
    ser_marker: SerMarker,
    /// `<c:ser>/<c:explosion val="25"/>` present (pie/doughnut exploded).
    ser_explosion: bool,
    /// `<c:ser>/<c:spPr>/<a:ln>/<a:noFill>` present (XY_SCATTER).
    ser_sp_pr_no_fill: bool,
    /// `<c:ser>/<c:smooth val="0"/>` present (line/radar/scatter).
    ser_smooth: bool,
    /// `<c:ser>/<c:bubble3D @val>` (bubble family).
    bubble3d: Option<bool>,
    /// `<c:overlap @val>` (stacked/percentStacked bar).
    overlap: Option<&'static str>,
    /// `<c:firstSliceAng @val>` (doughnut).
    first_slice_ang: Option<&'static str>,
    /// `<c:holeSize @val>` (doughnut).
    hole_size: Option<&'static str>,
    /// `<c:bubbleScale @val>` (bubble).
    bubble_scale: Option<&'static str>,
    /// `<c:showNegBubbles @val>` (bubble).
    show_neg_bubbles: Option<&'static str>,
    /// Category-axis side for CatVal families (`b` or `l`; bar is `l`).
    cat_ax_pos: &'static str,
}

impl ChartSpec {
    /// Whether the `<c:chartSpace>` carries `<c:date1904>` (measured: every
    /// python-pptx template EXCEPT pie/scatter/bubble emits it).
    fn has_date1904(self) -> bool {
        !matches!(
            self.family,
            PlotFamily::Pie | PlotFamily::Scatter | PlotFamily::Bubble
        )
    }
}

impl PlotFamily {
    fn parse(raw: &str) -> Option<ChartSpec> {
        parse_chart_spec(raw)
    }
}

/// Map a `PptxAddChart::chart_type` wire name (the snake_case of a python-pptx
/// `XL_CHART_TYPE` member, matched case-insensitively) to its [`ChartSpec`].
///
/// Returns `None` for anything outside the 32-type supported set — including
/// the 41 XL_CHART_TYPE members python-pptx 1.0.2 can NEITHER create NOR read
/// back (surface/stock/3D-bar-line-pie/cone/cylinder/pyramid/of-pie); the op
/// refuses those honestly (`OOX-E-098`), never emitting an element python-pptx
/// cannot read. The full mapping table is documented on the PatchOp variant.
fn parse_chart_spec(raw: &str) -> Option<ChartSpec> {
    // Common defaults; each arm overrides what it needs.
    const CAT: SeriesData = SeriesData::Category;
    let base = |family: PlotFamily, data: SeriesData, axes: AxesKind| ChartSpec {
        family,
        data,
        axes,
        grouping: None,
        bar_dir: None,
        vary_colors: None,
        radar_style: None,
        scatter_style: None,
        ser_marker: SerMarker::None,
        ser_explosion: false,
        ser_sp_pr_no_fill: false,
        ser_smooth: false,
        bubble3d: None,
        overlap: None,
        first_slice_ang: None,
        hole_size: None,
        bubble_scale: None,
        show_neg_bubbles: None,
        cat_ax_pos: "b",
    };
    Some(match raw.trim().to_ascii_lowercase().as_str() {
        // --- bar / column (barChart, barDir col|bar) ---
        "column_clustered" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("clustered");
            s.bar_dir = Some("col");
            s
        }
        "column_stacked" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.bar_dir = Some("col");
            s.overlap = Some("100");
            s
        }
        "column_stacked_100" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.bar_dir = Some("col");
            s.overlap = Some("100");
            s
        }
        "bar_clustered" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("clustered");
            s.bar_dir = Some("bar");
            s.cat_ax_pos = "l";
            s
        }
        "bar_stacked" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.bar_dir = Some("bar");
            s.overlap = Some("100");
            s.cat_ax_pos = "l";
            s
        }
        "bar_stacked_100" => {
            let mut s = base(PlotFamily::Bar, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.bar_dir = Some("bar");
            s.overlap = Some("100");
            s.cat_ax_pos = "l";
            s
        }
        // --- area (areaChart) ---
        "area" => {
            let mut s = base(PlotFamily::Area, CAT, AxesKind::CatVal);
            s.grouping = Some("standard");
            s.vary_colors = Some("0");
            s
        }
        "area_stacked" => {
            let mut s = base(PlotFamily::Area, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.vary_colors = Some("0");
            s
        }
        "area_stacked_100" => {
            let mut s = base(PlotFamily::Area, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.vary_colors = Some("0");
            s
        }
        // --- 3D area (area3DChart — python-pptx reads, cannot create) ---
        "three_d_area" => {
            let mut s = base(PlotFamily::Area3D, CAT, AxesKind::CatVal);
            s.grouping = Some("standard");
            s.vary_colors = Some("0");
            s
        }
        "three_d_area_stacked" => {
            let mut s = base(PlotFamily::Area3D, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.vary_colors = Some("0");
            s
        }
        "three_d_area_stacked_100" => {
            let mut s = base(PlotFamily::Area3D, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.vary_colors = Some("0");
            s
        }
        // --- line (lineChart) ---
        "line" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("standard");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        "line_markers" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("standard");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        "line_stacked" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        "line_markers_stacked" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("stacked");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        "line_stacked_100" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        "line_markers_stacked_100" => {
            let mut s = base(PlotFamily::Line, CAT, AxesKind::CatVal);
            s.grouping = Some("percentStacked");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        // --- pie (pieChart) ---
        "pie" => {
            let mut s = base(PlotFamily::Pie, CAT, AxesKind::None);
            s.vary_colors = Some("1");
            s
        }
        "pie_exploded" => {
            let mut s = base(PlotFamily::Pie, CAT, AxesKind::None);
            s.vary_colors = Some("1");
            s.ser_explosion = true;
            s
        }
        // --- doughnut (doughnutChart) ---
        "doughnut" => {
            let mut s = base(PlotFamily::Doughnut, CAT, AxesKind::None);
            s.vary_colors = Some("1");
            s.first_slice_ang = Some("0");
            s.hole_size = Some("50");
            s
        }
        "doughnut_exploded" => {
            let mut s = base(PlotFamily::Doughnut, CAT, AxesKind::None);
            s.vary_colors = Some("1");
            s.ser_explosion = true;
            s.first_slice_ang = Some("0");
            s.hole_size = Some("50");
            s
        }
        // --- radar (radarChart) ---
        "radar" => {
            let mut s = base(PlotFamily::Radar, CAT, AxesKind::CatVal);
            s.radar_style = Some("marker");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        "radar_markers" => {
            let mut s = base(PlotFamily::Radar, CAT, AxesKind::CatVal);
            s.radar_style = Some("marker");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        "radar_filled" => {
            let mut s = base(PlotFamily::Radar, CAT, AxesKind::CatVal);
            s.radar_style = Some("filled");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        // --- scatter (scatterChart) ---
        "xy_scatter" => {
            let mut s = base(PlotFamily::Scatter, SeriesData::Xy, AxesKind::TwoVal);
            s.scatter_style = Some("lineMarker");
            s.vary_colors = Some("0");
            s.ser_sp_pr_no_fill = true;
            s.ser_smooth = true;
            s
        }
        "xy_scatter_lines" => {
            let mut s = base(PlotFamily::Scatter, SeriesData::Xy, AxesKind::TwoVal);
            s.scatter_style = Some("lineMarker");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        "xy_scatter_lines_no_markers" => {
            let mut s = base(PlotFamily::Scatter, SeriesData::Xy, AxesKind::TwoVal);
            s.scatter_style = Some("lineMarker");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        "xy_scatter_smooth" => {
            let mut s = base(PlotFamily::Scatter, SeriesData::Xy, AxesKind::TwoVal);
            s.scatter_style = Some("smoothMarker");
            s.vary_colors = Some("0");
            s.ser_smooth = true;
            s
        }
        "xy_scatter_smooth_no_markers" => {
            let mut s = base(PlotFamily::Scatter, SeriesData::Xy, AxesKind::TwoVal);
            s.scatter_style = Some("smoothMarker");
            s.vary_colors = Some("0");
            s.ser_marker = SerMarker::SymbolNone;
            s.ser_smooth = true;
            s
        }
        // --- bubble (bubbleChart) ---
        "bubble" => {
            let mut s = base(PlotFamily::Bubble, SeriesData::Bubble, AxesKind::TwoVal);
            s.vary_colors = Some("0");
            s.bubble3d = Some(false);
            s.bubble_scale = Some("100");
            s.show_neg_bubbles = Some("0");
            s
        }
        "bubble_three_d_effect" => {
            let mut s = base(PlotFamily::Bubble, SeriesData::Bubble, AxesKind::TwoVal);
            s.vary_colors = Some("0");
            s.bubble3d = Some(true);
            s.bubble_scale = Some("100");
            s.show_neg_bubbles = Some("0");
            s
        }
        _ => return None,
    })
}

/// Format one chart data point the way python-pptx's `c:numCache` emits it
/// (measured: `str(float)` — integral values print with a trailing ".0",
/// 22.0 → "22.0", 123456789.0 → "123456789.0"). Non-integrals take Rust's
/// shortest round-trip repr. Exponential-notation values can differ from
/// python-pptx's `str()` in the exponent padding ("1e-9" vs "1e-09") — the
/// parsed value is identical; documented deviation.
fn fmt_chart_value(v: f64) -> String {
    if v.is_finite() && v == v.trunc() && v.abs() < 1e16 {
        format!("{:.1}", v)
    } else {
        format!("{:?}", v)
    }
}

/// Excel column name for a 0-based series column index (0 → "A", 1 → "B",
/// 26 → "AA") — the `c:f` formula references mirror python-pptx's
/// `Sheet1!$B$1`-style layout (categories in column A, series i in column
/// B+i). The formulas are inert without an embedded workbook — C7b deliberately
/// does NOT ship one (see the chart-generator header note above and the
/// deferral recorded in docs/alignment-audit-2026-12-13.md §9.5); the caches
/// carry the data python-pptx reads. The `c:f` formulas are nonetheless
/// schema-required inside `c:strRef`/`c:numRef`, so they are emitted.
fn excel_col_name(idx: usize) -> String {
    let mut n = idx;
    let mut name = String::new();
    loop {
        name.insert(0, (b'A' + (n % 26) as u8) as char);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    name
}

/// One `<c:pt>` of a string/number cache: `<c:pt idx="i"><c:v>text</c:v></c:pt>`.
fn chart_cache_pt(idx: usize, value: &str) -> String {
    format!(
        "<c:pt idx=\"{}\"><c:v>{}</c:v></c:pt>",
        idx,
        escape_xml_text(value)
    )
}

/// A `<c:numRef>` numeric cache block (formatCode "General" — the
/// CategoryChartData/XyChartData default), with the `c:f` formula reference.
fn chart_num_ref(f_formula: &str, values: &[f64]) -> String {
    let n = values.len();
    let mut s = format!(
        "<c:numRef><c:f>{}</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val=\"{}\"/>",
        f_formula, n
    );
    for (i, v) in values.iter().enumerate() {
        s.push_str(&chart_cache_pt(i, &fmt_chart_value(*v)));
    }
    s.push_str("</c:numCache></c:numRef>");
    s
}

/// The optional `<c:spPr>` series properties: an `RRGGBB` solid fill (C7b
/// `color`) and/or the XY_SCATTER `<a:ln><a:noFill/></a:ln>` (no connecting
/// line). `None` when neither is present. CT_ShapeProperties order: the fill
/// precedes the line.
fn build_chart_ser_sp_pr(ser: &PptxChartSeries, spec: &ChartSpec) -> Option<String> {
    let fill = ser.color.as_ref().map(|c| {
        format!(
            "<a:solidFill><a:srgbClr val=\"{}\"/></a:solidFill>",
            escape_xml_attr(c)
        )
    });
    let ln = spec
        .ser_sp_pr_no_fill
        .then(|| "<a:ln w=\"47625\"><a:noFill/></a:ln>");
    if fill.is_none() && ln.is_none() {
        return None;
    }
    let mut inner = String::new();
    if let Some(f) = fill {
        inner.push_str(&f);
    }
    if let Some(l) = ln {
        inner.push_str(l);
    }
    Some(format!("<c:spPr>{}</c:spPr>", inner))
}

/// One `<c:ser>` (python-pptx golden shape, measured per family). The shape
/// branches on [`SeriesData`]:
/// * `Category` — idx, order, tx, [spPr], [marker], [explosion], cat, val,
///   [smooth] (the line/radar marker `symbol="none"` is what python-pptx's
///   `PlotTypeInspector` reads to map a lineChart to LINE vs LINE_MARKERS).
/// * `Xy` (scatter) — idx, order, tx, [spPr], xVal, yVal, smooth.
/// * `Bubble` — idx, order, tx, [spPr], invertIfNegative, xVal, yVal,
///   bubbleSize, bubble3D.
fn build_chart_ser_xml(
    idx: usize,
    ser: &PptxChartSeries,
    categories: &[String],
    spec: &ChartSpec,
) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "<c:ser><c:idx val=\"{}\"/><c:order val=\"{}\"/>",
        idx, idx
    ));
    // Series name (column B+idx, header row 1).
    let col = excel_col_name(idx + 1);
    s.push_str(&format!(
        "<c:tx><c:strRef><c:f>Sheet1!${}$1</c:f><c:strCache><c:ptCount val=\"1\"/>{}",
        col,
        chart_cache_pt(0, &ser.name)
    ));
    s.push_str("</c:strCache></c:strRef></c:tx>");
    // Optional spPr (solid fill and/or scatter no-line).
    if let Some(sp) = build_chart_ser_sp_pr(ser, spec) {
        s.push_str(&sp);
    }
    match spec.data {
        SeriesData::Category => {
            if spec.ser_marker == SerMarker::SymbolNone {
                s.push_str("<c:marker><c:symbol val=\"none\"/></c:marker>");
            }
            if spec.ser_explosion {
                s.push_str("<c:explosion val=\"25\"/>");
            }
            // Categories (shared across series — column A).
            let n = categories.len();
            s.push_str(&format!(
                "<c:cat><c:strRef><c:f>Sheet1!$A$2:$A${}</c:f><c:strCache><c:ptCount val=\"{}\"/>",
                1 + n,
                n
            ));
            for (i, cat) in categories.iter().enumerate() {
                s.push_str(&chart_cache_pt(i, cat));
            }
            s.push_str("</c:strCache></c:strRef></c:cat>");
            // Values (column B+idx).
            s.push_str("<c:val>");
            s.push_str(&chart_num_ref(
                &format!("Sheet1!${}$2:${}${}", col, col, 1 + categories.len()),
                &ser.values,
            ));
            s.push_str("</c:val>");
            if spec.ser_smooth {
                s.push_str("<c:smooth val=\"0\"/>");
            }
        }
        SeriesData::Xy => {
            let n = ser.values.len();
            // Per-series marker (XY_SCATTER_*_NO_MARKERS): symbol="none" is
            // what python-pptx's PlotTypeInspector reads to separate the
            // _NO_MARKERS members. Emitted after tx/spPr, before xVal.
            if spec.ser_marker == SerMarker::SymbolNone {
                s.push_str("<c:marker><c:symbol val=\"none\"/></c:marker>");
            }
            // xVal (column A), yVal (column B+idx).
            s.push_str("<c:xVal>");
            s.push_str(&chart_num_ref(
                &format!("Sheet1!$A$2:$A${}", 1 + n),
                ser.x_values.as_deref().unwrap_or(&ser.values),
            ));
            s.push_str("</c:xVal>");
            s.push_str("<c:yVal>");
            s.push_str(&chart_num_ref(
                &format!("Sheet1!${}$2:${}${}", col, col, 1 + n),
                &ser.values,
            ));
            s.push_str("</c:yVal>");
            if spec.ser_smooth {
                s.push_str("<c:smooth val=\"0\"/>");
            }
        }
        SeriesData::Bubble => {
            s.push_str("<c:invertIfNegative val=\"0\"/>");
            let n = ser.values.len();
            s.push_str("<c:xVal>");
            s.push_str(&chart_num_ref(
                &format!("Sheet1!$A$2:$A${}", 1 + n),
                ser.x_values.as_deref().unwrap_or(&ser.values),
            ));
            s.push_str("</c:xVal>");
            s.push_str("<c:yVal>");
            s.push_str(&chart_num_ref(
                &format!("Sheet1!${}$2:${}${}", col, col, 1 + n),
                &ser.values,
            ));
            s.push_str("</c:yVal>");
            s.push_str("<c:bubbleSize>");
            s.push_str(&chart_num_ref(
                &format!(
                    "Sheet1!${}$2:${}${}",
                    excel_col_name(idx + 2),
                    excel_col_name(idx + 2),
                    1 + n
                ),
                ser.bubble_sizes.as_deref().unwrap_or(&ser.values),
            ));
            s.push_str("</c:bubbleSize>");
            let b3d = spec.bubble3d.unwrap_or(false);
            s.push_str(&format!(
                "<c:bubble3D val=\"{}\"/>",
                if b3d { 1 } else { 0 }
            ));
        }
    }
    s.push_str("</c:ser>");
    s
}

/// The `<c:catAx>` + `<c:valAx>` pair (python-pptx golden shape, measured).
/// `cat_ax_pos`: "b" for column/line/area/radar, "l" for bar (the value axis
/// takes the opposite side). Optional axis titles (C7b) render as the
/// `<c:title>/<c:tx>/<c:rich>` element inside each axis.
fn build_chart_cat_val_axes_xml(
    cat_ax_pos: &str,
    cat_title: Option<&str>,
    val_title: Option<&str>,
) -> String {
    let val_ax_pos = if cat_ax_pos == "b" { "l" } else { "b" };
    let cat_id = CHART_CAT_AX_ID;
    let val_id = CHART_VAL_AX_ID;
    let cat_title_xml = cat_title.map(axis_title_xml).unwrap_or_default();
    let val_title_xml = val_title.map(axis_title_xml).unwrap_or_default();
    format!(
        concat!(
            "<c:catAx><c:axId val=\"{cat_id}\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling>",
            "<c:delete val=\"0\"/><c:axPos val=\"{cat_pos}\"/>",
            "{cat_title}<c:majorTickMark val=\"out\"/>",
            "<c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>",
            "<c:crossAx val=\"{val_id}\"/><c:crosses val=\"autoZero\"/><c:auto val=\"1\"/>",
            "<c:lblAlgn val=\"ctr\"/><c:lblOffset val=\"100\"/><c:noMultiLvlLbl val=\"0\"/></c:catAx>",
            "<c:valAx><c:axId val=\"{val_id}\"/><c:scaling/><c:delete val=\"0\"/>",
            "<c:axPos val=\"{val_pos}\"/><c:majorGridlines/>",
            "{val_title}<c:majorTickMark val=\"out\"/>",
            "<c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>",
            "<c:crossAx val=\"{cat_id}\"/><c:crosses val=\"autoZero\"/></c:valAx>"
        ),
        cat_id = cat_id,
        val_id = val_id,
        cat_pos = cat_ax_pos,
        val_pos = val_ax_pos,
        cat_title = cat_title_xml,
        val_title = val_title_xml,
    )
}

/// The two `<c:valAx>` pair for scatter/bubble (x = bottom, y = left; both
/// value axes, python-pptx golden shape measured). The bottom (x) axis carries
/// no gridlines; the left (y) axis does.
fn build_chart_two_val_axes_xml() -> String {
    let x_id = CHART_CAT_AX_ID;
    let y_id = CHART_VAL_AX_ID;
    format!(
        concat!(
            "<c:valAx><c:axId val=\"{x_id}\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling>",
            "<c:delete val=\"0\"/><c:axPos val=\"b\"/><c:numFmt formatCode=\"General\" sourceLinked=\"1\"/>",
            "<c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>",
            "<c:crossAx val=\"{y_id}\"/><c:crosses val=\"autoZero\"/><c:crossBetween val=\"midCat\"/></c:valAx>",
            "<c:valAx><c:axId val=\"{y_id}\"/><c:scaling><c:orientation val=\"minMax\"/></c:scaling>",
            "<c:delete val=\"0\"/><c:axPos val=\"l\"/><c:majorGridlines/>",
            "<c:numFmt formatCode=\"General\" sourceLinked=\"1\"/>",
            "<c:majorTickMark val=\"out\"/><c:minorTickMark val=\"none\"/><c:tickLblPos val=\"nextTo\"/>",
            "<c:crossAx val=\"{x_id}\"/><c:crosses val=\"autoZero\"/><c:crossBetween val=\"midCat\"/></c:valAx>"
        ),
        x_id = x_id,
        y_id = y_id,
    )
}

/// An axis `<c:title>` (C7b): rich text body, one paragraph/run — the same
/// shape as the chart title but anchored to the axis.
fn axis_title_xml(title: &str) -> String {
    format!(
        concat!(
            "<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/>",
            "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
            "</c:rich></c:tx><c:overlay val=\"0\"/></c:title>"
        ),
        escape_xml_text(title)
    )
}

/// The `<c:legend>` element (C7b). `position` is the raw `c:legendPos @val`
/// (`r`/`l`/`t`/`b`/`tr`); python-pptx golden shape measured.
fn build_chart_legend_xml(position: &str) -> String {
    format!(
        "<c:legend><c:legendPos val=\"{}\"/><c:overlay val=\"0\"/></c:legend>",
        escape_xml_attr(position)
    )
}

/// Map a friendly legend position (`right`/`left`/`top`/`bottom`/`top_right`,
/// case-insensitive) to the raw `c:legendPos @val`. `None` (or an unknown
/// value) defaults to `right` (`r`) — the python-pptx default.
fn legend_pos_val(position: Option<&str>) -> &'static str {
    match position.map(|p| p.trim().to_ascii_lowercase()) {
        Some(ref p) if p == "left" => "l",
        Some(ref p) if p == "top" => "t",
        Some(ref p) if p == "bottom" => "b",
        Some(ref p) if p == "top_right" => "tr",
        _ => "r",
    }
}

/// The chart title (python-pptx golden shape, measured): rich text body with
/// one paragraph/run carrying the title text.
fn build_chart_title_xml(title: &str) -> String {
    format!(
        concat!(
            "<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/>",
            "<a:p><a:r><a:t>{}</a:t></a:r></a:p>",
            "</c:rich></c:tx><c:layout/><c:overlay val=\"0\"/></c:title>"
        ),
        escape_xml_text(title)
    )
}

/// C7b formatting options for a generated chart (all optional, additive).
#[derive(Debug, Clone, Copy, Default)]
struct ChartFormat<'a> {
    /// Emit a `<c:legend>` when `Some(true)`.
    legend: Option<bool>,
    /// Raw-or-friendly legend position (mapped by [`legend_pos_val`]).
    legend_position: Option<&'a str>,
    /// `<c:catAx>/<c:title>` text (CatVal families only).
    category_axis_title: Option<&'a str>,
    /// `<c:valAx>/<c:title>` text (CatVal families only).
    value_axis_title: Option<&'a str>,
}

/// The full `<c:chartSpace>` part bytes for a generated chart. Element order
/// follows the CT_ChartSpace/CT_Chart/CT_PlotArea sequences (measured against
/// the python-pptx templates): date1904 (every family EXCEPT pie/scatter/
/// bubble), title (when supplied), autoTitleDeleted, plotArea (chart element +
/// its decorations + axes), optional legend, dispBlanksAs.
fn build_chart_part_xml(
    spec: &ChartSpec,
    title: Option<&str>,
    categories: &[String],
    series: &[PptxChartSeries],
    fmt: &ChartFormat,
) -> Vec<u8> {
    let mut s = String::new();
    s.push_str(XML_PROLOG);
    s.push_str(&format!(
        "<c:chartSpace xmlns:c=\"{}\" xmlns:a=\"{}\" xmlns:r=\"{}\">",
        NS_CHART_URI, NS_DRAWING_URI, REL_NS
    ));
    if spec.has_date1904() {
        s.push_str("<c:date1904 val=\"0\"/>");
    }
    s.push_str("<c:chart>");
    if let Some(t) = title {
        s.push_str(&build_chart_title_xml(t));
    }
    s.push_str("<c:autoTitleDeleted val=\"0\"/><c:plotArea>");

    let ser_xml: String = series
        .iter()
        .enumerate()
        .map(|(i, ser)| build_chart_ser_xml(i, ser, categories, spec))
        .collect();

    let vary = spec
        .vary_colors
        .map(|v| format!("<c:varyColors val=\"{}\"/>", v))
        .unwrap_or_default();
    let grouping = spec
        .grouping
        .map(|g| format!("<c:grouping val=\"{}\"/>", g))
        .unwrap_or_default();

    // (element name, decorations BEFORE the series, decorations AFTER them).
    // The order within each group is the measured CT_*Chart schema sequence.
    let (elem_name, pre, post): (&str, String, String) = match spec.family {
        PlotFamily::Bar => (
            "barChart",
            format!(
                "<c:barDir val=\"{}\"/>{}",
                spec.bar_dir.unwrap_or("col"),
                grouping
            ),
            spec.overlap
                .map(|o| format!("<c:overlap val=\"{}\"/>", o))
                .unwrap_or_default(),
        ),
        PlotFamily::Area | PlotFamily::Area3D => {
            let elem = if spec.family == PlotFamily::Area {
                "areaChart"
            } else {
                "area3DChart"
            };
            (elem, format!("{}{}", grouping, vary), String::new())
        }
        PlotFamily::Line => (
            "lineChart",
            format!("{}{}", grouping, vary),
            // python-pptx's line template emits plot-level marker+smooth
            // (C7a shape, measured) — required for the LINE/LINE_MARKERS
            // read-back to be stable.
            "<c:marker val=\"1\"/><c:smooth val=\"0\"/>".to_string(),
        ),
        PlotFamily::Pie => ("pieChart", vary, String::new()),
        PlotFamily::Doughnut => (
            "doughnutChart",
            vary,
            format!(
                "{}{}",
                spec.first_slice_ang
                    .map(|a| format!("<c:firstSliceAng val=\"{}\"/>", a))
                    .unwrap_or_default(),
                spec.hole_size
                    .map(|h| format!("<c:holeSize val=\"{}\"/>", h))
                    .unwrap_or_default(),
            ),
        ),
        PlotFamily::Radar => (
            "radarChart",
            format!(
                "<c:radarStyle val=\"{}\"/>{}",
                spec.radar_style.unwrap_or("marker"),
                vary
            ),
            String::new(),
        ),
        PlotFamily::Scatter => (
            "scatterChart",
            format!(
                "<c:scatterStyle val=\"{}\"/>{}",
                spec.scatter_style.unwrap_or("lineMarker"),
                vary
            ),
            String::new(),
        ),
        PlotFamily::Bubble => (
            "bubbleChart",
            vary,
            format!(
                "{}{}",
                spec.bubble_scale
                    .map(|b| format!("<c:bubbleScale val=\"{}\"/>", b))
                    .unwrap_or_default(),
                spec.show_neg_bubbles
                    .map(|b| format!("<c:showNegBubbles val=\"{}\"/>", b))
                    .unwrap_or_default(),
            ),
        ),
    };

    s.push_str(&format!("<c:{}>{}", elem_name, pre));
    s.push_str(&ser_xml);
    s.push_str(&post);
    if !matches!(spec.axes, AxesKind::None) {
        s.push_str(&format!(
            "<c:axId val=\"{}\"/><c:axId val=\"{}\"/>",
            CHART_CAT_AX_ID, CHART_VAL_AX_ID
        ));
    }
    s.push_str(&format!("</c:{}>", elem_name));

    match spec.axes {
        AxesKind::CatVal => s.push_str(&build_chart_cat_val_axes_xml(
            spec.cat_ax_pos,
            fmt.category_axis_title,
            fmt.value_axis_title,
        )),
        AxesKind::TwoVal => s.push_str(&build_chart_two_val_axes_xml()),
        AxesKind::None => {}
    }

    s.push_str("</c:plotArea>");
    // Legend sits between plotArea and dispBlanksAs (CT_Chart order).
    if fmt.legend == Some(true) {
        s.push_str(&build_chart_legend_xml(legend_pos_val(fmt.legend_position)));
    }
    s.push_str("<c:dispBlanksAs val=\"gap\"/></c:chart>");
    s.push_str("</c:chartSpace>");
    s.into_bytes()
}

/// The `<p:graphicFrame>` carrying a chart reference (python-pptx golden
/// shape, measured): nvGraphicFramePr(cNvPr + graphicFrameLocks + nvPr),
/// p:xfrm(off/ext), graphic/graphicData(uri=chart) → `<c:chart r:id>` with
/// the chart namespace declared INLINE on the element (slides never carry
/// xmlns:c on the root; python-pptx emits it here). The frame name follows
/// python-pptx's `"Chart %d" % (shape_id - 1)` convention.
fn build_chart_graphic_frame(
    id: i64,
    rid: &str,
    x_emu: i64,
    y_emu: i64,
    cx_emu: i64,
    cy_emu: i64,
) -> XmlNode {
    let name = format!("Chart {}", id - 1);
    let chart_el = XmlNode::Element {
        name: mk_tag("chart", &Some("c".into())),
        attributes: BTreeMap::from([(TagName::local("r:id"), rid.to_string())]),
        namespaces: vec![Namespace {
            prefix: "c".to_string(),
            uri: NS_CHART_URI.to_string(),
        }],
        children: vec![],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    };
    elem(
        mk_tag("graphicFrame", &Some("p".into())),
        vec![],
        vec![
            elem(
                mk_tag("nvGraphicFramePr", &Some("p".into())),
                vec![],
                vec![
                    elem(
                        p_tag("cNvPr"),
                        vec![("id", id.to_string()), ("name", escape_xml_attr(&name))],
                        vec![],
                    ),
                    elem(
                        mk_tag("cNvGraphicFramePr", &Some("p".into())),
                        vec![],
                        vec![elem(
                            a_tag("graphicFrameLocks"),
                            vec![("noGrp", "1".to_string())],
                            vec![],
                        )],
                    ),
                    elem(mk_tag("nvPr", &Some("p".into())), vec![], vec![]),
                ],
            ),
            elem(
                mk_tag("xfrm", &Some("p".into())),
                vec![],
                vec![
                    elem(
                        a_tag("off"),
                        vec![("x", x_emu.to_string()), ("y", y_emu.to_string())],
                        vec![],
                    ),
                    elem(
                        a_tag("ext"),
                        vec![("cx", cx_emu.to_string()), ("cy", cy_emu.to_string())],
                        vec![],
                    ),
                ],
            ),
            elem(
                a_tag("graphic"),
                vec![],
                vec![elem(
                    a_tag("graphicData"),
                    vec![("uri", CHART_DATA_URI.to_string())],
                    vec![chart_el],
                )],
            ),
        ],
    )
}

// ===========================================================================
// Writer implementation
// ===========================================================================

impl<'a> PptxPatchWriter<'a> {
    /// Create a new PPTX patch writer.
    pub fn new(package: &'a OpcPackage, ops: Vec<PatchOp>) -> Self {
        Self { package, ops }
    }

    /// Apply all patch operations, return patched OPC bytes.
    pub fn write(&self) -> Result<PptxPatchResult, Vec<Diagnostic>> {
        let mut diags = Vec::new();

        // 1. Parse all slide parts.
        let mut parts = match self.parse_slide_parts() {
            Ok(p) => p,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        // 1b. Presentation-ordered slide part URIs (sldIdLst → rels → part).
        // A2 (carried G12 / audit 06 N5): `slide_order_start` is the
        // batch-start mapping (id-… content addressing, span routing);
        // `slide_order` is the CURRENT mapping — recomputed after each
        // slide-structurally-relevant mutation below, so later ops in the
        // same batch address the post-mutation deck (sequential semantics)
        // instead of a stale part map.
        let slide_order_start = self.build_slide_order();
        let mut slide_order: Vec<String> = slide_order_start.clone();

        // 1c. Presentation IR (lazily — only when an op references an `id-…`
        // element id). Loaded before span routing so ReplaceText can resolve
        // reader-minted ids (G2/P1: the mirrored reader-id index).
        let ir_pres = self.load_ir_presentation();

        // 2. Route span-based ops (ReplaceText / Insert / Delete / Track*).
        // Span routes resolve against the batch-start order (their targets
        // are content ids, and they apply before any structural op).
        let mutations_by_part = match self.route_ops(&parts, &slide_order_start, ir_pres.as_ref()) {
            Ok(m) => m,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        // 3. Apply span mutations to each part.
        let mut modified_parts = Vec::new();
        let mut changed_element_ids = Vec::new();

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

        // 4. Structural ops — schema-correct DOM edits (R26.5-6c). The IR
        // Presentation (`ir_pres`, loaded in step 1c) is shared with the span
        // routing above.
        let mut ctx = PkgCtx::default();
        let mut notes_docs: BTreeMap<String, XmlDocument> = BTreeMap::new();
        // Batch-shared ppt/presentation.xml (W5 lifecycle ops): the first
        // lifecycle op parses it, later ops mutate the same DOM, and step 5
        // re-serializes it once (empty map ⇒ zero-patch byte identity).
        let mut pres_docs: BTreeMap<String, XmlDocument> = BTreeMap::new();
        // C2 (audit W22): batch-shared docProps/core.xml — the first
        // SetCoreProps op parses it, later ops mutate the same DOM, and
        // step 5 emits it once (None ⇒ zero-patch byte identity).
        let mut core_doc: Option<XmlDocument> = None;

        // A2: set once a slide-structurally-relevant mutation (duplicate/
        // delete/move/add) has SUCCEEDED in this batch — later ops then
        // address the post-mutation deck via the recomputed `slide_order`,
        // and any residual snapshot-resolution path warns (OOX-W-401).
        let mut mutation_applied = false;

        for op in &self.ops {
            // A2 residual honesty: with a mutation already applied in this
            // batch, a decimal slide_id that is out of range of the CURRENT
            // deck but resolves via the slideN part-name convention against
            // the batch-start part map is a snapshot-resolution path — name
            // the behavior instead of resolving silently.
            if mutation_applied {
                let (sid, _) = pptx_op_slide_shape_ids(op);
                if let Some(candidate) = slide_part_fallback_candidate(sid) {
                    let n: usize = sid.trim().parse().unwrap_or(usize::MAX);
                    let in_current_range = slide_order.get(n).is_some();
                    let candidate_exists = self.package.parts.iter().any(|p| p.uri == candidate);
                    if !in_current_range && candidate_exists {
                        diags.push(snapshot_fallback_warning(sid, &candidate));
                    }
                }
            }
            // A2 ghost doctrine, per op: an op that EDITS a slide part that
            // was ALREADY deleted by an earlier op in this batch (its target
            // resolution mapped to a ghost — id-… mapping, part name, or the
            // out-of-range part-name fallback) would apply nothing visible
            // (the removal pass discards the edit). Order-aware: an edit that
            // ran BEFORE the delete legitimately targets the same part
            // (delete-then-edit composes; the edit is subsumed).
            let removed_before: BTreeSet<String> = ctx.remove_parts.clone();
            let dirty_before: BTreeSet<String> = parts
                .iter()
                .filter(|(_, doc)| doc.is_dirty())
                .map(|(uri, _)| uri.clone())
                .chain(
                    notes_docs
                        .iter()
                        .filter(|(_, doc)| doc.is_dirty())
                        .map(|(uri, _)| uri.clone()),
                )
                .collect();
            let outcome = match op {
                PatchOp::SetSlideText {
                    slide_id,
                    shape_id,
                    text,
                } => self.op_set_slide_text(
                    &mut parts,
                    slide_id,
                    shape_id,
                    text,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::SetTableCellText {
                    slide_id,
                    table_row,
                    table_col,
                    text,
                    bold,
                    italic,
                } => self.op_set_table_cell_text(
                    &mut parts,
                    slide_id,
                    *table_row,
                    *table_col,
                    text,
                    *bold,
                    *italic,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::SetSlideNotes { slide_id, notes } => self.op_set_slide_notes(
                    slide_id,
                    notes,
                    &mut notes_docs,
                    &slide_order,
                    ir_pres.as_ref(),
                    &mut ctx,
                ),
                PatchOp::SetShapeProps {
                    slide_id,
                    shape_id,
                    x_pt,
                    y_pt,
                    width_pt,
                    height_pt,
                    rotation,
                    fill_color,
                    line_color,
                    line_width_pt,
                } => self.op_set_shape_props(
                    &mut parts,
                    slide_id,
                    shape_id,
                    *x_pt,
                    *y_pt,
                    *width_pt,
                    *height_pt,
                    *rotation,
                    fill_color.as_deref(),
                    line_color.as_deref(),
                    *line_width_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::InsertPicture {
                    slide_id,
                    data,
                    mime_type,
                    alt_text,
                    x_pt,
                    y_pt,
                    width_pt,
                    height_pt,
                } => self.op_insert_picture(
                    &mut parts,
                    slide_id,
                    data,
                    mime_type,
                    alt_text.as_deref(),
                    *x_pt,
                    *y_pt,
                    *width_pt,
                    *height_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                    &mut ctx,
                ),
                // W5: slide lifecycle ops (package-level surgery).
                PatchOp::PptxAddSlide {
                    layout_ref,
                    position,
                } => self
                    .op_pptx_add_slide(layout_ref, *position, &mut pres_docs, &mut ctx)
                    .map(Some),
                PatchOp::PptxDeleteSlide { slide_id } => self
                    .op_pptx_delete_slide(
                        slide_id,
                        &slide_order,
                        ir_pres.as_ref(),
                        &mut pres_docs,
                        &mut ctx,
                    )
                    .map(Some),
                PatchOp::PptxDuplicateSlide { slide_id } => self
                    .op_pptx_duplicate_slide(
                        slide_id,
                        &slide_order,
                        ir_pres.as_ref(),
                        &mut pres_docs,
                        &mut ctx,
                    )
                    .map(Some),
                PatchOp::PptxMoveSlide { slide_id, position } => self
                    .op_pptx_move_slide(
                        slide_id,
                        *position,
                        &slide_order,
                        ir_pres.as_ref(),
                        &mut pres_docs,
                        &ctx,
                    )
                    .map(Some),
                // W5 part 2: shape/table/text ops (slide-DOM surgery).
                PatchOp::PptxAddShape {
                    slide_id,
                    kind,
                    preset,
                    text,
                    runs,
                    name,
                    x_pt,
                    y_pt,
                    width_pt,
                    height_pt,
                    fill_color,
                    line_color,
                    line_width_pt,
                } => self.op_pptx_add_shape(
                    &mut parts,
                    slide_id,
                    kind,
                    preset.as_deref(),
                    text.as_deref(),
                    runs.as_deref(),
                    name.as_deref(),
                    *x_pt,
                    *y_pt,
                    *width_pt,
                    *height_pt,
                    fill_color.as_deref(),
                    line_color.as_deref(),
                    *line_width_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxDeleteShape { slide_id, shape_id } => self.op_pptx_delete_shape(
                    &mut parts,
                    slide_id,
                    shape_id,
                    &slide_order,
                    ir_pres.as_ref(),
                    &mut ctx,
                ),
                PatchOp::PptxAddTable {
                    slide_id,
                    rows,
                    cols,
                    data,
                    x_pt,
                    y_pt,
                    width_pt,
                    height_pt,
                } => self.op_pptx_add_table(
                    &mut parts,
                    slide_id,
                    *rows,
                    *cols,
                    data.as_deref(),
                    *x_pt,
                    *y_pt,
                    *width_pt,
                    *height_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxDeleteTable { slide_id, shape_id } => self.op_pptx_delete_table(
                    &mut parts,
                    slide_id,
                    shape_id.as_deref(),
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxAddTableRow {
                    slide_id,
                    shape_id,
                    position,
                    data,
                } => self.op_pptx_add_table_row(
                    &mut parts,
                    slide_id,
                    shape_id.as_deref(),
                    *position,
                    data.as_deref(),
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxAddTableCol {
                    slide_id,
                    shape_id,
                    position,
                    width_pt,
                } => self.op_pptx_add_table_col(
                    &mut parts,
                    slide_id,
                    shape_id.as_deref(),
                    *position,
                    *width_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxSetTableCellProps {
                    slide_id,
                    shape_id,
                    row,
                    col,
                    fill_color,
                    bold,
                    italic,
                    font_size_pt,
                    color,
                    valign,
                    margin_top_pt,
                    margin_bottom_pt,
                    margin_left_pt,
                    margin_right_pt,
                } => self.op_pptx_set_table_cell_props(
                    &mut parts,
                    slide_id,
                    shape_id.as_deref(),
                    *row,
                    *col,
                    fill_color.as_deref(),
                    *bold,
                    *italic,
                    *font_size_pt,
                    color.as_deref(),
                    valign.as_deref(),
                    *margin_top_pt,
                    *margin_bottom_pt,
                    *margin_left_pt,
                    *margin_right_pt,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxAddRunText {
                    slide_id,
                    shape_id,
                    runs,
                    replace,
                } => self.op_pptx_add_run_text(
                    &mut parts,
                    slide_id,
                    shape_id,
                    runs,
                    *replace,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxSetPictureCrop {
                    slide_id,
                    shape_id,
                    crop_left,
                    crop_right,
                    crop_top,
                    crop_bottom,
                } => self.op_pptx_set_picture_crop(
                    &mut parts,
                    slide_id,
                    shape_id,
                    *crop_left,
                    *crop_right,
                    *crop_top,
                    *crop_bottom,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                // Wave C5 (audit S5): table/paragraph property parity —
                // slide-DOM surgery in write().
                PatchOp::PptxSetTableProps {
                    slide_id,
                    shape_id,
                    table_style_id,
                    first_row,
                    band_row,
                    col_widths_pt,
                    row_heights_pt,
                } => self.op_pptx_set_table_props(
                    &mut parts,
                    slide_id,
                    shape_id.as_deref(),
                    table_style_id.as_deref(),
                    *first_row,
                    *band_row,
                    col_widths_pt.as_deref(),
                    row_heights_pt.as_deref(),
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                PatchOp::PptxSetParagraphProps {
                    slide_id,
                    shape_id,
                    paragraph_index,
                    level,
                    alignment,
                    space_before_pt,
                    space_after_pt,
                    line_spacing,
                    line_spacing_pt,
                    bullet_char,
                    bullet_none,
                    table_row,
                    table_col,
                } => self.op_pptx_set_paragraph_props(
                    &mut parts,
                    slide_id,
                    shape_id,
                    *paragraph_index,
                    *level,
                    alignment.as_deref(),
                    *space_before_pt,
                    *space_after_pt,
                    *line_spacing,
                    *line_spacing_pt,
                    bullet_char.as_deref(),
                    *bullet_none,
                    *table_row,
                    *table_col,
                    &slide_order,
                    ir_pres.as_ref(),
                ),
                // Wave C7a (audit 03-python-pptx V11): chart creation — new
                // chart part + graphicFrame + rel + CT override.
                PatchOp::PptxAddChart {
                    slide_id,
                    chart_type,
                    title,
                    categories,
                    series,
                    x_pt,
                    y_pt,
                    width_pt,
                    height_pt,
                    legend,
                    legend_position,
                    category_axis_title,
                    value_axis_title,
                } => self.op_pptx_add_chart(
                    &mut parts,
                    slide_id,
                    chart_type,
                    title.as_deref(),
                    categories,
                    series,
                    *x_pt,
                    *y_pt,
                    *width_pt,
                    *height_pt,
                    *legend,
                    legend_position.as_deref(),
                    category_axis_title.as_deref(),
                    value_axis_title.as_deref(),
                    &slide_order,
                    ir_pres.as_ref(),
                    &mut ctx,
                ),
                // C2 (audit W22): core-props merge edit (docProps/core.xml
                // DOM surgery into the batch-shared core doc).
                PatchOp::SetCoreProps { .. } => self.op_set_core_props(op, &mut core_doc),
                // C3 (audit W10/R22/G2): run hyperlink (a:hlinkClick +
                // external rel on the target shape's slide).
                PatchOp::AddHyperlink {
                    target,
                    elem,
                    tooltip,
                } => self.op_add_hyperlink(
                    &mut parts,
                    target,
                    elem,
                    tooltip.as_deref(),
                    &slide_order,
                    ir_pres.as_ref(),
                    &mut ctx,
                ),
                _ => Ok(None),
            };
            let op_ok = matches!(outcome, Ok(_));
            match outcome {
                Ok(Some(id)) => changed_element_ids.push(id),
                Ok(None) => {}
                Err(d) => diags.push(d),
            }
            // A2 ghost doctrine (per op, order-aware): this op edited a part
            // that was ALREADY deleted when the op ran — a ghost target the
            // removal pass would silently discard (INV-2: refuse, never a
            // silent no-op). An edit that ran BEFORE the delete is a
            // legitimate compose (the delete subsumes it).
            if op_ok {
                for (uri, doc) in parts.iter() {
                    if doc.is_dirty() && !dirty_before.contains(uri) && removed_before.contains(uri)
                    {
                        diags.push(ghost_target_refused(uri, "pptx batch"));
                    }
                }
                for (uri, doc) in notes_docs.iter() {
                    if doc.is_dirty() && !dirty_before.contains(uri) && removed_before.contains(uri)
                    {
                        diags.push(ghost_target_refused(uri, "pptx batch"));
                    }
                }
            }
            // A2 (carried G12 / audit 06 N5): re-derive the ordinal→part
            // mapping AFTER each slide-structurally-relevant mutation so the
            // NEXT op in this batch addresses the post-mutation deck
            // (sequential semantics). Mutations live in `pres_docs`
            // (sldIdLst) + `ctx` (rels/parts), which this reads back. Gated on
            // op_ok: a FAILED lifecycle op can leave partial queues
            // (add/duplicate queue the part before wiring it), and the batch
            // is refused anyway — the map must not adopt phantom parts.
            if op_ok
                && matches!(
                    op,
                    PatchOp::PptxAddSlide { .. }
                        | PatchOp::PptxDeleteSlide { .. }
                        | PatchOp::PptxDuplicateSlide { .. }
                        | PatchOp::PptxMoveSlide { .. }
                )
            {
                slide_order = self.effective_slide_order(&slide_order_start, &pres_docs, &ctx);
                mutation_applied = true;
            }
        }
        diags.extend(ctx.info.drain(..));

        if diags.iter().any(|d| d.severity == Severity::Error) {
            return Err(diags);
        }

        // 5. Build the PartMutation map. Only re-serialize parts that are
        // dirty OR carry span mutations; untouched parts pass through
        // byte-identical (zero-patch).
        //
        // G2 (P1) fix: the step-2/3 span-mutation path REPLACES each mutated
        // part's document with a fresh parse of the surgically spliced source
        // — a clean (non-dirty) document whose `source` IS the mutated bytes.
        // The old `is_dirty()`-only gate dropped those parts, so every
        // matched ReplaceText/Insert/Delete/Track* mutation on pptx was
        // silently written as the ORIGINAL bytes (a silent-accept sibling:
        // changed_parts reported the part, the output kept the old text).
        // `doc.to_bytes()` on the clean doc returns its (mutated) source, so
        // including `modified_parts` here lands the surgical bytes verbatim.
        let mut mutations: BTreeMap<String, PartMutation> = BTreeMap::new();
        for (uri, doc) in parts.iter_mut() {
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
        for (uri, doc) in notes_docs.iter_mut() {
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
        // W5: the batch-shared presentation doc (sldIdLst edits).
        for (uri, doc) in pres_docs.iter_mut() {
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
        // C2: the batch-shared core-properties doc (docProps/core.xml).
        // apply_to_dom marked it dirty; the SurgicalWriter preserves the
        // original content type (Replace with content_type: None).
        if let Some(mut doc) = core_doc {
            let data = doc.to_bytes();
            let uri = super::core_props::CORE_PART.to_string();
            mutations.insert(
                uri.clone(),
                PartMutation::Replace {
                    data,
                    content_type: None,
                },
            );
            if !modified_parts.contains(&uri) {
                modified_parts.push(uri);
            }
        }

        // 5b. Relationships: append entries + drop the explicit rel ids a
        // delete op queued (W5 rels-remove doctrine), preserving all others.
        let mut rel_sources: BTreeSet<String> = ctx.rels_add.keys().cloned().collect();
        rel_sources.extend(ctx.rels_remove.keys().cloned());
        for src in rel_sources {
            let rels_uri = rels_path_for(&src);
            let bytes = build_rels_content(
                self.package,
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

        // 5c. New parts (media, notesSlide).
        for (uri, (ct, data)) in ctx.new_parts {
            mutations.insert(
                uri.clone(),
                PartMutation::Add {
                    uri: uri.clone(),
                    content_type: ct,
                    data,
                    rels: None,
                },
            );
            if !modified_parts.contains(&uri) {
                modified_parts.push(uri);
            }
        }

        // 5d. Removed parts (W5 delete cascade): drop the part itself plus
        // its `_rels` sibling — when the sibling exists in the package
        // (owned) OR step 5b just created one from batch-queued rels (it
        // would otherwise dangle at the removed part). New parts (5c) and
        // removals never overlap — removals target parts the cascade resolved
        // (package parts or batch-queued parts unqueued by the cascade).
        for uri in &ctx.remove_parts {
            let rels_uri = rels_path_for(uri);
            let owned_rels = self.package.parts.iter().any(|p| p.uri == rels_uri);
            mutations.insert(uri.clone(), PartMutation::Remove);
            if owned_rels || mutations.contains_key(&rels_uri) {
                mutations.insert(rels_uri, PartMutation::Remove);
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
                    "OOX-W-042",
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

        Ok(PptxPatchResult {
            output: write_result.bytes,
            modified_parts,
            changed_element_ids,
            diagnostics: diags,
        })
    }

    /// Parse all slide parts from the OPC package.
    fn parse_slide_parts(&self) -> Result<BTreeMap<String, XmlDocument>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut parts = BTreeMap::new();

        for part in &self.package.parts {
            if part.uri.starts_with("ppt/slides/") && part.uri.ends_with(".xml") {
                match super::xml::parse_xml(&part.data) {
                    Ok(doc) => {
                        parts.insert(part.uri.clone(), doc);
                    }
                    Err(e) => {
                        diags.push(Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("Failed to parse slide {}: {}", part.uri, e[0].message),
                        ));
                    }
                }
            }
        }

        if parts.is_empty() {
            diags.push(Diagnostic::new(
                "OOX-W-022",
                Severity::Warning,
                "No slide parts found to patch".to_string(),
            ));
        }

        Ok(parts)
    }

    // -----------------------------------------------------------------------
    // Slide / shape target resolution (R26.5-6c)
    // -----------------------------------------------------------------------

    /// Presentation-ordered slide part URIs: `sldIdLst` order resolved through
    /// `ppt/_rels/presentation.xml.rels`. Falls back to numeric part-name
    /// order when presentation wiring is absent. Mirrors the reader's
    /// `parse_all_slides` predicate so IR ordinals line up.
    fn build_slide_order(&self) -> Vec<String> {
        let mut order: Vec<String> = Vec::new();
        if let Some(pres_part) = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == "ppt/presentation.xml")
        {
            if let Ok(doc) = parse_xml(&pres_part.data) {
                if let XmlNode::Element { children, .. } = &doc.root {
                    for child in children {
                        if node_local(child) != "sldIdLst" {
                            continue;
                        }
                        if let XmlNode::Element {
                            children: sld_children,
                            ..
                        } = child
                        {
                            for sld in sld_children {
                                let Some(rid) = node_attr_qname(sld, "r:id") else {
                                    continue;
                                };
                                let resolved = self
                                    .package
                                    .relationships
                                    .get("ppt/presentation.xml")
                                    .into_iter()
                                    .flatten()
                                    .find(|r| &r.id == rid)
                                    .filter(|r| r.relationship_type == REL_SLIDE)
                                    .map(|r| resolve_part_uri("ppt/presentation.xml", &r.target));
                                if let Some(uri) = resolved {
                                    if self.package.parts.iter().any(|p| p.uri == uri)
                                        && !order.contains(&uri)
                                    {
                                        order.push(uri);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if order.is_empty() {
            let mut names: Vec<(usize, String)> = self
                .package
                .parts
                .iter()
                .filter(|p| p.uri.starts_with("ppt/slides/") && p.uri.ends_with(".xml"))
                .filter_map(|p| {
                    let stem = p
                        .uri
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(".xml");
                    let digits: String = stem.chars().filter(|c| c.is_ascii_digit()).collect();
                    digits.parse::<usize>().ok().map(|n| (n, p.uri.clone()))
                })
                .collect();
            names.sort();
            order = names.into_iter().map(|(_, uri)| uri).collect();
        }
        order
    }

    /// A2 (carried G12 / audit 06 N5): the CURRENT slide order given the
    /// batch mutations queued so far — the ordinal→part mapping later ops in
    /// the same batch resolve against (sequential semantics: a
    /// duplicate/delete/move/add re-derives the deck the next op addresses).
    ///
    /// When a lifecycle op has already touched the batch-shared presentation
    /// DOM, the order is re-read from its `sldIdLst`, resolving `r:id`s
    /// through the EFFECTIVE presentation rels (package rels minus queued
    /// removes plus queued adds) and skipping parts the batch deleted;
    /// batch-created parts (add/duplicate) qualify via `ctx.new_parts`.
    /// Otherwise (no lifecycle op ran, or the deck is orphan-wired) it is the
    /// batch-start snapshot minus parts already deleted.
    fn effective_slide_order(
        &self,
        start: &[String],
        pres_docs: &BTreeMap<String, XmlDocument>,
        ctx: &PkgCtx,
    ) -> Vec<String> {
        let removed_rels: &[String] = ctx
            .rels_remove
            .get(PRESENTATION_URI)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let added_rels: &[RelsEntry] = ctx
            .rels_add
            .get(PRESENTATION_URI)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        // Effective r:id → slide part URI: a queued remove cancels a package
        // rel; a queued add resolves first (a batch-created slide's rel).
        let resolves_to = |rid: &str| -> Option<String> {
            if removed_rels.iter().any(|r| r == rid) {
                return None;
            }
            if let Some(e) = added_rels.iter().find(|e| e.id == rid) {
                if e.rel_type == REL_SLIDE
                    && !e
                        .mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                {
                    return Some(resolve_part_uri(PRESENTATION_URI, &e.target));
                }
                return None;
            }
            self.package
                .relationships
                .get(PRESENTATION_URI)
                .into_iter()
                .flatten()
                .find(|r| r.id == rid)
                .filter(|r| r.relationship_type == REL_SLIDE && !r.is_external())
                .map(|r| resolve_part_uri(PRESENTATION_URI, &r.target))
        };
        // Effective part existence: an original part not queued for removal,
        // or a part this batch created.
        let part_exists = |uri: &str| -> bool {
            (self.package.parts.iter().any(|p| p.uri == uri) && !ctx.remove_parts.contains(uri))
                || ctx.new_parts.contains_key(uri)
        };
        if let Some(doc) = pres_docs.get(PRESENTATION_URI) {
            let mut order: Vec<String> = Vec::new();
            if let XmlNode::Element { children, .. } = &doc.root {
                for child in children {
                    if node_local(child) != "sldIdLst" {
                        continue;
                    }
                    if let XmlNode::Element {
                        children: sld_children,
                        ..
                    } = child
                    {
                        for sld in sld_children {
                            let Some(rid) = node_attr_qname(sld, "r:id") else {
                                continue;
                            };
                            if let Some(uri) = resolves_to(rid) {
                                if part_exists(&uri) && !order.contains(&uri) {
                                    order.push(uri);
                                }
                            }
                        }
                    }
                }
            }
            if !order.is_empty() {
                return order;
            }
        }
        start
            .iter()
            .filter(|uri| !ctx.remove_parts.contains(*uri))
            .cloned()
            .collect()
    }

    /// Load the Presentation IR (the same bytes `inspect` consumes) — only
    /// when some op references an `id-…` element id, to reverse-map IR ids to
    /// slide ordinals / shape ordinals.
    fn load_ir_presentation(&self) -> Option<Presentation> {
        let needs_ir = self.ops.iter().any(|op| {
            let (slide_id, shape_id) = pptx_op_slide_shape_ids(op);
            slide_id.starts_with("id-") || shape_id.is_some_and(|s| s.starts_with("id-"))
        });
        if !needs_ir {
            return None;
        }
        let rr = super::pptx::read_pptx(self.package).ok()?;
        serde_json::from_slice::<Presentation>(&rr.ir).ok()
    }

    /// Ordinal of the slide whose re-derived IR element id matches `sid`.
    /// Mirrors `ir_convert::build_slide_node`:
    /// `ElementId::derive("slide", ["slide:{idx}"], slide)`.
    fn ir_slide_index(pres: &Presentation, sid: &str) -> Option<usize> {
        pres.slides.iter().enumerate().find_map(|(i, slide)| {
            let tag = format!("slide:{}", i);
            let derived = ElementId::derive("slide", &[&tag], slide);
            if derived.to_string() == sid || slide.id.to_string() == sid {
                Some(i)
            } else {
                None
            }
        })
    }

    /// Resolve an op's `slide_id` to a slide part URI.
    ///
    /// Accepted forms:
    ///  * decimal → 0-based ordinal into the CURRENT `sldIdLst`-ordered slide
    ///    list (`order` — recomputed after each same-batch slide mutation,
    ///    A2 sequential semantics); out of range falls back to the
    ///    `slideN.xml` part name against the batch-start part map (so "1"
    ///    hits `slide1.xml` in a single-slide deck; the residual
    ///    snapshot-resolution path — `write()` warns OOX-W-401 when a
    ///    mutation preceded the op);
    ///  * `slideN` → `ppt/slides/slideN.xml` when that part exists;
    ///  * `ppt/slides/slideN.xml` (full part URI);
    ///  * `id-…` → the deck's IR `slide:N` element id, or any shape IR id
    ///    belonging to the slide. Ids are content addresses minted from the
    ///    BATCH-START deck, so they map through the batch-start order (never
    ///    the recomputed one) — a target a same-batch op deleted is caught by
    ///    the ghost-target refusal (OOX-E-104) downstream.
    /// Unresolvable → Error diagnostic (never a silent no-op).
    fn resolve_slide(
        &self,
        slide_id: &str,
        order: &[String],
        ir: Option<&Presentation>,
        op: &str,
    ) -> Result<String, Diagnostic> {
        let sid = slide_id.trim();
        if sid.is_empty() {
            return Err(unresolvable_slide(slide_id, op));
        }
        if sid.starts_with("id-") {
            if let Some(pres) = ir {
                // The IR is the batch-start deck's IR, so id-… mapping uses
                // the batch-start order (A2: build_slide_order always reads
                // the original package — mutations live in ctx/pres_docs).
                let order_start = self.build_slide_order();
                if let Some(i) = Self::ir_slide_index(pres, sid) {
                    if let Some(uri) = order_start.get(i) {
                        return Ok(uri.clone());
                    }
                }
                // Shape IR id given as slide_id: resolve to its owning slide.
                for (i, slide) in pres.slides.iter().enumerate() {
                    if slide
                        .elements
                        .iter()
                        .any(|el| el.id.to_string() == sid || shape_derived_id(el, sid))
                    {
                        if let Some(uri) = order_start.get(i) {
                            return Ok(uri.clone());
                        }
                    }
                }
            }
            return Err(unresolvable_slide(slide_id, op));
        }
        if sid.chars().all(|c| c.is_ascii_digit()) {
            let n: usize = sid.parse().unwrap_or(usize::MAX);
            if let Some(uri) = order.get(n) {
                // A2: the recomputed order can name a slide this batch CREATED
                // (add/duplicate). The package-level lifecycle ops handle
                // those (delete dequeues, move rewires); part-level ops
                // cannot — the part bytes live in the batch queue until
                // commit (chain batches), so refuse instead of the pre-A2
                // silent wrong-slide resolution.
                if !self.package.parts.iter().any(|p| p.uri == *uri)
                    && op != "PptxDeleteSlide"
                    && op != "PptxMoveSlide"
                {
                    return Err(batch_created_slide_target(uri, op));
                }
                return Ok(uri.clone());
            }
            // Out-of-range ordinal: fall back to the positional part name
            // (against the batch-start part map).
            if let Some(candidate) = slide_part_fallback_candidate(sid) {
                if self.package.parts.iter().any(|p| p.uri == candidate) {
                    return Ok(candidate);
                }
            }
            return Err(unresolvable_slide(slide_id, op));
        }
        let as_part = if sid.starts_with("ppt/slides/") {
            sid.to_string()
        } else if sid.starts_with("slides/") {
            // "slides/slideN.xml" is relative to ppt/ — prefix the whole
            // relative path, not the stripped remainder.
            format!("ppt/{}", sid)
        } else if sid.starts_with("slide") && sid.ends_with(".xml") {
            format!("ppt/slides/{}", sid)
        } else if sid.starts_with("slide") {
            format!("ppt/slides/{}.xml", sid)
        } else {
            return Err(unresolvable_slide(slide_id, op));
        };
        if self.package.parts.iter().any(|p| p.uri == as_part) {
            Ok(as_part)
        } else {
            Err(unresolvable_slide(slide_id, op))
        }
    }

    /// Resolve the op's `shape_id` within a slide document to a mutable shape
    /// node. Accepted forms: decimal → `p:cNvPr/@id`; `id-…` → IR element id
    /// (re-derived per `ir_convert`), mapped to the shape's ordinal in the
    /// slide's IR element list; anything else → `p:cNvPr/@name` (numeric ids
    /// also fall back to names). Unresolvable → Error.
    fn resolve_shape_mut<'d>(
        &self,
        doc: &'d mut XmlDocument,
        shape_id: &str,
        ir_slide: Option<&Slide>,
        op: &str,
    ) -> Result<&'d mut XmlNode, Diagnostic> {
        let sid = shape_id.trim();
        if sid.is_empty() {
            return Err(unresolvable_shape(shape_id, op));
        }
        if sid.starts_with("id-") {
            if let Some(slide) = ir_slide {
                if let Some(ord) = slide
                    .elements
                    .iter()
                    .position(|el| shape_derived_id(el, sid) || el.id.to_string() == sid)
                {
                    let mut count = 0usize;
                    if let Some(node) = nth_shape_mut(&mut doc.root, &mut count, ord) {
                        return Ok(node);
                    }
                }
            }
            return Err(unresolvable_shape(shape_id, op));
        }
        let by_id = sid.chars().all(|c| c.is_ascii_digit());
        // A shape name may coincidentally be numeric — ids also fall back to
        // names.
        let attrs: &[&str] = if by_id { &["id", "name"] } else { &["name"] };
        if let Some(f) = find_shape_by_attrs_mut(&mut doc.root, attrs, sid) {
            return Ok(f);
        }
        Err(unresolvable_shape(shape_id, op))
    }

    /// The IR `Slide` for a resolved slide part URI (shape IR-id mapping).
    fn ir_slide_for<'p>(
        &self,
        ir: Option<&'p Presentation>,
        slide_uri: &str,
        order: &[String],
    ) -> Option<&'p Slide> {
        let ir = ir?;
        let idx = order.iter().position(|u| u == slide_uri)?;
        ir.slides.get(idx)
    }

    // -----------------------------------------------------------------------
    // Structural op handlers (DOM edits)
    // -----------------------------------------------------------------------

    /// SetSlideText: replace the target shape's txBody text with `text`
    /// (one paragraph per `\n` line), preserving bodyPr/lstStyle and reusing
    /// the first original paragraph's pPr and run rPr.
    fn op_set_slide_text(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        text: &str,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "SetSlideText")?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let shape = self.resolve_shape_mut(doc, shape_id, ir_slide.as_ref(), "SetSlideText")?;
        let tx = ensure_txbody(shape).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-041",
                Severity::Error,
                format!(
                    "SetSlideText: shape on {} has no element node to carry a txBody",
                    slide_uri
                ),
            )
        })?;
        set_txbody_text(tx, text);
        doc.mark_dirty();
        Ok(Some(format!("set_slide_text:{}:{}", slide_uri, shape_id)))
    }

    /// SetTableCellText: write `text` into the (row, col) cell of the first
    /// table on the slide (raw `a:tr`/`a:tc` indices — the same indexing
    /// python-pptx's `table.cell(r, c)` uses), applying bold/italic as the
    /// `b`/`i` attributes of the cell's first run's rPr.
    #[allow(clippy::too_many_arguments)]
    fn op_set_table_cell_text(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        table_row: usize,
        table_col: usize,
        text: &str,
        bold: Option<bool>,
        italic: Option<bool>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "SetTableCellText")?;
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let tbl = find_first_tbl_mut(&mut doc.root).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-042",
                Severity::Error,
                format!("SetTableCellText: no table (a:tbl) found on {}", slide_uri),
            )
        })?;
        let (rows, cols) = table_dims(tbl);
        let cell = find_cell_mut(tbl, table_row, table_col).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-042",
                Severity::Error,
                format!(
                    "SetTableCellText: cell ({}, {}) out of range on {} (rows={}, cols={})",
                    table_row, table_col, slide_uri, rows, cols
                ),
            )
        })?;
        let tx = ensure_txbody(cell).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-042",
                Severity::Error,
                "SetTableCellText: table cell is not an element node".to_string(),
            )
        })?;
        set_txbody_text(tx, text);
        if bold.is_some() || italic.is_some() {
            apply_run_bold_italic(cell, bold.unwrap_or(false), italic.unwrap_or(false));
        }
        doc.mark_dirty();
        Ok(Some(format!(
            "set_table_cell_text:{}:{},{}",
            slide_uri, table_row, table_col
        )))
    }

    /// SetSlideNotes: write speaker notes for the target slide.
    ///
    /// Wiring (ECMA-376): the SLIDE part's rels carry the notesSlide rel
    /// (`.../relationships/notesSlide`, target `../notesSlides/notesSlideN.xml`)
    /// — never a presentation.xml rel. A new notesSlide part gets its own rels
    /// (back to the slide, plus notesMaster when the package has one) and an
    /// Override in [Content_Types].xml.
    fn op_set_slide_notes(
        &self,
        slide_id: &str,
        notes: &str,
        notes_docs: &mut BTreeMap<String, XmlDocument>,
        order: &[String],
        ir: Option<&Presentation>,
        ctx: &mut PkgCtx,
    ) -> Result<Option<String>, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "SetSlideNotes")?;

        // Existing notesSlide relationship on the slide part?
        let existing_target = self
            .package
            .relationships
            .get(&slide_uri)
            .into_iter()
            .flatten()
            .find(|r| r.relationship_type == REL_NOTES)
            .map(|r| resolve_part_uri(&slide_uri, &r.target));

        let notes_uri = match existing_target {
            Some(uri) => uri,
            None => {
                let uri = self.next_notes_uri(ctx);
                // Slide → notesSlide rel (from the SLIDE part, never
                // presentation.xml).
                let rid = next_rid(self.package, &slide_uri, ctx);
                let target = rel_target_between(&slide_uri, &uri);
                ctx.rels_add
                    .entry(slide_uri.clone())
                    .or_default()
                    .push(RelsEntry {
                        id: rid,
                        rel_type: REL_NOTES.to_string(),
                        target,
                        mode: None,
                    });
                uri
            }
        };

        // Edit an existing notesSlide part when it is present.
        let had_part = self.package.parts.iter().any(|p| p.uri == notes_uri);
        if had_part {
            let doc = match notes_docs.get_mut(&notes_uri) {
                Some(d) => d,
                None => {
                    let raw = self
                        .package
                        .parts
                        .iter()
                        .find(|p| p.uri == notes_uri)
                        .map(|p| p.data.clone())
                        .unwrap_or_default();
                    let parsed = parse_xml(&raw).map_err(|e| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("Failed to parse {}: {}", notes_uri, e[0].message),
                        )
                    })?;
                    notes_docs.entry(notes_uri.clone()).or_insert(parsed)
                }
            };
            match find_notes_body_sp_mut(&mut doc.root) {
                Some(sp) => {
                    if let Some(tx) = ensure_txbody(sp) {
                        set_txbody_text(tx, notes);
                    }
                }
                None => {
                    // No body placeholder — append one to the notes spTree.
                    let sp = build_notes_body_sp(notes);
                    if let Some(tree) = find_sp_tree_mut(&mut doc.root) {
                        if let Some(ch) = children_mut(tree) {
                            ch.push(sp);
                        }
                    }
                }
            }
            doc.mark_dirty();
        } else {
            // Synthesize the notesSlide part (named notesSlideN.xml).
            ctx.new_parts.insert(
                notes_uri.clone(),
                (NOTES_SLIDE_CT.to_string(), build_notes_slide_bytes(notes)),
            );
            ctx.ct_add
                .push((format!("/{}", notes_uri), NOTES_SLIDE_CT.to_string()));
            // notesSlide → back-relations (slide always; notesMaster when the
            // package has one).
            let mut back: Vec<RelsEntry> = Vec::new();
            back.push(RelsEntry {
                id: "rId1".to_string(),
                rel_type: REL_SLIDE.to_string(),
                target: rel_target_between(&notes_uri, &slide_uri),
                mode: None,
            });
            if let Some(master) = self
                .package
                .parts
                .iter()
                .find(|p| p.uri.starts_with("ppt/notesMasters/") && p.uri.ends_with(".xml"))
            {
                back.push(RelsEntry {
                    id: "rId2".to_string(),
                    rel_type: REL_TYPE_NOTES_MASTER.to_string(),
                    target: rel_target_between(&notes_uri, &master.uri),
                    mode: None,
                });
            }
            ctx.rels_add.insert(notes_uri.clone(), back);
        }

        Ok(Some(format!("set_slide_notes:{}:{}", slide_uri, notes_uri)))
    }

    /// Next free notesSlide part URI: `max(existing notesSlideN) + 1`.
    fn next_notes_uri(&self, ctx: &PkgCtx) -> String {
        let mut max_n = 0usize;
        let existing: Vec<String> = self
            .package
            .parts
            .iter()
            .map(|p| p.uri.clone())
            .chain(ctx.new_parts.keys().cloned())
            .collect();
        for uri in existing {
            if let Some(rest) = uri.strip_prefix("ppt/notesSlides/notesSlide") {
                if let Some(num) = rest.strip_suffix(".xml") {
                    if let Ok(n) = num.parse::<usize>() {
                        max_n = max_n.max(n);
                    }
                }
            }
        }
        format!("ppt/notesSlides/notesSlide{}.xml", max_n + 1)
    }

    /// SetShapeProps: DOM-edit the target shape's `spPr` — `a:xfrm/a:off`
    /// (pt→EMU ×12700), `a:xfrm/a:ext`, `a:xfrm/@rot` (deg × 60000), fill via
    /// `a:solidFill/a:srgbClr`, line via `a:ln/@w` + inner solidFill.
    #[allow(clippy::too_many_arguments)]
    fn op_set_shape_props(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        rotation: Option<f64>,
        fill_color: Option<&str>,
        line_color: Option<&str>,
        line_width_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "SetShapeProps")?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let shape = self.resolve_shape_mut(doc, shape_id, ir_slide.as_ref(), "SetShapeProps")?;

        let sp_pr = ensure_sp_pr(shape).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-041",
                Severity::Error,
                format!(
                    "SetShapeProps: target shape on {} is not an element node",
                    slide_uri
                ),
            )
        })?;

        let sp_pr_ch = children_mut(sp_pr).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-041",
                Severity::Error,
                format!(
                    "SetShapeProps: spPr on {} is not an element node",
                    slide_uri
                ),
            )
        })?;
        let a_prefix = Some("a".to_string());

        if x_pt.is_some() || y_pt.is_some() || width_pt.is_some() || height_pt.is_some() {
            let xfrm = ensure_child_in_vec(sp_pr_ch, "xfrm", SP_PR_ORDER, &a_prefix);
            let xch = children_mut(xfrm).expect("xfrm built as element");
            if x_pt.is_some() || y_pt.is_some() {
                let off =
                    ensure_child_in_vec(xch, "off", &["off", "ext", "chOff", "chExt"], &a_prefix);
                if let XmlNode::Element {
                    attributes: oattrs, ..
                } = off
                {
                    if let Some(x) = x_pt {
                        set_attr(oattrs, "x", ((x * EMU_PER_PT).round() as i64).to_string());
                    }
                    if let Some(y) = y_pt {
                        set_attr(oattrs, "y", ((y * EMU_PER_PT).round() as i64).to_string());
                    }
                }
            }
            if width_pt.is_some() || height_pt.is_some() {
                let ext =
                    ensure_child_in_vec(xch, "ext", &["off", "ext", "chOff", "chExt"], &a_prefix);
                if let XmlNode::Element {
                    attributes: eattrs, ..
                } = ext
                {
                    if let Some(w) = width_pt {
                        set_attr(eattrs, "cx", ((w * EMU_PER_PT).round() as i64).to_string());
                    }
                    if let Some(h) = height_pt {
                        set_attr(eattrs, "cy", ((h * EMU_PER_PT).round() as i64).to_string());
                    }
                }
            }
        }

        if let Some(rot) = rotation {
            let xfrm = ensure_child_in_vec(sp_pr_ch, "xfrm", SP_PR_ORDER, &a_prefix);
            if let XmlNode::Element {
                attributes: xattrs, ..
            } = xfrm
            {
                set_attr(
                    xattrs,
                    "rot",
                    ((rot * CDEG_PER_DEG).round() as i64).to_string(),
                );
            }
        }

        if let Some(color) = fill_color {
            sp_pr_ch.retain(|c| !is_fill_local(&node_local(c)));
            let node = solid_fill_elem(color);
            let pos = fill_insert_index(sp_pr_ch);
            sp_pr_ch.insert(pos, node);
        }

        if line_color.is_some() || line_width_pt.is_some() {
            match sp_pr_ch.iter().position(|c| node_local(c) == "ln") {
                Some(i) => {
                    if let XmlNode::Element {
                        attributes,
                        children,
                        ..
                    } = &mut sp_pr_ch[i]
                    {
                        if let Some(lw) = line_width_pt {
                            set_attr(
                                attributes,
                                "w",
                                ((lw * EMU_PER_PT).round() as i64).to_string(),
                            );
                        }
                        if let Some(color) = line_color {
                            children.retain(|c| !is_fill_local(&node_local(c)));
                            children.insert(0, solid_fill_elem(color));
                        }
                    }
                }
                None => {
                    let mut attrs: Vec<(&str, String)> = Vec::new();
                    if let Some(lw) = line_width_pt {
                        attrs.push(("w", ((lw * EMU_PER_PT).round() as i64).to_string()));
                    }
                    let mut ln_children: Vec<XmlNode> = Vec::new();
                    if let Some(color) = line_color {
                        ln_children.push(solid_fill_elem(color));
                    }
                    let ln = elem(a_tag("ln"), attrs, ln_children);
                    let pos = after_locals_index(
                        sp_pr_ch,
                        &[
                            "xfrm",
                            "prstGeom",
                            "custGeom",
                            "noFill",
                            "solidFill",
                            "gradFill",
                            "blipFill",
                            "pattFill",
                            "grpFill",
                        ],
                    );
                    sp_pr_ch.insert(pos, ln);
                }
            }
        }

        doc.mark_dirty();
        Ok(Some(format!("set_shape_props:{}:{}", slide_uri, shape_id)))
    }

    /// InsertPicture: add a media part (+ slide rel + content-type Override
    /// when no Default covers the extension) and append a schema-correct
    /// `p:pic` to the slide's spTree.
    #[allow(clippy::too_many_arguments)]
    fn op_insert_picture(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        data: &[u8],
        mime_type: &str,
        alt_text: Option<&str>,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
        ctx: &mut PkgCtx,
    ) -> Result<Option<String>, Diagnostic> {
        if data.is_empty() {
            return Err(Diagnostic::new(
                "OOX-E-043",
                Severity::Error,
                "InsertPicture: empty picture data".to_string(),
            ));
        }
        let slide_uri = self.resolve_slide(slide_id, order, ir, "InsertPicture")?;
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        let (ext, ct) = match mime_type {
            "image/png" => ("png", "image/png"),
            "image/jpeg" | "image/jpg" => ("jpg", "image/jpeg"),
            "image/gif" => ("gif", "image/gif"),
            "image/bmp" => ("bmp", "image/bmp"),
            "image/tiff" => ("tiff", "image/tiff"),
            _ => {
                return Err(Diagnostic::new(
                    "OOX-E-043",
                    Severity::Error,
                    format!("InsertPicture: unsupported mime_type '{}'", mime_type),
                ))
            }
        };

        // Next free media part name.
        let mut max_n = 0usize;
        let uris: Vec<String> = self
            .package
            .parts
            .iter()
            .map(|p| p.uri.clone())
            .chain(ctx.new_parts.keys().cloned())
            .collect();
        for uri in &uris {
            if let Some(rest) = uri.strip_prefix("ppt/media/image") {
                if let Some(dot) = rest.find('.') {
                    if let Ok(n) = rest[..dot].parse::<usize>() {
                        max_n = max_n.max(n);
                    }
                }
            }
        }
        let media_uri = format!("ppt/media/image{}.{}", max_n + 1, ext);

        // Content-type coverage: Override only when no Default covers the ext.
        let has_default = self
            .package
            .content_types
            .iter()
            .any(|(k, _)| k.starts_with('/') && k.trim_start_matches('/') == ext);
        if !has_default {
            ctx.ct_add.push((format!("/{}", media_uri), ct.to_string()));
        }

        // Slide → image rel.
        let rid = next_rid(self.package, &slide_uri, ctx);
        let target = rel_target_between(&slide_uri, &media_uri);
        ctx.rels_add
            .entry(slide_uri.clone())
            .or_default()
            .push(RelsEntry {
                id: rid.clone(),
                rel_type: REL_TYPE_IMAGE.to_string(),
                target,
                mode: None,
            });

        ctx.new_parts
            .insert(media_uri.clone(), (ct.to_string(), data.to_vec()));

        // Picture shape id: max existing cNvPr/@id on this slide + 1.
        let pic_id = max_cnvpr_id(&doc.root) + 1;
        let x_emu = x_pt.map(|x| (x * EMU_PER_PT).round() as i64).unwrap_or(0);
        let y_emu = y_pt.map(|y| (y * EMU_PER_PT).round() as i64).unwrap_or(0);
        let w_emu = width_pt
            .map(|w| (w * EMU_PER_PT).round() as i64)
            .unwrap_or(2160000);
        let h_emu = height_pt
            .map(|h| (h * EMU_PER_PT).round() as i64)
            .unwrap_or(1440000);
        let pic = build_pic_element(pic_id, &rid, alt_text, x_emu, y_emu, w_emu, h_emu);

        let tree = find_sp_tree_mut(&mut doc.root).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-044",
                Severity::Error,
                format!("InsertPicture: no spTree found on {}", slide_uri),
            )
        })?;
        if let Some(ch) = children_mut(tree) {
            ch.push(pic);
        }
        doc.mark_dirty();

        Ok(Some(format!("insert_picture:{}:{}", slide_uri, media_uri)))
    }

    // -----------------------------------------------------------------------
    // C3 (audit W10/R22/G2): AddHyperlink — the python-pptx `run.hyperlink`
    // parity route.  Writes `<a:hlinkClick r:id="rIdN" [tooltip="…"/>` into
    // the target run's `<a:rPr>` (created when absent; hlinkClick lands at
    // its CT_TextCharacterProperties sequence position) and appends an
    // EXTERNAL hyperlink relationship to the slide's `.rels` through the
    // batch rel-add machinery (same pattern as InsertPicture).
    //
    // Target resolution — `elem` addresses a SHAPE (the pptx IR carries no
    // run-level ids; inspect emits shape/slide ids only).  Accepted forms,
    // mirroring `resolve_shape_mut`, searched across every slide in
    // presentation order (first match wins):
    //   * decimal            → `p:cNvPr/@id` (numeric ids also fall back to
    //                          `p:cNvPr/@name`, as resolve_shape_mut does);
    //   * `id-…`             → the shape's IR element id (re-derived per
    //                          `ir_convert::build_slide_node`);
    //   * anything else      → `p:cNvPr/@name`.
    // The hyperlink attaches to the FIRST `a:r` run in document order inside
    // the resolved shape (a table shape's first cell paragraph run included).
    // An unresolvable `elem`, or a shape carrying no run, refuses OOX-E-081;
    // an empty/whitespace-only or XML-illegal target refuses OOX-E-091 —
    // never a silent no-op, never an unloadable rel.
    // -----------------------------------------------------------------------

    /// Validate an `AddHyperlink` target: non-empty after trim, and free of
    /// XML 1.0-illegal control characters (escaping cannot repair those).
    fn validate_hyperlink_target(target: &str) -> Result<String, Diagnostic> {
        let trimmed = target.trim();
        let illegal = trimmed
            .chars()
            .any(|c| c < '\x20' && c != '\t' && c != '\n' && c != '\r');
        if trimmed.is_empty() || illegal {
            return Err(Diagnostic::new(
                "OOX-E-091",
                Severity::Error,
                format!(
                    "add_hyperlink: invalid hyperlink target {:?} — refusing (empty/whitespace-only, or contains an XML 1.0-illegal control character)",
                    target
                ),
            ));
        }
        Ok(trimmed.to_string())
    }

    /// Resolve the `AddHyperlink` `elem` to `(slide part URI, shape node)`,
    /// searching every slide in presentation order.  See the C3 block comment
    /// above `op_add_hyperlink` for the accepted target forms.
    ///
    /// Two phases so the borrow checker sees exactly one mutable borrow of the
    /// part map: Phase 1 scans slides immutably (`find_shape_by_attrs` /
    /// `nth_shape`) to find the first slide carrying a matching shape; Phase 2
    /// takes `parts.get_mut` once and resolves the shape with the `_mut`
    /// twins.  Phase 2 cannot miss what Phase 1 found (same tree, same
    /// selectors, nothing mutated in between), so its fall-throughs are
    /// defensive only.
    fn resolve_hyperlink_shape_mut<'d>(
        &self,
        parts: &'d mut BTreeMap<String, XmlDocument>,
        elem_id: &ElementId,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<(String, &'d mut XmlNode), Diagnostic> {
        let sid = elem_id.as_str().trim();
        let by_id = !sid.is_empty() && sid.chars().all(|c| c.is_ascii_digit());
        let attrs: &[&str] = if by_id { &["id", "name"] } else { &["name"] };

        // Phase 1 — immutable scan for the first slide that carries the shape.
        let target = order.iter().find(|slide_uri| {
            let Some(doc) = parts.get(*slide_uri) else {
                return false;
            };
            if sid.starts_with("id-") {
                // IR element id → the shape's ordinal in the slide's IR
                // element list (same mapping as `resolve_shape_mut`).
                let Some(pres) = ir else { return false };
                let Some(idx) = order.iter().position(|u| u == *slide_uri) else {
                    return false;
                };
                let Some(slide) = pres.slides.get(idx) else {
                    return false;
                };
                let Some(ord) = slide
                    .elements
                    .iter()
                    .position(|el| shape_derived_id(el, sid) || el.id.to_string() == sid)
                else {
                    return false;
                };
                let mut count = 0usize;
                return nth_shape(&doc.root, &mut count, ord).is_some();
            }
            find_shape_by_attrs(&doc.root, attrs, sid).is_some()
        });

        let Some(slide_uri) = target else {
            return Err(Diagnostic::new(
                "OOX-E-081",
                Severity::Error,
                format!(
                    "add_hyperlink: element '{}' not found on any slide (tried cNvPr/@id, cNvPr/@name, and IR element id) — refusing a silent no-op",
                    elem_id.as_str()
                ),
            ));
        };

        // Phase 2 — single mutable borrow; resolve the shape the Phase-1 way.
        let doc = parts
            .get_mut(slide_uri)
            .expect("slide found by the Phase-1 scan");
        if sid.starts_with("id-") {
            if let Some(pres) = ir {
                if let Some(idx) = order.iter().position(|u| u == slide_uri) {
                    if let Some(slide) = pres.slides.get(idx) {
                        if let Some(ord) = slide
                            .elements
                            .iter()
                            .position(|el| shape_derived_id(el, sid) || el.id.to_string() == sid)
                        {
                            let mut count = 0usize;
                            if let Some(node) = nth_shape_mut(&mut doc.root, &mut count, ord) {
                                return Ok((slide_uri.clone(), node));
                            }
                        }
                    }
                }
            }
        } else if let Some(node) = find_shape_by_attrs_mut(&mut doc.root, attrs, sid) {
            return Ok((slide_uri.clone(), node));
        }
        // Defensive: Phase 1 proved the shape exists, so this is unreachable
        // unless the two phases disagree (they share the same selectors).
        Err(Diagnostic::new(
            "OOX-E-081",
            Severity::Error,
            format!(
                "add_hyperlink: element '{}' vanished between the resolve scan and the mutation pass — refusing a silent no-op",
                elem_id.as_str()
            ),
        ))
    }

    /// AddHyperlink (C3): attach an external hyperlink to the first text run
    /// of the target shape — see the C3 block comment above.
    fn op_add_hyperlink(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        target: &str,
        elem_id: &ElementId,
        tooltip: Option<&str>,
        order: &[String],
        ir: Option<&Presentation>,
        ctx: &mut PkgCtx,
    ) -> Result<Option<String>, Diagnostic> {
        let url = Self::validate_hyperlink_target(target)?;
        let (slide_uri, shape) = self.resolve_hyperlink_shape_mut(parts, elem_id, order, ir)?;

        // The hyperlink carrier: the first `a:r` run in document order inside
        // the shape (a table shape resolves to its first cell's first run).
        let run = first_descendant_mut(shape, "r").ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-081",
                Severity::Error,
                format!(
                    "add_hyperlink: element '{}' resolved to a shape on {} that carries no text run — nothing can carry a hyperlink; refusing a silent no-op",
                    elem_id.as_str(),
                    slide_uri
                ),
            )
        })?;

        // Unique rId within the slide part (counts package rels + batch adds).
        let rid = next_rid(self.package, &slide_uri, ctx);

        // `first_descendant_mut` matches on local name only and non-element
        // nodes carry no local name, so `run` is structurally an element.
        let XmlNode::Element {
            children: run_ch, ..
        } = run
        else {
            unreachable!("run is an element");
        };
        // CT_RegularTextRun sequence: rPr? comes BEFORE the run's t.
        if !run_ch.iter().any(|c| node_local(c) == "rPr") {
            run_ch.insert(0, elem(a_tag("rPr"), vec![], vec![]));
        }
        let rpr_idx = run_ch
            .iter()
            .position(|c| node_local(c) == "rPr")
            .expect("rPr just ensured");
        // The rPr just ensured/found by local name is structurally an element.
        let XmlNode::Element {
            children: rpr_ch, ..
        } = &mut run_ch[rpr_idx]
        else {
            unreachable!("rPr is an element");
        };
        let a_prefix = Some("a".to_string());
        // Find-or-create: an existing hlinkClick is UPDATED (new r:id), a new
        // one lands at its CT_TextCharacterProperties sequence position
        // (after the fill/effects/highlight/underline/font group, before
        // rtl/extLst — RPR_ORDER).
        let hlink = ensure_child_in_vec(rpr_ch, "hlinkClick", RPR_ORDER, &a_prefix);
        // ensure_child_in_vec finds by local name or creates an element, so
        // the returned node is structurally an element.
        let XmlNode::Element { attributes, .. } = hlink else {
            unreachable!("hlinkClick is an element");
        };
        set_attr(attributes, "r:id", rid.clone());
        // Surgical semantics: a tooltip is written only when the op supplies
        // one; an existing tooltip is never dropped by an op that does not
        // mention it.
        if let Some(t) = tooltip {
            set_attr(attributes, "tooltip", escape_xml_attr(t));
        }

        // The slide root must declare xmlns:r for the synthesized `r:id`
        // attribute to stay well-formed (every real generator declares it;
        // this keeps hand-built fixtures honest too).
        let doc = parts
            .get_mut(&slide_uri)
            .expect("slide part resolved above");
        if let XmlNode::Element { namespaces, .. } = &mut doc.root {
            if !namespaces.iter().any(|ns| ns.prefix == "r") {
                namespaces.push(super::xml::Namespace {
                    prefix: "r".to_string(),
                    uri: REL_NS.to_string(),
                });
            }
        }

        // External hyperlink rel on the slide part (append-only machinery).
        ctx.rels_add
            .entry(slide_uri.clone())
            .or_default()
            .push(RelsEntry {
                id: rid,
                rel_type: REL_TYPE_HYPERLINK.to_string(),
                target: url,
                mode: Some("External".to_string()),
            });

        doc.mark_dirty();
        Ok(Some(format!(
            "add_hyperlink:{}:{}",
            slide_uri,
            elem_id.as_str()
        )))
    }

    // -----------------------------------------------------------------------
    // W5: slide lifecycle ops (PptxAddSlide / PptxDeleteSlide /
    // PptxDuplicateSlide / PptxMoveSlide) — package-level surgery: sldIdLst
    // edits on ppt/presentation.xml, OPC rels, part add/remove, and
    // [Content_Types].xml overrides.
    //
    // Ordering semantics (shared, A2 2026-12-30): `slide_order_start`
    // (build_slide_order, the ORIGINAL package) is the id-… mapping and the
    // span-route order; `slide_order` — recomputed by
    // `effective_slide_order` after EACH lifecycle op — is what decimal
    // ordinals resolve against, so a later op in the same batch addresses
    // the post-mutation deck (sequential semantics; the pre-A2
    // batch-start-snapshot resolution silently mis-targeted
    // duplicate+move/delete+edit batches, carried G12 / audit 06 N5). Ops
    // compose through the batch-shared `pres_docs` document: the first
    // lifecycle op parses ppt/presentation.xml, later ops mutate the same
    // DOM. Residual snapshot path: an out-of-range ordinal falling back to
    // the slideN part-name convention warns OOX-W-401; a target resolving
    // to a part the batch deleted refuses OOX-E-104.
    // -----------------------------------------------------------------------

    /// The batch-shared parsed `ppt/presentation.xml`.
    ///
    /// Err(OOX-E-060) when the part is missing or unparsable — every lifecycle
    /// op edits sldIdLst, and a silent no-op would violate INV-2.
    fn lifecycle_presentation<'d>(
        &self,
        pres_docs: &'d mut BTreeMap<String, XmlDocument>,
    ) -> Result<&'d mut XmlDocument, Diagnostic> {
        if !pres_docs.contains_key(PRESENTATION_URI) {
            let part = self
                .package
                .parts
                .iter()
                .find(|p| p.uri == PRESENTATION_URI)
                .ok_or_else(|| presentation_unusable("is missing"))?;
            let doc = parse_xml(&part.data).map_err(|e| {
                presentation_unusable(&format!(
                    "is unparsable ({})",
                    e.first()
                        .map(|d| d.message.as_str())
                        .unwrap_or("parse error")
                ))
            })?;
            pres_docs.insert(PRESENTATION_URI.to_string(), doc);
        }
        Ok(pres_docs
            .get_mut(PRESENTATION_URI)
            .expect("presentation doc present"))
    }

    /// The `<p:sldIdLst>` element inside a presentation doc.
    fn sld_id_lst_mut<'d>(doc: &'d mut XmlDocument) -> Option<&'d mut XmlNode> {
        match &mut doc.root {
            XmlNode::Element { children, .. } => {
                children.iter_mut().find(|c| node_local(c) == "sldIdLst")
            }
            _ => None,
        }
    }

    /// The presentation rel ids (type REL_SLIDE, internal) pointing at
    /// `slide_uri` — normally exactly one. Effective view (A2): package rels
    /// minus ids this batch queued for removal, plus rels this batch added —
    /// a later op may target a slide the batch itself created
    /// (add/duplicate), whose presentation rel lives in `ctx.rels_add`.
    fn slide_rel_ids(&self, slide_uri: &str, ctx: &PkgCtx) -> Vec<String> {
        let removed = ctx
            .rels_remove
            .get(PRESENTATION_URI)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let mut ids: Vec<String> = self
            .package
            .relationships
            .get(PRESENTATION_URI)
            .into_iter()
            .flatten()
            .filter(|r| r.relationship_type == REL_SLIDE && !r.is_external())
            .filter(|r| resolve_part_uri(PRESENTATION_URI, &r.target) == slide_uri)
            .filter(|r| !removed.contains(&r.id))
            .map(|r| r.id.clone())
            .collect();
        if let Some(entries) = ctx.rels_add.get(PRESENTATION_URI) {
            for e in entries {
                if e.rel_type == REL_SLIDE
                    && !e
                        .mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                    && resolve_part_uri(PRESENTATION_URI, &e.target) == slide_uri
                {
                    ids.push(e.id.clone());
                }
            }
        }
        ids
    }

    /// Next `<p:sldId>` id: max(existing ids, 255) + 1 — ECMA-376 §19.2.1.14
    /// requires sldId >= 256 (the floor is enforced here) and unique.
    fn next_sld_id(lst: &XmlNode) -> u64 {
        let mut max = 0u64;
        if let XmlNode::Element { children, .. } = lst {
            for c in children.iter() {
                if node_local(c) == "sldId" {
                    if let Some(v) = node_attr_qname(c, "id").and_then(|v| v.parse::<u64>().ok()) {
                        max = max.max(v);
                    }
                }
            }
        }
        max.max(255) + 1
    }

    /// A `<p:sldId id="X" r:id="rIdY"/>` node. The presentation root declares
    /// xmlns:p and xmlns:r, so no element-level namespace declarations are
    /// needed; `r:id` is stored UNSPLIT (parser convention) and serializes
    /// verbatim.
    fn build_sld_id_node(id: u64, rid: &str) -> XmlNode {
        elem(
            p_tag("sldId"),
            vec![("id", id.to_string()), ("r:id", rid.to_string())],
            vec![],
        )
    }

    /// Next free `ppt/slides/slideN.xml` number: max over package parts and
    /// parts already queued in this batch, + 1 (1 when the deck has no
    /// slides).
    fn next_free_slide_number(&self, ctx: &PkgCtx) -> usize {
        let mut max_n = 0usize;
        let uris: Vec<String> = self
            .package
            .parts
            .iter()
            .map(|p| p.uri.clone())
            .chain(ctx.new_parts.keys().cloned())
            .collect();
        for uri in uris {
            if let Some(rest) = uri.strip_prefix("ppt/slides/slide") {
                if let Some(num) = rest.strip_suffix(".xml") {
                    if let Ok(n) = num.parse::<usize>() {
                        max_n = max_n.max(n);
                    }
                }
            }
        }
        max_n + 1
    }

    /// Resolve a PptxAddSlide `layout_ref` to a slide-layout part URI.
    ///
    /// Accepted forms (mirrors `resolve_slide`, for layouts):
    ///  * decimal → 0-based ordinal into the presentation's layout list —
    ///    `ppt/slideLayouts/*.xml` parts in package order, which is the IR
    ///    `Presentation.layouts` order for well-formed packages (the reader
    ///    iterates parts in package order); an out-of-range ordinal falls back
    ///    to the positional `slideLayoutN.xml` part name;
    ///  * `slideLayoutN` → `ppt/slideLayouts/slideLayoutN.xml`;
    ///  * full part URI `ppt/slideLayouts/slideLayoutN.xml` (or the
    ///    `slideLayouts/`-relative form);
    ///  * `id-…` → the IR layout id, re-derived per layout part exactly the
    ///    way `pptx::parse_single_layout` derives it.
    ///
    /// Unresolvable → Err(OOX-E-057).
    fn resolve_layout(&self, layout_ref: &str) -> Result<String, Diagnostic> {
        const OP: &str = "PptxAddSlide";
        let lr = layout_ref.trim();
        if lr.is_empty() {
            return Err(unresolvable_layout(layout_ref, OP));
        }
        let layout_parts: Vec<&super::opc::Part> = self
            .package
            .parts
            .iter()
            .filter(|p| p.uri.starts_with("ppt/slideLayouts/") && p.uri.ends_with(".xml"))
            .collect();
        if lr.starts_with("id-") {
            for part in &layout_parts {
                if let Some(id) = Self::derive_layout_id(part) {
                    if id == lr {
                        return Ok(part.uri.clone());
                    }
                }
            }
            return Err(unresolvable_layout(layout_ref, OP));
        }
        if lr.chars().all(|c| c.is_ascii_digit()) {
            let n: usize = lr.parse().unwrap_or(usize::MAX);
            if let Some(part) = layout_parts.get(n) {
                return Ok(part.uri.clone());
            }
            // Out-of-range ordinal: fall back to the positional part name
            // (same fallback resolve_slide uses for slide ordinals).
            let candidate = format!("ppt/slideLayouts/slideLayout{}.xml", n);
            if self.package.parts.iter().any(|p| p.uri == candidate) {
                return Ok(candidate);
            }
            return Err(unresolvable_layout(layout_ref, OP));
        }
        let as_part = if lr.starts_with("ppt/slideLayouts/") {
            lr.to_string()
        } else if lr.starts_with("slideLayouts/") {
            // "slideLayouts/slideLayoutN.xml" is relative to ppt/.
            format!("ppt/{}", lr)
        } else if lr.starts_with("slideLayout") && lr.ends_with(".xml") {
            format!("ppt/slideLayouts/{}", lr)
        } else if lr.starts_with("slideLayout") {
            format!("ppt/slideLayouts/{}.xml", lr)
        } else {
            return Err(unresolvable_layout(layout_ref, OP));
        };
        if self.package.parts.iter().any(|p| p.uri == as_part) {
            Ok(as_part)
        } else {
            Err(unresolvable_layout(layout_ref, OP))
        }
    }

    /// Re-derive a layout part's IR element id exactly the way
    /// `pptx::parse_single_layout` does: kind "layout", path
    /// `["layout", type]` (or `["layout", part uri]` without a type), payload
    /// the layout name. None when the part does not parse.
    fn derive_layout_id(part: &super::opc::Part) -> Option<String> {
        let doc = parse_xml(&part.data).ok()?;
        let mut name = String::new();
        let mut layout_type = String::new();
        if let XmlNode::Element { attributes, .. } = &doc.root {
            if let Some(v) = attr_local(attributes, "name") {
                name = v.clone();
            }
            if let Some(v) = attr_local(attributes, "type") {
                layout_type = v.clone();
            }
        }
        if name.is_empty() {
            name = format!("layout-{}", part.uri);
        }
        let id = if !layout_type.is_empty() {
            ElementId::derive("layout", &["layout", &layout_type], &name)
        } else {
            ElementId::derive("layout", &["layout", &part.uri], &name)
        };
        Some(id.to_string())
    }

    /// PptxAddSlide: add a slide from an existing layout (W5).
    ///
    /// Creates a minimal valid CT_PresentationSlide part (standard
    /// nvGrpSpPr/grpSpPr group properties + the layout's placeholder shapes
    /// cloned verbatim — python-pptx `clone_layout_placeholders` semantics;
    /// cloned cNvPr ids are left AS-IS, matching python-pptx, which tolerates
    /// the layout id space), wires a slide→layout rel, a presentation→slide
    /// rel, a `<p:sldId>` entry with a fresh id >= 256 at `position` (None =
    /// append; values beyond the list length clamp to it), and the CT
    /// override.
    fn op_pptx_add_slide(
        &self,
        layout_ref: &str,
        position: Option<usize>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut PkgCtx,
    ) -> Result<String, Diagnostic> {
        let layout_uri = self.resolve_layout(layout_ref)?;

        // Placeholder shapes: direct <p:sp> children of the layout's spTree
        // that carry a <p:ph/> descendant, cloned verbatim.
        let layout_part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == layout_uri)
            .ok_or_else(|| unresolvable_layout(layout_ref, "PptxAddSlide"))?;
        let layout_doc = parse_xml(&layout_part.data).map_err(|e| {
            Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!(
                    "PptxAddSlide: failed to parse layout {}: {}",
                    layout_uri,
                    e.first()
                        .map(|d| d.message.as_str())
                        .unwrap_or("parse error")
                ),
            )
        })?;
        let placeholders = layout_placeholder_shapes(&layout_doc.root);

        // New slide part + CT override.
        let n = self.next_free_slide_number(ctx);
        let slide_uri = format!("ppt/slides/slide{}.xml", n);
        ctx.new_parts.insert(
            slide_uri.clone(),
            (SLIDE_CT.to_string(), build_new_slide_bytes(&placeholders)),
        );
        ctx.ct_add
            .push((format!("/{}", slide_uri), SLIDE_CT.to_string()));

        // Slide → layout rel. The new slide part has no existing rels part, so
        // this rels_add entry becomes a fresh rels part in write() step 5b
        // (same mechanism op_set_slide_notes uses for a new notesSlide's
        // back-rels).
        let layout_rid = next_rid(self.package, &slide_uri, ctx);
        ctx.rels_add.insert(
            slide_uri.clone(),
            vec![RelsEntry {
                id: layout_rid,
                rel_type: REL_LAYOUT.to_string(),
                target: rel_target_between(&slide_uri, &layout_uri),
                mode: None,
            }],
        );

        // Presentation → slide rel + sldIdLst entry.
        let slide_rid = next_rid(self.package, PRESENTATION_URI, ctx);
        {
            let pres = self.lifecycle_presentation(pres_docs)?;
            let lst = Self::sld_id_lst_mut(pres)
                .ok_or_else(|| presentation_unusable("has no <p:sldIdLst>"))?;
            // Insert index: None = append; out-of-range clamps to list length.
            let len = children_mut(lst).map(|c| c.len()).unwrap_or(0);
            let insert_at = position.unwrap_or(len).min(len);
            let new_id = Self::next_sld_id(lst);
            match children_mut(lst) {
                Some(ch) => ch.insert(insert_at, Self::build_sld_id_node(new_id, &slide_rid)),
                None => {
                    return Err(presentation_unusable("has a malformed <p:sldIdLst>"));
                }
            }
            pres.mark_dirty();
        }
        ctx.rels_add
            .entry(PRESENTATION_URI.to_string())
            .or_default()
            .push(RelsEntry {
                id: slide_rid,
                rel_type: REL_SLIDE.to_string(),
                target: rel_target_between(PRESENTATION_URI, &slide_uri),
                mode: None,
            });

        Ok(format!("pptx_add_slide:{}", slide_uri))
    }

    /// PptxDeleteSlide: remove a slide and cascade its private parts (W5).
    ///
    /// Steps: (1) drop the `<p:sldId>` entry and the presentation→slide rel(s);
    /// (2) remove the slide part — write() step 5d also drops its `_rels`
    /// sibling; (3) ct_remove the slide's override; (4) cascade the slide's
    /// notesSlide rel (notes are private to the slide); (5) cascade media:
    /// image parts no REMAINING part references anymore (rels queued by this
    /// batch count as remaining — a duplicate op sharing the media keeps it);
    /// (6) cascade charts (Wave C7a, audit V12 fix): chart parts no remaining
    /// slide references — plus each chart's private embedded-workbook rels
    /// (`cascade_chart_part`). An Override is ct_removed only when one exists
    /// (Defaults cover image extensions). Refuses with OOX-E-058 when the
    /// slide is the deck's only sldIdLst entry (zero-slide packages are
    /// invalid — OOX-E-025); an unwired (orphan) slide part deletes without
    /// touching sldIdLst.
    fn op_pptx_delete_slide(
        &self,
        slide_id: &str,
        order: &[String],
        ir: Option<&Presentation>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut PkgCtx,
    ) -> Result<String, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "PptxDeleteSlide")?;
        // A2 ghost doctrine: a same-batch double delete — the part an earlier
        // op in this batch already removed — refuses instead of re-cascading
        // a ghost part (the pre-A2 path re-ran the cascade idempotently and,
        // for an ordinal fallback, skipped the last-slide guard).
        if ctx.remove_parts.contains(&slide_uri) {
            return Err(ghost_target_refused(&slide_uri, "PptxDeleteSlide"));
        }

        let pres = self.lifecycle_presentation(pres_docs)?;
        let lst = Self::sld_id_lst_mut(pres)
            .ok_or_else(|| presentation_unusable("has no <p:sldIdLst>"))?;

        // The presentation rel ids pointing at this slide (normally exactly one).
        let rel_ids = self.slide_rel_ids(&slide_uri, ctx);
        let is_target = |c: &XmlNode| {
            node_local(c) == "sldId"
                && node_attr_qname(c, "r:id").is_some_and(|rid| rel_ids.contains(rid))
        };
        let sld_count = children_mut(lst).map(|c| c.len()).unwrap_or(0);
        let in_order = children_mut(lst)
            .map(|ch| ch.iter().any(is_target))
            .unwrap_or(false);

        // Refuse the zero-slide pitfall: deleting the only sldIdLst entry.
        if in_order && sld_count <= 1 {
            return Err(delete_last_slide(&slide_uri));
        }

        // (1) Drop the sldIdLst entry + the presentation rel(s).
        if in_order {
            if let Some(ch) = children_mut(lst) {
                ch.retain(|c| !is_target(c));
            }
            pres.mark_dirty();
            // A2: rel ids this batch ADDED (add/duplicate of the deleted
            // slide) are cancelled at the source — a queued remove cannot
            // cancel a queued add (step 5b appends adds after filtering
            // removes), which would leave a dangling presentation→slide rel.
            let batch_added: Vec<String> = ctx
                .rels_add
                .get(PRESENTATION_URI)
                .into_iter()
                .flatten()
                .filter(|e| rel_ids.contains(&e.id))
                .map(|e| e.id.clone())
                .collect();
            if !batch_added.is_empty() {
                if let Some(entries) = ctx.rels_add.get_mut(PRESENTATION_URI) {
                    entries.retain(|e| !batch_added.contains(&e.id));
                }
            }
            ctx.rels_remove
                .entry(PRESENTATION_URI.to_string())
                .or_default()
                .extend(
                    rel_ids
                        .iter()
                        .filter(|id| !batch_added.contains(id))
                        .cloned(),
                );
        }

        // (2)+(3) Slide part + CT override (the slide's `_rels` sibling is
        // dropped by write() step 5d). A2: a slide this batch created
        // (add/duplicate, then deleted by a later same-batch op) is UNQUEUED
        // instead — queueing a Remove for a part the output never had, plus
        // keeping its queued CT override, would leave both behind.
        if ctx.new_parts.contains_key(&slide_uri) {
            dequeue_batch_part(ctx, &slide_uri);
        } else {
            ctx.remove_parts.insert(slide_uri.clone());
            ctx.ct_remove.push(format!("/{}", slide_uri));
        }

        // The slide's rels: originals PLUS anything queued against this slide
        // earlier in the same batch (SetSlideNotes / InsertPicture) — both
        // feed the cascades below, so a batch that adds notes/media and then
        // deletes the slide leaves no dangling parts behind.
        let mut cascade: Vec<(String, String, bool)> = Vec::new(); // (type, target, external)
        if let Some(rels) = self.package.relationships.get(&slide_uri) {
            for r in rels {
                cascade.push((
                    r.relationship_type.clone(),
                    r.target.clone(),
                    r.is_external(),
                ));
            }
        }
        if let Some(entries) = ctx.rels_add.get(&slide_uri) {
            for e in entries {
                cascade.push((
                    e.rel_type.clone(),
                    e.target.clone(),
                    e.mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External")),
                ));
            }
        }

        // (4) Cascade notesSlide rels (notes are private to the slide; a
        // package notesSlide's own rels sibling goes with it in step 5d, a
        // batch-queued one is unqueued entirely).
        for (rel_type, target, external) in &cascade {
            if rel_type != REL_NOTES || *external {
                continue;
            }
            let notes_uri = resolve_part_uri(&slide_uri, target);
            if self.package.parts.iter().any(|p| p.uri == notes_uri) {
                ctx.ct_remove.push(format!("/{}", notes_uri));
                ctx.remove_parts.insert(notes_uri);
            } else if ctx.new_parts.contains_key(&notes_uri) {
                dequeue_batch_part(ctx, &notes_uri);
            }
        }

        // (5) Cascade media: drop image parts no remaining part references
        // (a duplicate op in the same batch sharing the media keeps it).
        // notesMaster / other unusual rel types are left alone (masters are
        // package-level; their parts keep their own incoming rels).
        for (rel_type, target, external) in &cascade {
            if rel_type != REL_TYPE_IMAGE || *external {
                continue;
            }
            let media_uri = resolve_part_uri(&slide_uri, target);
            if self.package.parts.iter().any(|p| p.uri == media_uri) {
                if self.media_still_referenced(&media_uri, ctx) {
                    continue;
                }
                ctx.remove_parts.insert(media_uri.clone());
                // Only drop an Override — a Default-covered extension stays
                // (content_types keys are the normalized Override PartNames).
                if self.package.content_types.contains_key(&media_uri) {
                    ctx.ct_remove.push(format!("/{}", media_uri));
                }
            } else if ctx.new_parts.contains_key(&media_uri) {
                // Batch-queued media (InsertPicture earlier in this batch):
                // unqueue unless a remaining part references it.
                if self.media_still_referenced(&media_uri, ctx) {
                    continue;
                }
                dequeue_batch_part(ctx, &media_uri);
            }
        }

        // (6) Cascade charts (Wave C7a, audit V12 fix): chart parts no
        // remaining slide references anymore — plus each chart's private rel
        // targets (embedded workbooks). A chart shared with a surviving slide
        // survives (the still-referenced check inside
        // `cascade_chart_part`); a chart added earlier in this same batch
        // (PptxAddChart) dequeues instead. The slide is already in
        // `remove_parts`, so its chart rels never count as references.
        for (rel_type, target, external) in &cascade {
            if rel_type != REL_CHART || *external {
                continue;
            }
            let chart_uri = resolve_part_uri(&slide_uri, target);
            self.cascade_chart_part(&chart_uri, ctx);
        }

        Ok(format!("pptx_delete_slide:{}", slide_uri))
    }

    /// True when any REMAINING part still references `media_uri` — package
    /// rels plus rels queued by this batch (a duplicate op in the same batch
    /// shares the media with its copy). Sources in `ctx.remove_parts` (the
    /// deleted slide, its notesSlide, already-cascaded media) are excluded,
    /// and rel ids queued in `ctx.rels_remove` count as gone (W5 part 2:
    /// PptxDeleteShape drops one pic's blip rel while other shapes/parts may
    /// still reference the media).
    fn media_still_referenced(&self, media_uri: &str, ctx: &PkgCtx) -> bool {
        for (source, rels) in &self.package.relationships {
            if ctx.remove_parts.contains(source) {
                continue;
            }
            let removed = ctx
                .rels_remove
                .get(source)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            for rel in rels {
                if rel.is_external() || removed.contains(&rel.id) {
                    continue;
                }
                if resolve_part_uri(source, &rel.target) == media_uri {
                    return true;
                }
            }
        }
        for (source, entries) in &ctx.rels_add {
            if ctx.remove_parts.contains(source) {
                continue;
            }
            let removed = ctx
                .rels_remove
                .get(source)
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            for e in entries {
                if e.mode
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                {
                    continue;
                }
                if removed.contains(&e.id) {
                    continue;
                }
                if resolve_part_uri(source, &e.target) == media_uri {
                    return true;
                }
            }
        }
        false
    }

    /// PptxDuplicateSlide: copy a slide part to the next free `slideN.xml`
    /// (W5).
    ///
    /// The copy's rels are cloned EXCLUDING notesSlide rels — notes are NEVER
    /// duplicated (v1 limitation); layout and media rels are SHARED with the
    /// original (their parts are never copied). New CT override, new
    /// presentation→slide rel, trailing `<p:sldId>` (fresh id >= 256). A
    /// source slide without rels yields a copy without rels (mirrors source).
    fn op_pptx_duplicate_slide(
        &self,
        slide_id: &str,
        order: &[String],
        ir: Option<&Presentation>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut PkgCtx,
    ) -> Result<String, Diagnostic> {
        let src_uri = self.resolve_slide(slide_id, order, ir, "PptxDuplicateSlide")?;
        let src_bytes = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == src_uri)
            .map(|p| p.data.clone())
            .ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!(
                        "PptxDuplicateSlide: source slide part {} has no bytes to copy",
                        src_uri
                    ),
                )
            })?;

        let n = self.next_free_slide_number(ctx);
        let copy_uri = format!("ppt/slides/slide{}.xml", n);
        ctx.new_parts
            .insert(copy_uri.clone(), (SLIDE_CT.to_string(), src_bytes));
        ctx.ct_add
            .push((format!("/{}", copy_uri), SLIDE_CT.to_string()));

        // Clone the source rels EXCLUDING the notesSlide rel. rIds are kept
        // as-is — they are per-part and this is a brand-new part. A source
        // without rels yields no rels part for the copy.
        let src_rels = self
            .package
            .relationships
            .get(&src_uri)
            .cloned()
            .unwrap_or_default();
        let copied: Vec<RelsEntry> = src_rels
            .iter()
            .filter(|r| r.relationship_type != REL_NOTES)
            .map(|r| RelsEntry {
                id: r.id.clone(),
                rel_type: r.relationship_type.clone(),
                target: r.target.clone(),
                mode: r.target_mode.clone(),
            })
            .collect();
        if !copied.is_empty() {
            ctx.rels_add.insert(copy_uri.clone(), copied);
        }

        // Presentation → copy rel + trailing sldIdLst entry.
        let slide_rid = next_rid(self.package, PRESENTATION_URI, ctx);
        {
            let pres = self.lifecycle_presentation(pres_docs)?;
            let lst = Self::sld_id_lst_mut(pres)
                .ok_or_else(|| presentation_unusable("has no <p:sldIdLst>"))?;
            let new_id = Self::next_sld_id(lst);
            match children_mut(lst) {
                Some(ch) => ch.push(Self::build_sld_id_node(new_id, &slide_rid)),
                None => {
                    return Err(presentation_unusable("has a malformed <p:sldIdLst>"));
                }
            }
            pres.mark_dirty();
        }
        ctx.rels_add
            .entry(PRESENTATION_URI.to_string())
            .or_default()
            .push(RelsEntry {
                id: slide_rid,
                rel_type: REL_SLIDE.to_string(),
                target: rel_target_between(PRESENTATION_URI, &copy_uri),
                mode: None,
            });

        Ok(format!("pptx_duplicate_slide:{}", copy_uri))
    }

    /// PptxMoveSlide: reorder a slide within sldIdLst (W5).
    ///
    /// `position` is the target index in the FINAL list (0-based). Valid range
    /// `[0, len-1]` where len is the sldIdLst length BEFORE the move; anything
    /// larger is refused with OOX-E-059 — never a silent clamp. A slide part
    /// not wired into sldIdLst is refused with OOX-E-061 (nothing to reorder).
    /// A2: `ctx` feeds the effective-rel `slide_rel_ids` view, so a slide the
    /// batch itself created (add/duplicate) is movable by a later same-batch
    /// op whose rel lives in `ctx.rels_add`.
    fn op_pptx_move_slide(
        &self,
        slide_id: &str,
        position: usize,
        order: &[String],
        ir: Option<&Presentation>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
        ctx: &PkgCtx,
    ) -> Result<String, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "PptxMoveSlide")?;
        // A2 ghost doctrine: moving a slide part an earlier op in this batch
        // already deleted is a ghost target (the sldIdLst entry is gone) —
        // refuse instead of the unwired-slide refusal path.
        if ctx.remove_parts.contains(&slide_uri) {
            return Err(ghost_target_refused(&slide_uri, "PptxMoveSlide"));
        }
        let rel_ids = self.slide_rel_ids(&slide_uri, ctx);

        let pres = self.lifecycle_presentation(pres_docs)?;
        let lst = Self::sld_id_lst_mut(pres)
            .ok_or_else(|| presentation_unusable("has no <p:sldIdLst>"))?;

        let is_target = |c: &XmlNode| {
            node_local(c) == "sldId"
                && node_attr_qname(c, "r:id").is_some_and(|rid| rel_ids.contains(rid))
        };
        let idx = children_mut(lst).and_then(|ch| ch.iter().position(is_target));
        let Some(idx) = idx else {
            return Err(move_slide_not_in_order(&slide_uri));
        };
        let len = children_mut(lst).map(|c| c.len()).unwrap_or(0);
        if position >= len {
            return Err(move_position_out_of_range(position, len));
        }
        // Identity move (position == current index): the DOM is unchanged —
        // skip the dirty mark so a no-op stays byte-identical (zero-patch
        // doctrine, same as a net-zero shape batch).
        if position == idx {
            return Ok(format!("pptx_move_slide:{}", slide_uri));
        }
        // Remove + re-insert at the target index — the final-list position.
        if let Some(ch) = children_mut(lst) {
            let node = ch.remove(idx);
            let at = position.min(ch.len());
            ch.insert(at, node);
        }
        pres.mark_dirty();

        Ok(format!("pptx_move_slide:{}", slide_uri))
    }

    // -----------------------------------------------------------------------
    // W5 part 2: shape/table/text ops (PptxAddShape / PptxDeleteShape /
    // PptxAddTable / PptxDeleteTable / PptxAddTableRow / PptxAddTableCol /
    // PptxSetTableCellProps / PptxAddRunText / PptxSetPictureCrop) —
    // slide-part DOM surgery. Schema order follows the ECMA-376 CT sequences
    // (and python-pptx's emitted XML where the two could disagree — e.g.
    // CT_TableCell is txBody?, tcPr?, extLst?).
    // -----------------------------------------------------------------------

    /// Resolve the target table for the W5 part-2 table ops: `shape_id` None
    /// → the first `a:tbl` on the slide (OOX-E-042 when absent); Some → the
    /// resolved shape, which must carry an `a:tbl` (OOX-E-066 otherwise).
    fn resolve_table_mut<'d>(
        &self,
        doc: &'d mut XmlDocument,
        slide_uri: &str,
        shape_id: Option<&str>,
        ir_slide: Option<&Slide>,
        op: &str,
    ) -> Result<&'d mut XmlNode, Diagnostic> {
        match shape_id {
            None => find_first_tbl_mut(&mut doc.root).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-042",
                    Severity::Error,
                    format!("{}: no table (a:tbl) found on {}", op, slide_uri),
                )
            }),
            Some(sid) => {
                let shape = self.resolve_shape_mut(doc, sid, ir_slide, op)?;
                find_first_tbl_mut(shape).ok_or_else(|| shape_has_no_table(sid))
            }
        }
    }

    /// Drop a part (package part or batch-queued) when no REMAINING part
    /// references it — the PptxDeleteSlide cascade doctrine (media since W5,
    /// charts since Wave C7a), reused by PptxDeleteShape. Part-agnostic: the
    /// still-referenced check is the whole policy.
    fn cascade_unreferenced_part(&self, part_uri: &str, ctx: &mut PkgCtx) {
        if self.package.parts.iter().any(|p| p.uri == part_uri) {
            if self.media_still_referenced(part_uri, ctx) {
                return;
            }
            ctx.remove_parts.insert(part_uri.to_string());
            // Only drop an Override — a Default-covered extension stays.
            if self.package.content_types.contains_key(part_uri) {
                ctx.ct_remove.push(format!("/{}", part_uri));
            }
        } else if ctx.new_parts.contains_key(part_uri) {
            if self.media_still_referenced(part_uri, ctx) {
                return;
            }
            dequeue_batch_part(ctx, part_uri);
        }
    }

    /// W5 part 2: cascade the rels + media of a deleted shape's blips. Each
    /// resolvable `r:embed` rel id is queued for removal (rels_remove doctrine,
    /// BEFORE the reference check so `media_still_referenced` sees it gone)
    /// and its media part dropped when no remaining part references it; a
    /// batch-queued rel (InsertPicture earlier in the same batch) is unqueued
    /// instead. An unresolvable rid (corrupt blip) has nothing to cascade —
    /// the shape delete itself succeeded.
    fn cascade_shape_media(&self, slide_uri: &str, rids: &[String], ctx: &mut PkgCtx) {
        for rid in rids {
            if let Some(rel) = self
                .package
                .relationships
                .get(slide_uri)
                .into_iter()
                .flatten()
                .find(|r| &r.id == rid)
                .cloned()
            {
                ctx.rels_remove
                    .entry(slide_uri.to_string())
                    .or_default()
                    .push(rid.clone());
                if rel.is_external() {
                    continue;
                }
                let media_uri = resolve_part_uri(slide_uri, &rel.target);
                self.cascade_unreferenced_part(&media_uri, ctx);
            } else if let Some(entries) = ctx.rels_add.get_mut(slide_uri) {
                if let Some(pos) = entries.iter().position(|e| &e.id == rid) {
                    let entry = entries.remove(pos);
                    if entry
                        .mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                    {
                        continue;
                    }
                    let media_uri = resolve_part_uri(slide_uri, &entry.target);
                    self.cascade_unreferenced_part(&media_uri, ctx);
                }
            }
        }
    }

    /// Wave C7a (audit V12): cascade a chart part dropped with its slide (or
    /// with its graphicFrame) — the part itself when no REMAINING slide
    /// references it, PLUS the chart's own internal rel targets (embedded
    /// workbooks — the corpus fixture's chart rels). Ordering is the whole
    /// policy: the chart's rel targets are collected from the package FIRST,
    /// the chart part then goes through [`Self::cascade_unreferenced_part`]
    /// (entering `remove_parts`/dequeuing), and only THEN do the targets
    /// cascade — so `media_still_referenced` already excludes the chart's own
    /// rels when the workbook check runs. A workbook shared with another
    /// surviving chart survives; one private to this chart goes with it.
    fn cascade_chart_part(&self, chart_uri: &str, ctx: &mut PkgCtx) {
        let mut targets: Vec<String> = Vec::new();
        if let Some(rels) = self.package.relationships.get(chart_uri) {
            for r in rels {
                if r.is_external() {
                    continue;
                }
                targets.push(resolve_part_uri(chart_uri, &r.target));
            }
        }
        self.cascade_unreferenced_part(chart_uri, ctx);
        for target in targets {
            self.cascade_unreferenced_part(&target, ctx);
        }
    }

    /// Wave C7a: cascade the rels + chart parts of a deleted shape's chart
    /// references — the PptxDeleteShape counterpart of
    /// [`Self::cascade_shape_media`] (W6 delete_shape doctrine: a removed
    /// graphicFrame's chart rel goes with it, and the chart part + its private
    /// embedded-workbook rels cascade when no remaining part references them).
    /// Same rels_remove-before-reference-check ordering, same batch-queued
    /// unqueue path, same unresolvable-rid honesty.
    fn cascade_shape_charts(&self, slide_uri: &str, rids: &[String], ctx: &mut PkgCtx) {
        for rid in rids {
            if let Some(rel) = self
                .package
                .relationships
                .get(slide_uri)
                .into_iter()
                .flatten()
                .find(|r| &r.id == rid)
                .cloned()
            {
                ctx.rels_remove
                    .entry(slide_uri.to_string())
                    .or_default()
                    .push(rid.clone());
                if rel.is_external() {
                    continue;
                }
                let chart_uri = resolve_part_uri(slide_uri, &rel.target);
                self.cascade_chart_part(&chart_uri, ctx);
            } else if let Some(entries) = ctx.rels_add.get_mut(slide_uri) {
                if let Some(pos) = entries.iter().position(|e| &e.id == rid) {
                    let entry = entries.remove(pos);
                    if entry
                        .mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("External"))
                    {
                        continue;
                    }
                    let chart_uri = resolve_part_uri(slide_uri, &entry.target);
                    self.cascade_chart_part(&chart_uri, ctx);
                }
            }
        }
    }

    /// PptxAddShape: append a textbox/autoshape `p:sp` to the slide's spTree.
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_add_shape(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        kind: &str,
        preset: Option<&str>,
        text: Option<&str>,
        runs: Option<&[gp_core::patch::RichRun]>,
        name: Option<&str>,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        fill_color: Option<&str>,
        line_color: Option<&str>,
        line_width_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddShape";
        let is_textbox = match kind.trim() {
            "textbox" => true,
            "autoshape" | "shape" => false,
            other => {
                return Err(Diagnostic::new(
                    "OOX-E-062",
                    Severity::Error,
                    format!(
                        "PptxAddShape: unknown kind '{}' — expected 'textbox' or 'autoshape'",
                        other
                    ),
                ))
            }
        };
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        // Geometry defaults (EMU) — documented in the PatchOp variant.
        let (def_x, def_y, def_w, def_h) = if is_textbox {
            (914400i64, 914400i64, 3200400i64, 365760i64)
        } else {
            (914400i64, 914400i64, 914400i64, 914400i64)
        };
        let x_emu = x_pt
            .map(|x| (x * EMU_PER_PT).round() as i64)
            .unwrap_or(def_x);
        let y_emu = y_pt
            .map(|y| (y * EMU_PER_PT).round() as i64)
            .unwrap_or(def_y);
        let w_emu = width_pt
            .map(|w| (w * EMU_PER_PT).round() as i64)
            .unwrap_or(def_w);
        let h_emu = height_pt
            .map(|h| (h * EMU_PER_PT).round() as i64)
            .unwrap_or(def_h);

        let preset_name: &str = if is_textbox {
            "rect"
        } else {
            preset
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .unwrap_or("rect")
        };

        let id = max_cnvpr_id(&doc.root) + 1;
        let default_name = if is_textbox {
            format!("TextBox {}", id)
        } else {
            format!("Shape {}", id)
        };
        let shape_name = name.unwrap_or(&default_name);

        // spPr: xfrm?, prstGeom, fill?, ln? (CT_ShapeProperties sequence).
        let mut sp_pr_children: Vec<XmlNode> = vec![
            elem(
                a_tag("xfrm"),
                vec![],
                vec![
                    elem(
                        a_tag("off"),
                        vec![("x", x_emu.to_string()), ("y", y_emu.to_string())],
                        vec![],
                    ),
                    elem(
                        a_tag("ext"),
                        vec![("cx", w_emu.to_string()), ("cy", h_emu.to_string())],
                        vec![],
                    ),
                ],
            ),
            elem(
                a_tag("prstGeom"),
                vec![("prst", escape_xml_attr(preset_name))],
                vec![elem(a_tag("avLst"), vec![], vec![])],
            ),
        ];
        if let Some(color) = fill_color {
            sp_pr_children.push(solid_fill_elem(color));
        }
        if let Some(color) = line_color {
            // line_width_pt only takes effect together with line_color
            // (documented); w defaults to 1pt when omitted.
            let w = line_width_pt
                .map(|w| (w * EMU_PER_PT).round() as i64)
                .unwrap_or(DEFAULT_LINE_W_EMU);
            sp_pr_children.push(elem(
                a_tag("ln"),
                vec![("w", w.to_string())],
                vec![solid_fill_elem(color)],
            ));
        }

        // txBody: bodyPr, lstStyle, then the content paragraph(s). Content
        // precedence: runs (non-empty) win over text; text becomes one plain
        // run; neither yields one empty paragraph.
        let mut tx_children: Vec<XmlNode> = vec![
            elem(a_tag("bodyPr"), vec![], vec![]),
            elem(a_tag("lstStyle"), vec![], vec![]),
        ];
        let runs_nonempty = runs.is_some_and(|r| !r.is_empty());
        if runs_nonempty {
            let p_children: Vec<XmlNode> = runs.unwrap().iter().map(build_run_element).collect();
            tx_children.push(elem(a_tag("p"), vec![], p_children));
        } else if let Some(text) = text {
            tx_children.push(elem(
                a_tag("p"),
                vec![],
                vec![elem(a_tag("r"), vec![], vec![text_node(text)])],
            ));
        } else {
            tx_children.push(elem(a_tag("p"), vec![], vec![]));
        }

        // CT_Sp sequence: nvSpPr, spPr, style?, txBody.
        let sp = elem(
            mk_tag("sp", &Some("p".into())),
            vec![],
            vec![
                elem(
                    mk_tag("nvSpPr", &Some("p".into())),
                    vec![],
                    vec![
                        elem(
                            p_tag("cNvPr"),
                            vec![
                                ("id", id.to_string()),
                                ("name", escape_xml_attr(shape_name)),
                            ],
                            vec![],
                        ),
                        elem(
                            mk_tag("cNvSpPr", &Some("p".into())),
                            if is_textbox {
                                vec![("txBox", "1".to_string())]
                            } else {
                                vec![]
                            },
                            vec![],
                        ),
                        elem(mk_tag("nvPr", &Some("p".into())), vec![], vec![]),
                    ],
                ),
                elem(mk_tag("spPr", &Some("p".into())), vec![], sp_pr_children),
                elem(mk_tag("txBody", &Some("p".into())), vec![], tx_children),
            ],
        );

        let tree = find_sp_tree_mut(&mut doc.root).ok_or_else(|| no_sp_tree(OP, &slide_uri))?;
        if let Some(ch) = children_mut(tree) {
            ch.push(sp);
        }
        doc.mark_dirty();
        Ok(Some(format!("pptx_add_shape:{}:{}", slide_uri, id)))
    }

    /// PptxDeleteShape: remove a shape node from its spTree parent, cascading
    /// the rels + media of any blips in the removed subtree.
    fn op_pptx_delete_shape(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        order: &[String],
        ir: Option<&Presentation>,
        ctx: &mut PkgCtx,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxDeleteShape";
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        // Tree-corruption guard (OOX-E-063): every slide's spTree carries
        // <p:nvGrpSpPr><p:cNvPr id="1" name=""/> — a numeric shape_id of "1"
        // (or a name matching it) must NEVER resolve to the group properties,
        // or the removal would corrupt spTree. The walkers below can only
        // remove shape-like nodes; this guard closes the reachable door
        // explicitly (INV-2: refuse, never corrupt).
        let sid = shape_id.trim();
        if !sid.is_empty() && !sid.starts_with("id-") {
            let hits_group_props = find_sp_tree(&doc.root)
                .and_then(|tree| match tree {
                    XmlNode::Element { children, .. } => children
                        .iter()
                        .find(|c| node_local(c) == "nvGrpSpPr" || node_local(c) == "grpSpPr"),
                    _ => None,
                })
                .and_then(|nv| match nv {
                    XmlNode::Element { children, .. } => {
                        children.iter().find(|c| node_local(c) == "cNvPr")
                    }
                    _ => None,
                })
                .is_some_and(|cnvpr| {
                    let by_id = sid.chars().all(|c| c.is_ascii_digit());
                    if by_id {
                        node_attr_qname(cnvpr, "id")
                            .map(|v| v == sid)
                            .unwrap_or(false)
                            || node_attr_qname(cnvpr, "name")
                                .map(|v| v == sid)
                                .unwrap_or(false)
                    } else {
                        node_attr_qname(cnvpr, "name")
                            .map(|v| v == sid)
                            .unwrap_or(false)
                    }
                });
            if hits_group_props {
                return Err(Diagnostic::new(
                    "OOX-E-063",
                    Severity::Error,
                    format!(
                        "PptxDeleteShape: refusing to remove '{}' — shape_id resolved to the shape-tree root or group properties (would corrupt spTree)",
                        shape_id
                    ),
                ));
            }
        }

        let target = shape_target(shape_id, ir_slide.as_ref(), OP)?;
        let Some(removed) = remove_shape_node(&mut doc.root, &target) else {
            return Err(unresolvable_shape(shape_id, OP));
        };

        // Tree-corruption guard (OOX-E-063): the removal walkers only ever
        // match shape-like nodes (sp/pic/graphicFrame/grpSp/cxnSp), so this
        // cannot fire in practice — enforced anyway per INV-2 honesty.
        let rl = node_local(&removed);
        if matches!(rl.as_str(), "spTree" | "nvGrpSpPr" | "grpSpPr") {
            return Err(Diagnostic::new(
                "OOX-E-063",
                Severity::Error,
                format!(
                    "PptxDeleteShape: refusing to remove '{}' — shape_id resolved to the shape-tree root or group properties (would corrupt spTree)",
                    rl
                ),
            ));
        }

        // Blip cascade: every r:embed in the removed subtree (groups included)
        // queues its rel for removal and cascades the media part when no
        // remaining part references it.
        let mut rids = Vec::new();
        collect_blip_rids(&removed, &mut rids);
        self.cascade_shape_media(&slide_uri, &rids, ctx);

        // Chart cascade (Wave C7a, V12 parity): every c:chart r:id in the
        // removed subtree (groups included) queues its rel for removal and
        // cascades the chart part — plus the chart's private embedded-workbook
        // rels — when no remaining part references it (cascade_chart_part).
        let mut chart_rids = Vec::new();
        collect_chart_rids(&removed, &mut chart_rids);
        self.cascade_shape_charts(&slide_uri, &chart_rids, ctx);

        doc.mark_dirty();
        Ok(Some(format!(
            "pptx_delete_shape:{}:{}",
            slide_uri, shape_id
        )))
    }

    /// PptxAddTable: append a `p:graphicFrame` + `a:tbl` to the slide's
    /// spTree. Geometry defaults and the even-split rule are documented on the
    /// PatchOp variant.
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_add_table(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        rows: usize,
        cols: usize,
        data: Option<&[Vec<String>]>,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddTable";
        if rows == 0 || cols == 0 {
            return Err(Diagnostic::new(
                "OOX-E-065",
                Severity::Error,
                format!(
                    "PptxAddTable: rows and cols must each be >= 1 (got {}×{})",
                    rows, cols
                ),
            ));
        }
        if let Some(d) = data {
            let max_data_cols = d.iter().map(|r| r.len()).max().unwrap_or(0);
            if d.len() > rows || max_data_cols > cols {
                return Err(Diagnostic::new(
                    "OOX-E-064",
                    Severity::Error,
                    format!(
                        "PptxAddTable: data exceeds the table grid — {} data row(s) × up to {} col(s) given, table is {}×{}",
                        d.len(),
                        max_data_cols,
                        rows,
                        cols
                    ),
                ));
            }
        }
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        let x_emu = x_pt
            .map(|x| (x * EMU_PER_PT).round() as i64)
            .unwrap_or(914400);
        let y_emu = y_pt
            .map(|y| (y * EMU_PER_PT).round() as i64)
            .unwrap_or(914400);
        let total_w = width_pt
            .map(|w| (w * EMU_PER_PT).round() as i64)
            .unwrap_or(DEFAULT_TABLE_W_EMU);
        let total_h = height_pt.map(|h| (h * EMU_PER_PT).round() as i64);
        let col_ws = split_emu_evenly(total_w, cols);
        let row_hs: Vec<i64> = match total_h {
            Some(h) => split_emu_evenly(h, rows),
            None => vec![DEFAULT_TABLE_ROW_H_EMU; rows],
        };
        let ext_cx: i64 = col_ws.iter().sum();
        let ext_cy: i64 = row_hs.iter().sum();

        let id = max_cnvpr_id(&doc.root) + 1;
        let name = format!("Table {}", id);

        let grid_children: Vec<XmlNode> = col_ws
            .iter()
            .map(|w| elem(a_tag("gridCol"), vec![("w", w.to_string())], vec![]))
            .collect();
        let mut tr_nodes: Vec<XmlNode> = Vec::new();
        for (r, h) in row_hs.iter().enumerate() {
            let mut tcs: Vec<XmlNode> = Vec::new();
            for c in 0..cols {
                let cell_text = data.and_then(|d| d.get(r).and_then(|row| row.get(c)));
                let mut tx_ch: Vec<XmlNode> = vec![
                    elem(a_tag("bodyPr"), vec![], vec![]),
                    elem(a_tag("lstStyle"), vec![], vec![]),
                ];
                match cell_text {
                    Some(t) => tx_ch.push(elem(
                        a_tag("p"),
                        vec![],
                        vec![elem(a_tag("r"), vec![], vec![text_node(t)])],
                    )),
                    None => tx_ch.push(elem(a_tag("p"), vec![], vec![])),
                }
                tcs.push(elem(
                    a_tag("tc"),
                    vec![],
                    vec![elem(a_tag("txBody"), vec![], tx_ch)],
                ));
            }
            tr_nodes.push(elem(a_tag("tr"), vec![("h", h.to_string())], tcs));
        }
        let mut tbl_children: Vec<XmlNode> = vec![
            elem(
                a_tag("tblPr"),
                vec![("firstRow", "1".to_string()), ("bandRow", "1".to_string())],
                vec![],
            ),
            elem(a_tag("tblGrid"), vec![], grid_children),
        ];
        tbl_children.extend(tr_nodes);
        let tbl = elem(a_tag("tbl"), vec![], tbl_children);

        // CT_GraphicFrame sequence: nvGraphicFramePr, xfrm?, graphic? — the
        // frame xfrm is p:xfrm (python-pptx emits exactly this shape).
        let gf = elem(
            mk_tag("graphicFrame", &Some("p".into())),
            vec![],
            vec![
                elem(
                    mk_tag("nvGraphicFramePr", &Some("p".into())),
                    vec![],
                    vec![
                        elem(
                            p_tag("cNvPr"),
                            vec![("id", id.to_string()), ("name", escape_xml_attr(&name))],
                            vec![],
                        ),
                        elem(
                            mk_tag("cNvGraphicFramePr", &Some("p".into())),
                            vec![],
                            vec![],
                        ),
                        elem(mk_tag("nvPr", &Some("p".into())), vec![], vec![]),
                    ],
                ),
                elem(
                    mk_tag("xfrm", &Some("p".into())),
                    vec![],
                    vec![
                        elem(
                            a_tag("off"),
                            vec![("x", x_emu.to_string()), ("y", y_emu.to_string())],
                            vec![],
                        ),
                        elem(
                            a_tag("ext"),
                            vec![("cx", ext_cx.to_string()), ("cy", ext_cy.to_string())],
                            vec![],
                        ),
                    ],
                ),
                elem(
                    a_tag("graphic"),
                    vec![],
                    vec![elem(
                        a_tag("graphicData"),
                        vec![("uri", TABLE_DATA_URI.to_string())],
                        vec![tbl],
                    )],
                ),
            ],
        );

        let tree = find_sp_tree_mut(&mut doc.root).ok_or_else(|| no_sp_tree(OP, &slide_uri))?;
        if let Some(ch) = children_mut(tree) {
            ch.push(gf);
        }
        doc.mark_dirty();
        Ok(Some(format!("pptx_add_table:{}:{}", slide_uri, id)))
    }

    /// PptxDeleteTable: remove a table graphicFrame from the slide.
    fn op_pptx_delete_table(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: Option<&str>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxDeleteTable";
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        let removed: Option<XmlNode> = match shape_id {
            // Default target: the first graphicFrame carrying an a:tbl.
            None => {
                let tree =
                    find_sp_tree_mut(&mut doc.root).ok_or_else(|| no_sp_tree(OP, &slide_uri))?;
                remove_graphic_frame_with_tbl(tree)
            }
            Some(sid) => {
                // Check the resolved shape carries a table BEFORE removing
                // anything (resolve_shape_mut borrows; the borrow ends here).
                {
                    let shape = self.resolve_shape_mut(doc, sid, ir_slide.as_ref(), OP)?;
                    if find_first_tbl_mut(shape).is_none() {
                        return Err(shape_has_no_table(sid));
                    }
                }
                let target = shape_target(sid, ir_slide.as_ref(), OP)?;
                match remove_shape_node(&mut doc.root, &target) {
                    Some(node) => Some(node),
                    None => return Err(unresolvable_shape(sid, OP)),
                }
            }
        };
        if removed.is_none() {
            return Err(Diagnostic::new(
                "OOX-E-042",
                Severity::Error,
                format!("{}: no table (a:tbl) found on {}", OP, slide_uri),
            ));
        }

        doc.mark_dirty();
        Ok(Some(format!("pptx_delete_table:{}", slide_uri)))
    }

    /// PptxAddTableRow: insert a cloned table row (tcPr kept, txBody reset)
    /// at `position`, filling cell texts from `data`.
    fn op_pptx_add_table_row(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: Option<&str>,
        position: Option<usize>,
        data: Option<&[String]>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddTableRow";
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let tbl = self.resolve_table_mut(doc, &slide_uri, shape_id, ir_slide.as_ref(), OP)?;

        let row_count = table_dims(tbl).0;
        if row_count == 0 {
            return Err(Diagnostic::new(
                "OOX-E-074",
                Severity::Error,
                format!(
                    "PptxAddTableRow: table has no rows to clone — refusing (a:tbl with zero a:tr)"
                ),
            ));
        }
        let col_count = table_col_count(tbl);
        if let Some(d) = data {
            if d.len() > col_count {
                return Err(Diagnostic::new(
                    "OOX-E-067",
                    Severity::Error,
                    format!(
                        "PptxAddTableRow: data has {} value(s) — exceeds the table's {} column(s)",
                        d.len(),
                        col_count
                    ),
                ));
            }
        }

        // Clone source: the row currently at `position` (insert-before
        // semantics); None/out-of-range appends cloning the LAST row.
        let source_row = position.unwrap_or(row_count).min(row_count - 1);
        // row_count >= 1 is guaranteed above, so a tr always exists to insert
        // after/before.
        let insert_at = tr_insert_index(tbl, position.unwrap_or(row_count))
            .expect("tr_insert_index: row_count >= 1 checked above");

        // Clone the source row, reset every tc's txBody, fill data texts.
        let src_row = {
            let XmlNode::Element { children, .. } = tbl else {
                unreachable!("tbl is an element")
            };
            let mut r = 0usize;
            let mut clone: Option<XmlNode> = None;
            for c in children.iter() {
                if node_local(c) == "tr" {
                    if r == source_row {
                        clone = Some(c.clone());
                        break;
                    }
                    r += 1;
                }
            }
            clone.expect("source row exists: source_row < row_count")
        };
        let mut new_row = src_row;
        if let XmlNode::Element { children, .. } = &mut new_row {
            for c in children.iter_mut() {
                if node_local(c) == "tc" {
                    reset_tc_txbody(c);
                }
            }
            if let Some(d) = data {
                let mut col = 0usize;
                for c in children.iter_mut() {
                    if node_local(c) != "tc" {
                        continue;
                    }
                    if let Some(text) = d.get(col) {
                        set_tc_cell_text(c, text);
                    }
                    col += 1;
                }
            }
        }

        if let XmlNode::Element { children, .. } = tbl {
            let at = insert_at.min(children.len());
            children.insert(at, new_row);
        }
        doc.mark_dirty();
        Ok(Some(format!("pptx_add_table_row:{}", slide_uri)))
    }

    /// PptxAddTableCol: insert an `a:gridCol` at `position` and a matching
    /// cloned (txBody-reset) `a:tc` at the same index in EVERY row.
    fn op_pptx_add_table_col(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: Option<&str>,
        position: Option<usize>,
        width_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddTableCol";
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let tbl = self.resolve_table_mut(doc, &slide_uri, shape_id, ir_slide.as_ref(), OP)?;

        let col_count = table_col_count(tbl);
        // None → append at the end; position == col_count is the append slot;
        // beyond that is refused (never clamped).
        let pos = position.unwrap_or(col_count);
        if pos > col_count {
            return Err(Diagnostic::new(
                "OOX-E-068",
                Severity::Error,
                format!(
                    "PptxAddTableCol: position {} out of range (table has {} column(s))",
                    pos, col_count
                ),
            ));
        }
        let w_emu = width_pt
            .map(|w| (w * EMU_PER_PT).round() as i64)
            .unwrap_or(DEFAULT_ADDED_COL_W_EMU);

        // gridCol at `pos` in the tblGrid (creating the tblGrid when absent).
        let grid = tbl_grid_children_mut(tbl).ok_or_else(|| no_sp_tree(OP, &slide_uri))?;
        let grid_at = pos.min(grid.len());
        grid.insert(
            grid_at,
            elem(a_tag("gridCol"), vec![("w", w_emu.to_string())], vec![]),
        );

        // A matching tc in EVERY row: clone of the row's tc at `pos` (last tc
        // when the row is shorter), txBody reset empty.
        if let XmlNode::Element { children, .. } = tbl {
            for tr in children.iter_mut() {
                if node_local(tr) != "tr" {
                    continue;
                }
                let Some(tr_ch) = children_mut(tr) else {
                    continue;
                };
                let tc_count = tr_ch.iter().filter(|c| node_local(c) == "tc").count();
                if tc_count == 0 {
                    continue; // pathological row — nothing to clone
                }
                let src_idx = pos.min(tc_count - 1);
                let clone = tr_ch[src_idx].clone();
                let mut new_tc = clone;
                reset_tc_txbody(&mut new_tc);
                let at = pos.min(tr_ch.len());
                tr_ch.insert(at, new_tc);
            }
        }
        doc.mark_dirty();
        Ok(Some(format!("pptx_add_table_col:{}", slide_uri)))
    }

    /// PptxSetTableCellProps: tcPr fill/anchor/margins + run formatting on a
    /// table cell.
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_set_table_cell_props(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: Option<&str>,
        row: usize,
        col: usize,
        fill_color: Option<&str>,
        bold: Option<bool>,
        italic: Option<bool>,
        font_size_pt: Option<f64>,
        color: Option<&str>,
        valign: Option<&str>,
        margin_top_pt: Option<f64>,
        margin_bottom_pt: Option<f64>,
        margin_left_pt: Option<f64>,
        margin_right_pt: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxSetTableCellProps";
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let tbl = self.resolve_table_mut(doc, &slide_uri, shape_id, ir_slide.as_ref(), OP)?;

        let (rows, cols) = table_dims(tbl);
        let cell = find_cell_mut(tbl, row, col).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-042",
                Severity::Error,
                format!(
                    "PptxSetTableCellProps: cell ({}, {}) out of range on {} (rows={}, cols={})",
                    row, col, slide_uri, rows, cols
                ),
            )
        })?;

        // valign → tcPr/@anchor (aliases normalized to t/ctr/b).
        let anchor = match valign.map(|v| v.trim().to_ascii_lowercase()) {
            None => None,
            Some(v) => match v.as_str() {
                "top" | "t" => Some("t"),
                "center" | "ctr" => Some("ctr"),
                "bottom" | "b" => Some("b"),
                _ => {
                    return Err(Diagnostic::new(
                        "OOX-E-069",
                        Severity::Error,
                        format!(
                            "PptxSetTableCellProps: unknown valign '{}' — expected top, center, bottom, t, ctr, or b",
                            valign.unwrap_or("")
                        ),
                    ))
                }
            },
        };

        // tcPr exists as a schema child (CT_TableCell: txBody?, tcPr?, extLst?)
        // whenever ANY property is set.
        let any_prop = fill_color.is_some()
            || anchor.is_some()
            || margin_top_pt.is_some()
            || margin_bottom_pt.is_some()
            || margin_left_pt.is_some()
            || margin_right_pt.is_some();
        if any_prop {
            let tcpr = ensure_cell_tcpr(cell).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-042",
                    Severity::Error,
                    format!("{}: table cell on {} is not an element node", OP, slide_uri),
                )
            })?;
            if let XmlNode::Element {
                attributes,
                children: tcc,
                ..
            } = tcpr
            {
                if let Some(color) = fill_color {
                    // Replace any existing fill; insert after the ln* group
                    // (CT_TableCellProperties sequence).
                    tcc.retain(|c| !is_fill_local(&node_local(c)));
                    let rank = ordered_rank(TC_PR_ORDER, "solidFill");
                    let at = tcc
                        .iter()
                        .position(|c| ordered_rank(TC_PR_ORDER, &node_local(c)) > rank)
                        .unwrap_or(tcc.len());
                    tcc.insert(at, solid_fill_elem(color));
                }
                if let Some(a) = anchor {
                    set_attr(attributes, "anchor", a.to_string());
                }
                let mut margin = |name: &str, pt: Option<f64>| {
                    if let Some(pt) = pt {
                        set_attr(
                            attributes,
                            name,
                            ((pt * EMU_PER_PT).round() as i64).to_string(),
                        );
                    }
                };
                margin("marT", margin_top_pt);
                margin("marB", margin_bottom_pt);
                margin("marL", margin_left_pt);
                margin("marR", margin_right_pt);
            }
        }

        // bold/italic/font_size_pt/color → ALL existing runs in the cell's
        // txBody paragraphs. A cell with zero runs: documented no-op (fill and
        // margins above still applied).
        if bold.is_some() || italic.is_some() || font_size_pt.is_some() || color.is_some() {
            let tx_idx = match cell {
                XmlNode::Element { children, .. } => {
                    children.iter().position(|c| node_local(c) == "txBody")
                }
                _ => None,
            };
            if let Some(tx_idx) = tx_idx {
                if let Some(ch) = children_mut(cell) {
                    if let Some(tx) = ch.get_mut(tx_idx) {
                        for_each_run_mut(tx, &mut |run| {
                            let Some(run_ch) = children_mut(run) else {
                                return;
                            };
                            if !run_ch.iter().any(|c| node_local(c) == "rPr") {
                                run_ch.insert(0, elem(a_tag("rPr"), vec![], vec![]));
                            }
                            let Some(rpr_idx) = run_ch.iter().position(|c| node_local(c) == "rPr")
                            else {
                                return;
                            };
                            if let XmlNode::Element {
                                attributes,
                                children: rc,
                                ..
                            } = &mut run_ch[rpr_idx]
                            {
                                if let Some(b) = bold {
                                    set_attr(
                                        attributes,
                                        "b",
                                        if b { "1" } else { "0" }.to_string(),
                                    );
                                }
                                if let Some(i) = italic {
                                    set_attr(
                                        attributes,
                                        "i",
                                        if i { "1" } else { "0" }.to_string(),
                                    );
                                }
                                if let Some(sz) = font_size_pt {
                                    set_attr(
                                        attributes,
                                        "sz",
                                        ((sz * 100.0).round() as i64).to_string(),
                                    );
                                }
                                if let Some(color) = color {
                                    rc.retain(|c| !is_fill_local(&node_local(c)));
                                    let rank = ordered_rank(RPR_ORDER, "solidFill");
                                    let at = rc
                                        .iter()
                                        .position(|c| {
                                            ordered_rank(RPR_ORDER, &node_local(c)) > rank
                                        })
                                        .unwrap_or(rc.len());
                                    rc.insert(at, solid_fill_elem(color));
                                }
                            }
                        });
                    }
                }
            }
        }

        doc.mark_dirty();
        Ok(Some(format!(
            "pptx_set_table_cell_props:{}:{},{}",
            slide_uri, row, col
        )))
    }

    /// PptxAddRunText: append (default) or replace run text in a shape's
    /// txBody.
    fn op_pptx_add_run_text(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        runs: &[gp_core::patch::RichRun],
        replace: Option<bool>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddRunText";
        if runs.is_empty() {
            return Err(Diagnostic::new(
                "OOX-E-070",
                Severity::Error,
                "PptxAddRunText: runs list is empty — nothing to write".to_string(),
            ));
        }
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let shape = self.resolve_shape_mut(doc, shape_id, ir_slide.as_ref(), OP)?;
        let tx = ensure_txbody(shape).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-041",
                Severity::Error,
                format!(
                    "{}: shape on {} is not an element node to carry a txBody",
                    OP, slide_uri
                ),
            )
        })?;
        let run_nodes: Vec<XmlNode> = runs.iter().map(build_run_element).collect();

        let tx_ch = children_mut(tx).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-041",
                Severity::Error,
                format!("{}: txBody on {} is not an element node", OP, slide_uri),
            )
        })?;
        if replace == Some(true) {
            // Remove all existing paragraphs (bodyPr/lstStyle/extLst stay);
            // write ONE paragraph containing the runs.
            tx_ch.retain(|c| node_local(c) != "p");
            let pos = tx_ch
                .iter()
                .position(|c| node_local(c) == "extLst")
                .unwrap_or(tx_ch.len());
            tx_ch.insert(pos, elem(a_tag("p"), vec![], run_nodes));
        } else {
            // Append to the LAST paragraph; create one empty paragraph when
            // the txBody has none.
            match tx_ch.iter().rposition(|c| node_local(c) == "p") {
                Some(i) => {
                    if let XmlNode::Element { children: pc, .. } = &mut tx_ch[i] {
                        pc.extend(run_nodes);
                    }
                }
                None => {
                    let pos = tx_ch
                        .iter()
                        .position(|c| node_local(c) == "extLst")
                        .unwrap_or(tx_ch.len());
                    tx_ch.insert(pos, elem(a_tag("p"), vec![], run_nodes));
                }
            }
        }
        doc.mark_dirty();
        Ok(Some(format!(
            "pptx_add_run_text:{}:{}",
            slide_uri, shape_id
        )))
    }

    /// PptxSetPictureCrop: insert/merge `<a:srcRect l t r b>` into a picture's
    /// blipFill (immediately after the blip — CT_BlipFillProperties sequence).
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_set_picture_crop(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        crop_left: Option<f64>,
        crop_right: Option<f64>,
        crop_top: Option<f64>,
        crop_bottom: Option<f64>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxSetPictureCrop";
        if crop_left.is_none()
            && crop_right.is_none()
            && crop_top.is_none()
            && crop_bottom.is_none()
        {
            return Err(Diagnostic::new(
                "OOX-E-073",
                Severity::Error,
                "PptxSetPictureCrop: no crop field provided — set at least one of crop_left/crop_right/crop_top/crop_bottom".to_string(),
            ));
        }
        // Range validation — never clamp silently.
        for (field, value) in [
            ("crop_left", crop_left),
            ("crop_right", crop_right),
            ("crop_top", crop_top),
            ("crop_bottom", crop_bottom),
        ] {
            if let Some(f) = value {
                if !(0.0..=1.0).contains(&f) {
                    return Err(Diagnostic::new(
                        "OOX-E-072",
                        Severity::Error,
                        format!(
                            "PptxSetPictureCrop: crop value out of range for {}={} — must be within 0.0–1.0 (never clamped silently)",
                            field, f
                        ),
                    ));
                }
            }
        }
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;
        let shape = self.resolve_shape_mut(doc, shape_id, ir_slide.as_ref(), OP)?;
        if node_local(shape) != "pic" {
            return Err(Diagnostic::new(
                "OOX-E-071",
                Severity::Error,
                format!(
                    "PptxSetPictureCrop: target shape '{}' is not a picture with an embedded blip (p:pic/p:blipFill/a:blip)",
                    shape_id
                ),
            ));
        }
        let blip_fill = children_mut(shape)
            .and_then(|ch| ch.iter_mut().find(|c| node_local(c) == "blipFill"))
            .ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-071",
                    Severity::Error,
                    format!(
                        "PptxSetPictureCrop: target shape '{}' is not a picture with an embedded blip (p:pic/p:blipFill/a:blip)",
                        shape_id
                    ),
                )
            })?;
        let bf_ch = children_mut(blip_fill).ok_or_else(|| {
            Diagnostic::new(
                "OOX-E-071",
                Severity::Error,
                format!(
                    "PptxSetPictureCrop: target shape '{}' is not a picture with an embedded blip (p:pic/p:blipFill/a:blip)",
                    shape_id
                ),
            )
        })?;
        let blip_idx = bf_ch
            .iter()
            .position(|c| node_local(c) == "blip")
            .ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-071",
                    Severity::Error,
                    format!(
                        "PptxSetPictureCrop: target shape '{}' is not a picture with an embedded blip (p:pic/p:blipFill/a:blip)",
                        shape_id
                    ),
                )
            })?;

        // srcRect: insert immediately after the blip when absent (CT_BlipFillProperties:
        // blip?, srcRect?, (stretch|tile|fillRect)?); merge attrs when present.
        let src_idx = match bf_ch.iter().position(|c| node_local(c) == "srcRect") {
            Some(i) => i,
            None => {
                bf_ch.insert(blip_idx + 1, elem(a_tag("srcRect"), vec![], vec![]));
                blip_idx + 1
            }
        };
        // DrawingML thousandths-of-percent: round(frac * 100000).
        let crop_val = |f: f64| ((f * 100000.0).round() as i64).to_string();
        if let XmlNode::Element { attributes, .. } = &mut bf_ch[src_idx] {
            if let Some(f) = crop_left {
                set_attr(attributes, "l", crop_val(f));
            }
            if let Some(f) = crop_top {
                set_attr(attributes, "t", crop_val(f));
            }
            if let Some(f) = crop_right {
                set_attr(attributes, "r", crop_val(f));
            }
            if let Some(f) = crop_bottom {
                set_attr(attributes, "b", crop_val(f));
            }
        }
        doc.mark_dirty();
        Ok(Some(format!(
            "pptx_set_picture_crop:{}:{}",
            slide_uri, shape_id
        )))
    }

    /// PptxSetTableProps (Wave C5, audit S5): column widths / row heights /
    /// tableStyleId / firstRow+bandRow — python-pptx parity writes:
    /// `a:tblGrid/a:gridCol/@w` + `a:tr/@h` (EMU), the owning graphicFrame's
    /// `<p:xfrm>/<a:ext>` cx/cy kept in sync with the grid sums (the
    /// `notify_width_changed`/`notify_height_changed` behaviour), tblPr
    /// booleans with python-pptx default-removal semantics, and tableStyleId
    /// as tblPr's first child (CT_TableProperties sequence). C5-remainder:
    /// a bare table (frame without `<p:xfrm>`) refuses the dimension fields
    /// `OOX-E-095` (python-pptx raises InvalidXmlError on that edge; no
    /// fabricated geometry).
    fn op_pptx_set_table_props(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: Option<&str>,
        table_style_id: Option<&str>,
        first_row: Option<bool>,
        band_row: Option<bool>,
        col_widths_pt: Option<&[f64]>,
        row_heights_pt: Option<&[f64]>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxSetTableProps";
        let refuse = |reason: String| {
            Diagnostic::new(
                "OOX-E-095",
                Severity::Error,
                format!("{}: refusing — {}", OP, reason),
            )
        };
        // A no-field "set" is ambiguous input — honest refusal, never a
        // silent no-op (INV-2; the C2 SetCoreProps doctrine).
        if table_style_id.is_none()
            && first_row.is_none()
            && band_row.is_none()
            && col_widths_pt.is_none()
            && row_heights_pt.is_none()
        {
            return Err(refuse(
                "no property field supplied (table_style_id, first_row, band_row, col_widths_pt, row_heights_pt) — nothing to write".to_string(),
            ));
        }
        // GUID validation happens BEFORE any DOM touch (the batch is
        // all-or-nothing; a malformed operand never leaves a half-edit).
        let style_id = match table_style_id {
            Some(g) => Some(validate_table_style_guid(g)?),
            None => None,
        };
        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        // Resolve the table's OWNING node — the graphicFrame (or the resolved
        // shape) that carries both the `a:tbl` and the `<p:xfrm>/<a:ext>` the
        // python-pptx setters keep in sync with the grid.
        let frame = match shape_id {
            None => find_first_table_frame_mut(&mut doc.root).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-042",
                    Severity::Error,
                    format!("{}: no table (a:tbl) found on {}", OP, slide_uri),
                )
            })?,
            Some(sid) => {
                let shape = self.resolve_shape_mut(doc, sid, ir_slide.as_ref(), OP)?;
                if !contains_tbl_imm(shape) {
                    return Err(shape_has_no_table(sid));
                }
                shape
            }
        };

        // Validate the width/height vectors against the grid BEFORE any edit:
        // 1:1 mapping onto gridCol/tr, non-negative values (python-pptx
        // accepts negatives; stichos refuses to write schema-nonsense —
        // documented deviation).
        if let Some(widths) = col_widths_pt {
            let cols = {
                let tbl = find_first_tbl_mut(frame).expect("validated: frame carries a tbl");
                table_col_count(tbl)
            };
            if widths.len() != cols {
                return Err(refuse(format!(
                    "col_widths_pt has {} value(s) but the table has {} column(s) — the widths map 1:1 onto the a:tblGrid gridCols",
                    widths.len(),
                    cols
                )));
            }
            if let Some(neg) = widths.iter().position(|w| *w < 0.0) {
                return Err(refuse(format!(
                    "col_widths_pt[{}] is negative ({}) — a column width must be >= 0 pt",
                    neg, widths[neg]
                )));
            }
        }
        if let Some(heights) = row_heights_pt {
            let rows = {
                let tbl = find_first_tbl_mut(frame).expect("validated: frame carries a tbl");
                table_dims(tbl).0
            };
            if heights.len() != rows {
                return Err(refuse(format!(
                    "row_heights_pt has {} value(s) but the table has {} row(s) — the heights map 1:1 onto the a:tr elements",
                    heights.len(),
                    rows
                )));
            }
            if let Some(neg) = heights.iter().position(|h| *h < 0.0) {
                return Err(refuse(format!(
                    "row_heights_pt[{}] is negative ({}) — a row height must be >= 0 pt",
                    neg, heights[neg]
                )));
            }
        }

        // C5-remainder: the bare-table edge. A graphicFrame WITHOUT
        // <p:xfrm> cannot honour the extent-sync contract this op documents
        // for col_widths_pt/row_heights_pt: ECMA-376's CT_GraphicalObjectFrame
        // REQUIRES p:xfrm (minOccurs="1"), and python-pptx raises
        // InvalidXmlError on exactly this edge (measured 1.0.2 —
        // CT_GraphicalObjectFrame.xfrm is OneAndOnlyOne; its get_or_add_xfrm
        // override never creates one). Honest refusal (INV-2): stichos does
        // not fabricate geometry — repair the frame first. The non-extent
        // fields (tableStyleId / firstRow / bandRow) still work on a bare
        // table, so the refusal is scoped to the supplied dimensions.
        if col_widths_pt.is_some() || row_heights_pt.is_some() {
            let has_xfrm = if let XmlNode::Element { children, .. } = frame {
                children.iter().any(|c| node_local(c) == "xfrm")
            } else {
                false
            };
            if !has_xfrm {
                return Err(refuse(
                    "target graphicFrame carries no <p:xfrm> — the frame extent cannot be re-synced to the grid sums (a bare table). ECMA-376 requires p:xfrm on a graphicFrame and python-pptx raises InvalidXmlError on this edge (measured 1.0.2); stichos does not fabricate geometry — repair the frame first".to_string(),
                ));
            }
        }

        // --- grid edits (scoped so the frame borrow is released before the
        // --- extent sync below) ---
        {
            let tbl = find_first_tbl_mut(frame).expect("validated: frame carries a tbl");
            if let Some(widths) = col_widths_pt {
                let grid = tbl_grid_children_mut(tbl).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-042",
                        Severity::Error,
                        format!("{}: table on {} is not an element node", OP, slide_uri),
                    )
                })?;
                for (gc, w) in grid.iter_mut().zip(widths.iter()) {
                    if node_local(gc) != "gridCol" {
                        continue;
                    }
                    if let XmlNode::Element { attributes, .. } = gc {
                        set_attr(
                            attributes,
                            "w",
                            ((w * EMU_PER_PT).round() as i64).to_string(),
                        );
                    }
                }
            }
            if let Some(heights) = row_heights_pt {
                if let XmlNode::Element { children, .. } = tbl {
                    let mut r = 0usize;
                    for tr in children.iter_mut() {
                        if node_local(tr) != "tr" {
                            continue;
                        }
                        if let Some(h) = heights.get(r) {
                            if let XmlNode::Element { attributes, .. } = tr {
                                set_attr(
                                    attributes,
                                    "h",
                                    ((h * EMU_PER_PT).round() as i64).to_string(),
                                );
                            }
                        }
                        r += 1;
                    }
                }
            }
            // tblPr: firstRow/bandRow booleans + tableStyleId (first child —
            // CT_TableProperties sequence: tableStyleId?, extLst?).
            if first_row.is_some() || band_row.is_some() || style_id.is_some() {
                let tblpr = ensure_tblpr_mut(tbl).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-042",
                        Severity::Error,
                        format!("{}: table on {} is not an element node", OP, slide_uri),
                    )
                })?;
                if let XmlNode::Element {
                    attributes,
                    children: tpc,
                    ..
                } = tblpr
                {
                    set_boolean_attr(attributes, "firstRow", first_row);
                    set_boolean_attr(attributes, "bandRow", band_row);
                    if let Some(guid) = &style_id {
                        match tpc.iter().position(|c| node_local(c) == "tableStyleId") {
                            Some(i) => {
                                if let XmlNode::Element { children: tsc, .. } = &mut tpc[i] {
                                    tsc.retain(|c| !matches!(c, XmlNode::Text { .. }));
                                    tsc.push(XmlNode::Text {
                                        text: guid.clone(),
                                        span: ByteSpan {
                                            offset: 0,
                                            length: 0,
                                        },
                                    });
                                }
                            }
                            None => {
                                let el = elem(
                                    a_tag("tableStyleId"),
                                    vec![],
                                    vec![XmlNode::Text {
                                        text: guid.clone(),
                                        span: ByteSpan {
                                            offset: 0,
                                            length: 0,
                                        },
                                    }],
                                );
                                // tableStyleId precedes extLst (CT_TableProperties).
                                let at = tpc
                                    .iter()
                                    .position(|c| node_local(c) == "extLst")
                                    .unwrap_or(tpc.len());
                                tpc.insert(at, el);
                            }
                        }
                    }
                }
            }
        }

        // --- frame-extent sync (python-pptx notify_width_changed /
        // --- notify_height_changed): only the dimension that was supplied is
        // --- recomputed — from the 1:1-validated vectors, which equal the
        // --- post-edit grid sums. A frame WITHOUT <p:xfrm> was refused above
        // --- (C5-remainder: python-pptx raises InvalidXmlError on that edge);
        // --- an <p:xfrm> without <a:ext> still skips the sync — python-pptx
        // --- would fabricate a zero-ext there, stichos does not (INV-2).
        if col_widths_pt.is_some() || row_heights_pt.is_some() {
            let cx = col_widths_pt.map(|ws| {
                ws.iter()
                    .map(|w| (w * EMU_PER_PT).round() as i64)
                    .sum::<i64>()
            });
            let cy = row_heights_pt.map(|hs| {
                hs.iter()
                    .map(|h| (h * EMU_PER_PT).round() as i64)
                    .sum::<i64>()
            });
            if let XmlNode::Element { children, .. } = frame {
                if let Some(xfrm) = children.iter_mut().find(|c| node_local(c) == "xfrm") {
                    if let XmlNode::Element { children: xch, .. } = xfrm {
                        if let Some(ext) = xch.iter_mut().find(|c| node_local(c) == "ext") {
                            if let XmlNode::Element { attributes, .. } = ext {
                                if let Some(cx) = cx {
                                    set_attr(attributes, "cx", cx.to_string());
                                }
                                if let Some(cy) = cy {
                                    set_attr(attributes, "cy", cy.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        doc.mark_dirty();
        Ok(Some(format!("pptx_set_table_props:{}", slide_uri)))
    }

    /// PptxSetParagraphProps (Wave C5, audit S5/G9; C5-remainder: bullets +
    /// table-cell addressing): indent level / alignment / line spacing /
    /// space before+after / buChar+buNone on a shape's (or a table cell's)
    /// text-frame paragraph — python-pptx parity writes: `a:pPr/@lvl` +
    /// `@algn` (default-removal for level 0), `a:lnSpc` (spcPct multiple OR
    /// spcPts points, never both), `a:spcBef`/`a:spcAft` (spcPts
    /// centipoints), `a:buChar`/`a:buNone` (the EG_TextBullet choice — at
    /// most one member), all inserted at CT_TextParagraphProperties schema
    /// order; the pPr itself is created as the paragraph's first child when
    /// absent. `table_row`/`table_col` (C5-remainder) address the
    /// `paragraph_index`-th paragraph of a table cell's txBody (python-pptx
    /// `table.cell(r, c).text_frame.paragraphs[i]`); a graphicFrame target
    /// WITHOUT them still refuses (never a silent reach into cell txBodies).
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_set_paragraph_props(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        shape_id: &str,
        paragraph_index: usize,
        level: Option<u8>,
        alignment: Option<&str>,
        space_before_pt: Option<f64>,
        space_after_pt: Option<f64>,
        line_spacing: Option<f64>,
        line_spacing_pt: Option<f64>,
        bullet_char: Option<&str>,
        bullet_none: Option<bool>,
        table_row: Option<usize>,
        table_col: Option<usize>,
        order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxSetParagraphProps";
        let refuse = |reason: String| {
            Diagnostic::new(
                "OOX-E-096",
                Severity::Error,
                format!("{}: refusing — {}", OP, reason),
            )
        };
        // A no-field "set" is ambiguous input — honest refusal, never a
        // silent no-op (INV-2). table_row/table_col are ADDRESSING fields,
        // not properties: they never count here (an addressing-only op still
        // refuses — there is nothing to write).
        if level.is_none()
            && alignment.is_none()
            && space_before_pt.is_none()
            && space_after_pt.is_none()
            && line_spacing.is_none()
            && line_spacing_pt.is_none()
            && bullet_char.is_none()
            && bullet_none.is_none()
        {
            return Err(refuse(
                "no property field supplied (level, alignment, space_before_pt, space_after_pt, line_spacing, line_spacing_pt, bullet_char, bullet_none) — nothing to write".to_string(),
            ));
        }
        // Operand validation BEFORE any DOM touch (all-or-nothing batch).
        if let Some(l) = level {
            if l > 8 {
                return Err(refuse(format!(
                    "level {} out of range — ST_TextIndentLevelType allows 0..8",
                    l
                )));
            }
        }
        // C5-remainder: the bullet group (buNone/buAutoNum/buChar/buBlip) is
        // a schema CHOICE — at most one member per paragraph. A payload
        // setting two bullet fields refuses (INV-2, before any mutation).
        // bullet_none=false is NOT a bullet write (it removes buNone), so it
        // never conflicts with bullet_char.
        if let Some(c) = bullet_char {
            let n = c.chars().count();
            if n != 1 {
                return Err(refuse(format!(
                    "bullet_char '{}' has {} character(s) — ST_TextBulletChar's char attribute carries exactly ONE character",
                    c, n
                )));
            }
        }
        if bullet_char.is_some() && bullet_none == Some(true) {
            return Err(refuse(
                "bullet_char and bullet_none=true are mutually exclusive — a paragraph carries AT MOST ONE bullet-group element (buNone/buAutoNum/buChar/buBlip)".to_string(),
            ));
        }
        // C5-remainder: cell addressing — table_row and table_col must be
        // supplied TOGETHER (half an address is ambiguous input).
        if table_row.is_some() != table_col.is_some() {
            return Err(refuse(
                "table_row and table_col must be supplied together — half a cell address is ambiguous".to_string(),
            ));
        }
        let algn = match alignment {
            Some(a) => match map_paragraph_alignment(a) {
                Some(v) => Some(v),
                None => {
                    return Err(refuse(format!(
                        "unknown alignment '{}' — expected left, center, right, justify, distribute, thai_distribute (or the OOXML values l, ctr, r, just, dist, thaiDist, justLow)",
                        a
                    )))
                }
            },
            None => None,
        };
        if line_spacing.is_some() && line_spacing_pt.is_some() {
            return Err(refuse(
                "line_spacing (multiple) and line_spacing_pt (points) are mutually exclusive — a:lnSpc carries EITHER spcPct OR spcPts, never both".to_string(),
            ));
        }
        let spc_pct_val = match line_spacing {
            Some(m) => {
                if !(0.0..=MAX_LINE_SPACING_MULTIPLE).contains(&m) {
                    return Err(refuse(format!(
                        "line_spacing {} out of range — python-pptx allows 0.0..132.0 multiples",
                        m
                    )));
                }
                Some((m * 100000.0).round() as i64)
            }
            None => None,
        };
        let check_pt = |name: &str, pt: f64| -> Result<i64, Diagnostic> {
            if !(0.0..=MAX_SPACING_PT).contains(&pt) {
                return Err(refuse(format!(
                    "{} {} out of range — python-pptx allows 0.0..1584.0 pt",
                    name, pt
                )));
            }
            Ok((pt * 100.0).round() as i64)
        };
        let spc_bef_val = match space_before_pt {
            Some(pt) => Some(check_pt("space_before_pt", pt)?),
            None => None,
        };
        let spc_aft_val = match space_after_pt {
            Some(pt) => Some(check_pt("space_after_pt", pt)?),
            None => None,
        };
        let spc_pts_val = match line_spacing_pt {
            Some(pt) => Some(check_pt("line_spacing_pt", pt)?),
            None => None,
        };

        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let ir_slide = self.ir_slide_for(ir, &slide_uri, order).cloned();
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        // Resolve the target paragraph — inside a table cell when
        // table_row/table_col are supplied (C5-remainder addressing),
        // otherwise directly under the shape's own txBody.
        let p = if table_row.is_some() && table_col.is_some() {
            let (row, col) = (table_row.unwrap(), table_col.unwrap());
            // The shape must carry a table (OOX-E-066 — the cell-ops code).
            let tbl =
                self.resolve_table_mut(doc, &slide_uri, Some(shape_id), ir_slide.as_ref(), OP)?;
            let (rows, cols) = table_dims(tbl);
            let cell = find_cell_mut(tbl, row, col).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-042",
                    Severity::Error,
                    format!(
                        "{}: cell ({}, {}) out of range on {} (rows={}, cols={})",
                        OP, row, col, slide_uri, rows, cols
                    ),
                )
            })?;
            // The paragraph must EXIST within the cell's txBody (the op edits
            // properties, never creates paragraphs): index against the
            // txBody's direct a:p children, the python-pptx
            // `cell.text_frame.paragraphs` indexing.
            let count = frame_paragraph_count(cell);
            if paragraph_index >= count {
                return Err(refuse(format!(
                    "paragraph_index {} out of range — cell ({}, {}) on shape '{}' has {} paragraph(s)",
                    paragraph_index, row, col, shape_id, count
                )));
            }
            find_frame_paragraph_mut(cell, paragraph_index)
                .expect("validated: paragraph_index within range")
        } else {
            let shape = self.resolve_shape_mut(doc, shape_id, ir_slide.as_ref(), OP)?;
            // A graphicFrame target WITHOUT cell addressing still refuses —
            // the op never silently reaches into cell txBodies (C5's refusal,
            // now pointing at the addressing fields instead of declaring
            // cell paragraphs out of scope).
            if node_local(shape) == "graphicFrame" {
                return Err(refuse(format!(
                    "target shape '{}' is a graphicFrame — table-cell paragraphs need explicit cell addressing: supply table_row + table_col (the python-pptx table.cell(r, c) indices) alongside the shape_id",
                    shape_id
                )));
            }
            let count = frame_paragraph_count(shape);
            if paragraph_index >= count {
                return Err(refuse(format!(
                    "paragraph_index {} out of range — shape '{}' has {} paragraph(s)",
                    paragraph_index, shape_id, count
                )));
            }
            find_frame_paragraph_mut(shape, paragraph_index)
                .expect("validated: paragraph_index within range")
        };
        let ppr = ensure_ppr_mut(p).ok_or_else(|| {
            refuse(format!(
                "paragraph at index {} on shape '{}' is not an element node",
                paragraph_index, shape_id
            ))
        })?;

        if let XmlNode::Element {
            attributes,
            children: ppc,
            ..
        } = ppr
        {
            // level → @lvl (python-pptx default-removal: 0 removes the
            // attribute, n > 0 writes lvl="n").
            if let Some(l) = level {
                if l == 0 {
                    attributes.retain(|k, _| k.qname() != "lvl");
                } else {
                    set_attr(attributes, "lvl", l.to_string());
                }
            }
            // alignment → @algn (OOXML value).
            if let Some(a) = algn {
                set_attr(attributes, "algn", a.to_string());
            }
            // Spacing: a supplied field REPLACES any existing lnSpc/spcBef/
            // spcAft wholesale (python-pptx's setters remove the old element
            // first — spcPct and spcPts never coexist inside one lnSpc).
            // Children land at CT_TextParagraphProperties schema order.
            let mut put = |local: &'static str, child: Option<(&'static str, i64)>| {
                ppc.retain(|c| node_local(c) != local);
                if let Some((cl, cv)) = child {
                    let el = elem(
                        a_tag(local),
                        vec![],
                        vec![elem(a_tag(cl), vec![("val", cv.to_string())], vec![])],
                    );
                    let rank = ordered_rank(PPR_ORDER, local);
                    let at = ppc
                        .iter()
                        .position(|c| ordered_rank(PPR_ORDER, &node_local(c)) > rank)
                        .unwrap_or(ppc.len());
                    ppc.insert(at, el);
                }
            };
            if line_spacing.is_some() || line_spacing_pt.is_some() {
                let child = spc_pct_val
                    .map(|v| ("spcPct", v))
                    .or(spc_pts_val.map(|v| ("spcPts", v)));
                put("lnSpc", child);
            }
            if space_before_pt.is_some() {
                put("spcBef", spc_bef_val.map(|v| ("spcPts", v)));
            }
            if space_after_pt.is_some() {
                put("spcAft", spc_aft_val.map(|v| ("spcPts", v)));
            }
            // C5-remainder: bullet writes. EG_TextBullet is a schema CHOICE
            // (at most one of buNone/buAutoNum/buChar/buBlip): a supplied
            // bullet REPLACES any existing bullet-type element; the
            // independent buClr/buSz*/buFont* groups stay untouched. The
            // element lands at its PPR_ORDER slot (after the spacing
            // elements, before tabLst/defRPr/extLst). bullet_none=false
            // removes an existing buNone and NOTHING else (the
            // element-form analogue of the firstRow/bandRow default-removal).
            if bullet_char.is_some() || bullet_none == Some(true) {
                ppc.retain(|c| {
                    !matches!(
                        node_local(c).as_str(),
                        "buNone" | "buAutoNum" | "buChar" | "buBlip"
                    )
                });
                let (local, attrs): (&'static str, Vec<(&str, String)>) = match bullet_char {
                    Some(c) => ("buChar", vec![("char", escape_xml_attr(c))]),
                    None => ("buNone", vec![]),
                };
                let el = elem(a_tag(local), attrs, vec![]);
                let rank = ordered_rank(PPR_ORDER, local);
                let at = ppc
                    .iter()
                    .position(|c| ordered_rank(PPR_ORDER, &node_local(c)) > rank)
                    .unwrap_or(ppc.len());
                ppc.insert(at, el);
            } else if bullet_none == Some(false) {
                ppc.retain(|c| node_local(c) != "buNone");
            }
        }
        doc.mark_dirty();
        Ok(Some(format!(
            "pptx_set_paragraph_props:{}:{}",
            slide_uri, shape_id
        )))
    }

    /// PptxAddChart: add a native chart to a slide (Wave C7a — audit
    /// 03-python-pptx V11; C7b completes the type matrix). Creates the chart
    /// part (`ppt/charts/chartN.xml`), its CT Override, the slide→chart rel,
    /// and the `<p:graphicFrame>` carrying `<c:chart r:id>`. The full contract
    /// (the 32-type mapping table, emitted structure, geometry defaults,
    /// refused types, C7b formatting) is documented on the PatchOp variant.
    /// Operand refusals — unknown/unmappable chart_type, empty series list,
    /// empty categories (category families), values/categories length
    /// mismatch, missing/mismatched x_values/bubble_sizes (scatter/bubble),
    /// non-finite values, negative/zero geometry — all refuse `OOX-E-098`
    /// (INV-2 honesty, never a silently coerced chart).
    #[allow(clippy::too_many_arguments)]
    fn op_pptx_add_chart(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        slide_id: &str,
        chart_type: &str,
        title: Option<&str>,
        categories: &[String],
        series: &[PptxChartSeries],
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        legend: Option<bool>,
        legend_position: Option<&str>,
        category_axis_title: Option<&str>,
        value_axis_title: Option<&str>,
        order: &[String],
        ir: Option<&Presentation>,
        ctx: &mut PkgCtx,
    ) -> Result<Option<String>, Diagnostic> {
        const OP: &str = "PptxAddChart";
        let refuse = |reason: String| {
            Diagnostic::new(
                "OOX-E-098",
                Severity::Error,
                format!("{}: refusing — {}", OP, reason),
            )
        };

        let spec = parse_chart_spec(chart_type).ok_or_else(|| {
            refuse(format!(
                "unknown or unsupported chart_type '{}' — supported types are the snake_case \
                 names of the python-pptx XL_CHART_TYPE members stichos can round-trip: \
                 column_clustered/column_stacked/column_stacked_100, bar_clustered/bar_stacked/ \
                 bar_stacked_100, area/area_stacked/area_stacked_100, line/line_markers/ \
                 line_stacked/line_markers_stacked/line_stacked_100/line_markers_stacked_100, \
                 pie/pie_exploded, doughnut/doughnut_exploded, radar/radar_markers/radar_filled, \
                 xy_scatter/xy_scatter_lines/xy_scatter_lines_no_markers/xy_scatter_smooth/ \
                 xy_scatter_smooth_no_markers, bubble/bubble_three_d_effect, \
                 three_d_area/three_d_area_stacked/three_d_area_stacked_100. The surface/stock/ \
                 3D-bar/line/pie/cone/cylinder/pyramid/of-pie members are refused: python-pptx \
                 1.0.2 can neither create nor read them back (PlotFactory: 'unsupported plot \
                 type'), so a create→read-back round-trip is impossible (INV-2 honesty).",
                chart_type
            ))
        })?;

        if series.is_empty() {
            return Err(refuse(
                "empty series list — a chart needs at least one series".to_string(),
            ));
        }
        // Category families need a non-empty shared category axis; scatter/
        // bubble carry their x-axis in the per-series `x_values` instead.
        let xy_data = matches!(spec.data, SeriesData::Xy | SeriesData::Bubble);
        if !xy_data && categories.is_empty() {
            return Err(refuse(
                "empty categories — a chart needs at least one category".to_string(),
            ));
        }
        for (i, ser) in series.iter().enumerate() {
            if ser.values.is_empty() {
                return Err(refuse(format!(
                    "series {} ('{}') has no values",
                    i, ser.name
                )));
            }
            // Length contract depends on the data kind.
            let expected_len = if xy_data {
                match &ser.x_values {
                    Some(xv) if !xv.is_empty() => xv.len(),
                    _ => {
                        return Err(refuse(format!(
                            "series {} ('{}') is a {} chart and needs a non-empty `x_values` \
                             list (the x-axis); got {:?}",
                            i,
                            ser.name,
                            if spec.data == SeriesData::Bubble {
                                "bubble"
                            } else {
                                "scatter"
                            },
                            ser.x_values
                        )));
                    }
                }
            } else {
                categories.len()
            };
            if ser.values.len() != expected_len {
                return Err(refuse(format!(
                    "series {} ('{}') has {} values but the {} — the lengths must match",
                    i,
                    ser.name,
                    ser.values.len(),
                    if xy_data {
                        format!("series has {} x_values", expected_len)
                    } else {
                        format!("the chart has {} categories", categories.len())
                    }
                )));
            }
            // Bubble sizes: required for bubble, length-checked against values.
            if spec.data == SeriesData::Bubble {
                match &ser.bubble_sizes {
                    Some(bs) if bs.len() == ser.values.len() => {}
                    Some(bs) => {
                        return Err(refuse(format!(
                            "series {} ('{}') has {} bubble_sizes but {} values — the lengths must match",
                            i,
                            ser.name,
                            bs.len(),
                            ser.values.len()
                        )));
                    }
                    None => {
                        return Err(refuse(format!(
                            "series {} ('{}') is a bubble chart and needs a `bubble_sizes` list",
                            i, ser.name
                        )));
                    }
                }
            }
            // Finiteness: values, x_values, bubble_sizes.
            for (j, v) in ser.values.iter().enumerate() {
                if !v.is_finite() {
                    return Err(refuse(format!(
                        "series {} ('{}') value {} is not finite",
                        i, ser.name, j
                    )));
                }
            }
            if let Some(xv) = &ser.x_values {
                for (j, v) in xv.iter().enumerate() {
                    if !v.is_finite() {
                        return Err(refuse(format!(
                            "series {} ('{}') x_value {} is not finite",
                            i, ser.name, j
                        )));
                    }
                }
            }
            if let Some(bs) = &ser.bubble_sizes {
                for (j, v) in bs.iter().enumerate() {
                    if !v.is_finite() {
                        return Err(refuse(format!(
                            "series {} ('{}') bubble_size {} is not finite",
                            i, ser.name, j
                        )));
                    }
                }
            }
        }

        // Geometry (points → EMU). x/y accept 0 (a chart at the slide edge);
        // width/height must be strictly positive. NaN fails every comparison
        // below (unreachable via the JSON wire — serde_json rejects it — but
        // honest for the Rust API).
        let (x_emu, y_emu, cx_emu, cy_emu) = {
            let x = x_pt.unwrap_or(DEFAULT_CHART_X_PT);
            let y = y_pt.unwrap_or(DEFAULT_CHART_Y_PT);
            let w = width_pt.unwrap_or(DEFAULT_CHART_W_PT);
            let h = height_pt.unwrap_or(DEFAULT_CHART_H_PT);
            if !(x >= 0.0) || !(y >= 0.0) {
                return Err(refuse(
                    "negative x_pt/y_pt — refusing (a chart frame position cannot be negative)"
                        .to_string(),
                ));
            }
            if !(w > 0.0) || !(h > 0.0) {
                return Err(refuse(
                    "zero or negative width_pt/height_pt — refusing (a chart frame needs a positive extent)".to_string(),
                ));
            }
            (
                (x * EMU_PER_PT).round() as i64,
                (y * EMU_PER_PT).round() as i64,
                (w * EMU_PER_PT).round() as i64,
                (h * EMU_PER_PT).round() as i64,
            )
        };

        let slide_uri = self.resolve_slide(slide_id, order, ir, OP)?;
        let doc = parts
            .get_mut(&slide_uri)
            .ok_or_else(|| slide_not_parsed(&slide_uri))?;

        // New chart part + CT Override. python-pptx ALWAYS Overrides a chart
        // part even though the `.xml` Default exists (the Override is what
        // makes the part a chart, not generic XML) — mirrored here.
        let n = self.next_free_chart_number(ctx);
        let chart_uri = format!("ppt/charts/chart{}.xml", n);
        let fmt = ChartFormat {
            legend,
            legend_position,
            category_axis_title,
            value_axis_title,
        };
        let chart_bytes = build_chart_part_xml(&spec, title, categories, series, &fmt);
        ctx.new_parts
            .insert(chart_uri.clone(), (CHART_CT.to_string(), chart_bytes));
        ctx.ct_add
            .push((format!("/{}", chart_uri), CHART_CT.to_string()));

        // Slide → chart rel (append-only, next free rId).
        let rid = next_rid(self.package, &slide_uri, ctx);
        ctx.rels_add
            .entry(slide_uri.clone())
            .or_default()
            .push(RelsEntry {
                id: rid.clone(),
                rel_type: REL_CHART.to_string(),
                target: rel_target_between(&slide_uri, &chart_uri),
                mode: None,
            });

        // graphicFrame into the spTree — frame id/name follow the
        // python-pptx convention (id = max cNvPr id + 1, name = "Chart {id-1}").
        let id = max_cnvpr_id(&doc.root) + 1;
        let gf = build_chart_graphic_frame(id, &rid, x_emu, y_emu, cx_emu, cy_emu);
        let tree = find_sp_tree_mut(&mut doc.root).ok_or_else(|| no_sp_tree(OP, &slide_uri))?;
        if let Some(ch) = children_mut(tree) {
            ch.push(gf);
        }
        doc.mark_dirty();

        Ok(Some(format!("pptx_add_chart:{}:{}", slide_uri, chart_uri)))
    }

    /// Next free `ppt/charts/chartN.xml` number (W5 `next_free_slide_number`
    /// pattern: package parts AND batch-queued new parts count, so a batch
    /// adding two charts gets chart1 + chart2).
    fn next_free_chart_number(&self, ctx: &PkgCtx) -> usize {
        let mut max_n = 0usize;
        let uris: Vec<String> = self
            .package
            .parts
            .iter()
            .map(|p| p.uri.clone())
            .chain(ctx.new_parts.keys().cloned())
            .collect();
        for uri in uris {
            if let Some(rest) = uri.strip_prefix("ppt/charts/chart") {
                if let Some(num) = rest.strip_suffix(".xml") {
                    if let Ok(n) = num.parse::<usize>() {
                        max_n = max_n.max(n);
                    }
                }
            }
        }
        max_n + 1
    }

    /// C2 (audit W22): core document properties — merge edit of
    /// `docProps/core.xml` into the batch-shared core doc.  Refuses
    /// `OOX-E-090` on a no-fields op, an invalid W3CDTF date, or a
    /// missing/unparseable core part (this route never fabricates the part).
    fn op_set_core_props(
        &self,
        op: &PatchOp,
        core_doc: &mut Option<XmlDocument>,
    ) -> Result<Option<String>, Diagnostic> {
        let patch = super::core_props::CorePropsPatch::from_op(op)?;
        if core_doc.is_none() {
            *core_doc = Some(super::core_props::load_core_doc(self.package)?);
        }
        let doc = core_doc.as_mut().expect("core doc set above");
        super::core_props::apply_to_dom(doc, &patch)?;
        Ok(None)
    }

    // -----------------------------------------------------------------------
    // Legacy span-mutation route (ReplaceText / Insert / Delete / Track*)
    // -----------------------------------------------------------------------

    /// Route span-based patch ops to span mutations. Structural PPTX ops are
    /// handled by the DOM pass in `write()`; DOCX/XLSX ops are skipped.
    fn route_ops(
        &self,
        parts: &BTreeMap<String, XmlDocument>,
        slide_order: &[String],
        ir: Option<&Presentation>,
    ) -> Result<BTreeMap<String, Vec<SpanMutation>>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut mutations_by_part: BTreeMap<String, Vec<SpanMutation>> = BTreeMap::new();

        for op in &self.ops {
            match op {
                PatchOp::ReplaceText { elem, old, new } => {
                    match self.route_replace_text(
                        elem,
                        old,
                        new,
                        parts,
                        slide_order,
                        ir,
                        &mut mutations_by_part,
                    ) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                PatchOp::Insert { anchor, kind } => {
                    match self.route_insert(anchor, kind, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                // G8/OD7 delete-family audit: the generic physical-id delete
                // route is REFUSED on pptx (INV-2: honest refusal, never a
                // corruption accept).  Its `id`/`w:id` attribute matching can
                // only resolve to nodes whose removal corrupts the deck —
                // `<p:cNvPr>` is a REQUIRED child of every nv*Pr (removing it
                // yields python-pptx `InvalidXmlError`), while `<p:sldId>` /
                // `<p:cTn>` are structural — and pptx inspect emits IR ids
                // that never match a physical attribute anyway.  The dedicated
                // W5 ops (pptx_delete_shape / pptx_delete_slide /
                // pptx_delete_table) carry proper target resolution plus the
                // media/chart/notes cascade and are the honest delete surface.
                PatchOp::Delete { .. } => {
                    diags.push(unroutable_op_diag(op, "pptx"));
                }
                PatchOp::SetRunProps { .. } => {
                    // Not applicable to pptx — skip with warning.
                    diags.push(Diagnostic::new(
                        "OOX-W-023",
                        Severity::Warning,
                        "SetRunProps not applicable to pptx".to_string(),
                    ));
                }
                PatchOp::SetCellValue { .. } => {
                    // Not applicable to pptx — skip with warning.
                    diags.push(Diagnostic::new(
                        "OOX-W-024",
                        Severity::Warning,
                        "SetCellValue not applicable to pptx".to_string(),
                    ));
                }
                PatchOp::SetCellRich { .. } => {
                    // A1 (INV-2): spreadsheet op — honest refusal, never a silent skip.
                    diags.push(unroutable_op_diag(op, "pptx"));
                }
                PatchOp::TrackInsert { anchor, kind, .. } => {
                    match self.route_track_insert(anchor, kind, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
                }
                // G8/OD7 delete-family audit: same refusal as `Delete` above —
                // and note the old route_track_delete emitted a plain
                // DeleteNode mutation anyway (no tracked-delete semantics), so
                // accepting it would have been doubly dishonest.  TrackDelete
                // is also policy-denied (DeletePart) before this point under
                // the default policy; the arm refuses for custom-policy callers.
                PatchOp::TrackDelete { .. } => {
                    diags.push(unroutable_op_diag(op, "pptx"));
                }
                // Structural PPTX ops — applied as DOM edits in write().
                PatchOp::SetShapeProps { .. }
                | PatchOp::InsertPicture { .. }
                | PatchOp::SetSlideText { .. }
                | PatchOp::SetTableCellText { .. }
                | PatchOp::SetSlideNotes { .. }
                // W5: slide lifecycle ops — package-level surgery in write().
                | PatchOp::PptxAddSlide { .. }
                | PatchOp::PptxDeleteSlide { .. }
                | PatchOp::PptxDuplicateSlide { .. }
                | PatchOp::PptxMoveSlide { .. }
                // W5 part 2: shape/table/text ops — slide-DOM surgery in write().
                | PatchOp::PptxAddShape { .. }
                | PatchOp::PptxDeleteShape { .. }
                | PatchOp::PptxAddTable { .. }
                | PatchOp::PptxDeleteTable { .. }
                | PatchOp::PptxAddTableRow { .. }
                | PatchOp::PptxAddTableCol { .. }
                | PatchOp::PptxSetTableCellProps { .. }
                | PatchOp::PptxAddRunText { .. }
                | PatchOp::PptxSetPictureCrop { .. }
                // Wave C5: table/paragraph property parity — slide-DOM
                // surgery in write().
                | PatchOp::PptxSetTableProps { .. }
                | PatchOp::PptxSetParagraphProps { .. }
                // Wave C7a: chart creation — new chart part + graphicFrame +
                // rel + CT override in write().
                | PatchOp::PptxAddChart { .. }
                // C2 (audit W22): core-props merge edit — docProps/core.xml
                // DOM surgery in write() (batch-shared core doc).
                | PatchOp::SetCoreProps { .. }
                // C3 (audit W10/R22/G2): run hyperlink — slide-DOM surgery
                // (a:hlinkClick + external rel) in write().
                | PatchOp::AddHyperlink { .. } => {}
                PatchOp::SetStyle { .. }
                | PatchOp::AssignStyle { .. }
                | PatchOp::SetCellStyle { .. }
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
                | PatchOp::AddSheet { .. }
                | PatchOp::DeleteSheet { .. }
                | PatchOp::RenameSheet { .. }
                | PatchOp::ReorderSheet { .. }
                | PatchOp::CopySheet { .. }
                | PatchOp::SetWorkbookProtection { .. }
                | PatchOp::SetCellComment { .. }
                | PatchOp::WriteFormula { .. }
                | PatchOp::MergeCells { .. }
                | PatchOp::UnmergeCells { .. }
                | PatchOp::InsertRows { .. }
                | PatchOp::DeleteRows { .. }
                | PatchOp::InsertCols { .. }
                | PatchOp::DeleteCols { .. }
                | PatchOp::SortRange { .. } => {
                    // A1 (INV-2): DOCX/XLSX-specific ops are an honest refusal,
                    // never a silent skip — the batch must fail with a diagnostic.
                    diags.push(unroutable_op_diag(op, "pptx"));
                }
                PatchOp::XmlPatch { .. } => {
                    // W8 escape hatch — already applied by the executor's
                    // package pre-pass before the writer runs; the writer
                    // must never re-apply it.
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
                | PatchOp::DocxAddComment { .. }
                | PatchOp::DocxSetListProps { .. }
                | PatchOp::DocxSetStyleExt { .. }
                | PatchOp::DocxSetCellProps { .. }
                | PatchOp::DocxSetParaProps { .. }
                // C4 (audit C7/C12): docx section-append + style-delete.
                | PatchOp::DocxAddSection { .. }
                | PatchOp::DocxDeleteStyle { .. }
                // B5/B6 (workplan 2026-12-30): table-level props + nested
                // tables — DOCX-scoped, same honest refusal as the family.
                | PatchOp::DocxSetTableProps { .. }
                | PatchOp::DocxAddNestedTable { .. } => {
                    // A1 (INV-2): DOCX-specific ops are an honest refusal,
                    // never a silent skip.
                    diags.push(unroutable_op_diag(op, "pptx"));
                }
            }
        }

        if !diags.is_empty() {
            return Err(diags);
        }

        Ok(mutations_by_part)
    }

    /// Route ReplaceText op.
    ///
    /// Id resolution (G2/P1 — the mirrored reader-id index, docx/ODF/xlsx
    /// precedent): a physically-present XML `id`/`w:id` attribute is tried
    /// first, then the reader-minted `id-…` ids — BOTH id systems inspect
    /// emits (the `--detail full` surface id = the IR element id, and the
    /// `--ids` tagged-tree id = the `ir_convert` shape-derived id) — resolved
    /// to the shape's span in its slide part via the IR element ordinal.
    ///
    /// Corruption guard (G2 follow-up, reverify P1 class): a resolved target
    /// WITHOUT a text carrier (no `w:t`/`a:t` or text node in its subtree —
    /// e.g. an empty title placeholder, a `p:cNvPr` matched by its numeric
    /// `@id`) must never reach `apply_element_text`, whose fallback branch
    /// injects a RAW text child at the element level (schema-invalid, e.g.
    /// `<p:sp>ALPHA</p:sp>`, invisible to python-pptx read-backs).  Such
    /// targets refuse honestly with OOX-E-100 — no mutation, no output.
    ///
    /// `old` validation (G5/D4 — report 04 §4.4): a non-empty `old` must
    /// EQUAL the resolved target's reader-computed current text (the
    /// `a:t` concatenation `extract_text_recursive` produces — the reader's
    /// shape-text semantics); a mismatch refuses GP-E-013 (naming the element
    /// id, the expected and the actual text) at BOTH resolution stages
    /// instead of blindly overwriting.  An empty `old` is the documented
    /// unconditional-set form (validation skipped).
    fn route_replace_text(
        &self,
        elem: &ElementId,
        old: &str,
        new: &str,
        parts: &BTreeMap<String, XmlDocument>,
        slide_order: &[String],
        ir: Option<&Presentation>,
        mutations_by_part: &mut BTreeMap<String, Vec<SpanMutation>>,
    ) -> Result<(), Vec<Diagnostic>> {
        // 1. Physical XML id search (the pre-G2 behaviour) — guarded: the
        //    first matched node wins (unchanged), but a match WITHOUT a text
        //    carrier refuses instead of corrupting.
        for (part_uri, doc) in parts {
            if let Some(node) = self.find_node_by_id(&doc.root, elem) {
                if !node_has_text_carrier(node) {
                    return Err(vec![element_not_text_editable_diag(elem)]);
                }
                if let Err(d) = validate_replace_text_old(elem, old, node) {
                    return Err(vec![d]);
                }
                mutations_by_part
                    .entry(part_uri.clone())
                    .or_default()
                    .push(SpanMutation {
                        span: node_byte_span(node),
                        kind: MutationKind::ReplaceText(new.to_string()),
                    });
                return Ok(());
            }
        }
        // 2. Reader-minted `id-…` ids (surface + tagged-tree systems).
        if elem.as_str().starts_with("id-") {
            if let Some(ir) = ir {
                if let Some((part_uri, node)) =
                    self.resolve_ir_text_target(elem, parts, slide_order, ir)
                {
                    if !node_has_text_carrier(node) {
                        return Err(vec![element_not_text_editable_diag(elem)]);
                    }
                    if let Err(d) = validate_replace_text_old(elem, old, node) {
                        return Err(vec![d]);
                    }
                    let span = node_byte_span(node);
                    mutations_by_part
                        .entry(part_uri)
                        .or_default()
                        .push(SpanMutation {
                            span,
                            kind: MutationKind::ReplaceText(new.to_string()),
                        });
                    return Ok(());
                }
            }
        }
        // A1/D1 (INV-2): unmatched element — honest refusal, never a silent
        // no-op (the pre-D1 behaviour returned Ok(()) with zero mutations).
        Err(vec![element_not_found_diag(elem)])
    }

    /// Resolve a reader-minted `id-…` element id to `(part_uri, node)` — the
    /// pptx analogue of the xlsx `CellIdIndex` / docx `IrIndex` mirrored
    /// reader-id index (G2/P1).  The caller applies the text-carrier guard
    /// (`node_has_text_carrier`) before pushing the mutation.
    ///
    /// Accepts BOTH inspect-emitted id systems, using the same ordinal mapping
    /// `resolve_shape_mut` relies on (IR `slide.elements` ordinal ↔ shape
    /// ordinal in the slide's `spTree`):
    ///  * the `--detail full` surface id — the IR element's own `id`
    ///    (`ElementId::derive("slidestext"|"slideimage"|…, …)` in the reader);
    ///  * the `--ids` tagged-tree id — the `ir_convert::build_slide_node`
    ///    derivation `ElementId::derive("shape", &["shape:<kind>"], el)`
    ///    (re-checked via `shape_derived_id`).
    ///
    /// Slide-level ids are NOT text-editable and do not resolve here (an
    /// honest OOX-E-081 refusal, same as any unknown id).
    fn resolve_ir_text_target<'p>(
        &self,
        elem: &ElementId,
        parts: &'p BTreeMap<String, XmlDocument>,
        slide_order: &[String],
        ir: &Presentation,
    ) -> Option<(String, &'p XmlNode)> {
        let sid = elem.as_str();
        for (idx, slide) in ir.slides.iter().enumerate() {
            let Some(part_uri) = slide_order.get(idx) else {
                continue;
            };
            let Some(doc) = parts.get(part_uri) else {
                continue;
            };
            let Some(ord) = slide
                .elements
                .iter()
                .position(|el| el.id.to_string() == sid || shape_derived_id(el, sid))
            else {
                continue;
            };
            let mut count = 0usize;
            if let Some(node) = nth_shape(&doc.root, &mut count, ord) {
                return Some((part_uri.clone(), node));
            }
        }
        None
    }

    /// Route Insert op.
    fn route_insert(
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
        // A1/D1 (INV-2): unmatched anchor — honest refusal, never a silent
        // no-op.
        Err(vec![element_not_found_diag(anchor)])
    }

    // G8/OD7 delete-family audit: `route_delete` / `route_track_delete` were
    // REMOVED — both matched physical `id`/`w:id` attributes and emitted a
    // plain DeleteNode mutation, which on pptx can only corrupt the deck
    // (required `<p:cNvPr>` children, structural `<p:sldId>`/`<p:cTn>`).
    // The route_ops match arms now refuse both ops honestly (OOX-E-080);
    // see the comments there.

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
        // A1/D1 (INV-2): unmatched anchor — honest refusal, never a silent
        // no-op.
        Err(vec![element_not_found_diag(anchor)])
    }

    /// Surgical Override add/remove in [Content_Types].xml.
    ///
    /// `removes` entries are `PartName` attribute texts (leading `/`, matching
    /// the CT document's spelling); adds win over removes for the same
    /// PartName. A removal with no matching Override is a no-op.
    fn edit_content_types(&self, adds: &[(String, String)], removes: &[String]) -> Option<Vec<u8>> {
        let part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == "[Content_Types].xml")?;
        let mut doc = parse_xml(&part.data).ok()?;
        if let XmlNode::Element { children, .. } = &mut doc.root {
            if !removes.is_empty() {
                children.retain(|c| {
                    !(node_local(c) == "Override"
                        && node_attr_qname(c, "PartName")
                            .is_some_and(|v| removes.iter().any(|r| r == v)))
                });
            }
            for (pn, ct) in adds {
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
}

/// Index at which to (re-)insert a fill in an spPr children list: after the
/// geometry group, or at the front when no geometry/xfrm is present.
fn fill_insert_index(sp_pr_children: &[XmlNode]) -> usize {
    let mut pos = 0usize;
    for (i, c) in sp_pr_children.iter().enumerate() {
        if matches!(node_local(c).as_str(), "xfrm" | "prstGeom" | "custGeom") {
            pos = i + 1;
        }
    }
    pos
}

/// Index after the last child whose local name is in `before` (end of list
/// when none match).
fn after_locals_index(children: &[XmlNode], before: &[&str]) -> usize {
    let mut pos = children.len();
    for (i, c) in children.iter().enumerate() {
        if before.contains(&node_local(c).as_str()) {
            pos = i + 1;
        }
    }
    pos
}

/// A1/D1 (INV-2): the Error diagnostic for a legacy span route whose element
/// target matched nothing — the batch is refused instead of reporting a
/// silent no-op (mirrors the docx/xlsx writers' `element_not_found_diag`).
/// The D1 audit found these five legacy pptx span routes (ReplaceText /
/// Insert / Delete / TrackInsert / TrackDelete) returning `Ok(())` with zero
/// mutations and zero diagnostics on an unmatched id — the V4 silent-accept
/// class that Wave A fixed in the docx/xlsx writers and the executor
/// catch-alls but which this route table still carried.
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

/// G2 follow-up (reverify P1 corruption class): the id DID resolve to a real
/// element, but the element carries no text carrier — `apply_element_text`'s
/// fallback would inject a RAW text child at the element level (e.g.
/// `<p:sp>ALPHA</p:sp>` — schema-invalid, and invisible to python-pptx
/// read-backs, so the corruption slips past load checks).  Honest refusal,
/// never corruption.
fn element_not_text_editable_diag(elem: &ElementId) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-100",
        Severity::Error,
        format!(
            "Element '{}' is not text-editable — the resolved target has no text carrier; refusing a corrupting raw-text injection",
            elem.as_str()
        ),
    )
}

/// G5/D4 (report 04 §4.4): the `ReplaceText.old` validation for a resolved
/// pptx target.  A non-empty `old` must EQUAL the target's reader-computed
/// current text — the `a:t` concatenation [`extract_text_recursive`] produces
/// (the reader's shape-text semantics); a mismatch refuses GP-E-013 instead
/// of blindly overwriting.  An empty `old` is the documented
/// unconditional-set form (validation skipped — the revision writer's
/// diff-to-ops and the corpus sweeps rely on it).
fn validate_replace_text_old(
    elem: &ElementId,
    old: &str,
    node: &XmlNode,
) -> Result<(), Diagnostic> {
    if old.is_empty() {
        return Ok(());
    }
    let mut current = String::new();
    extract_text_recursive(std::slice::from_ref(node), &mut current, 0, 300);
    if current != old {
        return Err(gp_core::patch::replace_text_old_mismatch_diag(
            elem.as_str(),
            old,
            &current,
        ));
    }
    Ok(())
}

/// The byte span carried by any XML node variant.
fn node_byte_span(node: &XmlNode) -> ByteSpan {
    match node {
        XmlNode::Element { span, .. }
        | XmlNode::Text { span, .. }
        | XmlNode::Comment { span, .. }
        | XmlNode::CData { span, .. }
        | XmlNode::ProcessingInstruction { span, .. } => span.clone(),
    }
}

/// Whether a `set_first_text_in_subtree` walk from `node` would find a text
/// carrier to write into — an exact mirror of the walker's rules in
/// `span_mut.rs`: a `Text` node, or an element whose local name is `t`
/// (`w:t`/`a:t` — the walker writes into it, creating the text child when
/// absent); the property containers `rPr`/`pPr`/`tcPr`/`sectPr` never carry
/// display text; Comment/CData/PI nodes carry none.
///
/// G2 follow-up guard: `route_replace_text` refuses targets whose subtree
/// has NO carrier (OOX-E-100) instead of letting `apply_element_text` fall
/// into its raw-text-injection branch.
fn node_has_text_carrier(node: &XmlNode) -> bool {
    match node {
        XmlNode::Text { .. } => true,
        XmlNode::Element { name, children, .. } => {
            if matches!(name.local_name.as_str(), "rPr" | "pPr" | "tcPr" | "sectPr") {
                return false;
            }
            if name.local_name == "t" {
                return true;
            }
            children.iter().any(node_has_text_carrier)
        }
        _ => false,
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::super::pptx;
    use super::*;

    /// test_pptx_writer_creates.
    #[test]
    fn test_pptx_writer_creates() {
        let pres_xml = pptx::build_presentation_xml(1);
        let slide_xml = pptx::build_slide_with_text(&["Content"]);
        let layout_xml = pptx::build_layout_xml("Title Slide", "title");
        let master_xml = pptx::build_master_xml("Office Theme");

        let pkg = pptx::build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);
        let package = super::super::opc::parse_opc(&pkg).expect("should parse pptx");
        let writer = PptxPatchWriter::new(&package, Vec::new());
        assert!(writer.ops.is_empty());
    }

    // -----------------------------------------------------------------------
    // Wave C7a (audit 03-python-pptx V11): chart generator unit tests.
    // -----------------------------------------------------------------------

    fn chart_test_payload() -> (Vec<String>, Vec<PptxChartSeries>) {
        let cats = vec!["Jan".to_string(), "Feb".to_string(), "Mar".to_string()];
        let series = vec![
            PptxChartSeries {
                name: "Sales".to_string(),
                values: vec![1.5, 2.0, 22.0],
                x_values: None,
                bubble_sizes: None,
                color: None,
            },
            PptxChartSeries {
                name: "Costs".to_string(),
                values: vec![0.5, 7.0, 100.0],
                x_values: None,
                bubble_sizes: None,
                color: None,
            },
        ];
        (cats, series)
    }

    /// A scatter/bubble payload: two series, each with x_values + (bubble)
    /// sizes. `categories` stays empty (the x-axis lives in x_values).
    fn chart_xy_payload(bubble: bool) -> (Vec<String>, Vec<PptxChartSeries>) {
        let cats = vec![];
        let mk = |name: &str, base: f64| PptxChartSeries {
            name: name.to_string(),
            values: vec![base, base + 1.0, base + 2.0],
            x_values: Some(vec![1.0, 2.0, 3.0]),
            bubble_sizes: if bubble {
                Some(vec![10.0, 20.0, 30.0])
            } else {
                None
            },
            color: None,
        };
        (cats, vec![mk("S0", 1.0), mk("S1", 5.0)])
    }

    /// Every C7a category family's generated part parses with the crate's own
    /// XML parser (the B4 reader's front door) and carries the golden
    /// python-pptx structure: the family element, its grouping/barDir, the
    /// series caches, and the family-specific axis/marker/varyColors details.
    #[test]
    fn test_build_chart_part_xml_all_families() {
        let (cats, series) = chart_test_payload();
        let fmt = ChartFormat::default();
        for (wire, expect) in [
            (
                "column_clustered",
                vec![
                    "<c:barDir val=\"col\"/>",
                    "<c:grouping val=\"clustered\"/>",
                    "<c:catAx>",
                    "<c:valAx>",
                    "<c:axPos val=\"b\"/>",
                    "<c:date1904 val=\"0\"/>",
                ],
            ),
            (
                "bar_clustered",
                vec![
                    "<c:barDir val=\"bar\"/>",
                    "<c:grouping val=\"clustered\"/>",
                    "<c:catAx>",
                    "<c:valAx>",
                    "<c:axPos val=\"l\"/>",
                    "<c:date1904 val=\"0\"/>",
                ],
            ),
            (
                "line",
                vec![
                    "<c:lineChart>",
                    "<c:grouping val=\"standard\"/>",
                    "<c:varyColors val=\"0\"/>",
                    "<c:marker val=\"1\"/>",
                    "<c:smooth val=\"0\"/>",
                    "<c:catAx>",
                    "<c:valAx>",
                    "<c:date1904 val=\"0\"/>",
                ],
            ),
            (
                "pie",
                vec![
                    "<c:pieChart>",
                    "<c:varyColors val=\"1\"/>",
                    // Pie carries NO axes and NO date1904 (python-pptx
                    // template, measured).
                    "<c:dispBlanksAs val=\"gap\"/>",
                ],
            ),
        ] {
            let spec = parse_chart_spec(wire).expect("wire maps");
            let xml = build_chart_part_xml(&spec, Some("T&R <t>"), &cats, &series, &fmt);
            let s = String::from_utf8_lossy(&xml).to_string();
            // Structural parse — the same parser the B4 reader uses.
            super::super::xml::parse_xml(&xml)
                .unwrap_or_else(|e| panic!("{wire}: generated chart XML does not parse: {e:?}"));
            for frag in &expect {
                assert!(s.contains(frag), "{wire}: missing {frag} in:\n{s}");
            }
            // Pie exclusions.
            if wire == "pie" {
                assert!(!s.contains("<c:catAx>"), "pie must carry no catAx");
                assert!(!s.contains("<c:valAx>"), "pie must carry no valAx");
                assert!(!s.contains("<c:date1904"), "pie must carry no date1904");
            }
            // Line-family series decorations (python-pptx template, measured):
            // the per-series `<c:marker><c:symbol val="none"/></c:marker>` is
            // what python-pptx's chart_type detection reads to map a lineChart
            // to XL_CHART_TYPE.LINE (not LINE_MARKERS); the per-series smooth
            // closes the ser (CT_LineSer order). Other families carry neither.
            if wire == "line" {
                assert!(
                    s.contains("<c:marker><c:symbol val=\"none\"/></c:marker>"),
                    "line: missing per-series marker in:\n{s}"
                );
                assert!(
                    s.contains("<c:smooth val=\"0\"/></c:ser>"),
                    "line: per-series smooth must close the ser in:\n{s}"
                );
            } else {
                assert!(
                    !s.contains("<c:marker><c:symbol"),
                    "{wire}: non-line families must not carry series markers"
                );
            }
            // Series + caches (both series, both names, all values).
            for frag in [
                "<c:v>Sales</c:v>",
                "<c:v>Costs</c:v>",
                "<c:v>Jan</c:v>",
                "<c:v>Mar</c:v>",
                "<c:v>1.5</c:v>",
                "<c:v>2.0</c:v>",
                "<c:v>22.0</c:v>",
                "<c:v>0.5</c:v>",
                "<c:v>100.0</c:v>",
                "<c:ptCount val=\"3\"/>",
                "<c:idx val=\"0\"/><c:order val=\"0\"/>",
                "<c:idx val=\"1\"/><c:order val=\"1\"/>",
                // Text escaping (title carries & and <).
                "T&amp;R &lt;t&gt;",
            ] {
                assert!(s.contains(frag), "{wire}: missing {frag} in:\n{s}");
            }
            // The formula references mirror python-pptx's Sheet1 layout.
            assert!(s.contains("<c:f>Sheet1!$B$1</c:f>"), "{wire}");
            assert!(s.contains("<c:f>Sheet1!$C$1</c:f>"), "{wire}");
            assert!(
                s.contains("<c:f>Sheet1!$A$2:$A$4</c:f>"),
                "{wire}: categories formula wrong in:\n{s}"
            );
            assert!(s.contains("<c:f>Sheet1!$B$2:$B$4</c:f>"), "{wire}");
            assert!(s.contains("<c:f>Sheet1!$C$2:$C$4</c:f>"), "{wire}");
        }
    }

    /// C7b: every one of the 32 supported wire names generates a part that
    /// (a) parses with the crate's XML parser and (b) carries the plot element
    /// + the read-back-critical decoration for its family. This is the
    /// generator-side half of the round-trip matrix (the python-pptx half is
    /// the pyoracle test).
    #[test]
    fn test_build_chart_part_xml_c7b_matrix() {
        let (cats, series) = chart_test_payload();
        let (xcats, xseries) = chart_xy_payload(false);
        let (bcats, bseries) = chart_xy_payload(true);
        let fmt = ChartFormat::default();
        // (wire, series-to-use, expected plot element, expected fragment)
        let cases: Vec<(&str, &str, &[&str])> = vec![
            (
                "column_stacked",
                "cat",
                &[
                    "<c:barChart>",
                    "<c:grouping val=\"stacked\"/>",
                    "<c:overlap val=\"100\"/>",
                ],
            ),
            (
                "column_stacked_100",
                "cat",
                &[
                    "<c:barChart>",
                    "<c:grouping val=\"percentStacked\"/>",
                    "<c:overlap val=\"100\"/>",
                ],
            ),
            (
                "bar_stacked",
                "cat",
                &["<c:barDir val=\"bar\"/>", "<c:grouping val=\"stacked\"/>"],
            ),
            (
                "bar_stacked_100",
                "cat",
                &[
                    "<c:barDir val=\"bar\"/>",
                    "<c:grouping val=\"percentStacked\"/>",
                ],
            ),
            (
                "area",
                "cat",
                &[
                    "<c:areaChart>",
                    "<c:grouping val=\"standard\"/>",
                    "<c:varyColors val=\"0\"/>",
                    "<c:catAx>",
                ],
            ),
            (
                "area_stacked",
                "cat",
                &["<c:areaChart>", "<c:grouping val=\"stacked\"/>"],
            ),
            (
                "area_stacked_100",
                "cat",
                &["<c:areaChart>", "<c:grouping val=\"percentStacked\"/>"],
            ),
            (
                "three_d_area",
                "cat",
                &["<c:area3DChart>", "<c:grouping val=\"standard\"/>"],
            ),
            (
                "three_d_area_stacked",
                "cat",
                &["<c:area3DChart>", "<c:grouping val=\"stacked\"/>"],
            ),
            (
                "three_d_area_stacked_100",
                "cat",
                &["<c:area3DChart>", "<c:grouping val=\"percentStacked\"/>"],
            ),
            (
                "line_markers",
                "cat",
                &["<c:lineChart>", "<c:grouping val=\"standard\"/>"],
            ),
            (
                "line_stacked",
                "cat",
                &[
                    "<c:lineChart>",
                    "<c:grouping val=\"stacked\"/>",
                    "<c:marker><c:symbol val=\"none\"/></c:marker>",
                ],
            ),
            (
                "line_markers_stacked",
                "cat",
                &["<c:lineChart>", "<c:grouping val=\"stacked\"/>"],
            ),
            (
                "line_stacked_100",
                "cat",
                &["<c:lineChart>", "<c:grouping val=\"percentStacked\"/>"],
            ),
            (
                "line_markers_stacked_100",
                "cat",
                &["<c:lineChart>", "<c:grouping val=\"percentStacked\"/>"],
            ),
            (
                "pie_exploded",
                "cat",
                &["<c:pieChart>", "<c:explosion val=\"25\"/>"],
            ),
            (
                "doughnut",
                "cat",
                &[
                    "<c:doughnutChart>",
                    "<c:firstSliceAng val=\"0\"/>",
                    "<c:holeSize val=\"50\"/>",
                ],
            ),
            (
                "doughnut_exploded",
                "cat",
                &[
                    "<c:doughnutChart>",
                    "<c:explosion val=\"25\"/>",
                    "<c:holeSize val=\"50\"/>",
                ],
            ),
            (
                "radar",
                "cat",
                &[
                    "<c:radarChart>",
                    "<c:radarStyle val=\"marker\"/>",
                    "<c:marker><c:symbol val=\"none\"/></c:marker>",
                ],
            ),
            (
                "radar_markers",
                "cat",
                &["<c:radarChart>", "<c:radarStyle val=\"marker\"/>"],
            ),
            (
                "radar_filled",
                "cat",
                &["<c:radarChart>", "<c:radarStyle val=\"filled\"/>"],
            ),
            (
                "xy_scatter",
                "xy",
                &[
                    "<c:scatterChart>",
                    "<c:scatterStyle val=\"lineMarker\"/>",
                    "<c:spPr><a:ln w=\"47625\"><a:noFill/></a:ln></c:spPr>",
                    "<c:xVal>",
                    "<c:yVal>",
                ],
            ),
            (
                "xy_scatter_lines",
                "xy",
                &[
                    "<c:scatterChart>",
                    "<c:scatterStyle val=\"lineMarker\"/>",
                    "<c:xVal>",
                ],
            ),
            (
                "xy_scatter_lines_no_markers",
                "xy",
                &[
                    "<c:scatterChart>",
                    "<c:marker><c:symbol val=\"none\"/></c:marker>",
                ],
            ),
            (
                "xy_scatter_smooth",
                "xy",
                &["<c:scatterChart>", "<c:scatterStyle val=\"smoothMarker\"/>"],
            ),
            (
                "xy_scatter_smooth_no_markers",
                "xy",
                &[
                    "<c:scatterChart>",
                    "<c:scatterStyle val=\"smoothMarker\"/>",
                    "<c:marker><c:symbol val=\"none\"/></c:marker>",
                ],
            ),
            (
                "bubble",
                "bubble",
                &[
                    "<c:bubbleChart>",
                    "<c:bubbleSize>",
                    "<c:bubble3D val=\"0\"/>",
                    "<c:invertIfNegative val=\"0\"/>",
                    "<c:bubbleScale val=\"100\"/>",
                ],
            ),
            (
                "bubble_three_d_effect",
                "bubble",
                &["<c:bubbleChart>", "<c:bubble3D val=\"1\"/>"],
            ),
        ];
        for (wire, kind, expect) in cases {
            let spec = parse_chart_spec(wire).unwrap_or_else(|| panic!("{wire} must parse"));
            let (c, ser) = match kind {
                "xy" => (&xcats, &xseries[..]),
                "bubble" => (&bcats, &bseries[..]),
                _ => (&cats, &series[..]),
            };
            let xml = build_chart_part_xml(&spec, None, c, ser, &fmt);
            let s = String::from_utf8_lossy(&xml).to_string();
            super::super::xml::parse_xml(&xml)
                .unwrap_or_else(|e| panic!("{wire}: generated chart XML does not parse: {e:?}"));
            for frag in expect {
                assert!(s.contains(frag), "{wire}: missing {frag} in:\n{s}");
            }
            // scatter/bubble carry two valAx and no catAx; date1904 absent.
            if matches!(spec.family, PlotFamily::Scatter | PlotFamily::Bubble) {
                assert!(
                    !s.contains("<c:catAx>"),
                    "{wire}: scatter/bubble must carry no catAx"
                );
                assert!(
                    !s.contains("<c:date1904"),
                    "{wire}: scatter/bubble must carry no date1904"
                );
                assert_eq!(
                    s.matches("<c:valAx>").count(),
                    2,
                    "{wire}: two valAx expected"
                );
            }
            // pie/doughnut carry no axes.
            if matches!(spec.family, PlotFamily::Pie | PlotFamily::Doughnut) {
                assert!(
                    !s.contains("<c:catAx>"),
                    "{wire}: pie/doughnut must carry no catAx"
                );
                assert!(
                    !s.contains("<c:valAx>"),
                    "{wire}: pie/doughnut must carry no valAx"
                );
            }
        }
    }

    /// C7b formatting: legend + axis titles render when requested; the
    /// per-series color renders as spPr/solidFill.
    #[test]
    fn test_build_chart_part_xml_c7b_formatting() {
        let (cats, mut series) = chart_test_payload();
        series[0].color = Some("E2483A".to_string());
        let fmt = ChartFormat {
            legend: Some(true),
            legend_position: Some("top"),
            category_axis_title: Some("Month"),
            value_axis_title: Some("Units"),
        };
        let spec = parse_chart_spec("column_clustered").unwrap();
        let xml = build_chart_part_xml(&spec, None, &cats, &series, &fmt);
        let s = String::from_utf8_lossy(&xml).to_string();
        assert!(
            s.contains(r#"<c:legend><c:legendPos val="t"/><c:overlay val="0"/></c:legend>"#),
            "{s}"
        );
        assert!(
            s.contains("<c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Month</a:t>"),
            "{s}"
        );
        assert!(s.contains("<a:srgbClr val=\"E2483A\"/>"), "{s}");
        // legend between plotArea and dispBlanksAs.
        let pa = s.find("</c:plotArea>").unwrap();
        let lg = s.find("<c:legend>").unwrap();
        let db = s.find("<c:dispBlanksAs").unwrap();
        assert!(pa < lg && lg < db, "legend order: {s}");
        // No legend when not requested.
        let fmt2 = ChartFormat::default();
        let xml2 = build_chart_part_xml(&spec, None, &cats, &series, &fmt2);
        assert!(!String::from_utf8_lossy(&xml2).contains("<c:legend>"));
    }

    /// No title → no `<c:title>` element, autoTitleDeleted stays (the
    /// generator never fabricates a title).
    #[test]
    fn test_build_chart_part_xml_no_title() {
        let (cats, series) = chart_test_payload();
        let spec = parse_chart_spec("column_clustered").unwrap();
        let xml = build_chart_part_xml(&spec, None, &cats, &series, &ChartFormat::default());
        let s = String::from_utf8_lossy(&xml);
        assert!(!s.contains("<c:title>"), "no title element expected: {s}");
        assert!(s.contains("<c:autoTitleDeleted val=\"0\"/>"));
    }

    /// The value formatter mirrors python-pptx's `str(float)` for the common
    /// cases (integral → ".0"); exponential padding is a documented deviation.
    #[test]
    fn test_fmt_chart_value() {
        assert_eq!(fmt_chart_value(22.0), "22.0");
        assert_eq!(fmt_chart_value(0.0), "0.0");
        assert_eq!(fmt_chart_value(-3.0), "-3.0");
        assert_eq!(fmt_chart_value(123456789.0), "123456789.0");
        assert_eq!(fmt_chart_value(1.5), "1.5");
        assert_eq!(fmt_chart_value(0.5), "0.5");
        assert_eq!(fmt_chart_value(3.25), "3.25");
        assert_eq!(fmt_chart_value(1e20), "1e20"); // Rust repr; python-pptx: "1e+20"
    }

    /// Excel column names for the inert `c:f` formulas (0→A … 25→Z, 26→AA).
    #[test]
    fn test_excel_col_name() {
        assert_eq!(excel_col_name(0), "A");
        assert_eq!(excel_col_name(1), "B");
        assert_eq!(excel_col_name(25), "Z");
        assert_eq!(excel_col_name(26), "AA");
        assert_eq!(excel_col_name(27), "AB");
        assert_eq!(excel_col_name(51), "AZ");
        assert_eq!(excel_col_name(52), "BA");
    }

    /// chart_type parsing is case-insensitive, maps the full C7b supported
    /// set, and refuses everything else (including the python-pptx-
    /// unreadable surface/stock/3D-bar/cone/cylinder/pyramid/of-pie members).
    #[test]
    fn test_chart_family_parse() {
        // C7a families still parse.
        assert_eq!(
            parse_chart_spec("column_clustered").unwrap().family,
            PlotFamily::Bar
        );
        assert_eq!(
            parse_chart_spec("  BAR_CLUSTERED ").unwrap().bar_dir,
            Some("bar")
        );
        assert_eq!(parse_chart_spec("Line").unwrap().family, PlotFamily::Line);
        assert_eq!(parse_chart_spec("pie").unwrap().family, PlotFamily::Pie);
        // C7b additions.
        assert_eq!(parse_chart_spec("area").unwrap().family, PlotFamily::Area);
        assert_eq!(
            parse_chart_spec("DOUGHNUT_EXPLODED").unwrap().ser_explosion,
            true
        );
        assert_eq!(
            parse_chart_spec("radar_filled").unwrap().radar_style,
            Some("filled")
        );
        assert_eq!(
            parse_chart_spec("xy_scatter").unwrap().family,
            PlotFamily::Scatter
        );
        assert_eq!(
            parse_chart_spec("bubble_three_d_effect").unwrap().bubble3d,
            Some(true)
        );
        assert_eq!(
            parse_chart_spec("three_d_area").unwrap().family,
            PlotFamily::Area3D
        );
        // The full supported set is exactly 32 names.
        let supported = [
            "column_clustered",
            "column_stacked",
            "column_stacked_100",
            "bar_clustered",
            "bar_stacked",
            "bar_stacked_100",
            "area",
            "area_stacked",
            "area_stacked_100",
            "line",
            "line_markers",
            "line_stacked",
            "line_markers_stacked",
            "line_stacked_100",
            "line_markers_stacked_100",
            "pie",
            "pie_exploded",
            "doughnut",
            "doughnut_exploded",
            "radar",
            "radar_markers",
            "radar_filled",
            "xy_scatter",
            "xy_scatter_lines",
            "xy_scatter_lines_no_markers",
            "xy_scatter_smooth",
            "xy_scatter_smooth_no_markers",
            "bubble",
            "bubble_three_d_effect",
            "three_d_area",
            "three_d_area_stacked",
            "three_d_area_stacked_100",
        ];
        assert_eq!(supported.len(), 32);
        for w in supported {
            assert!(parse_chart_spec(w).is_some(), "{w} must be supported");
        }
        // Refused: python-pptx cannot read these back (PlotFactory ValueError).
        for refused in [
            "surface",
            "surface_wireframe",
            "stock_hlc",
            "stock_ohlc",
            "three_d_bar_clustered",
            "three_d_column",
            "three_d_line",
            "three_d_pie",
            "cone_col",
            "cylinder_col",
            "pyramid_col",
            "bar_of_pie",
            "pie_of_pie",
        ] {
            assert!(
                parse_chart_spec(refused).is_none(),
                "{refused} must be refused"
            );
        }
        // Garbage refuses.
        assert!(parse_chart_spec("").is_none());
        assert!(parse_chart_spec("COLUMN-CLUSTERED").is_none());
        assert!(parse_chart_spec("area").is_some());
    }

    /// The graphicFrame: inline chart namespace on `<c:chart>`, the r:id
    /// attribute, the python-pptx "Chart {id-1}" name convention, and the
    /// CT_GraphicFrame child sequence.
    #[test]
    fn test_build_chart_graphic_frame() {
        let gf = build_chart_graphic_frame(4, "rId7", 914400, 914400, 5486400, 3200400);
        let s = String::from_utf8_lossy(&gf.to_bytes()).to_string();
        assert!(s.contains("<p:graphicFrame>"), "{s}");
        assert!(s.contains(r#"id="4""#), "{s}");
        assert!(s.contains(r#"name="Chart 3""#), "python-pptx naming: {s}");
        assert!(s.contains(r#"<a:graphicFrameLocks noGrp="1"/>"#), "{s}");
        assert!(
            s.contains(r#"uri="http://schemas.openxmlformats.org/drawingml/2006/chart""#),
            "{s}"
        );
        assert!(
            s.contains(r#"<c:chart xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" r:id="rId7"/>"#),
            "inline-namespaced chart ref: {s}"
        );
        assert!(s.contains(r#"<a:off x="914400" y="914400"/>"#), "{s}");
        assert!(s.contains(r#"<a:ext cx="5486400" cy="3200400"/>"#), "{s}");
        // Child sequence: nvGraphicFramePr, xfrm, graphic.
        let nv = s.find("<p:nvGraphicFramePr>").unwrap();
        let xfrm = s.find("<p:xfrm>").unwrap();
        let graphic = s.find("<a:graphic>").unwrap();
        assert!(nv < xfrm && xfrm < graphic, "CT_GraphicFrame order: {s}");
    }

    /// test_pptx_write_empty_ops.
    #[test]
    fn test_pptx_write_empty_ops() {
        let pres_xml = pptx::build_presentation_xml(1);
        let slide_xml = pptx::build_slide_with_text(&["Content"]);
        let layout_xml = pptx::build_layout_xml("Title Slide", "title");
        let master_xml = pptx::build_master_xml("Office Theme");

        let pkg = pptx::build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);
        let package = super::super::opc::parse_opc(&pkg).expect("should parse pptx");
        let writer = PptxPatchWriter::new(&package, Vec::new());
        let result = writer.write();
        assert!(result.is_ok());
    }
}
