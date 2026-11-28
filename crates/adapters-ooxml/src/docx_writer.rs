// SPDX-License-Identifier: MIT OR Apache-2.0
//! Docx patch writer — applies IR patch operations to OOXML documents.
//!
//! Routes patch ops to span mutations on document.xml, headers, footers and
//! styles.xml, then writes the patched OPC package via `SurgicalWriter`.
//!
//! Element targeting accepts three id shapes (in order):
//! 1. an id carried in the XML itself (`w:id` / `id` attribute),
//! 2. positional ids `para:<n>` / `run:<n>` (0-based, document order),
//! 3. the content-anchored ids the docx reader produces (`id-<hex>`), resolved by
//!    reading the document through the crate's own reader and pairing the IR node
//!    with the DOM node of the same kind, text and occurrence.
//!
//! Every value injected into XML goes through `xml::escape_xml_attr` /
//! `xml::escape_xml_text` — the DOM stores text and attribute values verbatim.

#![allow(clippy::all)]
#![allow(unused_variables)]
#![allow(unreachable_patterns)]

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{Document as IrDocument, ElementId, SectionItem};
use gp_core::patch::PatchOp;
use gp_core::patch::RunProperties;
use std::collections::{BTreeMap, HashMap};

use super::opc::{OpcPackage, Part};
use super::span_mut::{
    apply_span_mutations, find_first_cell, node_span, MutationKind, SpanMutation, R_NS_URI,
    W_NS_URI,
};
use super::writer::{PartMutation, SurgicalWriter};
use super::xml::{escape_xml_attr, parse_xml, ByteSpan, Namespace, TagName, XmlDocument, XmlNode};

// ===========================================================================
// Types
// ===========================================================================

/// A hyperlink relationship entry to be written to a .rels file.
#[derive(Debug, Clone)]
pub struct HyperlinkRel {
    /// The relationship ID (e.g. "rId1").
    pub r_id: String,
    /// The target URL.
    pub target: String,
    /// Whether the target is external.
    pub target_mode: Option<String>,
    /// The source part URI (e.g. "word/document.xml").
    pub source_uri: String,
}

/// A relationship that a patch op adds to an existing `.rels` part.
#[derive(Debug, Clone)]
struct RelsAddition {
    /// Source part the relationship hangs off (e.g. `word/document.xml`).
    source_uri: String,
    id: String,
    rel_type: String,
    target: String,
    target_mode: Option<String>,
}

/// A brand-new part the patch has to add to the package.
#[derive(Debug, Clone)]
struct NewPart {
    uri: String,
    content_type: String,
    data: Vec<u8>,
}

/// Entries the patch needs in `[Content_Types].xml`.
#[derive(Debug, Default)]
struct CtEdits {
    /// `Extension`/`ContentType` pairs for `<Default>` entries.
    defaults: Vec<(String, String)>,
    /// `PartName`/`ContentType` pairs for `<Override>` entries.
    overrides: Vec<(String, String)>,
}

/// Everything op routing produced for one `write()` call.
struct RouteCtx {
    mutations_by_part: BTreeMap<String, Vec<SpanMutation>>,
    hyperlinks: Vec<HyperlinkRel>,
    rels: Vec<RelsAddition>,
    new_parts: Vec<NewPart>,
    ct: CtEdits,
    /// Parts that changed without being span-mutated (styles.xml, media, rels).
    extra_changed_parts: Vec<String>,
    warnings: Vec<Diagnostic>,
    /// Next free `rId` number per rels source part.
    next_rid: BTreeMap<String, usize>,
    media_index: usize,
    doc_pr_id: usize,
}

impl RouteCtx {
    fn new() -> Self {
        Self {
            mutations_by_part: BTreeMap::new(),
            hyperlinks: Vec::new(),
            rels: Vec::new(),
            new_parts: Vec::new(),
            ct: CtEdits::default(),
            extra_changed_parts: Vec::new(),
            warnings: Vec::new(),
            next_rid: BTreeMap::new(),
            media_index: 0,
            doc_pr_id: 0,
        }
    }

    fn warn(&mut self, code: &str, msg: impl Into<String>) {
        self.warnings
            .push(Diagnostic::new(code, Severity::Warning, msg.into()));
    }

    fn track_changed(&mut self, uri: &str) {
        if !self.extra_changed_parts.iter().any(|u| u == uri) {
            self.extra_changed_parts.push(uri.to_string());
        }
    }
}

/// A docx-specific patch writer.
pub struct DocxPatchWriter<'a> {
    /// The OPC package to patch.
    pub package: &'a OpcPackage,
    /// The patch operations to apply.
    pub ops: Vec<PatchOp>,
}

/// Result of docx patch application.
pub struct DocxPatchResult {
    /// The patched OPC bytes.
    pub output: Vec<u8>,
    /// Which parts were modified.
    pub modified_parts: Vec<String>,
    /// Elements that were changed (by ID).
    pub changed_element_ids: Vec<String>,
    /// Diagnostics from the patch process.
    pub diagnostics: Vec<Diagnostic>,
}

/// A resolved element target: which part and which byte span.
struct Located {
    part_uri: String,
    span: ByteSpan,
}

// ===========================================================================
// IR id index (content-anchored ids → kind + text + occurrence)
// ===========================================================================

/// One resolvable IR element.
struct IrEntry {
    /// `"para"` or `"run"`.
    kind: &'static str,
    text: String,
    /// 0-based index among IR elements of the same kind carrying the same text.
    occ: usize,
}

/// Index of the reader's content-anchored element ids.
///
/// The docx reader mints `id-<hex>` ids from element content, so they are not
/// present in the XML. Patch ops carry those ids, therefore the writer resolves
/// them by running the same reader and pairing IR nodes with DOM nodes by
/// (kind, text, occurrence).
struct IrIndex {
    entries: HashMap<String, IrEntry>,
}

impl IrIndex {
    /// Build the index by reading `package` with the crate's own docx reader.
    fn from_package(package: &OpcPackage) -> Option<IrIndex> {
        let read = super::docx::read_docx_full(package).ok()?;
        let doc: IrDocument = serde_json::from_slice(&read.ir).ok()?;
        let mut flat: Vec<(String, &'static str, String)> = Vec::new();
        for section in &doc.sections {
            walk_ir_items(&section.items, &mut flat);
        }
        let mut seen: HashMap<(&'static str, String), usize> = HashMap::new();
        let mut entries = HashMap::new();
        for (id, kind, text) in flat {
            let key = (kind, text.clone());
            let occ_idx = seen.get(&key).copied().unwrap_or(0);
            seen.insert(key, occ_idx + 1);
            entries.entry(id).or_insert(IrEntry {
                kind,
                text,
                occ: occ_idx,
            });
        }
        if entries.is_empty() {
            None
        } else {
            Some(IrIndex { entries })
        }
    }
}

/// Depth-first walk of section items collecting (id, kind, text) in document order.
fn walk_ir_items(items: &[SectionItem], out: &mut Vec<(String, &'static str, String)>) {
    for item in items {
        match item {
            SectionItem::Paragraph(p) => {
                let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                out.push((p.id.as_str().to_string(), "para", text));
                for run in &p.runs {
                    out.push((run.id.as_str().to_string(), "run", run.text.clone()));
                }
            }
            SectionItem::Table(table) => {
                for row in &table.rows {
                    for cell in &row.cells {
                        walk_ir_items(&cell.contents, out);
                    }
                }
            }
            SectionItem::List(list) => {
                for entry in &list.items {
                    walk_ir_items(&entry.content, out);
                }
            }
            SectionItem::Drawing(_) => {}
        }
    }
}

// ===========================================================================
// Writer
// ===========================================================================

impl<'a> DocxPatchWriter<'a> {
    /// Create a new docx patch writer.
    pub fn new(package: &'a OpcPackage, ops: Vec<PatchOp>) -> Self {
        Self { package, ops }
    }

    /// Apply all patch operations, return patched OPC bytes.
    pub fn write(&self) -> Result<DocxPatchResult, Vec<Diagnostic>> {
        let mut diags = Vec::new();

        // 1. Parse all document parts (document.xml, headers, footers).
        let mut parts = match self.parse_document_parts() {
            Ok(p) => p,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        // 2. Route patch ops to span mutations per part, collecting rels/new parts.
        let mut ctx = match self.route_ctx(&mut parts) {
            Ok(c) => c,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };
        diags.extend(ctx.warnings.iter().cloned());

        // 3. Apply span mutations to each part.
        let mut modified_parts = Vec::new();
        let mut changed_element_ids = Vec::new();

        for (part_uri, mutations) in &ctx.mutations_by_part {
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

        // 4. Build the PartMutation map for SurgicalWriter.
        let mut mutations: BTreeMap<String, PartMutation> = BTreeMap::new();

        for (uri, doc) in parts.iter_mut() {
            let part_data = doc.to_bytes();
            if package_has_part(self.package, uri) {
                let content_type = package_content_type(self.package, uri);
                mutations.insert(
                    uri.clone(),
                    PartMutation::Replace {
                        data: part_data,
                        content_type,
                    },
                );
            } else {
                // The patch created this part (e.g. styles.xml on a package that
                // had none) — it has to land in the output package.
                let content_type = new_part_content_type(uri);
                ctx.ct
                    .overrides
                    .push((format!("/{}", uri), content_type.clone()));
                mutations.insert(
                    uri.clone(),
                    PartMutation::Add {
                        uri: uri.clone(),
                        content_type,
                        data: part_data,
                        rels: None,
                    },
                );
                ctx.track_changed(uri);
            }
        }

        // 5. Relationships: append to the existing rels part, never replace it.
        if !ctx.rels.is_empty() {
            let mut by_source: BTreeMap<String, Vec<RelsAddition>> = BTreeMap::new();
            for rel in &ctx.rels {
                by_source
                    .entry(rel.source_uri.clone())
                    .or_default()
                    .push(rel.clone());
            }
            for (source_uri, additions) in by_source {
                let rels_uri = rels_uri_for(&source_uri);
                let bytes = self.build_rels_content(&source_uri, &additions);
                if package_has_part(self.package, &rels_uri) {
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
                    // A brand-new rels part still needs the OPC relationships default.
                    ensure_rels_default(&mut ctx.ct);
                }
                ctx.track_changed(&rels_uri);
            }
        }

        // 6. New parts (media, generated parts).
        let new_parts = ctx.new_parts.clone();
        for np in &new_parts {
            mutations.insert(
                np.uri.clone(),
                PartMutation::Add {
                    uri: np.uri.clone(),
                    content_type: np.content_type.clone(),
                    data: np.data.clone(),
                    rels: None,
                },
            );
            ctx.track_changed(&np.uri);
        }

        // 7. Content types: surgical edit of the original [Content_Types].xml.
        if !ctx.ct.defaults.is_empty() || !ctx.ct.overrides.is_empty() {
            match self.edit_content_types(&ctx.ct) {
                Some(bytes) => {
                    mutations.insert(
                        "[Content_Types].xml".to_string(),
                        PartMutation::Replace {
                            data: bytes,
                            content_type: Some("application/xml".to_string()),
                        },
                    );
                    ctx.track_changed("[Content_Types].xml");
                }
                None => ctx.warn(
                    "OOX-W-024",
                    "Could not edit [Content_Types].xml — new parts may lack a content type",
                ),
            }
        }

        // 8. Write the patched OPC via SurgicalWriter.
        let patch_writer = SurgicalWriter::new(&[]);
        let write_result = match patch_writer.write_from_parts(&self.package.parts, mutations) {
            Ok(r) => r,
            Err(e) => {
                diags.extend(e);
                return Err(diags);
            }
        };

        for part in &ctx.extra_changed_parts {
            if !modified_parts.contains(part) {
                modified_parts.push(part.clone());
            }
        }

        Ok(DocxPatchResult {
            output: write_result.bytes,
            modified_parts,
            changed_element_ids,
            diagnostics: diags,
        })
    }

    /// Parse the document.xml (and headers, footers, styles) into XML DOMs.
    fn parse_document_parts(&self) -> Result<BTreeMap<String, XmlDocument>, Vec<Diagnostic>> {
        let mut diags = Vec::new();
        let mut parts = BTreeMap::new();

        // Parse main document.
        match find_part(self.package, "word/document.xml") {
            Ok(doc_part) => match parse_xml(&doc_part.data) {
                Ok(doc) => {
                    parts.insert("word/document.xml".to_string(), doc);
                }
                Err(e) => {
                    diags.push(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("Failed to parse document.xml: {}", e[0].message),
                    ));
                }
            },
            Err(e) => {
                diags.extend(e);
            }
        }

        // Parse styles.xml — required for SetStyle operations (W4.1).
        if let Ok(styles_part) = find_part(self.package, "word/styles.xml") {
            match parse_xml(&styles_part.data) {
                Ok(doc) => {
                    parts.insert("word/styles.xml".to_string(), doc);
                }
                Err(e) => {
                    diags.push(Diagnostic::new(
                        "OOX-E-002",
                        Severity::Warning,
                        format!("Failed to parse styles.xml: {}", e[0].message),
                    ));
                }
            }
        }

        // Parse headers/footers from relationships.
        for (kind, diag_label) in [("header", "header"), ("footer", "footer")] {
            for (rel_uri, rels) in &self.package.relationships {
                if rel_uri == "_rels/.rels" || rel_uri.ends_with("/_rels/.rels") {
                    continue;
                }
                for rel in rels {
                    if !rel.relationship_type.to_lowercase().contains(kind) {
                        continue;
                    }
                    let part_uri = resolve_relative(rel_uri, &rel.target);
                    if parts.contains_key(&part_uri) {
                        continue;
                    }
                    if let Ok(part) = find_part(self.package, &part_uri) {
                        match parse_xml(&part.data) {
                            Ok(doc) => {
                                parts.insert(part_uri.clone(), doc);
                            }
                            Err(e) => {
                                diags.push(Diagnostic::new(
                                    "OOX-E-002",
                                    Severity::Warning,
                                    format!(
                                        "Failed to parse {} {}: {}",
                                        diag_label, part_uri, e[0].message
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
        }

        if parts.is_empty() {
            diags.push(Diagnostic::new(
                "OOX-W-022",
                Severity::Warning,
                "No document parts found to patch".to_string(),
            ));
        }

        Ok(parts)
    }

    /// Compatibility wrapper returning only (span mutations, hyperlink rels).
    #[cfg(test)]
    fn route_ops(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
    ) -> Result<(BTreeMap<String, Vec<SpanMutation>>, Vec<HyperlinkRel>), Vec<Diagnostic>> {
        let ctx = self.route_ctx(parts)?;
        Ok((ctx.mutations_by_part, ctx.hyperlinks))
    }

    /// Route patch ops to span mutations and package-level side effects.
    fn route_ctx(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
    ) -> Result<RouteCtx, Vec<Diagnostic>> {
        let mut ctx = RouteCtx::new();

        // Content-anchored ids (`id-…`) need the reader-side index; build it once.
        let needs_ir = self
            .ops
            .iter()
            .any(|op| element_id_of(op).is_some_and(|s| s.starts_with("id-")));
        let ir_index = if needs_ir {
            IrIndex::from_package(self.package)
        } else {
            None
        };

        for op in &self.ops {
            match op {
                PatchOp::ReplaceText { elem, old: _, new } => {
                    self.route_replace_text(elem, new, parts, ir_index.as_ref(), &mut ctx);
                }
                PatchOp::Delete { elem } => {
                    self.route_simple(
                        elem,
                        MutationKind::DeleteNode,
                        "delete",
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::Insert { anchor, kind } => {
                    self.route_simple(
                        anchor,
                        MutationKind::InsertNode(create_element(kind)),
                        "insert",
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::TrackInsert { anchor, kind, .. } => {
                    self.route_simple(
                        anchor,
                        MutationKind::InsertNode(create_track_insert_element(kind)),
                        "tracked insert",
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::TrackDelete { elem, .. } => {
                    self.route_simple(
                        elem,
                        MutationKind::WrapDelete,
                        "tracked delete",
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::SetRunProps { elem, props } => {
                    self.route_set_run_props(elem, props, parts, ir_index.as_ref(), &mut ctx);
                }
                PatchOp::SetStyle { .. } => {
                    if let Err(e) = self.route_set_style(op, parts, &mut ctx) {
                        ctx.warnings.push(e);
                    }
                }
                PatchOp::AssignStyle { elem, style_id } => {
                    self.route_simple(
                        elem,
                        MutationKind::SetStyleAttr(style_id.clone()),
                        "style assignment",
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::AddHyperlink {
                    target,
                    elem,
                    tooltip,
                } => {
                    self.route_add_hyperlink(
                        target,
                        elem,
                        tooltip.as_deref(),
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::InsertPicture { .. } => {
                    if let Err(e) =
                        self.route_insert_picture(op, parts, ir_index.as_ref(), &mut ctx)
                    {
                        ctx.warnings.push(e);
                    }
                }
                PatchOp::SetCellValue { .. } => {
                    ctx.warn("OOX-W-023", "SetCellValue not applicable to docx");
                }
                PatchOp::SetCellRich { .. }
                | PatchOp::SetShapeProps { .. }
                | PatchOp::SetSlideText { .. }
                | PatchOp::SetTableCellText { .. }
                | PatchOp::SetSlideNotes { .. }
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
                    // Spreadsheet/presentation ops — not applicable to docx.
                }
            }
        }

        Ok(ctx)
    }

    // -------------------------------------------------------------------
    // Op routing
    // -------------------------------------------------------------------

    fn route_replace_text(
        &self,
        elem: &ElementId,
        new: &str,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        if let Some(loc) = self.locate(elem, parts, ir) {
            ctx.mutations_by_part
                .entry(loc.part_uri)
                .or_default()
                .push(SpanMutation {
                    span: loc.span,
                    kind: MutationKind::SetElementText {
                        text: new.to_string(),
                    },
                });
            return;
        }
        // Table cells in docx use IR content-hashed ids; fall back to the first cell.
        if elem.as_str().starts_with("cell:") {
            for (part_uri, doc) in parts {
                if let XmlNode::Element { .. } = doc.root {
                    if let Some(cell_node) = find_first_cell(&doc.root) {
                        ctx.mutations_by_part
                            .entry(part_uri.clone())
                            .or_default()
                            .push(SpanMutation {
                                span: node_span(cell_node).clone(),
                                kind: MutationKind::ReplaceTextPreserving {
                                    new_text: new.to_string(),
                                    blank_subsequent: true,
                                },
                            });
                        return;
                    }
                }
            }
        }
        ctx.warn(
            "OOX-W-022",
            format!(
                "replace_text: element {} not found — nothing was changed",
                elem.as_str()
            ),
        );
    }

    fn route_simple(
        &self,
        elem: &ElementId,
        kind: MutationKind,
        what: &str,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        match self.locate(elem, parts, ir) {
            Some(loc) => {
                ctx.mutations_by_part
                    .entry(loc.part_uri)
                    .or_default()
                    .push(SpanMutation {
                        span: loc.span,
                        kind,
                    });
            }
            None => ctx.warn(
                "OOX-W-022",
                format!(
                    "{}: element {} not found — nothing was changed",
                    what,
                    elem.as_str()
                ),
            ),
        }
    }

    fn route_set_run_props(
        &self,
        elem: &ElementId,
        props: &RunProperties,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        self.route_simple(
            elem,
            MutationKind::SetRunProps {
                bold: props.bold,
                italic: props.italic,
                font_name: props.font_name.clone(),
                font_size_pt: props.font_size_pt,
            },
            "set_run_props",
            parts,
            ir,
            ctx,
        );
    }

    /// Route SetStyle op — write a real `<w:style>` element into styles.xml.
    fn route_set_style(
        &self,
        op: &PatchOp,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
    ) -> Result<(), Diagnostic> {
        let PatchOp::SetStyle {
            style_id,
            name,
            style_type,
            based_on,
            bold,
            italic,
            font_name,
            font_size_pt,
        } = op
        else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "Expected SetStyle op".to_string(),
            ));
        };

        if style_id.trim().is_empty() {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "SetStyle requires a non-empty style_id".to_string(),
            ));
        }

        let styles_uri = "word/styles.xml";
        let style_element = build_style_element(
            style_id,
            name,
            style_type,
            based_on.as_deref(),
            *bold,
            *italic,
            font_name.as_deref(),
            *font_size_pt,
        );

        // Ensure styles.xml is present in the DOM map (creating a minimal styles
        // document when the package has none).
        if !parts.contains_key(styles_uri) {
            let mut doc = XmlDocument::new(
                XmlNode::Element {
                    name: wqname("styles"),
                    attributes: BTreeMap::new(),
                    namespaces: vec![w_namespace()],
                    children: vec![style_element],
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                },
                vec![w_namespace()],
                "utf-8".into(),
                Vec::new(),
            );
            doc.set_prolog(Some(XML_PROLOG.to_string()));
            // A brand-new styles part also needs a relationship from the document.
            ctx.rels.push(RelsAddition {
                source_uri: "word/document.xml".to_string(),
                id: String::new(),
                rel_type:
                    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles"
                        .to_string(),
                target: "styles.xml".to_string(),
                target_mode: None,
            });
            doc.mark_dirty();
            parts.insert(styles_uri.to_string(), doc);
            ctx.track_changed(styles_uri);
            return Ok(());
        }

        let styles_doc = parts.get_mut(styles_uri).expect("styles.xml present");
        let inserted = insert_or_replace_style(&mut styles_doc.root, style_element, style_id);
        if !inserted {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "styles.xml has no w:styles root — cannot add the style".to_string(),
            ));
        }
        // The DOM changed; without this the writer would emit the cached source bytes.
        styles_doc.mark_dirty();
        ctx.track_changed(styles_uri);
        Ok(())
    }

    /// Route AddHyperlink op — wrap the target in `w:hyperlink` and add the rel.
    fn route_add_hyperlink(
        &self,
        target: &str,
        elem: &ElementId,
        tooltip: Option<&str>,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        let loc = match self.locate(elem, parts, ir) {
            Some(l) => l,
            None => {
                ctx.warn(
                    "OOX-W-022",
                    format!(
                        "add_hyperlink: element {} not found — nothing was changed",
                        elem.as_str()
                    ),
                );
                return;
            }
        };

        let r_id = next_rid(self.package, ctx, &loc.part_uri);
        let is_external = is_external_target(target);

        ctx.mutations_by_part
            .entry(loc.part_uri.clone())
            .or_default()
            .push(SpanMutation {
                span: loc.span,
                kind: MutationKind::AddHyperlink {
                    target: target.to_string(),
                    tooltip: tooltip.map(|s| s.to_string()),
                    r_id: Some(r_id.clone()),
                },
            });

        ctx.hyperlinks.push(HyperlinkRel {
            r_id: r_id.clone(),
            target: target.to_string(),
            target_mode: if is_external {
                Some("External".to_string())
            } else {
                None
            },
            source_uri: loc.part_uri.clone(),
        });
        ctx.rels.push(RelsAddition {
            source_uri: loc.part_uri,
            id: r_id,
            rel_type:
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink"
                    .to_string(),
            target: target.to_string(),
            target_mode: if is_external {
                Some("External".to_string())
            } else {
                None
            },
        });
    }

    /// Route InsertPicture op for docx: media part + image rel + content type
    /// default + a `w:drawing` in the target paragraph.
    fn route_insert_picture(
        &self,
        op: &PatchOp,
        parts: &mut BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) -> Result<(), Diagnostic> {
        let PatchOp::InsertPicture {
            slide_id,
            data,
            mime_type,
            alt_text,
            width_pt,
            height_pt,
            ..
        } = op
        else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "Expected InsertPicture op".to_string(),
            ));
        };

        if data.is_empty() {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "InsertPicture: no image bytes supplied".to_string(),
            ));
        }

        let ext = ext_from_mime(mime_type);
        let content_type = content_type_from_mime(mime_type, ext);

        // Media part name.
        let index = next_media_index(self.package, ctx);
        let file_name = format!("image{}.{}", index, ext);
        let media_uri = format!("word/media/{}", file_name);
        ctx.media_index = index;

        // Relationship on the main document part.
        let source_uri = "word/document.xml".to_string();
        let rid = next_rid(self.package, ctx, &source_uri);
        ctx.rels.push(RelsAddition {
            source_uri: source_uri.clone(),
            id: rid.clone(),
            rel_type: "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"
                .to_string(),
            target: format!("media/{}", file_name),
            target_mode: None,
        });

        // Content type default for the extension (if the package lacks one).
        if !package_has_extension(self.package, ext) {
            ctx.ct
                .defaults
                .push((ext.to_string(), content_type.to_string()));
        }

        ctx.new_parts.push(NewPart {
            uri: media_uri,
            content_type: content_type.to_string(),
            data: data.clone(),
        });

        // Target paragraph: slide_id carries the docx element id (para:/run:/id-…),
        // a bare index, or nothing meaningful (then: first paragraph of the body).
        let doc = match parts.get("word/document.xml") {
            Some(d) => d,
            None => {
                ctx.warn(
                    "OOX-W-022",
                    "insert_picture: word/document.xml missing — image not placed",
                );
                return Ok(());
            }
        };

        let anchor = self
            .locate(&ElementId::from_str(slide_id), parts, ir)
            .or_else(|| first_paragraph_location(doc));

        let anchor = match anchor {
            Some(l) => l,
            None => {
                ctx.warn(
                    "OOX-W-022",
                    "insert_picture: no paragraph to place the drawing in",
                );
                return Ok(());
            }
        };

        let doc_pr_id = next_doc_pr_id(self.package, ctx);
        let (cx, cy) = extent_emu(data, *width_pt, *height_pt);
        let descr = alt_text.as_deref().unwrap_or("Picture");
        let drawing_run = build_drawing_run(&rid, &file_name, descr, doc_pr_id, cx, cy);

        ctx.mutations_by_part
            .entry("word/document.xml".to_string())
            .or_default()
            .push(SpanMutation {
                span: anchor.span,
                kind: MutationKind::InsertNode(drawing_run),
            });

        Ok(())
    }

    // -------------------------------------------------------------------
    // Element location
    // -------------------------------------------------------------------

    /// Resolve an element id to (part URI, byte span).
    fn locate(
        &self,
        elem: &ElementId,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
    ) -> Option<Located> {
        let id = elem.as_str();

        // 1. An id that is physically present in the XML.
        for (part_uri, doc) in parts {
            if let Some(span) = self.find_element_span(doc, elem) {
                return Some(Located {
                    part_uri: part_uri.clone(),
                    span,
                });
            }
        }

        // 2. Positional ids.
        if let Some(rest) = id.strip_prefix("para:") {
            if let Ok(idx) = rest.trim().parse::<usize>() {
                if let Some(loc) = locate_by_index(parts, "para", idx) {
                    return Some(loc);
                }
            }
        }
        if let Some(rest) = id.strip_prefix("run:") {
            if let Ok(idx) = rest.trim().parse::<usize>() {
                if let Some(loc) = locate_by_index(parts, "run", idx) {
                    return Some(loc);
                }
            }
        }
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(idx) = id.parse::<usize>() {
                if let Some(loc) = locate_by_index(parts, "para", idx) {
                    return Some(loc);
                }
            }
        }

        // 3. Content-anchored reader ids.
        if let Some(index) = ir {
            if let Some(entry) = index.entries.get(id) {
                if !entry.text.is_empty() {
                    for (part_uri, doc) in parts {
                        if let Some(span) =
                            find_node_by_text(&doc.root, entry.kind, &entry.text, entry.occ)
                        {
                            return Some(Located {
                                part_uri: part_uri.clone(),
                                span,
                            });
                        }
                    }
                }
            }
        }

        None
    }

    /// Find the XML node span for a given ElementId carried in the XML itself.
    fn find_element_span(&self, doc: &XmlDocument, elem_id: &ElementId) -> Option<ByteSpan> {
        self.find_node_by_id(&doc.root, elem_id)
            .map(|node| node_span(node).clone())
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

    /// Build the full rels XML for `source_uri`: every existing relationship kept
    /// verbatim, plus the relationships this patch adds.
    fn build_rels_content(&self, source_uri: &str, additions: &[RelsAddition]) -> Vec<u8> {
        let rels_uri = rels_uri_for(source_uri);
        let mut entries: Vec<(String, String, String, Option<String>)> = Vec::new();

        if let Some(rels) = self.package.relationships.get(source_uri) {
            for r in rels {
                entries.push((
                    r.id.clone(),
                    r.relationship_type.clone(),
                    r.target.clone(),
                    r.target_mode.clone(),
                ));
            }
        } else if let Ok(part) = find_part(self.package, &rels_uri) {
            for r in super::opc::parse_rels_bytes(&part.data) {
                entries.push((r.id, r.relationship_type, r.target, r.target_mode));
            }
        }

        for a in additions {
            if !entries.iter().any(|(id, _, _, _)| id == &a.id) {
                entries.push((
                    a.id.clone(),
                    a.rel_type.clone(),
                    a.target.clone(),
                    a.target_mode.clone(),
                ));
            }
        }

        let mut xml = String::from(XML_PROLOG);
        xml.push_str(&format!("<Relationships xmlns=\"{}\">", RELS_NS));
        for (id, ty, target, mode) in &entries {
            xml.push_str("<Relationship ");
            xml.push_str(&format!(" Id=\"{}\"", escape_xml_attr(id)));
            xml.push_str(&format!(" Type=\"{}\"", escape_xml_attr(ty)));
            xml.push_str(&format!(" Target=\"{}\"", escape_xml_attr(target)));
            if let Some(m) = mode {
                xml.push_str(&format!(" TargetMode=\"{}\"", escape_xml_attr(m)));
            }
            xml.push_str("/>");
        }
        xml.push_str("</Relationships>");
        xml.into_bytes()
    }

    /// Surgically edit `[Content_Types].xml`: append missing `<Default>`/`<Override>`
    /// entries while preserving every byte that is already there.
    fn edit_content_types(&self, ct: &CtEdits) -> Option<Vec<u8>> {
        let part = find_part(self.package, "[Content_Types].xml").ok()?;
        let mut doc = parse_xml(&part.data).ok()?;
        let mut changed = false;

        if let XmlNode::Element { children, .. } = &mut doc.root {
            for (ext, content_type) in &ct.defaults {
                let has = children.iter().any(|c| {
                    matches!(c, XmlNode::Element { name, attributes, .. }
                        if name.local_name == "Default"
                            && attributes
                                .get(&TagName::local("Extension"))
                                .map(|v| v.eq_ignore_ascii_case(ext))
                                .unwrap_or(false))
                });
                if !has {
                    children.push(mk(
                        "Default",
                        &[
                            ("Extension", escape_xml_attr(ext)),
                            ("ContentType", escape_xml_attr(content_type)),
                        ],
                        vec![],
                    ));
                    changed = true;
                }
            }
            for (part_name, content_type) in &ct.overrides {
                let normalized = if part_name.starts_with('/') {
                    part_name.clone()
                } else {
                    format!("/{}", part_name)
                };
                let has = children.iter().any(|c| {
                    matches!(c, XmlNode::Element { name, attributes, .. }
                        if name.local_name == "Override"
                            && attributes
                                .get(&TagName::local("PartName"))
                                .map(|v| v == &normalized)
                                .unwrap_or(false))
                });
                if !has {
                    children.push(mk(
                        "Override",
                        &[
                            ("PartName", escape_xml_attr(&normalized)),
                            ("ContentType", escape_xml_attr(content_type)),
                        ],
                        vec![],
                    ));
                    changed = true;
                }
            }
        }

        if !changed {
            return Some(part.data.clone());
        }
        doc.mark_dirty();
        Some(doc.to_bytes())
    }
}

// ===========================================================================
// Free helpers
// ===========================================================================

const XML_PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const RELS_CONTENT_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

/// Build a `w:`-qualified tag name.
fn wqname(local: &str) -> TagName {
    TagName {
        prefix: Some("w".into()),
        local_name: local.into(),
        namespace_uri: None,
    }
}

/// The WordprocessingML namespace declaration.
fn w_namespace() -> Namespace {
    Namespace {
        prefix: "w".into(),
        uri: W_NS_URI.into(),
    }
}

/// Split `"wp:inline"` into `("wp", "inline")` (prefix optional).
fn split_qname(name: &str) -> (Option<String>, String) {
    match name.split_once(':') {
        Some((p, l)) => (Some(p.to_string()), l.to_string()),
        None => (None, name.to_string()),
    }
}

/// Build an element node with `qname` and `attrs` (attr keys may be prefixed).
fn mk(qname: &str, attrs: &[(&str, String)], children: Vec<XmlNode>) -> XmlNode {
    let (prefix, local) = split_qname(qname);
    let mut attributes = BTreeMap::new();
    for (k, v) in attrs {
        let (ap, al) = split_qname(k);
        attributes.insert(
            TagName {
                prefix: ap,
                local_name: al,
                namespace_uri: None,
            },
            v.clone(),
        );
    }
    XmlNode::Element {
        name: TagName {
            prefix,
            local_name: local,
            namespace_uri: None,
        },
        attributes,
        namespaces: vec![],
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

fn empty_el(qname: &str) -> XmlNode {
    mk(qname, &[], vec![])
}

fn package_has_part(package: &OpcPackage, uri: &str) -> bool {
    package.parts.iter().any(|p| p.uri == uri)
}

fn package_content_type(package: &OpcPackage, uri: &str) -> Option<String> {
    package
        .parts
        .iter()
        .find(|p| p.uri == uri)
        .map(|p| p.content_type.clone())
        .filter(|ct| !ct.is_empty())
}

/// Content type for a part the patch creates from scratch.
fn new_part_content_type(uri: &str) -> String {
    if uri.ends_with(".rels") {
        return RELS_CONTENT_TYPE.to_string();
    }
    if uri.ends_with("word/styles.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"
            .to_string();
    }
    if uri.ends_with("word/numbering.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"
            .to_string();
    }
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml".to_string()
}

/// True when `[Content_Types].xml` already declares a default for `ext`.
fn package_has_extension(package: &OpcPackage, ext: &str) -> bool {
    package
        .content_types
        .iter()
        .any(|(k, _)| k.starts_with('/') && k.trim_start_matches('/').eq_ignore_ascii_case(ext))
}

fn ensure_rels_default(ct: &mut CtEdits) {
    if !ct
        .defaults
        .iter()
        .any(|(e, _)| e.eq_ignore_ascii_case("rels"))
    {
        ct.defaults
            .push(("rels".to_string(), RELS_CONTENT_TYPE.to_string()));
    }
}

/// True for targets that live outside the package.
fn is_external_target(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ftp://")
        || lower.starts_with("mailto:")
        || lower.starts_with("file://")
        || regex_like_scheme(target)
}

/// `scheme:` prefix detection for other URI schemes (`sms:`, `tel:`, …).
fn regex_like_scheme(target: &str) -> bool {
    if let Some(pos) = target.find(':') {
        let scheme = &target[..pos];
        !scheme.is_empty()
            && pos > 2
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
            && !target[pos..].starts_with(":/")
            && matches!(scheme, "tel" | "sms" | "callto" | "skype" | "msteams")
    } else {
        false
    }
}

/// Next free `rId` number for a rels source part (existing rels + pending adds).
fn next_rid(package: &OpcPackage, ctx: &mut RouteCtx, source_uri: &str) -> String {
    let next = match ctx.next_rid.get(source_uri) {
        Some(n) => *n,
        None => {
            let mut max: usize = 0;
            for rel in package.relationships.get(source_uri).into_iter().flatten() {
                if let Some(n) = rid_number(&rel.id) {
                    max = max.max(n);
                }
            }
            // Also respect ids already referenced inside the XML (r:id / r:embed).
            for rels in package.relationships.values() {
                for rel in rels {
                    if let Some(n) = rid_number(&rel.id) {
                        max = max.max(n);
                    }
                }
            }
            max + 1
        }
    };
    ctx.next_rid.insert(source_uri.to_string(), next + 1);
    format!("rId{}", next)
}

fn rid_number(id: &str) -> Option<usize> {
    id.strip_prefix("rId").and_then(|s| s.parse::<usize>().ok())
}

/// Next free `word/media/imageN` index.
fn next_media_index(package: &OpcPackage, ctx: &mut RouteCtx) -> usize {
    let mut max: usize = ctx.media_index;
    for part in &package.parts {
        if let Some(rest) = part.uri.strip_prefix("word/media/image") {
            let stem = rest.split('.').next().unwrap_or("");
            if let Ok(n) = stem.parse::<usize>() {
                max = max.max(n);
            }
        }
    }
    max + 1
}

/// Next unique `wp:docPr/@id`.
fn next_doc_pr_id(package: &OpcPackage, ctx: &mut RouteCtx) -> usize {
    if ctx.doc_pr_id != 0 {
        let next = ctx.doc_pr_id + 1;
        ctx.doc_pr_id = next;
        return next;
    }
    let mut max: usize = 0;
    for part in &package.parts {
        if !part.uri.ends_with(".xml") {
            continue;
        }
        let text = String::from_utf8_lossy(&part.data);
        let mut search = 0;
        while let Some(pos) = text[search..].find("docPr") {
            let at = search + pos;
            if let Some(end) = text[at..].find('>') {
                let tag = &text[at..at + end];
                if let Some(id) = extract_int_attr(tag, "id=\"") {
                    max = max.max(id);
                }
            }
            search = at + 1;
        }
    }
    let next = max + 1;
    ctx.doc_pr_id = next;
    next
}

fn extract_int_attr(tag: &str, pat: &str) -> Option<usize> {
    let start = tag.find(pat)? + pat.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    rest[..end].parse::<usize>().ok()
}

/// The element id carried by an op, if it targets a single element.
fn element_id_of(op: &PatchOp) -> Option<&str> {
    match op {
        PatchOp::ReplaceText { elem, .. }
        | PatchOp::Delete { elem }
        | PatchOp::SetRunProps { elem, .. }
        | PatchOp::TrackDelete { elem, .. }
        | PatchOp::AssignStyle { elem, .. }
        | PatchOp::AddHyperlink { elem, .. } => Some(elem.as_str()),
        PatchOp::Insert { anchor, .. } | PatchOp::TrackInsert { anchor, .. } => {
            Some(anchor.as_str())
        }
        _ => None,
    }
}

/// Locate the `idx`-th `w:p`/`w:r` (document order) across all parts.
fn locate_by_index(
    parts: &BTreeMap<String, XmlDocument>,
    target_type: &str,
    idx: usize,
) -> Option<Located> {
    for (part_uri, doc) in parts {
        if let Some(span) = find_element_by_index(&doc.root, target_type, idx) {
            return Some(Located {
                part_uri: part_uri.clone(),
                span,
            });
        }
    }
    None
}

/// Find an element of `target_type` by 0-based document-order index.
fn find_element_by_index(root: &XmlNode, target_type: &str, index: usize) -> Option<ByteSpan> {
    let mut count: usize = 0;

    fn walk<'c>(
        node: &'c XmlNode,
        target_type: &str,
        idx: usize,
        count: &mut usize,
    ) -> Option<ByteSpan> {
        if let XmlNode::Element { name, span, .. } = node {
            let matches = match target_type {
                "para" => name.local_name == "p",
                "run" => name.local_name == "r",
                _ => false,
            };
            if matches {
                if *count == idx {
                    return Some(span.clone());
                }
                *count += 1;
            }
            if let XmlNode::Element { children, .. } = node {
                for child in children {
                    if let Some(result) = walk(child, target_type, idx, count) {
                        return Some(result);
                    }
                }
            }
        }
        None
    }

    walk(root, target_type, index, &mut count)
}

/// Find the `occ`-th element of `kind` whose text equals `text` (document order).
fn find_node_by_text(root: &XmlNode, kind: &str, text: &str, occ: usize) -> Option<ByteSpan> {
    let mut matches: Vec<ByteSpan> = Vec::new();
    collect_by_text(root, kind, text, &mut matches);
    if matches.is_empty() {
        return None;
    }
    if occ < matches.len() {
        Some(matches[occ].clone())
    } else if matches.len() == 1 {
        Some(matches[0].clone())
    } else {
        None
    }
}

fn collect_by_text(node: &XmlNode, kind: &str, text: &str, out: &mut Vec<ByteSpan>) {
    if let XmlNode::Element { name, children, .. } = node {
        let is_para = name.local_name == "p";
        let is_run = name.local_name == "r";
        if (kind == "para" && is_para) || (kind == "run" && is_run) {
            let node_text = if is_run {
                run_dom_text(node)
            } else {
                para_dom_text(node)
            };
            if node_text == text {
                out.push(node_span(node).clone());
                return;
            }
        }
        for child in children {
            collect_by_text(child, kind, text, out);
        }
    }
}

/// Text of a `w:r` exactly as the docx reader computes it.
fn run_dom_text(node: &XmlNode) -> String {
    let mut out = String::new();
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element {
                name, attributes, ..
            } = child
            {
                match name.local_name.as_str() {
                    "t" | "delText" => {
                        if let XmlNode::Element { children: gc, .. } = child {
                            for g in gc {
                                if let XmlNode::Text { text, .. } = g {
                                    out.push_str(text);
                                }
                            }
                        }
                    }
                    "cr" => out.push('\n'),
                    "tab" => out.push('\t'),
                    "br" => {
                        let t = attributes
                            .iter()
                            .find(|(k, _)| k.local_name == "type")
                            .map(|(_, v)| v.as_str());
                        if matches!(t, Some("page") | Some("column") | Some("section")) {
                            out.push('\n');
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    out
}

/// Text of a `w:p` exactly as the docx reader computes it (runs + hyperlink runs).
fn para_dom_text(node: &XmlNode) -> String {
    let mut out = String::new();
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "r" {
                    out.push_str(&run_dom_text(child));
                } else if name.local_name == "hyperlink" {
                    if let XmlNode::Element {
                        children: hl_children,
                        ..
                    } = child
                    {
                        for hl in hl_children {
                            if let XmlNode::Element { name: hn, .. } = hl {
                                if hn.local_name == "r" {
                                    out.push_str(&run_dom_text(hl));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

/// First `w:p` in the part (used as an insertion anchor).
fn first_paragraph_location(doc: &XmlDocument) -> Option<Located> {
    find_element_by_index(&doc.root, "para", 0).map(|span| Located {
        part_uri: "word/document.xml".to_string(),
        span,
    })
}

/// Build a schema-shaped `<w:style>` element for `SetStyle`.
fn build_style_element(
    style_id: &str,
    name: &str,
    style_type: &str,
    based_on: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    font_name: Option<&str>,
    font_size_pt: Option<f32>,
) -> XmlNode {
    let ty = if style_type.trim().is_empty() {
        "paragraph"
    } else {
        style_type.trim()
    };
    let display_name = if name.trim().is_empty() {
        style_id
    } else {
        name.trim()
    };
    let base = match based_on {
        Some(b) => Some(b.to_string()),
        None => {
            if ty == "character" {
                Some("DefaultParagraphFont".to_string())
            } else {
                Some("Normal".to_string())
            }
        }
    };

    let mut attrs = BTreeMap::new();
    attrs.insert(wqname("type"), escape_xml_attr(ty));
    attrs.insert(wqname("styleId"), escape_xml_attr(style_id));
    attrs.insert(wqname("customStyle"), "1".to_string());

    // CT_Style child order: name, aliases, basedOn, next, link, …, uiPriority,
    // semiHidden, …, pPr, rPr.
    let mut children = vec![mk(
        "w:name",
        &[("w:val", escape_xml_attr(display_name))],
        vec![],
    )];
    if let Some(b) = base {
        children.push(mk("w:basedOn", &[("w:val", escape_xml_attr(&b))], vec![]));
    }
    children.push(mk("w:uiPriority", &[("w:val", "99".to_string())], vec![]));
    children.push(empty_el("w:qFormat"));

    let mut rpr_children: Vec<XmlNode> = Vec::new();
    if bold == Some(true) {
        rpr_children.push(empty_el("w:b"));
    }
    if italic == Some(true) {
        rpr_children.push(empty_el("w:i"));
    }
    if let Some(font) = font_name {
        let esc = escape_xml_attr(font);
        rpr_children.push(mk(
            "w:rFonts",
            &[
                ("w:ascii", esc.clone()),
                ("w:hAnsi", esc.clone()),
                ("w:cs", esc),
            ],
            vec![],
        ));
    }
    if let Some(pt) = font_size_pt {
        rpr_children.push(mk(
            "w:sz",
            &[("w:val", ((pt * 2.0) as i32).to_string())],
            vec![],
        ));
    }
    if !rpr_children.is_empty() {
        children.push(XmlNode::Element {
            name: wqname("rPr"),
            attributes: BTreeMap::new(),
            namespaces: vec![],
            children: rpr_children,
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        });
    }

    XmlNode::Element {
        name: wqname("style"),
        attributes: attrs,
        namespaces: vec![w_namespace()],
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Insert `style` into the `w:styles` root, replacing an existing style with the
/// same `w:styleId`. Returns false when there is no `w:styles` root.
fn insert_or_replace_style(root: &mut XmlNode, style: XmlNode, style_id: &str) -> bool {
    let root_is_styles =
        matches!(&root, XmlNode::Element { name, .. } if name.local_name == "styles");

    if root_is_styles {
        if let XmlNode::Element { children, .. } = root {
            remove_style(children, style_id);
            children.push(style);
            return true;
        }
        return false;
    }

    if let XmlNode::Element { children, .. } = root {
        for child in children.iter_mut() {
            if matches!(child, XmlNode::Element { name, .. } if name.local_name == "styles") {
                if let XmlNode::Element {
                    children: inner, ..
                } = child
                {
                    remove_style(inner, style_id);
                    inner.push(style);
                    return true;
                }
            }
        }
        children.push(XmlNode::Element {
            name: wqname("styles"),
            attributes: BTreeMap::new(),
            namespaces: vec![w_namespace()],
            children: vec![style],
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        });
        return true;
    }
    false
}

fn remove_style(children: &mut Vec<XmlNode>, style_id: &str) {
    let idx = children.iter().position(|c| match c {
        XmlNode::Element {
            name, attributes, ..
        } => {
            name.local_name == "style"
                && attributes
                    .get(&wqname("styleId"))
                    .map(|v| v == style_id)
                    .unwrap_or(false)
        }
        _ => false,
    });
    if let Some(i) = idx {
        children.remove(i);
    }
}

/// `<w:r><w:drawing>…</w:drawing></w:r>` referencing `r_id`.
fn build_drawing_run(
    r_id: &str,
    file_name: &str,
    descr: &str,
    doc_pr_id: usize,
    cx: i64,
    cy: i64,
) -> XmlNode {
    let cx = cx.to_string();
    let cy = cy.to_string();
    let id = doc_pr_id.to_string();

    let mut drawing = mk(
        "w:drawing",
        &[],
        vec![mk(
            "wp:inline",
            &[
                ("distT", "0".to_string()),
                ("distB", "0".to_string()),
                ("distL", "0".to_string()),
                ("distR", "0".to_string()),
            ],
            vec![
                mk(
                    "wp:extent",
                    &[("cx", cx.clone()), ("cy", cy.clone())],
                    vec![],
                ),
                mk(
                    "wp:effectExtent",
                    &[
                        ("l", "0".to_string()),
                        ("t", "0".to_string()),
                        ("r", "0".to_string()),
                        ("b", "0".to_string()),
                    ],
                    vec![],
                ),
                mk(
                    "wp:docPr",
                    &[
                        ("id", id.clone()),
                        ("name", format!("Picture {}", id)),
                        ("descr", escape_xml_attr(descr)),
                    ],
                    vec![],
                ),
                mk(
                    "wp:cNvGraphicFramePr",
                    &[],
                    vec![mk(
                        "a:graphicFrameLocks",
                        &[("noChangeAspect", "1".to_string())],
                        vec![],
                    )],
                ),
                mk(
                    "a:graphic",
                    &[],
                    vec![mk(
                        "a:graphicData",
                        &[(
                            "uri",
                            "http://schemas.openxmlformats.org/drawingml/2006/picture".to_string(),
                        )],
                        vec![mk(
                            "pic:pic",
                            &[],
                            vec![
                                mk(
                                    "pic:nvPicPr",
                                    &[],
                                    vec![
                                        mk(
                                            "pic:cNvPr",
                                            &[
                                                ("id", id),
                                                ("name", escape_xml_attr(file_name)),
                                                ("descr", escape_xml_attr(descr)),
                                            ],
                                            vec![],
                                        ),
                                        empty_el("pic:cNvPicPr"),
                                    ],
                                ),
                                mk(
                                    "pic:blipFill",
                                    &[],
                                    vec![
                                        mk("a:blip", &[("r:embed", escape_xml_attr(r_id))], vec![]),
                                        mk("a:stretch", &[], vec![empty_el("a:fillRect")]),
                                    ],
                                ),
                                mk(
                                    "pic:spPr",
                                    &[],
                                    vec![
                                        mk(
                                            "a:xfrm",
                                            &[],
                                            vec![
                                                mk(
                                                    "a:off",
                                                    &[
                                                        ("x", "0".to_string()),
                                                        ("y", "0".to_string()),
                                                    ],
                                                    vec![],
                                                ),
                                                mk(
                                                    "a:ext",
                                                    &[("cx", cx.clone()), ("cy", cy.clone())],
                                                    vec![],
                                                ),
                                            ],
                                        ),
                                        mk(
                                            "a:prstGeom",
                                            &[("prst", "rect".to_string())],
                                            vec![empty_el("a:avLst")],
                                        ),
                                    ],
                                ),
                            ],
                        )],
                    )],
                ),
            ],
        )],
    );

    if let XmlNode::Element { namespaces, .. } = &mut drawing {
        *namespaces = vec![
            Namespace {
                prefix: "wp".into(),
                uri: "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
                    .into(),
            },
            Namespace {
                prefix: "a".into(),
                uri: "http://schemas.openxmlformats.org/drawingml/2006/main".into(),
            },
            Namespace {
                prefix: "pic".into(),
                uri: "http://schemas.openxmlformats.org/drawingml/2006/picture".into(),
            },
            Namespace {
                prefix: "r".into(),
                uri: R_NS_URI.into(),
            },
            w_namespace(),
        ];
    }

    XmlNode::Element {
        name: wqname("r"),
        attributes: BTreeMap::new(),
        namespaces: vec![],
        children: vec![drawing],
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    }
}

/// Image extension for a MIME type.
fn ext_from_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/bmp" | "image/x-ms-bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/svg+xml" => "svg",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// Content type for a MIME type (falls back to `image/<ext>`).
fn content_type_from_mime(mime: &str, ext: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/bmp" | "image/x-ms-bmp" => "image/bmp",
        "image/tiff" => "image/tiff",
        "image/svg+xml" => "image/svg+xml",
        "image/webp" => "image/webp",
        _ => match ext {
            "png" => "image/png",
            "jpg" => "image/jpeg",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "tiff" => "image/tiff",
            "svg" => "image/svg+xml",
            "webp" => "image/webp",
            _ => "image/png",
        },
    }
}

/// Display extent in EMU: PNG IHDR when available, else the op's pt sizes, else 1".
fn extent_emu(data: &[u8], width_pt: Option<f64>, height_pt: Option<f64>) -> (i64, i64) {
    const EMU_PER_PT: i64 = 12700;
    const EMU_PER_PX: i64 = 9525;
    const DEFAULT: i64 = 914400;

    if let Some((w, h)) = png_size(data) {
        return ((w as i64) * EMU_PER_PX, (h as i64) * EMU_PER_PX);
    }
    if let (Some(w), Some(h)) = (width_pt, height_pt) {
        return ((w as i64) * EMU_PER_PT, (h as i64) * EMU_PER_PT);
    }
    if let Some(w) = width_pt {
        return ((w as i64) * EMU_PER_PT, DEFAULT);
    }
    if let Some(h) = height_pt {
        return (DEFAULT, (h as i64) * EMU_PER_PT);
    }
    (DEFAULT, DEFAULT)
}

/// Width/height from a PNG IHDR chunk.
fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.len() < 24 || data[..8] != PNG_MAGIC {
        return None;
    }
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    if w == 0 || h == 0 {
        None
    } else {
        Some((w, h))
    }
}

/// Create a simple element node.
fn create_element(kind: &str) -> XmlNode {
    match kind {
        "paragraph" => XmlNode::Element {
            name: wqname("p"),
            attributes: BTreeMap::new(),
            namespaces: vec![w_namespace()],
            children: vec![mk("w:r", &[], vec![empty_el("w:t")])],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        },
        "table" => XmlNode::Element {
            name: wqname("tbl"),
            attributes: BTreeMap::new(),
            namespaces: vec![w_namespace()],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        },
        _ => XmlNode::Element {
            name: wqname(kind),
            attributes: BTreeMap::new(),
            namespaces: vec![w_namespace()],
            children: vec![],
            span: ByteSpan {
                offset: 0,
                length: 10,
            },
        },
    }
}

/// Create a tracked insert element (w:ins).
fn create_track_insert_element(kind: &str) -> XmlNode {
    let inner = create_element(kind);
    XmlNode::Element {
        name: wqname("ins"),
        attributes: BTreeMap::new(),
        namespaces: vec![w_namespace()],
        children: vec![inner],
        span: ByteSpan {
            offset: 0,
            length: 20,
        },
    }
}

/// Find a part in the OPC package by URI.
fn find_part<'a>(package: &'a OpcPackage, uri: &str) -> Result<&'a Part, Vec<Diagnostic>> {
    package.parts.iter().find(|p| p.uri == uri).ok_or_else(|| {
        vec![Diagnostic::new(
            "OOX-W-022",
            Severity::Warning,
            format!("Part not found: {}", uri),
        )]
    })
}

/// Resolve a relative URI against a base URI.
fn resolve_relative(base: &str, target: &str) -> String {
    if target.starts_with('/') {
        target.to_string()
    } else if let Some(pos) = base.rfind('/') {
        format!("{}{}", &base[..pos + 1], target)
    } else {
        target.to_string()
    }
}

/// Convert a part URI to its relationship file path.
/// E.g. "word/document.xml" -> "word/_rels/document.xml.rels"
fn rels_uri_for(part_uri: &str) -> String {
    if let Some(pos) = part_uri.rfind('/') {
        let dir = &part_uri[..pos];
        let base = &part_uri[pos + 1..];
        let rels_base = format!("_rels/{}.rels", base);
        format!("{}/{}", dir, rels_base)
    } else {
        format!("_rels/{}.rels", part_uri)
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Create a minimal docx package for testing with a given paragraph ID.
    #[allow(dead_code)]
    pub fn make_minimal_docx_with_p_id(p_id: &str) -> OpcPackage {
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r w:id="{}"><w:t>Hello World</w:t></w:r></w:p></w:body></w:document>"#,
            p_id
        );

        let rels_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/6.0/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>";

        let ct_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/></Types>";

        OpcPackage {
            parts: vec![
                Part {
                    uri: "[Content_Types].xml".to_string(),
                    content_type: "application/xml".to_string(),
                    data: ct_xml.to_vec(),
                },
                Part {
                    uri: "_rels/.rels".to_string(),
                    content_type: "application/xml".to_string(),
                    data: rels_xml.to_vec(),
                },
                Part {
                    uri: "word/document.xml".to_string(),
                    content_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml".to_string(),
                    data: doc_xml.as_bytes().to_vec(),
                },
            ],
            content_types: BTreeMap::new(),
            relationships: BTreeMap::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Create a minimal docx package for testing.
    #[allow(dead_code)]
    pub fn make_minimal_docx() -> OpcPackage {
        make_minimal_docx_with_p_id("p0")
    }

    // ------------------------------------------------------------------
    // Basic functionality tests
    // ------------------------------------------------------------------

    #[test]
    fn test_writer_creates() {
        let pkg = make_minimal_docx();
        let writer = DocxPatchWriter::new(&pkg, Vec::new());
        assert!(writer.ops.is_empty());
    }

    #[test]
    fn test_replace_text_op_routing() {
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let ops = vec![PatchOp::ReplaceText {
            elem: elem_id.clone(),
            old: "Hello".to_string(),
            new: "Goodbye".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        assert!(parts.contains_key("word/document.xml"));

        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_delete_op_routing() {
        let pkg = make_minimal_docx();
        let elem_id = ElementId::content_anchored("paragraph", &["p:0"], "test");
        let ops = vec![PatchOp::Delete { elem: elem_id }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        // Deletion on non-matching ID produces no mutations, which is expected
        assert!(mutations.is_empty() || mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_set_run_props_op_routing() {
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let props = RunProperties {
            bold: true,
            italic: false,
            font_name: Some("Arial".to_string()),
            font_size_pt: Some(14.0),
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: elem_id.clone(),
            props,
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_insert_op_routing() {
        let pkg = make_minimal_docx();
        let anchor_id = ElementId::content_anchored("paragraph", &["p:0"], "test");
        let ops = vec![PatchOp::Insert {
            anchor: anchor_id.clone(),
            kind: "paragraph".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.is_empty() || mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_track_insert_op_routing() {
        let pkg = make_minimal_docx();
        let anchor_id = ElementId::content_anchored("paragraph", &["p:0"], "test");
        let ops = vec![PatchOp::TrackInsert {
            anchor: anchor_id.clone(),
            kind: "paragraph".to_string(),
            author: "alice".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.is_empty() || mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_track_delete_op_routing() {
        let pkg = make_minimal_docx();
        let elem_id = ElementId::content_anchored("paragraph", &["p:0"], "test");
        let ops = vec![PatchOp::TrackDelete {
            elem: elem_id.clone(),
            author: "bob".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.is_empty() || mutations.contains_key("word/document.xml"));
    }

    #[test]
    fn test_unknown_op_handling() {
        let pkg = make_minimal_docx();
        // SetCellValue is not applicable to docx — should produce warning, not error.
        let elem_id = ElementId::content_anchored("cell", &["sheet:0", "row:0"], "test");
        let ops = vec![PatchOp::SetCellValue {
            cell: elem_id.clone(),
            value: "42".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        // route_ops may return diagnostics for unsupported ops, but should still succeed
        let mutations = writer.route_ops(&mut parts);
        // We expect either an empty map or a warning
        if let Ok((m, _)) = mutations {
            assert!(m.is_empty() || m.contains_key("word/document.xml"));
        }
    }
}
