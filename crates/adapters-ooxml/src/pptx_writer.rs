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
use super::pptx::{REL_NOTES, REL_SLIDE};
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
const REL_TYPE_IMAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_TYPE_NOTES_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster";
/// EMU per point (ECMA-376: 1pt = 12700 EMU).
const EMU_PER_PT: f64 = 12700.0;
/// Change units of rotation per degree (CT_Transform2D/@rot).
const CDEG_PER_DEG: f64 = 60000.0;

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
    /// new part uri → (content type, data).
    new_parts: BTreeMap<String, (String, Vec<u8>)>,
    /// [Content_Types].xml overrides to add: (PartName, ContentType).
    ct_add: Vec<(String, String)>,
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

/// Serialize a part's relationships: all originals plus `adds` — originals
/// are NEVER dropped (rels-append doctrine).
fn build_rels_content(package: &OpcPackage, src: &str, adds: &[RelsEntry]) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(XML_PROLOG);
    out.push_str(&format!("<Relationships xmlns=\"{}\">", RELS_NS));
    let existing = package.relationships.get(src).cloned().unwrap_or_default();
    for r in existing.iter() {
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

        // 5b. Relationships: append entries, preserving all originals.
        let rel_sources: BTreeSet<String> = ctx.rels_add.keys().cloned().collect();
        for src in rel_sources {
            let rels_uri = rels_path_for(&src);
            let bytes = build_rels_content(
                self.package,
                &src,
                ctx.rels_add.get(&src).map(|v| v.as_slice()).unwrap_or(&[]),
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

        // 5d. [Content_Types].xml — surgical Override add.
        if !ctx.ct_add.is_empty() {
            match self.edit_content_types(&ctx.ct_add) {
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
        } else if let Some(rel) = sid.strip_prefix("slides/") {
            format!("ppt/{}", rel)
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
                | PatchOp::SetSlideNotes { .. } => {}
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
                | PatchOp::RemoveTable { .. } => {
                    // DOCX/XLSX-specific ops — not applicable to pptx.
                }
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

    /// Surgical Override add in [Content_Types].xml.
    fn edit_content_types(&self, adds: &[(String, String)]) -> Option<Vec<u8>> {
        let part = self
            .package
            .parts
            .iter()
            .find(|p| p.uri == "[Content_Types].xml")?;
        let mut doc = parse_xml(&part.data).ok()?;
        if let XmlNode::Element { children, .. } = &mut doc.root {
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
