// SPDX-License-Identifier: MIT OR Apache-2.0
//! W8 raw-XML escape hatch — `PatchOp::XmlPatch` applied against the part DOM.
//!
//! This module is the OOXML-scoped implementation of the `xml_patch` escape
//! hatch ("the lxml answer", lib-parity plan W8): it evaluates a strict XPath
//! subset against the parsed DOM of any package part and performs one of three
//! mutations (`set_attr` / `append_child` / `remove`).  The executor runs it as
//! a package PRE-PASS before the format writers, so the writers see the edited
//! part bytes and treat [`PatchOp::XmlPatch`] as already-applied.
//!
//! # Honesty contract (INV-2)
//!
//! Every refusal carries a registered diagnostic code — there is no silent
//! no-op anywhere in this route:
//!
//! | Code | Meaning |
//! |---|---|
//! | `OOX-E-075` | target part not found in the package |
//! | `OOX-E-076` | xpath matched zero elements — refusing a silent no-op |
//! | `OOX-E-077` | xpath malformed or uses unsupported syntax |
//! | `OOX-E-078` | action operand missing/invalid (set_attr without attrs; append_child without a single-root well-formed fragment; remove targeting the document root) |
//! | `OOX-E-079` | target part denied by the edit policy (C10) |
//!
//! Part-parse failures propagate the parser's own diagnostics (they carry
//! their own codes).  A batch is all-or-nothing: any op error returns
//! `Err(all diagnostics so far)` and the caller keeps the original package.
//!
//! # Policy gate (C10)
//!
//! When a [`gp_core::policy::EditPolicy`] is attached, the target part is
//! evaluated with `DeniedAction::MacroPartWrite` (element-level DOM write, not
//! a part deletion — the same classification as the W5 slide ops); denial
//! yields `OOX-E-079`.  With no policy the executor's default permissive
//! policy applies (documented at the call site).  Note the layering:
//! `OoxmlExecutor::execute` ALSO runs the base `check_policy` first (a
//! heuristic over package part names), so via the executor a policy that
//! denies the write is usually refused before this gate; this gate is the
//! authoritative part-level C10 check for the escape hatch and is reachable
//! for policies whose part list passes the heuristic but not the real part URI.
//!
//! # XPath subset (strict, hand-rolled — there is NO xpath library here)
//!
//! ```text
//! path  := ( '/' | '//' )? step ( ( '/' | '//' ) step )*
//! step  := name pred*
//! name  := '*' | (prefix ':')? localname
//! pred  := '[' ( pos | 'last()' | attrpred ) ']'
//! pos   := [1-9][0-9]*            (1-based, document order)
//! attrpred := '@' name ( '=' ( "'" value "'" | '"' value '"' ) )?
//! ```
//!
//! * A path MUST start with `/` or `//` (a leading marker is required; a
//!   relative first step is a parse error).
//! * `/` selects child elements of the context nodes; `//` selects all
//!   descendant elements (document order, pre-order).  The first `/` step is
//!   evaluated against the document node (its only child is the root
//!   element); the first `//` step against every element of the document
//!   (root included).
//! * Name matching: `*` matches any element; a PREFIXED name (`w:p`) matches
//!   by qualified-name equality; a BARE name (`p`) matches by LOCAL name
//!   regardless of prefix (so `p` matches `w:p`).
//! * Predicates filter the candidate node-set produced by that step, applied
//!   in order (conjoined AND): `[N]` keeps the N-th candidate (1-based,
//!   document order); `[last()]` keeps the last candidate; `[@attr]` keeps
//!   nodes carrying the attribute; `[@attr='value']` / `[@attr="value"]`
//!   require exact value equality (NO escape processing — values are compared
//!   against the DOM's verbatim stored text).
//! * Attribute-name matching follows the DOM's storage convention: the crate
//!   parser stores each attribute under its WHOLE qualified name (no prefix
//!   split), so `[@xml:space]` matches the attribute stored as `xml:space`.
//!   A BARE attribute name (`[@space]`) matches an attribute named exactly
//!   `space` OR whose part after the first `:` is `space` (local-name
//!   semantics, mirroring the bare element-name rule — real XPath `@space`
//!   also selects `xml:space`).
//! * NO whitespace is allowed anywhere in the path (strict).
//!
//! ANY other syntax is a PARSE ERROR — the caller emits `OOX-E-077`.  This
//! includes: functions beyond `last()` (`position()`, `contains()`, `text()`,
//! ...), `..`, unions `|`, `!=`, `<`, `>`, `@`/axis steps outside predicates,
//! `[@*]`, `[0]`, unterminated quotes/predicates, and relative paths.  The
//! evaluator never silently mis-evaluates unsupported syntax.
//!
//! # Mutation semantics
//!
//! All actions apply to EVERY matched element:
//!
//! * `set_attr` — insert or replace each entry of `attrs`.  Attribute names
//!   are stored verbatim as the DOM stores parsed attributes (whole qualified
//!   name, `prefix: None` — NO prefix split: splitting would create a second
//!   BTreeMap entry beside the parser's and serialize a DUPLICATE attribute).
//!   Values are stored verbatim too: the DOM serializer writes attribute
//!   values as-is (entities are never decoded — house rule in [`crate::xml`]),
//!   so callers pass pre-escaped XML text for `& < > " '`.  An identity
//!   set_attr (writing an attribute's current value back) is byte-stable.
//! * `append_child` — the `xml` operand is parsed with [`crate::xml::parse_xml`];
//!   it must yield exactly ONE element root (parse failure or multiple roots
//!   → `OOX-E-078`).  A clone of that root is appended as the LAST child of
//!   every matched element.  The fragment is appended verbatim — it must use
//!   the same namespace prefixes as the target part (prefixes resolve
//!   lexically from the target document's declarations).
//! * `remove` — every matched element is removed from its parent.  Removing
//!   the document ROOT element is refused (`OOX-E-078`, tree-corruption
//!   guard).  Multiple matches under the same parent are removed in
//!   descending index order; a match whose ancestor was already removed (both
//!   matched, e.g. `//*`) is skipped — it left with its ancestor.
//!
//! # Sequencing + re-serialization
//!
//! Ops are applied IN ORDER; ops on the same part apply sequentially to the
//! evolving DOM (the part is parsed once per batch).  A touched part is
//! re-serialized from the DOM ([`XmlDocument::to_bytes`]), which NORMALIZES
//! attribute order (BTreeMap order) — the same pre-existing `xml.rs` behavior
//! the W5 writers ride along with.  Untouched parts keep their original bytes
//! (the package is cloned; the original is never mutated).
//!
//! [`PatchOp::XmlPatch`]: gp_core::patch::PatchOp::XmlPatch
//! [`XmlDocument::to_bytes`]: crate::xml::XmlDocument::to_bytes

use std::collections::BTreeMap;

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::patch::{PatchOp, XmlPatchAction};
use gp_core::policy::{DeniedAction, EditPolicy};

use crate::opc::OpcPackage;
use crate::xml::{parse_xml, TagName, XmlDocument, XmlNode};

// ---------------------------------------------------------------------------
// XPath subset — parser
// ---------------------------------------------------------------------------

/// An element name test in a path step.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StepName {
    /// `*` — any element.
    Any,
    /// `prefix:local` — qualified-name equality.
    Qualified(String),
    /// `local` — local-name match regardless of prefix.
    Local(String),
}

/// An attribute predicate.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AttrPred {
    /// `[@name]` — has-attribute.
    Has(String),
    /// `[@name='value']` / `[@name="value"]` — exact value equality.
    ValueEq { name: String, value: String },
}

/// A predicate on a step's candidate node-set.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pred {
    /// `[N]` — 1-based position within the candidate set.
    Position(usize),
    /// `[last()]` — the last candidate.
    Last,
    /// `[@attr]` / `[@attr='v']`.
    Attr(AttrPred),
}

/// One parsed step: an axis marker, a name test, and conjoined predicates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Step {
    /// `true` for `//` (descendants), `false` for `/` (children).
    descendant: bool,
    name: StepName,
    preds: Vec<Pred>,
}

/// A parsed xpath: the steps of a path (the leading marker is mandatory and
/// carried by the first step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPath {
    steps: Vec<Step>,
}

/// True when `c` may appear in an element/attribute name (mirrors the crate
/// XML parser's name charset: ASCII alphanumerics plus `-`, `_`, `.`, `:`).
fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' || c == ':'
}

/// Parse an xpath into the strict subset.  `Err(reason)` is a parse failure —
/// the caller turns it into `OOX-E-077`.  Unsupported syntax is NEVER
/// silently accepted (INV-2).
pub fn parse_xpath(source: &str) -> Result<ParsedPath, String> {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    if bytes.is_empty() {
        return Err("empty xpath".to_string());
    }
    if bytes[0] != b'/' {
        return Err(format!(
            "xpath must start with '/' or '//' (got {source:?})"
        ));
    }
    let mut steps: Vec<Step> = Vec::new();
    loop {
        // --- axis marker ---
        debug_assert_eq!(bytes[i], b'/');
        let descendant = if i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            true
        } else {
            i += 1;
            false
        };
        if i >= bytes.len() {
            return Err(format!("xpath {source:?} ends with an axis marker"));
        }
        // --- name ---
        let name = if bytes[i] == b'*' {
            i += 1;
            StepName::Any
        } else {
            // Parent/self-axis syntax (`..`, `.`) — `.` is a name char in the
            // XML charset, so it must be rejected explicitly (OOX-E-077
            // territory: never silently accepted).
            if bytes[i] == b'.' {
                return Err(format!(
                    "parent/self axis ('.' or '..') is not supported in {source:?}"
                ));
            }
            let start = i;
            while i < bytes.len() && is_name_char(bytes[i] as char) {
                i += 1;
            }
            if i == start {
                return Err(format!(
                    "expected an element name at offset {start} in {source:?}"
                ));
            }
            let raw = &source[start..i];
            // Axis syntax (`ancestor::w:p`, ...) — ':' is a name char, so
            // '::' must be rejected explicitly.
            if raw.contains("::") {
                return Err(format!("axis syntax ('::') is not supported in {source:?}"));
            }
            if raw.contains(':') {
                // Qualified name: prefix + local, split at the FIRST ':'
                // (same convention as the crate XML parser's tag names).
                StepName::Qualified(raw.to_string())
            } else {
                StepName::Local(raw.to_string())
            }
        };
        // --- predicates ---
        let mut preds: Vec<Pred> = Vec::new();
        while i < bytes.len() && bytes[i] == b'[' {
            i += 1; // consume '['
            if i >= bytes.len() {
                return Err(format!("unterminated '[' in {source:?}"));
            }
            if bytes[i] == b'@' {
                i += 1; // consume '@'
                let start = i;
                while i < bytes.len() && is_name_char(bytes[i] as char) {
                    i += 1;
                }
                if i == start {
                    return Err(format!(
                        "expected an attribute name after '@' in {source:?}"
                    ));
                }
                let attr_name = &source[start..i];
                if attr_name == "*" {
                    return Err(format!(
                        "[@*] (attribute wildcard) is not supported in {source:?}"
                    ));
                }
                if i < bytes.len() && bytes[i] == b'=' {
                    i += 1; // consume '='
                    if i >= bytes.len() || (bytes[i] != b'\'' && bytes[i] != b'"') {
                        return Err(format!(
                            "attribute value in {source:?} must be quoted with ' or \""
                        ));
                    }
                    let quote = bytes[i];
                    i += 1;
                    let vstart = i;
                    while i < bytes.len() && bytes[i] != quote {
                        i += 1;
                    }
                    if i >= bytes.len() {
                        return Err(format!("unterminated attribute value quote in {source:?}"));
                    }
                    let value = source[vstart..i].to_string();
                    i += 1; // consume closing quote
                    if i >= bytes.len() || bytes[i] != b']' {
                        return Err(format!("expected ']' after attribute value in {source:?}"));
                    }
                    i += 1; // consume ']'
                    preds.push(Pred::Attr(AttrPred::ValueEq {
                        name: attr_name.to_string(),
                        value,
                    }));
                } else {
                    if i >= bytes.len() || bytes[i] != b']' {
                        return Err(format!(
                            "expected ']' or '=' after attribute name in {source:?}"
                        ));
                    }
                    i += 1; // consume ']'
                    preds.push(Pred::Attr(AttrPred::Has(attr_name.to_string())));
                }
            } else {
                // Position or last() — read the raw token up to ']'.
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(format!("unterminated '[' in {source:?}"));
                }
                let token = &source[start..i];
                i += 1; // consume ']'
                if token == "last()" {
                    preds.push(Pred::Last);
                } else if !token.is_empty()
                    && token.bytes().all(|b| b.is_ascii_digit())
                    && token.parse::<usize>().is_ok_and(|n| n >= 1)
                {
                    preds.push(Pred::Position(
                        token.parse().expect("validated digit string"),
                    ));
                } else if token.parse::<usize>().is_ok() {
                    return Err(format!(
                        "position predicate [{}] must be >= 1 (1-based) in {source:?}",
                        token
                    ));
                } else {
                    return Err(format!(
                        "predicate [{}] is not supported (only [N], [last()], [@attr], \
                         [@attr='value']) in {source:?}",
                        token
                    ));
                }
            }
        }
        steps.push(Step {
            descendant,
            name,
            preds,
        });
        if i >= bytes.len() {
            break;
        }
        if bytes[i] != b'/' {
            return Err(format!(
                "unexpected character {:?} at offset {} in {source:?} (expected '/' or end)",
                bytes[i] as char, i
            ));
        }
    }
    Ok(ParsedPath { steps })
}

// ---------------------------------------------------------------------------
// XPath subset — evaluator
// ---------------------------------------------------------------------------

/// Does `name` match element `node`?
fn name_matches(name: &StepName, node: &XmlNode) -> bool {
    let XmlNode::Element { name: tag, .. } = node else {
        return false;
    };
    match name {
        StepName::Any => true,
        StepName::Qualified(q) => tag.qname() == *q,
        StepName::Local(l) => tag.local_name == *l,
    }
}

/// Does attribute-name pattern `pattern` (as written in the predicate) match
/// the DOM-stored attribute name `stored`?
///
/// The crate parser stores each attribute under its WHOLE qualified name
/// (`prefix: None`), so:
/// * a pattern WITHOUT `:` matches `stored` exactly, or `stored`'s part after
///   the first `:` (local-name semantics — real XPath `@space` also selects
///   `xml:space`);
/// * a pattern WITH `:` must equal `stored` exactly (qualified-name match).
fn attr_name_matches(pattern: &str, stored: &str) -> bool {
    if pattern.contains(':') {
        stored == pattern
    } else if stored == pattern {
        true
    } else {
        matches!(stored.split_once(':'), Some((_, tail)) if tail == pattern)
    }
}

/// Children of `node` when it is an element.
fn element_children(node: &XmlNode) -> Option<&Vec<XmlNode>> {
    match node {
        XmlNode::Element { children, .. } => Some(children),
        _ => None,
    }
}

/// Mutable variant of [`element_children`].
fn element_children_mut(node: &mut XmlNode) -> Option<&mut Vec<XmlNode>> {
    match node {
        XmlNode::Element { children, .. } => Some(children),
        _ => None,
    }
}

/// Resolve a position path (child indices starting at the ROOT element:
/// `[]` = root, `[i]` = i-th child of root, ...) to its node.
fn resolve_path<'a>(root: &'a XmlNode, path: &[usize]) -> Option<&'a XmlNode> {
    let mut node = root;
    for &idx in path {
        node = element_children(node)?.get(idx)?;
    }
    Some(node)
}

/// Mutable variant of [`resolve_path`].
fn resolve_path_mut<'a>(root: &'a mut XmlNode, path: &[usize]) -> Option<&'a mut XmlNode> {
    let mut node = root;
    for &idx in path {
        node = element_children_mut(node)?.get_mut(idx)?;
    }
    Some(node)
}

/// Collect `root` + every descendant element, pre-order (document order).
fn collect_all_elements<'a>(root: &'a XmlNode, out: &mut Vec<(Vec<usize>, &'a XmlNode)>) {
    out.push((Vec::new(), root));
    collect_descendants(root, &mut Vec::new(), out);
}

/// Collect every descendant element of `node` (excluding `node` itself),
/// pre-order; `base` is `node`'s own path.
fn collect_descendants<'a>(
    node: &'a XmlNode,
    base: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, &'a XmlNode)>,
) {
    let Some(children) = element_children(node) else {
        return;
    };
    for (i, child) in children.iter().enumerate() {
        base.push(i);
        out.push((base.clone(), child));
        collect_descendants(child, base, out);
        base.pop();
    }
}

/// Evaluate a parsed xpath against the document root, returning the position
/// paths of the matched elements in document order (deduplicated).
pub fn eval_xpath(root: &XmlNode, parsed: &ParsedPath) -> Vec<Vec<usize>> {
    // Contexts: `None` = the document node, `Some(path)` = an element.
    let mut current: Vec<Option<Vec<usize>>> = vec![None];
    for step in &parsed.steps {
        let mut cand: Vec<(Vec<usize>, &XmlNode)> = Vec::new();
        for ctx in &current {
            match ctx {
                None => {
                    // Document node: its only child is the root element.
                    if step.descendant {
                        // '//' from the document: every element, root included.
                        collect_all_elements(root, &mut cand);
                    } else {
                        cand.push((Vec::new(), root));
                    }
                }
                Some(path) => {
                    let Some(node) = resolve_path(root, path) else {
                        continue;
                    };
                    if step.descendant {
                        collect_descendants(node, &mut path.clone(), &mut cand);
                    } else if let Some(children) = element_children(node) {
                        for (i, child) in children.iter().enumerate() {
                            let mut child_path = path.clone();
                            child_path.push(i);
                            cand.push((child_path, child));
                        }
                    }
                }
            }
        }
        // Name filter.
        cand.retain(|(_, node)| name_matches(&step.name, node));
        // Deduplicate by path (XPath node-set semantics), preserving order.
        let mut seen: Vec<Vec<usize>> = Vec::new();
        cand.retain(|(path, _)| {
            if seen.contains(path) {
                false
            } else {
                seen.push(path.clone());
                true
            }
        });
        // Predicates — applied in order to the evolving candidate list.
        for pred in &step.preds {
            cand = match pred {
                Pred::Position(n) => {
                    let idx = n - 1;
                    match cand.get(idx) {
                        Some(hit) => vec![hit.clone()],
                        None => Vec::new(),
                    }
                }
                Pred::Last => match cand.last() {
                    Some(hit) => vec![hit.clone()],
                    None => Vec::new(),
                },
                Pred::Attr(ap) => cand
                    .into_iter()
                    .filter(|(_, node)| match node {
                        XmlNode::Element { attributes, .. } => {
                            attributes.iter().any(|(k, v)| match ap {
                                AttrPred::Has(name) => attr_name_matches(name, &k.local_name),
                                AttrPred::ValueEq { name, value } => {
                                    attr_name_matches(name, &k.local_name) && v == value
                                }
                            })
                        }
                        _ => false,
                    })
                    .collect(),
            }
        }
        current = cand.into_iter().map(|(path, _)| Some(path)).collect();
        if current.is_empty() {
            break;
        }
    }
    current.into_iter().flatten().collect()
}

// ---------------------------------------------------------------------------
// Diagnostics helpers
// ---------------------------------------------------------------------------

fn diag(code: &'static str, message: String) -> Diagnostic {
    Diagnostic::new(code, Severity::Error, message)
}

// ---------------------------------------------------------------------------
// The applier
// ---------------------------------------------------------------------------

/// Apply every [`PatchOp::XmlPatch`] in `ops` to `package` as ONE atomic
/// batch.
///
/// Returns:
/// * `Ok(None)` — the batch contains no XmlPatch ops (the caller keeps the
///   original package);
/// * `Ok(Some(patched))` — a cloned package with every touched part replaced
///   by its re-serialized DOM bytes.  The original `package` is never
///   mutated.  Ops apply IN ORDER; ops on the same part apply sequentially to
///   the evolving DOM.
/// * `Err(diagnostics)` — any op refused (see the module doc's code table).
///   NO partial output: the caller must keep the original package.
///
/// `policy` is the optional C10 edit policy: when `Some`, each target part is
/// evaluated with [`DeniedAction::MacroPartWrite`]; denial → `OOX-E-079`.
/// When `None`, the write is allowed (the executor's default permissive
/// policy applies at the [`OoxmlExecutor`] layer).
pub fn apply_xml_patch_ops(
    package: &OpcPackage,
    ops: &[PatchOp],
    policy: Option<&EditPolicy>,
) -> Result<Option<OpcPackage>, Vec<Diagnostic>> {
    let has_any = ops.iter().any(|op| matches!(op, PatchOp::XmlPatch { .. }));
    if !has_any {
        return Ok(None);
    }

    let mut pkg = package.clone();
    // Working DOMs per touched part (evolving across ops on the same part).
    let mut docs: BTreeMap<String, XmlDocument> = BTreeMap::new();
    let mut diags: Vec<Diagnostic> = Vec::new();

    for op in ops {
        let (part_raw, xpath, action, xml_frag, attrs) = match op {
            PatchOp::XmlPatch {
                part,
                xpath,
                action,
                xml,
                attrs,
            } => (part, xpath, action, xml, attrs),
            _ => continue,
        };

        // 1. Normalize the part URI (strip ONE leading '/') and look it up.
        let part = part_raw.strip_prefix('/').unwrap_or(part_raw.as_str());
        let Some(part_idx) = pkg.parts.iter().position(|p| p.uri == part) else {
            diags.push(diag(
                "OOX-E-075",
                format!("xml_patch: target part '{}' not found in the package", part),
            ));
            return Err(diags);
        };

        // 2. Policy gate (C10) — element-level DOM write classification.
        if let Some(pol) = policy {
            match pol.evaluate(part, &[DeniedAction::MacroPartWrite]) {
                Ok(denied) if !denied.is_empty() => {
                    let reasons: Vec<String> = denied.iter().map(|a| format!("{:?}", a)).collect();
                    diags.push(diag(
                        "OOX-E-079",
                        format!(
                            "xml_patch: part '{}' denied by the edit policy (C10): {}",
                            part,
                            reasons.join(", ")
                        ),
                    ));
                    return Err(diags);
                }
                Ok(_) => {}
                Err(e) => {
                    diags.push(e);
                    return Err(diags);
                }
            }
        }

        // 3. Parse the part (once per batch; ops on the same part share the
        //    evolving DOM).  Parse failures propagate their own diagnostics.
        if !docs.contains_key(part) {
            let doc = match parse_xml(&pkg.parts[part_idx].data) {
                Ok(d) => d,
                Err(mut e) => {
                    diags.append(&mut e);
                    return Err(diags);
                }
            };
            docs.insert(part.to_string(), doc);
        }

        // 4. Parse + evaluate the xpath.
        let parsed = match parse_xpath(xpath) {
            Ok(p) => p,
            Err(reason) => {
                diags.push(diag(
                    "OOX-E-077",
                    format!(
                        "xml_patch: xpath '{}' is malformed or unsupported: {}",
                        xpath, reason
                    ),
                ));
                return Err(diags);
            }
        };
        let root = match docs.get(part) {
            Some(d) => d.root.clone(),
            None => unreachable!("doc inserted above"),
        };
        let matches = eval_xpath(&root, &parsed);
        if matches.is_empty() {
            // INV-2: a silent no-op is a refusal, never an acceptance.
            diags.push(diag(
                "OOX-E-076",
                format!(
                    "xml_patch: xpath '{}' matched no elements in '{}' — refusing a silent no-op",
                    xpath, part
                ),
            ));
            return Err(diags);
        }

        // 5. Apply the action to EVERY matched element.
        let doc = docs.get_mut(part).expect("doc present");
        let result = match action {
            XmlPatchAction::SetAttr => {
                let Some(attrs) = attrs else {
                    diags.push(diag(
                        "OOX-E-078",
                        format!(
                            "xml_patch: set_attr on '{}' requires a non-empty attrs operand",
                            part
                        ),
                    ));
                    return Err(diags);
                };
                if attrs.is_empty() {
                    diags.push(diag(
                        "OOX-E-078",
                        format!(
                            "xml_patch: set_attr on '{}' requires a non-empty attrs operand",
                            part
                        ),
                    ));
                    return Err(diags);
                }
                let mut ok = true;
                for path in &matches {
                    let Some(node) = resolve_path_mut(&mut doc.root, path) else {
                        ok = false;
                        break;
                    };
                    let XmlNode::Element { attributes, .. } = node else {
                        ok = false;
                        break;
                    };
                    for (name, value) in attrs {
                        // Store verbatim under the WHOLE name — the parser's
                        // attribute convention (prefix: None).  Splitting on
                        // ':' would create a duplicate BTreeMap entry beside
                        // the parser's and serialize a duplicate attribute.
                        attributes.insert(TagName::local(name), value.clone());
                    }
                }
                ok
            }
            XmlPatchAction::AppendChild => {
                let Some(frag) = xml_frag else {
                    diags.push(diag(
                        "OOX-E-078",
                        format!(
                            "xml_patch: append_child on '{}' requires an xml operand",
                            part
                        ),
                    ));
                    return Err(diags);
                };
                let frag_doc = match parse_xml(frag.as_bytes()) {
                    Ok(d) => d,
                    Err(e) => {
                        diags.push(diag(
                            "OOX-E-078",
                            format!(
                                "xml_patch: append_child fragment for '{}' is not a single \
                                 well-formed element root: {}",
                                part,
                                e.first()
                                    .map(|d| d.message.as_str())
                                    .unwrap_or("parse failed")
                            ),
                        ));
                        return Err(diags);
                    }
                };
                if !matches!(frag_doc.root, XmlNode::Element { .. }) {
                    diags.push(diag(
                        "OOX-E-078",
                        format!(
                            "xml_patch: append_child fragment for '{}' is not a single \
                             well-formed element root",
                            part
                        ),
                    ));
                    return Err(diags);
                }
                let mut ok = true;
                for path in &matches {
                    let Some(node) = resolve_path_mut(&mut doc.root, path) else {
                        ok = false;
                        break;
                    };
                    if let XmlNode::Element { children, .. } = node {
                        children.push(frag_doc.root.clone());
                    } else {
                        ok = false;
                        break;
                    }
                }
                ok
            }
            XmlPatchAction::Remove => {
                // Tree-corruption guard: never remove the document root.
                if matches.iter().any(|p| p.is_empty()) {
                    diags.push(diag(
                        "OOX-E-078",
                        format!(
                            "xml_patch: remove on '{}' targets the document root element — \
                             refusing (tree-corruption guard)",
                            part
                        ),
                    ));
                    return Err(diags);
                }
                // Collect (parent path, child index) pairs, skipping matches
                // whose ancestor was already removed (they left with it).
                // Matches arrive in document order, so ancestors precede
                // descendants.
                let mut removals: Vec<(Vec<usize>, usize)> = Vec::new();
                for path in &matches {
                    let child_idx = path[path.len() - 1];
                    let parent_path = &path[..path.len() - 1];
                    if resolve_path(&doc.root, parent_path).is_some() {
                        removals.push((parent_path.to_vec(), child_idx));
                    }
                }
                // Group by parent; remove each parent's children in
                // DESCENDING index order (removal shifts the higher indices).
                let mut by_parent: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
                for (parent_path, idx) in removals {
                    match by_parent.iter_mut().find(|(p, _)| *p == parent_path) {
                        Some((_, idxs)) => idxs.push(idx),
                        None => by_parent.push((parent_path, vec![idx])),
                    }
                }
                let mut ok = true;
                for (parent_path, mut idxs) in by_parent {
                    idxs.sort_unstable();
                    // The parent may be gone (an ancestor was removed).
                    let Some(parent) = resolve_path_mut(&mut doc.root, &parent_path) else {
                        continue;
                    };
                    let Some(children) = element_children_mut(parent) else {
                        ok = false;
                        break;
                    };
                    for idx in idxs.into_iter().rev() {
                        if idx < children.len() {
                            children.remove(idx);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                ok
            }
        };
        if !result {
            // A match vanished between evaluation and mutation (cannot happen
            // for a single op on a stable DOM — defensive, honest failure).
            diags.push(diag(
                "OOX-E-076",
                format!(
                    "xml_patch: xpath '{}' no longer resolves inside '{}' — refusing",
                    xpath, part
                ),
            ));
            return Err(diags);
        }

        doc.mark_dirty();
    }

    // 6. Re-serialize every touched part back into the working package.
    for (uri, doc) in docs.iter_mut() {
        let bytes = doc.to_bytes();
        if let Some(p) = pkg.parts.iter_mut().find(|p| &p.uri == uri) {
            p.data = bytes;
        }
    }

    Ok(Some(pkg))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------------
    // Fixture helpers
    // ------------------------------------------------------------------

    const DOC_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p w14:paraId="00000001"><w:r><w:t xml:space="preserve">Hello </w:t></w:r><w:r><w:t>World</w:t></w:r></w:p><w:p><w:r><w:t>Second</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>InTable</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#;

    fn parse_doc(xml: &str) -> XmlDocument {
        parse_xml(xml.as_bytes()).expect("fixture xml must parse")
    }

    fn op(part: &str, xpath: &str, action: XmlPatchAction) -> PatchOp {
        PatchOp::XmlPatch {
            part: part.to_string(),
            xpath: xpath.to_string(),
            action,
            xml: None,
            attrs: None,
        }
    }

    fn package_with(part_uri: &str, data: &[u8]) -> OpcPackage {
        OpcPackage {
            parts: vec![crate::opc::Part {
                uri: part_uri.to_string(),
                content_type: "application/xml".to_string(),
                data: data.to_vec(),
            }],
            content_types: BTreeMap::new(),
            relationships: BTreeMap::new(),
            diagnostics: Vec::new(),
        }
    }

    fn text_of(node: &XmlNode) -> String {
        match node {
            XmlNode::Element { children, .. } => {
                let mut s = String::new();
                for c in children {
                    s.push_str(&text_of(c));
                }
                s
            }
            XmlNode::Text { text, .. } => text.clone(),
            _ => String::new(),
        }
    }

    fn attr_of<'a>(node: &'a XmlNode, name: &str) -> Option<&'a str> {
        match node {
            XmlNode::Element { attributes, .. } => attributes
                .iter()
                .find(|(k, _)| k.local_name == name)
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    // ------------------------------------------------------------------
    // parse_xpath — accepted subset
    // ------------------------------------------------------------------

    #[test]
    fn parse_accepts_supported_paths() {
        for path in [
            "/w:document",
            "//w:p",
            "/w:document/w:body/w:p",
            "//w:body//w:r",
            "/*",
            "// *", // must FAIL (whitespace) — checked separately below
        ]
        .into_iter()
        .filter(|p| !p.contains(' '))
        {
            assert!(
                parse_xpath(path).is_ok(),
                "path {path:?} must parse (supported subset)"
            );
        }
        assert!(parse_xpath("//w:p[2]").is_ok());
        assert!(parse_xpath("//w:p[last()]").is_ok());
        assert!(parse_xpath("//w:p[1][2]").is_ok());
        assert!(parse_xpath("//w:t[@xml:space]").is_ok());
        assert!(parse_xpath("//w:t[@xml:space='preserve']").is_ok());
        assert!(parse_xpath("//w:t[@xml:space=\"preserve\"]").is_ok());
        assert!(parse_xpath("//w:p[@w14:paraId='00000001']").is_ok());
        assert!(parse_xpath("//c[@r=\"A1\"]").is_ok());
    }

    #[test]
    fn parse_rejects_unsupported_syntax() {
        // Every one of these MUST be a parse error (OOX-E-077 territory) —
        // never silently mis-evaluated.
        let bad = [
            "w:body",                  // relative first step (no leading marker)
            "",                        // empty
            "/",                       // marker only
            "//",                      // marker only
            "///w:p",                  // double slash marker twice
            "//w:p/..",                // parent axis
            "//w:p | //w:r",           // union
            "//w:p[position()=1]",     // function beyond last()
            "//w:p[contains(., 'x')]", // contains()
            "//w:t[text()='x']",       // text() step
            "//w:p[!=1]",              // != operator
            "//w:p[2<3]",              // < operator
            "//w:p[1>0]",              // > operator
            "//w:p[0]",                // position 0
            "//w:p[]",                 // empty predicate
            "//w:p[",                  // unterminated predicate
            "//w:p[@a='b]",            // unterminated value quote
            "//w:p[@a=b']",            // unquoted value
            "//w:p[@a=b]",             // unquoted value (no quote at all)
            "//w:p[@*]",               // attribute wildcard
            "//w:p[ ]",                // whitespace predicate
            " //w:p",                  // leading whitespace
            "//w:p ",                  // trailing whitespace
            "//w:p[1] garbage",        // trailing content
            "//@attr",                 // attribute step
            "//w:p[last()=1]",         // last() with comparison
            "//ancestor::w:p",         // axis syntax
        ];
        for path in bad {
            assert!(
                parse_xpath(path).is_err(),
                "path {path:?} must be REJECTED (unsupported syntax)"
            );
        }
    }

    // ------------------------------------------------------------------
    // eval_xpath — matching semantics
    // ------------------------------------------------------------------

    #[test]
    fn eval_child_versus_descendant() {
        let doc = parse_doc(DOC_XML);
        // /w:document → the root itself (child of the document node).
        let m = eval_xpath(&doc.root, &parse_xpath("/w:document").unwrap());
        assert_eq!(m, vec![Vec::<usize>::new()]);
        // /w:body → child of root.
        let m = eval_xpath(&doc.root, &parse_xpath("/w:document/w:body").unwrap());
        assert_eq!(m.len(), 1);
        // /w:p → children of root named p → NONE (the ps are inside body).
        let m = eval_xpath(&doc.root, &parse_xpath("/w:document/w:p").unwrap());
        assert!(m.is_empty(), "w:p is not a direct child of w:document");
        // //w:p → ALL paragraphs anywhere (document order), incl. in-table.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p").unwrap());
        assert_eq!(m.len(), 3, "two body paragraphs + one in-table");
        // //w:t → four text runs (Hello / World / Second / InTable).
        let m = eval_xpath(&doc.root, &parse_xpath("//w:t").unwrap());
        assert_eq!(m.len(), 4);
    }

    #[test]
    fn eval_prefixed_bare_and_star() {
        let doc = parse_doc(DOC_XML);
        // Prefixed name matches by qualified name.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p").unwrap());
        assert_eq!(m.len(), 3);
        // Bare name matches by LOCAL name regardless of prefix.
        let m = eval_xpath(&doc.root, &parse_xpath("//p").unwrap());
        assert_eq!(m.len(), 3, "bare p matches w:p");
        // A bare name that matches nothing.
        let m = eval_xpath(&doc.root, &parse_xpath("//nope").unwrap());
        assert!(m.is_empty());
        // '*' matches any element (root included for a leading //).
        let m = eval_xpath(&doc.root, &parse_xpath("//*").unwrap());
        assert!(m.len() > 10);
        assert_eq!(
            m[0],
            Vec::<usize>::new(),
            "the first element in document order is the root"
        );
        // '/\*' — star as a child step of the root.
        let m = eval_xpath(&doc.root, &parse_xpath("/*").unwrap());
        assert_eq!(m, vec![Vec::<usize>::new()]);
    }

    #[test]
    fn eval_positional_predicates() {
        let doc = parse_doc(DOC_XML);
        // [2] — second w:p in document order.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p[2]").unwrap());
        assert_eq!(m.len(), 1);
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert!(text_of(node).contains("Second"));
        // [last()] — the in-table paragraph is the last w:p.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p[last()]").unwrap());
        assert_eq!(m.len(), 1);
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert!(text_of(node).contains("InTable"));
        // Conjoined predicates apply SEQUENTIALLY (XPath 1.0 / libxml2-lxml
        // semantics, as documented): [1] keeps p1, then last() over the
        // 1-element set {p1} keeps p1.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p[1][last()]").unwrap());
        assert_eq!(m.len(), 1, "sequential predicates: [1][last()] == [1]");
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert!(text_of(node).contains("Hello"));
        // The reverse order differs: [last()][1] == [last()] (the in-table p).
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p[last()][1]").unwrap());
        assert_eq!(m.len(), 1);
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert!(text_of(node).contains("InTable"));
        // Out-of-range position → empty.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:p[9]").unwrap());
        assert!(m.is_empty());
        // Positional predicate over a multi-source step: //w:body//w:r[2].
        let m = eval_xpath(&doc.root, &parse_xpath("//w:body//w:r[2]").unwrap());
        assert_eq!(m.len(), 1);
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert_eq!(text_of(node), "World");
    }

    #[test]
    fn eval_attribute_predicates() {
        let doc = parse_doc(DOC_XML);
        // [@xml:space] — prefixed attribute name (stored whole by the parser).
        let m = eval_xpath(&doc.root, &parse_xpath("//w:t[@xml:space]").unwrap());
        assert_eq!(m.len(), 1);
        let node = resolve_path(&doc.root, &m[0]).unwrap();
        assert_eq!(text_of(node), "Hello ");
        // [@xml:space='preserve'] — single quotes.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:t[@xml:space='preserve']").unwrap(),
        );
        assert_eq!(m.len(), 1);
        // [@xml:space="preserve"] — double quotes.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:t[@xml:space=\"preserve\"]").unwrap(),
        );
        assert_eq!(m.len(), 1);
        // Wrong value → no match.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:t[@xml:space='other']").unwrap(),
        );
        assert!(m.is_empty());
        // [@w14:paraId='00000001'] — the first paragraph carries it.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:p[@w14:paraId='00000001']").unwrap(),
        );
        assert_eq!(m.len(), 1);
        // Conjoined predicates: has-attr AND value.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:t[@xml:space][@xml:space='preserve']").unwrap(),
        );
        assert_eq!(m.len(), 1);
        // Conjoined disagreement → empty.
        let m = eval_xpath(
            &doc.root,
            &parse_xpath("//w:t[@xml:space][@xml:space='nope']").unwrap(),
        );
        assert!(m.is_empty());
        // Bare attribute name with local-name semantics: [@space] matches
        // xml:space (stored whole; part after ':' is "space").
        let m = eval_xpath(&doc.root, &parse_xpath("//w:t[@space]").unwrap());
        assert_eq!(
            m.len(),
            1,
            "bare @space must match xml:space (local-name semantics)"
        );
        // A bare attribute name that matches nothing.
        let m = eval_xpath(&doc.root, &parse_xpath("//w:t[@nope]").unwrap());
        assert!(m.is_empty());
    }

    #[test]
    fn eval_deduplicates_overlapping_contexts() {
        let doc = parse_doc(DOC_XML);
        // //*//* — the second // re-walks every descendant; the node-set
        // dedupes (XPath semantics), so the result equals //* minus the root.
        let all = eval_xpath(&doc.root, &parse_xpath("//*").unwrap());
        let twice = eval_xpath(&doc.root, &parse_xpath("//*//*").unwrap());
        assert!(twice.len() < all.len());
        assert!(!twice.is_empty());
        for p in &twice {
            assert!(!p.is_empty(), "no root in a descendant-only set");
        }
    }

    // ------------------------------------------------------------------
    // apply_xml_patch_ops — set_attr
    // ------------------------------------------------------------------

    #[test]
    fn set_attr_inserts_new_attribute() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        let body = resolve_path(&doc.root, &[0]).unwrap();
        assert_eq!(attr_of(body, "w:guard"), Some("1"));
    }

    #[test]
    fn set_attr_replaces_existing_and_stays_byte_stable_on_identity() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        // Identity: write xml:space's CURRENT value back.
        let mut attrs = BTreeMap::new();
        attrs.insert("xml:space".to_string(), "preserve".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:t[@xml:space='preserve']".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        // The attribute must appear EXACTLY ONCE (no duplicate-attribute
        // corruption from a prefix-split key).
        let text = String::from_utf8_lossy(&out.parts[0].data);
        assert_eq!(text.matches("xml:space=").count(), 1);
        // And the part must still parse.
        parse_xml(&out.parts[0].data).expect("output must parse");
    }

    #[test]
    fn set_attr_applies_to_every_match() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "all".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:p".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        for p in eval_xpath(&doc.root, &parse_xpath("//w:p").unwrap()) {
            let node = resolve_path(&doc.root, &p).unwrap();
            assert_eq!(attr_of(node, "w:guard"), Some("all"));
        }
    }

    #[test]
    fn set_attr_without_attrs_refuses() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op("word/document.xml", "//w:body", XmlPatchAction::SetAttr)];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].code, "OOX-E-078");
        // Empty attrs map → same refusal.
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(BTreeMap::new()),
        }];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-078");
    }

    // ------------------------------------------------------------------
    // apply_xml_patch_ops — append_child
    // ------------------------------------------------------------------

    #[test]
    fn append_child_appends_last() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:p[1]".into(),
            action: XmlPatchAction::AppendChild,
            xml: Some(r#"<w:r><w:t xml:space="preserve"> appended</w:t></w:r>"#.to_string()),
            attrs: None,
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        let p1 = resolve_path(
            &doc.root,
            &eval_xpath(&doc.root, &parse_xpath("//w:p[1]").unwrap())[0],
        )
        .unwrap();
        let children = element_children(p1).unwrap();
        let last = children.last().unwrap();
        assert!(text_of(last).contains(" appended"));
        // The full paragraph text now carries the appended run.
        assert!(text_of(p1).ends_with("Hello World appended"));
    }

    #[test]
    fn append_child_refuses_multi_root_fragment() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:p[1]".into(),
            action: XmlPatchAction::AppendChild,
            xml: Some("<w:a/><w:b/>".to_string()),
            attrs: None,
        }];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-078");
        assert!(err[0].message.contains("single"));
    }

    #[test]
    fn append_child_refuses_missing_or_malformed_fragment() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        // Missing operand.
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:p[1]".into(),
            action: XmlPatchAction::AppendChild,
            xml: None,
            attrs: None,
        }];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-078");
        // Malformed fragment.
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:p[1]".into(),
            action: XmlPatchAction::AppendChild,
            xml: Some("<w:r><w:t>unclosed".to_string()),
            attrs: None,
        }];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-078");
    }

    // ------------------------------------------------------------------
    // apply_xml_patch_ops — remove
    // ------------------------------------------------------------------

    #[test]
    fn remove_middle_and_last_elements() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        // Remove the second paragraph (middle of the body-level ps).
        let ops = vec![op("word/document.xml", "//w:p[2]", XmlPatchAction::Remove)];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        let text = text_of(&doc.root);
        assert!(!text.contains("Second"));
        assert!(text.contains("Hello"));
        assert!(text.contains("InTable"));
        parse_xml(&out.parts[0].data).unwrap();
    }

    #[test]
    fn remove_multiple_siblings_under_same_parent() {
        // Both w:r runs of the first paragraph match; removing them in
        // ascending index order would corrupt the second — descending order
        // must remove BOTH cleanly.
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op(
            "word/document.xml",
            "//w:p[1]/w:r",
            XmlPatchAction::Remove,
        )];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        let p1 = resolve_path(&doc.root, &[0, 0]).unwrap();
        assert!(element_children(p1).unwrap().is_empty());
        parse_xml(&out.parts[0].data).unwrap();
    }

    #[test]
    fn remove_refuses_root() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op(
            "word/document.xml",
            "/w:document",
            XmlPatchAction::Remove,
        )];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-078");
        assert!(err[0].message.contains("root"));
    }

    // ------------------------------------------------------------------
    // apply_xml_patch_ops — refusals, policy, batching
    // ------------------------------------------------------------------

    #[test]
    fn missing_part_refuses_with_e075() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op("word/nope.xml", "//w:p", XmlPatchAction::Remove)];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-075");
        assert!(err[0].message.contains("word/nope.xml"));
    }

    #[test]
    fn leading_slash_part_is_normalized() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "/word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        assert_eq!(
            attr_of(resolve_path(&doc.root, &[0]).unwrap(), "w:guard"),
            Some("1")
        );
    }

    #[test]
    fn zero_match_refuses_with_e076() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op("word/document.xml", "//w:nope", XmlPatchAction::Remove)];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-076");
        assert!(err[0].message.contains("silent no-op"));
    }

    #[test]
    fn malformed_xpath_refuses_with_e077() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![op("word/document.xml", "w:body", XmlPatchAction::Remove)];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-077");
    }

    #[test]
    fn policy_denial_refuses_with_e079() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let policy = EditPolicy {
            allowed_parts: vec!["word/never.xml".to_string()],
            denied_actions: vec![],
            max_parts_modified: None,
        };
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some({
                let mut m = BTreeMap::new();
                m.insert("w:guard".to_string(), "1".to_string());
                m
            }),
        }];
        let err = apply_xml_patch_ops(&pkg, &ops, Some(&policy)).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-079");
        assert!(err[0].message.contains("word/document.xml"));
    }

    #[test]
    fn policy_allowing_the_part_permits() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let policy = EditPolicy {
            allowed_parts: vec!["**".to_string()],
            denied_actions: vec![],
            max_parts_modified: None,
        };
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, Some(&policy))
            .unwrap()
            .unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        assert_eq!(
            attr_of(resolve_path(&doc.root, &[0]).unwrap(), "w:guard"),
            Some("1")
        );
    }

    #[test]
    fn no_xml_patch_ops_returns_none() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let ops = vec![PatchOp::Delete {
            elem: gp_core::ir::ElementId::from_str("para:0"),
        }];
        assert!(apply_xml_patch_ops(&pkg, &ops, None).unwrap().is_none());
        // Empty batch → None as well.
        assert!(apply_xml_patch_ops(&pkg, &[], None).unwrap().is_none());
    }

    #[test]
    fn batch_is_atomic_and_sequential() {
        let pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        // Op 1: set an attribute on //w:p[1]; op 2 (good): remove //w:p[3];
        // op 3 (bad): zero-match xpath → the WHOLE batch must fail and the
        // original package must be untouched.
        let ops = vec![
            PatchOp::XmlPatch {
                part: "word/document.xml".into(),
                xpath: "//w:p[1]".into(),
                action: XmlPatchAction::SetAttr,
                xml: None,
                attrs: Some(attrs),
            },
            op("word/document.xml", "//w:p[3]", XmlPatchAction::Remove),
            op("word/document.xml", "//w:nope", XmlPatchAction::Remove),
        ];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert_eq!(err[0].code, "OOX-E-076");
        // Original package untouched.
        assert_eq!(pkg.parts[0].data, DOC_XML.as_bytes());

        // Sequential semantics: set w:guard on //w:p[1], then REMOVE
        // //w:p[1] — the attribute edit rides along with the removed node.
        let ops = vec![
            PatchOp::XmlPatch {
                part: "word/document.xml".into(),
                xpath: "//w:p[1]".into(),
                action: XmlPatchAction::SetAttr,
                xml: None,
                attrs: Some({
                    let mut m = BTreeMap::new();
                    m.insert("w:guard".to_string(), "1".to_string());
                    m
                }),
            },
            op("word/document.xml", "//w:p[1]", XmlPatchAction::Remove),
        ];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        let doc = parse_xml(&out.parts[0].data).unwrap();
        let text = text_of(&doc.root);
        assert!(!text.contains("Hello"), "the guarded paragraph was removed");
        assert!(text.contains("Second"));
    }

    #[test]
    fn untouched_parts_keep_their_bytes() {
        let mut pkg = package_with("word/document.xml", DOC_XML.as_bytes());
        pkg.parts.push(crate::opc::Part {
            uri: "docProps/core.xml".into(),
            content_type: "application/xml".into(),
            data: b"<cp:coreProperties/>".to_vec(),
        });
        let mut attrs = BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        let ops = vec![PatchOp::XmlPatch {
            part: "word/document.xml".into(),
            xpath: "//w:body".into(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        }];
        let out = apply_xml_patch_ops(&pkg, &ops, None).unwrap().unwrap();
        assert_eq!(out.parts[1].data, b"<cp:coreProperties/>");
        // The original package is never mutated.
        assert_eq!(pkg.parts[0].data, DOC_XML.as_bytes());
    }

    #[test]
    fn unparsable_part_propagates_parser_diagnostics() {
        // A target part that does not parse: the failure must propagate the
        // PARSER's own diagnostics (OOX-E-002 from xml.rs) — never a silent
        // skip, never a fabricated code (INV-2).
        let pkg = package_with("word/document.xml", b"<w:document><unclosed></w:document>");
        let ops = vec![op("word/document.xml", "//w:p", XmlPatchAction::Remove)];
        let err = apply_xml_patch_ops(&pkg, &ops, None).unwrap_err();
        assert!(!err.is_empty(), "parser diagnostics must propagate");
        assert!(
            err.iter().any(|d| d.code == "OOX-E-002"),
            "expected the xml parser's OOX-E-002, got {:?}",
            err.iter().map(|d| d.code.as_str()).collect::<Vec<_>>()
        );
        // The original package is untouched on failure.
        assert_eq!(pkg.parts[0].data, b"<w:document><unclosed></w:document>");
    }
}
