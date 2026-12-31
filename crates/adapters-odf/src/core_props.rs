// SPDX-License-Identifier: MIT OR Apache-2.0
//! ODF core document properties — meta.xml read/write
//! (alignment-audit §9.5 B1 / §10.5 C2 read+write completion).
//!
//! READ: [`read_core_props`] parses `meta.xml` (the ODF package's
//! metadata part) into a [`gp_core::ir::Properties`]: `dc:title` →
//! title, `dc:description` → description, `dc:subject` → subject,
//! `meta:keyword` → keywords (first non-empty wins — the read surface is
//! a single string), `dc:creator` → creator (falling back to
//! `meta:initial-creator`, the ODF-1.0 spelling LibreOffice keeps
//! writing alongside), `meta:creation-date` → created, `dc:date` →
//! modified, `meta:print-date` → last_printed, `dc:language` → language.
//! The spec shape (ODF 1.1+, what pandoc and LibreOffice emit) nests the
//! terms in an `<office:meta>` container inside the
//! `<office:document-meta>` root; the legacy ODF 1.0 `office:meta` root
//! and flat direct-child terms are accepted too (all three shapes are
//! scanned in document order).  Empty elements (pandoc's meta.xml
//! template ships empty `<dc:title></dc:title>` elements) and
//! whitespace-only text are skipped; a package without meta.xml — or one
//! carrying no recognised element — yields `None` (honest "no properties
//! recorded", never a fabricated empty record).
//!
//! WRITE: [`MetaPatch`] routes the `SetCoreProps` patch op for
//! odt/ods/odp — the C2 docx/xlsx/pptx route's ODF counterpart, applied
//! to the meta.xml DOM with the house span-mutation primitives
//! ([`crate::patch::apply_span_mutations`]).  Per-operand semantics
//! (mirroring `adapters_ooxml::core_props`):
//! - `title`/`description`/`subject`/`keywords`/`creator`: the term is
//!   replaced in place when the element exists (the whole element span
//!   is rewritten, so pandoc's empty elements and multi-child content
//!   alike are handled; repeated terms like `meta:keyword` collapse to
//!   the single supplied value — extras are deleted), otherwise
//!   appended at its canonical position inside the `<office:meta>`
//!   container (a `document-meta` root without the container gets one
//!   created);
//! - `created`/`modified`: date terms; `modified` refreshes `dc:date`
//!   to the current UTC instant when the operand is absent (the OOXML
//!   route's `dcterms:modified` editor-save refresh), `created`
//!   refreshes `meta:creation-date`;
//! - `creator` writes `dc:creator` only; `meta:initial-creator` keeps
//!   the original author (ODF's creation/authorship distinction);
//! - `category`/`revision`/`last_modified_by` have no ODF meta.xml
//!   equivalent → the whole op refuses `ODF-E-022` (the existing
//!   operand-applicability code, atomically with the batch — never a
//!   partial apply);
//! - an op carrying no operand at all is a no-op refusal (`ODF-E-022`);
//! - W3CDTF dates are validated with a self-contained check (the
//!   workspace DAG forbids adapters-odf depending on adapters-ooxml);
//!   the current-UTC stamp uses `SystemTime` directly (zero new deps).
//!
//! A package whose meta.xml is missing (the `_base_odt/_base_ods/
//! _base_odp` pyoracle fixtures) gets a fresh meta.xml part built by
//! [`build_meta_xml`] — the executor's `OdfMutation::Add` wires the
//! manifest entry.  Unrelated meta.xml children (generator,
//! editing-duration, custom metadata) are never touched.
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::Properties;
use gp_core::patch::PatchOp;

use crate::manifest::OdfPackage;
use crate::patch::{apply_span_mutations, MutationKind, SpanMutation};
use crate::xml::{parse_xml, ByteSpan, TagName, XmlNode};

/// The meta.xml part name (ZIP-level path) this module reads/writes.
pub const META_PART: &str = "meta.xml";

/// The ODF media type of a meta.xml part (ODF 1.2 §3.3; the manifest
/// entry a created part carries).
pub const META_MEDIA_TYPE: &str = "application/vnd.oasis.opendocument.meta+xml";

// ---------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------

/// Read `meta.xml` from a parsed ODF package into IR properties.
///
/// Returns `None` when the package carries no meta.xml, the part does
/// not parse, or no recognised element carries text (an honest "no
/// properties recorded" — callers keep `properties: None`).  The root
/// may be `office:document-meta` (ODF 1.1+) or the legacy ODF 1.0
/// `office:meta`; the spec shape nests the terms in an `<office:meta>`
/// container inside the root (pandoc and LibreOffice both emit it), and
/// flat direct-child terms are accepted too — every shape is scanned in
/// document order.
pub fn read_core_props(package: &OdfPackage) -> Option<Properties> {
    let meta = package.parts.iter().find(|p| p.path == META_PART)?;
    let doc = parse_xml(&meta.data).ok()?;
    let root = match &doc.root {
        XmlNode::Element { name, .. }
            if name.local_name == "document-meta" || name.local_name == "meta" =>
        {
            &doc.root
        }
        _ => return None,
    };
    let XmlNode::Element { children, .. } = root else {
        return None;
    };

    // Term candidates in document order: the root's direct children,
    // with any `<office:meta>` container expanded in place (the ODF
    // 1.1+ spec shape — the container itself is not a term).
    let mut candidates: Vec<&XmlNode> = Vec::new();
    for el in children {
        match el {
            XmlNode::Element {
                name,
                children: kids,
                ..
            } if name.local_name == "meta" => {
                candidates.extend(kids.iter());
            }
            other => candidates.push(other),
        }
    }

    let mut props = Properties::default();
    let mut seen = false;
    // dc:creator and meta:initial-creator are collected separately —
    // document order does not decide the winner (LibreOffice writes
    // initial-creator BEFORE creator; dc:creator always wins).
    let mut creator: Option<String> = None;
    let mut initial_creator: Option<String> = None;
    for el in candidates {
        let XmlNode::Element {
            name,
            children: kids,
            ..
        } = el
        else {
            continue;
        };
        // Empty elements (pandoc's template) and whitespace-only text
        // carry no record — skip, never surface an empty string.
        let text = element_text(kids);
        if text.trim().is_empty() {
            continue;
        }
        match name.local_name.as_str() {
            "title" => {
                props.title = Some(text);
                seen = true;
            }
            "description" => {
                props.description = Some(text);
                seen = true;
            }
            "subject" => {
                props.subject = Some(text);
                seen = true;
            }
            "keyword" => {
                // meta:keyword may repeat; the first non-empty wins (the
                // read surface is a single string).
                if props.keywords.is_none() {
                    props.keywords = Some(text);
                    seen = true;
                }
            }
            "creator" => {
                if creator.is_none() {
                    creator = Some(text);
                    seen = true;
                }
            }
            "initial-creator" => {
                // Fallback only: dc:creator (when present) wins — the
                // ODF creation/authorship distinction.
                if initial_creator.is_none() {
                    initial_creator = Some(text);
                    seen = true;
                }
            }
            "creation-date" => {
                props.created = Some(text);
                seen = true;
            }
            "date" => {
                props.modified = Some(text);
                seen = true;
            }
            "print-date" => {
                props.last_printed = Some(text);
                seen = true;
            }
            "language" => {
                props.language = Some(text);
                seen = true;
            }
            _ => {}
        }
    }
    props.creator = creator.or(initial_creator);
    seen.then_some(props)
}

/// Concatenate all descendant text of an element's children (the
/// readers' `element_text` convention).
fn element_text(children: &[XmlNode]) -> String {
    let mut out = String::new();
    collect_text(children, &mut out);
    out
}

fn collect_text(nodes: &[XmlNode], out: &mut String) {
    for node in nodes {
        match node {
            XmlNode::Text { text, .. } => out.push_str(text),
            XmlNode::Element { children, .. } => collect_text(children, out),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Write — validation
// ---------------------------------------------------------------------------

/// Canonical `office:document-meta` child order (ODF 1.2 §4.3.2
/// document-meta TOC order) — appended elements land in spec position.
pub const CANONICAL_ORDER: &[&str] = &[
    "generator",
    "title",
    "description",
    "subject",
    "keyword",
    "initial-creator",
    "creator",
    "printed-by",
    "creation-date",
    "date",
    "print-date",
    "template",
    "auto-reload-time",
    "hyperlink-behaviour",
    "language",
    "editing-cycles",
    "editing-duration",
    "document-statistic",
    // Custom user-defined metadata sorts last (unknown → usize::MAX).
];

/// Canonical-position index of a local name (`usize::MAX` = unknown —
/// sorts after every known term).
fn canonical_index(local: &str) -> usize {
    CANONICAL_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// One resolved meta.xml term update (validated at plan time, applied
/// against the meta.xml DOM at execute time — mirroring the
/// `adapters-ooxml` CorePropsPatch flow).
#[derive(Debug, Clone, PartialEq)]
pub struct MetaTermPatch {
    /// The dc:/meta: local name this term maps to (`title`,
    /// `description`, `subject`, `keyword`, `creator`, `creation-date`,
    /// `date`, `print-date`, `language`).
    pub local: &'static str,
    /// New text value.
    pub value: String,
}

/// The `ODF-E-022` refusal diagnostic for a core-props operand.
fn refusal(reason: &str) -> Diagnostic {
    Diagnostic::new(
        "ODF-E-022",
        Severity::Error,
        format!("set_core_props: refusing — {reason}"),
    )
}

/// Validate + resolve one `SetCoreProps` op into term patches, in
/// canonical order.
///
/// Refusals (all `ODF-E-022` — the existing operand-applicability code,
/// consistent with the C2 audit decision to reuse rather than mint new
/// codes): an operand with no ODF meta.xml equivalent (`category`,
/// `revision`, `last_modified_by`), a date that fails W3CDTF validation
/// (see [`is_valid_w3cdtf`], a self-contained copy of the OOXML route's
/// check), or an op carrying no operand at all (a no-op is refused,
/// never silently applied).
pub fn meta_terms_from_op(op: &PatchOp) -> Result<Vec<MetaTermPatch>, Vec<Diagnostic>> {
    let (
        title,
        creator,
        subject,
        description,
        keywords,
        category,
        last_modified_by,
        revision,
        created,
        modified,
        last_printed,
        language,
    ) = match op {
        PatchOp::SetCoreProps {
            title,
            creator,
            subject,
            description,
            keywords,
            category,
            last_modified_by,
            revision,
            created,
            modified,
            last_printed,
            language,
        } => (
            title.as_deref(),
            creator.as_deref(),
            subject.as_deref(),
            description.as_deref(),
            keywords.as_deref(),
            category.as_deref(),
            last_modified_by.as_deref(),
            *revision,
            created.as_deref(),
            modified.as_deref(),
            last_printed.as_deref(),
            language.as_deref(),
        ),
        _ => return Err(vec![refusal("internal: expected a set_core_props op")]),
    };

    // No ODF meta.xml equivalent — the whole op refuses atomically
    // (INV-2: never partially applied).
    if category.is_some() {
        return Err(vec![refusal(
            "operand `category` has no ODF meta.xml equivalent (no dc:/meta: term carries a category)",
        )]);
    }
    if revision.is_some() {
        return Err(vec![refusal(
            "operand `revision` has no ODF meta.xml equivalent (no dc:/meta: term carries a revision number)",
        )]);
    }
    if last_modified_by.is_some() {
        return Err(vec![refusal(
            "operand `last_modified_by` has no ODF meta.xml equivalent (no dc:/meta: term carries the last-saver identity)",
        )]);
    }

    if title.is_none()
        && creator.is_none()
        && subject.is_none()
        && description.is_none()
        && keywords.is_none()
        && created.is_none()
        && modified.is_none()
        && last_printed.is_none()
        && language.is_none()
    {
        return Err(vec![refusal(
            "op carries no property fields — nothing to set (ambiguous input, never a silent no-op)",
        )]);
    }

    for (field, value) in [
        ("created", created),
        ("modified", modified),
        ("last_printed", last_printed),
    ] {
        if let Some(v) = value {
            if !is_valid_w3cdtf(v) {
                return Err(vec![refusal(&format!(
                    "invalid W3CDTF datetime '{}' for '{}' — expected \
                     YYYY-MM-DDTHH:MM:SS (fractional seconds and a Z / \
                     ±HH:MM / ±HHMM UTC offset allowed)",
                    v, field
                ))]);
            }
        }
    }

    // Canonical order: title, description, subject, keyword, creator,
    // creation-date, date, print-date, language.  `modified` with no
    // operand refreshes `dc:date` to the current UTC instant (the OOXML
    // route's editor-save semantics).
    let mut terms = Vec::new();
    let mut push = |local: &'static str, value: &str| {
        terms.push(MetaTermPatch {
            local,
            value: value.to_string(),
        });
    };
    if let Some(v) = title {
        push("title", v);
    }
    if let Some(v) = description {
        push("description", v);
    }
    if let Some(v) = subject {
        push("subject", v);
    }
    if let Some(v) = keywords {
        push("keyword", v);
    }
    if let Some(v) = creator {
        push("creator", v);
    }
    if let Some(v) = created {
        push("creation-date", v);
    }
    match modified {
        Some(v) => push("date", v),
        None => push("date", &now_w3cdtf()),
    }
    if let Some(v) = last_printed {
        push("print-date", v);
    }
    if let Some(v) = language {
        push("language", v);
    }
    Ok(terms)
}

/// A validated meta.xml write plan for one document (the merged operand
/// set of a batch's `SetCoreProps` ops, canonical order).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetaPatch {
    /// Resolved term updates, canonical order, last-write-wins per term.
    pub terms: Vec<MetaTermPatch>,
}

impl MetaPatch {
    /// Merge one op's resolved terms into the plan: last-write-wins per
    /// term (matching the OOXML route's sequential DOM application),
    /// then re-sort canonically.
    pub fn merge(&mut self, terms: Vec<MetaTermPatch>) {
        for term in terms {
            match self.terms.iter_mut().find(|m| m.local == term.local) {
                Some(slot) => slot.value = term.value,
                None => self.terms.push(term),
            }
        }
        self.terms.sort_by_key(|t| canonical_index(t.local));
    }

    /// Whether any term is set (an all-None batch skips the surgery —
    /// though [`meta_terms_from_op`] already refuses empty ops, the
    /// executor double-gates here for the mixed-batch case).
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// W3CDTF / RFC 3339 `date-time` validation — a self-contained copy of
/// `adapters_ooxml::core_props::is_valid_w3cdtf` (the workspace
/// dependency DAG forbids adapters-odf depending on adapters-ooxml).
///
/// Accepted: `YYYY-MM-DDTHH:MM:SS` with optional fractional seconds and
/// an optional UTC offset (`Z`, `±HH:MM`, `±HHMM`).  The calendar date
/// is range-checked (month 1–12, day against the month length incl.
/// leap years); hour ≤ 23, minute ≤ 59, second ≤ 59.
pub fn is_valid_w3cdtf(s: &str) -> bool {
    let b = s.as_bytes();
    // Date: YYYY-MM-DD (10 bytes).
    if b.len() < 19
        || !b.iter().take(4).all(|c| c.is_ascii_digit())
        || b[4] != b'-'
        || !b[5..7].iter().all(|c| c.is_ascii_digit())
        || b[7] != b'-'
        || !b[8..10].iter().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let year: i32 = s[0..4].parse().unwrap_or(i32::MIN);
    let month: u32 = s[5..7].parse().unwrap_or(0);
    let day: u32 = s[8..10].parse().unwrap_or(0);
    if !(1..=12).contains(&month) {
        return false;
    }
    if day < 1 || day > days_in_month(year, month) {
        return false;
    }
    // Time: THH:MM:SS (bytes 10..19).
    if (b[10] != b'T' && b[10] != b't')
        || !b[11..13].iter().all(|c| c.is_ascii_digit())
        || b[13] != b':'
        || !b[14..16].iter().all(|c| c.is_ascii_digit())
        || b[16] != b':'
        || !b[17..19].iter().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    let hour: u32 = s[11..13].parse().unwrap_or(99);
    let minute: u32 = s[14..16].parse().unwrap_or(99);
    let second: u32 = s[17..19].parse().unwrap_or(99);
    if hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    let mut i = 19;
    // Optional fractional seconds: "." 1*DIGIT.
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    // Optional UTC offset: Z / z / ±HH:MM / ±HHMM.
    if i == b.len() {
        return true;
    }
    match b[i] {
        b'Z' | b'z' => i + 1 == b.len(),
        b'+' | b'-' => {
            i += 1;
            // ±HH:MM (6 bytes) or ±HHMM (4 bytes).
            (i + 5 == b.len()
                && b[i + 2] == b':'
                && b[i..i + 2].iter().all(|c| c.is_ascii_digit())
                && b[i + 3..i + 5].iter().all(|c| c.is_ascii_digit()))
                || (i + 4 == b.len()
                    && b[i..i + 2].iter().all(|c| c.is_ascii_digit())
                    && b[i + 2..i + 4].iter().all(|c| c.is_ascii_digit()))
        }
        _ => false,
    }
}

fn is_leap_year(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Current UTC time as W3CDTF (`YYYY-MM-DDTHH:MM:SSZ`) — no chrono
/// dependency (seconds-since-epoch split with a leap-year year walk,
/// the same approach `adapters_ooxml::executor::utc_now_iso` uses).
pub fn now_w3cdtf() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let secs_since = secs % 253402300800; // year ~9999 wrap
    let time_of_day = secs_since % 86400;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;
    let days_from_epoch = secs_since / 86400;
    let mut y: i64 = 1970;
    let mut remaining_days = days_from_epoch;
    loop {
        let days_in_year = if is_leap_year(y as i32) { 366 } else { 365 };
        if remaining_days < days_in_year {
            break;
        }
        remaining_days -= days_in_year;
        y += 1;
    }
    let month_days = [
        31,
        if is_leap_year(y as i32) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 0usize;
    while m < 12 && remaining_days >= month_days[m] as u64 {
        remaining_days -= month_days[m] as u64;
        m += 1;
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m + 1,
        remaining_days + 1,
        hours,
        minutes,
        seconds
    )
}

// ---------------------------------------------------------------------------
// Write — application
// ---------------------------------------------------------------------------

/// The namespace prefix an appended term element must carry.
fn prefix_for(local: &str) -> &'static str {
    match local {
        "title" | "description" | "subject" | "creator" | "date" | "language" => "dc",
        // keyword / initial-creator / creation-date / print-date / …
        _ => "meta",
    }
}

/// Escape text for XML character-data content (`&`, `<`, `>` — the
/// house convention; attribute quoting is not needed for text nodes).
fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Render one meta.xml term element (empty value → paired empty
/// element, matching pandoc's `<dc:title></dc:title>` shape).
fn render_term(prefix: &str, local: &str, value: &str) -> String {
    if value.is_empty() {
        format!("<{prefix}:{local}></{prefix}:{local}>")
    } else {
        format!(
            "<{prefix}:{local}>{}</{prefix}:{local}>",
            escape_text(value)
        )
    }
}

/// Build the [`XmlNode`] for an inserted term element (the patch
/// primitives serialize `XmlNode::to_bytes`, which writes text raw —
/// the value is pre-escaped via [`escape_text`] inside a text child).
/// An empty value still gets a (empty) text child, so the serializer
/// emits the paired `<dc:title></dc:title>` form — matching
/// [`render_term`]'s replacement shape and pandoc's empty-element
/// convention (a childless node would serialize self-closing).
fn term_node(prefix: &str, local: &str, value: &str) -> XmlNode {
    XmlNode::Element {
        name: TagName {
            prefix: Some(prefix.to_string()),
            local_name: local.to_string(),
            namespace_uri: None,
        },
        attributes: Default::default(),
        namespaces: vec![],
        children: vec![XmlNode::Text {
            text: escape_text(value),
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

/// Apply a [`MetaPatch`] to meta.xml bytes, returning the new bytes.
///
/// The merge target is the `<office:meta>` container inside the
/// `<office:document-meta>` root (the ODF 1.1+ spec shape pandoc and
/// LibreOffice emit); a legacy `<office:meta>` root merges into itself.
/// Existing terms are replaced in place (the whole element span is
/// rewritten — empty elements, multi-child content, and repeated terms
/// alike; repeated occurrences collapse to the first, the extras are
/// deleted).  Missing terms are appended at canonical position; a
/// `document-meta` root WITHOUT the container (malformed input) gets one
/// created for the appended terms, and flat direct-child terms are
/// replaced in place.  The `dc`/`meta` prefixes must resolve on the
/// document for appended terms (a meta.xml that declares neither refuses
/// `ODF-E-022` — an undeclared prefix would produce markup no parser
/// accepts).
pub fn apply_meta_patch(bytes: &[u8], patch: &MetaPatch) -> Result<Vec<u8>, Vec<Diagnostic>> {
    if patch.is_empty() {
        return Ok(bytes.to_vec());
    }
    let doc = parse_xml(bytes).map_err(|diags| {
        let mut d = diags;
        d.push(Diagnostic::new(
            "ODF-E-022",
            Severity::Error,
            "meta.xml could not be parsed for a core-props write".to_string(),
        ));
        d
    })?;
    let root = child_element(&doc.root, "document-meta")
        .or_else(|| child_element(&doc.root, "meta"))
        .ok_or_else(|| {
            vec![refusal(
                "meta.xml has no <office:document-meta> (or legacy <office:meta>) root — \
                 refusing the core-props write",
            )]
        })?;
    let (root_children, root_prefix, container) = match root {
        XmlNode::Element { name, children, .. } => {
            if name.local_name == "meta" {
                // Legacy ODF 1.0 root — the terms are its direct children.
                (children.as_slice(), name.prefix.clone(), Some(root))
            } else {
                // ODF 1.1+ document-meta — the spec shape nests the terms
                // in an <office:meta> container.  A root without one is
                // malformed: merge against the direct children and create
                // the container for whatever is missing.
                let found = children.iter().find(
                    |c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "meta"),
                );
                match found {
                    Some(c @ XmlNode::Element { children, .. }) => {
                        (children.as_slice(), name.prefix.clone(), Some(c))
                    }
                    _ => (children.as_slice(), name.prefix.clone(), None),
                }
            }
        }
        _ => {
            return Err(vec![refusal(
                "meta.xml root is not an element — refusing the core-props write",
            )])
        }
    };

    // The children the replace/append passes address: the container's
    // when it exists, the root's direct children otherwise.
    let merge_children: &[XmlNode] = container.map_or(root_children, |c| match c {
        XmlNode::Element { children, .. } => children.as_slice(),
        _ => root_children,
    });

    // Appended terms need their prefix declared on the document.
    let mut appends: Vec<&MetaTermPatch> = Vec::new();
    for term in &patch.terms {
        let exists = merge_children.iter().any(|c| match c {
            XmlNode::Element { name, .. } => name.local_name == term.local,
            _ => false,
        });
        if !exists {
            let prefix = prefix_for(term.local);
            if doc.resolve_ns(prefix).is_none() {
                return Err(vec![refusal(&format!(
                    "meta.xml does not declare the `{prefix}` namespace prefix — the \
                     `{}` term cannot be appended",
                    term.local
                ))]);
            }
            appends.push(term);
        }
    }

    let mut mutations: Vec<SpanMutation> = Vec::new();

    // ── Replace existing terms (whole-element span rewrite) ────────
    for term in &patch.terms {
        let occurrences: Vec<&XmlNode> = merge_children
            .iter()
            .filter(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == term.local))
            .collect();
        let Some(first) = occurrences.first() else {
            continue; // missing → append pass below
        };
        let XmlNode::Element { name, span, .. } = first else {
            continue;
        };
        let prefix = name.prefix.as_deref().unwrap_or("dc");
        let rendered = render_term(prefix, term.local, &term.value);
        mutations.push(SpanMutation {
            span: span.clone(),
            kind: MutationKind::ReplaceText(rendered),
        });
        // Repeated terms collapse to the single supplied value: the
        // extra occurrences are deleted (their spans live in the same
        // byte space; right-to-left application keeps them valid).
        for extra in &occurrences[1..] {
            if let XmlNode::Element { span, .. } = extra {
                mutations.push(SpanMutation {
                    span: span.clone(),
                    kind: MutationKind::DeleteNode,
                });
            }
        }
    }

    // ── Append missing terms at canonical position ─────────────────
    if let Some(container) = container {
        // Push in REVERSE canonical order: two appends anchored at the
        // same offset apply in mutation-vector order (the patch engine's
        // stable right-to-left sort), so reverse order yields canonical
        // document order.
        appends.sort_by_key(|t| std::cmp::Reverse(canonical_index(t.local)));
        for term in appends {
            let idx = canonical_index(term.local);
            // Insert before the first existing child element that sorts
            // AFTER this term (or before the container's closing tag
            // when none).
            let target = merge_children
                .iter()
                .find(|c| {
                    matches!(
                        c,
                        XmlNode::Element { name, .. }
                            if canonical_index(&name.local_name) > idx
                    )
                })
                .and_then(element_span)
                .unwrap_or_else(|| before_closing_tag(container));
            mutations.push(SpanMutation {
                span: ByteSpan {
                    offset: target,
                    length: 0,
                },
                kind: MutationKind::InsertNode(term_node(
                    prefix_for(term.local),
                    term.local,
                    &term.value,
                )),
            });
        }
    } else if !appends.is_empty() {
        // Malformed document-meta without the container: create one
        // carrying every appended term (canonical order — `patch.terms`
        // is already sorted) and insert it before the root's closing
        // tag.  The office prefix comes from the root's own qname.
        let prefix = root_prefix.as_deref().unwrap_or("office");
        let container_node = XmlNode::Element {
            name: TagName {
                prefix: Some(prefix.to_string()),
                local_name: "meta".to_string(),
                namespace_uri: None,
            },
            attributes: Default::default(),
            namespaces: vec![],
            children: appends
                .iter()
                .map(|t| term_node(prefix_for(t.local), t.local, &t.value))
                .collect(),
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        };
        mutations.push(SpanMutation {
            span: ByteSpan {
                offset: before_closing_tag(root),
                length: 0,
            },
            kind: MutationKind::InsertNode(container_node),
        });
    }

    let result = apply_span_mutations(doc, mutations).map_err(|diags| {
        let mut d = diags;
        d.push(Diagnostic::new(
            "ODF-E-022",
            Severity::Error,
            "meta.xml core-props span mutation failed".to_string(),
        ));
        d
    })?;
    Ok(result.document.to_bytes())
}

/// The byte offset just before a root element's closing tag
/// (`</qname>` — `qname.len() + 3` bytes).
fn before_closing_tag(root: &XmlNode) -> usize {
    if let XmlNode::Element { name, span, .. } = root {
        span.end().saturating_sub(name.qname().len() + 3)
    } else {
        0
    }
}

fn element_span(node: &XmlNode) -> Option<usize> {
    match node {
        XmlNode::Element { span, .. } => Some(span.offset),
        _ => None,
    }
}

fn child_element<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    match node {
        XmlNode::Element { name, .. } if name.local_name == local => Some(node),
        _ => None,
    }
}

/// Build a fresh meta.xml part for packages that lack one (the write
/// path's create arm — mirrors `adapters_ooxml::core_props`'s
/// build-core surgery).  `dc:date`/`meta:creation-date` are stamped
/// with the current instant when the terms do not carry them (the
/// create path always records both dates, like every real-world
/// generator).
pub fn build_meta_xml(terms: &[MetaTermPatch], generator: Option<&str>) -> Vec<u8> {
    let now = now_w3cdtf();
    let mut body = String::new();
    if let Some(gen) = generator {
        body.push_str(&format!(
            "    <meta:generator>{}</meta:generator>\n",
            escape_text(gen)
        ));
    }
    for term in terms {
        let prefix = prefix_for(term.local);
        body.push_str(&format!(
            "    <{prefix}:{term_local}>{}</{prefix}:{term_local}>\n",
            escape_text(&term.value),
            term_local = term.local
        ));
    }
    if !terms.iter().any(|t| t.local == "creation-date") {
        body.push_str(&format!(
            "    <meta:creation-date>{now}</meta:creation-date>\n"
        ));
    }
    if !terms.iter().any(|t| t.local == "date") {
        body.push_str(&format!("    <dc:date>{now}</dc:date>\n"));
    }
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<office:document-meta\n",
            "    xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"\n",
            "    xmlns:meta=\"urn:oasis:names:tc:opendocument:xmlns:meta:1.0\"\n",
            "    xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n",
            "    office:version=\"1.2\">\n",
            "  <office:meta>\n",
            "{body}",
            "  </office:meta>\n",
            "</office:document-meta>\n"
        ),
        body = body
    )
    .into_bytes()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{OdfPackage, OdfPart};

    fn pkg_with_meta(xml: &[u8]) -> OdfPackage {
        OdfPackage {
            parts: vec![OdfPart {
                path: META_PART.to_string(),
                content_type: "text/xml".to_string(),
                data: xml.to_vec(),
            }],
            manifest: None,
            diagnostics: vec![],
        }
    }

    // The real pandoc 3.7.0.2 shape: terms nested in <office:meta>
    // inside the <office:document-meta> root (captured from
    // `pandoc -o test.odt`), including its empty template elements.
    const PANDOC_META: &[u8] = br#"<?xml version="1.0" encoding="utf-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.3">
  <office:meta>
    <meta:generator>Pandoc/3.7.0.2</meta:generator>
    <dc:title></dc:title>
    <dc:description></dc:description>
    <dc:subject></dc:subject>
    <meta:keyword></meta:keyword>
    <meta:initial-creator></meta:initial-creator>
    <dc:creator></dc:creator>
    <meta:creation-date>2026-12-20T04:11:52Z</meta:creation-date>
    <dc:date>2026-12-20T04:11:52Z</dc:date>
  </office:meta>
</office:document-meta>"#;

    const FILLED_META: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2">
  <office:meta>
    <dc:title>My Title</dc:title>
    <dc:description>A description</dc:description>
    <dc:subject>Subject Here</dc:subject>
    <meta:keyword>alpha</meta:keyword>
    <meta:keyword>beta</meta:keyword>
    <meta:initial-creator>First Author</meta:initial-creator>
    <dc:creator>Current Author</dc:creator>
    <meta:creation-date>2026-01-01T00:00:00Z</meta:creation-date>
    <dc:date>2026-06-01T12:00:00Z</dc:date>
    <meta:print-date>2026-07-01T09:00:00Z</meta:print-date>
    <dc:language>en-US</dc:language>
  </office:meta>
</office:document-meta>"#;

    // The corpus/LibreOffice shape: generator + dates + editing-duration
    // nested in <office:meta> (captured from corpus/blobs).
    const CORPUS_META: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<office:document-meta office:version="1.2" xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><meta:generator>stichos-harness</meta:generator><meta:creation-date>2026-01-01T00:00:00</meta:creation-date><dc:date>2026-01-01T00:00:00</dc:date><meta:editing-duration>PT0S</meta:editing-duration></office:meta></office:document-meta>"#;

    // ── Read ───────────────────────────────────────────────────────

    #[test]
    fn read_maps_pandoc_meta_xml() {
        let props = read_core_props(&pkg_with_meta(PANDOC_META)).expect("pandoc meta.xml reads");
        assert_eq!(props.created.as_deref(), Some("2026-12-20T04:11:52Z"));
        assert_eq!(props.modified.as_deref(), Some("2026-12-20T04:11:52Z"));
        // Empty elements are skipped, not surfaced as empty strings.
        assert!(props.title.is_none());
        assert!(props.creator.is_none());
        assert!(props.keywords.is_none());
    }

    #[test]
    fn read_maps_filled_meta_xml() {
        let props = read_core_props(&pkg_with_meta(FILLED_META)).expect("meta.xml reads");
        assert_eq!(props.title.as_deref(), Some("My Title"));
        assert_eq!(props.description.as_deref(), Some("A description"));
        assert_eq!(props.subject.as_deref(), Some("Subject Here"));
        // First non-empty keyword wins.
        assert_eq!(props.keywords.as_deref(), Some("alpha"));
        // dc:creator wins over meta:initial-creator.
        assert_eq!(props.creator.as_deref(), Some("Current Author"));
        assert_eq!(props.created.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(props.modified.as_deref(), Some("2026-06-01T12:00:00Z"));
        assert_eq!(props.last_printed.as_deref(), Some("2026-07-01T09:00:00Z"));
        assert_eq!(props.language.as_deref(), Some("en-US"));
    }

    #[test]
    fn read_falls_back_to_initial_creator() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2">
  <office:meta>
    <meta:initial-creator>Only Author</meta:initial-creator>
  </office:meta>
</office:document-meta>"#;
        let props = read_core_props(&pkg_with_meta(xml)).expect("initial-creator reads");
        assert_eq!(props.creator.as_deref(), Some("Only Author"));
    }

    #[test]
    fn read_maps_corpus_shape_meta_xml() {
        // The corpus/LibreOffice shape — generator + dates nested in
        // <office:meta>; the unrecognised terms are simply skipped.
        let props = read_core_props(&pkg_with_meta(CORPUS_META)).expect("corpus meta.xml reads");
        assert_eq!(props.created.as_deref(), Some("2026-01-01T00:00:00"));
        assert_eq!(props.modified.as_deref(), Some("2026-01-01T00:00:00"));
        assert!(props.title.is_none());
        assert!(props.creator.is_none());
    }

    #[test]
    fn read_flat_direct_children_defensive() {
        // Terms as DIRECT children of document-meta (no office:meta
        // container — off-spec but tolerated symmetrically with the
        // write path).
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2">
  <dc:title>Flat</dc:title>
</office:document-meta>"#;
        let props = read_core_props(&pkg_with_meta(xml)).expect("flat meta.xml reads");
        assert_eq!(props.title.as_deref(), Some("Flat"));
    }

    #[test]
    fn read_legacy_office_meta_root() {
        // ODF 1.0's `office:meta` root is accepted (the readers' legacy
        // parse_meta tolerated any root; the spec shape is document-meta).
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Legacy</dc:title>
</office:meta>"#;
        let props = read_core_props(&pkg_with_meta(xml)).expect("legacy root reads");
        assert_eq!(props.title.as_deref(), Some("Legacy"));
    }

    #[test]
    fn read_without_meta_is_none() {
        let package = OdfPackage {
            parts: vec![],
            manifest: None,
            diagnostics: vec![],
        };
        assert!(read_core_props(&package).is_none());
    }

    #[test]
    fn read_unrecognised_meta_is_none() {
        // A meta.xml with no recognised element (the mk_ods test
        // fixture's empty `<office:meta>`) records nothing.
        let xml = br#"<?xml version="1.0"?><office:meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"></office:meta>"#;
        assert!(read_core_props(&pkg_with_meta(xml)).is_none());
    }

    // ── W3CDTF ─────────────────────────────────────────────────────

    #[test]
    fn w3cdtf_validation_matches_ooxml_route() {
        assert!(is_valid_w3cdtf("2026-12-20T04:11:52"));
        assert!(is_valid_w3cdtf("2026-12-20T04:11:52Z"));
        assert!(is_valid_w3cdtf("2026-12-20T04:11:52+01:00"));
        assert!(is_valid_w3cdtf("2026-12-20T04:11:52.5Z"));
        assert!(is_valid_w3cdtf("2024-02-29T00:00:00Z")); // leap year
        assert!(!is_valid_w3cdtf(""));
        assert!(!is_valid_w3cdtf("not-a-date"));
        assert!(!is_valid_w3cdtf("2026-12-20")); // date-only refuses (OOXML parity)
        assert!(!is_valid_w3cdtf("2026-13-01T00:00:00Z"));
        assert!(!is_valid_w3cdtf("2026-02-30T00:00:00Z"));
        assert!(!is_valid_w3cdtf("2026-12-20T24:00:00Z"));
    }

    #[test]
    fn now_w3cdtf_shape() {
        let now = now_w3cdtf();
        assert_eq!(now.len(), 20, "{now}");
        assert!(now.ends_with('Z'));
        assert!(is_valid_w3cdtf(&now), "{now}");
    }

    // ── Operand validation ─────────────────────────────────────────

    fn op(title: Option<&str>, created: Option<&str>, modified: Option<&str>) -> PatchOp {
        PatchOp::SetCoreProps {
            title: title.map(str::to_string),
            creator: None,
            subject: None,
            description: None,
            keywords: None,
            category: None,
            last_modified_by: None,
            revision: None,
            created: created.map(str::to_string),
            modified: modified.map(str::to_string),
            last_printed: None,
            language: None,
        }
    }

    #[test]
    fn meta_terms_refuse_unmappable_operands() {
        // last_modified_by / category / revision have no ODF equivalent.
        let mut o = op(Some("T"), None, None);
        if let PatchOp::SetCoreProps {
            last_modified_by, ..
        } = &mut o
        {
            *last_modified_by = Some("Bob".to_string());
        }
        let err = meta_terms_from_op(&o).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");

        let mut o = op(Some("T"), None, None);
        if let PatchOp::SetCoreProps { category, .. } = &mut o {
            *category = Some("Cat".to_string());
        }
        let err = meta_terms_from_op(&o).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");

        let mut o = op(Some("T"), None, None);
        if let PatchOp::SetCoreProps { revision, .. } = &mut o {
            *revision = Some(3);
        }
        let err = meta_terms_from_op(&o).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");
    }

    #[test]
    fn meta_terms_refuse_empty_and_bad_dates() {
        let err = meta_terms_from_op(&op(None, None, None)).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");

        let err = meta_terms_from_op(&op(Some("T"), Some("not-a-date"), None)).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");

        let err = meta_terms_from_op(&op(None, None, Some("2026-13-01T00:00:00Z"))).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");
    }

    #[test]
    fn meta_terms_modified_none_refreshes_date() {
        // Editor-save semantics: a title-only op refreshes dc:date.
        let terms = meta_terms_from_op(&op(Some("T"), None, None)).expect("ok");
        assert_eq!(terms.len(), 2);
        assert_eq!(terms[0].local, "title");
        assert_eq!(terms[1].local, "date");
        assert!(is_valid_w3cdtf(&terms[1].value));
    }

    #[test]
    fn meta_patch_merge_is_last_write_wins_canonical() {
        let mut patch = MetaPatch::default();
        patch.merge(vec![
            MetaTermPatch {
                local: "title",
                value: "A".into(),
            },
            MetaTermPatch {
                local: "subject",
                value: "S".into(),
            },
        ]);
        patch.merge(vec![
            MetaTermPatch {
                local: "title",
                value: "B".into(),
            },
            MetaTermPatch {
                local: "keyword",
                value: "K".into(),
            },
        ]);
        let locals: Vec<&str> = patch.terms.iter().map(|t| t.local).collect();
        // Canonical order: CANONICAL_ORDER is generator=0, title=1,
        // description=2, subject=3, keyword=4, …
        assert_eq!(locals, vec!["title", "subject", "keyword"], "{locals:?}");
        assert_eq!(patch.terms[0].value, "B");
    }

    // ── Application ────────────────────────────────────────────────

    const SIMPLE_META: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2">
  <office:meta>
    <meta:generator>pandoc/3.7.0.2</meta:generator>
    <dc:title>Old</dc:title>
    <meta:creation-date>2026-01-01T00:00:00Z</meta:creation-date>
  </office:meta>
</office:document-meta>"#;

    #[test]
    fn apply_patch_replaces_and_appends_in_order() {
        let patch = MetaPatch {
            terms: vec![
                MetaTermPatch {
                    local: "title",
                    value: "New".into(),
                },
                MetaTermPatch {
                    local: "subject",
                    value: "Subj".into(),
                },
            ],
        };
        let out = apply_meta_patch(SIMPLE_META, &patch).expect("apply");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert!(text.contains("<dc:title>New</dc:title>"), "{text}");
        assert!(!text.contains("Old"));
        // subject inserted between title and creation-date (canonical).
        let t = text.find("<dc:title>").expect("title");
        let s = text.find("<dc:subject>").expect("subject");
        let c = text.find("<meta:creation-date>").expect("creation");
        assert!(t < s && s < c, "canonical order: {text}");
        // Untouched siblings survive.
        assert!(text.contains("<meta:generator>pandoc/3.7.0.2</meta:generator>"));
        assert!(text.contains("<meta:creation-date>2026-01-01T00:00:00Z</meta:creation-date>"));
        // The result parses and reads back.
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.title.as_deref(), Some("New"));
        assert_eq!(props.subject.as_deref(), Some("Subj"));
        assert_eq!(props.created.as_deref(), Some("2026-01-01T00:00:00Z"));
    }

    #[test]
    fn apply_patch_fills_empty_elements() {
        // pandoc's empty-element shape needs the whole-span rewrite.
        let out = apply_meta_patch(
            PANDOC_META,
            &MetaPatch {
                terms: vec![MetaTermPatch {
                    local: "title",
                    value: "Filled".into(),
                }],
            },
        )
        .expect("apply");
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.title.as_deref(), Some("Filled"));
        // The dates survive the rewrite.
        assert_eq!(props.modified.as_deref(), Some("2026-12-20T04:11:52Z"));
    }

    #[test]
    fn apply_patch_collapses_repeated_terms() {
        // meta:keyword repeats — the first carries the new value, the
        // extras are deleted (the op named ONE keywords string).
        let out = apply_meta_patch(
            FILLED_META,
            &MetaPatch {
                terms: vec![MetaTermPatch {
                    local: "keyword",
                    value: "solo".into(),
                }],
            },
        )
        .expect("apply");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert_eq!(text.matches("<meta:keyword>").count(), 1, "{text}");
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.keywords.as_deref(), Some("solo"));
    }

    #[test]
    fn apply_patch_escapes_special_text() {
        let out = apply_meta_patch(
            SIMPLE_META,
            &MetaPatch {
                terms: vec![MetaTermPatch {
                    local: "title",
                    value: "A & B <c>".into(),
                }],
            },
        )
        .expect("apply");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert!(text.contains("A &amp; B &lt;c&gt;"), "{text}");
        // Raw-text doctrine (the OOXML core-props route's convention):
        // the DOM keeps the escaped form; a real XML consumer decodes
        // on load — asserted in the pyoracle.
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.title.as_deref(), Some("A &amp; B &lt;c&gt;"));
    }

    #[test]
    fn apply_patch_without_document_meta_refuses() {
        let xml = b"<other:root xmlns:other=\"urn:other\"></other:root>";
        let patch = MetaPatch {
            terms: vec![MetaTermPatch {
                local: "title",
                value: "T".into(),
            }],
        };
        let err = apply_meta_patch(xml, &patch).unwrap_err();
        assert_eq!(err[0].code, "ODF-E-022");
    }

    #[test]
    fn apply_patch_empty_is_identity() {
        let out = apply_meta_patch(SIMPLE_META, &MetaPatch::default()).expect("apply");
        assert_eq!(out, SIMPLE_META);
    }

    #[test]
    fn apply_patch_creates_missing_office_meta_container() {
        // A document-meta root WITHOUT the <office:meta> container is
        // malformed input — the write creates the container and lands
        // the terms inside it (canonical order).
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/" office:version="1.2"></office:document-meta>"#;
        let out = apply_meta_patch(
            xml,
            &MetaPatch {
                terms: vec![
                    MetaTermPatch {
                        local: "title",
                        value: "T".into(),
                    },
                    MetaTermPatch {
                        local: "subject",
                        value: "S".into(),
                    },
                ],
            },
        )
        .expect("apply");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert!(text.contains("<office:meta>"), "{text}");
        let t = text.find("<dc:title>").expect("title");
        let s = text.find("<dc:subject>").expect("subject");
        assert!(t < s, "canonical order inside the container: {text}");
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.title.as_deref(), Some("T"));
        assert_eq!(props.subject.as_deref(), Some("S"));
    }

    #[test]
    fn apply_patch_corpus_shape_preserves_unrelated_terms() {
        // The corpus/LibreOffice shape: a title write lands inside the
        // existing <office:meta> and never touches generator /
        // editing-duration / the dates.
        let out = apply_meta_patch(
            CORPUS_META,
            &MetaPatch {
                terms: vec![MetaTermPatch {
                    local: "title",
                    value: "Guard".into(),
                }],
            },
        )
        .expect("apply");
        let text = String::from_utf8(out.clone()).expect("utf8");
        assert!(text.contains("<dc:title>Guard</dc:title>"), "{text}");
        assert!(text.contains("<meta:generator>stichos-harness</meta:generator>"));
        assert!(text.contains("<meta:editing-duration>PT0S</meta:editing-duration>"));
        assert!(text.contains("<meta:creation-date>2026-01-01T00:00:00</meta:creation-date>"));
        // Title sorts before creation-date: canonical position holds.
        let t = text.find("<dc:title>").expect("title");
        let c = text.find("<meta:creation-date>").expect("creation");
        assert!(t < c, "canonical order: {text}");
        let props = read_core_props(&pkg_with_meta(&out)).expect("re-read");
        assert_eq!(props.title.as_deref(), Some("Guard"));
        assert_eq!(props.created.as_deref(), Some("2026-01-01T00:00:00"));
    }

    #[test]
    fn build_meta_xml_round_trips() {
        let terms = vec![
            MetaTermPatch {
                local: "title",
                value: "T".into(),
            },
            MetaTermPatch {
                local: "date",
                value: "2026-12-20T00:00:00Z".into(),
            },
        ];
        let bytes = build_meta_xml(&terms, Some("stichos/0.3.0"));
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        // The spec shape: terms nested in <office:meta> (what pandoc and
        // LibreOffice emit).
        assert!(text.contains("<office:meta>"), "{text}");
        let props = read_core_props(&pkg_with_meta(&bytes)).expect("built meta reads");
        assert_eq!(props.title.as_deref(), Some("T"));
        assert_eq!(props.modified.as_deref(), Some("2026-12-20T00:00:00Z"));
        // Creation date auto-stamped.
        assert!(props.created.is_some());
        // The part parses as XML.
        assert!(parse_xml(&bytes).is_ok());
    }
}
