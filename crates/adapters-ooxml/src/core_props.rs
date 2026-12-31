// SPDX-License-Identifier: MIT OR Apache-2.0
//! Core document properties (`docProps/core.xml`) — Wave C2 shared surgery.
//!
//! One implementation, three writers + the create path:
//!
//! - [`CorePropsPatch::from_op`] validates a [`PatchOp::SetCoreProps`]
//!   operand set (no-fields refusal, W3CDTF date validation) — every refusal
//!   is `OOX-E-090` (INV-2: never a silent no-op, never schema-invalid
//!   markup).
//! - [`load_core_doc`] fetches + parses the package's `docProps/core.xml`
//!   (missing/unparseable/wrong-root → `OOX-E-090`; this route merges into an
//!   EXISTING core-properties part, it never fabricates one — the W8
//!   `XmlPatch` part-missing doctrine).
//! - [`apply_to_dom`] performs the merge edit: supplied terms replace the
//!   existing element text (attributes like `xsi:type` are preserved),
//!   missing terms are inserted at their ECMA-376 `CT_CoreProperties` schema
//!   position — the order python-docx 1.2.0 itself emits (verified
//!   empirically).  `dcterms:modified` refreshes to the current UTC time on
//!   every op write unless supplied explicitly.
//! - [`patch_created_docx`] is the package-level byte surgery for the create
//!   path (engines): pandoc's docx output carries empty `<dc:title>`/
//!   `<dc:creator>` elements that used to silently drop `create
//!   --creator/--title/...`; this applies the requested properties to
//!   `docProps/core.xml` AND `--company/--manager` to `docProps/app.xml`.
//!
//! The ODF formats route `SetCoreProps` to their own `meta.xml` surgery
//! (`adapters_odf::core_props`, alignment-audit C2) — nothing to do here.

use std::collections::BTreeMap;

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::Properties;
use gp_core::patch::PatchOp;

use super::opc::{parse_opc, OpcPackage};
use super::writer::{PartMutation, SurgicalWriter};
use super::xml::{escape_xml_text, parse_xml, ByteSpan, Namespace, TagName, XmlDocument, XmlNode};

/// The core-properties part URI (identical in docx/xlsx/pptx OPC packages).
pub const CORE_PART: &str = "docProps/core.xml";
/// The extended-properties part URI (`--company` / `--manager` live here).
pub const APP_PART: &str = "docProps/app.xml";

/// Dublin Core elements namespace.
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
/// OPC core-properties namespace (`cp:`).
const NS_CP: &str = "http://schemas.openxmlformats.org/package/2006/metadata/core-properties";
/// Dublin Core terms namespace (`dcterms:`).
const NS_DCTERMS: &str = "http://purl.org/dc/terms/";
/// XML Schema instance namespace (`xsi:` — the `xsi:type` date attribute).
const NS_XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// The `xsi:type` value the OPC schema requires on `dcterms:*` date elements.
const XSI_TYPE_W3CDTF: &str = "dcterms:W3CDTF";

/// One `CT_CoreProperties` element in ECMA-376 schema order.
struct CoreElem {
    /// Namespace prefix the schema uses (`dc` / `cp` / `dcterms`).
    prefix: &'static str,
    /// Local element name — ALSO the merge-match key: the core-properties
    /// vocabulary has no local-name collisions across namespaces, and
    /// prefix-agnostic matching survives files that rename prefixes.
    local: &'static str,
    /// Namespace URI (for the inline-declaration fallback on inserted
    /// elements whose prefix the document root does not declare).
    uri: &'static str,
    /// `xsi:type` attribute value when INSERTING this element fresh
    /// (`dcterms:W3CDTF` on the date terms; existing elements keep whatever
    /// attributes they already carry).
    xsi_type: Option<&'static str>,
}

/// The ECMA-376 `CT_CoreProperties` element order (python-docx 1.2.0's own
/// insertion order — verified empirically).  Terms this route cannot set
/// (`cp:version`, `dc:identifier`, `cp:contentStatus`) still occupy their
/// schema slots so inserted elements land in the right place around them.
const CANONICAL_ORDER: &[CoreElem] = &[
    CoreElem {
        prefix: "dc",
        local: "title",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "dc",
        local: "subject",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "dc",
        local: "creator",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "keywords",
        uri: NS_CP,
        xsi_type: None,
    },
    CoreElem {
        prefix: "dc",
        local: "description",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "lastModifiedBy",
        uri: NS_CP,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "revision",
        uri: NS_CP,
        xsi_type: None,
    },
    CoreElem {
        prefix: "dcterms",
        local: "created",
        uri: NS_DCTERMS,
        xsi_type: Some(XSI_TYPE_W3CDTF),
    },
    CoreElem {
        prefix: "dcterms",
        local: "modified",
        uri: NS_DCTERMS,
        xsi_type: Some(XSI_TYPE_W3CDTF),
    },
    CoreElem {
        prefix: "cp",
        local: "category",
        uri: NS_CP,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "version",
        uri: NS_CP,
        xsi_type: None,
    },
    CoreElem {
        prefix: "dc",
        local: "language",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "lastPrinted",
        uri: NS_CP,
        xsi_type: Some(XSI_TYPE_W3CDTF),
    },
    CoreElem {
        prefix: "dc",
        local: "identifier",
        uri: NS_DC,
        xsi_type: None,
    },
    CoreElem {
        prefix: "cp",
        local: "contentStatus",
        uri: NS_CP,
        xsi_type: None,
    },
];

/// Schema-position index of a local name (`usize::MAX` = not a core term —
/// unknown children sort AFTER every known term, so inserted elements land
/// before them rather than splitting the canonical run).
fn canonical_index(local: &str) -> usize {
    CANONICAL_ORDER
        .iter()
        .position(|e| e.local == local)
        .unwrap_or(usize::MAX)
}

/// A validated core-properties merge edit (the [`PatchOp::SetCoreProps`]
/// operand set, or the create-path [`Properties`]).
#[derive(Debug, Clone, Default)]
pub struct CorePropsPatch {
    pub title: Option<String>,
    pub creator: Option<String>,
    pub subject: Option<String>,
    pub description: Option<String>,
    pub keywords: Option<String>,
    pub category: Option<String>,
    pub last_modified_by: Option<String>,
    pub revision: Option<i32>,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub last_printed: Option<String>,
    pub language: Option<String>,
    /// When true and [`Self::modified`] is `None`, [`apply_to_dom`] stamps
    /// `dcterms:modified` with the current UTC time — editor-save semantics
    /// (Word/LibreOffice refresh the term on save).  The create path sets
    /// this false: the generator just stamped it.
    pub refresh_modified: bool,
}

impl CorePropsPatch {
    /// Validate + extract the operand set of a `SetCoreProps` op.
    ///
    /// Refusals (`OOX-E-090`):
    /// - the op carries NO property fields (ambiguous input — never a silent
    ///   no-op);
    /// - `created` / `modified` / `last_printed` is not a valid W3CDTF
    ///   datetime (see [`is_valid_w3cdtf`]).
    pub fn from_op(op: &PatchOp) -> Result<Self, Diagnostic> {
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
                title.clone(),
                creator.clone(),
                subject.clone(),
                description.clone(),
                keywords.clone(),
                category.clone(),
                last_modified_by.clone(),
                *revision,
                created.clone(),
                modified.clone(),
                last_printed.clone(),
                language.clone(),
            ),
            other => {
                return Err(refusal_diag(&format!(
                    "internal: expected a set_core_props op, got `{}`",
                    op_wire_name(other)
                )))
            }
        };

        if title.is_none()
            && creator.is_none()
            && subject.is_none()
            && description.is_none()
            && keywords.is_none()
            && category.is_none()
            && last_modified_by.is_none()
            && revision.is_none()
            && created.is_none()
            && modified.is_none()
            && last_printed.is_none()
            && language.is_none()
        {
            return Err(refusal_diag(
                "op carries no property fields — nothing to set \
                 (ambiguous input, never a silent no-op)",
            ));
        }

        for (field, value) in [
            ("created", created.as_deref()),
            ("modified", modified.as_deref()),
            ("last_printed", last_printed.as_deref()),
        ] {
            if let Some(v) = value {
                if !is_valid_w3cdtf(v) {
                    return Err(refusal_diag(&format!(
                        "invalid W3CDTF datetime '{}' for '{}' — expected \
                         YYYY-MM-DDTHH:MM:SS (fractional seconds and a Z / \
                         ±HH:MM / ±HHMM UTC offset allowed)",
                        v, field
                    )));
                }
            }
        }

        Ok(Self {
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
            refresh_modified: true,
        })
    }

    /// Build a patch from create-path [`Properties`] (no modified refresh —
    /// the generator stamped the dates milliseconds ago).
    pub fn from_properties(props: &Properties) -> Self {
        Self {
            title: props.title.clone(),
            creator: props.creator.clone(),
            subject: props.subject.clone(),
            description: props.description.clone(),
            keywords: props.keywords.clone(),
            category: props.category.clone(),
            last_modified_by: props.last_modified_by.clone(),
            revision: props.revision,
            created: props.created.clone(),
            modified: props.modified.clone(),
            last_printed: props.last_printed.clone(),
            language: props.language.clone(),
            refresh_modified: false,
        }
    }

    /// Whether any CORE term is set (the create path skips the surgery
    /// entirely when nothing was requested — byte-identical output).
    pub fn has_core_fields(&self) -> bool {
        self.title.is_some()
            || self.creator.is_some()
            || self.subject.is_some()
            || self.description.is_some()
            || self.keywords.is_some()
            || self.category.is_some()
            || self.last_modified_by.is_some()
            || self.revision.is_some()
            || self.created.is_some()
            || self.modified.is_some()
            || self.last_printed.is_some()
            || self.language.is_some()
    }

    /// The value this patch writes for a canonical element (`None` = term
    /// untouched by this patch).
    fn value_for(&self, local: &str) -> Option<String> {
        match local {
            "title" => self.title.clone(),
            "subject" => self.subject.clone(),
            "creator" => self.creator.clone(),
            "keywords" => self.keywords.clone(),
            "description" => self.description.clone(),
            "lastModifiedBy" => self.last_modified_by.clone(),
            "revision" => self.revision.map(|r| r.to_string()),
            "created" => self.created.clone(),
            "modified" => self
                .modified
                .clone()
                .or_else(|| self.refresh_modified.then(now_w3cdtf)),
            "category" => self.category.clone(),
            "language" => self.language.clone(),
            "lastPrinted" => self.last_printed.clone(),
            // version / identifier / contentStatus are not op-settable.
            _ => None,
        }
    }
}

/// The `OOX-E-090` refusal diagnostic (one code, flexible `{reason}`).
fn refusal_diag(reason: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-090",
        Severity::Error,
        format!("set_core_props: refusing — {}", reason),
    )
}

fn op_wire_name(op: &PatchOp) -> String {
    // Only used for internal-mismatch messages; serde gives the wire name.
    serde_json::to_value(op)
        .ok()
        .and_then(|v| v.get("op").and_then(|o| o.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Current UTC time as W3CDTF (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn now_w3cdtf() -> String {
    crate::executor::utc_now_iso()
}

/// Fetch + parse `docProps/core.xml` from a package.
///
/// Refusals (`OOX-E-090`): part missing, part unparseable, root element not
/// `coreProperties`.
pub fn load_core_doc(pkg: &OpcPackage) -> Result<XmlDocument, Diagnostic> {
    let part = pkg
        .parts
        .iter()
        .find(|p| p.uri == CORE_PART)
        .ok_or_else(|| {
            refusal_diag(&format!(
                "package has no '{}' part — this route merges into an \
                 existing core-properties part, it does not fabricate one",
                CORE_PART
            ))
        })?;
    let mut doc = parse_xml(&part.data).map_err(|diags| {
        Diagnostic::new(
            "OOX-E-090",
            Severity::Error,
            format!(
                "set_core_props: refusing — '{}' is unparseable ({:?})",
                CORE_PART,
                diags.iter().map(|d| d.code.clone()).collect::<Vec<_>>()
            ),
        )
    })?;
    validate_root(&mut doc, "coreProperties")?;
    Ok(doc)
}

/// Validate the root element's local name (prefix-agnostic).
fn validate_root(doc: &mut XmlDocument, expected_local: &str) -> Result<(), Diagnostic> {
    match &doc.root {
        XmlNode::Element { name, .. } if name.local_name == expected_local => Ok(()),
        XmlNode::Element { name, .. } => Err(refusal_diag(&format!(
            "root element is <{}>, expected <{}>",
            name.qname(),
            expected_local
        ))),
        _ => Err(refusal_diag("root is not an element")),
    }
}

/// Fetch + parse `docProps/app.xml` (create path only — `--company` /
/// `--manager`).  Same refusal doctrine as [`load_core_doc`].
pub fn load_app_doc(pkg: &OpcPackage) -> Result<XmlDocument, Diagnostic> {
    let part = pkg
        .parts
        .iter()
        .find(|p| p.uri == APP_PART)
        .ok_or_else(|| {
            refusal_diag(&format!(
                "package has no '{}' part — cannot apply company/manager",
                APP_PART
            ))
        })?;
    let mut doc = parse_xml(&part.data).map_err(|diags| {
        Diagnostic::new(
            "OOX-E-090",
            Severity::Error,
            format!(
                "set_core_props: refusing — '{}' is unparseable ({:?})",
                APP_PART,
                diags.iter().map(|d| d.code.clone()).collect::<Vec<_>>()
            ),
        )
    })?;
    validate_root(&mut doc, "Properties")?;
    Ok(doc)
}

/// Merge-edit a parsed core-properties DOM in place (marks the doc dirty).
///
/// - A supplied term whose element EXISTS: text replaced (escaped), all
///   attributes and the element position preserved.
/// - A supplied term whose element is MISSING: inserted at its
///   `CT_CoreProperties` schema position (before the first existing child
///   that sorts after it, else appended).  A prefix the document root does
///   not declare gets an inline `xmlns:` declaration on the new element
///   (the corpus xlsx files declare namespaces per element — both shapes
///   stay valid).
/// - `dcterms:modified`: supplied value wins; else when
///   [`CorePropsPatch::refresh_modified`] the current UTC time is stamped.
pub fn apply_to_dom(doc: &mut XmlDocument, patch: &CorePropsPatch) -> Result<(), Diagnostic> {
    validate_root(doc, "coreProperties")?;

    // Collect (canonical index, element, value) for every supplied term.
    let mut wanted: Vec<(usize, &'static CoreElem, String)> = Vec::new();
    for (idx, elem) in CANONICAL_ORDER.iter().enumerate() {
        if let Some(value) = patch.value_for(elem.local) {
            wanted.push((idx, elem, value));
        }
    }
    if wanted.is_empty() {
        return Err(refusal_diag(
            "op carries no property fields — nothing to set \
             (ambiguous input, never a silent no-op)",
        ));
    }

    let XmlNode::Element {
        children,
        namespaces,
        ..
    } = &mut doc.root
    else {
        return Err(refusal_diag("root is not an element"));
    };
    // Namespace declarations in scope at the root (global + root element).
    let declared: Vec<Namespace> = doc.namespaces.clone();
    let root_decls: Vec<Namespace> = namespaces.clone();

    for (canon_idx, elem, value) in wanted {
        // 1. Existing element with this local name → replace text in place.
        if let Some(pos) = children.iter().position(|c| match c {
            XmlNode::Element { name, .. } => name.local_name == elem.local,
            _ => false,
        }) {
            set_element_text(&mut children[pos], &value);
            continue;
        }

        // 2. Missing element → build + insert at the schema position.
        let mut attrs: BTreeMap<TagName, String> = BTreeMap::new();
        let mut decls: Vec<Namespace> = Vec::new();
        if let Some(xsi_type) = elem.xsi_type {
            // Attribute names are stored VERBATIM by the house parser (the
            // whole qualified name as `local_name`, no prefix split) — match
            // that shape so inserted elements serialize like parsed ones.
            attrs.insert(TagName::local("xsi:type"), xsi_type.to_string());
            if !prefix_declared("xsi", &declared, &root_decls) {
                decls.push(Namespace {
                    prefix: "xsi".into(),
                    uri: NS_XSI.into(),
                });
            }
        }
        if !prefix_declared(elem.prefix, &declared, &root_decls) {
            decls.push(Namespace {
                prefix: elem.prefix.into(),
                uri: elem.uri.into(),
            });
        }
        let element = XmlNode::Element {
            name: TagName {
                prefix: Some(elem.prefix.into()),
                local_name: elem.local.into(),
                namespace_uri: None,
            },
            attributes: attrs,
            namespaces: decls,
            children: vec![text_node(&value)],
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        };
        let insert_at = children
            .iter()
            .position(|c| match c {
                XmlNode::Element { name, .. } => canonical_index(&name.local_name) > canon_idx,
                _ => false,
            })
            .unwrap_or(children.len());
        children.insert(insert_at, element);
    }

    doc.mark_dirty();
    Ok(())
}

/// Replace an element's children with a single (escaped) text node —
/// attributes and position untouched.
fn set_element_text(node: &mut XmlNode, value: &str) {
    if let XmlNode::Element { children, .. } = node {
        children.clear();
        children.push(text_node(value));
    }
}

fn text_node(value: &str) -> XmlNode {
    XmlNode::Text {
        text: escape_xml_text(value),
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

fn prefix_declared(prefix: &str, global: &[Namespace], root: &[Namespace]) -> bool {
    global.iter().chain(root).any(|n| n.prefix == prefix)
}

/// Merge-edit `docProps/app.xml`: set/append `Company` + `Manager` (the
/// extended-properties terms the CLI `create --company/--manager` flags map
/// to).  App.xml has no strict schema order in practice (pandoc's own output
/// is unordered) — a missing term is APPENDED, before any trailing
/// whitespace text so pretty-printed files stay tidy.
pub fn apply_app_props(
    doc: &mut XmlDocument,
    company: Option<&str>,
    manager: Option<&str>,
) -> Result<(), Diagnostic> {
    validate_root(doc, "Properties")?;
    let XmlNode::Element { children, .. } = &mut doc.root else {
        return Err(refusal_diag("app.xml root is not an element"));
    };
    for (local, value) in [("Company", company), ("Manager", manager)] {
        let Some(value) = value else { continue };
        if let Some(pos) = children.iter().position(|c| match c {
            XmlNode::Element { name, .. } => name.local_name == local,
            _ => false,
        }) {
            set_element_text(&mut children[pos], value);
            continue;
        }
        // Append before trailing whitespace-only text (if any).
        let insert_at = match children.last() {
            Some(XmlNode::Text { text, .. }) if text.trim().is_empty() => children.len() - 1,
            _ => children.len(),
        };
        children.insert(
            insert_at,
            XmlNode::Element {
                name: TagName::local(local),
                attributes: BTreeMap::new(),
                namespaces: vec![],
                children: vec![text_node(value)],
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            },
        );
    }
    doc.mark_dirty();
    Ok(())
}

/// Create path (engines): apply `create --creator/--title/...` properties to
/// pandoc's docx bytes — `docProps/core.xml` merge + `docProps/app.xml`
/// company/manager append, re-zipped through the [`SurgicalWriter`].
///
/// Honesty: when properties are requested but `docProps/core.xml` (or
/// `app.xml` for company/manager) is missing/unparseable, this REFUSES
/// (`OOX-E-090`) — the silent drop this function exists to fix must never
/// come back.  When NOTHING is requested the input bytes pass through
/// unchanged (byte identity).
pub fn patch_created_docx(data: &[u8], props: &Properties) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let patch = CorePropsPatch::from_properties(props);
    let want_app = props.company.is_some() || props.manager.is_some();
    if !patch.has_core_fields() && !want_app {
        return Ok(data.to_vec());
    }

    let package = parse_opc(data)?;
    let mut mutations: BTreeMap<String, PartMutation<'static>> = BTreeMap::new();

    if patch.has_core_fields() {
        let mut doc = load_core_doc(&package).map_err(|d| vec![d])?;
        apply_to_dom(&mut doc, &patch).map_err(|d| vec![d])?;
        let bytes = doc.to_bytes();
        mutations.insert(
            CORE_PART.to_string(),
            PartMutation::Replace {
                data: bytes,
                content_type: None,
            },
        );
    }
    if want_app {
        let mut doc = load_app_doc(&package).map_err(|d| vec![d])?;
        apply_app_props(&mut doc, props.company.as_deref(), props.manager.as_deref())
            .map_err(|d| vec![d])?;
        let bytes = doc.to_bytes();
        mutations.insert(
            APP_PART.to_string(),
            PartMutation::Replace {
                data: bytes,
                content_type: None,
            },
        );
    }

    let writer = SurgicalWriter::new(&[]);
    let result = writer.write_from_parts(&package.parts, mutations)?;
    Ok(result.bytes)
}

/// W3CDTF / RFC 3339 `date-time` validation (the `dcterms:W3CDTF` shape the
/// OPC schema requires on `dcterms:created` / `dcterms:modified` /
/// `cp:lastPrinted`).
///
/// Accepted: `YYYY-MM-DDTHH:MM:SS` with optional fractional seconds and an
/// optional UTC offset (`Z`, `±HH:MM`, `±HHMM`).  The calendar date is
/// range-checked (month 1–12, day against the month length incl. leap
/// years); hour ≤ 23, minute ≤ 59, second ≤ 59.  Anything else refuses —
/// writing an invalid datetime would produce markup python-docx/openpyxl
/// reject on load.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const PANDOC_CORE: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:dcmitype="http://purl.org/dc/dcmitype/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title></dc:title><dc:creator></dc:creator><cp:keywords></cp:keywords><dcterms:created xsi:type="dcterms:W3CDTF">2026-12-19T11:29:49Z</dcterms:created><dcterms:modified xsi:type="dcterms:W3CDTF">2026-12-19T11:29:49Z</dcterms:modified></cp:coreProperties>"#
    );

    fn doc_from(xml: &str) -> XmlDocument {
        parse_xml(xml.as_bytes()).expect("fixture must parse")
    }

    fn text_of(doc: &XmlDocument, local: &str) -> Option<String> {
        let XmlNode::Element { children, .. } = &doc.root else {
            return None;
        };
        for c in children {
            if let XmlNode::Element { name, children, .. } = c {
                if name.local_name == local {
                    let mut out = String::new();
                    for t in children {
                        if let XmlNode::Text { text, .. } = t {
                            out.push_str(text);
                        }
                    }
                    return Some(out);
                }
            }
        }
        None
    }

    fn local_order(doc: &XmlDocument) -> Vec<String> {
        let XmlNode::Element { children, .. } = &doc.root else {
            return vec![];
        };
        children
            .iter()
            .filter_map(|c| match c {
                XmlNode::Element { name, .. } => Some(name.local_name.clone()),
                _ => None,
            })
            .collect()
    }

    fn op(title: Option<&str>, creator: Option<&str>, modified: Option<&str>) -> PatchOp {
        PatchOp::SetCoreProps {
            title: title.map(str::to_string),
            creator: creator.map(str::to_string),
            subject: None,
            description: None,
            keywords: None,
            category: None,
            last_modified_by: None,
            revision: None,
            created: None,
            modified: modified.map(str::to_string),
            last_printed: None,
            language: None,
        }
    }

    #[test]
    fn w3cdtf_accepts_canonical_forms() {
        for ok in [
            "2026-12-19T11:29:49Z",
            "2026-12-19T11:29:49z",
            "2026-12-19T11:29:49.25Z",
            "2026-12-19T11:29:49",
            "2026-12-19T11:29:49+01:00",
            "2026-12-19T11:29:49-0530",
            "2024-02-29T00:00:00Z", // leap day
            "2026-01-01T00:00:00Z",
            "2026-12-31T23:59:59Z",
        ] {
            assert!(is_valid_w3cdtf(ok), "must accept {}", ok);
        }
    }

    #[test]
    fn w3cdtf_rejects_invalid() {
        for bad in [
            "",
            "2026-12-19",
            "2026-12-19T11:29",
            "2026-12-19T11:29:49Zjunk",
            "2026-13-01T00:00:00Z",     // month 13
            "2026-00-10T00:00:00Z",     // month 0
            "2026-12-32T00:00:00Z",     // day overflow
            "2026-02-30T00:00:00Z",     // Feb 30
            "2025-02-29T00:00:00Z",     // non-leap Feb 29
            "2026-12-19T24:00:00Z",     // hour 24
            "2026-12-19T11:60:00Z",     // minute 60
            "2026-12-19T11:29:60Z",     // second 60
            "2026-12-19T11:29:49.Z",    // empty fraction
            "2026-12-19T11:29:49+010",  // truncated offset
            "2026-12-19T11:29:49+01:0", // truncated offset
            "not-a-date",
            "2026/12/19T00:00:00Z",
        ] {
            assert!(!is_valid_w3cdtf(bad), "must reject {:?}", bad);
        }
    }

    #[test]
    fn from_op_refuses_no_fields() {
        let empty = PatchOp::SetCoreProps {
            title: None,
            creator: None,
            subject: None,
            description: None,
            keywords: None,
            category: None,
            last_modified_by: None,
            revision: None,
            created: None,
            modified: None,
            last_printed: None,
            language: None,
        };
        let d = CorePropsPatch::from_op(&empty).unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
        assert!(d.message.contains("no property fields"));
    }

    #[test]
    fn from_op_refuses_invalid_dates() {
        let d = CorePropsPatch::from_op(&op(None, None, Some("yesterday"))).unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
        assert!(d.message.contains("W3CDTF"));
        let d = CorePropsPatch::from_op(&PatchOp::SetCoreProps {
            title: None,
            creator: None,
            subject: None,
            description: None,
            keywords: None,
            category: None,
            last_modified_by: None,
            revision: None,
            created: Some("2026-13-01T00:00:00Z".into()),
            modified: None,
            last_printed: None,
            language: None,
        })
        .unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
        assert!(d.message.contains("created"));
    }

    #[test]
    fn from_op_rejects_wrong_variant() {
        let d = CorePropsPatch::from_op(&PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str("id-x"),
            old: String::new(),
            new: "y".into(),
        })
        .unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
    }

    #[test]
    fn apply_replaces_existing_text_preserving_attrs() {
        let mut doc = doc_from(PANDOC_CORE);
        let patch = CorePropsPatch::from_op(&op(Some("New Title"), Some("Auditor"), None)).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        assert_eq!(text_of(&doc, "title").as_deref(), Some("New Title"));
        assert_eq!(text_of(&doc, "creator").as_deref(), Some("Auditor"));
        // created keeps its text AND its xsi:type attribute.
        assert_eq!(
            text_of(&doc, "created").as_deref(),
            Some("2026-12-19T11:29:49Z")
        );
        let XmlNode::Element { children, .. } = &doc.root else {
            panic!("root");
        };
        let created = children
            .iter()
            .find(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "created"))
            .expect("created element");
        if let XmlNode::Element { attributes, .. } = created {
            assert_eq!(
                attributes
                    .get(&TagName::local("xsi:type"))
                    .map(|s| s.as_str()),
                Some("dcterms:W3CDTF")
            );
        } else {
            panic!("created must be an element");
        }
        // refresh: modified replaced with a current-UTC-shaped timestamp.
        let m = text_of(&doc, "modified").expect("modified");
        assert!(
            is_valid_w3cdtf(&m),
            "refreshed modified must be W3CDTF: {}",
            m
        );
        assert!(m.ends_with('Z'));
        assert!(doc.is_dirty());
    }

    #[test]
    fn apply_explicit_modified_wins() {
        let mut doc = doc_from(PANDOC_CORE);
        let patch = CorePropsPatch::from_op(&op(None, None, Some("2020-01-02T03:04:05Z"))).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        assert_eq!(
            text_of(&doc, "modified").as_deref(),
            Some("2020-01-02T03:04:05Z")
        );
    }

    #[test]
    fn apply_inserts_at_schema_position() {
        // pandoc shape: title, creator, keywords, created, modified.
        // Set subject + category + language → canonical slots:
        // title, SUBJECT, creator, keywords, created, modified, CATEGORY,
        // LANGUAGE.
        let mut doc = doc_from(PANDOC_CORE);
        let patch = PatchOp::SetCoreProps {
            title: None,
            creator: None,
            subject: Some("Quarterly".into()),
            description: None,
            keywords: None,
            category: Some("Reports".into()),
            last_modified_by: None,
            revision: None,
            created: None,
            modified: None,
            last_printed: None,
            language: Some("en-US".into()),
        };
        let patch = CorePropsPatch::from_op(&patch).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        let order = local_order(&doc);
        assert_eq!(
            order,
            vec![
                "title", "subject", "creator", "keywords", "created", "modified", "category",
                "language",
            ],
            "inserted elements must land at their CT_CoreProperties slots"
        );
        assert_eq!(text_of(&doc, "subject").as_deref(), Some("Quarterly"));
        // Inserted date-free elements carry no xsi:type; the inserted
        // prefixes are declared on the pandoc root → no inline decls.
        let XmlNode::Element { children, .. } = &doc.root else {
            panic!("root");
        };
        let subject = children
            .iter()
            .find(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "subject"))
            .expect("subject");
        if let XmlNode::Element {
            namespaces,
            children,
            ..
        } = subject
        {
            assert!(namespaces.is_empty(), "root declares dc — no inline decl");
            assert_eq!(children.len(), 1);
        }
    }

    #[test]
    fn apply_inserts_around_unknown_and_out_of_order_children() {
        // title(0) + category(9) + an unknown extension element: creator
        // (canon 2) inserts before category, language (canon 11) after it
        // but before the unknown element (unknown sorts last).
        let xml = r#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>T</dc:title><cp:category>Old</cp:category><foo:extension xmlns:foo="http://example.com/foo">x</foo:extension></cp:coreProperties>"#;
        let mut doc = doc_from(xml);
        let patch = PatchOp::SetCoreProps {
            title: Some("T2".into()),
            creator: Some("C".into()),
            subject: None,
            description: None,
            keywords: None,
            category: Some("New".into()),
            last_modified_by: None,
            revision: None,
            created: None,
            modified: None,
            last_printed: None,
            language: Some("en".into()),
        };
        let patch = CorePropsPatch::from_op(&patch).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        assert_eq!(text_of(&doc, "category").as_deref(), Some("New"));
        assert_eq!(text_of(&doc, "title").as_deref(), Some("T2"));
        // from_op refreshes dcterms:modified — the fixture has none, so the
        // refresh INSERTS it at its canonical slot (8: before category(9)).
        assert!(
            text_of(&doc, "modified").is_some(),
            "refresh stamps modified"
        );
        assert_eq!(
            local_order(&doc),
            vec![
                "title",
                "creator",
                "modified",
                "category",
                "language",
                "extension"
            ],
            "inserted elements must land at their schema slots, existing \
             elements keep their positions"
        );
    }

    #[test]
    fn apply_escapes_text() {
        let mut doc = doc_from(PANDOC_CORE);
        let patch = CorePropsPatch::from_op(&op(Some(r#"A&B<C>"D"#), None, None)).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        let bytes = doc.to_bytes();
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("A&amp;B&lt;C&gt;\"D"), "escaped: {}", s);
        // Round-trip: re-parse and read back the decoded value.
        let doc2 = doc_from(&s);
        // (raw-text doctrine: the DOM keeps the escaped form; python-docx
        // decodes on load — asserted in the pyoracle.)
        assert_eq!(
            text_of(&doc2, "title").as_deref(),
            Some(r#"A&amp;B&lt;C&gt;"D"#)
        );
    }

    #[test]
    fn apply_inline_namespace_fallback() {
        // A corpus-xlsx-shaped core.xml: NO root declarations, per-element
        // inline xmlns.  A new cp: term must carry its own declaration.
        let xml = r#"<?xml version="1.0"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"><dc:creator xmlns:dc="http://purl.org/dc/elements/1.1/">Old</dc:creator></cp:coreProperties>"#;
        let mut doc = doc_from(xml);
        let patch = CorePropsPatch::from_op(&op(Some("T"), None, None)).unwrap();
        apply_to_dom(&mut doc, &patch).unwrap();
        let bytes = doc.to_bytes();
        let s = String::from_utf8(bytes).unwrap();
        assert!(
            s.contains(r#"xmlns:dc="http://purl.org/dc/elements/1.1/""#),
            "new dc element must declare dc inline: {}",
            s
        );
        // Reparse proves well-formedness + the declaration is in scope.
        let doc2 = doc_from(&s);
        assert_eq!(text_of(&doc2, "title").as_deref(), Some("T"));
        assert_eq!(text_of(&doc2, "creator").as_deref(), Some("Old"));
    }

    #[test]
    fn load_core_doc_refuses_missing_part() {
        let pkg = OpcPackage {
            parts: vec![],
            content_types: Default::default(),
            relationships: Default::default(),
            diagnostics: vec![],
        };
        let d = load_core_doc(&pkg).unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
        assert!(d.message.contains("does not fabricate"));
    }

    #[test]
    fn load_core_doc_refuses_wrong_root() {
        let xml =
            r#"<?xml version="1.0"?><wrong:root xmlns:wrong="http://example.com/w">x</wrong:root>"#;
        let pkg = OpcPackage {
            parts: vec![super::super::opc::Part {
                uri: CORE_PART.to_string(),
                content_type: "application/xml".into(),
                data: xml.as_bytes().to_vec(),
            }],
            content_types: Default::default(),
            relationships: Default::default(),
            diagnostics: vec![],
        };
        let d = load_core_doc(&pkg).unwrap_err();
        assert_eq!(d.code, "OOX-E-090");
        assert!(d.message.contains("coreProperties"));
    }

    #[test]
    fn apply_app_props_sets_and_appends() {
        let xml = r#"<?xml version="1.0"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
  <Application>Microsoft Word 12.0.0</Application>
</Properties>"#;
        let mut doc = doc_from(xml);
        apply_app_props(&mut doc, Some("ACME"), Some("Boss")).unwrap();
        let s = String::from_utf8(doc.to_bytes()).unwrap();
        assert!(s.contains("<Company>ACME</Company>"));
        assert!(s.contains("<Manager>Boss</Manager>"));
        let doc2 = doc_from(&s);
        // Append happened before the trailing newline+indent text.
        assert_eq!(
            text_of(&doc2, "Application").as_deref(),
            Some("Microsoft Word 12.0.0")
        );
    }

    #[test]
    fn patch_created_docx_end_to_end() {
        // Minimal pandoc-shaped package built in-memory.
        let core = PANDOC_CORE.as_bytes().to_vec();
        let app = br#"<?xml version="1.0" encoding="UTF-8"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <Application>Microsoft Word 12.0.0</Application>
</Properties>"#.to_vec();
        let ct = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/></Types>"#.to_vec();
        let rels = br#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/><Relationship Id="rId4" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/></Relationships>"#.to_vec();
        let document = br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#.to_vec();

        let mut zip_bytes: Vec<u8> = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in [
                ("[Content_Types].xml", &ct[..]),
                ("_rels/.rels", &rels[..]),
                ("word/document.xml", &document[..]),
                ("docProps/core.xml", &core[..]),
                ("docProps/app.xml", &app[..]),
            ] {
                w.start_file(name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }

        let props = Properties {
            title: Some("Created Title".into()),
            creator: Some("Auditor".into()),
            company: Some("ACME".into()),
            manager: Some("Boss".into()),
            ..Default::default()
        };
        let out = patch_created_docx(&zip_bytes, &props).expect("must apply");

        // No-fields pass-through is byte-identical.
        let empty = Properties::default();
        let out2 = patch_created_docx(&zip_bytes, &empty).unwrap();
        assert_eq!(out2, zip_bytes, "no fields → byte identity");

        // Output package: core.xml carries the fields; app.xml Company/Manager.
        let pkg = parse_opc(&out).expect("output must parse");
        let core_part = pkg.parts.iter().find(|p| p.uri == CORE_PART).unwrap();
        let doc = parse_xml(&core_part.data).unwrap();
        assert_eq!(text_of(&doc, "title").as_deref(), Some("Created Title"));
        assert_eq!(text_of(&doc, "creator").as_deref(), Some("Auditor"));
        let app_part = pkg.parts.iter().find(|p| p.uri == APP_PART).unwrap();
        let app_doc = parse_xml(&app_part.data).unwrap();
        assert_eq!(text_of(&app_doc, "Company").as_deref(), Some("ACME"));
        assert_eq!(text_of(&app_doc, "Manager").as_deref(), Some("Boss"));
        // Other parts survive byte-identical.
        let doc_part = pkg
            .parts
            .iter()
            .find(|p| p.uri == "word/document.xml")
            .unwrap();
        assert_eq!(doc_part.data, document);
    }

    #[test]
    fn patch_created_docx_refuses_missing_core_part() {
        let ct = br#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/></Types>"#.to_vec();
        let mut zip_bytes: Vec<u8> = Vec::new();
        {
            let mut w = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("[Content_Types].xml", opts).unwrap();
            w.write_all(&ct).unwrap();
            w.start_file("word/document.xml", opts).unwrap();
            w.write_all(b"<w:document/>").unwrap();
            w.finish().unwrap();
        }
        let props = Properties {
            title: Some("T".into()),
            ..Default::default()
        };
        let errs = patch_created_docx(&zip_bytes, &props).unwrap_err();
        assert!(errs.iter().any(|d| d.code == "OOX-E-090"));
    }
}
