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
use gp_core::patch::PatchOp;
use std::collections::{BTreeMap, BTreeSet};

use super::opc::OpcPackage;
use super::pptx::{REL_LAYOUT, REL_NOTES, REL_SLIDE};
use super::span_mut::{apply_span_mutations, set_attr, MutationKind, SpanMutation};
use super::writer::{PartMutation, SurgicalWriter};
use super::xml::{
    escape_xml_attr, escape_xml_text, parse_xml, ByteSpan, TagName, XmlDocument, XmlNode,
};

// ===========================================================================
// Constants
// ===========================================================================

const XML_PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const RELS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
const NOTES_SLIDE_CT: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml";
/// Content type of a slide part (W5: CT override for added/duplicated slides).
const SLIDE_CT: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
/// The presentation part URI (W5 lifecycle ops edit its sldIdLst).
const PRESENTATION_URI: &str = "ppt/presentation.xml";
const REL_TYPE_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_TYPE_NOTES_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster";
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
fn build_notes_slide_bytes(notes: &str) -> Vec<u8> {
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
        let slide_order = self.build_slide_order();

        // 2. Route span-based ops (ReplaceText / Insert / Delete / Track*).
        let mutations_by_part = match self.route_ops(&parts) {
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
        // Presentation is loaded lazily and only when an op references an
        // `id-…` element id (IR-id → slide/shape ordinal resolution).
        let mut ctx = PkgCtx::default();
        let mut notes_docs: BTreeMap<String, XmlDocument> = BTreeMap::new();
        // Batch-shared ppt/presentation.xml (W5 lifecycle ops): the first
        // lifecycle op parses it, later ops mutate the same DOM, and step 5
        // re-serializes it once (empty map ⇒ zero-patch byte identity).
        let mut pres_docs: BTreeMap<String, XmlDocument> = BTreeMap::new();
        let ir_pres = self.load_ir_presentation();

        for op in &self.ops {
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
                _ => Ok(None),
            };
            match outcome {
                Ok(Some(id)) => changed_element_ids.push(id),
                Ok(None) => {}
                Err(d) => diags.push(d),
            }
        }
        diags.extend(ctx.info.drain(..));

        if diags.iter().any(|d| d.severity == Severity::Error) {
            return Err(diags);
        }

        // 5. Build the PartMutation map. Only re-serialize parts that are
        // dirty; untouched parts pass through byte-identical (zero-patch).
        let mut mutations: BTreeMap<String, PartMutation> = BTreeMap::new();
        for (uri, doc) in parts.iter_mut() {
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

    /// Load the Presentation IR (the same bytes `inspect` consumes) — only
    /// when some op references an `id-…` element id, to reverse-map IR ids to
    /// slide ordinals / shape ordinals.
    fn load_ir_presentation(&self) -> Option<Presentation> {
        let needs_ir = self.ops.iter().any(|op| {
            let (slide_id, shape_id): (&str, Option<&str>) = match op {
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
                _ => ("", None),
            };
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
    ///  * decimal → 0-based ordinal into the `sldIdLst`-ordered slide list;
    ///    out of range falls back to the `slideN.xml` part name (so "1" hits
    ///    `slide1.xml` in a single-slide deck);
    ///  * `slideN` → `ppt/slides/slideN.xml` when that part exists;
    ///  * `ppt/slides/slideN.xml` (full part URI);
    ///  * `id-…` → the deck's IR `slide:N` element id, or any shape IR id
    ///    belonging to the slide.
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
                if let Some(i) = Self::ir_slide_index(pres, sid) {
                    if let Some(uri) = order.get(i) {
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
                        if let Some(uri) = order.get(i) {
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
                return Ok(uri.clone());
            }
            // Out-of-range ordinal: fall back to the positional part name.
            let candidate = format!("ppt/slides/slide{}.xml", n);
            if self.package.parts.iter().any(|p| p.uri == candidate) {
                return Ok(candidate);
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
    // W5: slide lifecycle ops (PptxAddSlide / PptxDeleteSlide /
    // PptxDuplicateSlide / PptxMoveSlide) — package-level surgery: sldIdLst
    // edits on ppt/presentation.xml, OPC rels, part add/remove, and
    // [Content_Types].xml overrides.
    //
    // Ordering semantics (shared): `slide_order` (build_slide_order) is
    // computed ONCE per write() against the ORIGINAL package, so ordinals and
    // part-URI targets inside one op batch always refer to the original deck
    // (deleting/adding never shifts another op's resolution). Ops compose
    // through the batch-shared `pres_docs` document: the first lifecycle op
    // parses ppt/presentation.xml, later ops mutate the same DOM.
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
    /// `slide_uri` — normally exactly one.
    fn slide_rel_ids(&self, slide_uri: &str) -> Vec<String> {
        self.package
            .relationships
            .get(PRESENTATION_URI)
            .into_iter()
            .flatten()
            .filter(|r| r.relationship_type == REL_SLIDE && !r.is_external())
            .filter(|r| resolve_part_uri(PRESENTATION_URI, &r.target) == slide_uri)
            .map(|r| r.id.clone())
            .collect()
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
    /// batch count as remaining — a duplicate op sharing the media keeps it).
    /// An Override is ct_removed only when one exists (Defaults cover image
    /// extensions). Refuses with OOX-E-058 when the slide is the deck's only
    /// sldIdLst entry (zero-slide packages are invalid — OOX-E-025); an
    /// unwired (orphan) slide part deletes without touching sldIdLst.
    fn op_pptx_delete_slide(
        &self,
        slide_id: &str,
        order: &[String],
        ir: Option<&Presentation>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut PkgCtx,
    ) -> Result<String, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "PptxDeleteSlide")?;

        let pres = self.lifecycle_presentation(pres_docs)?;
        let lst = Self::sld_id_lst_mut(pres)
            .ok_or_else(|| presentation_unusable("has no <p:sldIdLst>"))?;

        // The presentation rel ids pointing at this slide (normally exactly one).
        let rel_ids = self.slide_rel_ids(&slide_uri);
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
            ctx.rels_remove
                .entry(PRESENTATION_URI.to_string())
                .or_default()
                .extend(rel_ids.iter().cloned());
        }

        // (2)+(3) Slide part + CT override (the slide's `_rels` sibling is
        // dropped by write() step 5d).
        ctx.remove_parts.insert(slide_uri.clone());
        ctx.ct_remove.push(format!("/{}", slide_uri));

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
    fn op_pptx_move_slide(
        &self,
        slide_id: &str,
        position: usize,
        order: &[String],
        ir: Option<&Presentation>,
        pres_docs: &mut BTreeMap<String, XmlDocument>,
    ) -> Result<String, Diagnostic> {
        let slide_uri = self.resolve_slide(slide_id, order, ir, "PptxMoveSlide")?;
        let rel_ids = self.slide_rel_ids(&slide_uri);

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

    /// Drop a media part (package part or batch-queued) when no REMAINING part
    /// references it — the PptxDeleteSlide media-cascade doctrine, reused by
    /// PptxDeleteShape.
    fn cascade_media_part(&self, media_uri: &str, ctx: &mut PkgCtx) {
        if self.package.parts.iter().any(|p| p.uri == media_uri) {
            if self.media_still_referenced(media_uri, ctx) {
                return;
            }
            ctx.remove_parts.insert(media_uri.to_string());
            // Only drop an Override — a Default-covered extension stays.
            if self.package.content_types.contains_key(media_uri) {
                ctx.ct_remove.push(format!("/{}", media_uri));
            }
        } else if ctx.new_parts.contains_key(media_uri) {
            if self.media_still_referenced(media_uri, ctx) {
                return;
            }
            dequeue_batch_part(ctx, media_uri);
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
                self.cascade_media_part(&media_uri, ctx);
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
                    self.cascade_media_part(&media_uri, ctx);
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

    // -----------------------------------------------------------------------
    // Legacy span-mutation route (ReplaceText / Insert / Delete / Track*)
    // -----------------------------------------------------------------------

    /// Route span-based patch ops to span mutations. Structural PPTX ops are
    /// handled by the DOM pass in `write()`; DOCX/XLSX ops are skipped.
    fn route_ops(
        &self,
        parts: &BTreeMap<String, XmlDocument>,
    ) -> Result<BTreeMap<String, Vec<SpanMutation>>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut mutations_by_part: BTreeMap<String, Vec<SpanMutation>> = BTreeMap::new();

        for op in &self.ops {
            match op {
                PatchOp::ReplaceText { elem, old: _, new } => {
                    match self.route_replace_text(elem, new, parts, &mut mutations_by_part) {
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
                PatchOp::Delete { elem } => {
                    match self.route_delete(elem, parts, &mut mutations_by_part) {
                        Ok(_) => {}
                        Err(e) => diags.extend(e),
                    }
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
                    // Spreadsheet operation — not applicable to pptx.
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
                | PatchOp::PptxSetPictureCrop { .. } => {}
                PatchOp::SetStyle { .. }
                | PatchOp::AssignStyle { .. }
                | PatchOp::AddHyperlink { .. }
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
                    // DOCX/XLSX-specific ops — not applicable to pptx.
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
                | PatchOp::DocxSetListProps { .. }
                | PatchOp::DocxSetStyleExt { .. }
                | PatchOp::DocxSetCellProps { .. } => {}
            }
        }

        if !diags.is_empty() {
            return Err(diags);
        }

        Ok(mutations_by_part)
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
        Ok(())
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
        Ok(())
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
        Ok(())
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
        Ok(())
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
        Ok(())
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
