// SPDX-License-Identifier: MIT OR Apache-2.0
//! Span-based mutation primitives for XML documents.
//!
//! Provides right-to-left span mutations with pre-verification: every mutation
//! re-verifies that the span's content still matches the source bytes before
//! applying. Stale-span input is rejected with the `OOX-E-002` diagnostic code.

#![allow(clippy::all)]
#![allow(unused_variables)]
#![allow(unused_mut)]

use gp_core::diagnostics::Diagnostic;
use gp_core::diagnostics::Severity;
use std::collections::BTreeMap;

use crate::xml::ByteSpan;
use crate::xml::{escape_xml_attr, escape_xml_text, parse_xml, TagName, XmlDocument, XmlNode};

// ---------------------------------------------------------------------------
// Mutation types
// ---------------------------------------------------------------------------

/// Build a `w:`-prefixed tag name (WordprocessingML namespace prefix).
pub(crate) fn wtag(local: &str) -> TagName {
    TagName {
        prefix: Some("w".into()),
        local_name: local.into(),
        namespace_uri: None,
    }
}

/// Insert/replace an attribute by its qualified name, tolerating both TagName
/// shapes the DOM can hold (the parser stores `w:val` unsplit with
/// `prefix: None`; writers may build `prefix: Some("w")` + `local: "val"`).
/// Without this, inserting one shape next to the other serialized a start tag
/// with a redefined attribute (xmllint: "Attribute w:val redefined").
pub(crate) fn set_attr(
    attrs: &mut std::collections::BTreeMap<TagName, String>,
    qname: &str,
    val: String,
) {
    if let Some(existing) = attrs.keys().find(|k| k.qname() == qname).cloned() {
        attrs.remove(&existing);
    }
    attrs.insert(TagName::local(qname), val);
}

/// WordprocessingML namespace URI (used when a synthesized element must declare
/// its own prefixes so the output stays well-formed).
pub(crate) const W_NS_URI: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
/// Relationships namespace URI (`r:`).
pub(crate) const R_NS_URI: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// A span-based mutation with pre-verification.
#[derive(Debug, Clone)]
pub struct SpanMutation {
    pub span: ByteSpan,
    pub kind: MutationKind,
}

/// The kind of mutation to apply at a given span.
#[derive(Debug, Clone)]
pub enum MutationKind {
    ReplaceText(String),
    /// Set the *text content* of an element (its first `w:t`/text child), blanking
    /// any further text children in the same subtree.  Creates a run/text child
    /// when the target is an empty `w:p`/`w:r`; any other carrier-less element
    /// refuses OOX-E-100 (the Wave G corruption guard — see `apply_element_text`).
    /// Injected text is XML-escaped.
    SetElementText {
        text: String,
    },
    /// Replace text in a table cell while preserving the first run's formatting.
    /// When `blank_subsequent` is true, subsequent text nodes in the cell's first
    /// paragraph are cleared — mirrors the skill's run-rewrite pattern where
    /// `cell.text = …` destroys formatting.
    ReplaceTextPreserving {
        new_text: String,
        blank_subsequent: bool,
    },
    InsertNode(XmlNode),
    /// Insert multiple children at a specific position within a parent element.
    /// `after_idx` is the 0-based index after which to insert (use 0 for prepend).
    InsertChildren {
        nodes: Vec<XmlNode>,
        after_idx: usize,
    },
    DeleteNode,
    SetAttribute {
        name: TagName,
        value: String,
    },
    /// Wrap the target node in a `w:del` revision element. `author`/`timestamp`
    /// come from the `TrackDelete` op (A9 / audit V10); an empty timestamp
    /// falls back to the current UTC ISO-8601 time.
    WrapDelete {
        author: String,
        timestamp: String,
    },
    /// Assign a style attribute to a paragraph/run element's properties node.
    SetStyleAttr(String),
    /// Set run properties (`w:rPr`) on a run element.  The payload is the
    /// canonical [`gp_core::patch::RunProperties`] (G6 extended it with the
    /// strike/highlight/vertAlign/smallCaps groups; B1 completed the
    /// python-docx 1.2.0 `Font` surface — 27/27 data props); value fields
    /// were validated pre-route (`validate_run_props` — OOX-E-102), so the
    /// writer never sees an unknown highlight/vertAlign/underline value or
    /// a non-hex color.
    SetRunProps(gp_core::patch::RunProperties),
    /// Add a hyperlink to a paragraph/run element.
    AddHyperlink {
        target: String,
        tooltip: Option<String>,
        /// The relationship ID to use (e.g. "rId1").
        /// If None, a placeholder will be generated.
        r_id: Option<String>,
    },
}

/// Result of applying mutations.
#[derive(Debug, Clone)]
pub struct SpanMutationResult {
    pub document: XmlDocument,
    pub changed_spans: Vec<ByteSpan>,
    pub byte_diff: i64,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn node_span(node: &XmlNode) -> &ByteSpan {
    match node {
        XmlNode::Element { span, .. }
        | XmlNode::Text { span, .. }
        | XmlNode::ProcessingInstruction { span, .. }
        | XmlNode::Comment { span, .. }
        | XmlNode::CData { span, .. } => span,
    }
}

fn find_node_by_span<'a>(node: &'a XmlNode, span: &ByteSpan) -> Option<&'a XmlNode> {
    let ns = node_span(node);
    if ns.offset == span.offset && ns.length == span.length {
        return Some(node);
    }
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let Some(found) = find_node_by_span(child, span) {
                return Some(found);
            }
        }
    }
    None
}

/// Check if an element name matches (handles namespace-qualified names).
fn is_word_elem(name: &TagName, local: &str) -> bool {
    name.local_name == local
}

/// Recursively find the first w:tc (table cell) element in an XmlNode tree.
pub fn find_first_cell(node: &XmlNode) -> Option<&XmlNode> {
    match node {
        XmlNode::Element { name, children, .. } => {
            if is_word_elem(name, "tc") {
                return Some(node);
            }
            for child in children {
                if let Some(found) = find_first_cell(child) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Recursively find the first w:p (paragraph) element in children.
#[allow(dead_code)]
fn find_first_paragraph(children: &[XmlNode]) -> Option<&XmlNode> {
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_word_elem(name, "p") {
                return Some(child);
            }
            if let Some(found) = find_first_paragraph(gc) {
                return Some(found);
            }
        }
    }
    None
}

/// Find the first w:r (run) element in a list of children.
#[allow(dead_code)]
fn find_first_run(children: &[XmlNode]) -> Option<&XmlNode> {
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            if is_word_elem(name, "r") {
                return Some(child);
            }
        }
    }
    None
}

/// Find the first w:t (text) element in a list of children.
#[allow(dead_code)]
fn find_first_text_node(children: &[XmlNode]) -> Option<&XmlNode> {
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            if is_word_elem(name, "t") {
                return Some(child);
            }
        }
    }
    None
}

/// Recursively walk a cell's children and replace the first w:t text content
fn replace_first_cell_text_preserving(
    children: &mut [XmlNode],
    new_text: String,
    found: &mut bool,
) {
    if *found {
        return;
    }
    for child in children.iter_mut() {
        if *found {
            return;
        }
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            match name.local_name.as_str() {
                "rPr" | "tcPr" => {}
                "p" | "r" | "tc" => {
                    replace_first_cell_text_preserving(gc, new_text.clone(), found);
                }
                "t" => {
                    if let XmlNode::Element { children: tc, .. } = child {
                        if let Some(XmlNode::Text { text, span }) = tc.get_mut(0) {
                            *text = new_text.clone();
                            *span = ByteSpan {
                                offset: span.offset,
                                length: new_text.len(),
                            };
                            *found = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Blank all text nodes after the first one in the cell's paragraph runs.
fn blank_remaining_texts(children: &mut [XmlNode]) {
    for child in children.iter_mut() {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_word_elem(name, "p") {
                let mut first_found = false;
                for run in gc.iter_mut() {
                    if let XmlNode::Element {
                        name, children: rc, ..
                    } = run
                    {
                        if is_word_elem(name, "r") {
                            for node in rc.iter_mut() {
                                if let XmlNode::Element {
                                    name: tname,
                                    children: tc,
                                    ..
                                } = node
                                {
                                    if is_word_elem(tname, "t") {
                                        if first_found {
                                            if let Some(XmlNode::Text { text, .. }) = tc.first_mut()
                                            {
                                                *text = String::new();
                                            }
                                        } else {
                                            first_found = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Text-content helpers (escaping-aware)
// ---------------------------------------------------------------------------

/// Set the first `w:t`/text child under `node` to `escaped_text` and blank every
/// further text child in the same subtree. Returns true when a text carrier was
/// found (i.e. nothing needs to be created).
fn set_first_text_in_subtree(node: &mut XmlNode, escaped_text: &str, found: &mut bool) -> bool {
    match node {
        XmlNode::Text { text, span } => {
            if !*found {
                *text = escaped_text.to_string();
                *span = ByteSpan {
                    offset: span.offset,
                    length: escaped_text.len(),
                };
                *found = true;
            } else if !text.is_empty() {
                *text = String::new();
                *span = ByteSpan {
                    offset: span.offset,
                    length: 0,
                };
            }
            true
        }
        XmlNode::Element { name, children, .. } => {
            // Skip property containers — they never carry display text.
            if matches!(name.local_name.as_str(), "rPr" | "pPr" | "tcPr" | "sectPr") {
                return false;
            }
            if name.local_name == "t" {
                // A w:t element: its text lives in a Text child (create one if absent).
                if children.iter().any(|c| matches!(c, XmlNode::Text { .. })) {
                    let _ = set_first_text_in_subtrees(children, escaped_text, found);
                } else {
                    children.push(XmlNode::Text {
                        text: String::new(),
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    });
                    let _ = set_first_text_in_subtrees(children, escaped_text, found);
                }
                true
            } else {
                set_first_text_in_subtrees(children, escaped_text, found)
            }
        }
        _ => false,
    }
}

fn set_first_text_in_subtrees(
    children: &mut [XmlNode],
    escaped_text: &str,
    found: &mut bool,
) -> bool {
    let mut any = false;
    for child in children.iter_mut() {
        if set_first_text_in_subtree(child, escaped_text, found) {
            any = true;
        }
    }
    any
}

/// Build a `<w:t xml:space="preserve">escaped</w:t>` node.
fn make_text_element(escaped_text: &str) -> XmlNode {
    let mut attrs = BTreeMap::new();
    attrs.insert(
        TagName {
            prefix: Some("xml".into()),
            local_name: "space".into(),
            namespace_uri: None,
        },
        "preserve".to_string(),
    );
    XmlNode::Element {
        name: wtag("t"),
        attributes: attrs,
        namespaces: vec![],
        children: vec![XmlNode::Text {
            text: escaped_text.to_string(),
            span: ByteSpan {
                offset: 0,
                length: escaped_text.len(),
            },
        }],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Build a `<w:r><w:t xml:space="preserve">escaped</w:t></w:r>` node.
fn make_run_with_text(escaped_text: &str) -> XmlNode {
    XmlNode::Element {
        name: wtag("r"),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![make_text_element(escaped_text)],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Refresh an element's span length from its re-serialized size.
fn refresh_span(node: &mut XmlNode) {
    let len = node.to_bytes().len();
    let offset = {
        let s = match node {
            XmlNode::Element { span, .. }
            | XmlNode::Text { span, .. }
            | XmlNode::Comment { span, .. }
            | XmlNode::CData { span, .. }
            | XmlNode::ProcessingInstruction { span, .. } => span,
        };
        s.offset
    };
    match node {
        XmlNode::Element { span, .. }
        | XmlNode::Text { span, .. }
        | XmlNode::Comment { span, .. }
        | XmlNode::CData { span, .. }
        | XmlNode::ProcessingInstruction { span, .. } => {
            *span = ByteSpan {
                offset,
                length: len,
            };
        }
    }
}

/// Rewrite an element's text content. `escaped` must already be XML-escaped.
///
/// The first text carrier in the subtree receives the new text, every further
/// text carrier in the subtree is blanked.  When the element carries no text
/// at all, the legitimate run-creation branches handle the empty text
/// containers (`w:p` gets a fresh `w:r`, `w:r` a fresh `w:t` — an empty
/// paragraph/run text set must keep working); ANY OTHER element refuses with
/// OOX-E-100.  The pre-G5 fallback injected a RAW text child at the element
/// level for everything else (schema-invalid — e.g.
/// `<w:commentRangeStart>text</w:commentRangeStart>`, `<p:sp>ALPHA</p:sp>` —
/// and invisible to reader round-trips, so the corruption slipped past load
/// checks); Wave G removed that class at this single chokepoint, which covers
/// every route (docx/pptx/xlsx span mutations) at once.
fn apply_element_text(
    node: &mut XmlNode,
    escaped: &str,
    old_span: ByteSpan,
) -> Result<ByteSpan, Diagnostic> {
    match node {
        XmlNode::Element { name, children, .. } => {
            let mut found = false;
            set_first_text_in_subtrees(children, escaped, &mut found);
            if !found {
                let new_child = match name.local_name.as_str() {
                    "p" => make_run_with_text(escaped),
                    "r" => make_text_element(escaped),
                    _ => {
                        return Err(Diagnostic::new(
                            "OOX-E-100",
                            Severity::Error,
                            format!(
                                "Element '{}' has no text carrier; refusing a corrupting raw-text injection",
                                name.qname()
                            ),
                        ))
                    }
                };
                children.push(new_child);
            }
            refresh_span(node);
            let _ = old_span;
            Ok(node_span(node).clone())
        }
        _ => Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "apply_element_text on non-Element node".to_string(),
        )),
    }
}

// ---------------------------------------------------------------------------
// public API
// ---------------------------------------------------------------------------

/// Find the XML node at a given byte span.
pub fn find_node_at_span<'a>(
    document: &'a XmlDocument,
    span: &'a ByteSpan,
) -> Result<&'a XmlNode, Diagnostic> {
    find_node_by_span(&document.root, span).ok_or_else(|| {
        Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!(
                "No node found at span offset={} length={}",
                span.offset, span.length
            ),
        )
    })
}

fn xml_bytes_equivalent(a: &[u8], b: &[u8]) -> bool {
    if a == b {
        return true;
    }
    match (parse_xml(a), parse_xml(b)) {
        (Ok(da), Ok(db)) => da.root.to_bytes() == db.root.to_bytes(),
        _ => false,
    }
}

/// Verify that a span's content matches the source bytes.
pub fn verify_span(document: &XmlDocument, span: &ByteSpan) -> Result<(), Diagnostic> {
    let node = find_node_by_span(&document.root, span).ok_or_else(|| {
        Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!(
                "No node found at span offset={} length={}",
                span.offset, span.length
            ),
        )
    })?;

    let node_bytes = node.to_bytes();
    let source = document.source();
    let end = span.offset + span.length;
    if end > source.len() {
        return Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!(
                "Span offset={}+length={} exceeds source length={}",
                span.offset,
                span.length,
                source.len()
            ),
        ));
    }
    let actual_bytes = &source[span.offset..end];
    if !xml_bytes_equivalent(&node_bytes, actual_bytes) {
        return Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!(
                "Span at offset={} is stale: node content does not match source bytes",
                span.offset
            ),
        ));
    }
    Ok(())
}

/// Assign a style to a paragraph (`w:p` → `w:pPr/w:pStyle`) or run (`w:r` →
/// `w:rPr/w:rStyle`).
///
/// Per the WordprocessingML schema the properties element must be the **first**
/// child of its parent and the style element must be the **first** child of the
/// properties element, so both are inserted at index 0 rather than appended.
fn apply_style_attr(node: &mut XmlNode, style_id: &str) -> Result<ByteSpan, Diagnostic> {
    match node {
        XmlNode::Element { name, children, .. } => {
            let (pr_tag, style_tag) = match name.local_name.as_str() {
                "r" => ("rPr", "rStyle"),
                _ => ("pPr", "pStyle"),
            };
            let escaped_id = crate::xml::escape_xml_attr(style_id);

            let pr_idx = children.iter().position(
                |c| matches!(c, XmlNode::Element { name: n, .. } if is_word_elem(n, pr_tag)),
            );

            let pr_pos = match pr_idx {
                Some(i) => {
                    // The properties element must come first.
                    if i != 0 {
                        let pr = children.remove(i);
                        children.insert(0, pr);
                    }
                    0
                }
                None => {
                    let pr = XmlNode::Element {
                        name: wtag(pr_tag),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    };
                    children.insert(0, pr);
                    0
                }
            };

            if let XmlNode::Element {
                children: pr_children,
                ..
            } = &mut children[pr_pos]
            {
                let style_idx = pr_children.iter().position(
                    |c| matches!(c, XmlNode::Element { name: n, .. } if is_word_elem(n, style_tag)),
                );
                match style_idx {
                    Some(i) => {
                        if i != 0 {
                            let st = pr_children.remove(i);
                            pr_children.insert(0, st);
                        }
                        if let XmlNode::Element { attributes, .. } = &mut pr_children[0] {
                            set_attr(attributes, "w:val", escaped_id.clone());
                        }
                    }
                    None => {
                        let mut a = BTreeMap::new();
                        a.insert(wtag("val"), escaped_id.clone());
                        pr_children.insert(
                            0,
                            XmlNode::Element {
                                name: wtag(style_tag),
                                attributes: a,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                    }
                }
            }
            refresh_span(node);
            Ok(node_span(node).clone())
        }
        _ => Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "Cannot SetStyleAttr on non-Element node".to_string(),
        )),
    }
}

/// Remove an attribute by its qualified name, tolerating both TagName
/// shapes the DOM can hold (the mirror of [`set_attr`] — used by the B1
/// tri-state `Some(true)` upsert, which strips an existing `w:val="0"` to
/// match python-docx's True rewrite `<w:caps w:val="0"/> → <w:caps/>`).
fn remove_attr(attrs: &mut std::collections::BTreeMap<TagName, String>, qname: &str) {
    if let Some(existing) = attrs.keys().find(|k| k.qname() == qname).cloned() {
        attrs.remove(&existing);
    }
}

/// Upsert a value-carrying `w:rPr` child: replace an existing `w:val` in
/// place (the rFonts/sz pattern) or insert the element at its
/// `CT_RPR_CHILD_ORDER` slot.  Used by the B1 `underline`/`color` fields
/// (the G6 `highlight`/`vertAlign` loop keeps its inline form).
fn upsert_rpr_value(pr_children: &mut Vec<XmlNode>, local: &str, val: &str) {
    let esc = escape_xml_attr(val);
    if let Some(existing) = pr_children
        .iter_mut()
        .find(|c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n, local)))
    {
        if let XmlNode::Element { attributes, .. } = existing {
            set_attr(attributes, "w:val", esc);
        }
    } else {
        let mut a = BTreeMap::new();
        a.insert(wtag("val"), esc);
        insert_in_rpr_order(
            pr_children,
            &XmlNode::Element {
                name: wtag(local),
                attributes: a,
                namespaces: vec![],
                children: vec![],
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            },
        );
    }
}

/// Relative order of `w:rPr` children per the CT_RPr sequence — the crate's
/// single order table lives in `docx_writer::CT_RPR_CHILD_ORDER` (shared
/// with the C1 `set_style_ext` schema-ordered upsert, so the two routes can
/// never drift apart).  G6 (D4): this replaces the old hand-rolled rank
/// match in this module — the shared table adds the previously-missing
/// `highlight` (and the other CT_RPrBase neighbours), so a `w:highlight`
/// written beside a `w:u` / `w:vertAlign` lands in schema position instead
/// of trailing the rPr.
fn rpr_rank(local_name: &str) -> usize {
    crate::docx_writer::CT_RPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local_name)
        .unwrap_or(usize::MAX)
}

/// Insert `child` into `children` respecting the CT_RPr child order.
fn insert_in_rpr_order(children: &mut Vec<XmlNode>, child: &XmlNode) {
    let rank = match child {
        XmlNode::Element { name, .. } => rpr_rank(&name.local_name),
        _ => 30,
    };
    let pos = children
        .iter()
        .position(|c| match c {
            XmlNode::Element { name, .. } => rpr_rank(&name.local_name) > rank,
            _ => false,
        })
        .unwrap_or(children.len());
    children.insert(pos, child.clone());
}

/// Set direct run formatting on a run element by creating/updating its `w:rPr`
/// (always the first child of `w:r`).  G6 (D4) extends the original four
/// groups (bold/italic/font/size — set-only semantics preserved) with
/// `strike`/`smallCaps` (set-only on/off elements, the `b`/`i` pattern) and
/// `highlight`/`vertAlign` (value-carrying elements, upserted in place like
/// `rFonts`/`sz`).  B1 (workplan 2026-12-30) completes the python-docx
/// 1.2.0 `Font` surface (27/27 data props — the mapping table lives on
/// `gp_core::patch::RunProperties`): tri-state boolean switches
/// (`caps`/`dstrike`/`shadow`/`outline`/`emboss`/`imprint`/`vanish`/
/// `webHidden`/`cs`/`bCs`/`iCs`/`oMath`/`noProof`/`rtl`/`snapToGrid`/
/// `specVanish` — `Some(true)` bare element, `Some(false)` `w:val="0"`,
/// the python-docx `_set_bool_prop` wire form) plus `underline`/`color`
/// value upserts.  Every insert lands at its `CT_RPR_CHILD_ORDER` slot.
fn apply_run_props(
    node: &mut XmlNode,
    props: &gp_core::patch::RunProperties,
) -> Result<ByteSpan, Diagnostic> {
    match node {
        XmlNode::Element { children, .. } => {
            let bold = props.bold;
            let italic = props.italic;
            let font_name = props.font_name.as_deref();
            let font_size_pt = props.font_size_pt;
            let pr_idx = children.iter().position(
                |c| matches!(c, XmlNode::Element { name: n, .. } if is_word_elem(n, "rPr")),
            );
            if pr_idx.is_none() {
                children.insert(
                    0,
                    XmlNode::Element {
                        name: wtag("rPr"),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    },
                );
            }
            if let XmlNode::Element {
                children: pr_children,
                ..
            } = &mut children[0]
            {
                let on_off = |tag: &str| -> XmlNode {
                    XmlNode::Element {
                        name: wtag(tag),
                        attributes: BTreeMap::new(),
                        namespaces: vec![],
                        children: vec![],
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    }
                };
                if bold
                    && !pr_children
                        .iter()
                        .any(|c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"b")))
                {
                    insert_in_rpr_order(pr_children, &on_off("b"));
                }
                if italic
                    && !pr_children
                        .iter()
                        .any(|c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"i")))
                {
                    insert_in_rpr_order(pr_children, &on_off("i"));
                }
                if let Some(font) = font_name {
                    let esc = crate::xml::escape_xml_attr(font);
                    // Replace an existing w:rFonts in place; schema allows one.
                    if let Some(existing) = pr_children.iter_mut().find(
                        |c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"rFonts")),
                    ) {
                        if let XmlNode::Element { attributes, .. } = existing {
                            set_attr(attributes, "w:ascii", esc.clone());
                            set_attr(attributes, "w:hAnsi", esc.clone());
                            set_attr(attributes, "w:cs", esc);
                        }
                    } else {
                        let mut a = BTreeMap::new();
                        a.insert(wtag("ascii"), esc.clone());
                        a.insert(wtag("hAnsi"), esc.clone());
                        a.insert(wtag("cs"), esc);
                        insert_in_rpr_order(
                            pr_children,
                            &XmlNode::Element {
                                name: wtag("rFonts"),
                                attributes: a,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                    }
                }
                if let Some(pt) = font_size_pt {
                    let sz_val = ((pt * 2.0) as i32).to_string();
                    if let Some(existing) = pr_children
                        .iter_mut()
                        .find(|c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"sz")))
                    {
                        if let XmlNode::Element { attributes, .. } = existing {
                            set_attr(attributes, "w:val", sz_val);
                        }
                    } else {
                        let mut a = BTreeMap::new();
                        a.insert(wtag("val"), sz_val);
                        insert_in_rpr_order(
                            pr_children,
                            &XmlNode::Element {
                                name: wtag("sz"),
                                attributes: a,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                    }
                }
                // G6 (D4): the four Wave-G run-prop groups.  `strike` and
                // `smallCaps` are set-only on/off elements (the `b`/`i`
                // pattern — `false`/absent never writes an explicit
                // `val="0"`); `highlight` and `vertAlign` are value-carrying
                // elements upserted in place (the `rFonts`/`sz` pattern).
                // Values were validated pre-route (OOX-E-102), so the
                // `w:val` written here is always a valid ECMA enum member.
                if props.strike
                    && !pr_children.iter().any(
                        |c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"strike")),
                    )
                {
                    insert_in_rpr_order(pr_children, &on_off("strike"));
                }
                if props.small_caps
                    && !pr_children.iter().any(
                        |c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n,"smallCaps")),
                    )
                {
                    insert_in_rpr_order(pr_children, &on_off("smallCaps"));
                }
                for (local, value) in [
                    ("highlight", props.highlight.as_deref()),
                    ("vertAlign", props.vert_align.as_deref()),
                ] {
                    let Some(value) = value else { continue };
                    let esc = escape_xml_attr(value);
                    if let Some(existing) = pr_children.iter_mut().find(
                        |c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n, local)),
                    ) {
                        if let XmlNode::Element { attributes, .. } = existing {
                            set_attr(attributes, "w:val", esc);
                        }
                    } else {
                        let mut a = BTreeMap::new();
                        a.insert(wtag("val"), esc);
                        insert_in_rpr_order(
                            pr_children,
                            &XmlNode::Element {
                                name: wtag(local),
                                attributes: a,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                    }
                }
                // B1 (workplan 2026-12-30): the remaining python-docx Font
                // props, riding the same rPr writer.  The tri-state bools
                // mirror python-docx `_set_bool_prop` exactly —
                // `Some(true)` writes the BARE element and strips any
                // existing `w:val` (python-docx True rewrites
                // `<w:caps w:val="0"/>` back to `<w:caps/>`), `Some(false)`
                // writes `w:val="0"` (created or upserted), `None` leaves
                // the run untouched.  `underline`/`color` are
                // value-carrying upserts (the highlight/vertAlign pattern);
                // values were validated pre-route (OOX-E-102), so `w:u`
                // always carries an ECMA ST_Underline member and `w:color`
                // an RRGGBB hex (uppercased to the python-docx `RGBColor`
                // wire form).  Every insert lands at its
                // `CT_RPR_CHILD_ORDER` slot.
                for (local, value) in [
                    ("caps", props.caps),
                    ("dstrike", props.double_strike),
                    ("shadow", props.shadow),
                    ("outline", props.outline),
                    ("emboss", props.emboss),
                    ("imprint", props.imprint),
                    ("vanish", props.vanish),
                    ("webHidden", props.web_hidden),
                    ("cs", props.complex_script),
                    ("bCs", props.cs_bold),
                    ("iCs", props.cs_italic),
                    ("oMath", props.math),
                    ("noProof", props.no_proof),
                    ("rtl", props.rtl),
                    ("snapToGrid", props.snap_to_grid),
                    ("specVanish", props.spec_vanish),
                ] {
                    let Some(v) = value else { continue };
                    let upserted = if let Some(existing) = pr_children.iter_mut().find(
                        |c| matches!(c, XmlNode::Element{name:n,..} if is_word_elem(n, local)),
                    ) {
                        if let XmlNode::Element { attributes, .. } = existing {
                            if v {
                                remove_attr(attributes, "w:val");
                            } else {
                                set_attr(attributes, "w:val", "0".to_string());
                            }
                        }
                        true
                    } else {
                        false
                    };
                    if !upserted {
                        let mut a = BTreeMap::new();
                        if !v {
                            a.insert(wtag("val"), "0".to_string());
                        }
                        insert_in_rpr_order(
                            pr_children,
                            &XmlNode::Element {
                                name: wtag(local),
                                attributes: a,
                                namespaces: vec![],
                                children: vec![],
                                span: ByteSpan {
                                    offset: 0,
                                    length: 0,
                                },
                            },
                        );
                    }
                }
                if let Some(u) = props.underline.as_deref() {
                    upsert_rpr_value(pr_children, "u", u);
                }
                if let Some(c) = props.color.as_deref() {
                    upsert_rpr_value(pr_children, "color", &c.to_uppercase());
                }
            }
            refresh_span(node);
            Ok(node_span(node).clone())
        }
        _ => Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "Cannot SetRunProps on non-Element node".to_string(),
        )),
    }
}

/// Build a `<w:hyperlink r:id="..." [w:tooltip="..."]>inner</w:hyperlink>` node.
///
/// `r:` and `w:` are declared on the element itself so the fragment stays
/// well-formed even when the host part does not declare those prefixes.
fn make_hyperlink_element(inner: Vec<XmlNode>, r_id: &str, tooltip: Option<&str>) -> XmlNode {
    let mut attrs = BTreeMap::new();
    attrs.insert(
        TagName {
            prefix: Some("r".into()),
            local_name: "id".into(),
            namespace_uri: None,
        },
        crate::xml::escape_xml_attr(r_id),
    );
    if let Some(tt) = tooltip {
        attrs.insert(wtag("tooltip"), crate::xml::escape_xml_attr(tt));
    }
    XmlNode::Element {
        name: wtag("hyperlink"),
        attributes: attrs,
        namespaces: vec![
            super::xml::Namespace {
                prefix: "w".into(),
                uri: W_NS_URI.into(),
            },
            super::xml::Namespace {
                prefix: "r".into(),
                uri: R_NS_URI.into(),
            },
        ],
        children: inner,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Wrap a `w:r` child in place with a `w:hyperlink` (the run itself cannot hold a
/// hyperlink child, so the replacement has to happen at parent level).
fn hyperlink_around_child(
    children: &mut Vec<XmlNode>,
    idx: usize,
    r_id: &str,
    tooltip: Option<&str>,
) -> Option<ByteSpan> {
    let is_run = matches!(&children[idx], XmlNode::Element { name, .. } if is_word_elem(name, "r"));
    if !is_run {
        return None;
    }
    let run = children.remove(idx);
    let hl = make_hyperlink_element(vec![run], r_id, tooltip);
    children.insert(idx, hl);
    Some(node_span(&children[idx]).clone())
}

/// Apply a single span mutation, verifying the span first.
pub fn apply_span_mutation(
    document: &XmlDocument,
    mutation: &SpanMutation,
) -> Result<SpanMutationResult, Diagnostic> {
    verify_span(document, &mutation.span)?;

    let mut doc = document.clone();
    let source = document.source().to_vec();
    let root_span = node_span(&document.root).clone();
    let _original_len = source.len();
    let old_span = mutation.span.clone();

    // G8 (OD7/D1): element delete removes the located node from its PARENT.
    // The pre-G8 `DeleteNode` arm in `apply_mut_to_node` searched the MATCHED
    // node's own children for the target span, so a delete at any depth >= 1
    // always refused "DeleteNode: no matching child" (the corpus gap registry
    // recorded it as a writer defect).  Resolution is now parent-side; the
    // whole root is re-serialized below (the `target_bytes == None` path),
    // which is why stale descendant spans do not matter.
    let changed_span = if matches!(mutation.kind, MutationKind::DeleteNode) {
        if root_span.offset == mutation.span.offset && root_span.length == mutation.span.length {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "Cannot delete the document root element".to_string(),
            ));
        }
        if !delete_node_at_span(&mut doc.root, &mutation.span) {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!(
                    "DeleteNode: no node at span offset={}",
                    mutation.span.offset
                ),
            ));
        }
        mutation.span.clone()
    } else {
        apply_mut_to_node(&mut doc.root, &mutation.span, &mutation.kind)?
    };

    let target_bytes = if matches!(mutation.kind, MutationKind::DeleteNode) {
        None
    } else {
        find_node_by_span(&doc.root, &changed_span)
            .map(|n| n.to_bytes())
            .or_else(|| find_node_by_span(&doc.root, &old_span).map(|n| n.to_bytes()))
    };

    let new_source = if let Some(target_bytes) = target_bytes {
        if old_span.offset + old_span.length <= source.len() {
            let mut new_source = Vec::with_capacity(
                source.len() + target_bytes.len().saturating_sub(old_span.length),
            );
            new_source.extend_from_slice(&source[..old_span.offset]);
            new_source.extend_from_slice(&target_bytes);
            new_source.extend_from_slice(&source[old_span.offset + old_span.length..]);
            new_source
        } else {
            doc.root.to_bytes()
        }
    } else {
        let root_bytes = doc.root.to_bytes();
        if root_span.offset + root_span.length <= source.len() {
            let mut new_source = Vec::with_capacity(
                source.len() + root_bytes.len().saturating_sub(root_span.length),
            );
            new_source.extend_from_slice(&source[..root_span.offset]);
            new_source.extend_from_slice(&root_bytes);
            new_source.extend_from_slice(&source[root_span.offset + root_span.length..]);
            new_source
        } else {
            root_bytes
        }
    };

    let parsed = parse_xml(&new_source).map_err(|errs| {
        errs.into_iter().next().unwrap_or_else(|| {
            Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "Mutation produced invalid XML".to_string(),
            )
        })
    })?;

    let new_len = parsed.source().len();

    Ok(SpanMutationResult {
        document: parsed,
        changed_spans: vec![changed_span],
        byte_diff: new_len as i64 - _original_len as i64,
    })
}

fn apply_mut_to_node(
    node: &mut XmlNode,
    span: &ByteSpan,
    kind: &MutationKind,
) -> Result<ByteSpan, Diagnostic> {
    let ns = node_span(node);
    if ns.offset != span.offset || ns.length != span.length {
        if let XmlNode::Element { children, .. } = node {
            for child in children {
                if let Some(result) = apply_mut_recursive(child, span, kind)? {
                    return Ok(result);
                }
            }
        }
        return Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!("No matching node at span offset={}", span.offset),
        ));
    }

    let old_span = node_span(node).clone();

    match kind {
        MutationKind::ReplaceTextPreserving {
            new_text,
            blank_subsequent,
        } => {
            // This mutation targets a table cell (w:tc) element.
            // Replace text in the first w:t while preserving its rPr formatting,
            // and optionally blank subsequent text nodes in the cell.
            match node {
                XmlNode::Element {
                    name,
                    attributes,
                    namespaces,
                    children,
                    span: s,
                } => {
                    if !is_word_elem(name, "tc") && !is_word_elem(name, "tbl") {
                        return Err(Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            "ReplaceTextPreserving requires a table cell or table element"
                                .to_string(),
                        ));
                    }
                    // Replace text in the first w:t while preserving its rPr formatting,
                    // and optionally blank subsequent text nodes in the cell.
                    // The DOM stores text verbatim (entities are NOT decoded), so the
                    // incoming Rust string must be escaped before injection.
                    let escaped = escape_xml_text(new_text);
                    let mut text_replaced = false;
                    replace_first_cell_text_preserving(children, escaped, &mut text_replaced);
                    if text_replaced && *blank_subsequent {
                        blank_remaining_texts(children);
                    }
                    // Update span length for the changed node
                    let updated = XmlNode::Element {
                        name: name.clone(),
                        attributes: attributes.clone(),
                        namespaces: namespaces.clone(),
                        children: children.clone(),
                        span: s.clone(),
                    };
                    *s = ByteSpan {
                        offset: s.offset,
                        length: updated.to_bytes().len(),
                    };
                    Ok(s.clone())
                }
                _ => Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    "ReplaceTextPreserving on non-Element node".to_string(),
                )),
            }
        }
        MutationKind::ReplaceText(new_text) => {
            let escaped = escape_xml_text(new_text);
            match node {
                XmlNode::Text { text, span: s } => {
                    *text = escaped.clone();
                    *s = ByteSpan {
                        offset: s.offset,
                        length: escaped.len(),
                    };
                    Ok(ByteSpan {
                        offset: s.offset,
                        length: escaped.len(),
                    })
                }
                // Element target: rewrite the element's text content instead of
                // failing — this is what "replace the text of this element" means.
                XmlNode::Element { .. } => apply_element_text(node, &escaped, old_span),
                _ => Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!(
                        "Cannot ReplaceText on non-Text node at offset={}",
                        span.offset
                    ),
                )),
            }
        }
        MutationKind::SetElementText { text } => {
            let escaped = escape_xml_text(text);
            match node {
                XmlNode::Text { text: t, span: s } => {
                    *t = escaped.clone();
                    *s = ByteSpan {
                        offset: s.offset,
                        length: escaped.len(),
                    };
                    Ok(ByteSpan {
                        offset: s.offset,
                        length: escaped.len(),
                    })
                }
                XmlNode::Element { .. } => apply_element_text(node, &escaped, old_span),
                _ => Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!(
                        "Cannot SetElementText on unsupported node at offset={}",
                        span.offset
                    ),
                )),
            }
        }
        MutationKind::InsertNode(new_node) => match node {
            XmlNode::Element { children, .. } => {
                let inserted = set_span_offset(&mut new_node.clone(), span.offset);
                children.push(inserted);
                Ok(old_span)
            }
            _ => Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!("Cannot InsertNode at non-Element offset={}", span.offset),
            )),
        },
        MutationKind::InsertChildren { nodes, after_idx } => match node {
            XmlNode::Element { children, .. } => {
                let insert_at = if *after_idx >= children.len() {
                    children.len()
                } else {
                    *after_idx
                };
                for (i, mut child) in nodes.iter().enumerate() {
                    let inserted = set_span_offset(&mut child.clone(), span.offset);
                    children.insert(insert_at + i, inserted);
                }
                Ok(old_span)
            }
            _ => Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!(
                    "Cannot InsertChildren at non-Element offset={}",
                    span.offset
                ),
            )),
        },
        // Legacy arm — NOT the live G8 path.  `apply_span_mutation` resolves
        // DeleteNode parent-side (`delete_node_at_span`) before reaching here,
        // because this arm searches the MATCHED node's own children for the
        // target span and can therefore never delete the matched node itself
        // (the corpus gap-registry writer defect G8 fixes).  Kept as the
        // one-level "remove a matching child" fallback for direct callers.
        MutationKind::DeleteNode => match node {
            XmlNode::Element { children, .. } => {
                let pos = children.iter().position(|c| {
                    let cs = node_span(c);
                    cs.offset == span.offset && cs.length == span.length
                });
                if let Some(idx) = pos {
                    children.remove(idx);
                    Ok(old_span)
                } else {
                    Err(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("DeleteNode: no matching child at offset={}", span.offset),
                    ))
                }
            }
            _ => Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!("Cannot DeleteNode on non-Element offset={}", span.offset),
            )),
        },
        MutationKind::SetAttribute { name, value } => match node {
            XmlNode::Element { attributes, .. } => {
                set_attr(attributes, &name.qname(), value.clone());
                Ok(old_span)
            }
            _ => Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!("Cannot SetAttribute on non-Element offset={}", span.offset),
            )),
        },
        MutationKind::SetStyleAttr(style_id) => apply_style_attr(node, style_id),
        MutationKind::SetRunProps(props) => apply_run_props(node, props),
        MutationKind::AddHyperlink {
            target,
            tooltip,
            r_id,
        } => {
            // A hyperlink is a child of w:p and holds runs. Paragraph target: wrap the
            // paragraph's run children (everything except w:pPr) in one w:hyperlink.
            // Run targets are wrapped at parent level — see `apply_mut_recursive` and
            // `hyperlink_around_child` — because a run cannot contain a hyperlink.
            let is_paragraph =
                matches!(node, XmlNode::Element { name, .. } if is_word_elem(name, "p"));
            if !is_paragraph {
                return Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!(
                        "AddHyperlink target at offset {} is not a paragraph",
                        span.offset
                    ),
                ));
            }
            match node {
                XmlNode::Element { children, .. } => {
                    let r_id_val = r_id.clone().unwrap_or_else(|| {
                        format!("rId_{}", target.chars().take(8).collect::<String>())
                    });

                    let original = std::mem::take(children);
                    let mut kept: Vec<XmlNode> = Vec::new();
                    let mut wrapped: Vec<XmlNode> = Vec::new();
                    for child in original {
                        let is_pr = matches!(&child, XmlNode::Element { name, .. } if is_word_elem(name, "pPr"));
                        if is_pr {
                            kept.push(child);
                        } else {
                            wrapped.push(child);
                        }
                    }
                    let hyperlink = make_hyperlink_element(wrapped, &r_id_val, tooltip.as_deref());
                    kept.push(hyperlink);
                    *children = kept;
                    refresh_span(node);
                    Ok(node_span(node).clone())
                }
                _ => Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("Cannot AddHyperlink on non-Element offset={}", span.offset),
                )),
            }
        }
        MutationKind::WrapDelete { author, timestamp } => {
            // Wrap this node in a w:del element carrying the ECMA-376
            // revision metadata (A9 / audit V10): w:id, w:author, w:date.
            // Author/date come from the TrackDelete op's fields (the pre-A9
            // wrapper hardcoded the author and emitted a non-ISO-8601 date);
            // an empty timestamp falls back to the current UTC ISO-8601 time.
            // Replace this node's children with the w:del wrapper containing the old content.
            match node {
                XmlNode::Element {
                    name,
                    attributes,
                    namespaces,
                    children,
                    span: s,
                } => {
                    let del_id = crate::revision_writer::RevisionWriter::gen_revision_id();
                    let date = if timestamp.is_empty() {
                        crate::executor::utc_now_iso()
                    } else {
                        timestamp.clone()
                    };
                    let mut del_attrs = BTreeMap::new();
                    del_attrs.insert(wtag("id"), del_id);
                    del_attrs.insert(wtag("author"), escape_xml_attr(author));
                    del_attrs.insert(wtag("date"), escape_xml_attr(&date));
                    let del_node = XmlNode::Element {
                        name: TagName::local("w:del"),
                        attributes: del_attrs,
                        namespaces: vec![super::xml::Namespace {
                            prefix: "w".into(),
                            uri: "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                                .into(),
                        }],
                        children: vec![XmlNode::Element {
                            name: name.clone(),
                            attributes: attributes.clone(),
                            namespaces: namespaces.clone(),
                            children: children.clone(),
                            span: s.clone(),
                        }],
                        span: s.clone(),
                    };
                    // Replace current node with the del wrapper
                    *node = del_node;
                    Ok(old_span)
                }
                _ => Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("Cannot WrapDelete on non-Element offset={}", span.offset),
                )),
            }
        }
    }
}

fn apply_mut_recursive(
    node: &mut XmlNode,
    span: &ByteSpan,
    kind: &MutationKind,
) -> Result<Option<ByteSpan>, Diagnostic> {
    let ns = node_span(node);
    if ns.offset == span.offset && ns.length == span.length {
        // An exact-span match IS the target — propagate its failure.  The
        // pre-G5 `.ok()` here swallowed the real diagnostic (e.g. the
        // OOX-E-100 carrier-guard refusal from `apply_element_text`) into a
        // generic "No matching node" further up — an INV-2 misreport.
        apply_mut_to_node(node, span, kind).map(Some)
    } else if let XmlNode::Element { children, .. } = node {
        // Mutations that must replace a node with a sibling wrapper (hyperlink around
        // a run) are handled here, where the parent's child list is in hand.
        if matches!(kind, MutationKind::AddHyperlink { .. }) {
            for idx in 0..children.len() {
                let cs = node_span(&children[idx]);
                if cs.offset == span.offset && cs.length == span.length {
                    let (r_id, tooltip) = match kind {
                        MutationKind::AddHyperlink { r_id, tooltip, .. } => {
                            (r_id.clone(), tooltip.clone())
                        }
                        _ => (None, None),
                    };
                    let rid = r_id.unwrap_or_else(|| "rId1".to_string());
                    if let Some(result) =
                        hyperlink_around_child(children, idx, &rid, tooltip.as_deref())
                    {
                        refresh_span(node);
                        return Ok(Some(result));
                    }
                }
            }
        }
        for child in children.iter_mut() {
            if let Some(result) = apply_mut_recursive(child, span, kind)? {
                return Ok(Some(result));
            }
        }
        Ok(None)
    } else {
        Ok(None)
    }
}

/// G8 (OD7): remove the node whose span matches `span` from its parent
/// (depth-first, document order).  Returns `false` when no node carries the
/// span.  The caller re-serializes the whole root afterwards (the
/// `target_bytes == None` path of [`apply_span_mutation`]), so descendant
/// spans are not refreshed here.
fn delete_node_at_span(node: &mut XmlNode, span: &ByteSpan) -> bool {
    let XmlNode::Element { children, .. } = node else {
        return false;
    };
    if let Some(idx) = children.iter().position(|c| {
        let cs = node_span(c);
        cs.offset == span.offset && cs.length == span.length
    }) {
        children.remove(idx);
        return true;
    }
    for child in children.iter_mut() {
        if delete_node_at_span(child, span) {
            return true;
        }
    }
    false
}

fn set_span_offset(node: &mut XmlNode, offset: usize) -> XmlNode {
    let cloned = node.clone();
    let bytes_len = cloned.to_bytes().len();

    match node {
        XmlNode::Text { text, span, .. } => {
            *span = ByteSpan {
                offset,
                length: text.len(),
            };
        }
        XmlNode::CData { text, span, .. } => {
            *span = ByteSpan {
                offset,
                length: text.len(),
            };
        }
        XmlNode::Comment { text, span, .. } => {
            let blen = text.len() + 8;
            *span = ByteSpan {
                offset,
                length: blen,
            };
        }
        XmlNode::ProcessingInstruction { target, data, span } => {
            let blen = 4 + target.len() + 1 + data.len() + 2;
            *span = ByteSpan {
                offset,
                length: blen,
            };
        }
        XmlNode::Element { children, span, .. } => {
            *span = ByteSpan {
                offset,
                length: bytes_len,
            };
            let mut cur = offset;
            for child in children {
                set_span_offset(child, cur);
                cur = node_span(child).end();
            }
        }
    }

    cloned
}

/// Apply multiple span mutations in right-to-left order (highest offset first).
pub fn apply_span_mutations(
    document: &XmlDocument,
    mut mutations: Vec<SpanMutation>,
) -> Result<SpanMutationResult, Diagnostic> {
    mutations.sort_by_key(|m| std::cmp::Reverse(m.span.offset));

    let mut doc = document.clone();
    let _original_len = doc.source().len();
    let mut total_byte_diff: i64 = 0;
    let mut all_changed_spans: Vec<ByteSpan> = Vec::new();
    let mut applied: Vec<(usize, i64)> = Vec::new();

    for mutation in &mutations {
        let mut adjusted_len = mutation.span.length;
        let parent_end = mutation.span.offset + mutation.span.length;
        for (offset, diff) in &applied {
            if *offset >= mutation.span.offset && *offset < parent_end {
                adjusted_len = (adjusted_len as i64 + diff) as usize;
            }
        }

        let adjusted_mutation = SpanMutation {
            span: ByteSpan {
                offset: mutation.span.offset,
                length: adjusted_len,
            },
            kind: mutation.kind.clone(),
        };
        verify_span(&doc, &adjusted_mutation.span)?;
        let result = apply_span_mutation(&doc, &adjusted_mutation)?;
        applied.push((mutation.span.offset, result.byte_diff));
        doc = result.document;
        total_byte_diff += result.byte_diff;
        all_changed_spans.extend(result.changed_spans);
    }

    Ok(SpanMutationResult {
        document: doc,
        changed_spans: all_changed_spans,
        byte_diff: total_byte_diff,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_doc(xml: &str) -> XmlDocument {
        crate::xml::parse_xml(xml.as_bytes()).expect("valid XML")
    }

    #[test]
    fn test_verify_span_valid() {
        let doc = make_doc("<root><child>Hello</child></root>");
        // Walk the tree to find the Text node and get its span
        let text_span = find_text_span(&doc.root);
        assert!(text_span.is_some(), "should find text node");
        let span = text_span.unwrap();
        assert!(verify_span(&doc, &span).is_ok());
    }

    fn find_text_span(node: &XmlNode) -> Option<ByteSpan> {
        match node {
            XmlNode::Text { span, text } => {
                if !text.is_empty() {
                    Some(span.clone())
                } else {
                    None
                }
            }
            XmlNode::Element { children, .. } => {
                for child in children {
                    if let Some(s) = find_text_span(child) {
                        return Some(s);
                    }
                }
                None
            }
            _ => None,
        }
    }

    #[test]
    fn test_verify_span_no_node_found() {
        let doc = make_doc("<root/>");
        let span = ByteSpan {
            offset: 999,
            length: 1,
        };
        assert!(verify_span(&doc, &span).is_err());
        assert_eq!(verify_span(&doc, &span).unwrap_err().code, "OOX-E-002");
    }

    #[test]
    fn test_find_node_at_span() {
        let doc = make_doc("<root><child>Hello</child></root>");
        let text_span = find_text_span(&doc.root).expect("should find text node");
        let node = find_node_at_span(&doc, &text_span);
        assert!(node.is_ok());
        assert!(matches!(node.unwrap(), XmlNode::Text { .. }));
    }

    #[test]
    fn test_replace_text_mutation() {
        let doc = make_doc("<root>Hello</root>");
        // Find the text node span
        let text_span = find_text_span(&doc.root).expect("should find text node");
        let mutation = SpanMutation {
            span: text_span.clone(),
            kind: MutationKind::ReplaceText("World".to_string()),
        };
        let result = apply_span_mutation(&doc, &mutation);
        assert!(result.is_ok());
        let r = result.unwrap();
        assert_eq!(r.byte_diff, 0);
        let source = String::from_utf8_lossy(r.document.source());
        assert!(source.contains("World"));
        assert!(!source.contains("Hello"));
    }

    #[test]
    fn test_set_attribute_mutation() {
        let doc = make_doc("<root id=\"1\"/>");
        // Find root element span
        let root_span = find_element_span(&doc.root).expect("should find root element");
        let mutation = SpanMutation {
            span: root_span.clone(),
            kind: MutationKind::SetAttribute {
                name: TagName::local("new-attr"),
                value: "new-val".to_string(),
            },
        };
        assert!(apply_span_mutation(&doc, &mutation).is_ok());
    }

    fn find_element_span(node: &XmlNode) -> Option<ByteSpan> {
        if let XmlNode::Element { span, .. } = node {
            Some(span.clone())
        } else {
            None
        }
    }

    #[test]
    fn test_replace_text_roundtrip() {
        let doc = make_doc("<root>Hello</root>");
        let text_span = find_text_span(&doc.root).expect("should find text node");
        let mutation = SpanMutation {
            span: text_span.clone(),
            kind: MutationKind::ReplaceText("World".to_string()),
        };
        let result = apply_span_mutation(&doc, &mutation).unwrap();
        assert!(
            crate::xml::parse_xml(result.document.source()).is_ok(),
            "mutated doc should be parseable"
        );
    }

    /// The byte span of the first DIRECT child element with the given local
    /// name (the carrier-guard tests address a specific child, not the root).
    fn find_child_span(node: &XmlNode, local: &str) -> Option<ByteSpan> {
        if let XmlNode::Element { children, .. } = node {
            for c in children {
                if let XmlNode::Element { name, span, .. } = c {
                    if name.local_name == local {
                        return Some(span.clone());
                    }
                }
            }
        }
        None
    }

    #[test]
    fn test_set_element_text_carrierless_refuses_no_raw_injection() {
        // Wave G central guard: an element WITHOUT a text carrier refuses
        // OOX-E-100 — the pre-G5 fallback injected a raw text child at the
        // element level (schema-invalid, invisible to reader round-trips).
        // Also pins the error propagation through `apply_mut_recursive`: the
        // refusal must surface as OOX-E-100, not a generic "No matching node".
        let doc = make_doc("<root><child/></root>");
        let child_span = find_child_span(&doc.root, "child").expect("child element");
        let mutation = SpanMutation {
            span: child_span,
            kind: MutationKind::SetElementText {
                text: "JUNK".to_string(),
            },
        };
        let err = apply_span_mutation(&doc, &mutation)
            .expect_err("a carrier-less target must refuse, never inject raw text");
        assert_eq!(err.code, "OOX-E-100");
        assert!(
            err.message.contains("child"),
            "the diagnostic must name the element: {}",
            err.message
        );
    }

    #[test]
    fn test_set_element_text_empty_paragraph_creates_run() {
        // Positive control: the run-creation branch for an EMPTY w:p keeps
        // working — the guard removes only the raw-text-injection fallback.
        let doc = make_doc(
            "<root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><p/></root>",
        );
        let p_span = find_child_span(&doc.root, "p").expect("p element");
        let mutation = SpanMutation {
            span: p_span,
            kind: MutationKind::SetElementText {
                text: "Fresh".to_string(),
            },
        };
        let r = apply_span_mutation(&doc, &mutation)
            .expect("an empty w:p must still accept a text set");
        let out = String::from_utf8_lossy(r.document.source());
        assert!(out.contains("Fresh"), "new text must land: {out}");
        assert!(out.contains("<w:r>"), "a run must be created: {out}");
    }

    #[test]
    fn test_set_element_text_empty_run_creates_text() {
        // Positive control: the run-creation branch for an EMPTY w:r keeps
        // working (a w:t child is created).
        let doc = make_doc(
            "<root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><r/></root>",
        );
        let r_span = find_child_span(&doc.root, "r").expect("r element");
        let mutation = SpanMutation {
            span: r_span,
            kind: MutationKind::SetElementText {
                text: "Fresh".to_string(),
            },
        };
        let r = apply_span_mutation(&doc, &mutation)
            .expect("an empty w:r must still accept a text set");
        let out = String::from_utf8_lossy(r.document.source());
        assert!(out.contains("Fresh"), "new text must land: {out}");
        assert!(
            out.contains("<w:t"),
            "a text element must be created: {out}"
        );
    }

    #[test]
    fn test_span_verification_valid() {
        let doc = make_doc("<root><child>Hello World</child></root>");
        let text_span = find_text_span(&doc.root).expect("should find text node");
        assert!(verify_span(&doc, &text_span).is_ok());
    }

    #[test]
    fn test_span_verification_stale() {
        let doc = make_doc("<root>Hello</root>");
        let span = ByteSpan {
            offset: 6,
            length: 5,
        };
        assert!(verify_span(&doc, &span).is_ok());

        let stale = ByteSpan {
            offset: 100,
            length: 1,
        };
        assert!(verify_span(&doc, &stale).is_err());
    }

    #[test]
    fn test_replace_cell_text_preserves_formatting() {
        // A table cell with a styled first run (bold w:rPr) and subsequent runs.
        // Simulates a CRCoverPage-style cell where the first run has formatting.
        let xml = b"<w:tc xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:tcPr/><w:p><w:r><w:rPr><w:b w:val=\"1\"/></w:rPr><w:t>Old Text</w:t></w:r><w:r><w:t>extra</w:t></w:r></w:p></w:tc>";
        let doc = crate::xml::parse_xml(xml).expect("valid cell XML");
        let cell_span = find_element_span(&doc.root).expect("should find cell");

        let mutation = SpanMutation {
            span: cell_span,
            kind: MutationKind::ReplaceTextPreserving {
                new_text: "New Value".to_string(),
                blank_subsequent: true,
            },
        };
        let result = apply_span_mutation(&doc, &mutation);
        assert!(result.is_ok(), "cell text replacement should succeed");
        let r = result.unwrap();
        let mutated = String::from_utf8_lossy(r.document.source());
        // Verify the new text is present
        assert!(
            mutated.contains("New Value"),
            "should contain new text, got: {}",
            mutated
        );
        assert!(mutated.contains("New Value"), "should contain new text");
        // Verify the old text is gone
        assert!(!mutated.contains("Old Text"), "should not contain old text");
        // Verify the rPr formatting element is still present
        assert!(
            mutated.contains("<w:rPr>"),
            "should preserve rPr formatting element"
        );
    }

    #[test]
    fn test_replace_cell_text_blanks_subsequent() {
        let xml = b"<w:tc xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:p><w:r><w:rPr><w:b w:val=\"1\"/></w:rPr><w:t>first</w:t></w:r><w:r><w:t>second</w:t></w:r></w:p></w:tc>";
        let doc = crate::xml::parse_xml(xml).expect("valid cell XML");
        let cell_span = find_element_span(&doc.root).expect("should find cell");

        let mutation = SpanMutation {
            span: cell_span,
            kind: MutationKind::ReplaceTextPreserving {
                new_text: "replaced".to_string(),
                blank_subsequent: true,
            },
        };
        let result = apply_span_mutation(&doc, &mutation);
        assert!(result.is_ok());
        let r = result.unwrap();
        let mutated = String::from_utf8_lossy(r.document.source());
        // First run's text should be replaced
        assert!(
            mutated.contains("replaced"),
            "first text should be replaced"
        );
        // Second run's text should be blanked
        assert!(
            mutated.contains("<w:t></w:t>"),
            "subsequent text should be blanked"
        );
    }

    #[test]
    fn test_replace_cell_text_keeps_subsequent_when_flag_false() {
        let xml = b"<w:tc xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:p><w:r><w:rPr><w:b w:val=\"1\"/></w:rPr><w:t>first</w:t></w:r><w:r><w:t>second</w:t></w:r></w:p></w:tc>";
        let doc = crate::xml::parse_xml(xml).expect("valid cell XML");
        let cell_span = find_element_span(&doc.root).expect("should find cell");

        let mutation = SpanMutation {
            span: cell_span,
            kind: MutationKind::ReplaceTextPreserving {
                new_text: "replaced".to_string(),
                blank_subsequent: false,
            },
        };
        let result = apply_span_mutation(&doc, &mutation);
        assert!(result.is_ok());
        let r = result.unwrap();
        let mutated = String::from_utf8_lossy(r.document.source());
        assert!(
            mutated.contains("replaced"),
            "first text should be replaced"
        );
        // Second text should still be present
        assert!(
            mutated.contains("second"),
            "subsequent text should be preserved"
        );
    }

    // ------------------------------------------------------------------
    // G6 (D4) — run-prop extension: rPr child order + value upserts
    // ------------------------------------------------------------------

    fn g6_run(xml: &str) -> XmlDocument {
        make_doc(xml)
    }

    /// The local names of the `w:rPr` children of the first `w:r`, in order.
    fn rpr_child_locals(node: &XmlNode) -> Vec<String> {
        let XmlNode::Element { children, .. } = node else {
            return Vec::new();
        };
        let rpr = children
            .iter()
            .find(|c| matches!(c, XmlNode::Element { name: n, .. } if is_word_elem(n, "rPr")));
        let XmlNode::Element { children, .. } = rpr.expect("rPr present") else {
            return Vec::new();
        };
        children
            .iter()
            .filter_map(|c| match c {
                XmlNode::Element { name, .. } => Some(name.local_name.clone()),
                _ => None,
            })
            .collect()
    }

    /// The first `w:r` element of the document (mutable).
    fn first_run_mut(doc: &mut XmlDocument) -> &mut XmlNode {
        let XmlNode::Element { children, .. } = &mut doc.root else {
            panic!("root must be an element");
        };
        children
            .iter_mut()
            .find(|c| matches!(c, XmlNode::Element { name: n, .. } if is_word_elem(n, "r")))
            .expect("a w:r child")
    }

    #[test]
    fn test_apply_run_props_g6_child_order() {
        // G6 (D4): every G6 insert lands at its CT_RPR_CHILD_ORDER slot —
        // with a pre-existing sz + u in the rPr, the written children must
        // come out b < smallCaps < strike < sz < highlight < u < vertAlign
        // (the old hand-rolled rank table had NO highlight entry, so a
        // highlight would have trailed the rPr — schema-invalid).
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:sz w:val=\"28\"/><w:u w:val=\"single\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let props = gp_core::patch::RunProperties {
            bold: true,
            strike: true,
            highlight: Some("yellow".to_string()),
            vert_align: Some("superscript".to_string()),
            small_caps: true,
            ..Default::default()
        };
        let run = first_run_mut(&mut doc);
        apply_run_props(run, &props).expect("run props apply");
        assert_eq!(
            rpr_child_locals(run),
            vec![
                "b",
                "smallCaps",
                "strike",
                "sz",
                "highlight",
                "u",
                "vertAlign"
            ],
            "rPr children must follow the CT_RPR schema order"
        );
    }

    #[test]
    fn test_apply_run_props_g6_value_upsert_in_place() {
        // G6: highlight/vertAlign are value-carrying elements — an existing
        // one is upserted IN PLACE (the rFonts/sz pattern), never duplicated
        // and never moved out of schema position.
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:sz w:val=\"28\"/><w:highlight w:val=\"red\"/><w:vertAlign w:val=\"subscript\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let props = gp_core::patch::RunProperties {
            highlight: Some("blue".to_string()),
            vert_align: Some("superscript".to_string()),
            ..Default::default()
        };
        let run = first_run_mut(&mut doc);
        apply_run_props(run, &props).expect("run props apply");
        assert_eq!(
            rpr_child_locals(run),
            vec!["sz", "highlight", "vertAlign"],
            "upserted elements keep their schema slot, no duplicates"
        );
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        // one highlight, one vertAlign, new values
        assert_eq!(out.matches("<w:highlight").count(), 1, "{out}");
        assert_eq!(out.matches("<w:vertAlign").count(), 1, "{out}");
        assert!(out.contains("w:val=\"blue\""), "{out}");
        assert!(out.contains("w:val=\"superscript\""), "{out}");
        assert!(!out.contains("w:val=\"red\""), "{out}");
    }

    #[test]
    fn test_apply_run_props_g6_set_only_semantics() {
        // G6: strike/small_caps are set-only (the b/i pattern) — false never
        // writes an explicit `w:val="0"`; true writes the bare element once
        // (a second apply is idempotent, no duplicate).
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:t>hi</w:t></w:r></w:root>",
        );
        let off = gp_core::patch::RunProperties {
            strike: false,
            small_caps: false,
            ..Default::default()
        };
        let run = first_run_mut(&mut doc);
        apply_run_props(run, &off).expect("apply");
        assert!(
            rpr_child_locals(run).is_empty(),
            "false G6 bools must write nothing: {:?}",
            rpr_child_locals(run)
        );

        let on = gp_core::patch::RunProperties {
            strike: true,
            small_caps: true,
            ..Default::default()
        };
        apply_run_props(run, &on).expect("apply");
        apply_run_props(run, &on).expect("re-apply");
        let locals = rpr_child_locals(run);
        assert_eq!(
            locals,
            vec!["smallCaps", "strike"],
            "schema order, no duplicates"
        );
    }

    #[test]
    fn test_rpr_rank_shared_table_has_g6_entries() {
        // The crate shares ONE CT_RPr order table (docx_writer::CT_RPR_CHILD_ORDER
        // — also used by the C1 set_style_ext route); pin the G6-relevant
        // slots so a future table edit cannot silently regress the order.
        let table = crate::docx_writer::CT_RPR_CHILD_ORDER;
        let rank = |n: &str| table.iter().position(|x| *x == n).expect("in table");
        assert!(rank("szCs") < rank("highlight"));
        assert!(rank("highlight") < rank("u"));
        assert!(rank("u") < rank("vertAlign"));
        assert!(rank("smallCaps") < rank("strike"));
        assert!(rank("strike") < rank("color"));
        // unknown children rank last (never before a known child)
        assert_eq!(rpr_rank("bogus"), usize::MAX);
    }

    #[test]
    fn test_apply_run_props_b1_tri_state_wire_form() {
        // B1 (workplan 2026-12-30): the tri-state bools mirror python-docx
        // `_set_bool_prop` exactly — Some(true) writes the BARE element,
        // Some(false) writes w:val="0", None writes nothing; underline is
        // the value-carrying `w:u` upsert.
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                caps: Some(true),
                vanish: Some(false),
                ..Default::default()
            },
        )
        .expect("apply");
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        assert!(out.contains("<w:caps/>"), "{out}");
        assert!(out.contains("<w:vanish w:val=\"0\"/>"), "{out}");
        assert!(
            !out.contains("<w:caps w:val=\"1\""),
            "true writes the bare element, never val=1: {out}"
        );

        // underline + color (value upserts; color uppercased to the
        // python-docx RGBColor wire form)
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                underline: Some("double".into()),
                color: Some("e2483a".into()),
                ..Default::default()
            },
        )
        .expect("apply");
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        assert!(out.contains("<w:u w:val=\"double\"/>"), "{out}");
        assert!(out.contains("<w:color w:val=\"E2483A\"/>"), "{out}");
    }

    #[test]
    fn test_apply_run_props_b1_true_upsert_strips_val() {
        // B1: python-docx True rewrites `<w:caps w:val="0"/>` back to the
        // bare `<w:caps/>` — the Some(true) upsert must STRIP the val
        // attribute in place (no duplicate, no val="1").
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:caps w:val=\"0\"/><w:sz w:val=\"28\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                caps: Some(true),
                ..Default::default()
            },
        )
        .expect("apply");
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        assert_eq!(out.matches("<w:caps").count(), 1, "{out}");
        assert!(out.contains("<w:caps/>"), "{out}");
        assert!(!out.contains("w:val=\"0\""), "{out}");
        // And the other direction: Some(false) over a bare element adds
        // val="0" (python-docx False).
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:caps/><w:sz w:val=\"28\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                caps: Some(false),
                ..Default::default()
            },
        )
        .expect("apply");
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        assert_eq!(out.matches("<w:caps").count(), 1, "{out}");
        assert!(out.contains("<w:caps w:val=\"0\"/>"), "{out}");
    }

    #[test]
    fn test_apply_run_props_b1_child_order() {
        // B1: every B1 insert lands at its CT_RPR_CHILD_ORDER slot — with
        // pre-existing sz + u, a full B1 batch must come out
        // b < caps < dstrike < shadow < noProof < vanish < webHidden <
        // color < sz < u (underline is an UPSERT into the pre-existing
        // w:u — it must not move).
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:sz w:val=\"28\"/><w:u w:val=\"single\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                bold: true,
                caps: Some(true),
                double_strike: Some(true),
                shadow: Some(true),
                no_proof: Some(true),
                vanish: Some(true),
                web_hidden: Some(true),
                color: Some("112233".into()),
                underline: Some("double".into()),
                ..Default::default()
            },
        )
        .expect("apply");
        assert_eq!(
            rpr_child_locals(run),
            vec![
                "b",
                "caps",
                "dstrike",
                "shadow",
                "noProof",
                "vanish",
                "webHidden",
                "color",
                "sz",
                "u"
            ],
            "rPr children must follow the CT_RPR schema order"
        );
    }

    #[test]
    fn test_apply_run_props_b1_value_upsert_in_place() {
        // B1: underline/color are value-carrying elements — an existing one
        // is upserted IN PLACE (the highlight/vertAlign pattern), never
        // duplicated and never moved out of schema position.
        let mut doc = g6_run(
            "<w:root xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:r><w:rPr><w:sz w:val=\"28\"/><w:u w:val=\"dotted\"/><w:color w:val=\"AAAAAA\"/></w:rPr><w:t>hi</w:t></w:r></w:root>",
        );
        let run = first_run_mut(&mut doc);
        apply_run_props(
            run,
            &gp_core::patch::RunProperties {
                underline: Some("dashLong".into()),
                color: Some("E2483A".into()),
                ..Default::default()
            },
        )
        .expect("apply");
        assert_eq!(
            rpr_child_locals(run),
            vec!["sz", "u", "color"],
            "upserted elements keep their schema slot, no duplicates"
        );
        doc.mark_dirty();
        let bytes = doc.to_bytes();
        let out = String::from_utf8_lossy(&bytes);
        assert_eq!(out.matches("<w:u ").count(), 1, "{out}");
        assert_eq!(out.matches("<w:color ").count(), 1, "{out}");
        assert!(out.contains("w:val=\"dashLong\""), "{out}");
        assert!(out.contains("w:val=\"E2483A\""), "{out}");
        assert!(!out.contains("w:val=\"dotted\""), "{out}");
        assert!(!out.contains("w:val=\"AAAAAA\""), "{out}");
    }
}
