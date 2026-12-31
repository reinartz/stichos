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

use super::executor::utc_now_iso;
use super::opc::{OpcPackage, Part};
use super::revision_writer::RevisionWriter;
use super::span_mut::{
    apply_span_mutations, find_first_cell, find_node_at_span, node_span, MutationKind,
    SpanMutation, R_NS_URI, W_NS_URI,
};
use super::writer::{PartMutation, SurgicalWriter};
use super::xml::{
    escape_xml_attr, escape_xml_text, parse_xml, ByteSpan, Namespace, TagName, XmlDocument, XmlNode,
};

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
    /// Structural DOCX ops applied directly to the parsed DOM after span edits.
    direct_ops: Vec<PatchOp>,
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
            direct_ops: Vec::new(),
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

/// Temporary attribute stamped on DOM nodes so sequential direct ops keep
/// resolving the same element after earlier ops mutate its text.
const TARGET_ATTR: &str = "stichos-target";

impl IrIndex {
    /// Stamp every requested id onto its matching DOM node (by reader text + occurrence).
    fn stamp_targets(&self, parts: &mut BTreeMap<String, XmlDocument>, ids: &[ElementId]) {
        let Some(doc) = parts
            .iter_mut()
            .find(|(k, _)| k.ends_with("document.xml"))
            .map(|(_, d)| d)
        else {
            return;
        };
        let Some(body) = document_body_mut(doc) else {
            return;
        };
        let mut stamped = false;
        for id in ids {
            let Some(entry) = self.entries.get(id.as_str()) else {
                continue;
            };
            let local = match entry.kind {
                "para" => "p",
                "table" => "tbl",
                _ => continue,
            };
            let mut seen = 0usize;
            for child in body.iter_mut() {
                if stamp_target_in_node(
                    child,
                    local,
                    &entry.text,
                    entry.occ,
                    &mut seen,
                    id.as_str(),
                ) {
                    stamped = true;
                    break;
                }
            }
        }
        if stamped {
            doc.mark_dirty();
        }
    }
}

fn stamp_target_in_node(
    node: &mut XmlNode,
    local: &str,
    text: &str,
    occ: usize,
    seen: &mut usize,
    marker: &str,
) -> bool {
    let node_text = element_text(node);
    let node_local_name = node_local(node).map(|s| s.to_string());
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return false;
    };
    let is_match = node_local_name.as_deref() == Some(local) && node_text == text;
    if is_match {
        if *seen == occ {
            attributes.insert(TagName::local(TARGET_ATTR), marker.to_string());
            return true;
        }
        *seen += 1;
    }
    for child in children.iter_mut() {
        if stamp_target_in_node(child, local, text, occ, seen, marker) {
            return true;
        }
    }
    false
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
                let mut text = String::new();
                for row in &table.rows {
                    for cell in &row.cells {
                        collect_item_text(&cell.contents, &mut text);
                    }
                }
                out.push((table.id.as_str().to_string(), "table", text));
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

fn collect_item_text(items: &[SectionItem], out: &mut String) {
    for item in items {
        match item {
            SectionItem::Paragraph(p) => {
                for run in &p.runs {
                    out.push_str(&run.text);
                }
            }
            SectionItem::Table(table) => {
                for row in &table.rows {
                    for cell in &row.cells {
                        collect_item_text(&cell.contents, out);
                    }
                }
            }
            SectionItem::List(list) => {
                for entry in &list.items {
                    collect_item_text(&entry.content, out);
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

        // 3b. Apply structural DOCX ops directly to the parsed DOM.
        let direct_ids: Vec<ElementId> = ctx
            .direct_ops
            .iter()
            .filter_map(element_id_of)
            .filter(|id| id.starts_with("id-"))
            .map(ElementId::from_str)
            .collect();
        if !direct_ids.is_empty() {
            if let Some(ir) = IrIndex::from_package(self.package) {
                ir.stamp_targets(&mut parts, &direct_ids);
            }
        }
        for op in ctx.direct_ops.clone() {
            if let Err(e) = self.apply_direct_op(&op, &mut parts, &mut ctx) {
                diags.push(e);
            }
        }
        if !ctx.direct_ops.is_empty() {
            for doc in parts.values_mut() {
                if strip_target_markers(&mut doc.root) {
                    doc.mark_dirty();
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
                PatchOp::ReplaceText { elem, old, new } => {
                    self.route_replace_text(elem, old, new, parts, ir_index.as_ref(), &mut ctx);
                }
                PatchOp::Delete { elem } => {
                    self.route_simple(
                        elem,
                        MutationKind::DeleteNode,
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::Insert { anchor, kind } => {
                    self.route_simple(
                        anchor,
                        MutationKind::InsertNode(create_element(kind)),
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::TrackInsert {
                    anchor,
                    kind,
                    author,
                    timestamp,
                } => {
                    self.route_simple(
                        anchor,
                        MutationKind::InsertNode(create_track_insert_element(
                            kind, author, timestamp,
                        )),
                        parts,
                        ir_index.as_ref(),
                        &mut ctx,
                    );
                }
                PatchOp::TrackDelete {
                    elem,
                    author,
                    timestamp,
                } => {
                    self.route_simple(
                        elem,
                        MutationKind::WrapDelete {
                            author: author.clone(),
                            timestamp: timestamp.clone(),
                        },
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
                    // G5 (D3): table targets route to `<w:tblStyle>` (the
                    // python-docx `table.style=` wire form); paragraphs/runs
                    // keep the SetStyleAttr path.
                    self.route_assign_style(elem, style_id, parts, ir_index.as_ref(), &mut ctx);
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
                // B5 (workplan 2026-12-30): table-level props.
                | PatchOp::DocxSetTableProps { .. }
                // B6 (workplan 2026-12-30): nested-table insert.
                | PatchOp::DocxAddNestedTable { .. }
                // C4 (audit C7/C12): section append + style delete —
                // document.xml / styles.xml DOM surgery (apply_direct_op).
                | PatchOp::DocxAddSection { .. }
                | PatchOp::DocxDeleteStyle { .. }
                // C2 (audit V14/C14): core-props merge edit — package-level
                // docProps/core.xml DOM surgery (apply_direct_op).
                | PatchOp::SetCoreProps { .. } => {
                    ctx.direct_ops.push(op.clone());
                }
                PatchOp::SetCellValue { .. } => {
                    ctx.warn("OOX-W-023", "SetCellValue not applicable to docx");
                }
                PatchOp::SetCellRich { .. }
                | PatchOp::SetShapeProps { .. }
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
                    // Spreadsheet/presentation ops — not applicable to docx.
                }
                PatchOp::XmlPatch { .. } => {
                    // W8 escape hatch — already applied by the executor's
                    // package pre-pass before the writer runs; the writer
                    // must never re-apply it.
                }
            }
        }

        Ok(ctx)
    }

    // -------------------------------------------------------------------
    // Structural (direct DOM) DOCX ops
    // -------------------------------------------------------------------

    fn apply_direct_op(
        &self,
        op: &PatchOp,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
    ) -> Result<(), Diagnostic> {
        let needs_ir = element_id_of(op).is_some_and(|s| s.starts_with("id-"));
        let ir = if needs_ir {
            IrIndex::from_package(self.package)
        } else {
            None
        };
        let doc_uri = parts
            .keys()
            .find(|k| k.ends_with("document.xml"))
            .cloned()
            .unwrap_or_else(|| "word/document.xml".to_string());

        match op {
            PatchOp::DocxAddParagraph {
                anchor,
                content,
                style,
                runs,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), anchor, "para")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let idx = find_target_index(body, "p", anchor, text.as_deref(), occ).ok_or_else(
                    || {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("anchor paragraph {} not found", anchor.as_str()),
                        )
                    },
                )?;
                body.insert(
                    idx + 1,
                    build_paragraph(content, style.as_deref(), runs.as_deref()),
                );
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxAddTable {
                anchor,
                rows,
                cols,
                data,
                style,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), anchor, "para")?;
                // G5b: the table-style wire value resolves against
                // word/styles.xml BEFORE any mutation — the name form
                // ("Table Grid") writes the matching style's styleId; an
                // unknown style refuses OOX-E-103 and the op applies nothing
                // (all-or-nothing discipline).
                let style_id = style
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| resolve_table_style(parts, "docx_add_table", s))
                    .transpose()?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let idx = find_target_index(body, "p", anchor, text.as_deref(), occ).ok_or_else(
                    || {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("anchor paragraph {} not found", anchor.as_str()),
                        )
                    },
                )?;
                let mut tbl = build_table(*rows, *cols, data.as_deref());
                // G5/D3: optional table style → `<w:tblStyle>` first in tblPr
                // (schema-ordered; the python-docx `table.style=` wire form) —
                // G5b resolved it to a real styleId (or the op refused above).
                if let Some(style_id) = style_id.as_deref() {
                    tblpr_set_style(&mut tbl, style_id);
                }
                body.insert(idx + 1, tbl);
                doc.mark_dirty();
                Ok(())
            }
            // B6 (workplan 2026-12-30): nested tables — the python-docx
            // `_Cell.add_table` surface.  The whole-tree addressing resolves
            // the TARGET table at any depth; the depth check refuses a
            // nested-in-nested insert honestly (OOX-E-106) instead of
            // betting the outer grid on it.  An out-of-range cell refuses
            // OOX-E-002 (the set_table_cell sibling wording).
            PatchOp::DocxAddNestedTable {
                table,
                row,
                col,
                rows,
                cols,
                data,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let (tbl, depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| element_not_found_diag(table))?;
                if depth > 0 {
                    return Err(Diagnostic::new(
                        "OOX-E-106",
                        Severity::Error,
                        format!(
                            "docx_add_nested_table: target table '{}' is itself nested (depth {depth}) — the op supports one nesting level (a top-level table's cell), so a nested-in-nested insert refuses rather than risk the outer grid; address a top-level table",
                            table.as_str()
                        ),
                    ));
                }
                let tc = table_cell_mut(tbl, *row, *col).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("table cell {row},{col} not found"),
                    )
                })?;
                if let XmlNode::Element { children, .. } = tc {
                    // python-docx `_Cell.add_table` (verified live): append
                    // the table after the cell's existing paragraphs, then a
                    // trailing EMPTY paragraph — `</w:tbl><w:p/></w:tc>` (a
                    // cell must not end on a table).  The outer grid
                    // (tblGrid/gridSpan/vMerge) is untouched: children are
                    // only appended inside this one tc.
                    children.push(build_table(*rows, *cols, data.as_deref()));
                    // The bare `<w:p/>` (no run) — python-docx's
                    // `add_paragraph()` serialization, byte-identical.
                    children.push(mk("w:p", &[], vec![]));
                }
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetTableCell {
                table,
                row,
                col,
                content,
                runs,
            } => {
                // G5/D4: an EMPTY `runs` list is a payload error (a rich set
                // with zero runs is indistinguishable from a mistake) — refuse
                // honestly instead of silently falling back to `content`.
                if let Some(rs) = runs.as_deref() {
                    if rs.is_empty() {
                        return Err(Diagnostic::new(
                            "OOX-E-101",
                            Severity::Error,
                            "docx_set_table_cell: 'runs' must not be empty — pass `content` for a plain-text set or a non-empty `runs` list",
                        ));
                    }
                }
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                let tc = table_cell_mut(tbl, *row, *col).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("table cell {row},{col} not found"),
                    )
                })?;
                // G5/D4: a non-empty `runs` payload REPLACES `content` — the
                // cell keeps its `w:tcPr` and the paragraph is rebuilt with
                // the rich runs (same shape as `docx_add_paragraph{runs}`).
                set_cell_text_rich(tc, content, runs.as_deref());
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxMergeCells {
                table,
                row,
                col_start,
                col_end,
                row_end,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                merge_cells(tbl, *row, *row_end, *col_start, *col_end)?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSplitCell { table, row, col } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                split_cell(tbl, *row, *col)?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxAddRow {
                table,
                data,
                position,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                add_table_row(tbl, data.as_deref(), *position)?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxAddCol {
                table,
                width_pt,
                position,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                add_table_column(tbl, *width_pt, *position)?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetSectionProps {
                section_index,
                orientation,
                page_width_pt,
                page_height_pt,
                margin_top_pt,
                margin_bottom_pt,
                margin_left_pt,
                margin_right_pt,
                columns,
            } => {
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                set_section_props(
                    doc,
                    *section_index,
                    orientation.as_deref(),
                    *page_width_pt,
                    *page_height_pt,
                    *margin_top_pt,
                    *margin_bottom_pt,
                    *margin_left_pt,
                    *margin_right_pt,
                    *columns,
                )?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxInsertBreak { anchor, break_type } => {
                let (text, occ) = resolve_target(ir.as_ref(), anchor, "para")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let idx = find_target_index(body, "p", anchor, text.as_deref(), occ).ok_or_else(
                    || {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("anchor paragraph {} not found", anchor.as_str()),
                        )
                    },
                )?;
                body.insert(idx + 1, build_break_paragraph(break_type));
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetHeaderFooter {
                kind,
                variant,
                content,
                remove,
            } => self.apply_header_footer(parts, ctx, kind, variant, content, *remove),
            PatchOp::DocxAddNote {
                note_type,
                anchor,
                content,
            } => self.apply_add_note(parts, ctx, note_type, anchor, content, ir.as_ref()),
            PatchOp::DocxReplyComment {
                comment,
                content,
                author,
            } => self.apply_reply_comment(parts, ctx, comment, content, author.as_deref()),
            PatchOp::DocxResolveComment { comment, resolved } => {
                self.apply_resolve_comment(parts, ctx, comment, *resolved)
            }
            PatchOp::DocxAddComment {
                anchor,
                text,
                author,
                initials,
                date,
                runs,
            } => self.apply_add_comment(
                parts,
                ctx,
                anchor,
                text,
                author.as_deref(),
                initials.as_deref(),
                date.as_deref(),
                runs.as_deref(),
                ir.as_ref(),
            ),
            PatchOp::DocxSetListProps {
                elem,
                level,
                list_type,
                num_id,
                restart,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), elem, "para")?;
                ensure_numbering_part(self.package, parts, ctx);
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let idx =
                    find_target_index(body, "p", elem, text.as_deref(), occ).ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("paragraph {} not found", elem.as_str()),
                        )
                    })?;
                let p = &mut body[idx];
                let nid = num_id.unwrap_or_else(|| match list_type.as_deref() {
                    Some("bullet") => 1,
                    _ => 2,
                });
                set_list_props(p, level.unwrap_or(0), nid, *restart);
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetStyleExt {
                style_id,
                name,
                style_type,
                based_on,
                bold,
                italic,
                font_name,
                font_size_pt,
                color,
                underline,
                alignment,
                spacing_before_pt,
                spacing_after_pt,
                line_spacing,
                border_color,
                numbering_id,
            } => {
                ensure_styles_part(parts, ctx);
                let styles_uri = "word/styles.xml".to_string();
                let doc = parts.get_mut(&styles_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "styles.xml missing")
                })?;
                set_style_ext(
                    doc,
                    style_id,
                    name.as_deref(),
                    style_type.as_deref(),
                    based_on.as_deref(),
                    *bold,
                    *italic,
                    font_name.as_deref(),
                    *font_size_pt,
                    color.as_deref(),
                    *underline,
                    alignment.as_deref(),
                    *spacing_before_pt,
                    *spacing_after_pt,
                    *line_spacing,
                    border_color.as_deref(),
                    *numbering_id,
                )?;
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetCellProps {
                table,
                row,
                col,
                shading,
                valign,
                margin_top_pt,
                margin_bottom_pt,
                margin_left_pt,
                margin_right_pt,
                width_pt,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                // B6 addressing: whole-tree document-order search — nested
                // tables resolve too (see find_table_target_mut).
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                let tc = table_cell_mut(tbl, *row, *col).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("table cell {row},{col} not found"),
                    )
                })?;
                set_cell_props(
                    tc,
                    shading.as_deref(),
                    valign.as_deref(),
                    *margin_top_pt,
                    *margin_bottom_pt,
                    *margin_left_pt,
                    *margin_right_pt,
                    *width_pt,
                );
                doc.mark_dirty();
                Ok(())
            }
            // B5 (workplan 2026-12-30): table-level props — the python-docx
            // Table.alignment/autofit/table_direction surface.  Validation
            // precedes mutation (OOX-E-089 class); emitted children slot at
            // their ECMA-376 CT_TblPr positions via the shared tblpr_set_child
            // router.  B6 addressing: the whole-tree search resolves nested
            // tables too, so tblPr surgery works at any depth.
            PatchOp::DocxSetTableProps {
                table,
                alignment,
                autofit,
                table_direction,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let (tbl, _depth) = find_table_target_mut(body, table, text.as_deref(), occ)
                    .ok_or_else(|| element_not_found_diag(table))?;
                set_table_props(
                    tbl,
                    alignment.as_deref(),
                    *autofit,
                    table_direction.as_deref(),
                )?;
                doc.mark_dirty();
                Ok(())
            }
            // Wave C1 (audit C10/finding 5): paragraph-level direct
            // formatting — the w:pPr surgery python-docx's ParagraphFormat
            // covers.  Target resolution mirrors the W3 docx ops; an
            // unmatched paragraph refuses with OOX-E-081 (element_not_found_diag)
            // and invalid operands with OOX-E-089 — never a silent no-op.
            PatchOp::DocxSetParaProps {
                elem,
                alignment,
                indent_left_pt,
                indent_right_pt,
                first_line_pt,
                hanging_pt,
                spacing_before_pt,
                spacing_after_pt,
                line_spacing,
                line_rule,
                keep_next,
                keep_lines,
                page_break_before,
                shading,
                shading_pattern,
                shading_color,
                tab_stops,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), elem, "para")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let idx = find_target_index(body, "p", elem, text.as_deref(), occ)
                    .ok_or_else(|| element_not_found_diag(elem))?;
                set_para_props(
                    &mut body[idx],
                    alignment.as_deref(),
                    *indent_left_pt,
                    *indent_right_pt,
                    *first_line_pt,
                    *hanging_pt,
                    *spacing_before_pt,
                    *spacing_after_pt,
                    *line_spacing,
                    line_rule.as_deref(),
                    *keep_next,
                    *keep_lines,
                    *page_break_before,
                    shading.as_deref(),
                    shading_pattern.as_deref(),
                    shading_color.as_deref(),
                    tab_stops.as_slice(),
                )?;
                doc.mark_dirty();
                Ok(())
            }
            // Wave C4 (audit C7/P19): section append — the python-docx
            // `Document.add_section(start_type)` counterpart.  The sentinel
            // sectPr becomes the new last section; a clone lands in a fresh
            // paragraph's pPr terminating the outgoing section.  An invalid
            // start_type or a missing sentinel refuses OOX-E-092 — never a
            // silent no-op.
            PatchOp::DocxAddSection { start_type } => {
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                add_section(doc, start_type.as_deref())?;
                doc.mark_dirty();
                Ok(())
            }
            // Wave C4 (audit C12): style delete — removes the w:style
            // element from word/styles.xml (python-docx `style.delete()`);
            // references are NOT rewritten (the library doesn't).  An unknown
            // styleId or a missing styles part refuses OOX-E-093.
            PatchOp::DocxDeleteStyle { style_id } => {
                delete_style(parts, style_id)?;
                Ok(())
            }
            // Wave C2 (audit V14/C14): core document properties — merge edit
            // of docProps/core.xml (the part must already exist; a missing/
            // unparseable part refuses OOX-E-090 — this route never
            // fabricates one, the W8 XmlPatch doctrine).  The part lands in
            // `parts` like any parsed part, so step 4 of write() emits it as
            // a Replace carrying the ORIGINAL content type; batch ops on the
            // same part merge into the evolving DOM.
            PatchOp::SetCoreProps { .. } => {
                let patch = super::core_props::CorePropsPatch::from_op(op)?;
                if !parts.contains_key(super::core_props::CORE_PART) {
                    let doc = super::core_props::load_core_doc(self.package)?;
                    parts.insert(super::core_props::CORE_PART.to_string(), doc);
                }
                let doc = parts
                    .get_mut(super::core_props::CORE_PART)
                    .expect("core part inserted above");
                super::core_props::apply_to_dom(doc, &patch)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Load an existing package part into the working DOM map if not already parsed.
    fn ensure_package_part(&self, parts: &mut BTreeMap<String, XmlDocument>, uri: &str) {
        if parts.contains_key(uri) {
            return;
        }
        if let Ok(part) = find_part(self.package, uri) {
            if let Ok(doc) = parse_xml(&part.data) {
                parts.insert(uri.to_string(), doc);
            }
        }
    }

    fn apply_header_footer(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
        kind: &str,
        variant: &str,
        content: &str,
        remove: bool,
    ) -> Result<(), Diagnostic> {
        let (prefix, rel_type) = if kind == "footer" {
            (
                "footer",
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer",
            )
        } else {
            (
                "header",
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header",
            )
        };
        let doc_uri = parts
            .keys()
            .find(|k| k.ends_with("document.xml"))
            .cloned()
            .unwrap_or_else(|| "word/document.xml".to_string());
        let ref_local = if kind == "footer" {
            "footerReference"
        } else {
            "headerReference"
        };
        let sect_idx = {
            let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
            })?;
            let body = document_body_mut(doc)
                .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
            let idx = body
                .iter()
                .rposition(|n| node_local(n) == Some("sectPr"))
                .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:sectPr missing"))?;
            if let XmlNode::Element { children, .. } = &mut body[idx] {
                children.retain(|n| {
                    !(node_local(n) == Some(ref_local) && node_attr(n, "w:type") == Some(variant))
                });
            }
            doc.mark_dirty();
            idx
        };
        if remove {
            return Ok(());
        }

        let part_name = format!("{prefix}1.xml");
        let part_uri = format!("word/{part_name}");
        let rid = next_rid(self.package, ctx, &doc_uri);
        let root_local = if kind == "footer" { "ftr" } else { "hdr" };
        let para = build_paragraph(content, None, None);
        let xml = format!(
            r#"{XML_PROLOG}<w:{root_local} xmlns:w="{W_NS_URI}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">{}</w:{root_local}>"#,
            String::from_utf8_lossy(&para.to_bytes())
        );
        let new_doc = parse_xml(xml.as_bytes()).map_err(|e| {
            Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!(
                    "failed to build {kind}: {}",
                    e.first().map(|d| d.message.as_str()).unwrap_or("")
                ),
            )
        })?;
        parts.insert(part_uri.clone(), new_doc);
        ctx.rels.push(RelsAddition {
            source_uri: doc_uri.clone(),
            id: rid.clone(),
            rel_type: rel_type.to_string(),
            target: part_name,
            target_mode: None,
        });
        ctx.ct
            .overrides
            .push((format!("/{part_uri}"), new_part_content_type(&part_uri)));
        ctx.track_changed(&part_uri);

        let doc = parts
            .get_mut(&doc_uri)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing"))?;
        let body = document_body_mut(doc)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
        if let XmlNode::Element { children, .. } = &mut body[sect_idx] {
            children.push(mk(
                &format!("w:{ref_local}"),
                &[("w:type", variant.to_string()), ("r:id", rid)],
                vec![],
            ));
            if variant == "first" && !children.iter().any(|n| node_local(n) == Some("titlePg")) {
                children.push(empty_el("w:titlePg"));
            }
        }
        doc.mark_dirty();
        Ok(())
    }

    fn apply_add_note(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
        note_type: &str,
        anchor: &ElementId,
        content: &str,
        ir: Option<&IrIndex>,
    ) -> Result<(), Diagnostic> {
        let (text, occ) = resolve_target(ir, anchor, "para")?;
        let doc_uri = parts
            .keys()
            .find(|k| k.ends_with("document.xml"))
            .cloned()
            .unwrap_or_else(|| "word/document.xml".to_string());
        let idx = {
            let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
            })?;
            let body = document_body_mut(doc)
                .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
            find_target_index(body, "p", anchor, text.as_deref(), occ).ok_or_else(|| {
                Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("anchor paragraph {} not found", anchor.as_str()),
                )
            })?
        };

        let (part_name, root_local, ref_local, rel_type) = if note_type == "endnote" {
            (
                "endnotes.xml",
                "endnotes",
                "endnoteReference",
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes",
            )
        } else {
            (
                "footnotes.xml",
                "footnotes",
                "footnoteReference",
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes",
            )
        };
        let part_uri = format!("word/{part_name}");
        self.ensure_package_part(parts, &part_uri);
        let note_id = ensure_note_part(parts, &part_uri, root_local);
        let note_doc = parts.get_mut(&part_uri).ok_or_else(|| {
            Diagnostic::new("OOX-E-002", Severity::Error, format!("{part_uri} missing"))
        })?;
        append_note(note_doc, note_id, content);
        note_doc.mark_dirty();

        let rid = next_rid(self.package, ctx, &doc_uri);
        if !ctx
            .rels
            .iter()
            .any(|r| r.source_uri == doc_uri && r.rel_type == rel_type)
        {
            ctx.rels.push(RelsAddition {
                source_uri: doc_uri.clone(),
                id: rid.clone(),
                rel_type: rel_type.to_string(),
                target: part_name.to_string(),
                target_mode: None,
            });
            ctx.ct
                .overrides
                .push((format!("/{part_uri}"), new_part_content_type(&part_uri)));
        }
        let doc = parts
            .get_mut(&doc_uri)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing"))?;
        let body = document_body_mut(doc)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
        if let XmlNode::Element { children, .. } = &mut body[idx] {
            children.push(build_note_ref(ref_local, note_id));
        }
        doc.mark_dirty();
        Ok(())
    }

    fn apply_reply_comment(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
        comment: &ElementId,
        content: &str,
        author: Option<&str>,
    ) -> Result<(), Diagnostic> {
        let part_uri = "word/comments.xml".to_string();
        // Load an existing comments part (no-op when the package has none).
        self.ensure_package_part(parts, &part_uri);
        // A1 (INV-2): a reply to a comment that does not exist would
        // fabricate reply structure — refuse instead of claiming success.
        let parent_id = comment_id_from(comment);
        let parent_exists = parts
            .get(&part_uri)
            .is_some_and(|doc| comment_exists(doc, parent_id));
        if !parent_exists {
            return Err(Diagnostic::new(
                "OOX-E-081",
                Severity::Error,
                format!(
                    "Element '{}' not found in the target part — refusing a silent no-op (reply target comment {} is absent from word/comments.xml)",
                    comment.as_str(),
                    parent_id
                ),
            ));
        }
        self.ensure_package_part(parts, "word/commentsExtended.xml");
        ensure_comments_part(parts, ctx, &part_uri);
        let doc = parts
            .get_mut(&part_uri)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "comments.xml missing"))?;
        let new_id = append_comment(doc, parent_id, content, author.unwrap_or("stichos"));
        doc.mark_dirty();
        // Mark the parent as resolved in commentsExtended so readers can link replies.
        ensure_comments_extended(parts, ctx, parent_id, new_id)?;
        Ok(())
    }

    /// Wave A4 (audit V3): the comment-ADD route — the primary comment-write
    /// journey that was dead on both shipped surfaces.  Appends a fresh
    /// `<w:comment>` to `word/comments.xml` (creating the part, its document
    /// relationship and the content-type override when missing — the
    /// `ensure_comments_part` machinery shared with the reply route) and
    /// anchors it in the body with `commentRangeStart`/`commentRangeEnd` +
    /// `commentReference` inside the target paragraph (the Word range-markup
    /// pattern).  An unresolvable anchor is an honest OOX-E-081 refusal,
    /// never a silent no-op.
    fn apply_add_comment(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
        anchor: &ElementId,
        text: &str,
        author: Option<&str>,
        initials: Option<&str>,
        date: Option<&str>,
        runs: Option<&[gp_core::patch::RichRun]>,
        ir: Option<&IrIndex>,
    ) -> Result<(), Diagnostic> {
        // B8 (workplan 2026-12-30): an EMPTY `runs` list is a payload error
        // (the G5/D4 `docx_set_table_cell` rule, same OOX-E-101 class) — a
        // rich set with zero runs is indistinguishable from a mistake; refuse
        // honestly instead of silently falling back to `text`.
        if let Some(rs) = runs {
            if rs.is_empty() {
                return Err(Diagnostic::new(
                    "OOX-E-101",
                    Severity::Error,
                    "docx_add_comment: 'runs' must not be empty — pass `text` for a plain comment or a non-empty `runs` list",
                ));
            }
        }
        // B4 (workplan 2026-12-30): the optional `date` field is validated
        // BEFORE any mutation (INV-2) — `w:date` is ST_DateTime, so anything
        // that is not an ISO-8601 datetime refuses honestly (the OOX-E-089
        // invalid-value class, the B1 OOX-E-102 reuse precedent) instead of
        // coercing into schema-invalid markup.  Omitted keeps the
        // deterministic documented default (append_plain_comment).
        if let Some(d) = date {
            if !super::core_props::is_valid_w3cdtf(d) {
                return Err(Diagnostic::new(
                    "OOX-E-089",
                    Severity::Error,
                    format!(
                        "docx_add_comment: invalid value '{d}' for 'date' — refusing instead of silently coercing (valid: ISO-8601 ST_DateTime datetime, e.g. 2026-01-01T00:00:00Z)"
                    ),
                ));
            }
        }
        let part_uri = "word/comments.xml".to_string();
        // Load an existing comments part first (no-op when the package has
        // none) — then ensure_comments_part creates part + rel + CT override
        // only when the package genuinely lacks one.
        self.ensure_package_part(parts, &part_uri);
        ensure_comments_part(parts, ctx, &part_uri);

        // Resolve the anchor paragraph BEFORE any mutation (same resolution
        // order as the other W3 docx ops: IR id-index for `id-…` ids, then
        // `para:N` sugar) — an unresolvable anchor refuses with OOX-E-081
        // and the comments part is left untouched.
        let (target_text, occ) = resolve_target(ir, anchor, "para")?;
        let doc_uri = parts
            .keys()
            .find(|k| k.ends_with("document.xml"))
            .cloned()
            .unwrap_or_else(|| "word/document.xml".to_string());
        let idx = {
            let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
            })?;
            let body = document_body_mut(doc)
                .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
            find_target_index(body, "p", anchor, target_text.as_deref(), occ)
        };
        let idx = idx.ok_or_else(|| element_not_found_diag(anchor))?;

        // Append the comment to the comments part (numeric id = max + 1).
        let new_id = {
            let comments = parts.get_mut(&part_uri).ok_or_else(|| {
                Diagnostic::new("OOX-E-002", Severity::Error, "comments.xml missing")
            })?;
            let new_id = append_plain_comment(comments, text, author, initials, date, runs);
            comments.mark_dirty();
            new_id
        };
        ctx.track_changed(&part_uri);

        // Anchor markup inside the target paragraph: commentRangeStart goes
        // after a leading w:pPr (schema: pPr precedes the content model),
        // commentRangeEnd + the commentReference run close the paragraph.
        {
            let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
            })?;
            let body = document_body_mut(doc)
                .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
            if let XmlNode::Element { children, .. } = &mut body[idx] {
                let start_pos = if children
                    .first()
                    .map(|c| node_local(c) == Some("pPr"))
                    .unwrap_or(false)
                {
                    1
                } else {
                    0
                };
                children.insert(
                    start_pos,
                    mk(
                        "w:commentRangeStart",
                        &[("w:id", new_id.to_string())],
                        vec![],
                    ),
                );
                children.push(mk(
                    "w:commentRangeEnd",
                    &[("w:id", new_id.to_string())],
                    vec![],
                ));
                children.push(mk(
                    "w:r",
                    &[],
                    vec![mk(
                        "w:commentReference",
                        &[("w:id", new_id.to_string())],
                        vec![],
                    )],
                ));
            }
            doc.mark_dirty();
        }
        ctx.track_changed(&doc_uri);
        Ok(())
    }

    fn apply_resolve_comment(
        &self,
        parts: &mut BTreeMap<String, XmlDocument>,
        ctx: &mut RouteCtx,
        comment: &ElementId,
        resolved: bool,
    ) -> Result<(), Diagnostic> {
        let id = comment_id_from(comment);
        self.ensure_package_part(parts, "word/commentsExtended.xml");
        ensure_comments_extended(parts, ctx, id, id)?;
        let doc = parts.get_mut("word/commentsExtended.xml").ok_or_else(|| {
            Diagnostic::new("OOX-E-002", Severity::Error, "commentsExtended.xml missing")
        })?;
        set_comment_done(doc, id, resolved);
        doc.mark_dirty();
        Ok(())
    }

    // -------------------------------------------------------------------
    // Op routing
    // -------------------------------------------------------------------

    /// Route a ReplaceText op.
    ///
    /// G5 (D4 — report 04 §4.4): `old` validation.  A non-empty `old` must
    /// EQUAL the resolved target's current text — the reader-computed DOM
    /// text (`para_dom_text`/`run_dom_text` for `w:p`/`w:r`, the `w:t`/text
    /// concatenation for any other element); a mismatch refuses `GP-E-013`
    /// (naming the element id, the expected and the actual text) instead of
    /// blindly overwriting the element's text — the pre-G5 route ignored
    /// `old` entirely, so a typo'd `old` silently destroyed the text.  An
    /// empty `old` is the documented unconditional-set form (validation
    /// skipped — the revision writer's diff-to-ops and the corpus sweeps
    /// rely on it).
    fn route_replace_text(
        &self,
        elem: &ElementId,
        old: &str,
        new: &str,
        parts: &BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        if let Some(loc) = self.locate(elem, parts, ir) {
            // Resolve the located span back to its node so `old` can be
            // validated against the current text (every locate stage hands
            // out the node's OWN span, so the exact-span lookup always hits).
            let node = match parts
                .get(&loc.part_uri)
                .and_then(|doc| find_node_at_span(doc, &loc.span).ok())
            {
                Some(node) => node,
                None => {
                    ctx.warnings.push(element_not_found_diag(elem));
                    return;
                }
            };
            let current = dom_current_text(node);
            if !old.is_empty() && current != old {
                ctx.warnings
                    .push(gp_core::patch::replace_text_old_mismatch_diag(
                        elem.as_str(),
                        old,
                        &current,
                    ));
                return;
            }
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
                        let current = element_text(cell_node);
                        if !old.is_empty() && current != old {
                            ctx.warnings
                                .push(gp_core::patch::replace_text_old_mismatch_diag(
                                    elem.as_str(),
                                    old,
                                    &current,
                                ));
                            return;
                        }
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
        // A1 (INV-2): unmatched element — honest refusal (Error severity),
        // never a silent no-op.
        ctx.warnings.push(element_not_found_diag(elem));
    }

    /// Route an AssignStyle op (G5/D3 — report 04 §4.3).
    ///
    /// A TABLE target (`table:<n>` positional or a reader-minted `id-…` table
    /// id) routes to `<w:tblStyle w:val="…"/>` inside the table's `w:tblPr`
    /// (schema-ordered upsert — the CT_TblPr child order puts `w:tblStyle`
    /// first), the python-docx `table.style=` wire form.  G5b (2026-12-30):
    /// the wire value resolves against `word/styles.xml` (`resolve_table_style`)
    /// — the name form writes the matching style's styleId; an unknown style
    /// refuses OOX-E-103 (Error severity → the batch is refused) instead of
    /// writing a dangling reference.  Everything else (paragraphs/runs — and
    /// any id that does not resolve as a table) keeps the pre-G5
    /// `SetStyleAttr` span path, including its honest OOX-E-081 refusal for
    /// unresolvable ids (the paragraph-style policy is unchanged).
    fn route_assign_style(
        &self,
        elem: &ElementId,
        style_id: &str,
        parts: &mut BTreeMap<String, XmlDocument>,
        ir: Option<&IrIndex>,
        ctx: &mut RouteCtx,
    ) {
        if let Ok((text, occ)) = resolve_target(ir, elem, "table") {
            // G5b: resolve BEFORE the mutable borrow (all-or-nothing) — the
            // refusal fires only when the table target actually resolved, so
            // an unresolvable id keeps its OOX-E-081 fall-through.
            let resolved = parts
                .keys()
                .find(|k| k.ends_with("document.xml"))
                .and_then(|uri| parts.get(uri))
                .and_then(document_body)
                .and_then(|body| find_target_index(body, "tbl", elem, text.as_deref(), occ))
                .map(|_| resolve_table_style(parts, "assign_style (table target)", style_id));
            match resolved {
                Some(Ok(resolved_id)) => {
                    if let Some(doc_uri) =
                        parts.keys().find(|k| k.ends_with("document.xml")).cloned()
                    {
                        if let Some(doc) = parts.get_mut(&doc_uri) {
                            if let Some(body) = document_body_mut(doc) {
                                if let Some(t_idx) =
                                    find_target_index(body, "tbl", elem, text.as_deref(), occ)
                                {
                                    tblpr_set_style(&mut body[t_idx], &resolved_id);
                                    doc.mark_dirty();
                                    return;
                                }
                            }
                        }
                    }
                }
                Some(Err(diag)) => {
                    ctx.warnings.push(diag);
                    return;
                }
                // Not a table target (or the table did not resolve) — the
                // paragraph/run SetStyleAttr path, unchanged.
                None => {}
            }
        }
        self.route_simple(
            elem,
            MutationKind::SetStyleAttr(style_id.to_string()),
            parts,
            ir,
            ctx,
        );
    }

    fn route_simple(
        &self,
        elem: &ElementId,
        kind: MutationKind,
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
            // A1 (INV-2): unmatched element — honest refusal (Error severity),
            // never a silent no-op.
            None => ctx.warnings.push(element_not_found_diag(elem)),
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
        // G6 (D4): validate the G6 value fields pre-mutation — an unknown
        // highlight/vertAlign refuses OOX-E-102 (Error severity → the batch
        // is refused, no output written) instead of writing a schema-invalid
        // `w:val` or silently dropping the field (INV-2 honesty).
        let diags = gp_core::patch::validate_run_props(props);
        if !diags.is_empty() {
            ctx.warnings.extend(diags);
            return;
        }
        self.route_simple(
            elem,
            MutationKind::SetRunProps(props.clone()),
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
            // A1 (INV-2): unmatched element — honest refusal (Error severity),
            // never a silent no-op.
            None => {
                ctx.warnings.push(element_not_found_diag(elem));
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
        // G8 (OD7): positional table ids ("table:N") — the same whole-tree
        // document-order counting the para:/run: positional ids above use.
        // (The W3 direct-op path resolves tables top-level-only via
        // find_element_index; this is the span-mutation route's own scheme.)
        if let Some(rest) = id.strip_prefix("table:") {
            if let Ok(idx) = rest.trim().parse::<usize>() {
                if let Some(loc) = locate_by_index(parts, "table", idx) {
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
    if uri.ends_with("word/comments.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"
            .to_string();
    }
    if uri.ends_with("word/commentsExtended.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.commentsExtended+xml"
            .to_string();
    }
    if uri.ends_with("word/footnotes.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"
            .to_string();
    }
    if uri.ends_with("word/endnotes.xml") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.endnotes+xml"
            .to_string();
    }
    if uri.contains("word/header") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"
            .to_string();
    }
    if uri.contains("word/footer") {
        return "application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"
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
        PatchOp::DocxAddParagraph { anchor, .. }
        | PatchOp::DocxAddTable { anchor, .. }
        | PatchOp::DocxInsertBreak { anchor, .. }
        | PatchOp::DocxAddNote { anchor, .. } => Some(anchor.as_str()),
        PatchOp::DocxSetTableCell { table, .. }
        | PatchOp::DocxMergeCells { table, .. }
        | PatchOp::DocxSplitCell { table, .. }
        | PatchOp::DocxAddRow { table, .. }
        | PatchOp::DocxAddCol { table, .. }
        | PatchOp::DocxSetCellProps { table, .. }
        | PatchOp::DocxSetTableProps { table, .. }
        | PatchOp::DocxAddNestedTable { table, .. } => Some(table.as_str()),
        PatchOp::DocxSetListProps { elem, .. } | PatchOp::DocxSetParaProps { elem, .. } => {
            Some(elem.as_str())
        }
        PatchOp::DocxReplyComment { comment, .. }
        | PatchOp::DocxResolveComment { comment, .. }
        | PatchOp::DocxAddComment {
            anchor: comment, ..
        } => Some(comment.as_str()),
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
                // G8 (OD7): positional table ids ("table:N") on the delete route.
                "table" => name.local_name == "tbl",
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
        // G8 (OD7): the reader mints content-anchored ids for every w:tbl
        // (docx.rs parse_table), and the IR index carries them with kind
        // "table" + the concatenated cell text — resolve them by the same
        // text+occurrence recipe as para/run.  The stamp path
        // (`stamp_target_in_node`) already matches w:tbl with `element_text`;
        // this keeps the two recipes identical.
        let is_table = name.local_name == "tbl";
        if (kind == "para" && is_para) || (kind == "run" && is_run) || (kind == "table" && is_table)
        {
            let node_text = if is_run {
                run_dom_text(node)
            } else if is_table {
                element_text(node)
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
    // G6 follow-up (the C1 defect class): the pre-fix `set_style` route
    // appended the style's rPr children in WRITE order (b, i, rFonts, sz) —
    // schema-invalid, ECMA CT_RPr requires rFonts < b < i < sz.  (The newer
    // `set_style_ext` route got the same fix in C1 via `rpr_set_child`; this
    // is the legacy op.)  Same properties/values — only the ORDER changes.
    rpr_children.sort_by_key(|n| node_local(n).map(rpr_rank).unwrap_or(usize::MAX));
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

/// Create a tracked insert element (w:ins) carrying the ECMA-376 revision
/// metadata: `w:id`, `w:author`, `w:date` (A9 / audit V10 — the pre-A9
/// element was bare, which Word rejects as invalid revision markup).
///
/// Attribute construction mirrors `revision_writer::RevisionWriter::
/// build_revision_attrs`: `w:`-prefixed `w:id` (a generated revision id,
/// `gen_revision_id` convention), `w:author` and `w:date` taken from the op's
/// fields. The op's `timestamp` is used verbatim; an empty timestamp falls
/// back to the current UTC ISO-8601 time (`...Z`), the same format the
/// executor's revision context emits.
fn create_track_insert_element(kind: &str, author: &str, timestamp: &str) -> XmlNode {
    let inner = create_element(kind);
    let mut attributes: BTreeMap<TagName, String> = BTreeMap::new();
    attributes.insert(wqname("id"), RevisionWriter::gen_revision_id());
    attributes.insert(wqname("author"), escape_xml_attr(author));
    let date = if timestamp.is_empty() {
        utc_now_iso()
    } else {
        timestamp.to_string()
    };
    attributes.insert(wqname("date"), escape_xml_attr(&date));
    XmlNode::Element {
        name: wqname("ins"),
        attributes,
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

// ===========================================================================
// Direct-op helpers
// ===========================================================================

fn node_local(node: &XmlNode) -> Option<&str> {
    match node {
        XmlNode::Element { name, .. } => Some(name.local_name.as_str()),
        _ => None,
    }
}

fn tag_qname(name: &TagName) -> String {
    match &name.prefix {
        Some(p) => format!("{p}:{}", name.local_name),
        None => name.local_name.clone(),
    }
}

fn node_attr<'a>(node: &'a XmlNode, qname: &str) -> Option<&'a str> {
    match node {
        XmlNode::Element { attributes, .. } => attributes
            .iter()
            .find(|(k, _)| tag_qname(k) == qname)
            .map(|(_, v)| v.as_str()),
        _ => None,
    }
}

fn node_attr_mut(node: &mut XmlNode, qname: &str, value: String) {
    if let XmlNode::Element { attributes, .. } = node {
        let (p, l) = split_qname(qname);
        attributes.insert(
            TagName {
                prefix: p,
                local_name: l,
                namespace_uri: None,
            },
            value,
        );
    }
}

fn element_text(node: &XmlNode) -> String {
    let mut out = String::new();
    fn walk(n: &XmlNode, out: &mut String) {
        match n {
            XmlNode::Element { name, children, .. } => {
                if name.local_name == "t" {
                    for c in children {
                        if let XmlNode::Text { text, .. } = c {
                            out.push_str(text);
                        }
                    }
                    return;
                }
                for c in children {
                    walk(c, out);
                }
            }
            XmlNode::Text { text, .. } => out.push_str(text),
            _ => {}
        }
    }
    walk(node, &mut out);
    out
}

/// The reader-computed current text of a located element — the validation
/// reference for `ReplaceText.old` (G5/D4).  `w:p`/`w:r` use the reader's own
/// text routines (`para_dom_text`/`run_dom_text`); any other element falls
/// back to the `w:t`/text concatenation.
fn dom_current_text(node: &XmlNode) -> String {
    match node_local(node) {
        Some("p") => para_dom_text(node),
        Some("r") => run_dom_text(node),
        _ => element_text(node),
    }
}

/// The `w:body` of a document part, read-only (the [`document_body_mut`]
/// mirror — G5b table-style resolution must check the target WITHOUT taking
/// a mutable borrow that would block the styles-part read).
fn document_body(doc: &XmlDocument) -> Option<&Vec<XmlNode>> {
    fn find<'a>(node: &'a XmlNode, local: &str) -> Option<&'a Vec<XmlNode>> {
        match node {
            XmlNode::Element { name, children, .. } => {
                if name.local_name == local {
                    return Some(children);
                }
                for child in children.iter() {
                    if let Some(found) = find(child, local) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }
    find(&doc.root, "body")
}

fn document_body_mut(doc: &mut XmlDocument) -> Option<&mut Vec<XmlNode>> {
    fn find<'a>(node: &'a mut XmlNode, local: &str) -> Option<&'a mut Vec<XmlNode>> {
        match node {
            XmlNode::Element { name, children, .. } => {
                if name.local_name == local {
                    return Some(children);
                }
                for child in children.iter_mut() {
                    if let Some(found) = find(child, local) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }
    find(&mut doc.root, "body")
}

/// Resolve an element by its stamped id, falling back to reader text + occurrence.
fn find_target_index(
    children: &[XmlNode],
    local: &str,
    elem: &ElementId,
    text: Option<&str>,
    occ: usize,
) -> Option<usize> {
    if let Some(idx) = children.iter().position(|n| {
        node_local(n) == Some(local) && node_attr(n, TARGET_ATTR) == Some(elem.as_str())
    }) {
        return Some(idx);
    }
    find_element_index(children, local, text, occ)
}

/// Remove the temporary target markers before serialization.
fn strip_target_markers(node: &mut XmlNode) -> bool {
    let mut stripped = false;
    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    {
        stripped = attributes.remove(&TagName::local(TARGET_ATTR)).is_some();
        for child in children.iter_mut() {
            stripped |= strip_target_markers(child);
        }
    }
    stripped
}

fn find_element_index(
    children: &[XmlNode],
    local: &str,
    text: Option<&str>,
    occ: usize,
) -> Option<usize> {
    let mut seen = 0usize;
    for (idx, child) in children.iter().enumerate() {
        if node_local(child) != Some(local) {
            continue;
        }
        if let Some(expected) = text {
            if element_text(child) != expected {
                continue;
            }
        }
        if seen == occ {
            return Some(idx);
        }
        seen += 1;
    }
    None
}

/// B6 (workplan 2026-12-30) — the W3 direct-op table addressing, aligned
/// with the G8 span-route scheme: a WHOLE-TREE document-order search for
/// `w:tbl` elements, so NESTED tables (tables inside a `w:tc`) resolve too.
///
/// Before B6 the direct-op path searched only the body's direct children
/// (`find_element_index`), so a nested table — which the reader DOES index
/// (`walk_ir_items` recurses into cell contents, and `parse_table` parses
/// `w:tbl` inside `w:tc`) — could be read but never addressed: `table:N`
/// sugar and reader ids both refused OOX-E-002.  The G8 span route
/// (`locate`) already counted whole-tree (`locate_by_index` "the same
/// whole-tree document-order counting" comment) and matched reader ids
/// recursively (`find_node_by_text`); this helper mirrors that discipline
/// for the direct-op path, so the two id schemes finally agree with each
/// other AND with the reader's enumeration.
///
/// Corruption-risk discipline (the reason this is a table-scoped helper and
/// not a generalised recursive `find_element_index`):
/// - PASS 1 (markers): a node stamped by `stamp_targets` for THIS id wins
///   wherever it sits — the stamp is the pre-computed (kind, text, occ)
///   match, so honouring it at depth is exactly the top-level behaviour
///   generalised, never a new guess.
/// - PASS 2 (text/occ): pre-order counting — a `w:tbl` is counted BEFORE
///   the tables nested inside it, the same order `walk_ir_items` and
///   `locate_by_index` enumerate.  With `text` = Some (reader ids) only
///   matching tables count, so a nested table whose text differs from its
///   parent's (the outer table's text embeds the nested one's) pairs
///   exactly with its reader entry; the degenerate equal-text case still
///   pairs correctly because the reader counts the outer table first too.
///   With `text` = None (`table:N` sugar) every table counts in document
///   order — for documents WITHOUT nested tables the enumeration is
///   identical to the old top-level count (no corpus fixture carries a
///   nested table, verified 2026-12-31), so pre-B6 addressing is unchanged.
/// - Returns the matched node AND its depth (0 = a direct body child, 1 =
///   one nesting level, …) so depth-scoped ops can refuse honestly
///   (`docx_add_nested_table` → OOX-E-106) instead of guessing.
fn find_table_target_mut<'a>(
    body: &'a mut [XmlNode],
    elem: &ElementId,
    text: Option<&str>,
    occ: usize,
) -> Option<(&'a mut XmlNode, usize)> {
    // The searches run on IMMUTABLE slices and return a child-index path; the
    // single mutable navigation happens once, afterwards (two live `&mut`
    // passes do not borrow-check — the path indirection is the clean shape).
    // PASS 1: the stamped marker wins, wherever it sits.
    let (path, depth) = marked_table_path(body, elem.as_str(), 0)
        // PASS 2: reader text + occurrence, pre-order.
        .or_else(|| table_text_path(body, text, occ, &mut 0, 0))?;
    let node = navigate_table_path_mut(body, &path);
    Some((node, depth))
}

fn marked_table_path(
    children: &[XmlNode],
    marker: &str,
    depth: usize,
) -> Option<(Vec<usize>, usize)> {
    for (i, child) in children.iter().enumerate() {
        if node_local(child) == Some("tbl") && node_attr(child, TARGET_ATTR) == Some(marker) {
            return Some((vec![i], depth));
        }
        if let XmlNode::Element {
            children: inner, ..
        } = child
        {
            if let Some((mut path, d)) = marked_table_path(inner, marker, depth + 1) {
                path.insert(0, i);
                return Some((path, d));
            }
        }
    }
    None
}

fn table_text_path(
    children: &[XmlNode],
    text: Option<&str>,
    occ: usize,
    seen: &mut usize,
    depth: usize,
) -> Option<(Vec<usize>, usize)> {
    for (i, child) in children.iter().enumerate() {
        if node_local(child) == Some("tbl") {
            let matched = match text {
                Some(expected) => element_text(child) == expected,
                None => true,
            };
            if matched {
                if *seen == occ {
                    return Some((vec![i], depth));
                }
                *seen += 1;
            }
        }
        if let XmlNode::Element {
            children: inner, ..
        } = child
        {
            if let Some((mut path, d)) = table_text_path(inner, text, occ, seen, depth + 1) {
                path.insert(0, i);
                return Some((path, d));
            }
        }
    }
    None
}

fn navigate_table_path_mut<'a>(children: &'a mut [XmlNode], path: &[usize]) -> &'a mut XmlNode {
    let mut node = &mut children[path[0]];
    for &idx in path.iter().skip(1) {
        node = match node {
            XmlNode::Element {
                children: inner, ..
            } => &mut inner[idx],
            _ => unreachable!("path only walks element children"),
        };
    }
    node
}

fn resolve_target(
    ir: Option<&IrIndex>,
    elem: &ElementId,
    kind: &str,
) -> Result<(Option<String>, usize), Diagnostic> {
    if let Some(ir) = ir {
        if let Some(entry) = ir.entries.get(elem.as_str()) {
            if entry.kind == kind {
                return Ok((Some(entry.text.clone()), entry.occ));
            }
        }
    }
    let prefix = format!("{kind}:");
    if let Some(rest) = elem.as_str().strip_prefix(&prefix) {
        if let Ok(n) = rest.parse::<usize>() {
            return Ok((None, n));
        }
    }
    Err(Diagnostic::new(
        "OOX-E-002",
        Severity::Error,
        format!("cannot resolve {kind} target {}", elem.as_str()),
    ))
}

fn twips(pt: f64) -> i64 {
    (pt * 20.0).round() as i64
}

fn half_points(pt: f32) -> i64 {
    (pt as f64 * 2.0).round() as i64
}

fn build_rich_run(run: &gp_core::patch::RichRun) -> XmlNode {
    let mut rpr: Vec<XmlNode> = Vec::new();
    if run.bold {
        rpr.push(empty_el("w:b"));
    }
    if run.italic {
        rpr.push(empty_el("w:i"));
    }
    if run.underline.unwrap_or(false) {
        rpr.push(mk("w:u", &[("w:val", "single".to_string())], vec![]));
    }
    if let Some(font) = &run.font_name {
        rpr.push(mk(
            "w:rFonts",
            &[("w:ascii", font.clone()), ("w:hAnsi", font.clone())],
            vec![],
        ));
    }
    if let Some(size) = run.font_size_pt {
        rpr.push(mk(
            "w:sz",
            &[("w:val", half_points(size).to_string())],
            vec![],
        ));
    }
    if let Some(color) = &run.color {
        rpr.push(mk("w:color", &[("w:val", color.clone())], vec![]));
    }
    // G6 follow-up (the C1 defect class, fixed HERE for the rich-run path):
    // the pre-fix builder appended the rPr children in WRITE order (b, i,
    // u, rFonts, sz, color), which is schema-invalid — ECMA CT_RPr requires
    // rFonts < b < i < color < sz < u.  A freshly-built rPr has no
    // pre-existing children, so a stable rank sort over the shared
    // CT_RPR_CHILD_ORDER table is the whole fix (rpr_set_child's
    // remove-then-insert is for upserts into an EXISTING rPr — see G6's
    // span_mut writes).  Same properties, same values, same attributes —
    // only the child ORDER changes.
    rpr.sort_by_key(|n| node_local(n).map(rpr_rank).unwrap_or(usize::MAX));
    let mut children = Vec::new();
    if !rpr.is_empty() {
        children.push(mk("w:rPr", &[], rpr));
    }
    children.extend(run_text_nodes(&run.text));
    mk("w:r", &[], children)
}

/// B7 (workplan 2026-12-30): run text → ECMA run content.  A literal tab
/// character becomes a `<w:tab/>` element — the ECMA-376 CT_Run content
/// wire form (`EG_RunInnerContent`: `w:t | w:tab | w:br | w:cr | …`) and
/// the python-docx `Run.add_tab()` wire form; python-docx's text getter
/// maps `<w:tab/>` back to '\t' and the stichos reader does the same, so
/// '\t'-carrying text round-trips stably.  Tab-free text keeps the exact
/// pre-B7 wire form (one `w:t` with xml:space="preserve") — byte-identical
/// output for every pre-B7 payload.
fn run_text_nodes(text: &str) -> Vec<XmlNode> {
    if !text.contains('\t') {
        return vec![mk(
            "w:t",
            &[("xml:space", "preserve".to_string())],
            vec![XmlNode::Text {
                text: escape_xml_text(text),
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            }],
        )];
    }
    let segments: Vec<&str> = text.split('\t').collect();
    let last = segments.len() - 1;
    let mut nodes = Vec::new();
    for (i, seg) in segments.into_iter().enumerate() {
        if !seg.is_empty() {
            nodes.push(mk(
                "w:t",
                &[("xml:space", "preserve".to_string())],
                vec![XmlNode::Text {
                    text: escape_xml_text(seg),
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                }],
            ));
        }
        if i < last {
            nodes.push(mk("w:tab", &[], vec![]));
        }
    }
    nodes
}

fn build_run_node(text: &str) -> XmlNode {
    mk("w:r", &[], run_text_nodes(text))
}

fn build_paragraph(
    content: &str,
    style: Option<&str>,
    runs: Option<&[gp_core::patch::RichRun]>,
) -> XmlNode {
    let mut children: Vec<XmlNode> = Vec::new();
    if let Some(style_id) = style {
        children.push(mk(
            "w:pPr",
            &[],
            vec![mk("w:pStyle", &[("w:val", style_id.to_string())], vec![])],
        ));
    }
    match runs {
        Some(runs) if !runs.is_empty() => {
            for run in runs {
                children.push(build_rich_run(run));
            }
        }
        _ => children.push(build_run_node(content)),
    }
    mk("w:p", &[], children)
}

fn build_break_paragraph(break_type: &str) -> XmlNode {
    let kind = if break_type == "column" {
        "column"
    } else {
        "page"
    };
    mk(
        "w:p",
        &[],
        vec![mk(
            "w:r",
            &[],
            vec![mk("w:br", &[("w:type", kind.to_string())], vec![])],
        )],
    )
}

fn build_table(rows: usize, cols: usize, data: Option<&[Vec<String>]>) -> XmlNode {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let mut tbl_grid: Vec<XmlNode> = Vec::new();
    for _ in 0..cols {
        tbl_grid.push(mk(
            "w:gridCol",
            &[("w:w", twips(100.0).to_string())],
            vec![],
        ));
    }
    let mut children: Vec<XmlNode> = vec![
        mk(
            "w:tblPr",
            &[],
            vec![mk(
                "w:tblW",
                &[("w:w", "0".to_string()), ("w:type", "auto".to_string())],
                vec![],
            )],
        ),
        mk("w:tblGrid", &[], tbl_grid),
    ];
    for r in 0..rows {
        let mut tcs: Vec<XmlNode> = Vec::new();
        for c in 0..cols {
            let text = data
                .and_then(|d| d.get(r))
                .and_then(|row| row.get(c))
                .cloned()
                .unwrap_or_default();
            tcs.push(build_tc(&text, None));
        }
        children.push(mk("w:tr", &[], tcs));
    }
    mk("w:tbl", &[], children)
}

fn build_tc(text: &str, width_pt: Option<f64>) -> XmlNode {
    let mut tcpr: Vec<XmlNode> = Vec::new();
    if let Some(w) = width_pt {
        tcpr.push(mk(
            "w:tcW",
            &[("w:w", twips(w).to_string()), ("w:type", "dxa".to_string())],
            vec![],
        ));
    }
    let mut children = Vec::new();
    if !tcpr.is_empty() {
        children.push(mk("w:tcPr", &[], tcpr));
    }
    children.push(build_paragraph(text, None, None));
    mk("w:tc", &[], children)
}

fn table_row_indices(children: &[XmlNode]) -> Vec<usize> {
    children
        .iter()
        .enumerate()
        .filter(|(_, n)| node_local(n) == Some("tr"))
        .map(|(i, _)| i)
        .collect()
}

fn table_cell_indices(row: &XmlNode) -> Vec<usize> {
    match row {
        XmlNode::Element { children, .. } => children
            .iter()
            .enumerate()
            .filter(|(_, n)| node_local(n) == Some("tc"))
            .map(|(i, _)| i)
            .collect(),
        _ => Vec::new(),
    }
}

fn table_cell_mut<'a>(tbl: &'a mut XmlNode, row: usize, col: usize) -> Option<&'a mut XmlNode> {
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return None,
    };
    let row_idx = *table_row_indices(children).get(row)?;
    let row_node = &mut children[row_idx];
    let cell_idx = *table_cell_indices(row_node).get(col)?;
    match row_node {
        XmlNode::Element { children, .. } => Some(&mut children[cell_idx]),
        _ => None,
    }
}

/// Cell-text write with an optional rich-run payload (G5/D4).  The cell keeps
/// its `w:tcPr` (width, merges, borders survive); the paragraph is rebuilt —
/// with `runs` when present and non-empty, else a single plain run of `text`.
fn set_cell_text_rich(tc: &mut XmlNode, text: &str, runs: Option<&[gp_core::patch::RichRun]>) {
    if let XmlNode::Element { children, .. } = tc {
        children.retain(|n| node_local(n) == Some("tcPr"));
        children.push(build_paragraph(text, None, runs));
    }
}

fn tc_pr_mut(tc: &mut XmlNode) -> &mut XmlNode {
    let idx = match tc {
        XmlNode::Element { children, .. } => {
            if let Some(pos) = children.iter().position(|n| node_local(n) == Some("tcPr")) {
                pos
            } else {
                children.insert(0, empty_el("w:tcPr"));
                0
            }
        }
        _ => unreachable!(),
    };
    match tc {
        XmlNode::Element { children, .. } => &mut children[idx],
        _ => unreachable!(),
    }
}

/// ECMA-376 Part 1 §17.4.42 CT_TcPr child sequence (the elements this
/// writer emits plus their schema neighbours — a wrong order is
/// schema-invalid even when every element is present).  C4: the merge
/// writer slots `w:gridSpan`/`w:vMerge` at their schema position (the
/// pre-C4 horizontal path appended `w:gridSpan` to the END of tcPr, which
/// is only schema-correct while no later-ranked child exists).
///
/// Order verified 2026-12-30 against the transitional wml.xsd
/// `CT_TcPrBase` sequence (mirrors agree: datypic, liquid-technologies
/// schema docs, MS OpenXmlPowerTools order table, python-docx 1.2.0
/// `CT_TcPr._tag_seq`): `textDirection` and `tcFitText` rank BETWEEN
/// `tcMar` and `vAlign` — `vAlign` is NOT immediately after `tcMar`.
/// The writer never emits `textDirection`/`tcFitText`, so every emitted
/// child ranks below them either way.
const CT_TCPR_CHILD_ORDER: &[&str] = &[
    "cnfStyle",
    "tcW",
    "gridSpan",
    "hMerge",
    "vMerge",
    "tcBorders",
    "shd",
    "noWrap",
    "tcMar",
    "textDirection",
    "tcFitText",
    "vAlign",
    "hideMark",
    "headers",
    "cellIns",
    "cellDel",
    "cellMerge",
    "tcPrChange",
];

fn tcpr_rank(local: &str) -> usize {
    CT_TCPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Schema-ordered upsert inside a `w:tcPr` (the CT_TcPr mirror of
/// [`ppr_set_child`] and the B2 wire for [`set_cell_props`]): removes
/// every child with `local`, then inserts `node` before the first child
/// that ranks AFTER it.
fn tcpr_set_child(pr: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = pr {
        children.retain(|n| node_local(n) != Some(local));
        let rank = tcpr_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| tcpr_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// Remove every `w:tcPr` child with `local`.
fn tcpr_remove_child(pr: &mut XmlNode, local: &str) {
    if let XmlNode::Element { children, .. } = pr {
        children.retain(|n| node_local(n) != Some(local));
    }
}

/// ECMA-376 Part 1 §17.4.48 CT_TblPrBase child sequence (the elements this
/// writer emits plus their schema neighbours — `w:tblStyle` is FIRST, so a
/// wrongly-appended style is schema-invalid even when present).  The CT_TblPr
/// mirror of [`CT_TCPR_CHILD_ORDER`].
const CT_TBLPR_CHILD_ORDER: &[&str] = &[
    "tblStyle",
    "tblpPr",
    "tblOverlap",
    "bidiVisual",
    "tblStyleRowBandSize",
    "tblStyleColBandSize",
    "tblW",
    "jc",
    "tblCellSpacing",
    "tblInd",
    "tblBorders",
    "shd",
    "tblLayout",
    "tblCellMar",
    "tblLook",
    "tblCaption",
    "tblDescription",
    "tblPrChange",
];

fn tblpr_rank(local: &str) -> usize {
    CT_TBLPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Schema-ordered upsert inside a `w:tblPr` (the CT_TblPr mirror of
/// [`tcpr_set_child`]): removes every child with `local`, then inserts
/// `node` before the first child that ranks AFTER it.
fn tblpr_set_child(pr: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = pr {
        children.retain(|n| node_local(n) != Some(local));
        let rank = tblpr_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| tblpr_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// The `w:tblPr` of a table, created as the FIRST child of `w:tbl` when
/// absent (CT_Tbl schema: tblPr precedes tblGrid).  The [`tc_pr_mut`] mirror.
fn tbl_pr_mut(tbl: &mut XmlNode) -> &mut XmlNode {
    let idx = match tbl {
        XmlNode::Element { children, .. } => {
            if let Some(pos) = children.iter().position(|n| node_local(n) == Some("tblPr")) {
                pos
            } else {
                children.insert(0, empty_el("w:tblPr"));
                0
            }
        }
        _ => unreachable!(),
    };
    match tbl {
        XmlNode::Element { children, .. } => &mut children[idx],
        _ => unreachable!(),
    }
}

/// G5b (2026-12-30): resolve a docx table-style wire value against the
/// package's `word/styles.xml` — the python-docx `table.style=` semantics.
/// A value matching a `w:style/@w:styleId` is used verbatim (the pre-G5b
/// wire form — back-compat); a value matching a style's `w:name/@w:val`
/// resolves to THAT style's styleId (python-docx matches by NAME —
/// `table.style = "Table Grid"` names the style, not its id; exact,
/// case-sensitive match on the `w:val` string); anything else refuses
/// `OOX-E-103` instead of writing a dangling `<w:tblStyle>` reference
/// (python-docx silently falls back to "Normal Table" when the id dangles —
/// a mis-apply with no diagnostic).  A package WITHOUT a styles part keeps
/// the verbatim fallback: there is nothing to resolve against and
/// python-docx cannot open such a package at all, so the pre-G5b bytes are
/// preserved for synthetic minimal packages.
fn resolve_table_style(
    parts: &BTreeMap<String, XmlDocument>,
    context: &str,
    style: &str,
) -> Result<String, Diagnostic> {
    let Some(styles) = parts.get("word/styles.xml") else {
        return Ok(style.to_string());
    };
    let XmlNode::Element { children, .. } = &styles.root else {
        return Ok(style.to_string());
    };
    for style_el in children.iter().filter(|n| node_local(n) == Some("style")) {
        if node_attr(style_el, "w:styleId") == Some(style) {
            return Ok(style.to_string());
        }
        let name = match style_el {
            XmlNode::Element { children, .. } => children
                .iter()
                .find(|c| node_local(c) == Some("name"))
                .and_then(|c| node_attr(c, "w:val")),
            _ => None,
        };
        if name == Some(style) {
            // The NAME wire form — write the matching style's styleId.
            if let Some(id) = node_attr(style_el, "w:styleId") {
                return Ok(id.to_string());
            }
        }
    }
    Err(Diagnostic::new(
        "OOX-E-103",
        Severity::Error,
        format!(
            "{context}: table style '{style}' matches neither a w:styleId nor a style w:name in word/styles.xml — refusing a dangling <w:tblStyle> reference (pass a styleId or the exact style name; python-docx matches names)",
        ),
    ))
}

/// Upsert `<w:tblStyle w:val="…"/>` into a table's `w:tblPr` — the wire form
/// of python-docx `table.style=`.  The caller resolves the wire value via
/// [`resolve_table_style`] (styleId verbatim, name → its styleId, unknown →
/// OOX-E-103) so a written style always points at a real style definition.
fn tblpr_set_style(tbl: &mut XmlNode, style_id: &str) {
    let pr = tbl_pr_mut(tbl);
    tblpr_set_child(
        pr,
        "tblStyle",
        mk("w:tblStyle", &[("w:val", style_id.to_string())], vec![]),
    );
}

/// The `w:tcPr` of a cell, when present (the read-side mirror of
/// [`tc_pr_mut`], which creates one on demand).
fn tc_pr<'a>(tc: &'a XmlNode) -> Option<&'a XmlNode> {
    match tc {
        XmlNode::Element { children, .. } => {
            children.iter().find(|n| node_local(n) == Some("tcPr"))
        }
        _ => None,
    }
}

fn tcpr_find_child<'a>(pr: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    match pr {
        XmlNode::Element { children, .. } => children.iter().find(|n| node_local(n) == Some(local)),
        _ => None,
    }
}

fn tcpr_find_child_mut<'a>(pr: &'a mut XmlNode, local: &str) -> Option<&'a mut XmlNode> {
    match pr {
        XmlNode::Element { children, .. } => {
            children.iter_mut().find(|n| node_local(n) == Some(local))
        }
        _ => None,
    }
}

/// Whether a cell's tcPr carries a `w:vMerge` (any form — restart or
/// continue).  C4: the vertical/rect merge path refuses already-merged
/// targets with it.
fn tc_has_vmerge(tc: &XmlNode) -> bool {
    tc_pr(tc)
        .and_then(|pr| tcpr_find_child(pr, "vMerge"))
        .is_some()
}

/// python-docx `CT_TblWidth.width`: the `w:w` twips value ONLY when
/// `w:type="dxa"` (any other type reads as absent).
fn tc_dxa_width(tc: &XmlNode) -> Option<i64> {
    let tcw = tc_pr(tc).and_then(|pr| tcpr_find_child(pr, "tcW"))?;
    if child_attr_by_local(tcw, "type").is_some_and(|t| t != "dxa") {
        return None;
    }
    child_attr_by_local(tcw, "w").and_then(|v| v.parse().ok())
}

/// The C4 merge-refusal diagnostic (OOX-E-094 — one code, flexible
/// `{reason}`, the OOX-E-090 doctrine).
fn merge_refusal(reason: String) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-094",
        Severity::Error,
        format!("docx_merge_cells: {reason}"),
    )
}

/// python-docx `CT_Tc._is_empty` shape: a cell whose block content is
/// absent or a single `w:p` with no direct `w:r` children (a pPr-only
/// paragraph counts as empty).
fn cell_blocks_empty(blocks: &[XmlNode]) -> bool {
    if blocks.is_empty() {
        return true;
    }
    blocks.len() == 1
        && matches!(&blocks[0], XmlNode::Element { name, children, .. }
            if name.local_name == "p"
                && !children.iter().any(|c| node_local(c) == Some("r")))
}

/// A trailing empty `w:p` (python-docx `_remove_trailing_empty_p`: the
/// destination drops it before receiving moved content, so merged cells
/// never accumulate blank paragraphs that corrupt read-back).
fn is_trailing_empty_p(blocks: &[XmlNode]) -> bool {
    blocks.last().is_some_and(|n| {
        matches!(n, XmlNode::Element { name, children, .. }
            if name.local_name == "p"
                && !children.iter().any(|c| node_local(c) == Some("r")))
    })
}

/// C4 (audit C18/P3b): merge the cell region `row..=row_end` ×
/// `col_start..=col_end` (tc-INDEX addressing — the form this op has
/// always used).  `row_end` `None`/`== row` keeps the unchanged W3
/// horizontal behaviour; `row_end > row` implements the python-docx
/// `_Cell.merge()` vertical/rectangular encoding (`w:vMerge` restart +
/// continue, content moved into the origin, `w:tcW` width accumulation).
/// Every failure mode is an honest OOX-E-094 refusal — the pre-A1 route
/// returned Err here and the executor swallowed it into accepted=true
/// while writing NOTHING (the P3b silent no-op).
fn merge_cells(
    tbl: &mut XmlNode,
    row: usize,
    row_end: Option<usize>,
    col_start: usize,
    col_end: usize,
) -> Result<(), Diagnostic> {
    let last_row = row_end.unwrap_or(row);
    let horizontal_only = last_row == row;
    // --- validation BEFORE any mutation (INV-2 atomicity) ---
    if last_row < row {
        return Err(merge_refusal(format!(
            "row_end ({last_row}) is before row ({row}) — the merge region is not rectangular"
        )));
    }
    if col_end < col_start {
        return Err(merge_refusal(format!(
            "col_end ({col_end}) is before col_start ({col_start})"
        )));
    }
    if horizontal_only && col_end == col_start {
        // The P3b replay: a 1x1 "merge" is a no-op by definition.
        return Err(merge_refusal(
            "a merge needs at least two cells (col_end > col_start, or row_end > row)".to_string(),
        ));
    }
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(merge_refusal("bad table".to_string())),
    };
    let row_indices = table_row_indices(children);
    // Region map: (row child index, the picked tc child indices).
    let mut region: Vec<(usize, Vec<usize>)> = Vec::new();
    for r in row..=last_row {
        let row_idx = *row_indices
            .get(r)
            .ok_or_else(|| merge_refusal(format!("row {r} not found in the table")))?;
        let cell_indices = table_cell_indices(&children[row_idx]);
        if cell_indices.len() <= col_end {
            return Err(merge_refusal(format!(
                "row {r} carries {} cells — col_end {col_end} is out of range",
                cell_indices.len()
            )));
        }
        region.push((row_idx, cell_indices[col_start..=col_end].to_vec()));
    }
    // The vertical/rect path refuses targets that ALREADY carry a span:
    // re-merging in tc-index space cannot recompute the grid safely
    // (python-docx works in grid coordinates; this op addresses tcs by
    // index).  The horizontal path keeps its pre-C4 behaviour (no check).
    if !horizontal_only {
        for (row_idx, picked) in &region {
            if let XmlNode::Element { children: rc, .. } = &children[*row_idx] {
                for &ci in picked {
                    let tc = &rc[ci];
                    if tc_grid_span(tc) > 1 || tc_has_vmerge(tc) {
                        return Err(merge_refusal(
                            "a cell in the merge region already carries w:gridSpan/w:vMerge — \
                             refusing to re-merge (tc-index addressing cannot recompute the \
                             grid safely)"
                                .to_string(),
                        ));
                    }
                }
            }
        }
    }

    // --- the unchanged W3 horizontal path (row_end None/==row) ---
    if horizontal_only {
        let width = col_end - col_start + 1;
        let (row_idx, picked) = &region[0];
        let first_idx = picked[0];
        if let XmlNode::Element {
            children: rchildren,
            ..
        } = &mut children[*row_idx]
        {
            let tc = &mut rchildren[first_idx];
            let pr = tc_pr_mut(tc);
            // C4: schema-ordered placement (the pre-C4 append was only
            // schema-correct while no later-ranked tcPr child existed).
            tcpr_set_child(
                pr,
                "gridSpan",
                mk("w:gridSpan", &[("w:val", width.to_string())], vec![]),
            );
            for idx in picked[1..].iter().rev() {
                rchildren.remove(*idx);
            }
        }
        return Ok(());
    }

    // --- the C4 vertical/rectangular path ---
    let width = col_end - col_start + 1;
    let height = last_row - row + 1;
    let (origin_row_idx, origin_picked) = &region[0];
    let origin_idx = origin_picked[0];

    // The destination block list the moved content accumulates into (the
    // origin's own blocks first).  The origin's children are REBUILT from
    // this at the end — [tcPr, ...dest] — so the harvest never fights the
    // borrow checker across rows.
    let mut dest: Vec<XmlNode> = Vec::new();
    if let XmlNode::Element { children: rc, .. } = &children[*origin_row_idx] {
        for child in &rc[origin_idx..=origin_idx] {
            if let XmlNode::Element { children, .. } = child {
                for c in children {
                    if node_local(c) != Some("tcPr") && is_block_element(c) {
                        dest.push(c.clone());
                    }
                }
            }
        }
    }

    // Row-major harvest: for every row, the anchor's own content (lower
    // rows only — the origin keeps its own) then the horizontally
    // swallowed cells' content, each moved python-docx-style (a trailing
    // empty p is dropped from the destination before a non-empty source
    // move; an empty source moves nothing).
    for (ri, (row_idx, picked)) in region.iter().enumerate() {
        let anchor_idx = picked[0];
        let sources: Vec<usize> = if ri == 0 {
            picked[1..].to_vec()
        } else {
            let mut v = vec![anchor_idx];
            v.extend_from_slice(&picked[1..]);
            v
        };
        // Width accumulation (python-docx `_add_width_of`): the anchor's
        // dxa width grows by every swallowed cell's dxa width.
        let anchor_width = tc_cell_at(children, *row_idx, anchor_idx).and_then(tc_dxa_width);
        let mut width_delta = 0i64;
        for &si in &sources[if ri == 0 { 0 } else { 1 }..] {
            if let Some(w) = tc_cell_at(children, *row_idx, si).and_then(tc_dxa_width) {
                width_delta += w;
            }
        }
        // Content harvest.
        for &si in &sources {
            let blocks: Vec<XmlNode> = tc_cell_at(children, *row_idx, si)
                .map(|tc| match tc {
                    XmlNode::Element { children, .. } => children
                        .iter()
                        .filter(|c| is_block_element(c))
                        .cloned()
                        .collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default();
            if cell_blocks_empty(&blocks) {
                continue;
            }
            if is_trailing_empty_p(&dest) {
                dest.pop();
            }
            dest.extend(blocks);
        }
        // Mutate the row: continuation anchors are rebuilt to
        // [tcPr, empty p]; swallowed cells are removed; the anchor's tcW
        // absorbs the swallowed widths.
        if let XmlNode::Element { children: rc, .. } = &mut children[*row_idx] {
            if ri > 0 {
                let tc = &mut rc[anchor_idx];
                let pr = tc_pr_mut(tc);
                if width > 1 {
                    tcpr_set_child(
                        pr,
                        "gridSpan",
                        mk("w:gridSpan", &[("w:val", width.to_string())], vec![]),
                    );
                } else {
                    tcpr_remove_child(pr, "gridSpan");
                }
                // continue is the ECMA-376 DEFAULT for w:vMerge — python-docx
                // serialises the bare element; match it byte-for-byte.
                tcpr_set_child(pr, "vMerge", mk("w:vMerge", &[], vec![]));
                if let Some(w) = anchor_width {
                    set_tc_w(tc, w + width_delta);
                }
                // Rebuild the anchor's content: exactly one empty w:p.
                if let XmlNode::Element { children: tcc, .. } = tc {
                    tcc.retain(|n| node_local(n) == Some("tcPr"));
                    tcc.push(empty_el("w:p"));
                }
            }
            if width_delta != 0 && ri == 0 {
                if let Some(w) = anchor_width {
                    set_tc_w(&mut rc[anchor_idx], w + width_delta);
                }
            }
            for idx in picked[1..].iter().rev() {
                rc.remove(*idx);
            }
        }
    }

    // Rebuild the origin: [tcPr, ...dest] and fix its tcPr spans.
    if let XmlNode::Element { children: rc, .. } = &mut children[*origin_row_idx] {
        let tc = &mut rc[origin_idx];
        let pr = tc_pr_mut(tc);
        if width > 1 {
            tcpr_set_child(
                pr,
                "gridSpan",
                mk("w:gridSpan", &[("w:val", width.to_string())], vec![]),
            );
        } else {
            tcpr_remove_child(pr, "gridSpan");
        }
        if height > 1 {
            tcpr_set_child(
                pr,
                "vMerge",
                mk("w:vMerge", &[("w:val", "restart".to_string())], vec![]),
            );
        } else {
            tcpr_remove_child(pr, "vMerge");
        }
        if let XmlNode::Element { children: tcc, .. } = tc {
            // Keep the (fixed-up) tcPr wherever it sits, replace the rest
            // with the harvested destination content.
            let keep = tcc
                .iter()
                .position(|n| node_local(n) == Some("tcPr"))
                .map(|i| tcc.remove(i))
                .expect("tc_pr_mut created the tcPr above");
            tcc.clear();
            tcc.push(keep);
            tcc.extend(dest);
        }
    }
    Ok(())
}

/// Whether a child of a `w:tc` is block-level content (python-docx
/// `iter_block_items`: w:p / w:tbl / w:sdt).
fn is_block_element(node: &XmlNode) -> bool {
    matches!(node_local(node), Some("p") | Some("tbl") | Some("sdt"))
}

/// Read the `w:tc` at (row child index, tc child index).
fn tc_cell_at<'a>(children: &'a [XmlNode], row_idx: usize, tc_idx: usize) -> Option<&'a XmlNode> {
    let row = children.get(row_idx)?;
    let indices = table_cell_indices(row);
    let ci = *indices.get(tc_idx)?;
    match row {
        XmlNode::Element { children: rc, .. } => rc.get(ci),
        _ => None,
    }
}

/// Set a `w:tc`'s `w:tcW/@w:w` (twips).  Defensive: a missing tcW is a
/// no-op (the route only calls this when the anchor carried a dxa width,
/// so the tcPr/tcW are guaranteed present).
fn set_tc_w(tc: &mut XmlNode, width: i64) {
    let pr = tc_pr_mut(tc);
    let Some(tcw) = tcpr_find_child_mut(pr, "tcW") else {
        return;
    };
    node_attr_set(tcw, "w:w", width.to_string());
}

/// A7 (audit V8): the horizontal merge span of a cell, read exactly where
/// the merge writer writes it — `w:gridSpan` lives INSIDE the cell's
/// `w:tcPr` (never among the `<w:tc>` element's direct children).  The
/// pre-A7 split lookup scanned the direct children, so it always saw
/// span=1 and `docx_split_cell` silently no-op'd on merged cells.
fn tc_grid_span(tc: &XmlNode) -> usize {
    match tc {
        XmlNode::Element { children, .. } => children
            .iter()
            .find(|n| node_local(n) == Some("tcPr"))
            .and_then(|pr| match pr {
                XmlNode::Element { children: prc, .. } => Some(prc),
                _ => None,
            })
            .and_then(|prc| {
                prc.iter()
                    .find(|n| node_local(n) == Some("gridSpan"))
                    .and_then(|n| node_attr(n, "w:val"))
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .unwrap_or(1),
        _ => 1,
    }
}

/// The kind of `w:vMerge` a cell's `w:tcPr` carries (C4/A7): `None` when the
/// cell is not vertically merged, `Some(true)` for the merge ORIGIN
/// (`w:val="restart"`), `Some(false)` for a continuation (a bare `w:vMerge` —
/// the ECMA-376 continue default; an explicit `w:val="continue"` reads the
/// same).  python-docx groups a vertical merge the same way.
fn tc_vmerge_kind(tc: &XmlNode) -> Option<bool> {
    let vm = tc_pr(tc).and_then(|pr| tcpr_find_child(pr, "vMerge"))?;
    let is_restart = child_attr_by_local(vm, "val").is_some_and(|v| v == "restart");
    Some(is_restart)
}

/// The GRID column (0-based, summing every preceding tc's `w:gridSpan`) a tc
/// child index sits at — the coordinate a vertical-merge run shares across
/// rows.  tc-INDEX addressing is NOT grid-stable across rows whose earlier
/// cells carry a `w:gridSpan`, so the C4/A7 split walk matches a run by grid
/// column, not by tc index.
fn tc_grid_col(row: &XmlNode, tc_idx: usize) -> Option<usize> {
    let indices = table_cell_indices(row);
    let mut acc = 0usize;
    for &ci in &indices {
        if ci == tc_idx {
            return Some(acc);
        }
        let span = match row {
            XmlNode::Element { children, .. } => children.get(ci).map(tc_grid_span).unwrap_or(1),
            _ => 1,
        };
        acc += span;
    }
    None
}

/// The tc child index in `row` that covers `grid_col` (the first tc whose
/// `[start, start + gridSpan)` span contains it), or `None` when the row is
/// too short.  The grid-column inverse of [`tc_grid_col`].
fn tc_idx_at_grid_col(row: &XmlNode, grid_col: usize) -> Option<usize> {
    let indices = table_cell_indices(row);
    let mut acc = 0usize;
    for &ci in &indices {
        let span = match row {
            XmlNode::Element { children, .. } => children.get(ci).map(tc_grid_span).unwrap_or(1),
            _ => 1,
        };
        if grid_col < acc + span {
            return Some(ci);
        }
        acc += span;
    }
    None
}

/// C4/A7 (audit §8.5 A7 / §10.5 C4): the INVERSE of the C4 vertical merge —
/// split a vertically merged cell back into independent cells.  The op names
/// ANY cell of the merge (the restart origin or a continuation); the whole
/// `w:vMerge` RUN containing it — the maximal consecutive block of vMerge'd
/// cells sharing the named cell's GRID column — is unmerged: `w:vMerge` is
/// removed from every cell of the run.  The origin keeps its content and the
/// continuations stay empty (the C4 merge moved their content up).  NO
/// structural change: no tc is removed and no `w:gridSpan` is touched — a
/// rectangular merge's horizontal collapse is orthogonal and is split
/// separately through the gridSpan path (the two are composable).  Run
/// matching is by GRID column because tc-index addressing is not grid-stable
/// across rows whose earlier cells carry a gridSpan.
fn split_cell_vertical(tbl: &mut XmlNode, row: usize, col: usize) -> Result<(), Diagnostic> {
    // Phase 1 (read-only): resolve the target, compute its grid column, and
    // collect the run — the target plus the consecutive vMerge'd cells above
    // and below it in the same grid column.  Indices only; the DOM is untouched
    // here so they stay valid for phase 2.
    let run: Vec<(usize, usize)> = {
        let children = match tbl {
            XmlNode::Element { children, .. } => children,
            _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
        };
        let row_indices = table_row_indices(children);
        let Some(&row_idx) = row_indices.get(row) else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "row not found",
            ));
        };
        let row_node = &children[row_idx];
        let cell_indices = table_cell_indices(row_node);
        let Some(&cell_idx) = cell_indices.get(col) else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "cell not found",
            ));
        };
        let Some(grid_col) = tc_grid_col(row_node, cell_idx) else {
            return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad row"));
        };
        // The target is in the run by construction (the caller verified it
        // carries w:vMerge).  Walk up, then down, collecting the consecutive
        // vMerge'd cells in this grid column; stop at the first cell without
        // one (or a row too short to reach the column).
        let mut run = vec![(row_idx, cell_idx)];
        for &r in row_indices.iter().take(row).rev() {
            let rn = &children[r];
            let Some(ci) = tc_idx_at_grid_col(rn, grid_col) else {
                break;
            };
            let merged = match rn {
                XmlNode::Element { children: rc, .. } => tc_vmerge_kind(&rc[ci]).is_some(),
                _ => false,
            };
            if merged {
                run.push((r, ci));
            } else {
                break;
            }
        }
        for &r in row_indices.iter().skip(row + 1) {
            let rn = &children[r];
            let Some(ci) = tc_idx_at_grid_col(rn, grid_col) else {
                break;
            };
            let merged = match rn {
                XmlNode::Element { children: rc, .. } => tc_vmerge_kind(&rc[ci]).is_some(),
                _ => false,
            };
            if merged {
                run.push((r, ci));
            } else {
                break;
            }
        }
        run
    };

    // Phase 2 (mutate): remove w:vMerge from every cell of the run.  Each run
    // cell carries vMerge (hence a tcPr) by construction, so tc_pr_mut always
    // finds the existing tcPr — it never fabricates an empty one.
    if let XmlNode::Element { children, .. } = tbl {
        for &(r, ci) in &run {
            if let Some(row_node) = children.get_mut(r) {
                if let XmlNode::Element { children: rc, .. } = row_node {
                    if let Some(tc) = rc.get_mut(ci) {
                        let pr = tc_pr_mut(tc);
                        tcpr_remove_child(pr, "vMerge");
                    }
                }
            }
        }
    }
    Ok(())
}

fn split_cell(tbl: &mut XmlNode, row: usize, col: usize) -> Result<(), Diagnostic> {
    // --- resolve the target cell (read-only) ---
    let (row_idx, cell_idx) = {
        let children = match tbl {
            XmlNode::Element { children, .. } => children,
            _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
        };
        let row_indices = table_row_indices(children);
        let row_idx = *row_indices
            .get(row)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "row not found"))?;
        let cell_indices = table_cell_indices(&children[row_idx]);
        let cell_idx = *cell_indices
            .get(col)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "cell not found"))?;
        (row_idx, cell_idx)
    };

    // --- C4/A7 (audit §8.5 A7 / §10.5 C4): a vertically merged cell
    // (`w:vMerge`, restart OR continuation) splits the whole vMerge run it
    // belongs to — the inverse of the C4 vertical merge.  This takes
    // precedence over the horizontal path: a cell carrying both gridSpan and
    // vMerge is a rectangular-merge origin, and unmerging its vertical axis
    // is the well-defined operation here (its horizontal collapse is split
    // separately, by a second call through the gridSpan path below). ---
    let has_vmerge = match &tbl {
        XmlNode::Element { children, .. } => match children.get(row_idx) {
            Some(XmlNode::Element { children: rc, .. }) => {
                rc.get(cell_idx).map(tc_vmerge_kind).flatten().is_some()
            }
            _ => false,
        },
        _ => false,
    };
    if has_vmerge {
        return split_cell_vertical(tbl, row, col);
    }

    // --- the unchanged A7 horizontal path (gridSpan) ---
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
    };
    let row_node = &mut children[row_idx];
    let XmlNode::Element {
        children: rchildren,
        ..
    } = row_node
    else {
        return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad row"));
    };
    let span = tc_grid_span(&rchildren[cell_idx]);
    // A7 (audit V8, INV-2): a cell that is NEITHER horizontally merged (no
    // gridSpan in tcPr, or gridSpan=1) NOR vertically merged is an honest
    // refusal — the pre-A7 route silently no-op'd with accepted=true.
    if span <= 1 {
        return Err(Diagnostic::new(
            "OOX-E-088",
            Severity::Error,
            format!(
                "cell at row {} col {} is not horizontally merged — nothing to split",
                row, col
            ),
        ));
    }
    let remaining = span - 1;
    let tc = &mut rchildren[cell_idx];
    let pr = tc_pr_mut(tc);
    if let XmlNode::Element { children: prc, .. } = pr {
        prc.retain(|n| node_local(n) != Some("gridSpan"));
        if remaining > 1 {
            prc.push(mk(
                "w:gridSpan",
                &[("w:val", remaining.to_string())],
                vec![],
            ));
        }
    }
    rchildren.insert(cell_idx + 1, build_tc("", None));
    Ok(())
}

fn add_table_row(
    tbl: &mut XmlNode,
    data: Option<&[String]>,
    position: Option<usize>,
) -> Result<(), Diagnostic> {
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
    };
    let cols = children
        .iter()
        .find(|n| node_local(n) == Some("tblGrid"))
        .and_then(|g| match g {
            XmlNode::Element { children, .. } => Some(
                children
                    .iter()
                    .filter(|n| node_local(n) == Some("gridCol"))
                    .count(),
            ),
            _ => None,
        })
        .unwrap_or_else(|| {
            table_row_indices(children)
                .first()
                .map(|i| table_cell_indices(&children[*i]).len())
                .unwrap_or(1)
        });
    let mut tcs = Vec::new();
    for c in 0..cols {
        let text = data.and_then(|d| d.get(c)).cloned().unwrap_or_default();
        tcs.push(build_tc(&text, None));
    }
    let row_node = mk("w:tr", &[], tcs);
    let rows = table_row_indices(children);
    let insert_at = match position {
        Some(p) if p < rows.len() => rows[p],
        _ => rows.last().map(|i| i + 1).unwrap_or(children.len()),
    };
    children.insert(insert_at, row_node);
    Ok(())
}

fn add_table_column(
    tbl: &mut XmlNode,
    width_pt: Option<f64>,
    position: Option<usize>,
) -> Result<(), Diagnostic> {
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
    };
    let width = width_pt.unwrap_or(100.0);
    if let Some(grid) = children
        .iter_mut()
        .find(|n| node_local(n) == Some("tblGrid"))
    {
        if let XmlNode::Element {
            children: gchildren,
            ..
        } = grid
        {
            let pos = position.unwrap_or(gchildren.len()).min(gchildren.len());
            gchildren.insert(
                pos,
                mk("w:gridCol", &[("w:w", twips(width).to_string())], vec![]),
            );
        }
    }
    let rows = table_row_indices(children);
    for r in rows {
        if let XmlNode::Element {
            children: rchildren,
            ..
        } = &mut children[r]
        {
            let cell_indices = rchildren
                .iter()
                .enumerate()
                .filter(|(_, n)| node_local(n) == Some("tc"))
                .map(|(i, _)| i)
                .collect::<Vec<_>>();
            let pos = position
                .unwrap_or(cell_indices.len())
                .min(cell_indices.len());
            let insert_at = cell_indices.get(pos).copied().unwrap_or(rchildren.len());
            rchildren.insert(insert_at, build_tc("", Some(width)));
        }
    }
    Ok(())
}

fn upsert_child(parent: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = parent {
        children.retain(|n| node_local(n) != Some(local));
        children.push(node);
    }
}

fn set_section_props(
    doc: &mut XmlDocument,
    section_index: Option<usize>,
    orientation: Option<&str>,
    page_width_pt: Option<f64>,
    page_height_pt: Option<f64>,
    margin_top_pt: Option<f64>,
    margin_bottom_pt: Option<f64>,
    margin_left_pt: Option<f64>,
    margin_right_pt: Option<f64>,
    columns: Option<usize>,
) -> Result<(), Diagnostic> {
    let body = document_body_mut(doc)
        .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing"))?;
    let sect_indices: Vec<usize> = body
        .iter()
        .enumerate()
        .filter(|(_, n)| node_local(n) == Some("sectPr"))
        .map(|(i, _)| i)
        .collect();
    let idx = match section_index {
        Some(i) => *sect_indices
            .get(i)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "section not found"))?,
        None => *sect_indices
            .last()
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "w:sectPr missing"))?,
    };
    let sect = &mut body[idx];
    if let Some(orient) = orientation {
        let orient = if orient == "landscape" {
            "landscape"
        } else {
            "portrait"
        };
        let width = page_width_pt.unwrap_or(if orient == "landscape" { 842.0 } else { 595.0 });
        let height = page_height_pt.unwrap_or(if orient == "landscape" { 595.0 } else { 842.0 });
        upsert_child(
            sect,
            "pgSz",
            mk(
                "w:pgSz",
                &[
                    ("w:w", twips(width).to_string()),
                    ("w:h", twips(height).to_string()),
                    ("w:orient", orient.to_string()),
                ],
                vec![],
            ),
        );
    } else if page_width_pt.is_some() || page_height_pt.is_some() {
        let existing = sect.clone();
        let w = page_width_pt
            .map(twips)
            .or_else(|| node_attr(&existing, "w:w").and_then(|v| v.parse().ok()))
            .unwrap_or(11906);
        let h = page_height_pt
            .map(twips)
            .or_else(|| node_attr(&existing, "w:h").and_then(|v| v.parse().ok()))
            .unwrap_or(16838);
        upsert_child(
            sect,
            "pgSz",
            mk(
                "w:pgSz",
                &[("w:w", w.to_string()), ("w:h", h.to_string())],
                vec![],
            ),
        );
    }
    if margin_top_pt.is_some()
        || margin_bottom_pt.is_some()
        || margin_left_pt.is_some()
        || margin_right_pt.is_some()
    {
        let existing = sect.clone();
        let attr = |name: &str, default: i64| {
            node_attr(&existing, name)
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let top = margin_top_pt
            .map(twips)
            .unwrap_or_else(|| attr("w:top", 1440));
        let bottom = margin_bottom_pt
            .map(twips)
            .unwrap_or_else(|| attr("w:bottom", 1440));
        let left = margin_left_pt
            .map(twips)
            .unwrap_or_else(|| attr("w:left", 1440));
        let right = margin_right_pt
            .map(twips)
            .unwrap_or_else(|| attr("w:right", 1440));
        upsert_child(
            sect,
            "pgMar",
            mk(
                "w:pgMar",
                &[
                    ("w:top", top.to_string()),
                    ("w:bottom", bottom.to_string()),
                    ("w:left", left.to_string()),
                    ("w:right", right.to_string()),
                    ("w:header", attr("w:header", 720).to_string()),
                    ("w:footer", attr("w:footer", 720).to_string()),
                    ("w:gutter", attr("w:gutter", 0).to_string()),
                ],
                vec![],
            ),
        );
    }
    if let Some(n) = columns {
        upsert_child(
            sect,
            "cols",
            mk("w:cols", &[("w:num", n.to_string())], vec![]),
        );
    }
    Ok(())
}

/// ECMA-376 Part 1 §17.6.19 CT_SectPr child sequence (the elements the
/// python-docx section writer touches plus their schema neighbours — the
/// `w:type` start-type marker must sit after the header/footer/footnote/
/// endnote references and before `w:pgSz`).  C4 mirrors this so the
/// `w:type` element lands at its schema position, not appended at the end.
const CT_SECTPR_CHILD_ORDER: &[&str] = &[
    "headerReference",
    "footerReference",
    "footnotePr",
    "endnotePr",
    "type",
    "pgSz",
    "pgMar",
    "paperSrc",
    "pgBorders",
    "lnNumType",
    "pgNumType",
    "cols",
    "formProt",
    "vAlign",
    "noEndnote",
    "titlePg",
    "textDirection",
    "bidi",
    "rtlGutter",
    "docGrid",
    "printerSettings",
    "sectPrChange",
];

fn sectpr_rank(local: &str) -> usize {
    CT_SECTPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Schema-ordered upsert inside a `w:sectPr` (the CT_SectPr mirror of
/// [`tcpr_set_child`]): removes every child with `local`, then inserts
/// `node` before the first child that ranks AFTER it.
fn sectpr_set_child(sect: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = sect {
        children.retain(|n| node_local(n) != Some(local));
        let rank = sectpr_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| sectpr_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// Remove every `w:sectPr` child with `local`.
fn sectpr_remove_child(sect: &mut XmlNode, local: &str) {
    if let XmlNode::Element { children, .. } = sect {
        children.retain(|n| node_local(n) != Some(local));
    }
}

/// Clear every attribute on an element (python-docx `CT_SectPr.clone()`
/// strips all root attributes from the section-break clone).
fn clear_node_attrs(node: &mut XmlNode) {
    if let XmlNode::Element { attributes, .. } = node {
        attributes.clear();
    }
}

/// The C4 add_section refusal diagnostic (OOX-E-092 — one code, flexible
/// `{reason}`, the OOX-E-090 doctrine).
fn add_section_refusal(reason: String) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-092",
        Severity::Error,
        format!("docx_add_section: {reason}"),
    )
}

/// Map a `start_type` spelling to the ECMA-376 `w:type/@w:val` wire value,
/// or `None` for NEW_PAGE (the element is REMOVED, never written — the
/// python-docx `start_type` setter treats NEW_PAGE and absent identically).
/// Accepts the python-docx enum names and the common snake_case spellings,
/// case-insensitively; anything else refuses OOX-E-092.
fn section_start_type_wire(s: &str) -> Result<Option<String>, Diagnostic> {
    let lc = s.to_ascii_lowercase();
    let wire = match lc.as_str() {
        "continuous" => Some("continuous".to_string()),
        "nextcolumn" | "next_column" | "new_column" | "newcolumn" => Some("nextColumn".to_string()),
        "nextpage" | "next_page" | "new_page" | "newpage" => None,
        "evenpage" | "even_page" => Some("evenPage".to_string()),
        "oddpage" | "odd_page" => Some("oddPage".to_string()),
        _ => {
            return Err(add_section_refusal(format!(
                "invalid start_type '{}' — valid: continuous, nextColumn/next_column/new_column, \
                 nextPage/next_page/new_page (or absent), evenPage/even_page, oddPage/odd_page",
                s
            )))
        }
    };
    Ok(wire)
}

/// C4 (audit C7/P19): append a section — the python-docx
/// `Document.add_section(start_type)` counterpart.  Mirrors
/// `CT_Body.add_section_break()` exactly: the sentinel (last direct-child
/// `w:sectPr` of `w:body`) stays the new last section; a clone of it (all
/// root attributes cleared) lands in a fresh empty `w:p` inserted
/// immediately before the sentinel, terminating the outgoing section; the
/// sentinel loses its `w:headerReference`/`w:footerReference` children (the
/// new last section "inherits" them from the outgoing one); and `start_type`
/// is written onto the sentinel as a schema-ordered `w:type` (NEW_PAGE /
/// absent ⇒ the element is removed, never written — the ECMA-376 default).
/// A missing `w:body`/sentinel or an invalid `start_type` refuses OOX-E-092
/// — and the `start_type` is validated BEFORE any mutation so a refusal never
/// leaves a half-inserted section behind (INV-2 atomicity).
fn add_section(doc: &mut XmlDocument, start_type: Option<&str>) -> Result<(), Diagnostic> {
    // Validate start_type FIRST (before any DOM mutation — INV-2 atomicity).
    let wire = match start_type {
        None => None, // default NEW_PAGE ⇒ remove w:type
        Some(s) => section_start_type_wire(s)?,
    };
    let body =
        document_body_mut(doc).ok_or_else(|| add_section_refusal("w:body missing".to_string()))?;
    let sentinel_idx = body
        .iter()
        .rposition(|n| node_local(n) == Some("sectPr"))
        .ok_or_else(|| {
            add_section_refusal(
                "no sentinel w:sectPr as a direct child of w:body — refusing to fabricate an \
                 empty section (the document must carry a final sectPr)"
                    .to_string(),
            )
        })?;
    // Clone the sentinel (root attributes cleared) into the terminating paragraph.
    let mut cloned = body[sentinel_idx].clone();
    clear_node_attrs(&mut cloned);
    let term_p = mk("w:p", &[], vec![mk("w:pPr", &[], vec![cloned])]);
    body.insert(sentinel_idx, term_p);
    // The sentinel shifted to sentinel_idx + 1.
    let sentinel = &mut body[sentinel_idx + 1];
    // The new last section inherits the outgoing section's headers/footers:
    // strip them from the sentinel (python-docx removes them there).
    if let XmlNode::Element { children, .. } = sentinel {
        children.retain(|n| {
            !matches!(
                node_local(n),
                Some("headerReference") | Some("footerReference")
            )
        });
    }
    // start_type is written onto the sentinel (never the clone).
    match wire {
        None => sectpr_remove_child(sentinel, "type"),
        Some(val) => sectpr_set_child(sentinel, "type", mk("w:type", &[("w:val", val)], vec![])),
    };
    Ok(())
}

/// C4 (audit C12): delete a style — removes the `w:style` element with the
/// matching `w:styleId` from `word/styles.xml` (python-docx `style.delete()`,
/// which is `self.getparent().remove(self)` — references are NOT rewritten
/// and there is no built-in/default-style guard).  A missing styles part or
/// unknown styleId refuses OOX-E-093 — never a silent no-op.
fn delete_style(
    parts: &mut BTreeMap<String, XmlDocument>,
    style_id: &str,
) -> Result<(), Diagnostic> {
    let styles_uri = "word/styles.xml".to_string();
    let doc = parts.get_mut(&styles_uri).ok_or_else(|| {
        Diagnostic::new(
            "OOX-E-093",
            Severity::Error,
            format!(
                "docx_delete_style: style '{}' not found — word/styles.xml is missing from the package",
                style_id
            ),
        )
    })?;
    let root = &mut doc.root;
    let idx = match root {
        XmlNode::Element { children, .. } => children.iter().position(|n| {
            node_local(n) == Some("style") && node_attr(n, "w:styleId") == Some(style_id)
        }),
        _ => None,
    };
    let idx = idx.ok_or_else(|| {
        Diagnostic::new(
            "OOX-E-093",
            Severity::Error,
            format!(
                "docx_delete_style: style '{}' not found in word/styles.xml",
                style_id
            ),
        )
    })?;
    if let XmlNode::Element { children, .. } = root {
        children.remove(idx);
    }
    doc.mark_dirty();
    Ok(())
}

/// C1 (audit §10.5): write a paragraph's numbering (`w:numPr`) into its
/// `w:pPr`.  The `w:pPr` is created as the FIRST child of the `w:p` (the
/// CT_P sequence puts pPr before all run/block content) when absent, and the
/// `w:numPr` is slotted at its ECMA-376 CT_PPr schema position — the pre-C1
/// route appended both at the END, which is schema-invalid whenever the
/// paragraph lacked a pPr (or carried later-ranked pPr children).
fn set_list_props(p: &mut XmlNode, level: usize, num_id: usize, _restart: bool) {
    if let Some(ppr) = p_pr_mut(p) {
        ppr_set_child(
            ppr,
            "numPr",
            mk(
                "w:numPr",
                &[],
                vec![
                    mk("w:ilvl", &[("w:val", level.to_string())], vec![]),
                    mk("w:numId", &[("w:val", num_id.to_string())], vec![]),
                ],
            ),
        );
    }
}

fn ensure_styles_part(parts: &mut BTreeMap<String, XmlDocument>, ctx: &mut RouteCtx) {
    if parts.contains_key("word/styles.xml") {
        return;
    }
    let xml = format!(r#"{XML_PROLOG}<w:styles xmlns:w="{W_NS_URI}"></w:styles>"#);
    if let Ok(doc) = parse_xml(xml.as_bytes()) {
        parts.insert("word/styles.xml".to_string(), doc);
    }
    ctx.rels.push(RelsAddition {
        source_uri: "word/document.xml".to_string(),
        id: "rIdStyles".to_string(),
        rel_type: "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles"
            .to_string(),
        target: "styles.xml".to_string(),
        target_mode: None,
    });
    ctx.ct.overrides.push((
        "/word/styles.xml".to_string(),
        new_part_content_type("word/styles.xml"),
    ));
    ctx.track_changed("word/styles.xml");
}

fn ensure_numbering_part(
    _package: &OpcPackage,
    parts: &mut BTreeMap<String, XmlDocument>,
    ctx: &mut RouteCtx,
) {
    if parts.contains_key("word/numbering.xml") {
        return;
    }
    let xml = format!(
        r#"{XML_PROLOG}<w:numbering xmlns:w="{W_NS_URI}">
<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/><w:lvlJc w:val="left"/></w:lvl></w:abstractNum>
<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:lvlJc w:val="left"/></w:lvl></w:abstractNum>
<w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
<w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
    );
    if let Ok(doc) = parse_xml(xml.as_bytes()) {
        parts.insert("word/numbering.xml".to_string(), doc);
    }
    ctx.rels.push(RelsAddition {
        source_uri: "word/document.xml".to_string(),
        id: "rIdNumbering".to_string(),
        rel_type: "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering"
            .to_string(),
        target: "numbering.xml".to_string(),
        target_mode: None,
    });
    ctx.ct.overrides.push((
        "/word/numbering.xml".to_string(),
        new_part_content_type("word/numbering.xml"),
    ));
    ctx.track_changed("word/numbering.xml");
}

#[allow(clippy::too_many_arguments)]
fn set_style_ext(
    doc: &mut XmlDocument,
    style_id: &str,
    name: Option<&str>,
    style_type: Option<&str>,
    based_on: Option<&str>,
    bold: Option<bool>,
    italic: Option<bool>,
    font_name: Option<&str>,
    font_size_pt: Option<f32>,
    color: Option<&str>,
    underline: Option<bool>,
    alignment: Option<&str>,
    spacing_before_pt: Option<f64>,
    spacing_after_pt: Option<f64>,
    line_spacing: Option<f64>,
    border_color: Option<&str>,
    numbering_id: Option<usize>,
) -> Result<(), Diagnostic> {
    let root = &mut doc.root;
    let style_idx = match root {
        XmlNode::Element { children, .. } => children.iter().position(|n| {
            node_local(n) == Some("style") && node_attr(n, "w:styleId") == Some(style_id)
        }),
        _ => None,
    };
    let idx = match style_idx {
        Some(i) => i,
        None => {
            let node = mk(
                "w:style",
                &[
                    ("w:type", style_type.unwrap_or("paragraph").to_string()),
                    ("w:styleId", style_id.to_string()),
                ],
                vec![mk(
                    "w:name",
                    &[("w:val", name.unwrap_or(style_id).to_string())],
                    vec![],
                )],
            );
            if let XmlNode::Element { children, .. } = root {
                children.push(node);
                children.len() - 1
            } else {
                return Err(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    "bad styles root",
                ));
            }
        }
    };
    let style = match root {
        XmlNode::Element { children, .. } => &mut children[idx],
        _ => {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "bad styles root",
            ))
        }
    };
    if let Some(n) = name {
        style_set_child(
            style,
            "name",
            mk("w:name", &[("w:val", n.to_string())], vec![]),
        );
    }
    if let Some(b) = based_on {
        style_set_child(
            style,
            "basedOn",
            mk("w:basedOn", &[("w:val", b.to_string())], vec![]),
        );
    }
    // C1 (audit §10.5): the style's rPr/pPr are created (when absent) at their
    // CT_Style schema position — pPr BEFORE rPr — and their children are
    // slotted at their CT_RPr / CT_PPr schema position.  The pre-C1 route
    // appended rPr then pPr at the END (pPr after rPr = schema-invalid) and
    // appended each run/paragraph child in write order.
    {
        let Some(rpr) = style_ensure_child(style, "rPr") else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "bad style element — cannot carry w:rPr",
            ));
        };
        if let Some(v) = bold {
            rpr_set_child(
                rpr,
                "b",
                mk(
                    "w:b",
                    &[("w:val", if v { "1" } else { "0" }.to_string())],
                    vec![],
                ),
            );
        }
        if let Some(v) = italic {
            rpr_set_child(
                rpr,
                "i",
                mk(
                    "w:i",
                    &[("w:val", if v { "1" } else { "0" }.to_string())],
                    vec![],
                ),
            );
        }
        if let Some(v) = underline {
            rpr_set_child(
                rpr,
                "u",
                mk(
                    "w:u",
                    &[("w:val", if v { "single" } else { "none" }.to_string())],
                    vec![],
                ),
            );
        }
        if let Some(font) = font_name {
            rpr_set_child(
                rpr,
                "rFonts",
                mk(
                    "w:rFonts",
                    &[("w:ascii", font.to_string()), ("w:hAnsi", font.to_string())],
                    vec![],
                ),
            );
        }
        if let Some(size) = font_size_pt {
            rpr_set_child(
                rpr,
                "sz",
                mk("w:sz", &[("w:val", half_points(size).to_string())], vec![]),
            );
        }
        if let Some(c) = color {
            rpr_set_child(
                rpr,
                "color",
                mk("w:color", &[("w:val", c.to_string())], vec![]),
            );
        }
    }
    {
        let Some(ppr) = style_ensure_child(style, "pPr") else {
            return Err(Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                "bad style element — cannot carry w:pPr",
            ));
        };
        if let Some(a) = alignment {
            ppr_set_child(ppr, "jc", mk("w:jc", &[("w:val", a.to_string())], vec![]));
        }
        if spacing_before_pt.is_some() || spacing_after_pt.is_some() || line_spacing.is_some() {
            let mut attrs: Vec<(&str, String)> = Vec::new();
            if let Some(v) = spacing_before_pt {
                attrs.push(("w:before", twips(v).to_string()));
            }
            if let Some(v) = spacing_after_pt {
                attrs.push(("w:after", twips(v).to_string()));
            }
            if let Some(v) = line_spacing {
                attrs.push(("w:line", ((v * 240.0).round() as i64).to_string()));
                attrs.push(("w:lineRule", "auto".to_string()));
            }
            ppr_set_child(ppr, "spacing", mk("w:spacing", &attrs, vec![]));
        }
        if let Some(c) = border_color {
            let borders = ["top", "bottom", "left", "right"]
                .iter()
                .map(|side| {
                    mk(
                        &format!("w:{side}"),
                        &[
                            ("w:val", "single".to_string()),
                            ("w:sz", "4".to_string()),
                            ("w:space", "1".to_string()),
                            ("w:color", c.to_string()),
                        ],
                        vec![],
                    )
                })
                .collect();
            ppr_set_child(ppr, "pBdr", mk("w:pBdr", &[], borders));
        }
        if let Some(nid) = numbering_id {
            ppr_set_child(
                ppr,
                "numPr",
                mk(
                    "w:numPr",
                    &[],
                    vec![
                        mk("w:ilvl", &[("w:val", "0".to_string())], vec![]),
                        mk("w:numId", &[("w:val", nid.to_string())], vec![]),
                    ],
                ),
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn set_cell_props(
    tc: &mut XmlNode,
    shading: Option<&str>,
    valign: Option<&str>,
    margin_top_pt: Option<f64>,
    margin_bottom_pt: Option<f64>,
    margin_left_pt: Option<f64>,
    margin_right_pt: Option<f64>,
    width_pt: Option<f64>,
) {
    let pr = tc_pr_mut(tc);
    // B2 (workplan 2026-12-30 / §14.5 confirmed item): every child lands at
    // its ECMA-376 CT_TcPr slot via [`tcpr_set_child`] — the pre-B2
    // append-only `upsert_child` emitted WRITE order (shd, vAlign, tcMar,
    // tcW), which is schema-invalid once a later-ranked child exists.
    // Multi-prop sets read back in ECMA order: tcW < shd < tcMar < vAlign.
    if let Some(fill) = shading {
        tcpr_set_child(
            pr,
            "shd",
            mk(
                "w:shd",
                &[
                    ("w:val", "clear".to_string()),
                    ("w:color", "auto".to_string()),
                    ("w:fill", fill.to_string()),
                ],
                vec![],
            ),
        );
    }
    if let Some(v) = valign {
        tcpr_set_child(
            pr,
            "vAlign",
            mk("w:vAlign", &[("w:val", v.to_string())], vec![]),
        );
    }
    if margin_top_pt.is_some()
        || margin_bottom_pt.is_some()
        || margin_left_pt.is_some()
        || margin_right_pt.is_some()
    {
        let mut margins = Vec::new();
        for (name, value) in [
            ("top", margin_top_pt),
            ("bottom", margin_bottom_pt),
            ("left", margin_left_pt),
            ("right", margin_right_pt),
        ] {
            if let Some(v) = value {
                margins.push(mk(
                    &format!("w:{name}"),
                    &[("w:w", twips(v).to_string()), ("w:type", "dxa".to_string())],
                    vec![],
                ));
            }
        }
        tcpr_set_child(pr, "tcMar", mk("w:tcMar", &[], margins));
    }
    if let Some(w) = width_pt {
        tcpr_set_child(
            pr,
            "tcW",
            mk(
                "w:tcW",
                &[("w:w", twips(w).to_string()), ("w:type", "dxa".to_string())],
                vec![],
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// B5 (workplan 2026-12-30): table-level props — the python-docx 1.2.0
// Table.alignment / Table.autofit / Table.table_direction surface.
// ---------------------------------------------------------------------------

/// The `WD_TABLE_ALIGNMENT` XML vocabulary (python-docx 1.2.0, verified live
/// by setting each member and dumping the XML: CENTER→"center",
/// LEFT→"left", RIGHT→"right").  The ST_Jc Strict-only `start`/`end` forms
/// are deliberately NOT in this set — the same choice the B7 ST_TabJc
/// validation made — so an out-of-vocabulary value refuses OOX-E-089 instead
/// of being silently coerced into schema-questionable markup.
const TABLE_JC_VALUES: &[&str] = &["left", "center", "right"];

/// The `table_direction` vocabulary: the `WD_TABLE_DIRECTION` member names
/// (python-docx 1.2.0 `WD_TABLE_DIRECTION.LTR = 0` / `.RTL = 1`).  The wire
/// is the `w:bidiVisual` tri-state bool element: RTL writes the BARE element
/// (`w:val` defaults true — python-docx emits `<w:bidiVisual/>`), LTR writes
/// `<w:bidiVisual w:val="0"/>` — the python-docx `bidiVisual.val = bool(value)`
/// setter wire, verified live.  The python-docx read-back is that bool view
/// (RTL ≡ true, LTR ≡ false, absent ≡ None).
const TABLE_DIRECTION_VALUES: &[&str] = &["ltr", "rtl"];

/// B5: merge the supplied table-level props into the table's `w:tblPr`.
/// Only the supplied fields change (`docx_set_cell_props` merge precedent);
/// every emitted child lands at its ECMA-376 CT_TblPr slot via
/// [`tblpr_set_child`] — the G5 `CT_TBLPR_CHILD_ORDER` router — so a
/// multi-prop write reads back in schema order
/// (`bidiVisual < tblW < jc < tblLayout`, the exact python-docx order).
/// Validation runs BEFORE any mutation (INV-2 atomicity).
fn set_table_props(
    tbl: &mut XmlNode,
    alignment: Option<&str>,
    autofit: Option<bool>,
    table_direction: Option<&str>,
) -> Result<(), Diagnostic> {
    // --- operand validation: honest refusal BEFORE any mutation ---
    if let Some(a) = alignment {
        if !TABLE_JC_VALUES.contains(&a) {
            return Err(Diagnostic::new(
                "OOX-E-089",
                Severity::Error,
                format!(
                    "docx_set_table_props: invalid value '{a}' for 'alignment' — refusing instead of silently coercing (valid: {}; the WD_TABLE_ALIGNMENT XML vocabulary, ST_Jc Strict-only start/end excluded)",
                    TABLE_JC_VALUES.join(", ")
                ),
            ));
        }
    }
    if let Some(d) = table_direction {
        if !TABLE_DIRECTION_VALUES.contains(&d) {
            return Err(Diagnostic::new(
                "OOX-E-089",
                Severity::Error,
                format!(
                    "docx_set_table_props: invalid value '{d}' for 'table_direction' — refusing instead of silently coercing (valid: {}; the WD_TABLE_DIRECTION members)",
                    TABLE_DIRECTION_VALUES.join(", ")
                ),
            ));
        }
    }
    // --- mutation ---
    let pr = tbl_pr_mut(tbl);
    if let Some(a) = alignment {
        tblpr_set_child(pr, "jc", mk("w:jc", &[("w:val", a.to_string())], vec![]));
    }
    if let Some(autofit) = autofit {
        // python-docx `Table.autofit`: true → "autofit", false → "fixed".
        let kind = if autofit { "autofit" } else { "fixed" };
        tblpr_set_child(
            pr,
            "tblLayout",
            mk("w:tblLayout", &[("w:type", kind.to_string())], vec![]),
        );
    }
    if let Some(d) = table_direction {
        // RTL → the bare element (w:val defaults true); LTR → w:val="0" —
        // the B1 tri-state bool wire form, byte-identical to python-docx.
        let node = if d == "rtl" {
            mk("w:bidiVisual", &[], vec![])
        } else {
            mk("w:bidiVisual", &[("w:val", "0".to_string())], vec![])
        };
        tblpr_set_child(pr, "bidiVisual", node);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Wave C1 (audit C10 / ranked finding 5): paragraph-level direct formatting —
// the w:pPr surgery python-docx's ParagraphFormat covers.
// ---------------------------------------------------------------------------

/// ECMA-376 Part 1 §17.3.1.26 CT_PPr child sequence.  C1: emitted children
/// are slotted at their schema position — a wrong order is schema-invalid even
/// when every element is present.  Neighbours this writer does not emit
/// (pStyle, numPr, pBdr, tabs, rPr, sectPr, …) keep their place.
const CT_PPR_CHILD_ORDER: &[&str] = &[
    "pStyle",
    "keepNext",
    "keepLines",
    "pageBreakBefore",
    "framePr",
    "widowControl",
    "numPr",
    "suppressLineNumbers",
    "pBdr",
    "shd",
    "tabs",
    "suppressAutoHyphens",
    "kinsoku",
    "wordWrap",
    "overflowPunct",
    "topLinePunct",
    "autoSpaceDE",
    "autoSpaceDN",
    "bidi",
    "adjustRightInd",
    "snapToGrid",
    "spacing",
    "ind",
    "contextualSpacing",
    "mirrorIndents",
    "suppressOverlap",
    "jc",
    "textDirection",
    "textAlignment",
    "textboxTightWrap",
    "outlineLvl",
    "divId",
    "cnfStyle",
    "rPr",
    "sectPr",
    "pPrChange",
];

fn ppr_rank(local: &str) -> usize {
    CT_PPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Find-or-create the `w:pPr` of a `w:p`.  A created `w:pPr` is inserted as
/// the FIRST child (the CT_P sequence puts pPr before all run/block content);
/// an existing one is returned wherever it sits.
fn p_pr_mut<'a>(p: &'a mut XmlNode) -> Option<&'a mut XmlNode> {
    match p {
        XmlNode::Element { children, .. } => {
            if let Some(pos) = children.iter().position(|n| node_local(n) == Some("pPr")) {
                return Some(&mut children[pos]);
            }
            children.insert(0, empty_el("w:pPr"));
            Some(&mut children[0])
        }
        _ => None,
    }
}

fn ppr_find_child<'a>(ppr: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    match ppr {
        XmlNode::Element { children, .. } => children.iter().find(|n| node_local(n) == Some(local)),
        _ => None,
    }
}

fn ppr_find_child_mut<'a>(ppr: &'a mut XmlNode, local: &str) -> Option<&'a mut XmlNode> {
    match ppr {
        XmlNode::Element { children, .. } => {
            children.iter_mut().find(|n| node_local(n) == Some(local))
        }
        _ => None,
    }
}

fn ppr_remove_child(ppr: &mut XmlNode, local: &str) {
    if let XmlNode::Element { children, .. } = ppr {
        children.retain(|n| node_local(n) != Some(local));
    }
}

/// Remove every child with `local` and insert `node` at its CT_PPr schema
/// position (schema-ordered upsert).
fn ppr_set_child(ppr: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = ppr {
        children.retain(|n| node_local(n) != Some(local));
        let rank = ppr_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| ppr_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// ECMA-376 Part 1 §17.7.4.17 CT_Style child sequence.  C1 (audit §10.5):
/// `set_style_ext` slots `name`/`basedOn`/`pPr`/`rPr` at their schema
/// position — the pre-C1 route appended every child at the END of the style,
/// which is schema-invalid once a later-ranked child (e.g. `rPr` before a
/// freshly appended `pPr`) already existed.
const CT_STYLE_CHILD_ORDER: &[&str] = &[
    "name",
    "aliases",
    "basedOn",
    "next",
    "link",
    "autoRedefine",
    "hidden",
    "uiPriority",
    "semiHidden",
    "unhideWhenUsed",
    "qFormat",
    "locked",
    "personal",
    "personalCompose",
    "personalReply",
    "rsid",
    "pPr",
    "rPr",
    "tblPr",
    "trPr",
    "tcPr",
    "tblStylePr",
];

fn style_rank(local: &str) -> usize {
    CT_STYLE_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Remove every child with `local` and insert `node` at its CT_Style schema
/// position (schema-ordered upsert inside a `w:style`).
fn style_set_child(style: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = style {
        children.retain(|n| node_local(n) != Some(local));
        let rank = style_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| style_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// Find-or-create a child of a `w:style` at its CT_Style schema position.  A
/// created child is inserted before the first existing child that ranks AFTER
/// it (so `pPr` lands before `rPr`, `rPr` before `tblPr`, …); an existing one
/// is returned wherever it sits.
fn style_ensure_child<'a>(style: &'a mut XmlNode, local: &str) -> Option<&'a mut XmlNode> {
    match style {
        XmlNode::Element { children, .. } => {
            if let Some(pos) = children.iter().position(|n| node_local(n) == Some(local)) {
                return Some(&mut children[pos]);
            }
            let rank = style_rank(local);
            let pos = children
                .iter()
                .position(|c| node_local(c).is_some_and(|l| style_rank(l) > rank))
                .unwrap_or(children.len());
            children.insert(pos, empty_el(&format!("w:{local}")));
            Some(&mut children[pos])
        }
        _ => None,
    }
}

/// ECMA-376 Part 1 §17.3.2.29 CT_RPr child sequence (CT_RPrBase + oMath +
/// rPrChange).  C1 (audit §10.5): `set_style_ext` slots its run-property
/// children (`rFonts`/`b`/`i`/`color`/`sz`/`u`) at their schema position —
/// the pre-C1 route appended them in write order (b, i, u, rFonts, sz,
/// color), which is schema-invalid (the sequence requires rFonts < b < i <
/// color < sz < u).  G6 (D4): the single CT_RPr order table for the crate —
/// `span_mut::apply_run_props` (the `set_run_props` route) shares it, so
/// the G6 `highlight`/`vertAlign` inserts and the C1 `set_style_ext` slots
/// can never drift apart.
pub(crate) const CT_RPR_CHILD_ORDER: &[&str] = &[
    "rStyle",
    "rFonts",
    "b",
    "bCs",
    "i",
    "iCs",
    "caps",
    "smallCaps",
    "strike",
    "dstrike",
    "outline",
    "shadow",
    "emboss",
    "imprint",
    "noProof",
    "snapToGrid",
    "vanish",
    "webHidden",
    "color",
    "spacing",
    "w",
    "kern",
    "position",
    "sz",
    "szCs",
    "highlight",
    "u",
    "effect",
    "bdr",
    "shd",
    "fitText",
    "vertAlign",
    "rtl",
    "cs",
    "em",
    "lang",
    "eastAsianLayout",
    "specVanish",
    "oMath",
    "rPrChange",
];

fn rpr_rank(local: &str) -> usize {
    CT_RPR_CHILD_ORDER
        .iter()
        .position(|n| *n == local)
        .unwrap_or(usize::MAX)
}

/// Remove every child with `local` and insert `node` at its CT_RPr schema
/// position (schema-ordered upsert inside a `w:rPr`).
fn rpr_set_child(rpr: &mut XmlNode, local: &str, node: XmlNode) {
    if let XmlNode::Element { children, .. } = rpr {
        children.retain(|n| node_local(n) != Some(local));
        let rank = rpr_rank(local);
        let pos = children
            .iter()
            .position(|c| node_local(c).is_some_and(|l| rpr_rank(l) > rank))
            .unwrap_or(children.len());
        children.insert(pos, node);
    }
}

/// The true local name of an attribute key, normalizing BOTH DOM shapes the
/// codebase holds: `mk()`-created keys split the prefix into `TagName.prefix`
/// (local_name = `"fill"`), while parsed keys keep the whole qname in
/// `local_name` with `prefix: None` (local_name = `"w:fill"`).
fn attr_local(k: &TagName) -> &str {
    match k.local_name.find(':') {
        Some(i) => &k.local_name[i + 1..],
        None => k.local_name.as_str(),
    }
}

/// Read an attribute by LOCAL name (existing parsed elements may carry the
/// `w:` prefix or none at all, depending on the source document).
fn child_attr_by_local<'a>(node: &'a XmlNode, local: &str) -> Option<&'a str> {
    if let XmlNode::Element { attributes, .. } = node {
        attributes
            .iter()
            .find(|(k, _)| attr_local(k) == local)
            .map(|(_, v)| v.as_str())
    } else {
        None
    }
}

/// Remove an attribute by LOCAL name (prefix-agnostic).
fn node_attr_remove(node: &mut XmlNode, local: &str) {
    if let XmlNode::Element { attributes, .. } = node {
        attributes.retain(|k, _| attr_local(k) != local);
    }
}

/// Set an attribute (written with the `w:` prefix), replacing any existing
/// attribute with the same LOCAL name regardless of its prefix — parsed
/// elements may carry the attribute prefixed or not.
fn node_attr_set(node: &mut XmlNode, qname: &str, value: String) {
    let local = qname.rsplit(':').next().unwrap_or(qname);
    node_attr_remove(node, local);
    node_attr_mut(node, qname, value);
}

/// C1: ST_HexColor operand shape — 6-digit hex (RRGGBB) or `auto`.
fn is_hex_color_or_auto(v: &str) -> bool {
    v == "auto" || (v.len() == 6 && v.chars().all(|c| c.is_ascii_hexdigit()))
}

/// B7 (workplan 2026-12-30): the COMPLETE ECMA-376 ST_TabJc (Custom Tab Stop
/// Type) enumeration — the `w:tab/@w:val` domain of `w:tabs/w:tab`.  Full
/// transitional wml.xsd list (verified against datypic /
/// liquid-technologies schema docs / docx4j STTabJc — python-docx's
/// `WD_TAB_ALIGNMENT` XML vocabulary is the same seven values), so the
/// `tab_stops` alignment whitelist validates WITHOUT falsely rejecting any
/// valid value.  The Strict-schema `start`/`end` aliases are NOT part of the
/// transitional enumeration this writer emits.
const ST_TAB_JC_VALUES: &[&str] = &["clear", "left", "center", "right", "decimal", "bar", "num"];

fn is_st_tab_jc(v: &str) -> bool {
    ST_TAB_JC_VALUES.contains(&v)
}

/// The ST_TabJc enumeration rendered for an OOX-E-089 diagnostic message.
fn st_tab_jc_valid_list() -> String {
    ST_TAB_JC_VALUES.join(", ")
}

/// C1 (audit §10.5): the COMPLETE ECMA-376 Part 1 §17.18.78 ST_Shd
/// (Shading Patterns) enumeration — the `w:val` domain of `w:shd`.  This is
/// the full 38-value list from the WordprocessingML schema (wml.xsd), so the
/// `shading_pattern` whitelist validates WITHOUT falsely rejecting any valid
/// value (the deferral's stated concern).  Note the spec's names are the
/// camelCase forms below — `nil`/`clear` (not "none"), `horzStripe`/
/// `vertStripe` (not "darkHorizontal"/"darkVertical"); the MS-DOC `Ipat`
/// names (ipatDkHorizontal → ST_Shd `horzStripe`, …) are a DIFFERENT enum and
/// are NOT valid `w:shd/@w:val` values.
const ST_SHD_PATTERNS: &[&str] = &[
    "nil",
    "clear",
    "solid",
    "horzStripe",
    "vertStripe",
    "reverseDiagStripe",
    "diagStripe",
    "horzCross",
    "diagCross",
    "thinHorzStripe",
    "thinVertStripe",
    "thinReverseDiagStripe",
    "thinDiagStripe",
    "thinHorzCross",
    "thinDiagCross",
    "pct5",
    "pct10",
    "pct12",
    "pct15",
    "pct20",
    "pct25",
    "pct30",
    "pct35",
    "pct37",
    "pct40",
    "pct45",
    "pct50",
    "pct55",
    "pct60",
    "pct62",
    "pct65",
    "pct70",
    "pct75",
    "pct80",
    "pct85",
    "pct87",
    "pct90",
    "pct95",
];

/// Whether `v` is a member of the ST_Shd enumeration (case-sensitive — the
/// schema enumeration values are exact).
fn is_st_shd_pattern(v: &str) -> bool {
    ST_SHD_PATTERNS.contains(&v)
}

/// The ST_Shd enumeration rendered for an OOX-E-089 diagnostic message.
fn st_shd_valid_list() -> String {
    ST_SHD_PATTERNS.join(", ")
}

fn para_props_invalid_diag(field: &str, value: &str, valid: &str) -> Diagnostic {
    Diagnostic::new(
        "OOX-E-089",
        Severity::Error,
        format!(
            "docx_set_para_props: invalid value '{}' for '{}' — refusing instead of silently coercing (valid: {})",
            value, field, valid
        ),
    )
}

/// C1 (audit C10/finding 5): merge the supplied paragraph props into the
/// paragraph's `w:pPr` (created as the first child when absent).  Only the
/// supplied fields change — see [`PatchOp::DocxSetParaProps`] for the full
/// contract.  Validation runs BEFORE any mutation, so a refused op leaves the
/// paragraph untouched (INV-2 atomicity).
#[allow(clippy::too_many_arguments)]
fn set_para_props(
    p: &mut XmlNode,
    alignment: Option<&str>,
    indent_left_pt: Option<f64>,
    indent_right_pt: Option<f64>,
    first_line_pt: Option<f64>,
    hanging_pt: Option<f64>,
    spacing_before_pt: Option<f64>,
    spacing_after_pt: Option<f64>,
    line_spacing: Option<f64>,
    line_rule: Option<&str>,
    keep_next: Option<bool>,
    keep_lines: Option<bool>,
    page_break_before: Option<bool>,
    shading: Option<&str>,
    shading_pattern: Option<&str>,
    shading_color: Option<&str>,
    tab_stops: &[gp_core::patch::TabStop],
) -> Result<(), Diagnostic> {
    // --- operand validation: honest refusal BEFORE any mutation ---
    if let Some(a) = alignment {
        if !matches!(a, "left" | "center" | "right" | "justify") {
            return Err(para_props_invalid_diag(
                "alignment",
                a,
                "left, center, right, justify",
            ));
        }
    }
    if let Some(r) = line_rule {
        if !matches!(r, "auto" | "exact" | "atLeast") {
            return Err(para_props_invalid_diag(
                "line_rule",
                r,
                "auto, exact, atLeast",
            ));
        }
    }
    if first_line_pt.is_some() && hanging_pt.is_some() {
        return Err(para_props_invalid_diag(
            "first_line_pt + hanging_pt",
            "both supplied",
            "exactly one of first_line_pt or hanging_pt (a hanging indent IS a negative first-line indent in Word's model)",
        ));
    }
    if let Some(v) = first_line_pt {
        if v < 0.0 {
            return Err(para_props_invalid_diag(
                "first_line_pt",
                &v.to_string(),
                "a value >= 0 (use hanging_pt for a hanging indent)",
            ));
        }
    }
    if let Some(v) = hanging_pt {
        if v < 0.0 {
            return Err(para_props_invalid_diag(
                "hanging_pt",
                &v.to_string(),
                "a value >= 0 (the magnitude of the hanging indent)",
            ));
        }
    }
    for (field, value) in [("shading", shading), ("shading_color", shading_color)] {
        if let Some(v) = value {
            if !is_hex_color_or_auto(v) {
                return Err(para_props_invalid_diag(
                    field,
                    v,
                    "6-digit hex (RRGGBB) or \"auto\"",
                ));
            }
        }
    }
    // C1 (audit §10.5): shading_pattern is validated against the COMPLETE
    // ST_Shd enumeration (the full 38-value wml.xsd list, so no valid value is
    // falsely rejected) BEFORE any mutation — an invalid pattern refuses with
    // OOX-E-089 (INV-2) rather than passing through into schema-invalid
    // `<w:shd w:val="...">` markup.
    if let Some(v) = shading_pattern {
        if !is_st_shd_pattern(v) {
            return Err(para_props_invalid_diag(
                "shading_pattern",
                v,
                &st_shd_valid_list(),
            ));
        }
    }
    // B7 (workplan 2026-12-30): the tab_stops payload is validated against
    // the COMPLETE ECMA-376 ST_TabJc enumeration (the transitional wml.xsd
    // list — clear/left/center/right/decimal/bar/num) BEFORE any mutation;
    // an unknown alignment or a non-finite position refuses with OOX-E-089
    // (INV-2) rather than passing through into schema-invalid markup.
    for (i, stop) in tab_stops.iter().enumerate() {
        if !stop.pos_pt.is_finite() {
            return Err(para_props_invalid_diag(
                &format!("tab_stops[{i}].pos_pt"),
                &stop.pos_pt.to_string(),
                "a finite stop position in points",
            ));
        }
        let val = stop.alignment.as_deref().unwrap_or("left");
        if !is_st_tab_jc(val) {
            return Err(para_props_invalid_diag(
                &format!("tab_stops[{i}].alignment"),
                val,
                &st_tab_jc_valid_list(),
            ));
        }
    }

    let ppr = p_pr_mut(p).ok_or_else(|| {
        Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "paragraph target is not an element — cannot carry w:pPr",
        )
    })?;

    // Presence elements: Some(true) adds, Some(false) removes, None leaves
    // (python-docx setter semantics).
    for (local, want) in [
        ("keepNext", keep_next),
        ("keepLines", keep_lines),
        ("pageBreakBefore", page_break_before),
    ] {
        match want {
            Some(true) => ppr_set_child(ppr, local, empty_el(&format!("w:{local}"))),
            Some(false) => ppr_remove_child(ppr, local),
            None => {}
        }
    }

    // w:shd — patch the supplied attrs of an existing element, else create
    // (defaults val="clear"/color="auto" only on creation, matching the
    // set_cell_props precedent).
    if shading.is_some() || shading_pattern.is_some() || shading_color.is_some() {
        if let Some(shd) = ppr_find_child_mut(ppr, "shd") {
            if let Some(v) = shading {
                node_attr_set(shd, "w:fill", v.to_string());
            }
            if let Some(v) = shading_pattern {
                node_attr_set(shd, "w:val", v.to_string());
            }
            if let Some(v) = shading_color {
                node_attr_set(shd, "w:color", v.to_string());
            }
        } else {
            let mut attrs: Vec<(&str, String)> = vec![
                ("w:val", shading_pattern.unwrap_or("clear").to_string()),
                ("w:color", shading_color.unwrap_or("auto").to_string()),
            ];
            if let Some(v) = shading {
                attrs.push(("w:fill", v.to_string()));
            }
            ppr_set_child(ppr, "shd", mk("w:shd", &attrs, vec![]));
        }
    }

    // w:spacing — merge the supplied attrs; the line units follow the
    // EFFECTIVE rule (supplied line_rule > existing w:lineRule > auto), so
    // w:line and w:lineRule can never contradict each other.
    if spacing_before_pt.is_some()
        || spacing_after_pt.is_some()
        || line_spacing.is_some()
        || line_rule.is_some()
    {
        let existing_rule = ppr_find_child(ppr, "spacing")
            .and_then(|s| child_attr_by_local(s, "lineRule"))
            .map(str::to_string);
        let rule = line_rule
            .map(str::to_string)
            .or(existing_rule)
            .unwrap_or_else(|| "auto".to_string());
        if let Some(spacing) = ppr_find_child_mut(ppr, "spacing") {
            if let Some(v) = spacing_before_pt {
                node_attr_set(spacing, "w:before", twips(v).to_string());
            }
            if let Some(v) = spacing_after_pt {
                node_attr_set(spacing, "w:after", twips(v).to_string());
            }
            if let Some(r) = line_rule {
                node_attr_set(spacing, "w:lineRule", r.to_string());
            }
            if let Some(v) = line_spacing {
                let line_val = match rule.as_str() {
                    "exact" | "atLeast" => twips(v),
                    _ => (v * 240.0).round() as i64,
                };
                node_attr_set(spacing, "w:line", line_val.to_string());
            }
        } else {
            let mut attrs: Vec<(&str, String)> = Vec::new();
            if let Some(v) = spacing_before_pt {
                attrs.push(("w:before", twips(v).to_string()));
            }
            if let Some(v) = spacing_after_pt {
                attrs.push(("w:after", twips(v).to_string()));
            }
            if let Some(v) = line_spacing {
                let line_val = match rule.as_str() {
                    "exact" | "atLeast" => twips(v),
                    _ => (v * 240.0).round() as i64,
                };
                attrs.push(("w:line", line_val.to_string()));
                attrs.push(("w:lineRule", rule.clone()));
            } else if let Some(r) = line_rule {
                attrs.push(("w:lineRule", r.to_string()));
            }
            ppr_set_child(ppr, "spacing", mk("w:spacing", &attrs, vec![]));
        }
    }

    // w:ind — merge the supplied attrs.  firstLine/hanging are mutually
    // exclusive (Word's model): writing one REMOVES the other — from this op
    // and from the existing element — so the paragraph never carries a
    // contradictory pair.
    if indent_left_pt.is_some()
        || indent_right_pt.is_some()
        || first_line_pt.is_some()
        || hanging_pt.is_some()
    {
        if let Some(ind) = ppr_find_child_mut(ppr, "ind") {
            if let Some(v) = indent_left_pt {
                node_attr_set(ind, "w:left", twips(v).to_string());
            }
            if let Some(v) = indent_right_pt {
                node_attr_set(ind, "w:right", twips(v).to_string());
            }
            if let Some(v) = first_line_pt {
                node_attr_remove(ind, "hanging");
                node_attr_set(ind, "w:firstLine", twips(v).to_string());
            }
            if let Some(v) = hanging_pt {
                node_attr_remove(ind, "firstLine");
                node_attr_set(ind, "w:hanging", twips(v).to_string());
            }
        } else {
            let mut attrs: Vec<(&str, String)> = Vec::new();
            if let Some(v) = indent_left_pt {
                attrs.push(("w:left", twips(v).to_string()));
            }
            if let Some(v) = indent_right_pt {
                attrs.push(("w:right", twips(v).to_string()));
            }
            if let Some(v) = first_line_pt {
                attrs.push(("w:firstLine", twips(v).to_string()));
            }
            if let Some(v) = hanging_pt {
                attrs.push(("w:hanging", twips(v).to_string()));
            }
            ppr_set_child(ppr, "ind", mk("w:ind", &attrs, vec![]));
        }
    }

    // w:jc — single-valued element, schema-ordered upsert.  "justify" is the
    // wire name; ECMA-376/python-docx emit `w:val="both"` for it.
    if let Some(a) = alignment {
        let val = if a == "justify" { "both" } else { a };
        ppr_set_child(ppr, "jc", mk("w:jc", &[("w:val", val.to_string())], vec![]));
    }

    // B7 (workplan 2026-12-30): custom tab stops — the python-docx 1.2.0
    // `ParagraphFormat.tab_stops` surface.  One `<w:tabs>` element carrying
    // one `<w:tab w:val w:pos/>` per stop, slotted at its ECMA-376 CT_PPr
    // position (`tabs` sits between `shd` and `suppressAutoHyphens`) via the
    // shared [`ppr_set_child`].  SET-VALUED semantics (the runs-payload
    // precedent): a non-empty list REPLACES the paragraph's whole `w:tabs`
    // element with exactly the supplied stops; an empty/absent field leaves
    // any existing `w:tabs` untouched.  `pos_pt` is POINTS (×20 → twips, the
    // op's `*_pt` convention); the `alignment` default is "left" — the
    // python-docx `WD_TAB_ALIGNMENT.LEFT` default when a stop is added
    // without an explicit alignment.
    if !tab_stops.is_empty() {
        let mut stops = Vec::new();
        for stop in tab_stops {
            stops.push(mk(
                "w:tab",
                &[
                    (
                        "w:val",
                        stop.alignment.clone().unwrap_or_else(|| "left".to_string()),
                    ),
                    ("w:pos", twips(stop.pos_pt).to_string()),
                ],
                vec![],
            ));
        }
        ppr_set_child(ppr, "tabs", mk("w:tabs", &[], stops));
    }

    Ok(())
}

fn ensure_note_part(
    parts: &mut BTreeMap<String, XmlDocument>,
    part_uri: &str,
    root_local: &str,
) -> i64 {
    let item = if root_local == "endnotes" {
        "endnote"
    } else {
        "footnote"
    };
    if let Some(doc) = parts.get(part_uri) {
        let mut max_id = 0i64;
        fn scan(n: &XmlNode, local: &str, max_id: &mut i64) {
            if node_local(n) == Some(local) {
                if let Some(id) = node_attr(n, "w:id").and_then(|v| v.parse::<i64>().ok()) {
                    *max_id = (*max_id).max(id);
                }
            }
            if let XmlNode::Element { children, .. } = n {
                for c in children {
                    scan(c, local, max_id);
                }
            }
        }
        scan(&doc.root, item, &mut max_id);
        return max_id + 1;
    }
    let xml = format!(
        r#"{XML_PROLOG}<w:{root_local} xmlns:w="{W_NS_URI}">
<w:{item} w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:{item}>
<w:{item} w:type="continuationSeparator" w:id="0"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:{item}>
</w:{root_local}>"#
    );
    if let Ok(doc) = parse_xml(xml.as_bytes()) {
        parts.insert(part_uri.to_string(), doc);
    }
    1
}

fn append_note(doc: &mut XmlDocument, note_id: i64, content: &str) {
    let item = match node_local(&doc.root) {
        Some("endnotes") => "endnote",
        _ => "footnote",
    };
    if let XmlNode::Element { children, .. } = &mut doc.root {
        children.push(mk(
            &format!("w:{item}"),
            &[("w:id", note_id.to_string())],
            vec![build_paragraph(content, None, None)],
        ));
    }
}

fn build_note_ref(ref_local: &str, note_id: i64) -> XmlNode {
    let style = if ref_local == "endnoteReference" {
        "EndnoteReference"
    } else {
        "FootnoteReference"
    };
    mk(
        "w:r",
        &[],
        vec![
            mk(
                "w:rPr",
                &[],
                vec![mk("w:rStyle", &[("w:val", style.to_string())], vec![])],
            ),
            mk(
                &format!("w:{ref_local}"),
                &[("w:id", note_id.to_string())],
                vec![],
            ),
        ],
    )
}

fn ensure_comments_part(
    parts: &mut BTreeMap<String, XmlDocument>,
    ctx: &mut RouteCtx,
    part_uri: &str,
) {
    if parts.contains_key(part_uri) {
        return;
    }
    let xml = format!(r#"{XML_PROLOG}<w:comments xmlns:w="{W_NS_URI}"></w:comments>"#);
    if let Ok(doc) = parse_xml(xml.as_bytes()) {
        parts.insert(part_uri.to_string(), doc);
    }
    ctx.rels.push(RelsAddition {
        source_uri: "word/document.xml".to_string(),
        id: "rIdComments".to_string(),
        rel_type: "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments"
            .to_string(),
        target: "comments.xml".to_string(),
        target_mode: None,
    });
    ctx.ct.overrides.push((
        "/word/comments.xml".to_string(),
        new_part_content_type("word/comments.xml"),
    ));
    ctx.track_changed(part_uri);
}

fn comment_id_from(comment: &ElementId) -> i64 {
    let s = comment.as_str();
    s.rsplit(':')
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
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

/// A1: true when `word/comments.xml` carries a comment with this numeric id
/// (the reply-target existence check — replying to an unknown comment is a
/// refusal, not a fabricated structure).
fn comment_exists(doc: &XmlDocument, id: i64) -> bool {
    if let XmlNode::Element { children, .. } = &doc.root {
        return children.iter().any(|c| {
            node_local(c) == Some("comment")
                && node_attr(c, "w:id").and_then(|v| v.parse::<i64>().ok()) == Some(id)
        });
    }
    false
}

/// Wave A4: append a standalone (non-reply) `<w:comment>` to a parsed
/// `word/comments.xml` DOM and return its numeric id (max existing + 1 —
/// the same id scheme as [`append_comment`]).  B4 (workplan 2026-12-30):
/// the date rides the `docx_add_comment` `date` field when supplied
/// (ISO-8601 ST_DateTime, validated by the route); `None` keeps the
/// documented deterministic default — the pre-B4 fixed value — so output
/// stays byte-reproducible without a real clock.  The reply route keeps
/// its fixed date.
fn append_plain_comment(
    doc: &mut XmlDocument,
    text: &str,
    author: Option<&str>,
    initials: Option<&str>,
    date: Option<&str>,
    runs: Option<&[gp_core::patch::RichRun]>,
) -> i64 {
    let mut max_id = -1i64;
    if let XmlNode::Element { children, .. } = &doc.root {
        for c in children {
            if node_local(c) == Some("comment") {
                if let Some(id) = node_attr(c, "w:id").and_then(|v| v.parse::<i64>().ok()) {
                    max_id = max_id.max(id);
                }
            }
        }
    }
    let new_id = max_id + 1;
    if let XmlNode::Element { children, .. } = &mut doc.root {
        // Attribute values are serialized verbatim (xml.rs doctrine) — escape.
        children.push(mk(
            "w:comment",
            &[
                ("w:id", new_id.to_string()),
                ("w:author", escape_xml_attr(author.unwrap_or("stichos"))),
                ("w:date", date.unwrap_or("2026-01-01T00:00:00Z").to_string()),
                ("w:initials", escape_xml_attr(initials.unwrap_or("ST"))),
            ],
            // B8: a non-empty `runs` payload REPLACES `text` (the
            // set_table_cell precedence rule) — the comment paragraph is
            // rebuilt one `w:r` per run; `text` stays the plain fallback.
            vec![build_paragraph(text, None, runs)],
        ));
    }
    new_id
}

fn append_comment(doc: &mut XmlDocument, parent_id: i64, content: &str, author: &str) -> i64 {
    let mut max_id = -1i64;
    if let XmlNode::Element { children, .. } = &doc.root {
        for c in children {
            if node_local(c) == Some("comment") {
                if let Some(id) = node_attr(c, "w:id").and_then(|v| v.parse::<i64>().ok()) {
                    max_id = max_id.max(id);
                }
            }
        }
    }
    let new_id = max_id + 1;
    if let XmlNode::Element { children, .. } = &mut doc.root {
        children.push(mk(
            "w:comment",
            &[
                ("w:id", new_id.to_string()),
                ("w:author", author.to_string()),
                ("w:date", "2026-01-01T00:00:00Z".to_string()),
                ("w:initials", "ST".to_string()),
            ],
            vec![build_paragraph(
                &format!("[reply to {parent_id}] {content}"),
                None,
                None,
            )],
        ));
    }
    new_id
}

fn ensure_comments_extended(
    parts: &mut BTreeMap<String, XmlDocument>,
    ctx: &mut RouteCtx,
    parent_id: i64,
    reply_id: i64,
) -> Result<(), Diagnostic> {
    let part_uri = "word/commentsExtended.xml";
    if !parts.contains_key(part_uri) {
        let xml = format!(
            r#"{XML_PROLOG}<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"></w15:commentsEx>"#
        );
        let doc = parse_xml(xml.as_bytes()).map_err(|e| {
            Diagnostic::new(
                "OOX-E-002",
                Severity::Error,
                format!(
                    "failed to build commentsExtended: {}",
                    e.first().map(|d| d.message.as_str()).unwrap_or("")
                ),
            )
        })?;
        parts.insert(part_uri.to_string(), doc);
        ctx.rels.push(RelsAddition {
            source_uri: "word/comments.xml".to_string(),
            id: "rIdCommentsExt".to_string(),
            rel_type: "http://schemas.microsoft.com/office/2011/relationships/commentsExtended"
                .to_string(),
            target: "commentsExtended.xml".to_string(),
            target_mode: None,
        });
        ctx.ct.overrides.push((
            "/word/commentsExtended.xml".to_string(),
            new_part_content_type("word/commentsExtended.xml"),
        ));
        ctx.track_changed(part_uri);
    }
    let doc = parts.get_mut(part_uri).ok_or_else(|| {
        Diagnostic::new("OOX-E-002", Severity::Error, "commentsExtended.xml missing")
    })?;
    let has = |id: i64, doc: &XmlDocument| -> bool {
        if let XmlNode::Element { children, .. } = &doc.root {
            children.iter().any(|c| {
                node_local(c) == Some("commentEx")
                    && node_attr(c, "w15:paraId") == Some(id.to_string().as_str())
            })
        } else {
            false
        }
    };
    let need_parent = !has(parent_id, doc);
    let need_reply = reply_id != parent_id && !has(reply_id, doc);
    if let XmlNode::Element { children, .. } = &mut doc.root {
        if need_parent {
            children.push(mk(
                "w15:commentEx",
                &[
                    ("w15:paraId", parent_id.to_string()),
                    ("w15:done", "0".to_string()),
                ],
                vec![],
            ));
        }
        if need_reply {
            children.push(mk(
                "w15:commentEx",
                &[
                    ("w15:paraId", reply_id.to_string()),
                    ("w15:paraIdParent", parent_id.to_string()),
                    ("w15:done", "0".to_string()),
                ],
                vec![],
            ));
        }
    }
    Ok(())
}

fn set_comment_done(doc: &mut XmlDocument, id: i64, resolved: bool) {
    if let XmlNode::Element { children, .. } = &mut doc.root {
        for c in children.iter_mut() {
            if node_local(c) == Some("commentEx")
                && node_attr(c, "w15:paraId") == Some(id.to_string().as_str())
            {
                node_attr_mut(c, "w15:done", if resolved { "1" } else { "0" }.to_string());
            }
        }
    }
}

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
            // G5/D4: `old` is now validated for EQUALITY against the target's
            // current text — the fixture run reads "Hello World".
            old: "Hello World".to_string(),
            new: "Goodbye".to_string(),
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);

        let mut parts = writer.parse_document_parts().expect("parse parts");
        assert!(parts.contains_key("word/document.xml"));

        let (mutations, _) = writer.route_ops(&mut parts).expect("route ops");
        assert!(mutations.contains_key("word/document.xml"));
    }

    // ------------------------------------------------------------------
    // G5 (Wave G) — D3: docx_add_table{style} + assign_style→tblStyle;
    // D4: docx_set_table_cell{runs} + replace_text `old` validation;
    // Wave-G defect: the central text-carrier guard (no raw-text injection).
    // ------------------------------------------------------------------

    /// Anchor paragraph + a 1×2 table whose first cell carries a `w:tcPr`
    /// (the runs-set must PRESERVE it) — the table-op fixture.
    const G5_TABLE_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>CellOne</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>CellTwo</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl>"#,
    );

    #[test]
    fn test_add_table_style_writes_tbl_style() {
        // G5/D3: docx_add_table{style} writes <w:tblStyle w:val="…"/> — the
        // python-docx table.style= wire form — LEADING the table's tblPr
        // (CT_TblPrBase child order puts w:tblStyle first).
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 1,
            cols: 1,
            data: None,
            style: Some("TableGrid".to_string()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        let pos = xml
            .find("<w:tblStyle w:val=\"TableGrid\"/>")
            .expect("add_table{style} must write a tblStyle");
        // The style must sit directly inside a tblPr, leading it.
        let pr_open = xml[..pos]
            .rfind("<w:tblPr>")
            .expect("tblStyle inside a tblPr");
        assert_eq!(
            &xml[pr_open + "<w:tblPr>".len()..pos],
            "",
            "tblStyle must LEAD the tblPr (CT_TblPr order): {xml}"
        );
    }

    #[test]
    fn test_add_table_without_style_has_no_tbl_style() {
        // The negative control: style: None leaves the tblPr untouched.
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::DocxAddTable {
            anchor: ElementId::from_str("para:0"),
            rows: 1,
            cols: 1,
            data: None,
            style: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("w:tblStyle"),
            "style: None must not write a tblStyle: {xml}"
        );
    }

    #[test]
    fn test_assign_style_on_table_routes_to_tbl_style() {
        // G5/D3: assign_style on a TABLE target writes <w:tblStyle> into the
        // table's tblPr (schema-ordered upsert — the existing tblW survives,
        // ranked after the style).
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::AssignStyle {
            elem: ElementId::from_str("table:0"),
            style_id: "Quote".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains("<w:tblStyle w:val=\"Quote\"/>"),
            "assign_style on a table must write tblStyle: {xml}"
        );
        // Schema order: tblStyle leads, tblW follows.
        let style_pos = xml.find("<w:tblStyle").expect("tblStyle");
        let tblw_pos = xml.find("<w:tblW").expect("tblW survives");
        assert!(
            style_pos < tblw_pos,
            "tblStyle must rank before tblW in the tblPr: {xml}"
        );
    }

    #[test]
    fn test_assign_style_on_paragraph_still_uses_p_style() {
        // The fall-through is unchanged: a paragraph target keeps the
        // SetStyleAttr span path (w:pPr/w:pStyle) — no tblStyle anywhere.
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::AssignStyle {
            elem: ElementId::from_str("para:0"),
            style_id: "Quote".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains("<w:pStyle w:val=\"Quote\"/>"),
            "paragraph assign_style must keep the pStyle path: {xml}"
        );
        assert!(
            !xml.contains("w:tblStyle"),
            "a paragraph target must never write tblStyle: {xml}"
        );
    }

    #[test]
    fn test_set_table_cell_runs_writes_rich_runs() {
        // G5/D4: a non-empty `runs` payload REPLACES `content` — the cell
        // keeps its tcPr and the paragraph is rebuilt with the rich runs.
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::DocxSetTableCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
            content: "ignored".to_string(),
            runs: Some(vec![
                gp_core::patch::RichRun {
                    text: "Bold".to_string(),
                    bold: true,
                    ..Default::default()
                },
                gp_core::patch::RichRun {
                    text: " Plain".to_string(),
                    ..Default::default()
                },
            ]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(xml.contains(">Bold<"), "run text must land: {xml}");
        assert!(xml.contains("> Plain<"), "second run must land: {xml}");
        assert!(xml.contains("<w:b/>"), "bold run prop must land: {xml}");
        assert!(
            !xml.contains("CellOne") && !xml.contains(">ignored<"),
            "the runs payload replaces the old cell text: {xml}"
        );
        assert!(
            xml.contains("<w:tcW w:type=\"dxa\" w:w=\"2000\"/>"),
            "the cell's tcPr must survive the rewrite: {xml}"
        );
        // The sibling cell is untouched.
        assert!(xml.contains("CellTwo"), "sibling cell must survive: {xml}");
    }

    #[test]
    fn test_set_table_cell_empty_runs_refuses() {
        // G5/D4: an EMPTY `runs` list is a payload error — honest OOX-E-101
        // refusal, never a silent fallback to `content`.
        let pkg = make_docx_with_body(G5_TABLE_BODY);
        let op = PatchOp::DocxSetTableCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
            content: "fallback".to_string(),
            runs: Some(vec![]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-101" && d.severity == Severity::Error),
            "empty runs must refuse OOX-E-101, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains("CellOne") && !xml.contains("fallback"),
            "the refusal must not mutate the cell: {xml}"
        );
    }

    #[test]
    fn test_replace_text_old_mismatch_refuses() {
        // G5/D4: a non-empty `old` that does not EQUAL the target's current
        // text refuses GP-E-013 (naming id + expected + actual) and mutates
        // nothing — the pre-G5 route ignored `old` and destroyed the text.
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let op = PatchOp::ReplaceText {
            elem: elem_id,
            old: "Hello".to_string(), // typo — the actual text is "Hello World"
            new: "Goodbye".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        let diag = result
            .diagnostics
            .iter()
            .find(|d| d.code == "GP-E-013")
            .expect("a mismatched old must refuse GP-E-013");
        assert_eq!(diag.severity, Severity::Error);
        assert!(
            diag.message.contains("Hello World"),
            "the diagnostic must name the actual text: {}",
            diag.message
        );
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains(">Hello World<") && !xml.contains("Goodbye"),
            "a refused replace must not mutate the run: {xml}"
        );
    }

    #[test]
    fn test_replace_text_matching_old_applies() {
        // The matching half: `old` equal to the current text applies.
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let op = PatchOp::ReplaceText {
            elem: elem_id,
            old: "Hello World".to_string(),
            new: "Goodbye".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(xml.contains(">Goodbye<"), "matching old must apply: {xml}");
        assert!(!xml.contains("Hello World"), "old text must be gone: {xml}");
    }

    #[test]
    fn test_replace_text_empty_old_sets_unconditionally() {
        // The documented unconditional-set form: empty `old` skips validation
        // (the revision writer's diff-to-ops and the corpus sweeps rely on it).
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let op = PatchOp::ReplaceText {
            elem: elem_id,
            old: String::new(),
            new: "Unconditional".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains(">Unconditional<"),
            "empty old must set unconditionally: {xml}"
        );
    }

    #[test]
    fn test_replace_text_carrierless_target_refuses_no_raw_injection() {
        // Wave-G defect (central guard): a resolved target WITHOUT a text
        // carrier — a `w:commentRangeStart` matched by its physical w:id —
        // refuses OOX-E-100 instead of injecting a raw text child
        // (<w:commentRangeStart>text</w:commentRangeStart> is schema-invalid
        // and invisible to reader round-trips).  Empty `old` (validation
        // skipped) so the CENTRAL guard in apply_element_text is what fires.
        let pkg = make_docx_with_body(
            r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p><w:commentRangeStart w:id="crs-1"/><w:commentRangeEnd w:id="crs-1"/>"#,
        );
        let op = PatchOp::ReplaceText {
            elem: ElementId::from_str("crs-1"),
            new: "CORRUPT".to_string(),
            old: String::new(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-100" && d.severity == Severity::Error),
            "a carrier-less target must refuse OOX-E-100, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("CORRUPT"),
            "the refusal must inject no raw text: {xml}"
        );
    }

    #[test]
    fn test_replace_text_empty_paragraph_still_creates_run() {
        // Positive control for the carrier guard: an EMPTY w:p keeps the
        // run-creation branch — setting its text must still work (the guard
        // removes only the raw-text-injection fallback).
        let pkg = make_docx_with_body(r#"<w:p w:id="ep-1"/><w:p><w:r><w:t>tail</w:t></w:r></w:p>"#);
        let op = PatchOp::ReplaceText {
            elem: ElementId::from_str("ep-1"),
            old: String::new(),
            new: "Fresh".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains(">Fresh<"),
            "an empty paragraph must still accept a text set: {xml}"
        );
        assert!(
            xml.contains("tail"),
            "sibling paragraph must survive: {xml}"
        );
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
            ..Default::default()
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
    fn test_set_run_props_g6_write_roundtrip() {
        // G6 (D4): the four Wave-G groups land in the output rPr with the
        // schema-ordered elements (strike < highlight < vertAlign; the
        // child-order mechanics themselves are pinned in span_mut's unit
        // tests — this pins the writer-level wire shape).
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let props = RunProperties {
            bold: true,
            italic: false,
            font_name: None,
            font_size_pt: Some(14.0),
            strike: true,
            highlight: Some("yellow".to_string()),
            vert_align: Some("superscript".to_string()),
            small_caps: true,
            ..Default::default()
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: elem_id.clone(),
            props,
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);
        let result = writer.write().expect("write");
        assert!(
            result
                .diagnostics
                .iter()
                .all(|d| d.severity != gp_core::diagnostics::Severity::Error),
            "{:?}",
            result.diagnostics
        );
        let out = read_document_xml(&result.output);
        assert!(out.contains("<w:smallCaps/>"), "{out}");
        assert!(out.contains("<w:strike/>"), "{out}");
        assert!(out.contains("w:val=\"yellow\""), "{out}");
        assert!(out.contains("w:val=\"superscript\""), "{out}");
        // schema order within the rPr: smallCaps < strike < sz < highlight < vertAlign
        let rpr = &out[out.find("<w:rPr>").expect("rPr")..];
        let pos_small = rpr.find("<w:smallCaps/>").expect("smallCaps");
        let pos_strike = rpr.find("<w:strike/>").expect("strike");
        let pos_hl = rpr.find("<w:highlight").expect("highlight");
        let pos_va = rpr.find("<w:vertAlign").expect("vertAlign");
        assert!(
            pos_small < pos_strike && pos_strike < pos_hl && pos_hl < pos_va,
            "rPr children must follow the CT_RPr order: {rpr}"
        );
    }

    #[test]
    fn test_set_run_props_g6_malformed_refused() {
        // G6 (D4): an unknown highlight color refuses OOX-E-102 (Error
        // severity — the executor turns that into accepted=false) instead
        // of writing a schema-invalid w:val.
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let props = RunProperties {
            highlight: Some("puce".to_string()),
            ..Default::default()
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: elem_id.clone(),
            props,
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);
        let result = writer
            .write()
            .expect("write completes (refusal is a diagnostic)");
        let refusal = result
            .diagnostics
            .iter()
            .find(|d| d.code == "OOX-E-102")
            .expect("OOX-E-102 refusal");
        assert_eq!(refusal.severity, gp_core::diagnostics::Severity::Error);
        let out = read_document_xml(&result.output);
        assert!(
            !out.contains("puce"),
            "the malformed value must not be written: {out}"
        );
    }

    #[test]
    fn test_set_run_props_b1_write_roundtrip() {
        // B1 (workplan 2026-12-30): the tri-state/value B1 fields land in
        // the output rPr with the python-docx wire forms (Some(true) bare
        // element, Some(false) val="0", underline/color w:val) and their
        // CT_RPr schema slots (color < sz < u).
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        let props = RunProperties {
            underline: Some("double".into()),
            color: Some("e2483a".into()),
            caps: Some(true),
            vanish: Some(false),
            web_hidden: Some(true),
            emboss: Some(false),
            ..Default::default()
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: elem_id.clone(),
            props,
        }];
        let writer = DocxPatchWriter::new(&pkg, ops);
        let result = writer.write().expect("write");
        assert!(
            result
                .diagnostics
                .iter()
                .all(|d| d.severity != gp_core::diagnostics::Severity::Error),
            "{:?}",
            result.diagnostics
        );
        let out = read_document_xml(&result.output);
        assert!(out.contains("<w:u w:val=\"double\"/>"), "{out}");
        assert!(out.contains("<w:color w:val=\"E2483A\"/>"), "{out}");
        assert!(out.contains("<w:caps/>"), "{out}");
        assert!(out.contains("<w:vanish w:val=\"0\"/>"), "{out}");
        assert!(out.contains("<w:webHidden/>"), "{out}");
        assert!(out.contains("<w:emboss w:val=\"0\"/>"), "{out}");
        // schema order within the rPr: webHidden < color < u
        let rpr = &out[out.find("<w:rPr>").expect("rPr")..];
        let pos_color = rpr.find("<w:color").expect("color");
        let pos_u = rpr.find("<w:u ").expect("u");
        assert!(
            rpr.find("<w:webHidden/>").expect("webHidden") < pos_color && pos_color < pos_u,
            "rPr children must follow the CT_RPr order: {rpr}"
        );
    }

    #[test]
    fn test_set_run_props_b1_malformed_refused() {
        // B1: an unknown underline value (outside the python-docx
        // WD_UNDERLINE vocabulary) and a non-RRGGBB color both refuse
        // OOX-E-102 — never a schema-invalid w:val, never a silent drop.
        let elem_id = ElementId::content_anchored("run", &["paragraph:0", "run:0"], "test");
        let pkg = make_minimal_docx_with_p_id(elem_id.as_str());
        for props in [
            RunProperties {
                underline: Some("superduper".into()),
                ..Default::default()
            },
            RunProperties {
                underline: Some("wavyDoubleHeavy".into()),
                ..Default::default()
            },
            RunProperties {
                color: Some("#E2483A".into()),
                ..Default::default()
            },
        ] {
            let ops = vec![PatchOp::SetRunProps {
                elem: elem_id.clone(),
                props,
            }];
            let writer = DocxPatchWriter::new(&pkg, ops);
            let result = writer
                .write()
                .expect("write completes (refusal is a diagnostic)");
            let refusal = result
                .diagnostics
                .iter()
                .find(|d| d.code == "OOX-E-102")
                .unwrap_or_else(|| panic!("OOX-E-102 refusal: {:?}", result.diagnostics));
            assert_eq!(refusal.severity, gp_core::diagnostics::Severity::Error);
            let out = read_document_xml(&result.output);
            assert!(
                !out.contains("superduper") && !out.contains("wavyDoubleHeavy"),
                "the malformed underline must not be written: {out}"
            );
            assert!(
                !out.contains("#E2483A"),
                "the malformed color must not be written: {out}"
            );
        }
    }

    /// The local names of an element's DIRECT children (schema-order pin).
    fn child_locals(node: &XmlNode) -> Vec<String> {
        match node {
            XmlNode::Element { children, .. } => children
                .iter()
                .filter_map(|c| node_local(c).map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn find_child<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
        match node {
            XmlNode::Element { children, .. } => {
                children.iter().find(|c| node_local(c) == Some(local))
            }
            _ => None,
        }
    }

    #[test]
    fn test_build_rich_run_schema_order() {
        // G6 follow-up (the C1 defect class, rich-run path): build_rich_run
        // must emit its rPr children in CT_RPR schema order — the pre-fix
        // builder appended them in write order (b, i, u, rFonts, sz, color),
        // schema-invalid (ECMA requires rFonts < b < i < color < sz < u).
        // A rich run carries EVERY mapped property, so the full sequence is
        // asserted against the shared CT_RPR_CHILD_ORDER table.  (There is
        // no "pre-existing rPr" case here: the builder always creates the
        // rPr fresh — the upsert-into-existing-rPr discipline is G6's
        // span_mut route, covered there.)
        let run = gp_core::patch::RichRun {
            text: "All".to_string(),
            bold: true,
            italic: true,
            underline: Some(true),
            font_name: Some("Inter".to_string()),
            font_size_pt: Some(14.0),
            color: Some("112233".to_string()),
        };
        let run_el = build_rich_run(&run);
        let rpr = find_child(&run_el, "rPr").expect("rPr present");
        let locals = child_locals(rpr);
        assert_eq!(
            locals,
            vec!["rFonts", "b", "i", "color", "sz", "u"],
            "rPr children must follow the CT_RPR schema order"
        );
        // Belt-and-braces: every adjacent pair is ordered by the SHARED
        // table (a future table edit cannot silently regress this).
        let ranks: Vec<usize> = locals.iter().map(|l| rpr_rank(l)).collect();
        assert!(
            ranks.windows(2).all(|w| w[0] < w[1]),
            "ranks {ranks:?} must be strictly increasing"
        );
        // The properties themselves are unchanged (ordering fix only).
        let run_bytes = run_el.to_bytes();
        let xml = String::from_utf8_lossy(&run_bytes);
        assert!(xml.contains("w:ascii=\"Inter\""), "{xml}");
        assert!(xml.contains("w:val=\"single\""), "{xml}");
        assert!(xml.contains("w:val=\"28\""), "{xml}");
        assert!(xml.contains("w:val=\"112233\""), "{xml}");
    }

    #[test]
    fn test_build_style_element_rpr_schema_order() {
        // G6 follow-up: the legacy `set_style` op's style rPr had the same
        // write-order defect (b, i, rFonts, sz) that C1 fixed for
        // `set_style_ext` — now ordered through the shared table.
        let style = build_style_element(
            "S1",
            "Style One",
            "paragraph",
            None,
            Some(true),
            Some(true),
            Some("Inter"),
            Some(14.0),
        );
        let rpr = find_child(&style, "rPr").expect("rPr present");
        assert_eq!(
            child_locals(rpr),
            vec!["rFonts", "b", "i", "sz"],
            "style rPr children must follow the CT_RPR schema order"
        );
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

    // ------------------------------------------------------------------
    // A9 (audit V10): tracked-revision markup validity. `track_insert`
    // must emit a w:ins carrying the ECMA-376 revision metadata
    // (w:id/w:author/w:date) threaded from the op's author/timestamp
    // fields — not the pre-A9 bare `<w:ins>`. `track_delete` likewise
    // (its w:del wrapper used to hardcode the author and emit a
    // non-ISO-8601 date).
    // ------------------------------------------------------------------

    /// Extract an attribute value from a serialized XML string (test helper).
    fn attr_value(xml: &str, name: &str) -> Option<String> {
        let needle = format!(r#" {}=""#, name);
        let start = xml.find(&needle)? + needle.len();
        let rest = &xml[start..];
        let end = rest.find('"')?;
        Some(rest[..end].to_string())
    }

    /// Assert an ISO-8601 UTC timestamp `YYYY-MM-DDTHH:MM:SSZ` (test helper).
    fn assert_iso8601_utc(date: &str) {
        let digits = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_digit());
        assert_eq!(date.len(), 20, "ISO-8601 UTC length: {date}");
        assert!(digits(&date[..4], 4) && digits(&date[5..7], 2) && digits(&date[8..10], 2));
        assert!(digits(&date[11..13], 2) && digits(&date[14..16], 2) && digits(&date[17..19], 2));
        assert_eq!(
            (
                &date[4..5],
                &date[7..8],
                &date[10..11],
                &date[13..14],
                &date[16..17],
                &date[19..20]
            ),
            ("-", "-", "T", ":", ":", "Z"),
            "ISO-8601 UTC shape: {date}"
        );
    }

    /// First element node (any depth) whose local name matches (test helper).
    fn find_element_named<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
        if let XmlNode::Element { name, children, .. } = node {
            if name.local_name == local {
                return Some(node);
            }
            for child in children {
                if let Some(found) = find_element_named(child, local) {
                    return Some(found);
                }
            }
        }
        None
    }

    /// Attribute value by qualified name from an element node (test helper).
    /// Matches both attribute-key shapes the DOM holds (`w:id` split or unsplit).
    fn node_attr<'a>(node: &'a XmlNode, qname: &str) -> Option<&'a str> {
        if let XmlNode::Element { attributes, .. } = node {
            attributes
                .iter()
                .find(|(k, _)| k.qname() == qname)
                .map(|(_, v)| v.as_str())
        } else {
            None
        }
    }

    #[test]
    fn test_track_insert_element_carries_revision_metadata() {
        let node = create_track_insert_element("paragraph", "alice", "2025-01-01T00:00:00Z");
        let xml = String::from_utf8(node.to_bytes()).expect("utf-8 element");
        assert!(xml.starts_with("<w:ins "), "w:ins element: {xml}");
        // w:id — a generated 16-hex-digit revision id (gen_revision_id convention)
        let id = attr_value(&xml, "w:id").expect("w:id present");
        assert_eq!(id.len(), 16, "revision id must be 16 hex digits: {id}");
        assert!(
            id.chars().all(|c| c.is_ascii_hexdigit()),
            "id must be hex: {id}"
        );
        // w:author — the op's author, verbatim
        assert_eq!(
            attr_value(&xml, "w:author").as_deref(),
            Some("alice"),
            "w:author must equal the op author: {xml}"
        );
        // w:date — the op's timestamp, verbatim
        assert_eq!(
            attr_value(&xml, "w:date").as_deref(),
            Some("2025-01-01T00:00:00Z"),
            "w:date must equal the op timestamp: {xml}"
        );
    }

    #[test]
    fn test_track_insert_element_empty_timestamp_falls_back_to_utc_now() {
        let node = create_track_insert_element("paragraph", "bob", "");
        let xml = String::from_utf8(node.to_bytes()).expect("utf-8 element");
        let date = attr_value(&xml, "w:date").expect("w:date present");
        assert_iso8601_utc(&date);
        assert_eq!(attr_value(&xml, "w:author").as_deref(), Some("bob"));
        assert!(attr_value(&xml, "w:id").is_some());
    }

    #[test]
    fn test_track_insert_op_end_to_end_emits_valid_ins() {
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let ops = vec![PatchOp::TrackInsert {
            anchor: ElementId::from_str("para:0"),
            kind: "paragraph".to_string(),
            author: "alice".to_string(),
            timestamp: "2026-01-02T03:04:05Z".to_string(),
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write succeeds");
        assert!(
            !result
                .diagnostics
                .iter()
                .any(|d| matches!(d.severity, Severity::Error | Severity::Fatal)),
            "unexpected errors: {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(xml.contains("<w:ins "), "w:ins must be emitted: {xml}");
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let ins = find_element_named(&doc.root, "ins").expect("w:ins in output");
        let id = node_attr(ins, "w:id").expect("w:id on the emitted w:ins");
        assert_eq!(id.len(), 16, "revision id: {id}");
        assert_eq!(node_attr(ins, "w:author"), Some("alice"));
        assert_eq!(node_attr(ins, "w:date"), Some("2026-01-02T03:04:05Z"));
    }

    #[test]
    fn test_track_delete_op_end_to_end_emits_valid_del() {
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let ops = vec![PatchOp::TrackDelete {
            elem: ElementId::from_str("para:0"),
            author: "bob".to_string(),
            timestamp: "2026-02-03T04:05:06Z".to_string(),
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write succeeds");
        assert!(
            !result
                .diagnostics
                .iter()
                .any(|d| matches!(d.severity, Severity::Error | Severity::Fatal)),
            "unexpected errors: {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(xml.contains("<w:del "), "w:del must be emitted: {xml}");
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let del = find_element_named(&doc.root, "del").expect("w:del in output");
        let id = node_attr(del, "w:id").expect("w:id on the emitted w:del");
        assert_eq!(id.len(), 16, "revision id: {id}");
        // The op's author — NOT the pre-A9 hardcoded "stichos".
        assert_eq!(node_attr(del, "w:author"), Some("bob"));
        assert_eq!(node_attr(del, "w:date"), Some("2026-02-03T04:05:06Z"));
        // The deleted content survives inside the wrapper.
        assert!(xml.contains("anchor"), "content preserved in w:del: {xml}");
    }

    #[test]
    fn test_track_delete_empty_timestamp_falls_back_to_utc_now() {
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let ops = vec![PatchOp::TrackDelete {
            elem: ElementId::from_str("para:0"),
            author: "carol".to_string(),
            timestamp: String::new(),
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write succeeds");
        let xml = read_document_xml(&result.output);
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let del = find_element_named(&doc.root, "del").expect("w:del in output");
        let date = node_attr(del, "w:date").expect("w:date present");
        assert_iso8601_utc(date);
        assert_eq!(node_attr(del, "w:author"), Some("carol"));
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

    // ------------------------------------------------------------------
    // A7 (audit V8): docx_split_cell genuinely unmerges; an unmerged
    // target is an honest refusal (OOX-E-088), never a silent no-op.
    // ------------------------------------------------------------------

    /// Count `<w:tc>` elements in the given row of a table node.
    fn row_cell_count(tbl: &XmlNode, row: usize) -> usize {
        let children = match tbl {
            XmlNode::Element { children, .. } => children,
            _ => return 0,
        };
        let row_idx = match table_row_indices(children).get(row) {
            Some(i) => *i,
            None => return 0,
        };
        table_cell_indices(&children[row_idx]).len()
    }

    /// Count every `<w:gridSpan>` element anywhere in the subtree.
    fn count_grid_spans(node: &XmlNode) -> usize {
        match node {
            XmlNode::Element { children, .. } => {
                let mut n = if node_local(node) == Some("gridSpan") {
                    1
                } else {
                    0
                };
                for c in children {
                    n += count_grid_spans(c);
                }
                n
            }
            _ => 0,
        }
    }

    /// A minimal docx package whose body is the given XML fragment.
    fn make_docx_with_body(body_xml: &str) -> OpcPackage {
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{}</w:body></w:document>"#,
            body_xml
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

    /// The body shape `merge_cells` writes for a merged 2-col row: ONE tc
    /// whose `w:tcPr` carries `w:gridSpan` (the pre-A7 split lookup missed
    /// it because it scanned the tc's DIRECT children instead).
    const MERGED_ROW_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl>"#,
    );

    /// Same table, but row 0 is NOT merged (the pre-A7 silent-no-op target).
    const UNMERGED_ROW_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl>"#,
    );

    fn read_document_xml(package_bytes: &[u8]) -> String {
        let cursor = std::io::Cursor::new(package_bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("output is a ZIP");
        let mut entry = archive.by_name("word/document.xml").expect("document.xml");
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut buf).expect("read document.xml");
        String::from_utf8(buf).expect("utf-8 document.xml")
    }

    #[test]
    fn test_split_cell_unit_unmerges_span_two() {
        // merge writes gridSpan=2 INSIDE tcPr; split must find it there.
        let mut tbl = build_table(1, 2, None);
        merge_cells(&mut tbl, 0, None, 0, 1).expect("merge");
        assert_eq!(row_cell_count(&tbl, 0), 1, "merge must collapse to one tc");
        assert_eq!(count_grid_spans(&tbl), 1, "merged row carries one gridSpan");
        split_cell(&mut tbl, 0, 0).expect("split of a merged cell");
        assert_eq!(row_cell_count(&tbl, 0), 2, "split must restore one cell");
        assert_eq!(
            count_grid_spans(&tbl),
            0,
            "gridSpan must be gone after full unmerge"
        );
    }

    #[test]
    fn test_split_cell_unit_reduces_span_three() {
        let mut tbl = build_table(1, 3, None);
        merge_cells(&mut tbl, 0, None, 0, 2).expect("merge");
        assert_eq!(row_cell_count(&tbl, 0), 1);
        split_cell(&mut tbl, 0, 0).expect("split of a 3-wide merge");
        // One column per call: span 3 -> 2, one new empty tc inserted.
        assert_eq!(row_cell_count(&tbl, 0), 2);
        let children = match &tbl {
            XmlNode::Element { children, .. } => children,
            _ => unreachable!(),
        };
        let row_idx = table_row_indices(children)[0];
        let cell_idx = table_cell_indices(&children[row_idx])[0];
        match &children[row_idx] {
            XmlNode::Element { children: rc, .. } => {
                assert_eq!(tc_grid_span(&rc[cell_idx]), 2, "span reduced by one");
            }
            _ => unreachable!(),
        }
        // A second split fully unmerges.
        split_cell(&mut tbl, 0, 0).expect("second split");
        assert_eq!(row_cell_count(&tbl, 0), 3);
        assert_eq!(count_grid_spans(&tbl), 0);
    }

    #[test]
    fn test_split_cell_unit_unmerged_refuses() {
        // No gridSpan at all — the pre-A7 route silently returned Ok(()).
        let mut tbl = build_table(1, 2, None);
        let err = split_cell(&mut tbl, 0, 0).expect_err("unmerged cell must refuse");
        assert_eq!(err.code, "OOX-E-088");
        assert_eq!(err.severity, Severity::Error);
        assert_eq!(row_cell_count(&tbl, 0), 2, "refusal must not mutate");

        // An explicit gridSpan=1 is equally unmerged.
        let mut tbl2 = build_table(1, 2, None);
        {
            let children = match &mut tbl2 {
                XmlNode::Element { children, .. } => children,
                _ => unreachable!(),
            };
            let row_idx = table_row_indices(children)[0];
            let cell_idx = table_cell_indices(&children[row_idx])[0];
            if let XmlNode::Element { children: rc, .. } = &mut children[row_idx] {
                let pr = tc_pr_mut(&mut rc[cell_idx]);
                if let XmlNode::Element { children: prc, .. } = pr {
                    prc.push(mk("w:gridSpan", &[("w:val", "1".to_string())], vec![]));
                }
            }
        }
        let err = split_cell(&mut tbl2, 0, 0).expect_err("gridSpan=1 must refuse");
        assert_eq!(err.code, "OOX-E-088");

        // Row/col not found keep their existing OOX-E-002 refusals.
        let err = split_cell(&mut tbl, 5, 0).expect_err("bad row must refuse");
        assert_eq!(err.code, "OOX-E-002");
        let err = split_cell(&mut tbl, 0, 5).expect_err("bad col must refuse");
        assert_eq!(err.code, "OOX-E-002");
    }

    #[test]
    fn test_split_cell_writer_restores_cell() {
        // End-to-end through the writer: the merged fixture (gridSpan inside
        // tcPr, exactly what merge_cells writes) splits for real.
        let pkg = make_docx_with_body(MERGED_ROW_BODY);
        let ops = vec![PatchOp::DocxSplitCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write succeeds");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("gridSpan"),
            "gridSpan must be gone after split: {xml}"
        );
        let mut doc = parse_xml(xml.as_bytes()).expect("output parses");
        let body = document_body_mut(&mut doc).expect("body");
        let tbl = body
            .iter()
            .find(|n| node_local(n) == Some("tbl"))
            .expect("table survives the split");
        assert_eq!(row_cell_count(tbl, 0), 2, "row 0 restored to two tcs");
        assert_eq!(count_grid_spans(tbl), 0);
    }

    #[test]
    fn test_split_cell_writer_refuses_unmerged() {
        // The pre-A7 silent no-op: accepted with zero diagnostics.  Now the
        // route refuses with OOX-E-088 (the executor turns Error diagnostics
        // into accepted=false; the writer surfaces them here).
        let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
        let ops = vec![PatchOp::DocxSplitCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-088" && d.severity == Severity::Error),
            "expected OOX-E-088 refusal, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("gridSpan"),
            "refusal must not add a gridSpan: {xml}"
        );
    }

    // ------------------------------------------------------------------
    // Wave C1 (audit C10 / ranked finding 5): paragraph-level direct
    // formatting — docx_set_para_props.  Schema-order, merge-semantics and
    // refusal-path coverage; the python-docx read-back oracle lives in
    // harness/pyoracle/test_write_parity.py (D1 doctrine).
    // ------------------------------------------------------------------

    /// All-None `DocxSetParaProps` builder — tests set only the fields under
    /// test.
    fn para_props_op(elem: &str) -> PatchOp {
        PatchOp::DocxSetParaProps {
            elem: ElementId::from_str(elem),
            alignment: None,
            indent_left_pt: None,
            indent_right_pt: None,
            first_line_pt: None,
            hanging_pt: None,
            spacing_before_pt: None,
            spacing_after_pt: None,
            line_spacing: None,
            line_rule: None,
            keep_next: None,
            keep_lines: None,
            page_break_before: None,
            shading: None,
            shading_pattern: None,
            shading_color: None,
            tab_stops: Vec::new(),
        }
    }

    /// Run the writer on a one-paragraph body and assert no Error diagnostic;
    /// returns the output document.xml bytes.
    fn para_props_write(body_xml: &str, op: PatchOp) -> String {
        let pkg = make_docx_with_body(body_xml);
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        read_document_xml(&result.output)
    }

    /// Local names of the children of the first `w:p`'s `w:pPr`.
    fn ppr_child_names(xml: &str) -> Vec<String> {
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let p = find_element_named(&doc.root, "p").expect("paragraph survives");
        let ppr = ppr_find_child(p, "pPr").expect("w:pPr must exist");
        match ppr {
            XmlNode::Element { children, .. } => children
                .iter()
                .filter_map(node_local)
                .map(String::from)
                .collect(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn test_set_para_props_schema_order_and_units() {
        // Every field at once: children must land in ECMA-376 CT_PPr order
        // (keepNext < keepLines < pageBreakBefore < shd < spacing < ind < jc)
        // and pPr must be the FIRST child of w:p (CT_P sequence).
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps {
            alignment,
            indent_left_pt,
            first_line_pt,
            spacing_before_pt,
            spacing_after_pt,
            line_spacing,
            keep_next,
            keep_lines,
            page_break_before,
            shading,
            ..
        } = &mut op
        {
            *alignment = Some("justify".to_string());
            *indent_left_pt = Some(36.0);
            *first_line_pt = Some(18.0);
            *spacing_before_pt = Some(6.0);
            *spacing_after_pt = Some(12.0);
            *line_spacing = Some(1.5);
            *keep_next = Some(true);
            *keep_lines = Some(true);
            *page_break_before = Some(true);
            *shading = Some("FFFF00".to_string());
        }
        let xml = para_props_write(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#, op);
        assert_eq!(
            ppr_child_names(&xml),
            vec![
                "keepNext",
                "keepLines",
                "pageBreakBefore",
                "shd",
                "spacing",
                "ind",
                "jc"
            ],
            "CT_PPr schema order: {xml}"
        );
        // pPr is the first child of the paragraph.
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        if let XmlNode::Element { children, .. } = p {
            assert_eq!(node_local(&children[0]), Some("pPr"), "pPr first: {xml}");
        } else {
            unreachable!()
        }
        // Units: pt → twips (×20); a line MULTIPLE → 240ths; justify → "both".
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let spacing = ppr_find_child(ppr, "spacing").expect("spacing");
        assert_eq!(node_attr(spacing, "w:before"), Some("120"));
        assert_eq!(node_attr(spacing, "w:after"), Some("240"));
        assert_eq!(node_attr(spacing, "w:line"), Some("360"));
        assert_eq!(node_attr(spacing, "w:lineRule"), Some("auto"));
        let ind = ppr_find_child(ppr, "ind").expect("ind");
        assert_eq!(node_attr(ind, "w:left"), Some("720"));
        assert_eq!(node_attr(ind, "w:firstLine"), Some("360"));
        let shd = ppr_find_child(ppr, "shd").expect("shd");
        assert_eq!(node_attr(shd, "w:fill"), Some("FFFF00"));
        assert_eq!(node_attr(shd, "w:val"), Some("clear"));
        assert_eq!(node_attr(shd, "w:color"), Some("auto"));
        let jc = ppr_find_child(ppr, "jc").expect("jc");
        assert_eq!(node_attr(jc, "w:val"), Some("both"));
    }

    #[test]
    fn test_set_para_props_merges_into_existing_ppr() {
        // A10-style merge: unlisted pPr children (pStyle, numPr) and unlisted
        // w:spacing/w:ind attributes survive; the mutually-exclusive pair
        // firstLine→hanging swaps cleanly.
        let body = concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Quote"/>"#,
            r#"<w:numPr><w:ilvl w:val="0"/><w:numId w:val="2"/></w:numPr>"#,
            r#"<w:spacing w:before="100"/>"#,
            r#"<w:ind w:firstLine="720"/>"#,
            r#"</w:pPr><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        );
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps {
            alignment,
            spacing_after_pt,
            hanging_pt,
            ..
        } = &mut op
        {
            *alignment = Some("center".to_string());
            *spacing_after_pt = Some(6.0);
            *hanging_pt = Some(18.0);
        }
        let xml = para_props_write(body, op);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        assert_eq!(
            ppr_child_names(&xml),
            vec!["pStyle", "numPr", "spacing", "ind", "jc"],
            "unlisted children keep their CT_PPr slots: {xml}"
        );
        let spacing = ppr_find_child(ppr, "spacing").expect("spacing");
        assert_eq!(
            node_attr(spacing, "w:before"),
            Some("100"),
            "unlisted spacing attr must survive: {xml}"
        );
        assert_eq!(node_attr(spacing, "w:after"), Some("120"));
        let ind = ppr_find_child(ppr, "ind").expect("ind");
        assert!(
            node_attr(ind, "w:firstLine").is_none(),
            "hanging replaces firstLine (Word's model): {xml}"
        );
        assert_eq!(node_attr(ind, "w:hanging"), Some("360"));
        let jc = ppr_find_child(ppr, "jc").expect("jc");
        assert_eq!(node_attr(jc, "w:val"), Some("center"));
    }

    #[test]
    fn test_set_para_props_line_spacing_units_follow_rule() {
        // exact rule: line_spacing is POINTS (×20 twips), not a multiple.
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps {
            line_spacing,
            line_rule,
            ..
        } = &mut op
        {
            *line_spacing = Some(12.0);
            *line_rule = Some("exact".to_string());
        }
        let xml = para_props_write(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#, op);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let spacing = ppr_find_child(ppr, "spacing").expect("spacing");
        assert_eq!(node_attr(spacing, "w:line"), Some("240"));
        assert_eq!(node_attr(spacing, "w:lineRule"), Some("exact"));
    }

    #[test]
    fn test_set_para_props_false_removes_presence_elements() {
        // Some(false) removes an existing presence element (python-docx
        // setter semantics); None leaves it untouched.
        let body = concat!(
            r#"<w:p><w:pPr><w:keepNext/><w:pageBreakBefore/></w:pPr>"#,
            r#"<w:r><w:t>anchor</w:t></w:r></w:p>"#,
        );
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { keep_next, .. } = &mut op {
            *keep_next = Some(false);
        }
        let xml = para_props_write(body, op);
        assert!(
            !xml.contains("keepNext"),
            "keep_next=false must remove w:keepNext: {xml}"
        );
        assert!(
            xml.contains("pageBreakBefore"),
            "None must leave w:pageBreakBefore untouched: {xml}"
        );
    }

    #[test]
    fn test_set_para_props_refuses_invalid_alignment() {
        // Honest refusal (OOX-E-089), never a silent coercion — and the
        // paragraph stays untouched (validation precedes mutation).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { alignment, .. } = &mut op {
            *alignment = Some("sideways".to_string());
        }
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
            "expected OOX-E-089 refusal, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("w:pPr") && !xml.contains("w:jc"),
            "refusal must not mutate the paragraph: {xml}"
        );
    }

    #[test]
    fn test_set_para_props_refuses_bad_line_rule_and_hex() {
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        // invalid line_rule
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { line_rule, .. } = &mut op {
            *line_rule = Some("sideways".to_string());
        }
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
            "invalid line_rule must refuse OOX-E-089"
        );
        // 4-digit "hex" shading
        let mut op2 = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { shading, .. } = &mut op2 {
            *shading = Some("FF00".to_string());
        }
        let result = DocxPatchWriter::new(&pkg, vec![op2]).write().expect("Ok");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
            "invalid shading hex must refuse OOX-E-089"
        );
    }

    #[test]
    fn test_set_para_props_refuses_contradictory_indent() {
        // first_line + hanging in one op: contradictory (Word's model —
        // hanging IS a negative first-line indent) → honest refusal.
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps {
            first_line_pt,
            hanging_pt,
            ..
        } = &mut op
        {
            *first_line_pt = Some(18.0);
            *hanging_pt = Some(18.0);
        }
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
            "contradictory indent must refuse OOX-E-089, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(!xml.contains("w:ind"), "refusal must not mutate: {xml}");
    }

    #[test]
    fn test_set_para_props_tab_stops_wire_and_slot() {
        // B7 (workplan 2026-12-30): the `tab_stops` payload writes a
        // `<w:tabs>` element at its ECMA-376 CT_PPr position (between `shd`
        // and `suppressAutoHyphens`), one `<w:tab w:val w:pos/>` per stop,
        // pos in twips (points × 20).  The omitted-alignment default is
        // "left" (python-docx WD_TAB_ALIGNMENT.LEFT).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps {
            tab_stops, shading, ..
        } = &mut op
        {
            *shading = Some("EEEEEE".to_string());
            *tab_stops = vec![
                gp_core::patch::TabStop {
                    pos_pt: 72.0,
                    alignment: Some("center".to_string()),
                },
                gp_core::patch::TabStop {
                    pos_pt: 144.5,
                    alignment: None,
                },
            ];
        }
        let xml = para_props_write(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#, op);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let names = match ppr {
            XmlNode::Element { children, .. } => {
                children.iter().filter_map(node_local).collect::<Vec<_>>()
            }
            _ => Vec::new(),
        };
        // Schema slot: shd ranks BEFORE tabs (CT_PPr sequence).
        let shd = names.iter().position(|n| *n == "shd").expect("shd");
        let tabs = names.iter().position(|n| *n == "tabs").expect("tabs");
        assert!(shd < tabs, "w:tabs must sit after w:shd in pPr: {names:?}");
        // The wire: two w:tab children, val + pos (points → twips).
        let tabs_el = ppr_find_child(ppr, "tabs").expect("tabs");
        let XmlNode::Element {
            children: stops, ..
        } = tabs_el
        else {
            unreachable!()
        };
        assert_eq!(stops.len(), 2, "one w:tab per stop: {xml}");
        assert_eq!(node_attr(&stops[0], "w:val"), Some("center"));
        assert_eq!(
            node_attr(&stops[0], "w:pos"),
            Some("1440"),
            "72pt = 1440 twips"
        );
        assert_eq!(
            node_attr(&stops[1], "w:val"),
            Some("left"),
            "omitted alignment defaults to left"
        );
        assert_eq!(
            node_attr(&stops[1], "w:pos"),
            Some("2890"),
            "144.5pt = 2890 twips"
        );
    }

    #[test]
    fn test_set_para_props_tab_stops_replace_existing_tabs() {
        // SET-VALUED semantics (the runs-payload precedent): a non-empty
        // tab_stops list REPLACES the paragraph's whole w:tabs element;
        // an empty list leaves it untouched.
        let body = r#"<w:p><w:pPr><w:tabs><w:tab w:val="right" w:pos="720"/></w:tabs></w:pPr><w:r><w:t>anchor</w:t></w:r></w:p>"#;
        let pkg = make_docx_with_body(body);
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { tab_stops, .. } = &mut op {
            *tab_stops = vec![gp_core::patch::TabStop {
                pos_pt: 36.0,
                alignment: Some("decimal".to_string()),
            }];
        }
        let xml = para_props_write(body, op);
        // Assert through the parsed tree (the serializer normalizes
        // attribute order — the recorded W5 known limit — so string
        // matching would be order-fragile).
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let tabs_el = ppr_find_child(ppr, "tabs").expect("tabs");
        let XmlNode::Element {
            children: stops, ..
        } = tabs_el
        else {
            unreachable!()
        };
        assert_eq!(stops.len(), 1, "exactly one stop after replacement: {xml}");
        assert_eq!(node_attr(&stops[0], "w:val"), Some("decimal"));
        assert_eq!(node_attr(&stops[0], "w:pos"), Some("720"));

        // Empty list → untouched.
        let pkg = make_docx_with_body(body);
        let op = para_props_op("para:0");
        let xml = para_props_write(body, op);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let tabs_el = ppr_find_child(ppr, "tabs").expect("tabs");
        let XmlNode::Element {
            children: stops, ..
        } = tabs_el
        else {
            unreachable!()
        };
        assert_eq!(stops.len(), 1, "the original stop survives: {xml}");
        assert_eq!(node_attr(&stops[0], "w:val"), Some("right"));
        assert_eq!(node_attr(&stops[0], "w:pos"), Some("720"));
    }

    #[test]
    fn test_set_para_props_refuses_bad_tab_alignment() {
        // Honest refusal (OOX-E-089) on an alignment outside the ECMA
        // ST_TabJc enumeration — never a silent coercion into schema-
        // invalid markup.  The paragraph stays untouched (validation
        // precedes mutation).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let mut op = para_props_op("para:0");
        if let PatchOp::DocxSetParaProps { tab_stops, .. } = &mut op {
            *tab_stops = vec![gp_core::patch::TabStop {
                pos_pt: 72.0,
                alignment: Some("justified".to_string()),
            }];
        }
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
            "an unknown tab alignment must refuse OOX-E-089, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(!xml.contains("w:tabs"), "refusal must not mutate: {xml}");
    }

    #[test]
    fn test_run_text_tab_emits_w_tab_wire_and_round_trips() {
        // B7: a literal '\t' in run text becomes a `<w:tab/>` element (the
        // ECMA CT_Run content wire form, python-docx Run.add_tab parity) —
        // never a raw tab byte inside w:t.  Round-trip: the reader maps
        // w:tab back to '\t', so the text survives verbatim.
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddParagraph {
            anchor: ElementId::from_str("para:0"),
            content: String::new(),
            style: None,
            runs: Some(vec![gp_core::patch::RichRun {
                text: "a\tb\tc".to_string(),
                ..Default::default()
            }]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains('\t'),
            "no raw tab byte may reach the wire: {xml}"
        );
        assert!(
            xml.contains("<w:tab/>"),
            "the tab must be a w:tab element: {xml}"
        );
        // The wire: w:t "a" → w:tab → w:t "b" → w:tab → w:t "c".
        assert!(
            xml.contains(r#"<w:t xml:space="preserve">a</w:t><w:tab/><w:t xml:space="preserve">b</w:t><w:tab/><w:t xml:space="preserve">c</w:t>"#),
            "expected the ECMA w:t + w:tab + w:t sequence: {xml}"
        );
        // Round-trip through the reader: w:tab reads back as '\t'.
        use gp_core::traits::Codec;
        let read = crate::docx::DocxReader::new()
            .read(&result.output)
            .expect("reader");
        let doc: gp_core::ir::Document = serde_json::from_slice(&read.ir).expect("IR");
        let mut found = false;
        for s in &doc.sections {
            for item in &s.items {
                if let gp_core::ir::SectionItem::Paragraph(p) = item {
                    let t: String = p.runs.iter().map(|r| r.text.as_str()).collect();
                    if t.contains("a\tb\tc") {
                        found = true;
                    }
                }
            }
        }
        assert!(
            found,
            "the tab must round-trip as a tab character through the reader"
        );
    }

    #[test]
    fn test_set_para_props_refuses_unknown_target() {
        // A1/INV-2: an unmatched paragraph target is an honest OOX-E-081
        // refusal — never a silent no-op.
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let mut op = para_props_op("para:99");
        if let PatchOp::DocxSetParaProps { alignment, .. } = &mut op {
            *alignment = Some("center".to_string());
        }
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
            "expected OOX-E-081 refusal, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("w:pPr"),
            "refusal must not create a pPr: {xml}"
        );
    }

    // ------------------------------------------------------------------
    // Wave C4 (audit C7/P19/C12/C18): docx_add_section, docx_delete_style,
    // and the vertical/rectangular docx_merge_cells extension.  The
    // python-docx read-back oracles live in
    // harness/pyoracle/test_write_parity.py (D1 doctrine); these unit tests
    // pin the DOM-level encoding and the honest-refusal paths.
    // ------------------------------------------------------------------

    /// The `w:tc` node at (row, col) — tc-INDEX addressing, the form
    /// merge_cells uses.
    fn cell_node<'a>(tbl: &'a XmlNode, row: usize, col: usize) -> &'a XmlNode {
        let children = match tbl {
            XmlNode::Element { children, .. } => children,
            _ => unreachable!(),
        };
        let row_idx = table_row_indices(children)[row];
        let row_node = &children[row_idx];
        let cell_idx = table_cell_indices(row_node)[col];
        match row_node {
            XmlNode::Element { children: rc, .. } => &rc[cell_idx],
            _ => unreachable!(),
        }
    }

    /// Local names of a cell's `w:tcPr` children (schema-order check).
    fn tcpr_child_names(cell: &XmlNode) -> Vec<String> {
        match tc_pr(cell) {
            Some(XmlNode::Element { children, .. }) => children
                .iter()
                .filter_map(node_local)
                .map(String::from)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The `w:vMerge/@w:val` of a cell: `None` when absent, `Some(None)` for
    /// the bare continue form, `Some(Some(v))` for an explicit value.
    fn vmerge_val(cell: &XmlNode) -> Option<Option<String>> {
        let pr = tc_pr(cell)?;
        let vm = tcpr_find_child(pr, "vMerge")?;
        Some(child_attr_by_local(vm, "val").map(String::from))
    }

    fn gridspan_val(cell: &XmlNode) -> Option<String> {
        let pr = tc_pr(cell)?;
        let gs = tcpr_find_child(pr, "gridSpan")?;
        child_attr_by_local(gs, "val").map(String::from)
    }

    /// A table where every cell carries a `dxa` `w:tcW` of `width_pt` points
    /// (for the python-docx `_add_width_of` accumulation test).
    fn build_table_sized(
        rows: usize,
        cols: usize,
        width_pt: f64,
        data: Option<&[Vec<String>]>,
    ) -> XmlNode {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let mut tbl_grid: Vec<XmlNode> = Vec::new();
        for _ in 0..cols {
            tbl_grid.push(mk(
                "w:gridCol",
                &[("w:w", twips(100.0).to_string())],
                vec![],
            ));
        }
        let mut children: Vec<XmlNode> = vec![
            mk(
                "w:tblPr",
                &[],
                vec![mk(
                    "w:tblW",
                    &[("w:w", "0".to_string()), ("w:type", "auto".to_string())],
                    vec![],
                )],
            ),
            mk("w:tblGrid", &[], tbl_grid),
        ];
        for r in 0..rows {
            let mut tcs: Vec<XmlNode> = Vec::new();
            for c in 0..cols {
                let text = data
                    .and_then(|d| d.get(r))
                    .and_then(|row| row.get(c))
                    .cloned()
                    .unwrap_or_default();
                tcs.push(build_tc(&text, Some(width_pt)));
            }
            children.push(mk("w:tr", &[], tcs));
        }
        mk("w:tbl", &[], children)
    }

    /// Count every element with `local` in the subtree.
    fn count_local(node: &XmlNode, local: &str) -> usize {
        match node {
            XmlNode::Element { children, .. } => {
                let mut n = if node_local(node) == Some(local) {
                    1
                } else {
                    0
                };
                for c in children {
                    n += count_local(c, local);
                }
                n
            }
            _ => 0,
        }
    }

    /// A minimal docx package carrying BOTH a body and a `word/styles.xml`.
    fn make_docx_with_body_and_styles(body_xml: &str, styles_xml: &str) -> OpcPackage {
        let mut pkg = make_docx_with_body(body_xml);
        pkg.parts.push(Part {
            uri: "word/styles.xml".to_string(),
            content_type:
                "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"
                    .to_string(),
            data: styles_xml.as_bytes().to_vec(),
        });
        pkg
    }

    fn read_styles_xml(package_bytes: &[u8]) -> String {
        let cursor = std::io::Cursor::new(package_bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("output is a ZIP");
        let mut entry = archive.by_name("word/styles.xml").expect("styles.xml");
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut buf).expect("read styles.xml");
        String::from_utf8(buf).expect("utf-8 styles.xml")
    }

    /// A body carrying a sentinel sectPr (with rsid attrs, so the stripped
    /// clone is distinguishable) — the shape `add_section` needs.
    const SECT_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#,
        r#"<w:sectPr w:rsidR="00FC693F" w:rsidSect="00034616">"#,
        r#"<w:pgSz w:w="12240" w:h="15840"/>"#,
        r#"<w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#,
        r#"</w:sectPr>"#,
    );

    const STYLES_XML: &str = concat!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#,
        r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
        r#"<w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="MyStyle"><w:name w:val="My Style"/></w:style>"#,
        r#"</w:styles>"#,
    );

    #[test]
    fn test_merge_cells_vertical_content_and_vmerge() {
        // python-docx `_Cell.merge()` vertical span: the origin accumulates
        // every row's content (row-major), carries `w:vMerge restart`, and
        // each lower cell becomes a bare `w:vMerge` (continue) holding one
        // empty `w:p`.
        let mut tbl = build_table(
            3,
            1,
            Some(&[
                vec!["A".to_string()],
                vec!["B".to_string()],
                vec!["C".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(2), 0, 0).expect("vertical merge");
        // Origin: content moved in, vMerge restart, no gridSpan (width 1).
        let origin = cell_node(&tbl, 0, 0);
        assert_eq!(element_text(origin), "ABC", "origin accumulates all rows");
        assert_eq!(vmerge_val(origin), Some(Some("restart".to_string())));
        assert_eq!(
            gridspan_val(origin),
            None,
            "width-1 merge carries no gridSpan"
        );
        // Each row collapsed to a single tc (nothing removed for a 1-col merge).
        for r in 0..3 {
            assert_eq!(row_cell_count(&tbl, r), 1, "row {r} has one tc");
        }
        // Continuation cells: bare vMerge (continue default), one empty p.
        for r in 1..3 {
            let cont = cell_node(&tbl, r, 0);
            assert_eq!(vmerge_val(cont), Some(None), "row {r} bare vMerge continue");
            assert_eq!(element_text(cont), "", "continuation cell is empty");
            let blocks = match cont {
                XmlNode::Element { children, .. } => {
                    children.iter().filter(|c| is_block_element(c)).count()
                }
                _ => 0,
            };
            assert_eq!(blocks, 1, "continuation carries one empty w:p");
        }
    }

    #[test]
    fn test_merge_cells_rect_schema_order_and_collapse() {
        // Rectangular merge (2x2): the origin carries gridSpan + vMerge
        // restart in ECMA-376 CT_TcPr order (gridSpan BEFORE vMerge); each
        // lower row collapses to ONE tc carrying gridSpan + bare vMerge.
        let mut tbl = build_table(
            2,
            2,
            Some(&[
                vec!["A".to_string(), "B".to_string()],
                vec!["C".to_string(), "D".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(1), 0, 1).expect("rect merge");
        // Origin: gridSpan=2 + vMerge restart, schema order.
        let origin = cell_node(&tbl, 0, 0);
        assert_eq!(gridspan_val(origin), Some("2".to_string()));
        assert_eq!(vmerge_val(origin), Some(Some("restart".to_string())));
        let names = tcpr_child_names(origin);
        let gs = names.iter().position(|n| n == "gridSpan").unwrap();
        let vm = names.iter().position(|n| n == "vMerge").unwrap();
        assert!(gs < vm, "gridSpan must precede vMerge in tcPr: {names:?}");
        // Origin accumulates row-major content A+B+C+D.
        assert_eq!(element_text(origin), "ABCD");
        // Both rows collapsed to one tc.
        assert_eq!(row_cell_count(&tbl, 0), 1);
        assert_eq!(row_cell_count(&tbl, 1), 1);
        // Continuation row: gridSpan=2 + bare vMerge continue, empty.
        let cont = cell_node(&tbl, 1, 0);
        assert_eq!(gridspan_val(cont), Some("2".to_string()));
        assert_eq!(vmerge_val(cont), Some(None));
        assert_eq!(element_text(cont), "", "continuation anchor is empty");
    }

    #[test]
    fn test_set_cell_props_tcpr_schema_order_byte_level() {
        // B2 (workplan 2026-12-30 / §14.5 confirmed item): `set_cell_props`
        // used to APPEND its tcPr children in WRITE order (shd, vAlign,
        // tcMar, tcW), which is schema-invalid ECMA-376 CT_TcPr order.  A
        // multi-prop set must land every child at its CT_TCPR_CHILD_ORDER
        // slot: tcW < shd < tcMar < vAlign (call order irrelevant).
        let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
        let op = PatchOp::DocxSetCellProps {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
            shading: Some("FFFF00".to_string()),
            valign: Some("center".to_string()),
            margin_top_pt: Some(4.0),
            margin_bottom_pt: Some(4.0),
            margin_left_pt: Some(6.0),
            margin_right_pt: Some(6.0),
            width_pt: Some(100.0),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let xml = read_document_xml(&result.output);
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let tbl = find_element_named(&doc.root, "tbl").expect("table");
        let cell = cell_node(&tbl, 0, 0);
        let names = tcpr_child_names(cell);
        assert_eq!(
            names,
            vec!["tcW", "shd", "tcMar", "vAlign"],
            "tcPr children must sit in ECMA CT_TcPr order: {names:?}"
        );
        // Byte-level: the serialized tcPr substring carries the children in
        // the same order (the node-level vec alone cannot see wire order).
        let start = xml.find("<w:tcPr>").expect("tcPr serialized");
        let end = xml[start..]
            .find("</w:tcPr>")
            .map(|i| start + i)
            .expect("tcPr close");
        let tcpr = &xml[start..end];
        let pos = |needle: &str| tcpr.find(needle).expect(needle);
        let (tcw, shd, tcmar, valign) = (
            pos("<w:tcW"),
            pos("<w:shd"),
            pos("<w:tcMar"),
            pos("<w:vAlign"),
        );
        assert!(
            tcw < shd && shd < tcmar && tcmar < valign,
            "byte-level tcPr order must be tcW,shd,tcMar,vAlign: {tcpr}"
        );
    }

    // ------------------------------------------------------------------
    // B5 (workplan 2026-12-30): docx_set_table_props — the python-docx
    // Table.alignment/autofit/table_direction surface.  The python-docx
    // read-back oracles live in harness/pyoracle/test_wave_b_final.py.
    // ------------------------------------------------------------------

    /// Local names of a table's `w:tblPr` children (schema-order check).
    fn tblpr_child_names(tbl: &XmlNode) -> Vec<String> {
        match tbl {
            XmlNode::Element { children, .. } => {
                let pr = children.iter().find(|c| node_local(c) == Some("tblPr"));
                match pr {
                    Some(XmlNode::Element { children, .. }) => children
                        .iter()
                        .filter_map(|c| node_local(c).map(String::from))
                        .collect(),
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    #[test]
    fn test_set_table_props_wire_and_ct_tblpr_order() {
        // B5: a multi-prop set must land bidiVisual/jc/tblLayout at their
        // ECMA-376 CT_TblPr slots (bidiVisual < tblW < jc < tblLayout), with
        // the exact python-docx wire values: CENTER→"center",
        // autofit=false→"fixed", RTL→the BARE `<w:bidiVisual/>` (verified
        // live: python-docx 1.2.0 emits bidiVisual, tblW, jc, tblLayout,
        // tblLook in that order for the same triple).
        let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
        let op = PatchOp::DocxSetTableProps {
            table: ElementId::from_str("table:0"),
            alignment: Some("center".to_string()),
            autofit: Some(false),
            table_direction: Some("rtl".to_string()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let xml = read_document_xml(&result.output);
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let tbl = find_element_named(&doc.root, "tbl").expect("table");
        let names = tblpr_child_names(tbl);
        // The pre-existing tblW stays; the three new children slot in order.
        let pos = |n: &str| names.iter().position(|x| x == n).expect(n);
        assert!(pos("bidiVisual") < pos("tblW"), "CT_TblPr order: {names:?}");
        assert!(pos("tblW") < pos("jc"), "CT_TblPr order: {names:?}");
        assert!(pos("jc") < pos("tblLayout"), "CT_TblPr order: {names:?}");
        // The fixture's tblPr carries no later-ranked child, so tblLayout is
        // the LAST child (nothing was appended after it).
        assert_eq!(pos("tblLayout"), names.len() - 1, "{names:?}");
        // Byte-level wire values.
        let start = xml.find("<w:tblPr>").expect("tblPr serialized");
        let end = xml[start..]
            .find("</w:tblPr>")
            .map(|i| start + i)
            .expect("tblPr close");
        let pr = &xml[start..end];
        assert!(
            pr.contains("<w:bidiVisual/>"),
            "RTL writes the bare bidiVisual element: {pr}"
        );
        assert!(pr.contains(r#"<w:jc w:val="center"/>"#), "wire jc: {pr}");
        assert!(
            pr.contains(r#"<w:tblLayout w:type="fixed"/>"#),
            "autofit=false writes type=fixed: {pr}"
        );
        // Byte order across the whole tblPr substring.
        let (b, j, l) = (
            pr.find("<w:bidiVisual").expect("bidiVisual"),
            pr.find(r#"<w:jc w:val"#).expect("jc"),
            pr.find("<w:tblLayout").expect("tblLayout"),
        );
        assert!(b < j && j < l, "byte-level CT_TblPr order: {pr}");
    }

    #[test]
    fn test_set_table_props_ltr_and_autofit_merge() {
        // B5 merge semantics: LTR writes `w:val="0"` (the python-docx
        // `bidiVisual.val = bool(0)` wire — the B1 tri-state form), autofit
        // true writes "autofit", and pre-existing children survive.  An
        // existing w:jc is REPLACED in place, never duplicated.
        let body = r#"<w:tbl><w:tblPr><w:jc w:val="left"/><w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid><w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let pkg = make_docx_with_body(body);
        let op = PatchOp::DocxSetTableProps {
            table: ElementId::from_str("table:0"),
            alignment: Some("center".to_string()),
            autofit: Some(true),
            table_direction: Some("ltr".to_string()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let xml = read_document_xml(&result.output);
        let doc = parse_xml(xml.as_bytes()).expect("output parses");
        let tbl = find_element_named(&doc.root, "tbl").expect("table");
        let names = tblpr_child_names(tbl);
        assert_eq!(
            names.iter().filter(|n| *n == "jc").count(),
            1,
            "an existing w:jc is upserted, never duplicated: {names:?}"
        );
        let pos = |n: &str| names.iter().position(|x| x == n).expect(n);
        // ECMA CT_TblPr: bidiVisual < jc < tblLayout < tblLook.
        assert!(pos("bidiVisual") < pos("jc"), "{names:?}");
        assert!(pos("jc") < pos("tblLayout"), "{names:?}");
        assert!(pos("tblLayout") < pos("tblLook"), "{names:?}");
        let start = xml.find("<w:tblPr>").expect("tblPr serialized");
        let end = xml[start..]
            .find("</w:tblPr>")
            .map(|i| start + i)
            .expect("tblPr close");
        let pr = &xml[start..end];
        assert!(
            pr.contains(r#"<w:bidiVisual w:val="0"/>"#),
            "LTR writes w:val=\"0\" (python-docx wire): {pr}"
        );
        assert!(pr.contains(r#"<w:jc w:val="center"/>"#), "{pr}");
        assert!(
            !pr.contains(r#"w:val="left""#),
            "the old jc value is gone: {pr}"
        );
        assert!(pr.contains(r#"<w:tblLayout w:type="autofit"/>"#), "{pr}");
    }

    #[test]
    fn test_set_table_props_refuses_bad_values() {
        // Honest refusal (OOX-E-089) on values outside the WD_TABLE_ALIGNMENT
        // / WD_TABLE_DIRECTION vocabularies — never a silent coercion.  The
        // table stays untouched (validation precedes mutation).
        for (bad_field, bad_value) in [
            ("alignment", "justify"),
            ("alignment", "start"),
            ("table_direction", "rtltext"),
        ] {
            let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
            let op = PatchOp::DocxSetTableProps {
                table: ElementId::from_str("table:0"),
                alignment: (bad_field == "alignment").then(|| bad_value.to_string()),
                autofit: None,
                table_direction: (bad_field == "table_direction").then(|| bad_value.to_string()),
            };
            let result = DocxPatchWriter::new(&pkg, vec![op])
                .write()
                .expect("write returns Ok with diagnostics");
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
                "{bad_field}={bad_value} must refuse OOX-E-089, got {:?}",
                result.diagnostics
            );
            let xml = read_document_xml(&result.output);
            assert!(
                !xml.contains("w:bidiVisual") && !xml.contains("w:tblLayout"),
                "refusal must not mutate: {xml}"
            );
        }
    }

    #[test]
    fn test_set_table_props_refuses_unknown_table() {
        // A1/INV-2: an unmatched table target is an honest OOX-E-081 refusal.
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxSetTableProps {
            table: ElementId::from_str("table:9"),
            alignment: Some("center".to_string()),
            autofit: None,
            table_direction: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
            "expected OOX-E-081 refusal, got {:?}",
            result.diagnostics
        );
    }

    // ------------------------------------------------------------------
    // B6 (workplan 2026-12-30): docx_add_nested_table + the whole-tree
    // table addressing.  The python-docx `_Cell.add_table` read-back
    // oracles live in harness/pyoracle/test_wave_b_final.py.
    // ------------------------------------------------------------------

    /// A body whose ONLY table carries one nested table inside tc(1,1)
    /// (python-docx `_Cell.add_table` serialization: table then a bare
    /// trailing paragraph).
    const NESTED_TABLE_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc><w:tc>"#,
        r#"<w:p><w:r><w:t>outer cell</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:p><w:r><w:t>N</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl><w:p/>"#,
        r#"</w:tc></w:tr></w:tbl>"#,
    );

    #[test]
    fn test_add_nested_table_wire() {
        // B6: the new w:tbl lives INSIDE the target w:tc after the existing
        // paragraphs, followed by the trailing empty paragraph (the
        // python-docx `_Cell.add_table` serialization); the outer grid is
        // untouched (the op only appends children inside one w:tc).
        let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
        let op = PatchOp::DocxAddNestedTable {
            table: ElementId::from_str("table:0"),
            row: 1,
            col: 1,
            rows: 2,
            cols: 3,
            data: Some(vec![
                vec!["n00".to_string(), "n01".to_string(), "n02".to_string()],
                vec!["n10".to_string(), "n11".to_string(), "n12".to_string()],
            ]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        // The nested table's data cells ride through verbatim.
        for t in ["n00", "n01", "n02", "n10", "n11", "n12"] {
            assert!(
                xml.contains(&format!(">{t}<")),
                "nested cell text {t} must ride through: {xml}"
            );
        }
        // The nested grid has THREE columns (its own tblGrid, distinct from
        // the outer two-column grid).
        let nested_grid = xml
            .match_indices("<w:tblGrid>")
            .nth(1)
            .expect("nested tblGrid exists");
        let nested_grid_end = &xml[nested_grid.0..nested_grid.0 + 200];
        assert_eq!(
            nested_grid_end.matches("<w:gridCol").count(),
            3,
            "the nested table carries its own 3-col grid: {nested_grid_end}"
        );
        // The outer grid keeps its two columns and its gridSpan/vMerge-free
        // cells: the outer tblGrid substring still has exactly 2 gridCols.
        let outer_grid =
            &xml[xml.find("<w:tblGrid>").unwrap()..xml.find("</w:tblGrid>").unwrap() + 12];
        assert_eq!(
            outer_grid.matches("<w:gridCol").count(),
            2,
            "the OUTER grid is untouched: {outer_grid}"
        );
        assert!(!xml.contains("w:gridSpan"), "no gridSpan introduced: {xml}");
        assert!(!xml.contains("w:vMerge"), "no vMerge introduced: {xml}");
        // The python-docx serialization: `</w:tbl><w:p/></w:tc>` — the
        // nested table is followed by a bare empty paragraph INSIDE the tc.
        assert!(
            xml.contains("</w:tbl><w:p/></w:tc>"),
            "the nested table must be followed by a trailing empty paragraph: {xml}"
        );
        // The nested table sits inside the target tc: the tc whose text is
        // "2" (tc(1,1) of the UNMERGED_ROW_BODY fixture) opens BEFORE the
        // nested content, and the nested table is inside it.
        let tc_start = xml.find(">2<").expect("the target cell's text present");
        let tc_open = xml[..tc_start]
            .rfind("<w:tc>")
            .expect("the target cell's tc opens before its text");
        let nested_pos = xml.find(">n00<").expect("nested content");
        assert!(
            nested_pos > tc_open,
            "the nested table must live inside the target tc: {xml}"
        );
    }

    #[test]
    fn test_add_nested_table_refuses_nested_target() {
        // B6 honesty: a target table that is ITSELF nested refuses
        // OOX-E-106 — one nesting level is the supported class (the workplan
        // acceptance asks for an honest depth refusal).  `table:1` is the
        // whole-tree ordinal of the nested table (the B6 addressing).
        let pkg = make_docx_with_body(NESTED_TABLE_BODY);
        let op = PatchOp::DocxAddNestedTable {
            table: ElementId::from_str("table:1"),
            row: 0,
            col: 0,
            rows: 1,
            cols: 1,
            data: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-106" && d.severity == Severity::Error),
            "a nested-in-nested insert must refuse OOX-E-106, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            xml.matches(">N<").count() == 1,
            "refusal must not mutate: {xml}"
        );
    }

    #[test]
    fn test_add_nested_table_refuses_bad_targets() {
        // Out-of-range cell → OOX-E-002 (the set_table_cell sibling
        // wording); an unresolvable table → OOX-E-081 (the newer-op
        // unknown-target convention).
        let pkg = make_docx_with_body(UNMERGED_ROW_BODY);
        let op = PatchOp::DocxAddNestedTable {
            table: ElementId::from_str("table:0"),
            row: 7,
            col: 0,
            rows: 1,
            cols: 1,
            data: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-002" && d.severity == Severity::Error),
            "an out-of-range cell must refuse OOX-E-002, got {:?}",
            result.diagnostics
        );
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddNestedTable {
            table: ElementId::from_str("table:3"),
            row: 0,
            col: 0,
            rows: 1,
            cols: 1,
            data: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-081" && d.severity == Severity::Error),
            "an unknown table must refuse OOX-E-081, got {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn test_table_addressing_resolves_nested_tables() {
        // B6 addressing alignment: the W3 direct-op path now resolves
        // WHOLE-TREE document-order table ordinals and reader ids, so
        // `docx_set_table_cell{table:"table:1"}` edits the NESTED table's
        // cell (the pre-B6 top-level-only search refused OOX-E-002 here).
        // The outer table's cells stay untouched.
        let pkg = make_docx_with_body(NESTED_TABLE_BODY);
        let op = PatchOp::DocxSetTableCell {
            table: ElementId::from_str("table:1"),
            row: 0,
            col: 0,
            content: "EDITED".to_string(),
            runs: None,
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains(">EDITED<"),
            "the nested table's cell must be edited: {xml}"
        );
        // The outer table's cells are untouched.
        assert!(xml.contains(">outer cell<"), "{xml}");
        assert!(xml.contains(">A<") && xml.contains(">B<"), "{xml}");
        // And the NESTED table (whole-tree ordinal 1) is where the edit
        // landed: the EDITED text sits inside the inner tbl, not the outer.
        let inner_tbl = xml.rfind("<w:tbl>").expect("the nested tbl opens");
        let edited = xml.find(">EDITED<").expect("edit present");
        assert!(
            edited > inner_tbl,
            "the edit must land inside the nested table: {xml}"
        );
    }

    // ------------------------------------------------------------------
    // B8 (workplan 2026-12-30): rich comment content — docx_add_comment
    // `runs`.  The python-docx read-back oracle lives in
    // harness/pyoracle/test_wave_b_final.py.
    // ------------------------------------------------------------------

    #[test]
    fn test_add_comment_runs_wire() {
        // B8: the runs payload writes one w:r per RichRun inside the
        // comment's paragraph, with the ECMA CT_RPr child order
        // (rFonts < b < i < color < sz < u — here b/i/color).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "plain".to_string(),
            author: Some("B8".to_string()),
            initials: None,
            date: None,
            runs: Some(vec![
                gp_core::patch::RichRun {
                    text: "bold ".to_string(),
                    bold: true,
                    color: Some("FF0000".to_string()),
                    ..Default::default()
                },
                gp_core::patch::RichRun {
                    text: "italic".to_string(),
                    italic: true,
                    ..Default::default()
                },
            ]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let cursor = std::io::Cursor::new(&result.output);
        let mut archive = zip::ZipArchive::new(cursor).expect("output is a ZIP");
        let mut cxml_bytes = Vec::new();
        {
            let mut entry = archive.by_name("word/comments.xml").expect("comments part");
            std::io::Read::read_to_end(&mut entry, &mut cxml_bytes).expect("read");
        }
        let cxml = String::from_utf8(cxml_bytes).expect("utf-8");
        // Two runs, each carrying its props (the ECMA CT_RPr order: b < i <
        // color — here run 1 has b+color, run 2 has i).
        assert_eq!(
            cxml.matches("<w:r>").count(),
            2,
            "one w:r per run inside the comment: {cxml}"
        );
        assert!(cxml.contains("<w:b/>"), "run 1 bold: {cxml}");
        assert!(cxml.contains(r#"<w:color w:val="FF0000"/>"#), "{cxml}");
        assert!(cxml.contains("<w:i/>"), "run 2 italic: {cxml}");
        // The runs REPLACE the plain text (the set_table_cell precedence
        // rule): "plain" is gone, the run texts are the only content.
        assert!(!cxml.contains(">plain<"), "runs replace text: {cxml}");
        assert!(cxml.contains(">bold <"), "run 1 text: {cxml}");
        assert!(cxml.contains(">italic<"), "run 2 text: {cxml}");
        // The byte order: b before color within run 1's rPr.
        let (b, c) = (
            cxml.find("<w:b/>").expect("b"),
            cxml.find(r#"<w:color w:val="FF0000"/>"#).expect("color"),
        );
        assert!(b < c, "CT_RPr child order b < color: {cxml}");
    }

    #[test]
    fn test_add_comment_empty_runs_refuses() {
        // B8 honesty: the G5/D4 rule — an empty runs list refuses OOX-E-101
        // (same class as docx_set_table_cell), never a silent fallback to
        // `text`.
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "plain".to_string(),
            author: None,
            initials: None,
            date: None,
            runs: Some(Vec::new()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-101" && d.severity == Severity::Error),
            "an empty runs list must refuse OOX-E-101, got {:?}",
            result.diagnostics
        );
        // No comments part was fabricated (the refusal precedes any
        // mutation, INV-2).
        let out = &result.output;
        let has_comments = zip::ZipArchive::new(std::io::Cursor::new(&**out))
            .and_then(|mut a| {
                let has = a.by_name("word/comments.xml").is_ok();
                Ok(has)
            })
            .unwrap_or(false);
        assert!(!has_comments, "refusal must not create a comments part");
    }

    #[test]
    fn test_add_comment_runs_replace_text() {
        // B8: `text` + `runs` both present → runs REPLACE text (the
        // documented set_table_cell precedence rule, mirrored).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddComment {
            anchor: ElementId::from_str("para:0"),
            text: "IGNORED".to_string(),
            author: None,
            initials: None,
            date: None,
            runs: Some(vec![gp_core::patch::RichRun {
                text: "wins".to_string(),
                ..Default::default()
            }]),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("Ok");
        let cursor = std::io::Cursor::new(&result.output);
        let mut archive = zip::ZipArchive::new(cursor).expect("output is a ZIP");
        let mut cxml_bytes = Vec::new();
        {
            let mut entry = archive.by_name("word/comments.xml").expect("comments part");
            std::io::Read::read_to_end(&mut entry, &mut cxml_bytes).expect("read");
        }
        let cxml = String::from_utf8(cxml_bytes).expect("utf-8");
        assert!(cxml.contains(">wins<"), "{cxml}");
        assert!(!cxml.contains("IGNORED"), "text must be replaced: {cxml}");
    }

    #[test]
    fn test_merge_cells_tc_width_accumulates() {
        // python-docx `_add_width_of`: a rectangular merge adds each
        // horizontally swallowed cell's dxa width into the row anchor's
        // w:tcW.  Every cell starts at 100pt = 2000 twips; each row anchor
        // swallows one 2000-twip cell → 4000.
        let mut tbl = build_table_sized(
            2,
            2,
            100.0,
            Some(&[
                vec!["A".to_string(), "B".to_string()],
                vec!["C".to_string(), "D".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(1), 0, 1).expect("rect merge");
        assert_eq!(
            tc_dxa_width(cell_node(&tbl, 0, 0)),
            Some(4000),
            "origin width accumulates"
        );
        assert_eq!(
            tc_dxa_width(cell_node(&tbl, 1, 0)),
            Some(4000),
            "continuation width accumulates"
        );
    }

    #[test]
    fn test_merge_cells_horizontal_unchanged() {
        // row_end None keeps the W3 horizontal behaviour: gridSpan on the
        // origin, swallowed cells REMOVED (content dropped, not moved), no
        // vMerge anywhere.
        let mut tbl = build_table(
            1,
            3,
            Some(&[vec!["A".to_string(), "B".to_string(), "C".to_string()]]),
        );
        merge_cells(&mut tbl, 0, None, 0, 2).expect("horizontal merge");
        assert_eq!(row_cell_count(&tbl, 0), 1, "swallowed cells removed");
        let origin = cell_node(&tbl, 0, 0);
        assert_eq!(gridspan_val(origin), Some("3".to_string()));
        assert_eq!(vmerge_val(origin), None, "horizontal merge has no vMerge");
        // W3 behaviour: swallowed content is DROPPED (origin keeps only "A").
        assert_eq!(element_text(origin), "A");
    }

    #[test]
    fn test_merge_cells_refusals() {
        // OOX-E-094 honest refusals — the pre-A1 route swallowed these and
        // reported accepted=true while writing NOTHING (the P3b silent no-op).
        let mut tbl = build_table(2, 2, None);
        // Degenerate 1x1 (P3b replay): col_end == col_start without row_end.
        let err = merge_cells(&mut tbl, 0, None, 0, 0).expect_err("1x1 must refuse");
        assert_eq!(err.code, "OOX-E-094");
        // row_end before row.
        let err = merge_cells(&mut tbl, 1, Some(0), 0, 1).expect_err("row_end<row");
        assert_eq!(err.code, "OOX-E-094");
        // col_end before col_start.
        let err = merge_cells(&mut tbl, 0, Some(1), 1, 0).expect_err("col_end<col_start");
        assert_eq!(err.code, "OOX-E-094");
        // Row out of range.
        let err = merge_cells(&mut tbl, 5, None, 0, 1).expect_err("bad row");
        assert_eq!(err.code, "OOX-E-094");
        // Column out of range.
        let err = merge_cells(&mut tbl, 0, None, 0, 5).expect_err("bad col");
        assert_eq!(err.code, "OOX-E-094");
        // Table untouched by the refusals.
        assert_eq!(count_grid_spans(&tbl), 0, "refusals mutate nothing");
    }

    #[test]
    fn test_merge_cells_refuses_already_merged() {
        // Re-merging a region that already carries vMerge refuses OOX-E-094
        // (tc-INDEX addressing cannot recompute the grid safely).
        let mut tbl = build_table(2, 1, Some(&[vec!["A".to_string()], vec!["B".to_string()]]));
        merge_cells(&mut tbl, 0, Some(1), 0, 0).expect("first vertical merge");
        let err = merge_cells(&mut tbl, 0, Some(1), 0, 0).expect_err("re-merge must refuse");
        assert_eq!(err.code, "OOX-E-094");
    }

    #[test]
    fn test_add_section_appends_clone_and_sets_type() {
        // python-docx `add_section(CONTINUOUS)`: the sentinel stays the new
        // last section (gaining w:type), a clone lands in a fresh paragraph
        // before it (attributes stripped, no type), section count +1.
        let pkg = make_docx_with_body(SECT_BODY);
        let op = PatchOp::DocxAddSection {
            start_type: Some("continuous".to_string()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("write");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        assert!(
            xml.contains(r#"w:val="continuous""#),
            "sentinel carries the continuous type: {xml}"
        );
        let mut doc = parse_xml(xml.as_bytes()).expect("parses");
        let body = document_body_mut(&mut doc).expect("body");
        // body: [p(hello), p(clone), sectPr(sentinel)].
        assert_eq!(body.len(), 3, "clone paragraph inserted before sentinel");
        let sectpr_total: usize = body.iter().map(|n| count_local(n, "sectPr")).sum();
        assert_eq!(sectpr_total, 2, "section count +1");
        assert_eq!(node_local(&body[0]), Some("p"));
        assert_eq!(node_local(&body[1]), Some("p"), "the clone paragraph");
        assert_eq!(node_local(&body[2]), Some("sectPr"), "the sentinel");
        // The clone (body[1] → pPr → sectPr): attributes stripped, no type.
        if let XmlNode::Element { children: pc, .. } = &body[1] {
            let ppr = pc
                .iter()
                .find(|n| node_local(n) == Some("pPr"))
                .expect("clone paragraph has a pPr");
            let clone = match ppr {
                XmlNode::Element { children: pprc, .. } => pprc
                    .iter()
                    .find(|n| node_local(n) == Some("sectPr"))
                    .expect("pPr carries the clone sectPr"),
                _ => unreachable!(),
            };
            if let XmlNode::Element {
                attributes,
                children: cchildren,
                ..
            } = clone
            {
                assert!(attributes.is_empty(), "clone strips root attributes");
                assert!(
                    !cchildren.iter().any(|c| node_local(c) == Some("type")),
                    "clone carries no type"
                );
            }
        }
        // The sentinel (body[2]): keeps its attrs, w:type before pgSz.
        if let XmlNode::Element {
            attributes,
            children,
            ..
        } = &body[2]
        {
            assert!(!attributes.is_empty(), "sentinel keeps its attributes");
            let names: Vec<&str> = children.iter().filter_map(node_local).collect();
            let ty = names
                .iter()
                .position(|n| *n == "type")
                .expect("w:type on sentinel");
            let pgsz = names.iter().position(|n| *n == "pgSz").expect("pgSz");
            assert!(ty < pgsz, "w:type must precede pgSz (CT_SectPr): {names:?}");
        }
    }

    #[test]
    fn test_add_section_default_new_page_removes_type() {
        // absent start_type ⇒ NEW_PAGE ⇒ the sentinel's w:type is REMOVED
        // (never written) — python-docx's setter deletes the element.
        let pkg = make_docx_with_body(SECT_BODY);
        let op = PatchOp::DocxAddSection { start_type: None };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("write");
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("w:type"),
            "NEW_PAGE writes no w:type element: {xml}"
        );
        let mut doc = parse_xml(xml.as_bytes()).expect("parses");
        let body = document_body_mut(&mut doc).expect("body");
        let sectpr_total: usize = body.iter().map(|n| count_local(n, "sectPr")).sum();
        assert_eq!(sectpr_total, 2, "section count still +1");
    }

    #[test]
    fn test_add_section_refuses_no_sectpr() {
        // A body without a sentinel sectPr refuses OOX-E-092 (never fabricates).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxAddSection { start_type: None };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-092" && d.severity == Severity::Error),
            "expected OOX-E-092, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        assert!(
            !xml.contains("sectPr"),
            "refusal must not fabricate a sectPr: {xml}"
        );
    }

    #[test]
    fn test_add_section_refuses_invalid_type() {
        // An invalid start_type refuses OOX-E-092 BEFORE any mutation
        // (INV-2 atomicity): no clone paragraph is inserted.
        let pkg = make_docx_with_body(SECT_BODY);
        let op = PatchOp::DocxAddSection {
            start_type: Some("diagonally".to_string()),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-092" && d.severity == Severity::Error),
            "expected OOX-E-092, got {:?}",
            result.diagnostics
        );
        let xml = read_document_xml(&result.output);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        assert_eq!(
            count_local(&doc.root, "sectPr"),
            1,
            "refusal must not add a section: {xml}"
        );
    }

    #[test]
    fn test_delete_style_removes_style() {
        // python-docx `style.delete()`: the w:style element is removed; other
        // styles survive; references are NOT rewritten.
        let pkg =
            make_docx_with_body_and_styles(r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#, STYLES_XML);
        let op = PatchOp::DocxDeleteStyle {
            style_id: "MyStyle".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op]).write().expect("write");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_styles_xml(&result.output);
        assert!(
            !xml.contains("MyStyle"),
            "deleted style must be gone: {xml}"
        );
        assert!(xml.contains("Normal"), "other styles survive: {xml}");
    }

    #[test]
    fn test_delete_style_refuses_unknown() {
        let pkg =
            make_docx_with_body_and_styles(r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#, STYLES_XML);
        let op = PatchOp::DocxDeleteStyle {
            style_id: "NoSuchStyle".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "OOX-E-093" && d.severity == Severity::Error),
            "expected OOX-E-093, got {:?}",
            result.diagnostics
        );
        let xml = read_styles_xml(&result.output);
        assert!(
            xml.contains("MyStyle"),
            "refusal must not mutate styles.xml: {xml}"
        );
    }

    #[test]
    fn test_delete_style_refuses_no_styles_part() {
        // A package without word/styles.xml refuses OOX-E-093 (never fabricates).
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#);
        let op = PatchOp::DocxDeleteStyle {
            style_id: "MyStyle".to_string(),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok with diagnostics");
        assert!(
            result.diagnostics.iter().any(|d| d.code == "OOX-E-093"),
            "expected OOX-E-093, got {:?}",
            result.diagnostics
        );
    }

    // ------------------------------------------------------------------
    // C1 §10.5 close-out: the schema-position fix for docx_set_list_props /
    // docx_set_style_ext, the ST_Shd validation for docx_set_para_props'
    // shading_pattern operand, and the C4 vertical-merge inverse
    // (docx_split_cell over a vMerge run).  The python-docx read-back
    // oracles live in harness/pyoracle/test_write_parity.py (D1 doctrine).
    // ------------------------------------------------------------------

    /// A `w:tc` carrying optional `w:gridSpan` and `w:vMerge` in CT_TcPr
    /// schema order (`vmerge`: `Some(true)` → `w:val="restart"` origin,
    /// `Some(false)` → bare continue).
    fn tc_with_merge(text: &str, span: Option<usize>, vmerge: Option<bool>) -> XmlNode {
        let mut tc = build_tc(text, None);
        if let XmlNode::Element { children: prc, .. } = tc_pr_mut(&mut tc) {
            if let Some(s) = span {
                prc.push(mk("w:gridSpan", &[("w:val", s.to_string())], vec![]));
            }
            if let Some(restart) = vmerge {
                prc.push(if restart {
                    mk("w:vMerge", &[("w:val", "restart".to_string())], vec![])
                } else {
                    mk("w:vMerge", &[], vec![])
                });
            }
        }
        tc
    }

    #[test]
    fn test_split_cell_vertical_unmerges_run() {
        // A 3-row vertical merge (C4 encoding): splitting ANY cell of the run
        // removes w:vMerge from the whole run.  The origin keeps its content,
        // the continuations stay empty, and nothing structural changes.
        let mut tbl = build_table(
            3,
            1,
            Some(&[
                vec!["A".to_string()],
                vec!["B".to_string()],
                vec!["C".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(2), 0, 0).expect("vertical merge");
        split_cell(&mut tbl, 0, 0).expect("split of the merge origin");
        for r in 0..3 {
            assert_eq!(row_cell_count(&tbl, r), 1, "row {r} keeps its tc");
            let cell = cell_node(&tbl, r, 0);
            assert_eq!(vmerge_val(cell), None, "row {r} vMerge removed");
        }
        assert_eq!(
            element_text(cell_node(&tbl, 0, 0)),
            "ABC",
            "origin keeps the accumulated content"
        );
        assert_eq!(
            element_text(cell_node(&tbl, 1, 0)),
            "",
            "continuation empty"
        );
        assert_eq!(
            element_text(cell_node(&tbl, 2, 0)),
            "",
            "continuation empty"
        );
        assert_eq!(count_grid_spans(&tbl), 0, "no gridSpan involved");
    }

    #[test]
    fn test_split_cell_vertical_from_continuation() {
        // Naming a CONTINUATION cell (not the origin) splits the whole run
        // including the origin above it.
        let mut tbl = build_table(
            3,
            1,
            Some(&[
                vec!["A".to_string()],
                vec!["B".to_string()],
                vec!["C".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(2), 0, 0).expect("vertical merge");
        split_cell(&mut tbl, 2, 0).expect("split from a continuation");
        for r in 0..3 {
            assert_eq!(
                vmerge_val(cell_node(&tbl, r, 0)),
                None,
                "row {r} vMerge removed"
            );
        }
        assert_eq!(element_text(cell_node(&tbl, 0, 0)), "ABC");
    }

    #[test]
    fn test_split_cell_vertical_rect_keeps_gridspan() {
        // Rectangular-merge origin (gridSpan + vMerge): the vertical split
        // removes ONLY the vMerge and keeps the gridSpan — the axes are
        // orthogonal.  A second call then splits the horizontal axis; the two
        // are composable.
        let mut tbl = build_table(
            2,
            2,
            Some(&[
                vec!["A".to_string(), "B".to_string()],
                vec!["C".to_string(), "D".to_string()],
            ]),
        );
        merge_cells(&mut tbl, 0, Some(1), 0, 1).expect("rect merge");
        split_cell(&mut tbl, 0, 0).expect("vertical split of the rect origin");
        for r in 0..2 {
            let cell = cell_node(&tbl, r, 0);
            assert_eq!(vmerge_val(cell), None, "row {r} vMerge removed");
            assert_eq!(
                gridspan_val(cell),
                Some("2".to_string()),
                "row {r} gridSpan kept"
            );
        }
        // Second call: the horizontal path splits gridSpan=2 → gone + a new tc.
        split_cell(&mut tbl, 0, 0).expect("horizontal split after vertical");
        assert_eq!(row_cell_count(&tbl, 0), 2, "row 0 restored to two tcs");
        assert_eq!(gridspan_val(cell_node(&tbl, 0, 0)), None);
        // Row 1's collapse is independent (still one tc, gridSpan=2).
        assert_eq!(row_cell_count(&tbl, 1), 1);
        assert_eq!(gridspan_val(cell_node(&tbl, 1, 0)), Some("2".to_string()));
    }

    #[test]
    fn test_split_cell_vertical_grid_col_walk() {
        // tc-INDEX addressing is NOT grid-stable: the origin sits at row 0's
        // tc INDEX 0 (gridSpan=2 covers grid columns 0-1) while the
        // continuation sits at row 1's tc INDEX 1 (grid column 1, after a
        // plain grid-column-0 cell).  The run must match by GRID column —
        // naive index matching would pair the origin with row 1's plain tc.
        let grid3 = || {
            vec![
                mk("w:gridCol", &[("w:w", "2000".to_string())], vec![]),
                mk("w:gridCol", &[("w:w", "2000".to_string())], vec![]),
                mk("w:gridCol", &[("w:w", "2000".to_string())], vec![]),
            ]
        };
        let mut tbl = mk(
            "w:tbl",
            &[],
            vec![
                mk("w:tblGrid", &[], grid3()),
                mk(
                    "w:tr",
                    &[],
                    vec![
                        tc_with_merge("A", Some(2), Some(true)), // grid cols 0-1
                        build_tc("B", None),                     // grid col 2
                    ],
                ),
                mk(
                    "w:tr",
                    &[],
                    vec![
                        build_tc("C", None),                   // grid col 0
                        tc_with_merge("D", None, Some(false)), // grid col 1
                        build_tc("E", None),                   // grid col 2
                    ],
                ),
            ],
        );
        // Target: row 1, tc 1 — the continuation at GRID column 1.
        split_cell(&mut tbl, 1, 1).expect("split from the continuation");
        let origin = cell_node(&tbl, 0, 0);
        let cont = cell_node(&tbl, 1, 1);
        assert_eq!(vmerge_val(origin), None, "origin unmerged");
        assert_eq!(vmerge_val(cont), None, "continuation unmerged");
        assert_eq!(
            gridspan_val(origin),
            Some("2".to_string()),
            "gridSpan untouched"
        );
        assert_eq!(element_text(origin), "A");
        assert_eq!(element_text(cont), "D");
        // Untouched neighbours keep their content.
        assert_eq!(element_text(cell_node(&tbl, 0, 1)), "B");
        assert_eq!(element_text(cell_node(&tbl, 1, 0)), "C");
        assert_eq!(element_text(cell_node(&tbl, 1, 2)), "E");
    }

    /// A body with a 2-row vertical merge in column 0 (the C4 encoding:
    /// restart origin + bare-continue lower cell).
    const VMERGE_BODY: &str = concat!(
        r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr>"#,
        r#"<w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>"#,
        r#"<w:tr><w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>top</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>1</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"<w:tr><w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc><w:tc><w:p><w:r><w:t>2</w:t></w:r></w:p></w:tc></w:tr>"#,
        r#"</w:tbl>"#,
    );

    #[test]
    fn test_split_cell_writer_vertical_unmerge() {
        // End-to-end through the writer: docx_split_cell on a vMerge origin
        // removes w:vMerge from the whole run — the cells become independent.
        let pkg = make_docx_with_body(VMERGE_BODY);
        let ops = vec![PatchOp::DocxSplitCell {
            table: ElementId::from_str("table:0"),
            row: 0,
            col: 0,
        }];
        let result = DocxPatchWriter::new(&pkg, ops)
            .write()
            .expect("write succeeds");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        assert!(!xml.contains("vMerge"), "vMerge must be gone: {xml}");
        let mut doc = parse_xml(xml.as_bytes()).expect("output parses");
        let body = document_body_mut(&mut doc).expect("body");
        let tbl = body
            .iter()
            .find(|n| node_local(n) == Some("tbl"))
            .expect("table survives the split");
        assert_eq!(row_cell_count(tbl, 0), 2);
        assert_eq!(row_cell_count(tbl, 1), 2);
        assert_eq!(vmerge_val(cell_node(tbl, 0, 0)), None);
        assert_eq!(vmerge_val(cell_node(tbl, 1, 0)), None);
        assert_eq!(element_text(cell_node(tbl, 0, 0)), "top");
        assert_eq!(element_text(cell_node(tbl, 1, 0)), "");
        // The untouched column survives.
        assert_eq!(element_text(cell_node(tbl, 0, 1)), "1");
        assert_eq!(element_text(cell_node(tbl, 1, 1)), "2");
    }

    #[test]
    fn test_set_list_props_ppr_first_child() {
        // C1 fix: on a paragraph WITHOUT a pPr, the w:pPr is created as the
        // FIRST child of w:p (CT_P sequence) and the w:numPr lands at its
        // CT_PPr schema position — the pre-C1 route appended both at the END.
        let op = PatchOp::DocxSetListProps {
            elem: ElementId::from_str("para:0"),
            level: Some(1),
            list_type: Some("bullet".to_string()),
            num_id: None,
            restart: false,
        };
        let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        // pPr is the FIRST child of the paragraph.
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        if let XmlNode::Element { children, .. } = p {
            assert_eq!(node_local(&children[0]), Some("pPr"), "pPr first: {xml}");
        } else {
            unreachable!()
        }
        // numPr is the only pPr child, carrying the bullet default numId=1.
        assert_eq!(ppr_child_names(&xml), vec!["numPr"]);
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let numpr = ppr_find_child(ppr, "numPr").expect("numPr");
        let ilvl = ppr_find_child(numpr, "ilvl").expect("ilvl");
        assert_eq!(node_attr(ilvl, "w:val"), Some("1"));
        let numid = ppr_find_child(numpr, "numId").expect("numId");
        assert_eq!(node_attr(numid, "w:val"), Some("1"));
    }

    #[test]
    fn test_set_list_props_merges_into_existing_ppr() {
        // An existing pPr keeps its children; numPr is slotted at its schema
        // position (pStyle < numPr < spacing).
        let body = concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Quote"/>"#,
            r#"<w:spacing w:before="100"/>"#,
            r#"</w:pPr><w:r><w:t>anchor</w:t></w:r></w:p>"#,
        );
        let op = PatchOp::DocxSetListProps {
            elem: ElementId::from_str("para:0"),
            level: Some(0),
            list_type: None,
            num_id: Some(2),
            restart: false,
        };
        let pkg = make_docx_with_body(body);
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_document_xml(&result.output);
        assert_eq!(ppr_child_names(&xml), vec!["pStyle", "numPr", "spacing"]);
        let doc = parse_xml(xml.as_bytes()).expect("parses");
        let p = find_element_named(&doc.root, "p").expect("para");
        let ppr = ppr_find_child(p, "pPr").expect("pPr");
        let pstyle = ppr_find_child(ppr, "pStyle").expect("pStyle survives");
        assert_eq!(node_attr(pstyle, "w:val"), Some("Quote"));
        let spacing = ppr_find_child(ppr, "spacing").expect("spacing survives");
        assert_eq!(node_attr(spacing, "w:before"), Some("100"));
        let numpr = ppr_find_child(ppr, "numPr").expect("numPr");
        let numid = ppr_find_child(numpr, "numId").expect("numId");
        assert_eq!(node_attr(numid, "w:val"), Some("2"));
    }

    /// Local names of a `w:style`'s children plus its `w:rPr` / `w:pPr`
    /// children — the schema-order assertions for docx_set_style_ext.
    fn style_child_names(xml: &str, style_id: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let doc = parse_xml(xml.as_bytes()).expect("styles.xml parses");
        let root_children = match &doc.root {
            XmlNode::Element { children, .. } => children,
            _ => panic!("bad styles root"),
        };
        let style = root_children
            .iter()
            .find(|n| node_local(n) == Some("style") && node_attr(n, "w:styleId") == Some(style_id))
            .expect("style present");
        let kids = |node: &XmlNode| -> Vec<String> {
            match node {
                XmlNode::Element { children, .. } => children
                    .iter()
                    .filter_map(node_local)
                    .map(String::from)
                    .collect(),
                _ => Vec::new(),
            }
        };
        let style_kids = kids(style);
        let rpr_kids = ppr_find_child(style, "rPr").map(kids).unwrap_or_default();
        let ppr_kids = ppr_find_child(style, "pPr").map(kids).unwrap_or_default();
        (style_kids, rpr_kids, ppr_kids)
    }

    #[test]
    fn test_set_style_ext_schema_positions() {
        // C1 fix: inside w:style the pPr lands BEFORE the rPr (CT_Style
        // order); inside the rPr the children follow CT_RPr order
        // (rFonts < b < i < color < sz < u) and inside the pPr CT_PPr order
        // (numPr < pBdr < spacing < jc) — regardless of write order.
        let pkg =
            make_docx_with_body_and_styles(r#"<w:p><w:r><w:t>hello</w:t></w:r></w:p>"#, STYLES_XML);
        let op = PatchOp::DocxSetStyleExt {
            style_id: "MyStyle".to_string(),
            name: None,
            style_type: None,
            based_on: None,
            bold: Some(true),
            italic: Some(true),
            font_name: Some("Inter".to_string()),
            font_size_pt: Some(11.0),
            color: Some("E2483A".to_string()),
            underline: Some(true),
            alignment: Some("center".to_string()),
            spacing_before_pt: Some(6.0),
            spacing_after_pt: Some(12.0),
            line_spacing: Some(1.5),
            border_color: Some("101A2E".to_string()),
            numbering_id: Some(2),
        };
        let result = DocxPatchWriter::new(&pkg, vec![op])
            .write()
            .expect("write returns Ok");
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        let xml = read_styles_xml(&result.output);
        let (style_kids, rpr_kids, ppr_kids) = style_child_names(&xml, "MyStyle");
        // CT_Style: name < pPr < rPr (the pre-C1 route appended rPr then pPr
        // at the END — pPr after rPr is schema-invalid).
        assert_eq!(style_kids, vec!["name", "pPr", "rPr"], "{style_kids:?}");
        // CT_RPr: write order was b, i, u, rFonts, sz, color.
        assert_eq!(
            rpr_kids,
            vec!["rFonts", "b", "i", "color", "sz", "u"],
            "{rpr_kids:?}"
        );
        // CT_PPr: write order was jc, spacing, pBdr, numPr.
        assert_eq!(
            ppr_kids,
            vec!["numPr", "pBdr", "spacing", "jc"],
            "{ppr_kids:?}"
        );
        // Spot-check values: 11pt → 22 half-points (w:sz is half-points);
        // spacing pt → twips; 1.5 lines → 360/240ths with rule auto.
        assert!(xml.contains(r#"w:sz w:val="22""#), "sz half-points: {xml}");
        assert!(xml.contains(r#"w:before="120""#), "spacing before: {xml}");
        assert!(xml.contains(r#"w:after="240""#), "spacing after: {xml}");
        assert!(xml.contains(r#"w:line="360""#), "line spacing: {xml}");
    }

    #[test]
    fn test_set_para_props_shading_pattern_full_st_shd_domain() {
        // Every member of the ECMA-376 ST_Shd enumeration is ACCEPTED (the
        // deferral's stated concern: no valid value falsely rejected) and
        // round-trips verbatim into w:shd/@w:val.
        assert_eq!(ST_SHD_PATTERNS.len(), 38, "ECMA-376 ST_Shd has 38 members");
        for pattern in ST_SHD_PATTERNS {
            let mut op = para_props_op("para:0");
            if let PatchOp::DocxSetParaProps {
                shading,
                shading_pattern,
                ..
            } = &mut op
            {
                *shading = Some("FFFF00".to_string());
                *shading_pattern = Some(pattern.to_string());
            }
            let xml = para_props_write(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#, op);
            let doc = parse_xml(xml.as_bytes()).expect("parses");
            let p = find_element_named(&doc.root, "p").expect("para");
            let ppr = ppr_find_child(p, "pPr").expect("pPr");
            let shd = ppr_find_child(ppr, "shd").expect("shd");
            assert_eq!(
                node_attr(shd, "w:val"),
                Some(*pattern),
                "{pattern} must round-trip"
            );
            assert_eq!(node_attr(shd, "w:fill"), Some("FFFF00"));
        }
    }

    #[test]
    fn test_set_para_props_shading_pattern_invalid_refuses() {
        // The MS-DOC Ipat names ("none", "darkHorizontal", …) are NOT ST_Shd
        // members (they name a DIFFERENT enum; ipatDkHorizontal maps to the
        // ST_Shd value horzStripe).  Honest refusal with OOX-E-089 and NO
        // mutation (INV-2) — the pre-fix route passed them straight through
        // into schema-invalid <w:shd w:val="..."> markup.
        for bad in [
            "none",
            "darkHorizontal",
            "darkVertical",
            "lightHorizontal",
            "lightVertical",
            "HorzStripe", // case-sensitive: the schema values are exact
            "pct100",     // not in the enumeration
            "",           // empty
        ] {
            let mut op = para_props_op("para:0");
            if let PatchOp::DocxSetParaProps {
                shading,
                shading_pattern,
                ..
            } = &mut op
            {
                *shading = Some("FFFF00".to_string());
                *shading_pattern = Some(bad.to_string());
            }
            let pkg = make_docx_with_body(r#"<w:p><w:r><w:t>anchor</w:t></w:r></w:p>"#);
            let result = DocxPatchWriter::new(&pkg, vec![op])
                .write()
                .expect("write returns Ok with diagnostics");
            assert!(
                result
                    .diagnostics
                    .iter()
                    .any(|d| d.code == "OOX-E-089" && d.severity == Severity::Error),
                "'{bad}' must refuse with OOX-E-089, got {:?}",
                result.diagnostics
            );
            let xml = read_document_xml(&result.output);
            assert!(
                !xml.contains("w:shd"),
                "refusal of '{bad}' must not mutate: {xml}"
            );
        }
    }
}
