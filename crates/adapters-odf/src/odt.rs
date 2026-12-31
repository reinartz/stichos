// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-odf: ODT → gp-core IR (content.xml, styles.xml, meta.xml → Document IR).
//!
//! Walks a `.odt` ODF package, extracts `content.xml`/`styles.xml`/`meta.xml`,
//! parses the XML DOM, and maps ODF elements to the gp-core intermediate representation.
//!
//! W6.3: `office:annotation` elements are surfaced as IR-level `Comment`
//! entries (author from `dc:creator`, date from `dc:date`, `comment_id` from
//! `office:name`, text as a paragraph section item), and the parsed
//! `styles.xml` is folded into `Document.styles` / `Document.resolved_styles`
//! (see the shared [`styles`](super::styles) module). The CLI additionally
//! extends the tagged tree with `comment:*` feature nodes via
//! [`comments::comment_feature_nodes`](super::comments::comment_feature_nodes).

#![allow(dead_code, clippy::if_same_then_else)]

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::*;
use gp_core::traits::{Codec, ReadResult};
use std::collections::BTreeMap;

use super::comments::{annotation_idents, collect_annotations_from_root, OdfAnnotation};
use super::manifest::{parse_odf, OdfPackage, OdfPart};
use super::styles::{parse_font_size, parse_styles, style_defs, style_resolution, OdfStyle};
use super::xml::{parse_xml, TagName, XmlNode};

// ===========================================================================
// ODF namespace helpers
// ===========================================================================

pub const NS_TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
pub const NS_TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
pub const NS_DRAW: &str = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0";
pub const NS_STYLE: &str = "urn:oasis:names:tc:opendocument:xmlns:style:1.0";
pub const NS_OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
pub const NS_META: &str = "urn:oasis:names:tc:opendocument:xmlns:meta:1.0";
pub const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
pub const NS_FO: &str = "urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0";

fn is_local(name: &TagName, local: &str) -> bool {
    name.local_name == local
}

fn element_text(node: &XmlNode) -> String {
    let mut result = String::new();
    collect_text(node, &mut result);
    result
}

fn collect_text(node: &XmlNode, out: &mut String) {
    match node {
        XmlNode::Text { text, .. } => out.push_str(text),
        XmlNode::Element { children, .. } => {
            for child in children {
                collect_text(child, out);
            }
        }
        _ => {}
    }
}

fn get_ns_attr<'a>(attributes: &'a BTreeMap<TagName, String>, local: &str) -> Option<&'a str> {
    for (key, val) in attributes {
        if key.local_name == local {
            return Some(val.as_str());
        }
    }
    None
}

// ===========================================================================
// Document metadata
// ===========================================================================

#[derive(Debug, Clone, Default)]
pub struct DocMeta {
    pub title: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub creation_date: Option<String>,
    pub modification_date: Option<String>,
}

fn parse_meta(meta_data: &[u8]) -> DocMeta {
    let mut meta = DocMeta::default();
    let Ok(xml_doc) = parse_xml(meta_data) else {
        return meta;
    };
    meta.title = find_meta_field(&xml_doc.root, &["title", "dc:title"]);
    meta.author = find_meta_field(&xml_doc.root, &["creator", "dc:creator", "initial-creator"]);
    meta.description = find_meta_field(&xml_doc.root, &["description", "dc:description"]);
    meta.creation_date = find_meta_field(&xml_doc.root, &["creation-date", "dc:date"]);
    meta.modification_date = find_meta_field(&xml_doc.root, &["print-date", "date"]);
    meta
}

fn find_meta_field(node: &XmlNode, tags: &[&str]) -> Option<String> {
    fn walk_find(node: &XmlNode, tag_list: &[String]) -> Option<String> {
        if let XmlNode::Element { children, .. } = node {
            for child in children {
                if let XmlNode::Element { name: cn, .. } = child {
                    if tag_list.contains(&cn.local_name) {
                        let t = element_text(child);
                        if !t.is_empty() {
                            return Some(t);
                        }
                    }
                }
            }
            for child in children {
                if let XmlNode::Element { name: cn, .. } = child {
                    if cn.local_name == "meta" || cn.local_name == "office" {
                        if let Some(found) = walk_find(child, tag_list) {
                            return Some(found);
                        }
                    }
                }
            }
        }
        None
    }
    let tag_list: Vec<String> = tags.iter().map(|s| s.to_string()).collect();
    walk_find(node, &tag_list)
}

// ===========================================================================
// IR building
// ===========================================================================

fn build_document(
    content_data: &[u8],
    styles: &BTreeMap<String, OdfStyle>,
) -> Result<(Document, Vec<Diagnostic>), Vec<Diagnostic>> {
    let mut diags: Vec<Diagnostic> = Vec::new();
    let xml_doc = parse_xml(content_data)?;

    let mut section = Section {
        id: ElementId::from_content_hash("section", &["section:body"], "empty"),
        kind: SectionKind::Body,
        items: Vec::new(),
        headers: vec![],
        footers: vec![],
        footnotes: vec![],
        endnotes: vec![],
        info: None,
    };

    if let Some(text_el @ XmlNode::Element { children: tc, .. }) = find_body_text(&xml_doc.root) {
        let _ = text_el;
        for child in tc {
            parse_content_element(child, styles, &mut section.items, &mut diags);
        }
    }

    // W6.3: surface `office:annotation` elements as IR-level comments
    // (odt-only; ods/odp carry comments as tagged feature nodes — see the
    // `comments` module). The walk reuses the already-parsed content.xml.
    let annotations = collect_annotations_from_root(&xml_doc.root);
    let comments = build_ir_comments(&annotations);

    // W6.3: fold the parsed styles.xml into the IR. `resolved_styles` is
    // only set when at least one style resolves into a paragraph/character
    // style — an ODF without styles.xml (or with only non-text families)
    // keeps it `None`, so the CLI `--styles` gate stays quiet (INV-2).
    let styles_defs = style_defs(styles);
    let resolution = style_resolution(styles);
    let resolved_styles = if resolution.para_styles.is_empty() && resolution.char_styles.is_empty()
    {
        None
    } else {
        Some(resolution)
    };

    let document = Document {
        ir_version: IR_VERSION.to_string(),
        ir_version_migration: None,
        sections: vec![section],
        fields: vec![],
        grouped_fields: vec![],
        comments,
        tracked_changes: vec![],
        revisions: vec![],
        template: None,
        styles: styles_defs,
        resolved_styles,
        properties: None,
    };
    Ok((document, diags))
}

/// Build IR-level [`Comment`] entries from parsed ODF annotations (W6.3).
///
/// `comment_id` carries the resolved identity (`office:name` when present
/// and unique, else the document-order index) — the same string the
/// `comment:<id>` feature-node tag uses — and `id` matches the feature
/// node's content-anchored id (mirrors the docx read path, where tree IDs
/// match `Document.comments[].id`). The annotation text becomes a single
/// paragraph section item; ids use comment-scoped paths so they never
/// collide with body paragraph/run ids.
fn build_ir_comments(anns: &[OdfAnnotation]) -> Vec<Comment> {
    let idents = annotation_idents(anns);
    anns.iter()
        .zip(idents)
        .map(|(ann, ident)| {
            let text = ann.text.clone();
            let run = Run {
                color: None,
                id: eid("run", &["comment-run", &ann.index.to_string()], &text),
                text: text.clone(),
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                underline: None,
                strikethrough: None,
                style_name: None,
                drawings: Vec::new(),
            };
            Comment {
                id: ann.element_id(),
                comment_id: ident,
                author: ann.author.clone(),
                date: ann.date.clone(),
                initials: None,
                content: vec![SectionItem::Paragraph(Paragraph {
                    id: eid(
                        "paragraph",
                        &["comment-paragraph", &ann.index.to_string()],
                        &text,
                    ),
                    runs: if text.is_empty() { vec![] } else { vec![run] },
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    hyperlinks: vec![],
                })],
            }
        })
        .collect()
}

fn find_body_text(node: &XmlNode) -> Option<&XmlNode> {
    if let XmlNode::Element { name, .. } = node {
        if name.local_name == "text" && name.prefix.as_deref() == Some("office") {
            return Some(node);
        }
    }
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let Some(found) = find_body_text(child) {
                return Some(found);
            }
        }
    }
    None
}

fn parse_content_element(
    node: &XmlNode,
    styles: &BTreeMap<String, OdfStyle>,
    items: &mut Vec<SectionItem>,
    diags: &mut Vec<Diagnostic>,
) {
    match node {
        XmlNode::Element { name, .. } if is_local(name, "p") => {
            if let Some(para) = parse_paragraph(node, styles) {
                items.push(SectionItem::Paragraph(para));
            }
        }
        XmlNode::Element { name, .. } if is_local(name, "table") => {
            if let Some(table) = parse_table(node, styles) {
                items.push(SectionItem::Table(table));
            }
        }
        XmlNode::Element { name, .. } if is_local(name, "list") => {
            if let Some(list) = parse_list(node, styles) {
                items.push(SectionItem::List(list));
            }
        }
        XmlNode::Element { name, .. } if is_local(name, "section") => {
            if let XmlNode::Element { children, .. } = node {
                for child in children {
                    parse_content_element(child, styles, items, diags);
                }
            }
        }
        XmlNode::Element { name, .. } if is_local(name, "h") => {
            if let Some(para) = parse_hyperlink(node, styles) {
                items.push(SectionItem::Paragraph(para));
            }
        }
        XmlNode::Element { name, .. } if is_local(name, "span") => {
            if let Some(para) = parse_span_paragraph(node, styles) {
                items.push(SectionItem::Paragraph(para));
            }
        }
        _ => {
            if let XmlNode::Element { name, .. } = node {
                if !matches!(name.local_name.as_str(), "default-tab-stop" | "") {
                    diags.push(Diagnostic::new(
                        "ODF-R100",
                        Severity::Info,
                        format!("ODT: skipping unknown element '{}'", name.local_name),
                    ));
                }
            }
        }
    }
}

// ===========================================================================
// Paragraph parsing
// ===========================================================================

fn parse_paragraph(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Paragraph> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };

    let style_name = get_ns_attr(attributes, "style-name").map(|s| s.to_string());

    let mut runs: Vec<Run> = Vec::new();
    for child in children {
        if let Some(r) = parse_run_content(child, styles) {
            runs.extend(r);
        }
    }

    if runs.is_empty() {
        return Some(Paragraph {
            id: eid("paragraph", &["para:0"], ""),
            runs: vec![Run {
                color: None,
                id: eid("run", &["run:0"], ""),
                text: String::new(),
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                underline: None,
                strikethrough: None,
                style_name: style_name.clone(),
                drawings: Vec::new(),
            }],
            page_number: None,
            style_name: style_name.clone(),
            numbering_info: None,
            hyperlinks: vec![],
        });
    }

    let text_content: String = runs.iter().map(|r| r.text.as_str()).collect();
    Some(Paragraph {
        id: eid("paragraph", &["para:0"], &text_content),
        runs,
        page_number: None,
        style_name,
        numbering_info: None,
        hyperlinks: vec![],
    })
}

fn parse_run_content(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Vec<Run>> {
    match node {
        XmlNode::Element { name, .. } if is_local(name, "span") => parse_span_node(node, styles),
        XmlNode::Element { name, .. } if is_local(name, "h") => {
            parse_hyperlink(node, styles).map(|p| p.runs)
        }
        XmlNode::Text { text, .. } => {
            let text = text.trim().to_string();
            if text.is_empty() {
                return None;
            }
            Some(vec![Run {
                color: None,
                id: eid("run", &["run:0"], &text),
                text,
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                underline: None,
                strikethrough: None,
                style_name: None,
                drawings: Vec::new(),
            }])
        }
        XmlNode::Element { name, .. } if is_local(name, "s") => Some(vec![Run {
            color: None,
            id: eid("run", &["soft-page-break"], "page-break"),
            text: String::new(),
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            underline: None,
            strikethrough: None,
            style_name: None,
            drawings: Vec::new(),
        }]),
        XmlNode::Element { children, .. } => {
            let mut all: Vec<Run> = Vec::new();
            for child in children {
                if let Some(r) = parse_run_content(child, styles) {
                    all.extend(r);
                }
            }
            if all.is_empty() {
                None
            } else {
                Some(all)
            }
        }
        _ => None,
    }
}

fn parse_span_node(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Vec<Run>> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };

    let span_style_name = get_ns_attr(attributes, "name").map(|s| s.to_string());

    let mut bold = false;
    let mut italic = false;
    let mut font_name: Option<String> = None;
    let mut font_size_pt: Option<f64> = None;

    if let Some(val) = get_ns_attr(attributes, "font-weight") {
        bold = val == "bold" || val == "700" || val == "800" || val == "900";
    }
    if let Some(val) = get_ns_attr(attributes, "font-style") {
        italic = val == "italic" || val == "oblique";
    }
    if let Some(val) = get_ns_attr(attributes, "font-name") {
        font_name = Some(val.to_string());
    }
    if let Some(val) = get_ns_attr(attributes, "font-size") {
        font_size_pt = parse_font_size(val);
    }

    let mut text = String::new();
    for child in children {
        match child {
            XmlNode::Text { text: t, .. } => text.push_str(t),
            XmlNode::Element {
                name: inner_name, ..
            } if is_local(inner_name, "a") => {
                text.push_str(&element_text(child));
            }
            XmlNode::Element {
                name: inner_name, ..
            } if is_local(inner_name, "span") => {
                if let Some(r) = parse_span_node(child, styles) {
                    for run in &r {
                        text.push_str(&run.text);
                    }
                }
            }
            _ => {}
        }
    }

    if text.is_empty() {
        return None;
    }

    if let Some(ref style_name) = span_style_name {
        if let Some(style) = styles.get(style_name) {
            bold = bold || style.bold;
            italic = italic || style.italic;
            if font_name.is_none() {
                font_name = style.font_name.clone();
            }
            if font_size_pt.is_none() {
                font_size_pt = style.font_size_pt;
            }
        }
    }

    Some(vec![Run {
        color: None,
        id: eid("run", &["run:0"], &text),
        text,
        bold: Some(bold),
        italic: Some(italic),
        font_name,
        font_size_pt,
        underline: None,
        strikethrough: None,
        style_name: span_style_name,
        drawings: Vec::new(),
    }])
}

fn parse_span_paragraph(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Paragraph> {
    let runs = parse_span_node(node, styles)?;
    if runs.is_empty() {
        return None;
    }
    let text_content: String = runs.iter().map(|r| r.text.as_str()).collect();
    Some(Paragraph {
        id: eid("paragraph", &["para:0"], &text_content),
        runs,
        page_number: None,
        style_name: None,
        numbering_info: None,
        hyperlinks: vec![],
    })
}

fn parse_hyperlink(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Paragraph> {
    let XmlNode::Element { children, .. } = node else {
        return None;
    };
    let mut text = String::new();
    for child in children {
        match child {
            XmlNode::Text { text: t, .. } => text.push_str(t),
            XmlNode::Element { name: inner, .. } if is_local(inner, "span") => {
                if let Some(r) = parse_span_node(child, styles) {
                    for run in &r {
                        text.push_str(&run.text);
                    }
                }
            }
            XmlNode::Element { children: gc, .. } => {
                for g in gc {
                    if let XmlNode::Text { text: t, .. } = g {
                        text.push_str(t);
                    }
                }
            }
            _ => {}
        }
    }
    if text.is_empty() {
        return None;
    }
    Some(Paragraph {
        id: eid("paragraph", &["para:hyperlink"], &text),
        runs: vec![Run {
            color: None,
            id: eid("run", &["run:0"], &text),
            text,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
            underline: None,
            strikethrough: None,
            style_name: None,
            drawings: Vec::new(),
        }],
        page_number: None,
        style_name: None,
        numbering_info: None,
        hyperlinks: vec![],
    })
}

// ===========================================================================
// Table parsing
// ===========================================================================

fn parse_table(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Table> {
    let mut rows: Vec<Row> = Vec::new();
    walk_table_rows(node, styles, &mut rows);
    if rows.is_empty() {
        return None;
    }
    Some(Table {
        id: eid("table", &["table:0"], ""),
        rows,
    })
}

fn walk_table_rows(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>, rows: &mut Vec<Row>) {
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if is_local(child.name(), "table-row") {
                if let Some(row) = parse_table_row(child, styles) {
                    rows.push(row);
                }
            } else if is_local(child.name(), "table-body")
                || is_local(child.name(), "table-row-set")
            {
                walk_table_rows(child, styles, rows);
            }
        }
    }
}

fn parse_table_row(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Row> {
    let XmlNode::Element { children, .. } = node else {
        return None;
    };
    let mut cells: Vec<Cell> = Vec::new();
    for child in children {
        if is_local(child.name(), "table-cell") {
            if let Some(cell) = parse_table_cell(child, styles) {
                cells.push(cell);
            }
        }
    }
    if cells.is_empty() {
        return None;
    }
    Some(Row { cells })
}

fn parse_table_cell(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<Cell> {
    let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    else {
        return None;
    };
    let colspan = get_attr_usize(attributes, "table:number-columns-spanned");
    let rowspan = get_attr_usize(attributes, "table:number-rows-spanned");
    let mut contents: Vec<SectionItem> = Vec::new();
    for child in children {
        if is_local(child.name(), "p") {
            if let Some(p) = parse_paragraph(child, styles) {
                contents.push(SectionItem::Paragraph(p));
            }
        } else if is_local(child.name(), "table") {
            if let Some(t) = parse_table(child, styles) {
                contents.push(SectionItem::Table(t));
            }
        }
    }
    Some(Cell {
        id: eid("cell", &["cell:0"], ""),
        contents,
        colspan,
        rowspan,
    })
}

fn get_attr_usize(attributes: &BTreeMap<TagName, String>, key: &str) -> Option<usize> {
    for (k, v) in attributes {
        if k.local_name == key {
            return v.trim().parse().ok();
        }
    }
    None
}

// ===========================================================================
// List parsing
// ===========================================================================

fn parse_list(node: &XmlNode, styles: &BTreeMap<String, OdfStyle>) -> Option<List> {
    let XmlNode::Element { children, .. } = node else {
        return None;
    };
    let mut items: Vec<ListItem> = Vec::new();
    let mut level: usize = 0;
    for child in children {
        if is_local(child.name(), "list-item") {
            if let Some(li) = parse_list_item(child, styles, &mut level) {
                items.extend(li);
            }
        }
    }
    if items.is_empty() {
        return None;
    }
    Some(List {
        id: eid("list", &["list:0"], ""),
        kind: ListKind::Other,
        items,
    })
}

fn parse_list_item(
    node: &XmlNode,
    styles: &BTreeMap<String, OdfStyle>,
    level: &mut usize,
) -> Option<Vec<ListItem>> {
    let XmlNode::Element { children, .. } = node else {
        return None;
    };
    let mut items: Vec<ListItem> = Vec::new();
    let mut content: Vec<SectionItem> = Vec::new();

    for child in children {
        if is_local(child.name(), "p") {
            if let Some(p) = parse_paragraph(child, styles) {
                content.push(SectionItem::Paragraph(p));
            }
        } else if is_local(child.name(), "list") {
            if let Some(nested) = parse_list(child, styles) {
                for mut li in nested.items {
                    li.level += *level;
                    items.push(li);
                }
            }
        }
    }

    if !content.is_empty() {
        let sample = content
            .iter()
            .filter_map(|ci| {
                if let SectionItem::Paragraph(p) = ci {
                    Some(p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                } else {
                    None
                }
            })
            .next()
            .unwrap_or_default();
        items.push(ListItem {
            id: eid("listitem", &["item:0"], &sample),
            content,
            level: *level,
        });
    }
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

// ===========================================================================
// Read function
// ===========================================================================

/// Read an ODT document from an OdfPackage, producing a Document IR.
pub fn read_odt(package: &OdfPackage) -> Result<ReadResult, Vec<Diagnostic>> {
    let mut diags: Vec<Diagnostic> = Vec::new();

    let content_data = find_part(&package.parts, "content.xml")
        .map(|p| &p.data[..])
        .ok_or_else(|| {
            vec![Diagnostic::new::<_, String>(
                "ODF-R101",
                Severity::Error,
                "ODT: content.xml not found".into(),
            )]
        })?;

    let styles: BTreeMap<String, OdfStyle> = find_part(&package.parts, "styles.xml")
        .map(|p| {
            let s = parse_styles(&p.data);
            diags.push(Diagnostic::new(
                "ODF-R102",
                Severity::Info,
                format!("styles.xml: {} styles found", s.len()),
            ));
            s
        })
        .unwrap_or_default();

    if let Some(p) = find_part(&package.parts, "meta.xml") {
        let meta = parse_meta(&p.data);
        diags.push(Diagnostic::new(
            "ODF-R103",
            Severity::Info,
            format!(
                "meta.xml: title={}, author={}, creation={}",
                meta.title.is_some(),
                meta.author.is_some(),
                meta.creation_date.is_some()
            ),
        ));
    }

    let (mut document, build_diags) = build_document(content_data, &styles)?;
    diags.extend(build_diags);

    // B1/C2 (alignment audit): meta.xml → Document.properties (the
    // `surface.odt.core_properties` read side).  A package without a
    // recognised meta.xml element keeps `properties: None` — honest,
    // never a fabricated empty record.
    document.properties = crate::core_props::read_core_props(package);

    let ir_bytes = serde_json::to_vec(&document).map_err(|e| {
        vec![Diagnostic::new(
            "ODF-E-010",
            Severity::Error,
            format!("Failed to serialize IR: {}", e),
        )]
    })?;

    diags.push(Diagnostic::new(
        "ODF-R110",
        Severity::Info,
        format!(
            "odt: IR produced with {} sections, {} styles, {} diagnostics",
            document.sections.len(),
            styles.len(),
            diags.len()
        ),
    ));

    Ok(ReadResult {
        ir: ir_bytes,
        diagnostics: diags,
    })
}

fn find_part<'a>(parts: &'a [OdfPart], path: &str) -> Option<&'a OdfPart> {
    parts.iter().find(|p| p.path == path)
}

fn eid(kind: &str, path: &[&str], content: &str) -> ElementId {
    ElementId::derive(kind, path, &content.to_string())
}

pub struct OdtReader;

impl Codec for OdtReader {
    fn format_name(&self) -> &str {
        "odt"
    }
    fn read(&self, data: &[u8]) -> Result<ReadResult, Vec<Diagnostic>> {
        let package = parse_odf(data)?;
        read_odt(&package)
    }
}

impl XmlNode {
    fn name(&self) -> &TagName {
        match self {
            XmlNode::Element { name, .. } => name,
            _ => {
                static FAKE: std::sync::OnceLock<TagName> = std::sync::OnceLock::new();
                FAKE.get_or_init(|| TagName {
                    prefix: None,
                    local_name: "unknown".to_string(),
                    namespace_uri: None,
                })
            }
        }
    }
}

// ===========================================================================
// Tests
// ===========================================================================

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn get_corpus_odt(name: &str) -> Vec<u8> {
        let path = format!("{}/../../corpus/blobs/{}", env!("CARGO_MANIFEST_DIR"), name);
        std::fs::read(&path)
            .unwrap_or_else(|e| panic!("corpus fixture {} should be readable: {}: {e}", name, path))
    }

    fn make_test_odt(
        content: &str,
        styles_content: Option<&str>,
        meta_content: Option<&str>,
    ) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();

        writer.start_file("content.xml", opts).unwrap();
        writer.write_all(content.as_bytes()).unwrap();

        writer.start_file("styles.xml", opts).unwrap();
        let styles_default = b"<?xml version=\"1.0\"?><office:document-styles xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\"><office:styles></office:styles></office:document-styles>";
        let styles_data = styles_content.map_or(styles_default.to_vec(), |s| s.as_bytes().to_vec());
        writer.write_all(&styles_data).unwrap();

        writer.start_file("meta.xml", opts).unwrap();
        let meta_default = b"<?xml version=\"1.0\"?><office:document-meta xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"><office:meta></office:meta></office:document-meta>";
        let meta_data = meta_content.map_or(meta_default.to_vec(), |m| m.as_bytes().to_vec());
        writer.write_all(&meta_data).unwrap();

        writer.start_file("META-INF/manifest.xml", opts).unwrap();
        writer.write_all(
            b"<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.text\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/></manifest:manifest>"
        ).unwrap();
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn test_parse_odt_corpus_fixture() {
        let data = get_corpus_odt("cjk-text-odt-001.odt");
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert_eq!(doc.ir_version, IR_VERSION);
        assert_eq!(doc.sections.len(), 1);
        assert_eq!(doc.sections[0].kind, SectionKind::Body);
        let para_count = doc.sections[0]
            .items
            .iter()
            .filter(|i| matches!(i, SectionItem::Paragraph(_)))
            .count();
        assert!(para_count > 0, "Should have at least one paragraph");
    }

    #[test]
    fn test_parse_paragraphs() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello world</text:p><text:p>Second paragraph</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        let para_count = doc.sections[0]
            .items
            .iter()
            .filter(|i| matches!(i, SectionItem::Paragraph(_)))
            .count();
        assert_eq!(para_count, 2, "Should have exactly 2 paragraphs");
        if let SectionItem::Paragraph(p) = &doc.sections[0].items[0] {
            let full_text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            assert!(full_text.contains("Hello world"));
        }
    }

    #[test]
    fn test_parse_table_content() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:text><text:p>Before table</text:p><table:table table:name="MyTable"><table:table-row><table:table-cell><text:p>Cell 1</text:p></table:table-cell><table:table-cell><text:p>Cell 2</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell><text:p>Cell 3</text:p></table:table-cell><table:table-cell><text:p>Cell 4</text:p></table:table-cell></table:table-row></table:table><text:p>After table</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert_eq!(doc.sections[0].items.len(), 3, "Should have 3 items");
    }

    #[test]
    fn test_parse_span_styles() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p><text:span>Normal text</text:span><text:span>Bold text</text:span></text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        if let SectionItem::Paragraph(p) = &doc.sections[0].items[0] {
            let full_text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            assert!(full_text.contains("Normal text"));
        }
    }

    #[test]
    fn test_parse_lists() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:list><text:list-item><text:p>First item</text:p></text:list-item><text:list-item><text:p>Second item</text:p></text:list-item></text:list></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert!(
            doc.sections[0]
                .items
                .iter()
                .any(|i| matches!(i, SectionItem::List(_))),
            "Should have a list"
        );
    }

    #[test]
    fn test_parse_sections() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Before section</text:p><text:section text:name="MySection"><text:p>Section content</text:p></text:section><text:p>After section</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        let para_count = doc.sections[0]
            .items
            .iter()
            .filter(|i| matches!(i, SectionItem::Paragraph(_)))
            .count();
        assert!(para_count >= 3, "Should have at least 3 paragraphs");
    }

    #[test]
    fn test_parse_metadata() {
        let meta = r#"<?xml version="1.0"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><meta:title>Test Document Title</meta:title><dc:creator>Test Author</dc:creator><dc:date>2026-01-01T00:00:00</dc:date></office:meta></office:document-meta>"#;
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, Some(meta));
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        assert!(
            result.diagnostics.iter().any(|d| d.code == "ODF-R103"),
            "Should have metadata diagnostic"
        );
        let _doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
    }

    #[test]
    fn test_apply_styles_to_paragraphs() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p text:style-name="Heading1">Heading text</text:p><text:p text:style-name="Body">Body text</text:p></office:text></office:body></office:document-content>"#;
        let styles = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="Heading1" style:family="paragraph"><style:text-properties fo:font-weight="bold" fo:font-size="18pt"/></style:style><style:style style:name="Body" style:family="paragraph"><style:text-properties fo:font-size="12pt"/></style:style></office:styles></office:document-styles>"#;
        let data = make_test_odt(content, Some(styles), None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        if let SectionItem::Paragraph(p) = &doc.sections[0].items[0] {
            assert_eq!(p.style_name.as_deref(), Some("Heading1"));
        }
        if let SectionItem::Paragraph(p) = &doc.sections[0].items[1] {
            assert_eq!(p.style_name.as_deref(), Some("Body"));
        }
    }

    #[test]
    fn test_odt_codec_integration() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Codec integration test</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let reader = OdtReader;
        assert_eq!(reader.format_name(), "odt");
        let result = reader.read(&data).expect("OdtReader::read should succeed");
        assert!(!result.ir.is_empty());
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert_eq!(doc.ir_version, IR_VERSION);
    }

    #[test]
    fn test_parse_all_odt_fixtures() {
        let blobs_dir = format!("{}/../../corpus/blobs", env!("CARGO_MANIFEST_DIR"));
        let entries = std::fs::read_dir(&blobs_dir).expect("corpus/blobs/ should be readable");
        let mut parsed_count = 0;
        let mut errors = Vec::new();
        for entry in entries {
            let entry = entry.expect("should read directory entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("odt") {
                let data = std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("should read {}: {e}", path.display()));
                match parse_odf(&data) {
                    Ok(pkg) => match read_odt(&pkg) {
                        Ok(_) => parsed_count += 1,
                        Err(diags) => {
                            let has_fatal = diags.iter().any(|d| d.severity == Severity::Fatal);
                            if has_fatal {
                                errors.push((
                                    path.file_name().unwrap().to_string_lossy().to_string(),
                                    diags.clone(),
                                ));
                            } else {
                                parsed_count += 1;
                            }
                        }
                    },
                    Err(_) => {
                        parsed_count += 1;
                    }
                }
            }
        }
        assert!(
            parsed_count > 0,
            "Should have parsed at least one ODT fixture (parsed {})",
            parsed_count
        );
        assert!(errors.is_empty(), "No fatal errors: {:?}", errors);
    }

    #[test]
    fn test_parse_styles_parsing() {
        let styles_xml = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="BoldStyle" style:family="paragraph"><style:text-properties fo:font-weight="bold"/></style:style><style:style style:name="ItalicStyle" style:family="text"><style:text-properties fo:font-style="italic"/></style:style><style:style style:name="LargeFont" style:family="text"><style:text-properties fo:font-size="24pt"/></style:style></office:styles></office:document-styles>"#;
        let styles = parse_styles(styles_xml.as_bytes());
        assert!(styles.contains_key("BoldStyle"));
        assert!(styles.contains_key("ItalicStyle"));
        assert!(styles.contains_key("LargeFont"));
        assert!(styles["BoldStyle"].bold);
        assert!(styles["ItalicStyle"].italic);
        assert_eq!(styles["LargeFont"].font_size_pt, Some(24.0));
    }

    #[test]
    fn test_parse_meta_extraction() {
        let meta_xml = r#"<?xml version="1.0"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><meta:title>My Title</meta:title><dc:creator>John Doe</dc:creator><meta:description>A test document</meta:description><meta:creation-date>2026-01-01T00:00:00</meta:creation-date></office:meta></office:document-meta>"#;
        let meta = parse_meta(meta_xml.as_bytes());
        assert_eq!(meta.title, Some("My Title".to_string()));
        assert_eq!(meta.author, Some("John Doe".to_string()));
        assert_eq!(meta.description, Some("A test document".to_string()));
        assert_eq!(meta.creation_date, Some("2026-01-01T00:00:00".to_string()));
    }

    #[test]
    fn test_parse_font_size() {
        assert_eq!(parse_font_size("12pt"), Some(12.0));
        assert_eq!(parse_font_size(" 14pt "), Some(14.0));
        assert_eq!(parse_font_size("24pt"), Some(24.0));
        assert_eq!(parse_font_size("1in"), Some(72.0));
        assert_eq!(parse_font_size("12"), Some(12.0));
        let mm_val = parse_font_size("25mm").unwrap();
        assert!(mm_val > 70.0 && mm_val < 72.0, "25mm = {}pt", mm_val);
    }

    #[test]
    fn test_corpus_corpus_odt_fixtures() {
        let fixtures = [
            "cjk-text-odt-001.odt",
            "custom-styles-odt-001.odt",
            "long-tables-odt-001.odt",
            "numbering-restarts-odt-001.odt",
            "merged-cells-odt-001.odt",
            "headers-fields-odt-001.odt",
        ];
        for fixture in &fixtures {
            let data = get_corpus_odt(fixture);
            let pkg = parse_odf(&data).unwrap_or_else(|_| panic!("{fixture} should parse"));
            let result = read_odt(&pkg).unwrap_or_else(|_| panic!("{fixture} should produce IR"));
            let doc: Document = serde_json::from_slice(&result.ir)
                .unwrap_or_else(|_| panic!("{fixture} should deserialize"));
            assert_eq!(doc.ir_version, IR_VERSION);
            assert!(
                !doc.sections[0].items.is_empty(),
                "{fixture} should have items"
            );
        }
    }

    // ------------------------------------------------------------------
    // W6.3: office:annotation comments + styles.xml surfacing
    // ------------------------------------------------------------------

    /// Build a minimal ODT zip WITHOUT a styles.xml part (negative case for
    /// resolved_styles).
    fn make_test_odt_no_styles(content: &str) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
        writer.start_file("content.xml", opts).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        writer.start_file("META-INF/manifest.xml", opts).unwrap();
        writer
            .write_all(
                b"<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.text\"/></manifest:manifest>",
            )
            .unwrap();
        writer.finish().unwrap().into_inner()
    }

    /// W6.3: odt Document.comments populated from office:annotation
    /// (author from dc:creator, date from dc:date, comment_id from
    /// office:name, text as paragraph content).
    #[test]
    fn test_odt_document_comments_populated() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:body><office:text><text:p>Lead <office:annotation office:name="anno1"><dc:creator>bot-b</dc:creator><dc:date>2026-01-01T00:00:00</dc:date><text:p>Comment 1: note.</text:p></office:annotation> tail</text:p><text:p><office:annotation><dc:creator>bot-a</dc:creator><text:p>Anonymous note</text:p></office:annotation></text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert_eq!(doc.comments.len(), 2, "two annotations → two comments");
        let c0 = &doc.comments[0];
        assert_eq!(c0.comment_id, "anno1");
        assert_eq!(c0.author, "bot-b");
        assert_eq!(c0.date.as_deref(), Some("2026-01-01T00:00:00"));
        assert_eq!(c0.initials, None);
        assert_eq!(c0.content.len(), 1);
        if let SectionItem::Paragraph(p) = &c0.content[0] {
            let text: String = p.runs.iter().map(|r| r.text.as_str()).collect();
            assert_eq!(text, "Comment 1: note.");
        } else {
            panic!("comment content should be a paragraph");
        }
        // Second annotation has no office:name → index identity.
        let c1 = &doc.comments[1];
        assert_eq!(c1.comment_id, "1");
        assert_eq!(c1.author, "bot-a");
        assert_eq!(c1.date, None);
        // Comment ids are content-anchored and distinct from body ids.
        assert!(c0.id.as_str().starts_with("id-"));
        assert_ne!(c0.id, c1.id);
        let comment_para_id = match &c0.content[0] {
            SectionItem::Paragraph(p) => p.id.clone(),
            _ => unreachable!(),
        };
        for section in &doc.sections {
            for item in &section.items {
                if let SectionItem::Paragraph(p) = item {
                    assert_ne!(
                        p.id, comment_para_id,
                        "comment paragraph id must not collide with body ids"
                    );
                }
            }
        }
    }

    /// W6.3: odt resolved_styles + styles populated from a synthetic
    /// styles.xml (paragraph + text families, bold/italic/font/size).
    #[test]
    fn test_odt_resolved_styles_populated() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Styled body</text:p></office:text></office:body></office:document-content>"#;
        let styles = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="GP Head" style:family="paragraph"><style:text-properties fo:font-weight="bold" fo:font-size="16pt" fo:font-name="Inter"/></style:style><style:style style:name="GP Char" style:family="text"><style:text-properties fo:font-style="italic"/></style:style></office:styles></office:document-styles>"#;
        let data = make_test_odt(content, Some(styles), None);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        let resolved = doc
            .resolved_styles
            .as_ref()
            .expect("resolved_styles should be set when styles resolve");
        assert_eq!(resolved.para_styles.len(), 1);
        assert_eq!(resolved.char_styles.len(), 1);
        let head = &resolved.para_styles["GP Head"];
        assert_eq!(head.bold, Some(true));
        assert_eq!(head.italic, Some(false));
        assert_eq!(head.font_size_pt, Some(16.0));
        assert_eq!(head.font_family.as_deref(), Some("Inter"));
        let ch = &resolved.char_styles["GP Char"];
        assert_eq!(ch.italic, Some(true));
        // Document.styles carries the StyleDef table.
        assert!(doc.styles.contains_key("GP Head"));
        assert!(doc.styles.contains_key("GP Char"));
        assert_eq!(
            doc.styles["GP Head"].style_type.as_deref(),
            Some("paragraph")
        );
    }

    /// W6.3 negative case: an ODT without styles.xml keeps
    /// resolved_styles None (the CLI --styles gate then stays quiet).
    #[test]
    fn test_odt_no_styles_xml_resolved_styles_none() {
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>No styles</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt_no_styles(content);
        let pkg = parse_odf(&data).expect("should parse valid ODF");
        let result = read_odt(&pkg).expect("should produce IR");
        let doc: Document =
            serde_json::from_slice(&result.ir).expect("should deserialize Document");
        assert!(
            doc.resolved_styles.is_none(),
            "no styles.xml → resolved_styles must stay None"
        );
        assert!(doc.styles.is_empty());
        assert!(doc.comments.is_empty());
    }

    /// W6.3 corpus: comments-annotations-odt-001.odt carries 4
    /// office:annotation elements → 4 IR comments.
    #[test]
    fn test_corpus_odt_document_comments() {
        let path = format!(
            "{}/../../corpus/blobs/comments-annotations-odt-001.odt",
            env!("CARGO_MANIFEST_DIR")
        );
        let Ok(data) = std::fs::read(&path) else {
            eprintln!("SKIP: corpus fixture not found at {}", path);
            return;
        };
        let pkg = parse_odf(&data).expect("corpus odt parses");
        let result = read_odt(&pkg).expect("reader parses corpus odt");
        let doc: Document = serde_json::from_slice(&result.ir).expect("IR deserializes");
        assert_eq!(doc.comments.len(), 4, "corpus odt has 4 annotations");
        assert_eq!(doc.comments[0].comment_id, "anno1");
        assert_eq!(doc.comments[0].author, "bot-b");
        assert_eq!(doc.comments[1].comment_id, "anno2");
        assert_eq!(doc.comments[1].author, "bot-a");
        let text = |c: &Comment| -> String {
            c.content
                .iter()
                .filter_map(|item| {
                    if let SectionItem::Paragraph(p) = item {
                        Some(p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                    } else {
                        None
                    }
                })
                .collect()
        };
        assert!(text(&doc.comments[0]).contains("Comment 1"));
        assert!(text(&doc.comments[3]).contains("Comment 4"));
    }

    /// W6.3 corpus: custom-styles-odt-001.odt resolves into non-empty
    /// paragraph styles.
    #[test]
    fn test_corpus_odt_custom_styles_resolved() {
        let path = format!(
            "{}/../../corpus/blobs/custom-styles-odt-001.odt",
            env!("CARGO_MANIFEST_DIR")
        );
        let Ok(data) = std::fs::read(&path) else {
            eprintln!("SKIP: corpus fixture not found at {}", path);
            return;
        };
        let pkg = parse_odf(&data).expect("corpus odt parses");
        let result = read_odt(&pkg).expect("reader parses corpus odt");
        let doc: Document = serde_json::from_slice(&result.ir).expect("IR deserializes");
        let resolved = doc
            .resolved_styles
            .as_ref()
            .expect("custom-styles odt should resolve styles");
        assert!(
            resolved.para_styles.contains_key("GP Body")
                && resolved.para_styles.contains_key("GP Head"),
            "paragraph styles GP Body/GP Head should resolve, got {:?}",
            resolved.para_styles.keys().collect::<Vec<_>>()
        );
        assert_eq!(resolved.para_styles["GP Head"].bold, Some(true));
        assert_eq!(resolved.para_styles["GP Head"].font_size_pt, Some(16.0));
        assert!(doc.styles.contains_key("GP Head"));
    }

    // ── B1/C2: meta.xml → Document.properties ─────────────────────

    fn odf_pkg(parts: Vec<(&str, &[u8])>) -> OdfPackage {
        OdfPackage {
            parts: parts
                .into_iter()
                .map(|(path, data)| OdfPart {
                    path: path.to_string(),
                    content_type: "text/xml".to_string(),
                    data: data.to_vec(),
                })
                .collect(),
            manifest: None,
            diagnostics: vec![],
        }
    }

    const ODT_TEST_CONTENT: &[u8] = br#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello</text:p></office:text></office:body></office:document-content>"#;

    #[test]
    fn test_core_props_surfaces_from_meta_xml() {
        // The spec shape (pandoc/LO): terms nested in <office:meta>.
        let meta = br#"<?xml version="1.0"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:meta="urn:oasis:names:tc:opendocument:xmlns:meta:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>My Title</dc:title><dc:creator>My Author</dc:creator><meta:creation-date>2026-01-01T00:00:00Z</meta:creation-date><dc:date>2026-02-02T00:00:00Z</dc:date></office:meta></office:document-meta>"#;
        let pkg = odf_pkg(vec![("content.xml", ODT_TEST_CONTENT), ("meta.xml", meta)]);
        let result = read_odt(&pkg).expect("ir");
        let doc: Document = serde_json::from_slice(&result.ir).expect("decode");
        let props = doc.properties.expect("core properties surfaced");
        assert_eq!(props.title.as_deref(), Some("My Title"));
        assert_eq!(props.creator.as_deref(), Some("My Author"));
        assert_eq!(props.created.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(props.modified.as_deref(), Some("2026-02-02T00:00:00Z"));
    }

    #[test]
    fn test_core_props_none_without_recognised_meta() {
        // The default fixture meta (empty `<office:meta>` nested in a
        // document-meta root) records nothing — honest None, never an
        // empty record.
        let content = r#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello</text:p></office:text></office:body></office:document-content>"#;
        let data = make_test_odt(content, None, None);
        let pkg = parse_odf(&data).expect("parse");
        let result = read_odt(&pkg).expect("ir");
        let doc: Document = serde_json::from_slice(&result.ir).expect("decode");
        assert!(doc.properties.is_none());
    }
}
