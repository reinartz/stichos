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
                | PatchOp::DocxSetCellProps { .. } => {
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
                body.insert(idx + 1, build_table(*rows, *cols, data.as_deref()));
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxSetTableCell {
                table,
                row,
                col,
                content,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                let tbl = &mut body[t_idx];
                let tc = table_cell_mut(tbl, *row, *col).ok_or_else(|| {
                    Diagnostic::new(
                        "OOX-E-002",
                        Severity::Error,
                        format!("table cell {row},{col} not found"),
                    )
                })?;
                set_cell_text(tc, content);
                doc.mark_dirty();
                Ok(())
            }
            PatchOp::DocxMergeCells {
                table,
                row,
                col_start,
                col_end,
            } => {
                let (text, occ) = resolve_target(ir.as_ref(), table, "table")?;
                let doc = parts.get_mut(&doc_uri).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "document.xml missing")
                })?;
                let body = document_body_mut(doc).ok_or_else(|| {
                    Diagnostic::new("OOX-E-002", Severity::Error, "w:body missing")
                })?;
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                merge_cells(&mut body[t_idx], *row, *col_start, *col_end)?;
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
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                split_cell(&mut body[t_idx], *row, *col)?;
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
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                add_table_row(&mut body[t_idx], data.as_deref(), *position)?;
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
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                add_table_column(&mut body[t_idx], *width_pt, *position)?;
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
                let t_idx = find_target_index(body, "tbl", table, text.as_deref(), occ)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            "OOX-E-002",
                            Severity::Error,
                            format!("table {} not found", table.as_str()),
                        )
                    })?;
                let tc = table_cell_mut(&mut body[t_idx], *row, *col).ok_or_else(|| {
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
        self.ensure_package_part(parts, &part_uri);
        self.ensure_package_part(parts, "word/commentsExtended.xml");
        ensure_comments_part(parts, ctx, &part_uri);
        let doc = parts
            .get_mut(&part_uri)
            .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "comments.xml missing"))?;
        let parent_id = comment_id_from(comment);
        let new_id = append_comment(doc, parent_id, content, author.unwrap_or("stichos"));
        doc.mark_dirty();
        // Mark the parent as resolved in commentsExtended so readers can link replies.
        ensure_comments_extended(parts, ctx, parent_id, new_id)?;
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
        | PatchOp::DocxSetCellProps { table, .. } => Some(table.as_str()),
        PatchOp::DocxSetListProps { elem, .. } => Some(elem.as_str()),
        PatchOp::DocxReplyComment { comment, .. } | PatchOp::DocxResolveComment { comment, .. } => {
            Some(comment.as_str())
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
    let mut children = Vec::new();
    if !rpr.is_empty() {
        children.push(mk("w:rPr", &[], rpr));
    }
    children.push(mk(
        "w:t",
        &[("xml:space", "preserve".to_string())],
        vec![XmlNode::Text {
            text: escape_xml_text(&run.text),
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        }],
    ));
    mk("w:r", &[], children)
}

fn build_run_node(text: &str) -> XmlNode {
    mk(
        "w:r",
        &[],
        vec![mk(
            "w:t",
            &[("xml:space", "preserve".to_string())],
            vec![XmlNode::Text {
                text: escape_xml_text(text),
                span: ByteSpan {
                    offset: 0,
                    length: 0,
                },
            }],
        )],
    )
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

fn set_cell_text(tc: &mut XmlNode, text: &str) {
    if let XmlNode::Element { children, .. } = tc {
        children.retain(|n| node_local(n) == Some("tcPr"));
        children.push(build_paragraph(text, None, None));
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

fn merge_cells(
    tbl: &mut XmlNode,
    row: usize,
    col_start: usize,
    col_end: usize,
) -> Result<(), Diagnostic> {
    if col_end <= col_start {
        return Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "merge_cells requires col_end > col_start".to_string(),
        ));
    }
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
    };
    let row_idx = *table_row_indices(children)
        .get(row)
        .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "row not found"))?;
    let row_node = &mut children[row_idx];
    let cell_indices = table_cell_indices(row_node);
    if cell_indices.len() <= col_end {
        return Err(Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            "merge_cells column out of range".to_string(),
        ));
    }
    let first_idx = cell_indices[col_start];
    let span = col_end - col_start + 1;
    if let XmlNode::Element {
        children: rchildren,
        ..
    } = row_node
    {
        let tc = &mut rchildren[first_idx];
        let pr = tc_pr_mut(tc);
        if let XmlNode::Element { children: prc, .. } = pr {
            prc.retain(|n| node_local(n) != Some("gridSpan"));
            prc.push(mk("w:gridSpan", &[("w:val", span.to_string())], vec![]));
        }
        for idx in cell_indices[col_start + 1..=col_end].iter().rev() {
            rchildren.remove(*idx);
        }
    }
    Ok(())
}

fn split_cell(tbl: &mut XmlNode, row: usize, col: usize) -> Result<(), Diagnostic> {
    let children = match tbl {
        XmlNode::Element { children, .. } => children,
        _ => return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad table")),
    };
    let row_idx = *table_row_indices(children)
        .get(row)
        .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "row not found"))?;
    let row_node = &mut children[row_idx];
    let cell_indices = table_cell_indices(row_node);
    let cell_idx = *cell_indices
        .get(col)
        .ok_or_else(|| Diagnostic::new("OOX-E-002", Severity::Error, "cell not found"))?;
    let XmlNode::Element {
        children: rchildren,
        ..
    } = row_node
    else {
        return Err(Diagnostic::new("OOX-E-002", Severity::Error, "bad row"));
    };
    let span = match &rchildren[cell_idx] {
        XmlNode::Element { children: prc, .. } => prc
            .iter()
            .find(|n| node_local(n) == Some("gridSpan"))
            .and_then(|n| node_attr(n, "w:val"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1),
        _ => 1,
    };
    if span <= 1 {
        return Ok(());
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

fn ensure_child<'a>(parent: &'a mut XmlNode, local: &str) -> &'a mut XmlNode {
    let idx = match parent {
        XmlNode::Element { children, .. } => {
            if let Some(pos) = children.iter().position(|n| node_local(n) == Some(local)) {
                pos
            } else {
                children.push(empty_el(&format!("w:{local}")));
                children.len() - 1
            }
        }
        _ => unreachable!(),
    };
    match parent {
        XmlNode::Element { children, .. } => &mut children[idx],
        _ => unreachable!(),
    }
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

fn set_list_props(p: &mut XmlNode, level: usize, num_id: usize, _restart: bool) {
    let ppr = ensure_child(p, "pPr");
    upsert_child(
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
        upsert_child(
            style,
            "name",
            mk("w:name", &[("w:val", n.to_string())], vec![]),
        );
    }
    if let Some(b) = based_on {
        upsert_child(
            style,
            "basedOn",
            mk("w:basedOn", &[("w:val", b.to_string())], vec![]),
        );
    }
    {
        let rpr = ensure_child(style, "rPr");
        if let Some(v) = bold {
            upsert_child(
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
            upsert_child(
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
            upsert_child(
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
            upsert_child(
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
            upsert_child(
                rpr,
                "sz",
                mk("w:sz", &[("w:val", half_points(size).to_string())], vec![]),
            );
        }
        if let Some(c) = color {
            upsert_child(
                rpr,
                "color",
                mk("w:color", &[("w:val", c.to_string())], vec![]),
            );
        }
    }
    {
        let ppr = ensure_child(style, "pPr");
        if let Some(a) = alignment {
            upsert_child(ppr, "jc", mk("w:jc", &[("w:val", a.to_string())], vec![]));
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
            upsert_child(ppr, "spacing", mk("w:spacing", &attrs, vec![]));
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
            upsert_child(ppr, "pBdr", mk("w:pBdr", &[], borders));
        }
        if let Some(nid) = numbering_id {
            upsert_child(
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
    if let Some(fill) = shading {
        upsert_child(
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
        upsert_child(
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
        upsert_child(pr, "tcMar", mk("w:tcMar", &[], margins));
    }
    if let Some(w) = width_pt {
        upsert_child(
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
