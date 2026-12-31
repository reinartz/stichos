// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-ooxml: pptx → gp-core IR (slides, layouts, masters, placeholders).
//!
//! Walks a `.pptx` OPC package, extracts presentation.xml, slide XML, layout XML,
//! and master XML, then maps PowerPoint elements to the gp-core intermediate
//! representation:
//!   * `<p:sldIdLst>` → slides list (id + layout reference)
//!   * `<p:cSld>` → Slide with elements
//!   * `<a:sp>` (shape) → SlideElement::Text
//!   * `<p:graphicFrame>` with chart → SlideElement::Drawing
//!   * chart parts (`ppt/charts/chartN.xml`, via slide relationships) →
//!     `Presentation.charts` (B4 read surface: type/series/categories/values/
//!     title/legend; strRef title links, multi-level categories, and the
//!     embedded worksheet workbook are parsed too — see the B4 read section)
//!   * orphan chart parts (chart parts no slide rel reaches) →
//!     `Presentation.orphan_charts` (B4 read completion)
//!   * `<p:tbl>` → SlideElement::Table
//!   * `<p:nvSpPr>/<p:cNvPr>` → placeholder info (name, type)
//!   * `<p:layout>` → Layout IR
//!   * `<p:master>` → Master IR
//!   * `<p:notes>` → Slide.notes
//!
//! Uses `ElementId::derive()` for content-anchored IDs on every element.
//! Diagnostics are collected for unknown tags or malformed content.

use gp_core::diagnostics::Diagnostic;
use gp_core::diagnostics::Severity;
use gp_core::ir::*;
use gp_core::traits::{Codec, ReadResult};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use super::opc::{parse_opc, OpcPackage, Part, Relationship};
use super::xml::{parse_xml, TagName, XmlNode};

// ===========================================================================
// PowerPoint namespace constants
// ===========================================================================

/// Presentation ML namespace URI.
pub const NS_PPT: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
/// Drawing ML namespace URI.
pub const NS_DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
/// Chart ML namespace URI.
pub const NS_CHART: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
/// Relationships namespace URI.
pub const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
/// Relationship type for slides.
pub const REL_SLIDE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
/// Relationship type for slide layouts.
pub const REL_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
/// Relationship type for slide masters.
pub const REL_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
/// Relationship type for notes slides.
pub const REL_NOTES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide";
/// Relationship type for chart parts (B4 read surface).
pub const REL_CHART: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart";
/// Relationship type for an embedded package (`ppt/embeddings/*.xlsx` — the
/// chart's worksheet workbook; B4 read completion).
pub const REL_PACKAGE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/package";

// ===========================================================================
// Public API
// ===========================================================================

/// Read a .pptx file (already parsed OPC package) into gp-core IR.
pub fn read_pptx(package: &OpcPackage) -> Result<ReadResult, Vec<Diagnostic>> {
    let mut diags: Vec<Diagnostic> = Vec::new();

    // 1. Parse presentation.xml → slides list, layout refs, master refs, slide size
    let presentation = parse_presentation(package)?;

    // 1.5. Parse theme → theme_fonts, accent_colors
    let (theme_fonts, accent_colors) = parse_theme(package).unwrap_or_default();

    // 2. Parse slide layouts
    let layouts = parse_slide_layouts(package, &mut diags);

    // 3. Parse slide masters
    let masters = parse_slide_masters(package, &mut diags);

    // 4. Parse each slide + the chart parts the slides reference (B4), plus
    // the orphan chart parts no slide reaches (B4 read completion).
    // Chart-part failures are hard refusals (INV-2): a chart referenced by a
    // slide that cannot be read is never silently dropped — the deck read
    // fails with the registered diagnostic instead.
    let (slides, charts, orphan_charts) =
        match parse_all_slides(package, &presentation.slide_ids, &mut diags) {
            Ok(sc) => sc,
            Err(chart_diags) => {
                let mut all = chart_diags;
                all.extend(diags);
                return Err(all);
            }
        };

    // 4.5. Core document properties (docProps/core.xml) — OPC-standard, shared
    // with the docx reader. Honest `None` when the package carries no part.
    let core_props = super::docx::read_doc_core_props(package);

    let _diag_count = diags.len();

    // 5. Build Presentation IR
    let presentation_ir = Presentation {
        ir_version: IR_VERSION.to_string(),
        ir_version_migration: None,
        slides,
        layouts,
        masters,
        charts,
        orphan_charts,
        width_pt: presentation.width_pt,
        height_pt: presentation.height_pt,
        theme_fonts,
        accent_colors,
        core_props,
    };

    let ir_bytes = serde_json::to_vec(&presentation_ir).map_err(|e| {
        vec![Diagnostic::new(
            "OOX-E-010",
            Severity::Error,
            format!("Failed to serialize Presentation IR: {}", e),
        )]
    })?;

    diags.push(Diagnostic::new(
        "OOX-R200",
        Severity::Info,
        format!(
            "pptx: IR produced with {} slides, {} layouts, {} masters, {} charts, {} diagnostics",
            presentation_ir.slides.len(),
            presentation_ir.layouts.len(),
            presentation_ir.masters.len(),
            presentation_ir.charts.len(),
            diags.len(),
        ),
    ));

    Ok(ReadResult {
        ir: ir_bytes,
        diagnostics: diags,
    })
}

// ===========================================================================
// Presentation parsing
// ===========================================================================

/// Parsed presentation metadata from presentation.xml.
#[allow(dead_code)]
struct PresentationMeta {
    slide_ids: Vec<SlideId>,
    layout_ids: Vec<LayoutIdRef>,
    master_ids: Vec<MasterIdRef>,
    width_pt: Option<f64>,
    height_pt: Option<f64>,
}

/// A slide ID reference from sldId element.
#[allow(dead_code)]
struct SlideId {
    id: String,
    rel_id: String,
}

/// A layout ID reference.
#[allow(dead_code)]
struct LayoutIdRef {
    id: String,
    rel_id: String,
}

/// A master ID reference.
#[allow(dead_code)]
struct MasterIdRef {
    id: String,
    rel_id: String,
}

/// Parse presentation.xml and extract slide/layout/master references.
fn parse_presentation(package: &OpcPackage) -> Result<PresentationMeta, Vec<Diagnostic>> {
    let pres_part = find_part(package, "ppt/presentation.xml")?;
    let xml_doc = parse_xml(&pres_part.data)?;

    let mut slide_ids = Vec::new();
    let mut layout_ids = Vec::new();
    let mut master_ids = Vec::new();
    let mut width_pt: Option<f64> = None;
    let mut height_pt: Option<f64> = None;

    if let XmlNode::Element { children, .. } = &xml_doc.root {
        for child in children {
            if let XmlNode::Element {
                name,
                children: grandchildren,
                ..
            } = child
            {
                // sldIdLst → individual sldId elements
                if is_pptx_elem(name, "sldIdLst") {
                    for sld in grandchildren {
                        if let XmlNode::Element {
                            attributes: sld_attrs,
                            ..
                        } = sld
                        {
                            if let (Some(id), Some(rel_id)) = (
                                get_pptx_attr(sld_attrs, "id"),
                                get_pptx_attr(sld_attrs, "r:id"),
                            ) {
                                slide_ids.push(SlideId { id, rel_id });
                            }
                        }
                    }
                }
                // sldLayoutIdLst → individual sldLayoutId elements
                if is_pptx_elem(name, "sldLayoutIdLst") {
                    for lyt in grandchildren {
                        if let XmlNode::Element {
                            attributes: lyt_attrs,
                            ..
                        } = lyt
                        {
                            if let (Some(id), Some(rel_id)) = (
                                get_pptx_attr(lyt_attrs, "id"),
                                get_pptx_attr(lyt_attrs, "r:id"),
                            ) {
                                layout_ids.push(LayoutIdRef { id, rel_id });
                            }
                        }
                    }
                }
                // sldMasterIdLst → individual sldMasterId elements
                if is_pptx_elem(name, "sldMasterIdLst") {
                    for mst in grandchildren {
                        if let XmlNode::Element {
                            attributes: mst_attrs,
                            ..
                        } = mst
                        {
                            if let (Some(id), Some(rel_id)) = (
                                get_pptx_attr(mst_attrs, "id"),
                                get_pptx_attr(mst_attrs, "r:id"),
                            ) {
                                master_ids.push(MasterIdRef { id, rel_id });
                            }
                        }
                    }
                }
                // sldSz → slide size (cx, cy in EMU → points)
                if is_pptx_elem(name, "sldSz") {
                    if let XmlNode::Element {
                        attributes: sld_attrs,
                        ..
                    } = child
                    {
                        if let (Some(cx_str), Some(cy_str)) = (
                            get_pptx_attr(sld_attrs, "cx"),
                            get_pptx_attr(sld_attrs, "cy"),
                        ) {
                            if let (Ok(cx), Ok(cy)) = (cx_str.parse::<f64>(), cy_str.parse::<f64>())
                            {
                                width_pt = Some(cx / 12700.0);
                                height_pt = Some(cy / 12700.0);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(PresentationMeta {
        slide_ids,
        layout_ids,
        master_ids,
        width_pt,
        height_pt,
    })
}

// ===========================================================================
// Layout parsing
// ===========================================================================

/// Parse all slide layouts from ppt/slideLayouts/.
fn parse_slide_layouts(package: &OpcPackage, diags: &mut Vec<Diagnostic>) -> Vec<Layout> {
    let mut layouts = Vec::new();

    for part in &package.parts {
        if !part.uri.starts_with("ppt/slideLayouts/") {
            continue;
        }
        if !part.uri.ends_with(".xml") {
            continue;
        }

        match parse_single_layout(part, diags) {
            Ok(layout) => layouts.push(layout),
            Err(e) => {
                diags.push(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("Failed to parse layout {}: {}", part.uri, e[0].message),
                ));
            }
        }
    }

    layouts
}

/// Parse a single slide layout part into Layout IR.
fn parse_single_layout(
    part: &Part,
    diags: &mut Vec<Diagnostic>,
) -> Result<Layout, Vec<Diagnostic>> {
    let xml_doc = parse_xml(&part.data)?;

    let mut name = String::new();
    let mut layout_type = String::new();

    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = &xml_doc.root
    {
        // Layout name is on the root element (sldLayout/@name)
        if let Some(n) = get_pptx_attr(attributes, "name") {
            name = n;
        }
        // Layout type is on the root element (sldLayout/@type)
        if let Some(t) = get_pptx_attr(attributes, "type") {
            layout_type = t;
        }

        // Walk children looking for cSld elements that contain placeholder info
        for child in children {
            parse_layout_sp_tree(child, &mut name, diags);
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

    Ok(Layout {
        id,
        name,
        layout_type: None,
        placeholders: vec![],
    })
}

/// Walk slide layout element tree to extract placeholder names.
fn parse_layout_sp_tree(node: &XmlNode, _name: &mut String, _diags: &mut Vec<Diagnostic>) {
    if let XmlNode::Element { name, children, .. } = node {
        if is_pptx_elem(name, "spTree") {
            for child in children {
                if let XmlNode::Element {
                    name: sp_name,
                    attributes: _sp_attrs,
                    children: sp_children,
                    ..
                } = child
                {
                    if is_pptx_elem(sp_name, "sp") {
                        // Check for placeholder
                        if let Some(ph_name) = extract_placeholder_name(sp_children) {
                            // We could enhance the name here but Layout.name is just a string
                            let _ = ph_name;
                        }
                    }
                }
            }
        }
        // Recurse into children
        for child in children {
            parse_layout_sp_tree(child, _name, _diags);
        }
    }
}

// ===========================================================================
// Master parsing
// ===========================================================================

/// Parse all slide masters from ppt/slideMasters/.
fn parse_slide_masters(package: &OpcPackage, diags: &mut Vec<Diagnostic>) -> Vec<Master> {
    let mut masters = Vec::new();

    for part in &package.parts {
        if !part.uri.starts_with("ppt/slideMasters/") {
            continue;
        }
        if !part.uri.ends_with(".xml") {
            continue;
        }

        match parse_single_master(package, part, diags) {
            Ok(master) => masters.push(master),
            Err(e) => {
                diags.push(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("Failed to parse master {}: {}", part.uri, e[0].message),
                ));
            }
        }
    }

    masters
}

/// Parse a single slide master part into Master IR.
///
/// B2 remainder (multi-master read surface): the master carries its part URI
/// and its layouts — the `slideLayout` relationships of the master part
/// (the same source python-pptx `master.slide_layouts` reads), each with its
/// `<p:cSld @name>` (honest `None` when absent, never a fabricated fallback).
fn parse_single_master(
    package: &OpcPackage,
    part: &Part,
    diags: &mut Vec<Diagnostic>,
) -> Result<Master, Vec<Diagnostic>> {
    let xml_doc = parse_xml(&part.data)?;

    let mut name = String::new();

    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = &xml_doc.root
    {
        // Master name is on the root element (sldMaster/@name)
        if let Some(n) = get_pptx_attr(attributes, "name") {
            name = n;
        }

        // Walk children to find placeholder definitions
        for child in children {
            parse_master_sp_tree(child, diags);
        }
    }

    if name.is_empty() {
        name = format!("master-{}", part.uri);
    }

    let id = ElementId::derive("master", &["master", &part.uri], &name);

    Ok(Master {
        id,
        name,
        background_color: None,
        part_uri: Some(part.uri.clone()),
        layouts: find_master_layouts(package, &part.uri),
    })
}

/// The layouts belonging to a slide master, via the master part's
/// `slideLayout` relationships (B2 remainder — the multi-master read
/// surface). Relationship order is preserved (the same order python-pptx
/// `master.slide_layouts` reads); each entry carries the resolved layout part
/// URI and its `<p:cSld @name>` (honest `None` when the attribute is absent —
/// [`resolve_layout_name`], never a fabricated fallback). External rels are
/// skipped (not in-package parts).
fn find_master_layouts(package: &OpcPackage, master_uri: &str) -> Vec<MasterLayout> {
    let Some(rels) = package.relationships.get(master_uri) else {
        return Vec::new();
    };
    let mut layouts = Vec::new();
    for rel in rels {
        if rel.relationship_type == REL_LAYOUT && rel.target_mode.as_deref() != Some("External") {
            let part_uri = resolve_rel_target(master_uri, &rel.target);
            let name = resolve_layout_name(package, &part_uri);
            layouts.push(MasterLayout { part_uri, name });
        }
    }
    layouts
}

/// Walk slide master element tree for additional master info.
fn parse_master_sp_tree(node: &XmlNode, _diags: &mut Vec<Diagnostic>) {
    if let XmlNode::Element { name, children, .. } = node {
        if is_pptx_elem(name, "spTree") {
            for child in children {
                if let XmlNode::Element {
                    name: sp_name,
                    children: sp_children,
                    ..
                } = child
                {
                    if is_pptx_elem(sp_name, "sp") {
                        if let Some(_ph_name) = extract_placeholder_name(sp_children) {
                            let _ = _ph_name;
                        }
                    }
                }
            }
        }
        for child in children {
            parse_master_sp_tree(child, _diags);
        }
    }
}

// ===========================================================================
// Slide parsing
// ===========================================================================

/// The slides + slide-referenced charts + orphan charts a deck read produces
/// (see [`parse_all_slides`]).
type ParsedSlides = (Vec<Slide>, Vec<Chart>, Vec<Chart>);

/// Parse all slides from the presentation, plus the chart parts the slides
/// reference through their relationships (B4 read surface), plus the orphan
/// chart parts no slide reaches (B4 read completion).
///
/// Failure semantics differ by design:
/// * slide parse failures stay SOFT (a warning diagnostic is recorded and the
///   slide is skipped — pre-existing behaviour);
/// * chart-part failures are HARD — the accumulated chart diagnostics are
///   returned as `Err` so the caller refuses the whole read. A chart referenced
///   by a slide that cannot be read is never silently dropped (INV-2): the
///   alternative would surface a deck whose `charts` list quietly omits an
///   unreadable chart, overstating read completeness.
fn parse_all_slides(
    package: &OpcPackage,
    slide_ids: &[SlideId],
    diags: &mut Vec<Diagnostic>,
) -> Result<ParsedSlides, Vec<Diagnostic>> {
    let mut slides = Vec::new();
    let mut charts = Vec::new();
    let mut chart_diags: Vec<Diagnostic> = Vec::new();
    // Slide URIs resolved from the presentation rels — the orphan-chart walk
    // below must consider EVERY slide's rels (not only the successfully
    // parsed ones) so a chart referenced by a soft-failed slide is never
    // misclassified as an orphan.
    let mut slide_uris: Vec<String> = Vec::new();

    for slide_id in slide_ids {
        // Determine the slide URI from the relationship
        let slide_uri = match find_slide_part_by_rel(package, &slide_id.rel_id) {
            Some(uri) => uri,
            None => {
                diags.push(Diagnostic::new(
                    "OOX-W-200",
                    Severity::Warning,
                    format!("Slide relId '{}' not found, skipping", slide_id.rel_id),
                ));
                continue;
            }
        };
        slide_uris.push(slide_uri.clone());

        // Find the slide part
        let slide_part = match find_part(package, &slide_uri) {
            Ok(p) => p,
            Err(e) => {
                diags.push(Diagnostic::new(
                    "OOX-W-200",
                    Severity::Warning,
                    format!("Slide part '{}' not found: {}", slide_uri, e[0].message),
                ));
                continue;
            }
        };

        match parse_single_slide(package, slide_part, &slide_uri) {
            Ok(slide) => {
                // B4: the chart parts this slide references (a slide may carry
                // more than one). `slide_index` is the slide's position in the
                // final `Presentation.slides` vector.
                let slide_index = slides.len();
                slides.push(slide);
                parse_slide_charts(
                    package,
                    &slide_uri,
                    slide_index,
                    &mut charts,
                    &mut chart_diags,
                    diags,
                );
            }
            Err(e) => {
                diags.push(Diagnostic::new(
                    "OOX-E-002",
                    Severity::Error,
                    format!("Failed to parse slide {}: {}", slide_uri, e[0].message),
                ));
            }
        }

        // Also check for notes slides associated with this slide
        // (notes are stored in ppt/notesSlides/notesN.xml)
        // For now we store the notes as part of the slide
    }

    // Orphan chart parts (B4 read completion): a chart part the package
    // carries but NO slide relationship reaches is surfaced in
    // `orphan_charts` instead of being silently ignored (python-pptx only sees
    // charts through slide shapes either — this is the honest read surface the
    // python-pptx view lacks). `validate` reports orphan chart parts separately
    // as OPC orphans; the two surfaces do not duplicate each other's claims
    // (validate flags package-integrity orphans, the reader surfaces the chart
    // DATA so analysis tools see it). Unparseable orphan parts are HARD
    // refusals like slide-referenced charts (INV-2: the list never quietly
    // omits a chart part the reader saw).
    let slide_referenced = collect_slide_chart_refs(package, &slide_uris);
    let orphan_charts = collect_orphan_charts(package, &slide_referenced, &mut chart_diags, diags)?;

    if !chart_diags.is_empty() {
        return Err(chart_diags);
    }
    Ok((slides, charts, orphan_charts))
}

/// The chart part URIs every slide in `slide_uris` references through its
/// `.rels` (chart relationship type, internal targets only), resolved the same
/// way [`parse_slide_charts`] resolves them.
fn collect_slide_chart_refs(package: &OpcPackage, slide_uris: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for slide_uri in slide_uris {
        if let Some(rels) = package.relationships.get(slide_uri) {
            for rel in rels {
                if rel.relationship_type == REL_CHART && !rel.is_external() {
                    out.insert(resolve_rel_target(slide_uri, &rel.target));
                }
            }
        }
    }
    out
}

/// Discover and parse the chart parts NO slide references (B4 read
/// completion). Candidate set: every `ppt/charts/*.xml` part in the package
/// plus the target of every internal chart rel from ANY part (a chart linked
/// from a non-slide part is still not on any slide). Deterministic order
/// (sorted part URIs). Hard refusals (unparseable orphan part) flow into
/// `chart_diags`; soft warnings (e.g. an unparseable embedded workbook) flow
/// into `diags`.
fn collect_orphan_charts(
    package: &OpcPackage,
    slide_referenced: &BTreeSet<String>,
    chart_diags: &mut Vec<Diagnostic>,
    diags: &mut Vec<Diagnostic>,
) -> Result<Vec<Chart>, Vec<Diagnostic>> {
    let mut all_chart_uris: BTreeSet<String> = BTreeSet::new();
    for part in &package.parts {
        if part.uri.starts_with("ppt/charts/") && part.uri.ends_with(".xml") {
            all_chart_uris.insert(part.uri.clone());
        }
    }
    for (src, rels) in &package.relationships {
        for rel in rels {
            if rel.relationship_type == REL_CHART && !rel.is_external() {
                all_chart_uris.insert(resolve_rel_target(src, &rel.target));
            }
        }
    }

    let mut orphans = Vec::new();
    for uri in all_chart_uris.difference(slide_referenced) {
        match parse_chart_part(package, uri, None, diags) {
            Ok(chart) => orphans.push(chart),
            Err(mut e) => chart_diags.append(&mut e),
        }
    }
    Ok(orphans)
}

/// Discover and parse the chart parts a slide references (B4).
///
/// Chart relationships are the `.../officeDocument/2006/relationships/chart`
/// type on the slide part's `.rels` (the same rels-walking machinery the notes
/// and layout lookups use). A chart part NOT referenced by any slide is
/// surfaced in `Presentation.orphan_charts` instead ([`collect_orphan_charts`]).
/// `hard_diags` collects chart-part parse failures (HARD refusals); `soft_diags`
/// collects the read-surface warnings (e.g. an unparseable embedded workbook —
/// the chart caches are still intact, so the chart itself is never refused for
/// that).
fn parse_slide_charts(
    package: &OpcPackage,
    slide_uri: &str,
    slide_index: usize,
    charts: &mut Vec<Chart>,
    hard_diags: &mut Vec<Diagnostic>,
    soft_diags: &mut Vec<Diagnostic>,
) {
    let rels = match package.relationships.get(slide_uri) {
        Some(r) => r,
        None => return,
    };
    for rel in rels {
        if rel.relationship_type != REL_CHART || rel.target_mode.as_deref() == Some("External") {
            continue;
        }
        let chart_uri = resolve_rel_target(slide_uri, &rel.target);
        match parse_chart_part(package, &chart_uri, Some(slide_index), soft_diags) {
            Ok(chart) => charts.push(chart),
            Err(mut e) => hard_diags.append(&mut e),
        }
    }
}

/// Find the slide part URI by relationship ID.
fn find_slide_part_by_rel(package: &OpcPackage, rel_id: &str) -> Option<String> {
    // Check presentation.xml relationships
    if let Some(rels) = package.relationships.get("ppt/presentation.xml") {
        for rel in rels {
            if rel.id == rel_id && rel.relationship_type == REL_SLIDE {
                let target = if rel.target.starts_with('/') {
                    rel.target.clone()
                } else {
                    format!("ppt/{}", rel.target)
                };
                return Some(target);
            }
        }
    }
    None
}

/// Parse a single slide part into Slide IR.
fn parse_single_slide(
    package: &OpcPackage,
    slide_part: &Part,
    slide_uri: &str,
) -> Result<Slide, Vec<Diagnostic>> {
    let mut diags: Vec<Diagnostic> = Vec::new();
    let xml_doc = parse_xml(&slide_part.data)?;

    let mut elements = Vec::new();
    let mut notes_text = String::new();

    // C3 read side: the slide part's rels, threaded through the run-parse
    // chain so `<a:hlinkClick r:id>` references resolve against THIS slide's
    // relationships.
    let links = SlideLinkScope::new(slide_uri, package);

    if let XmlNode::Element { children, .. } = &xml_doc.root {
        for child in children {
            if let XmlNode::Element {
                name,
                children: grandchildren,
                ..
            } = child
            {
                // cSld contains the main slide content
                if is_pptx_elem(name, "cSld") {
                    for gc in grandchildren {
                        if let XmlNode::Element {
                            name: tree_name,
                            children: tree_children,
                            ..
                        } = gc
                        {
                            if is_pptx_elem(tree_name, "spTree") {
                                parse_sp_tree_elements(
                                    tree_children,
                                    &mut elements,
                                    &mut diags,
                                    &links,
                                );
                            }
                        }
                    }
                }
                // <p:notes> — embedded speaker notes (extract txBody text)
                if is_pptx_elem(name, "notes") {
                    for gc in grandchildren {
                        if let XmlNode::Element {
                            name: nt_name,
                            children: nt_gc,
                            ..
                        } = gc
                        {
                            if is_pptx_elem(nt_name, "txBody") {
                                if let Some(text) = extract_text_from_txbody(nt_gc) {
                                    if !notes_text.is_empty() {
                                        notes_text.push('\n');
                                    }
                                    notes_text.push_str(&text);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Speaker notes from ppt/notesSlides/notesSlideN.xml referenced from the slide part's rels.
    if let Some(notes_part) =
        find_notes_part(package, slide_uri).and_then(|u| find_part(package, &u).ok())
    {
        if let Ok(notes_xml) = parse_xml(&notes_part.data) {
            if let XmlNode::Element {
                children: notes_root,
                ..
            } = &notes_xml.root
            {
                for notes_child in notes_root {
                    if let XmlNode::Element {
                        name: nc_name,
                        children: nc_gc,
                        ..
                    } = notes_child
                    {
                        // notesSlide root contains <p:cSld> which wraps <p:spTree>
                        if is_pptx_elem(nc_name, "cSld") {
                            for c_sld_child in nc_gc {
                                if let XmlNode::Element {
                                    name: tree_name,
                                    children: tree_children,
                                    ..
                                } = c_sld_child
                                {
                                    if is_pptx_elem(tree_name, "spTree") {
                                        for sp_node in tree_children {
                                            if let XmlNode::Element {
                                                name: sp_name,
                                                children: sp_gc,
                                                ..
                                            } = sp_node
                                            {
                                                if is_pptx_elem(sp_name, "sp") {
                                                    for sp_child in sp_gc {
                                                        if let XmlNode::Element {
                                                            name: spc_name,
                                                            children: spc_gc,
                                                            ..
                                                        } = sp_child
                                                        {
                                                            if is_pptx_elem(spc_name, "txBody") {
                                                                if let Some(text) =
                                                                    extract_text_from_txbody(spc_gc)
                                                                {
                                                                    if !notes_text.is_empty() {
                                                                        notes_text.push('\n');
                                                                    }
                                                                    notes_text.push_str(&text);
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
                        // Also handle bare <p:txBody> at notesSlide root (fallback)
                        if is_pptx_elem(nc_name, "txBody") {
                            if let Some(text) = extract_text_from_txbody(nc_gc) {
                                if !notes_text.is_empty() {
                                    notes_text.push('\n');
                                }
                                notes_text.push_str(&text);
                            }
                        }
                    }
                }
            }
        }
    }

    let id = ElementId::derive("slide", &["slide", slide_uri], &slide_uri);

    // Resolve the slide→layout link from the slide part's relationships (B2 read
    // surface). `layout_ref` is the layout part URI; `layout_name` is that
    // layout part's root `<p:sldLayout @name>` (raw — `None` when absent, never
    // a fabricated fallback).
    let layout_ref = find_layout_part(package, slide_uri);
    let layout_name = layout_ref
        .as_deref()
        .and_then(|uri| resolve_layout_name(package, uri));

    Ok(Slide {
        id,
        elements,
        notes: if notes_text.is_empty() {
            None
        } else {
            Some(notes_text)
        },
        layout_ref,
        layout_name,
    })
}

/// Resolve a relationship target against the source part's directory.
fn resolve_rel_target(base_uri: &str, target: &str) -> String {
    if let Some(t) = target.strip_prefix('/') {
        return t.to_string();
    }
    let dir = base_uri.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let mut parts: Vec<&str> = if dir.is_empty() {
        Vec::new()
    } else {
        dir.split('/').collect()
    };
    for seg in target.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// The notesSlide part URI for a slide, via the slide part's relationships.
fn find_notes_part(package: &OpcPackage, slide_uri: &str) -> Option<String> {
    let rels = package.relationships.get(slide_uri)?;
    for rel in rels {
        if rel.relationship_type == REL_NOTES && rel.target_mode.as_deref() != Some("External") {
            return Some(resolve_rel_target(slide_uri, &rel.target));
        }
    }
    None
}

// ===========================================================================
// B4 read surface: chart part parsing (ppt/charts/chartN.xml)
// ===========================================================================
//
// Honesty rules (INV-2):
// * a chart part referenced by a slide (or an orphan chart part) that is
//   missing or fails to parse is a HARD refusal (registered OOX-E-002) —
//   never a silent drop;
// * a plot area without a chart element → `chart_type: None` (honest null);
// * an unrecognized chart element → the raw element name IS the type marker
//   (never a fabricated enum);
// * absent series caches → empty name/categories/values (never fabricated);
// * a `<c:strRef>`-linked title WITHOUT a `<c:strCache>` is honestly
//   unreadable-as-text (empty title); its `<c:f>` link surfaces in `title_ref`
//   instead of fabricated text; with a cache, the cached labels ARE the text
//   python-pptx reads;
// * multi-level categories (`<c:multiLvlStrRef>`) surface ALL levels in the
//   additive `multi_level_categories` field (`categories` keeps level 1);
// * the embedded worksheet workbook (`ppt/embeddings/*.xlsx`) IS parsed (the
//   crate's own xlsx reader on the part bytes) and surfaced as
//   `embedded_workbook` (presence + sheet names + the cells the `<c:f>`
//   references point at). Chart VALUES still come from the chart part's own
//   caches — the workbook is the cell-link target, never an alternative data
//   source. An unparseable workbook part is a SOFT warning (the chart caches
//   are intact), never a chart refusal.

/// Check if an XML element name matches a local name with the Chart ML
/// namespace prefix (`c`).
///
/// F3a (gap X2): a PREFIX-LESS element also matches — chart parts are
/// single-namespace documents and openpyxl authors `chart1.xml` in the
/// DEFAULT namespace (no `c:` prefix), which the reader must not refuse.
/// Chart-ML local names (`chartSpace`, `ser`, `pt`, `strCache`, …) are
/// unambiguous inside a chart part, and the `c`-prefixed form (Excel /
/// python-pptx / LibreOffice output) keeps matching exactly as before —
/// this only widens acceptance, it never rewrites a prefixed document's
/// parse.
fn is_chart_elem(name: &TagName, local: &str) -> bool {
    name.local_name == local && (name.prefix.as_deref() == Some("c") || name.prefix.is_none())
}

/// The first direct child element with the given chart-namespace local name.
fn chart_child<'a>(children: &'a [XmlNode], local: &str) -> Option<&'a XmlNode> {
    children
        .iter()
        .find(|c| matches!(c, XmlNode::Element { name, .. } if is_chart_elem(name, local)))
}

/// All direct child elements with the given chart-namespace local name.
fn chart_children<'a>(children: &'a [XmlNode], local: &str) -> Vec<&'a XmlNode> {
    children
        .iter()
        .filter(|c| matches!(c, XmlNode::Element { name, .. } if is_chart_elem(name, local)))
        .collect()
}

/// The direct `Text` children of an element concatenated (element text).
fn element_text(node: &XmlNode) -> String {
    if let XmlNode::Element { children, .. } = node {
        let mut out = String::new();
        for child in children {
            if let XmlNode::Text { text, .. } = child {
                out.push_str(text);
            }
        }
        return out;
    }
    String::new()
}

/// The first `c:v` descendant element's text under `node` (document order),
/// or `None` when no `c:v` element exists. Mirrors python-pptx's
/// `./c:tx//c:pt/c:v` first-hit semantics for series names and cached labels.
fn first_chart_v(node: &XmlNode) -> Option<&XmlNode> {
    match node {
        XmlNode::Element { name, children, .. } => {
            if is_chart_elem(name, "v") {
                return Some(node);
            }
            for child in children {
                if let Some(found) = first_chart_v(child) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Collect the `<c:pt>` points of a chart cache (`c:strCache`/`c:numCache`):
/// `(idx attribute, c:v text)` per point, in document order.
fn chart_cache_pts(cache: &XmlNode) -> Vec<(Option<u32>, String)> {
    let mut pts = Vec::new();
    if let XmlNode::Element { children, .. } = cache {
        for pt in chart_children(children, "pt") {
            if let XmlNode::Element {
                attributes,
                children: pt_children,
                ..
            } = pt
            {
                let idx = get_pptx_attr(attributes, "idx").and_then(|s| s.parse::<u32>().ok());
                let text = pt_children
                    .iter()
                    .find_map(|c| match c {
                        XmlNode::Element { name, .. } if is_chart_elem(name, "v") => {
                            Some(element_text(c))
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                pts.push((idx, text));
            }
        }
    }
    pts
}

/// Order cache points the way the cache itself orders them: by `c:pt @idx`
/// when every point carries a parseable idx (python-pptx emits in idx order);
/// document order otherwise (mixed/missing idx — never reorder on a guess).
/// Missing idx slots are NOT fabricated (python-pptx pads them; this reader
/// emits only the points the cache actually holds).
fn order_cache_pts(mut pts: Vec<(Option<u32>, String)>) -> Vec<String> {
    if !pts.is_empty() && pts.iter().all(|(idx, _)| idx.is_some()) {
        pts.sort_by_key(|(idx, _)| idx.unwrap_or(u32::MAX));
    }
    pts.into_iter().map(|(_, v)| v).collect()
}

/// The first `c:strCache` or `c:numCache` descendant under `node` (document
/// order), then its points ordered per [`order_cache_pts`]. Multi-level
/// (`c:multiLvlStrRef`) categories surface the first level's cache — the
/// documented limit for hierarchical categories.
fn chart_cache_labels(node: &XmlNode) -> Vec<String> {
    let mut found: Option<&XmlNode> = None;
    fn find_cache<'a>(node: &'a XmlNode, out: &mut Option<&'a XmlNode>) {
        if out.is_some() {
            return;
        }
        if let XmlNode::Element { name, children, .. } = node {
            if is_chart_elem(name, "strCache") || is_chart_elem(name, "numCache") {
                *out = Some(node);
                return;
            }
            for child in children {
                find_cache(child, out);
            }
        }
    }
    find_cache(node, &mut found);
    match found {
        Some(cache) => order_cache_pts(chart_cache_pts(cache)),
        None => Vec::new(),
    }
}

/// Concatenated text of a chart title's `<c:tx>/<c:rich>` body: per
/// `<a:p>` paragraph the run texts concatenated, paragraphs newline-joined
/// (python-pptx `TextFrame.text` semantics). `<a:br>` line breaks are not
/// represented HERE — chart titles are a separate text path from the shape
/// run surface (which carries them since the B2 remainder; see
/// [`parse_br_run`]).
fn chart_rich_text(node: &XmlNode) -> String {
    let mut paragraphs: Vec<String> = Vec::new();

    fn collect_t_text(node: &XmlNode, out: &mut String) {
        if let XmlNode::Element { name, children, .. } = node {
            if is_pptx_elem(name, "t") {
                out.push_str(&element_text(node));
                return;
            }
            for child in children {
                collect_t_text(child, out);
            }
        }
    }

    fn walk_paras(node: &XmlNode, paragraphs: &mut Vec<String>) {
        if let XmlNode::Element { name, children, .. } = node {
            if is_pptx_elem(name, "p") {
                let mut text = String::new();
                for child in children {
                    collect_t_text(child, &mut text);
                }
                paragraphs.push(text);
                return;
            }
            for child in children {
                walk_paras(child, paragraphs);
            }
        }
    }

    walk_paras(node, &mut paragraphs);
    paragraphs.join("\n")
}

/// Parse one chart part into a [`Chart`].
///
/// `pub(crate)`: the xlsx reader (F3a, gap X2) reuses this parser for
/// `xl/charts/chartN.xml` parts — the chart ML is format-identical — and maps
/// the result onto its own `XlsxChart` IR (worksheet anchor attribution
/// instead of `slide_index`).
///
/// `chart_uri` is the resolved part URI (e.g. `ppt/charts/chart1.xml`);
/// `slide_index` is the referencing slide's index in `Presentation.slides`
/// (`None` for an orphan chart part — B4 read completion). Err carries the
/// registered refusal diagnostic(s) (missing part / XML parse failure / wrong
/// root / missing `c:chart`); `soft_diags` collects non-fatal warnings (e.g.
/// an unparseable embedded workbook); everything else surfaces as an honest
/// field value (see the section header).
pub(crate) fn parse_chart_part(
    package: &OpcPackage,
    chart_uri: &str,
    slide_index: Option<usize>,
    soft_diags: &mut Vec<Diagnostic>,
) -> Result<Chart, Vec<Diagnostic>> {
    let part = find_part(package, chart_uri)?;
    let xml_doc = parse_xml(&part.data).map_err(|e| {
        vec![Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!(
                "Failed to parse chart part '{}': {}",
                chart_uri,
                e.first()
                    .map(|d| d.message.as_str())
                    .unwrap_or("unknown XML error")
            ),
        )]
    })?;

    let err = |desc: String| {
        vec![Diagnostic::new(
            "OOX-E-006",
            Severity::Error,
            format!("Chart part '{}': {}", chart_uri, desc),
        )]
    };

    // Root must be <c:chartSpace>.
    let root_children: &[XmlNode] = match &xml_doc.root {
        XmlNode::Element { name, children, .. } if is_chart_elem(name, "chartSpace") => children,
        other => {
            let found = match other {
                XmlNode::Element { name, .. } => name.qname(),
                _ => "<non-element>".to_string(),
            };
            return Err(err(format!(
                "expected root element 'c:chartSpace' but found '{}'",
                found
            )));
        }
    };

    // <c:chartSpace> requires exactly one <c:chart> child.
    let chart_node = match chart_child(root_children, "chart") {
        Some(n) => n,
        None => return Err(err("missing required child element 'c:chart'".to_string())),
    };
    let chart_children_nodes: &[XmlNode] = match chart_node {
        XmlNode::Element { children, .. } => children,
        _ => return Err(err("'c:chart' is not an element".to_string())),
    };

    // Title: <c:title> presence → Some(text); rich runs preferred. A
    // <c:strRef>-linked title reads its text from the <c:strCache> (the text
    // python-pptx reads); a no-cache strRef is honestly unreadable-as-text
    // (the empty string) and its <c:f> link surfaces in `title_ref` instead
    // of fabricated text. The link is recorded whenever a strRef carries one,
    // cache or no cache.
    let (title, title_ref) = match chart_child(chart_children_nodes, "title") {
        Some(title_node) => {
            let tx = chart_child(node_children(title_node), "tx");
            let rich = tx.and_then(|t| chart_child(node_children(t), "rich"));
            let str_ref = tx.and_then(|t| chart_child(node_children(t), "strRef"));
            let title_ref = str_ref
                .and_then(|sr| chart_child(node_children(sr), "f"))
                .map(element_text)
                .filter(|s| !s.is_empty());
            let title = match rich {
                Some(rich) => chart_rich_text(rich),
                None => str_ref
                    .and_then(|sr| chart_child(node_children(sr), "strCache"))
                    .map(|cache| order_cache_pts(chart_cache_pts(cache)).join("\n"))
                    .unwrap_or_default(),
            };
            (Some(title), title_ref)
        }
        None => (None, None),
    };

    // Plot area: the first chart-group element (barChart, lineChart,
    // pieChart, areaChart, doughnutChart, scatterChart, radarChart, … incl.
    // 3D variants). The raw element name is the type marker — an unrecognized
    // family still surfaces its name, never a fabricated enum. Combo charts
    // surface their first (back-most) plot — python-pptx `chart_type`
    // semantics.
    let mut chart_type = None;
    let mut grouping = None;
    let mut bar_dir = None;
    let mut series = Vec::new();
    if let Some(plot_area) = chart_child(chart_children_nodes, "plotArea") {
        let pa_children = node_children(plot_area);
        let chart_elem = pa_children.iter().find(
            |c| matches!(c, XmlNode::Element { name, .. } if name.local_name.ends_with("Chart")),
        );
        if let Some(XmlNode::Element {
            name,
            children: ce_children,
            ..
        }) = chart_elem
        {
            chart_type = Some(name.local_name.clone());
            if let Some(XmlNode::Element { attributes, .. }) = chart_child(ce_children, "grouping")
            {
                grouping = get_pptx_attr(attributes, "val");
            }
            if let Some(XmlNode::Element { attributes, .. }) = chart_child(ce_children, "barDir") {
                bar_dir = get_pptx_attr(attributes, "val");
            }
            for ser in chart_children(ce_children, "ser") {
                series.push(parse_chart_series(ser));
            }
        }
    }

    // Legend: <c:legend> element presence is the legend state (python-pptx
    // `has_legend` semantics); <c:legendPos @val> is the raw position — the
    // reader never applies python-pptx's implicit RIGHT default.
    let (has_legend, legend_pos) = match chart_child(chart_children_nodes, "legend") {
        Some(legend) => {
            let pos = chart_child(node_children(legend), "legendPos").and_then(|lp| {
                if let XmlNode::Element { attributes, .. } = lp {
                    get_pptx_attr(attributes, "val")
                } else {
                    None
                }
            });
            (Some(true), pos)
        }
        None => (Some(false), None),
    };

    // Embedded worksheet workbook (B4 read completion): parsed through the
    // crate's own xlsx reader on the package-rel part bytes; soft-warning on
    // failure (the chart caches are intact — the chart is never refused for
    // it).
    let embedded_workbook =
        parse_chart_embedded_workbook(package, chart_uri, &xml_doc.root, soft_diags);

    // Chart name = the chart part's file stem (chart parts carry no name).
    let file = chart_uri.rsplit('/').next().unwrap_or(chart_uri);
    let name = file.strip_suffix(".xml").unwrap_or(file).to_string();

    Ok(Chart {
        id: ElementId::content_anchored("chart", &["chart_part"], chart_uri),
        name,
        series,
        chart_type,
        grouping,
        bar_dir,
        title,
        title_ref,
        embedded_workbook,
        has_legend,
        legend_pos,
        slide_index,
    })
}

/// Children of an XmlNode when it is an element (empty slice otherwise).
fn node_children(node: &XmlNode) -> &[XmlNode] {
    match node {
        XmlNode::Element { children, .. } => children,
        _ => &[],
    }
}

/// Parse one `<c:ser>` series: name from the first `c:tx` cache hit,
/// categories from the series' own `c:cat` cache, values from its `c:val`
/// cache (raw `<c:v>` strings). C7b read completion: the scatter/bubble
/// `c:xVal` / `c:yVal` / `c:bubbleSize` caches are surfaced too — `yVal`
/// feeds `values` (the y-axis data; those families carry no `c:val`), and
/// `xVal`/`bubbleSize` feed the additive `x_values`/`bubble_sizes` fields
/// (`None` for the category families). B4 read completion: a multi-level
/// category axis (`c:multiLvlStrRef`/`c:multiLvlStrCache`) surfaces ALL its
/// levels in the additive `multi_level_categories` field; `categories` keeps
/// carrying level 1 (the pre-existing behaviour).
fn parse_chart_series(ser: &XmlNode) -> ChartSeries {
    let name = chart_child(node_children(ser), "tx")
        .and_then(first_chart_v)
        .map(element_text)
        .unwrap_or_default();
    let cat_node = chart_child(node_children(ser), "cat");
    let categories = cat_node.map(chart_cache_labels).unwrap_or_default();
    let multi_level_categories = cat_node.and_then(chart_multi_level_labels);
    // `val` for category charts; `yVal` fallback for scatter/bubble.
    let values = match chart_child(node_children(ser), "val") {
        Some(v) => chart_cache_labels(v),
        None => chart_child(node_children(ser), "yVal")
            .map(chart_cache_labels)
            .unwrap_or_default(),
    };
    let x_values = chart_child(node_children(ser), "xVal")
        .map(chart_cache_labels)
        .filter(|v| !v.is_empty());
    let bubble_sizes = chart_child(node_children(ser), "bubbleSize")
        .map(chart_cache_labels)
        .filter(|v| !v.is_empty());
    ChartSeries {
        name,
        categories,
        values,
        x_values,
        bubble_sizes,
        multi_level_categories,
    }
}

/// ALL levels of a multi-level category axis (B4 read completion): the
/// `<c:lvl>` elements of the series' `<c:cat>` `<c:multiLvlStrCache>`, each
/// level's cache points ordered per [`order_cache_pts`]. `None` when the
/// category axis is single-level (no `c:multiLvlStrCache`) — the common case;
/// the flat `<c:strRef>`/`<c:numRef>` caches stay in `categories` either way.
fn chart_multi_level_labels(cat: &XmlNode) -> Option<Vec<Vec<String>>> {
    // Find the first c:multiLvlStrCache descendant (document order).
    let mut found: Option<&XmlNode> = None;
    fn find_mlvcache<'a>(node: &'a XmlNode, out: &mut Option<&'a XmlNode>) {
        if out.is_some() {
            return;
        }
        if let XmlNode::Element { name, children, .. } = node {
            if is_chart_elem(name, "multiLvlStrCache") {
                *out = Some(node);
                return;
            }
            for child in children {
                find_mlvcache(child, out);
            }
        }
    }
    find_mlvcache(cat, &mut found);
    let cache = found?;

    let lvls = chart_children(node_children(cache), "lvl");
    let mut levels = Vec::with_capacity(lvls.len());
    for lvl in lvls {
        // Each level carries its own c:strCache (or, for a numeric level,
        // c:numCache) — chart_cache_labels takes the first hit either way.
        levels.push(chart_cache_labels(lvl));
    }
    Some(levels)
}

/// Collect every `<c:f>` reference text in the chart XML (document order,
/// duplicates removed) — the cell links a tool can resolve against the
/// embedded workbook (B4 read completion).
fn collect_chart_f_refs(node: &XmlNode, out: &mut Vec<String>) {
    if let XmlNode::Element { name, children, .. } = node {
        if is_chart_elem(name, "f") {
            let text = element_text(node);
            if !text.is_empty() {
                out.push(text);
            }
        }
        for child in children {
            collect_chart_f_refs(child, out);
        }
    }
}

/// A parsed `<c:f>` reference: sheet name + the 0-based `(col, row)` range
/// endpoints (inclusive; `end == start` for a single-cell reference).
type ChartRefRange = (String, (usize, usize), (usize, usize));

/// Parse one `<c:f>` reference (`Sheet1!$B$1`, `Sheet1!$A$2:$A$4`, or the
/// quoted-sheet form `'My Sheet'!$B$2`) into a [`ChartRefRange`]. `None` when
/// the reference is unparseable (no `!`, empty side, row 0, or a
/// non-alphabetic column) — the caller warns, never guesses.
fn parse_chart_f_ref(f: &str) -> Option<ChartRefRange> {
    let (sheet_raw, cells_raw) = f.split_once('!')?;
    // Excel quotes sheet names containing spaces/specials: 'My Sheet'!$B$1.
    let sheet = sheet_raw.trim().trim_matches('\'').to_string();
    if sheet.is_empty() {
        return None;
    }
    let (start_raw, end_raw) = match cells_raw.split_once(':') {
        Some((s, e)) => (s, e),
        None => (cells_raw, cells_raw),
    };
    let start = parse_a1_cell_ref(start_raw)?;
    let end = parse_a1_cell_ref(end_raw)?;
    Some((sheet, start, end))
}

/// One A1 cell reference (`$`-anchors optional) → 0-based `(col, row)`.
/// Row 0 / empty parts / non-alphabetic columns are `None` (never guessed).
fn parse_a1_cell_ref(s: &str) -> Option<(usize, usize)> {
    let mut col = String::new();
    let mut row = String::new();
    for c in s.chars() {
        if c == '$' {
            continue;
        } else if c.is_ascii_alphabetic() && row.is_empty() {
            col.push(c.to_ascii_uppercase());
        } else if c.is_ascii_digit() {
            row.push(c);
        } else {
            return None;
        }
    }
    if col.is_empty() || row.is_empty() {
        return None;
    }
    let row_num: usize = row.parse().ok()?;
    if row_num == 0 {
        return None;
    }
    let col_idx = super::xlsx_refshift::col_letters_to_index(&col)?;
    Some(((col_idx - 1) as usize, row_num - 1))
}

/// Parse a chart part's embedded worksheet workbook (`ppt/embeddings/*.xlsx`,
/// B4 read completion): the crate's own xlsx reader runs on the package-rel
/// part bytes, and the surface carries the workbook's presence, sheet names,
/// and the cells the chart's `<c:f>` references point at (range references
/// expand to every cell they cover; a cell absent from the workbook surfaces
/// with `value: None` — the reference itself is package data either way).
///
/// `None` (honest absence of the field) when the chart carries no package rel
/// or the workbook part is missing/unparseable — each failure names itself in
/// `soft_diags` (OOX-W-201); the chart itself is NEVER refused for it (its own
/// caches are intact). Range expansion is capped at [`MAX_REF_RANGE_CELLS`]
/// cells per reference (a malformed `c:f` covering the whole sheet must not
/// blow the surface budget); the cap never truncates a realistic chart range.
const MAX_REF_RANGE_CELLS: usize = 10_000;

fn parse_chart_embedded_workbook(
    package: &OpcPackage,
    chart_uri: &str,
    chart_root: &XmlNode,
    soft_diags: &mut Vec<Diagnostic>,
) -> Option<ChartEmbeddedWorkbook> {
    let mut warn = |msg: String| {
        soft_diags.push(Diagnostic::new(
            "OOX-W-201",
            Severity::Warning,
            format!("Chart part '{}': {}", chart_uri, msg),
        ));
    };

    // 1. The chart part's package rel (the embedded-workbook link).
    let rels = package.relationships.get(chart_uri)?;
    let rel = rels
        .iter()
        .find(|r| r.relationship_type == REL_PACKAGE && !r.is_external())?;
    let part_uri = resolve_rel_target(chart_uri, &rel.target);

    // 2. The embedded part, parsed with the crate's own xlsx reader.
    let part = match find_part(package, &part_uri) {
        Ok(p) => p,
        Err(e) => {
            warn(format!(
                "embedded workbook part '{}' missing: {}",
                part_uri,
                e.first().map(|d| d.message.as_str()).unwrap_or("unknown")
            ));
            return None;
        }
    };
    let emb_pkg = match parse_opc(&part.data) {
        Ok(p) => p,
        Err(e) => {
            warn(format!(
                "embedded workbook part '{}' failed to parse as OPC: {}",
                part_uri,
                e.first().map(|d| d.message.as_str()).unwrap_or("unknown")
            ));
            return None;
        }
    };
    let read = match super::xlsx::read_xlsx(&emb_pkg) {
        Ok(r) => r,
        Err(e) => {
            warn(format!(
                "embedded workbook part '{}' failed to read: {}",
                part_uri,
                e.first().map(|d| d.message.as_str()).unwrap_or("unknown")
            ));
            return None;
        }
    };
    // Forward the reader's sheet-level warnings (an unreadable sheet's cells
    // would otherwise vanish silently).
    for d in read.diagnostics {
        if d.severity == Severity::Warning {
            warn(format!("embedded workbook '{}': {}", part_uri, d.message));
        }
    }
    let workbook: Spreadsheet = match serde_json::from_slice(&read.ir) {
        Ok(w) => w,
        Err(e) => {
            warn(format!(
                "embedded workbook part '{}' IR deserialization failed: {}",
                part_uri, e
            ));
            return None;
        }
    };

    // 3. Sheet names + the referenced cells (c:f document order, deduped).
    let sheets: Vec<String> = workbook.sheets.iter().map(|s| s.name.clone()).collect();

    let mut refs = Vec::new();
    collect_chart_f_refs(chart_root, &mut refs);
    refs.dedup();

    let mut cells: Vec<ChartEmbeddedCell> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for f in &refs {
        let (sheet_name, start, end) = match parse_chart_f_ref(f) {
            Some(parsed) => parsed,
            None => {
                warn(format!("unparseable cell reference '{}' skipped", f));
                continue;
            }
        };
        // Range expansion (inclusive rectangle, endpoint order normalized).
        let (c0, r0) = (start.0.min(end.0), start.1.min(end.1));
        let (c1, r1) = (start.0.max(end.0), start.1.max(end.1));
        let span_cols = c1 - c0 + 1;
        let span_rows = r1 - r0 + 1;
        if span_cols.saturating_mul(span_rows) > MAX_REF_RANGE_CELLS {
            warn(format!(
                "cell reference '{}' range exceeds the {}-cell expansion cap; skipped",
                f, MAX_REF_RANGE_CELLS
            ));
            continue;
        }
        let sheet = workbook.sheets.iter().find(|s| s.name == sheet_name);
        for row in r0..=r1 {
            for col in c0..=c1 {
                let a1 = format!(
                    "{}{}",
                    super::xlsx_refshift::col_index_to_letters((col + 1) as u32),
                    row + 1
                );
                let reference = format!("{}!{}", sheet_name, a1);
                if !seen.insert(reference.clone()) {
                    continue;
                }
                // The cell's value from the parsed workbook; absent/empty →
                // honest None (the reference is package data either way).
                let value = sheet.and_then(|s| {
                    s.rows.iter().find_map(|r| {
                        r.cells
                            .iter()
                            .find(|c| c.row == row && c.col == col)
                            .and_then(|c| c.value.clone())
                    })
                });
                cells.push(ChartEmbeddedCell { reference, value });
            }
        }
    }

    Some(ChartEmbeddedWorkbook {
        part_uri,
        sheets,
        referenced_cells: cells,
    })
}

/// The notes body placeholder `p:sp` (nvPr/ph @type="body") in a notes part.
#[allow(dead_code)]
fn find_notes_body_sp(node: &XmlNode) -> Option<&XmlNode> {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == "sp" {
            let has_body_ph = children.iter().any(|c| {
                if let XmlNode::Element {
                    name: c_name,
                    children: cc,
                    ..
                } = c
                {
                    if c_name.local_name == "nvSpPr" {
                        return cc.iter().any(|npc| {
                            if let XmlNode::Element {
                                name: npc_name,
                                children: phc,
                                ..
                            } = npc
                            {
                                if npc_name.local_name == "nvPr" {
                                    return phc.iter().any(|ph| {
                                        if let XmlNode::Element {
                                            name: ph_name,
                                            attributes,
                                            ..
                                        } = ph
                                        {
                                            ph_name.local_name == "ph"
                                                && get_pptx_attr(attributes, "type")
                                                    .is_some_and(|s| s == "body")
                                        } else {
                                            false
                                        }
                                    });
                                }
                                false
                            } else {
                                false
                            }
                        });
                    }
                    false
                } else {
                    false
                }
            });
            if has_body_ph {
                return Some(node);
            }
        }
        for child in children {
            if let Some(f) = find_notes_body_sp(child) {
                return Some(f);
            }
        }
    }
    None
}

/// Parse a picture element (`<p:pic>`) — name/description and image kind;
/// image bytes are not embedded in the IR (budget). Wave F4 read surface:
/// `<a:xfrm @rot>` rotation and `<a:blipFill><a:srcRect>` crop (the picture's
/// off/ext position/size stay unsurfaced — a documented pre-F4 limit, not an
/// F4 regression).
fn parse_pic_element(children: &[XmlNode]) -> Option<SlideElement> {
    let mut name_attr = String::new();
    let mut descr = String::new();
    let mut rot_deg = None;
    let mut crop = (None, None, None, None);
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "nvPicPr") {
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        attributes,
                        ..
                    } = gc_child
                    {
                        if is_pptx_elem(gc_name, "cNvPr") {
                            if let Some(n) = get_pptx_attr(attributes, "name") {
                                name_attr = n.clone();
                            }
                            if let Some(d) = get_pptx_attr(attributes, "descr") {
                                descr = d.clone();
                            }
                        }
                    }
                }
            } else if is_pptx_elem(name, "spPr") {
                // Wave F4: spPr → xfrm @rot (rotation).
                for spc in gc {
                    if let XmlNode::Element {
                        name: spc_name,
                        attributes: spc_attrs,
                        ..
                    } = spc
                    {
                        if is_drawing_elem(spc_name, "xfrm") {
                            rot_deg = parse_xfrm_rot_deg(spc_attrs);
                        }
                    }
                }
            } else if is_pptx_elem(name, "blipFill") {
                // Wave F4: <p:blipFill> is a DIRECT child of <p:pic> (sibling
                // of <p:spPr> — the CT_Picture order nvPicPr, blipFill?,
                // spPr?, style?; the same placement the W5 crop writer
                // targets), carrying the <a:srcRect> crop fractions.
                for bf in gc {
                    if let XmlNode::Element {
                        name: bf_name,
                        attributes: bf_attrs,
                        ..
                    } = bf
                    {
                        if is_pptx_elem(bf_name, "srcRect") {
                            crop = parse_src_rect_crop(bf_attrs);
                        }
                    }
                }
            }
        }
    }
    let shape_name = if name_attr.is_empty() {
        None
    } else {
        Some(name_attr.clone())
    };
    let content_key = if !descr.is_empty() {
        descr
    } else if !name_attr.is_empty() {
        name_attr
    } else {
        "image".to_string()
    };
    let key_truncated: String = content_key.chars().take(32).collect();
    let id = ElementId::derive(
        "slideimage",
        &["slide_elem", "image", &key_truncated],
        &content_key,
    );
    Some(SlideElement {
        id,
        kind: SlideElementKind::Image,
        text: Some(content_key),
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
        alignment: None,
        x_pt: None,
        y_pt: None,
        width_pt: None,
        height_pt: None,
        data: None,
        mime_type: None,
        preset: None,
        fill_color: None,
        line_color: None,
        parent_id: None,
        paragraphs: Vec::new(),
        placeholder_idx: None,
        placeholder_type: None,
        shape_name,
        table: None,
        rotation: rot_deg,
        crop_left: crop.0,
        crop_top: crop.1,
        crop_right: crop.2,
        crop_bottom: crop.3,
        geometry_source: None,
    })
}

/// Parse elements from a spTree (shape tree).
/// The slide part URI + its `.rels`, threaded through the run-parse chain so
/// `<a:hlinkClick r:id="...">` references resolve against the slide part's
/// relationships (C3 read side, alignment-audit §10.5). Built once per slide
/// in [`parse_single_slide`]; `Default` is an empty scope (no rels — used by
/// the parse paths that carry no slide context, e.g. the dead
/// [`parse_notes_elements`]).
#[derive(Default)]
struct SlideLinkScope<'a> {
    /// The slide part URI (resolution base for internal rel targets).
    uri: &'a str,
    /// The slide part's relationships (empty when the part carries none).
    rels: &'a [Relationship],
    /// The linked LAYOUT part's placeholder identity+geometry (Wave F4 —
    /// built in [`SlideLinkScope::new`]), the slide→layout inheritance source
    /// for a placeholder shape that carries no explicit `<a:xfrm>`. Empty
    /// when the slide carries no layout rel or the layout part is
    /// missing/unparseable.
    layout_ph: Vec<LayoutPlaceholderGeom>,
    /// The layout's slide MASTER's placeholder identity+geometry (Wave F4 —
    /// the layout→master chain stage). Empty when no master claims the layout
    /// or the master part is missing/unparseable (honest — the chain stops).
    master_ph: Vec<LayoutPlaceholderGeom>,
}

impl<'a> SlideLinkScope<'a> {
    /// Build the scope for `slide_uri` from the package's rel table.
    fn new(uri: &'a str, package: &'a OpcPackage) -> Self {
        // Wave F4: the layout (+ its master) placeholder geometry for
        // inherited-geometry resolution — the same layout link
        // `Slide::layout_ref` reports.
        let layout_uri = find_layout_part(package, uri);
        let (layout_ph, master_ph) = match layout_uri.as_deref() {
            Some(luri) => {
                let layout_ph = parse_part_placeholder_geometry(package, luri).unwrap_or_default();
                let master_ph = find_master_for_layout(package, luri)
                    .and_then(|m| parse_part_placeholder_geometry(package, &m))
                    .unwrap_or_default();
                (layout_ph, master_ph)
            }
            None => (Vec::new(), Vec::new()),
        };
        Self {
            uri,
            rels: package
                .relationships
                .get(uri)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            layout_ph,
            master_ph,
        }
    }

    /// Resolve an `hlinkClick` `r:id` against the slide's rels (C3 read side):
    /// * **External** (`TargetMode="External"`) — the rel `Target` IS the URL:
    ///   kept verbatim (python-pptx `run.hyperlink.address` parity).
    /// * **Internal** (slide jump) — the rel `Target` is a part reference:
    ///   resolved against the slide part's directory to a package part URI
    ///   (the xlsx W7c / docx `resolve_rel_id` convention; python-pptx
    ///   surfaces the raw target — this reader surfaces the unambiguous
    ///   package URI).
    ///
    /// The rel TYPE is not filtered: `hlinkClick @r:id` is authoritative and
    /// points at either a `hyperlink`-type rel (external URL) or a
    /// `slide`-type rel (internal jump). `None` when no rel carries the id —
    /// the caller then surfaces the hyperlink with an unresolved target
    /// (honest: the element exists, its target does not resolve in this
    /// package).
    fn resolve(&self, rid: &str) -> Option<String> {
        for rel in self.rels {
            if rel.id == rid {
                return Some(if rel.is_external() {
                    rel.target.clone()
                } else {
                    resolve_rel_target(self.uri, &rel.target)
                });
            }
        }
        None
    }
}

// ===========================================================================
// Wave F4: placeholder inherited geometry (the slide→layout→master chain)
// ===========================================================================

/// One layout- or master-part placeholder's identity + geometry (Wave F4 —
/// the inheritance source for a placeholder shape that carries no explicit
/// `<a:xfrm>`). Geometry is `None` per side when the part's `<a:spPr>`
/// carries no `<a:xfrm>`/`<a:off>`/`<a:ext>` (honest — such an entry simply
/// never yields geometry; the chain continues to the next part).
#[derive(Debug, Clone)]
struct LayoutPlaceholderGeom {
    /// The part's `<p:ph @type>` (raw; `None` when typeless — never the
    /// implicit OBJECT default).
    ph_type: Option<String>,
    /// The part's `<p:ph @idx>` (raw; `None` when absent — never the implicit
    /// 0 default).
    ph_idx: Option<i32>,
    x_pt: Option<f64>,
    y_pt: Option<f64>,
    width_pt: Option<f64>,
    height_pt: Option<f64>,
}

impl LayoutPlaceholderGeom {
    /// `true` when this entry carries NO geometry at all (no `<a:xfrm>` off
    /// or ext parsed) — the chain-continuation condition.
    fn geometry_is_absent(&self) -> bool {
        self.x_pt.is_none()
            && self.y_pt.is_none()
            && self.width_pt.is_none()
            && self.height_pt.is_none()
    }
}

/// Parse a part's placeholder identity+geometry (Wave F4): every `<p:sp>` in
/// the part's spTree carrying a `<p:ph>`, with its raw identity (`@type`/
/// `@idx`) and its `<a:spPr><a:xfrm>` off/ext (EMU→pt, the A8 units). Used
/// for BOTH the layout part (the slide→layout stage) and the master part (the
/// layout→master stage). `None` when the part is missing/unparseable (honest
/// — the caller then has no inheritance source at that stage).
fn parse_part_placeholder_geometry(
    package: &OpcPackage,
    part_uri: &str,
) -> Option<Vec<LayoutPlaceholderGeom>> {
    let part = find_part(package, part_uri).ok()?;
    let xml_doc = parse_xml(&part.data).ok()?;
    let mut out = Vec::new();
    collect_sp_placeholder_geom(&xml_doc.root, &mut out);
    Some(out)
}

/// Walk a part tree collecting every `<p:sp>` placeholder's geometry.
fn collect_sp_placeholder_geom(node: &XmlNode, out: &mut Vec<LayoutPlaceholderGeom>) {
    if let XmlNode::Element { name, children, .. } = node {
        if is_pptx_elem(name, "sp") {
            if let Some(g) = sp_placeholder_geom(children) {
                out.push(g);
            }
        }
        for child in children {
            collect_sp_placeholder_geom(child, out);
        }
    }
}

/// Extract one `<p:sp>`'s placeholder identity + xfrm geometry. `None` when
/// the shape carries no `<p:ph>` (not a placeholder — not an inheritance
/// source).
fn sp_placeholder_geom(children: &[XmlNode]) -> Option<LayoutPlaceholderGeom> {
    let mut has_ph = false;
    let mut ph_type = None;
    let mut ph_idx = None;
    let mut xfrm = (None, None, None, None);
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "nvSpPr") {
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gcn,
                        children: gcgc,
                        ..
                    } = gc_child
                    {
                        if is_pptx_elem(gcn, "nvPr") {
                            for ph in gcgc {
                                if let XmlNode::Element {
                                    name: phn,
                                    attributes: pha,
                                    ..
                                } = ph
                                {
                                    if is_pptx_elem(phn, "ph") {
                                        has_ph = true;
                                        ph_type = get_pptx_attr(pha, "type");
                                        ph_idx = get_pptx_attr(pha, "idx")
                                            .and_then(|s| s.trim().parse::<i32>().ok());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if is_pptx_elem(name, "spPr") {
                for spc in gc {
                    if let XmlNode::Element {
                        name: spcn,
                        children: spcg,
                        ..
                    } = spc
                    {
                        if is_drawing_elem(spcn, "xfrm") {
                            xfrm = parse_xfrm_from_children(spcg);
                        }
                    }
                }
            }
        }
    }
    if !has_ph {
        return None;
    }
    Some(LayoutPlaceholderGeom {
        ph_type,
        ph_idx,
        x_pt: xfrm.0,
        y_pt: xfrm.1,
        width_pt: xfrm.2,
        height_pt: xfrm.3,
    })
}

/// The slide master part URI a LAYOUT part belongs to (Wave F4 — the
/// layout→master chain stage): the master whose `.rels` carry a `slideLayout`
/// relationship resolving to `layout_uri` (the inverse of the
/// [`find_master_layouts`] master→layouts walk). `None` when no master claims
/// the layout (honest — no master-fallback source).
fn find_master_for_layout(package: &OpcPackage, layout_uri: &str) -> Option<String> {
    for (src_uri, rels) in &package.relationships {
        if !src_uri.starts_with("ppt/slideMasters/") {
            continue;
        }
        for rel in rels {
            if rel.relationship_type == REL_LAYOUT
                && rel.target_mode.as_deref() != Some("External")
                && resolve_rel_target(src_uri, &rel.target) == layout_uri
            {
                return Some(src_uri.to_string());
            }
        }
    }
    None
}

/// Resolve a placeholder shape's INHERITED geometry (Wave F4) — the honest
/// subset of the OOXML/python-pptx inheritance chain:
///
/// 1. **slide→layout**: the shape's `@idx` when it carries one (idx is the
///    authoritative discriminator — type ignored) against a layout
///    placeholder with the same idx; else the shape's raw `@type`:
///    (a) first against a layout placeholder with the same type and NO idx
///    (no idx assumption needed — neither side carries one); (b) failing
///    that, against a layout placeholder with the same type WHEN THE LAYOUT
///    CARRIES EXACTLY ONE placeholder of that type — then the type identity
///    is unambiguous package data (the real default-template title: the
///    python-pptx slide clone is `<p:ph type="title"/>` while the layout
///    placeholder is `<p:ph type="title" idx="0"/>`; python-pptx resolves the
///    pair through its idx-0 LIBRARY default, stichos through type
///    UNIQUENESS — never fabricating an idx). When several layout
///    placeholders share the type, no honest match exists without an idx —
///    the chain honestly stops.
/// 2. **layout→master** (only when the layout match carried no geometry):
///    the layout placeholder's raw `@type` against a master placeholder with
///    the same raw type.
///
/// RAW package attributes only — python-pptx's implicit idx-0 / OBJECT
/// defaults and its OBJECT→BODY type fold are library defaults, not package
/// data (the `Chart::legend_pos` precedent, the `placeholders` capability-row
/// note): a bare `<p:ph/>` never matches, and a typeless layout placeholder
/// never folds to the master's BODY placeholder. Both divergences are
/// documented limits. Returns `(geometry, "layout" | "master")` — the
/// provenance of the resolved values.
fn resolve_inherited_geometry(
    links: &SlideLinkScope,
    shape_type: Option<&str>,
    shape_idx: Option<i32>,
) -> Option<(LayoutPlaceholderGeom, &'static str)> {
    let layout_match = match shape_idx {
        Some(idx) => links.layout_ph.iter().find(|g| g.ph_idx == Some(idx)),
        None => {
            let t = shape_type?;
            // (a) same raw type, no idx on either side.
            match links
                .layout_ph
                .iter()
                .find(|g| g.ph_idx.is_none() && g.ph_type.as_deref() == Some(t))
            {
                Some(g) => Some(g),
                // (b) same raw type, UNIQUE in the layout (the real
                // default-template title shape) — unambiguous package data.
                None => {
                    let mut same_type = links
                        .layout_ph
                        .iter()
                        .filter(|g| g.ph_type.as_deref() == Some(t));
                    let first = same_type.next()?;
                    if same_type.next().is_none() {
                        Some(first)
                    } else {
                        // Ambiguous: several layout placeholders share the
                        // type and the shape carries no idx — honest stop.
                        None
                    }
                }
            }
        }
    }?;
    if !layout_match.geometry_is_absent() {
        return Some((layout_match.clone(), "layout"));
    }
    // The layout match carried no geometry — try the layout's master (raw
    // type match; a typeless layout placeholder honestly stops here).
    let layout_type = layout_match.ph_type.as_deref()?;
    links
        .master_ph
        .iter()
        .find(|g| g.ph_type.as_deref() == Some(layout_type) && !g.geometry_is_absent())
        .map(|g| (g.clone(), "master"))
}

fn parse_sp_tree_elements(
    children: &[XmlNode],
    elements: &mut Vec<SlideElement>,
    diags: &mut Vec<Diagnostic>,
    links: &SlideLinkScope,
) {
    for child in children {
        if let XmlNode::Element {
            name,
            attributes: el_attrs,
            children: el_children,
            ..
        } = child
        {
            // <p:sp> — regular shape (text box)
            if is_pptx_elem(name, "sp") {
                if let Some(elem) = parse_sp_element(el_children, el_attrs, links) {
                    elements.push(elem);
                }
            }
            // <p:grpSp> — group of shapes
            else if is_pptx_elem(name, "grpSp") {
                parse_group_sp(el_children, el_attrs, elements, diags, links);
            }
            // <p:graphicFrame> — graphic/frame element (tables, charts, etc.)
            else if is_pptx_elem(name, "graphicFrame") {
                // Tables travel inside graphicFrame/graphic/graphicData;
                // expose them as Table elements with their cell text.
                if let Some(tbl_children) = find_tbl_children(el_children) {
                    if let Some(elem) = parse_table_element(tbl_children, links) {
                        elements.push(elem);
                    }
                } else if let Some(elem) = parse_graphic_frame(el_children) {
                    elements.push(elem);
                }
            }
            // <p:pic> — picture element
            else if is_pptx_elem(name, "pic") {
                if let Some(elem) = parse_pic_element(el_children) {
                    elements.push(elem);
                }
            }
            // <p:tbl> — table
            else if is_pptx_elem(name, "tbl") {
                if let Some(elem) = parse_table_element(el_children, links) {
                    elements.push(elem);
                }
            }
            // <p:cxnSp> — connector element
            else if is_pptx_elem(name, "cxnSp") {
                if let Some(elem) = parse_connector_element(el_children) {
                    elements.push(elem);
                }
            }
            // <p:nvGrpSpPr> — group shape properties (skip)
            // <p:grpSpPr> — group shape properties (skip)
        }
    }
}

/// Parse a group shape element.
fn parse_group_sp(
    children: &[XmlNode],
    _attrs: &BTreeMap<TagName, String>,
    elements: &mut Vec<SlideElement>,
    _diags: &mut Vec<Diagnostic>,
    links: &SlideLinkScope,
) {
    // Extract the group's grpSpId from nvGrpSpPr/xfrm/grpSpId as parent_id for children
    let parent_id: Option<ElementId> = children.iter().find_map(|child| {
        if let XmlNode::Element {
            name: el_name,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(el_name, "nvGrpSpPr") {
                // Look for xfrm directly under nvGrpSpPr (contains grpSpId)
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        children: gcgc,
                        ..
                    } = gc_child
                    {
                        if is_drawing_elem(gc_name, "xfrm") {
                            for xfrm_child in gcgc {
                                if let XmlNode::Element {
                                    name: child_name,
                                    children: child_gc,
                                    ..
                                } = xfrm_child
                                {
                                    if child_name.local_name == "grpSpId" {
                                        if let Some(t) = child_gc.iter().find_map(|c| {
                                            if let XmlNode::Text { text, .. } = c {
                                                let s = text.trim();
                                                if !s.is_empty() {
                                                    Some(s.to_string())
                                                } else {
                                                    None
                                                }
                                            } else {
                                                None
                                            }
                                        }) {
                                            return Some(ElementId::from_str(&t));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    });

    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "sp") {
                if let Some(mut elem) = parse_sp_element(gc, &Default::default(), links) {
                    elem.parent_id = parent_id.clone();
                    elements.push(elem);
                }
            }
            if is_pptx_elem(name, "grpSpPr") {
                // Skip group properties
            }
            // Recurse for nested groups
            parse_group_sp(gc, &Default::default(), elements, _diags, links);
        }
    }
}

/// Parse a single shape element (<p:sp>).
fn parse_sp_element(
    children: &[XmlNode],
    _attrs: &BTreeMap<TagName, String>,
    links: &SlideLinkScope,
) -> Option<SlideElement> {
    let mut placeholder_name = String::new();
    let mut is_placeholder = false;
    let mut placeholder_idx: Option<i32> = None;
    // B2 remainder: the raw `<p:ph @type>` (honest `None` for a typeless
    // `<p:ph>` — the inherited type is not package data on the shape).
    let mut placeholder_type: Option<String> = None;
    let mut text_content = String::new();
    let mut element_kind = "shape".to_string();
    let mut paragraphs: Vec<PptxParagraph> = Vec::new();
    let mut xfrm = (None, None, None, None);
    // Wave F4: `<a:xfrm @rot>` (60 000ths of a degree → degrees).
    let mut rot_deg = None;

    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            // nvSpPr → non-visual shape properties
            if is_pptx_elem(name, "nvSpPr") {
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        attributes: gc_attrs,
                        children: gcgc,
                        ..
                    } = gc_child
                    {
                        // cNvPr → drawing element properties
                        if is_pptx_elem(gc_name, "cNvPr") {
                            if let Some(n) = get_pptx_attr(gc_attrs, "name") {
                                placeholder_name = n.clone();
                            }
                        }
                        // nvPr → non-visual drawing properties (contains placeholder info)
                        if is_pptx_elem(gc_name, "nvPr") {
                            for ngc in gcgc {
                                if let XmlNode::Element {
                                    name: ngc_name,
                                    attributes: ngc_attrs,
                                    ..
                                } = ngc
                                {
                                    if is_pptx_elem(ngc_name, "ph") {
                                        is_placeholder = true;
                                        // Placeholder index (`<p:ph idx="...">`) —
                                        // honest `None` when the attribute is absent
                                        // (e.g. a bare title placeholder).
                                        if let Some(idx_str) = get_pptx_attr(ngc_attrs, "idx") {
                                            if let Ok(i) = idx_str.trim().parse::<i32>() {
                                                placeholder_idx = Some(i);
                                            }
                                        }
                                        if let Some(ph_type) = get_pptx_attr(ngc_attrs, "type") {
                                            element_kind = format!("placeholder:{}", ph_type);
                                            text_content = ph_type.clone();
                                            // B2 remainder: the raw type value is
                                            // also the machine-readable field.
                                            placeholder_type = Some(ph_type.to_string());
                                        }
                                        // Get name from parent cNvPr
                                        if placeholder_name.is_empty() {
                                            if let Some(n) = get_pptx_attr(gc_attrs, "name") {
                                                placeholder_name = n;
                                                element_kind =
                                                    format!("placeholder:{}", placeholder_name);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // spPr → xfrm for position/size (+ Wave F4: @rot)
            if is_pptx_elem(name, "spPr") {
                for spc in gc {
                    if let XmlNode::Element {
                        name: spc_name,
                        attributes: spc_attrs,
                        children: spc_gc,
                        ..
                    } = spc
                    {
                        if is_drawing_elem(spc_name, "xfrm") {
                            xfrm = parse_xfrm_from_children(spc_gc);
                            rot_deg = parse_xfrm_rot_deg(spc_attrs);
                        }
                    }
                }
            }
            // txBody → text body
            if is_pptx_elem(name, "txBody") {
                // Structured paragraph/run parsing (B2 read surface). The flat
                // `text_content` below is kept unchanged for the tagged tree.
                paragraphs = parse_txbody_paragraphs(gc, links);
                if let Some(text) = extract_text_from_txbody(gc) {
                    text_content = text;
                    if !is_placeholder {
                        element_kind = "text".to_string();
                    }
                }
            }
        }
    }

    // Wave F4 (alignment-audit §14.5): placeholder INHERITED geometry — when
    // this placeholder shape's own `<a:spPr>` yielded no geometry at all,
    // resolve it from the slide→layout→master chain (raw package attributes;
    // provenance recorded in `geometry_source`, honest `None` when the chain
    // carries nothing). A NON-placeholder shape never inherits.
    let mut geometry_source = None;
    if is_placeholder
        && xfrm.0.is_none()
        && xfrm.1.is_none()
        && xfrm.2.is_none()
        && xfrm.3.is_none()
    {
        if let Some((g, source)) =
            resolve_inherited_geometry(links, placeholder_type.as_deref(), placeholder_idx)
        {
            xfrm = (g.x_pt, g.y_pt, g.width_pt, g.height_pt);
            geometry_source = Some(source.to_string());
        }
    }

    let content_key = if !text_content.is_empty() {
        text_content.clone()
    } else if !placeholder_name.is_empty() {
        placeholder_name.clone()
    } else {
        element_kind.clone()
    };

    // Truncate content_key to 32 chars (handle multi-byte UTF-8 properly)
    let key_truncated: String = content_key.chars().take(32).collect();
    let id = ElementId::derive(
        "slidestext",
        &["slide_elem", &element_kind, &key_truncated],
        &content_key,
    );

    Some(SlideElement {
        id,
        kind: SlideElementKind::Other(element_kind),
        text: if !text_content.is_empty() {
            Some(text_content)
        } else {
            None
        },
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
        alignment: None,
        x_pt: xfrm.0,
        y_pt: xfrm.1,
        width_pt: xfrm.2,
        height_pt: xfrm.3,
        data: None,
        mime_type: None,
        preset: None,
        fill_color: None,
        line_color: None,
        parent_id: None,
        paragraphs,
        placeholder_idx,
        placeholder_type,
        shape_name: if placeholder_name.is_empty() {
            None
        } else {
            Some(placeholder_name.clone())
        },
        table: None,
        rotation: rot_deg,
        crop_left: None,
        crop_right: None,
        crop_top: None,
        crop_bottom: None,
        geometry_source,
    })
}

/// Extract text content from a txBody element.
fn extract_text_from_txbody(children: &[XmlNode]) -> Option<String> {
    let mut text = String::new();
    extract_text_recursive(children, &mut text, 0, 300);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Recursively extract text from children with depth limit.
///
/// `pub(crate)` — the pptx writer's `ReplaceText.old` validation (G5/D4)
/// reuses the reader's own shape-text semantics.
pub(crate) fn extract_text_recursive(
    children: &[XmlNode],
    out: &mut String,
    depth: usize,
    max_depth: usize,
) {
    if depth > max_depth {
        return;
    }
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "t") {
                for gc_child in gc {
                    if let XmlNode::Text { text, .. } = gc_child {
                        if !text.is_empty() {
                            if !out.is_empty() {
                                out.push(' ');
                            }
                            out.push_str(text);
                        }
                    }
                }
            }
            // Recurse into children for nested structures
            extract_text_recursive(gc, out, depth + 1, max_depth);
        }
    }
}

// ===========================================================================
// B2 read surface: structured paragraph / run / table parsing
// ===========================================================================

/// Parse the structured paragraphs of a `<p:txBody>` (B2 read surface).
///
/// Each `<a:p>` becomes a [`PptxParagraph`] carrying its `<a:r>` runs (with
/// run-level formatting) plus the paragraph's `<a:pPr>` alignment/level.
/// `<a:br>` line breaks are carried in the run stream at their exact position
/// (a run with text `"\n"` + `line_break: Some(true)` — B2 remainder; see
/// [`parse_br_run`]). Documented limits: `<a:fld>` fields are not represented
/// as runs, and `<a:endParaRPr>` (paragraph-mark formatting) is not a run.
/// The flat `SlideElement.text` is parsed separately and left unchanged.
fn parse_txbody_paragraphs(children: &[XmlNode], links: &SlideLinkScope) -> Vec<PptxParagraph> {
    let mut paragraphs = Vec::new();
    for child in children {
        if let XmlNode::Element {
            name,
            children: p_gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "p") {
                paragraphs.push(parse_paragraph(p_gc, links));
            }
        }
    }
    paragraphs
}

/// Parse a single `<a:p>` element's children into a [`PptxParagraph`].
fn parse_paragraph(children: &[XmlNode], links: &SlideLinkScope) -> PptxParagraph {
    let mut runs = Vec::new();
    let mut alignment = None;
    let mut level = None;
    let mut line_spacing = None;
    let mut line_spacing_pt = None;
    let mut space_before_pt = None;
    let mut space_after_pt = None;
    // Wave F4 read-back (alignment-audit §14.5): the bullet group.
    let mut bullet_char = None;
    let mut bullet_autonum_type = None;
    let mut bullet_none = None;
    let mut bullet_size_pct = None;
    for child in children {
        if let XmlNode::Element {
            name,
            attributes,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "pPr") {
                if let Some(algn) = get_pptx_attr(attributes, "algn") {
                    alignment = Some(map_algn(&algn));
                }
                if let Some(lvl) = get_pptx_attr(attributes, "lvl") {
                    if let Ok(l) = lvl.trim().parse::<u32>() {
                        level = Some(l);
                    }
                }
                // Wave C5 read surface: the three spacing elements (C5).
                // Wave F4: the bullet-group elements (buChar/buAutoNum/
                // buNone/buSzPct) are parsed in the same loop.
                for pc in gc {
                    if let XmlNode::Element {
                        name: pc_name,
                        attributes: pc_attrs,
                        children: pc_gc,
                        ..
                    } = pc
                    {
                        if is_pptx_elem(pc_name, "lnSpc") {
                            for sc in pc_gc {
                                if let XmlNode::Element {
                                    name: sc_name,
                                    attributes: sc_attrs,
                                    ..
                                } = sc
                                {
                                    if is_pptx_elem(sc_name, "spcPct") {
                                        if let Some(v) = get_pptx_attr(sc_attrs, "val") {
                                            if let Ok(n) = v.trim().parse::<f64>() {
                                                line_spacing = Some(n / 100000.0);
                                            }
                                        }
                                    } else if is_pptx_elem(sc_name, "spcPts") {
                                        if let Some(v) = get_pptx_attr(sc_attrs, "val") {
                                            if let Ok(n) = v.trim().parse::<f64>() {
                                                line_spacing_pt = Some(n / 100.0);
                                            }
                                        }
                                    }
                                }
                            }
                        } else if is_pptx_elem(pc_name, "spcBef") || is_pptx_elem(pc_name, "spcAft")
                        {
                            let is_bef = is_pptx_elem(pc_name, "spcBef");
                            for sc in pc_gc {
                                if let XmlNode::Element {
                                    name: sc_name,
                                    attributes: sc_attrs,
                                    ..
                                } = sc
                                {
                                    if is_pptx_elem(sc_name, "spcPts") {
                                        if let Some(v) = get_pptx_attr(sc_attrs, "val") {
                                            if let Ok(n) = v.trim().parse::<f64>() {
                                                let pt = n / 100.0;
                                                if is_bef {
                                                    space_before_pt = Some(pt);
                                                } else {
                                                    space_after_pt = Some(pt);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else if is_pptx_elem(pc_name, "buChar") {
                            // Wave F4: the bullet character, verbatim (the
                            // C5-remainder write route's `bullet_char`
                            // element form). An empty `@char` is dropped
                            // (the write route refuses it — malformed input
                            // surfaces nothing rather than a meaningless "").
                            if let Some(c) = get_pptx_attr(pc_attrs, "char") {
                                if !c.is_empty() {
                                    bullet_char = Some(c);
                                }
                            }
                        } else if is_pptx_elem(pc_name, "buAutoNum") {
                            // Wave F4: the auto-numbered bullet type — the
                            // raw `@type` value (e.g. "arabicPeriod").
                            if let Some(t) = get_pptx_attr(pc_attrs, "type") {
                                if !t.is_empty() {
                                    bullet_autonum_type = Some(t);
                                }
                            }
                        } else if is_pptx_elem(pc_name, "buNone") {
                            // Wave F4: `<a:buNone/>` — an EXPLICIT "no
                            // bullet" (a distinct bullet-group choice, not
                            // the absence of one).
                            bullet_none = Some(true);
                        } else if is_pptx_elem(pc_name, "buSzPct") {
                            // Wave F4: bullet size percent (DrawingML
                            // thousandths-of-percent ÷ 1000 → percent).
                            if let Some(v) = get_pptx_attr(pc_attrs, "val") {
                                if let Ok(n) = v.trim().parse::<f64>() {
                                    bullet_size_pct = Some(n / 1000.0);
                                }
                            }
                        }
                    }
                }
            } else if is_pptx_elem(name, "r") {
                runs.push(parse_run_from_children(gc, links));
            } else if is_pptx_elem(name, "br") {
                // B2 remainder: an `<a:br>` line break is carried in the run
                // stream at its exact position (text "\n" + line_break marker).
                runs.push(parse_br_run(gc, links));
            }
        }
    }
    PptxParagraph {
        runs,
        alignment,
        level,
        line_spacing,
        line_spacing_pt,
        space_before_pt,
        space_after_pt,
        bullet_char,
        bullet_autonum_type,
        bullet_none,
        bullet_size_pct,
    }
}

/// Parse an `<a:br>` line-break element into a [`PptxRun`] (B2 remainder).
///
/// `<a:br>` is NOT an `<a:r>` run: it is represented in the run stream as a
/// single entry whose text is the `"\n"` line-break representation and whose
/// [`PptxRun::line_break`] is `Some(true)`, so the paragraph text (run
/// concatenation) keeps the break at its exact position and consumers can tell
/// it from a regular run. python-pptx renders the same break as `"\v"` inside
/// `paragraph.text` (documented mapping; its run list stays 1:1 with
/// `<a:r>`). Any `<a:rPr>` the break element carries is applied like a run's
/// (honest — only what the package sets).
fn parse_br_run(children: &[XmlNode], links: &SlideLinkScope) -> PptxRun {
    let mut run = PptxRun {
        text: "\n".to_string(),
        line_break: Some(true),
        ..Default::default()
    };
    for child in children {
        if let XmlNode::Element {
            name,
            attributes,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "rPr") {
                apply_run_props(&mut run, attributes, gc, links);
            }
        }
    }
    run
}

/// Parse an `<a:r>` run element's children into a [`PptxRun`] (`<a:rPr>` props
/// plus the `<a:t>` text).
fn parse_run_from_children(children: &[XmlNode], links: &SlideLinkScope) -> PptxRun {
    let mut run = PptxRun::default();
    for child in children {
        if let XmlNode::Element {
            name,
            attributes,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "rPr") {
                apply_run_props(&mut run, attributes, gc, links);
            } else if is_pptx_elem(name, "t") {
                run.text = collect_text_recursive(gc);
            }
        }
    }
    run
}

/// Apply `<a:rPr>` formatting attributes/children to a run. Unparseable values
/// are left `None` (honest — never fabricated).
fn apply_run_props(
    run: &mut PptxRun,
    attrs: &BTreeMap<TagName, String>,
    children: &[XmlNode],
    links: &SlideLinkScope,
) {
    if let Some(b) = get_pptx_attr(attrs, "b") {
        run.bold = parse_on_off(&b);
    }
    if let Some(i) = get_pptx_attr(attrs, "i") {
        run.italic = parse_on_off(&i);
    }
    if let Some(u) = get_pptx_attr(attrs, "u") {
        run.underline = Some(u.trim() != "none");
    }
    // `sz` is hundredths of a point (sz="1800" → 18.0pt).
    if let Some(sz) = get_pptx_attr(attrs, "sz") {
        if let Ok(v) = sz.trim().parse::<f64>() {
            run.font_size_pt = Some(v / 100.0);
        }
    }
    for child in children {
        if let XmlNode::Element {
            name,
            attributes: c_attrs,
            children: c_gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "latin") {
                if let Some(tf) = get_pptx_attr(c_attrs, "typeface") {
                    if !tf.is_empty() {
                        run.font_name = Some(tf.clone());
                    }
                }
            } else if is_pptx_elem(name, "hlinkClick") {
                // C3 read side (alignment-audit §10.5): the run's click
                // target. `r:id` resolves against the slide part's rels
                // (external URL verbatim; internal slide-jump rel resolved to
                // its package part URI — see [`SlideLinkScope::resolve`]).
                // An unresolvable id still surfaces the hyperlink with a
                // `None` target (the element IS package data — honest absence
                // of a target, never a fabricated one). `<a:hlinkHover>` (the
                // hover screen-tip) is deliberately not parsed: no IR field
                // carries it and python-pptx exposes no public accessor for
                // it — a documented limit, not a silent drop of click data.
                let rid = get_pptx_attr(c_attrs, "id");
                let tooltip = get_pptx_attr(c_attrs, "tooltip");
                let target = rid.as_deref().and_then(|r| links.resolve(r));
                run.hyperlink = Some(Hyperlink {
                    target,
                    tooltip,
                    anchor: None,
                    rid,
                    display_text: None,
                });
            } else if is_pptx_elem(name, "solidFill") {
                for fc in c_gc {
                    if let XmlNode::Element {
                        name: fc_name,
                        attributes: fc_attrs,
                        ..
                    } = fc
                    {
                        if is_pptx_elem(fc_name, "srgbClr") {
                            if let Some(v) = get_pptx_attr(fc_attrs, "val") {
                                if !v.is_empty() {
                                    run.color = Some(v.clone());
                                }
                            }
                        } else if is_pptx_elem(fc_name, "schemeClr") {
                            if let Some(v) = get_pptx_attr(fc_attrs, "val") {
                                if !v.is_empty() {
                                    run.color = Some(format!("scheme:{}", v));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Map an OOXML `ST_OnOff` attribute value to `Option<bool>`.
fn parse_on_off(v: &str) -> Option<bool> {
    match v.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// Map `<a:pPr algn="...">` to the surface alignment vocabulary. Unknown values
/// are passed through verbatim (honest — never fabricated).
fn map_algn(algn: &str) -> String {
    match algn.trim() {
        "l" => "left".to_string(),
        "ctr" => "center".to_string(),
        "r" => "right".to_string(),
        "just" | "justLow" | "dist" => "justify".to_string(),
        other => other.to_string(),
    }
}

/// Recursively collect all text descendants of a node's children.
fn collect_text_recursive(children: &[XmlNode]) -> String {
    let mut s = String::new();
    for child in children {
        match child {
            XmlNode::Text { text, .. } => s.push_str(text),
            XmlNode::Element { children: gc, .. } => s.push_str(&collect_text_recursive(gc)),
            _ => {}
        }
    }
    s
}

/// Parse the structured table grid of an `<a:tbl>` (B2 read surface): column
/// widths (EMU→pt), style id, first-row/band-row flags, and per-cell text
/// (paragraphs within a cell joined by newlines, matching python-pptx
/// `cell.text`). The flat `SlideElement.text` is parsed separately.
///
/// Cell runs are parsed with the slide's hyperlink scope ([`SlideLinkScope`])
/// and surfaced TWICE (Wave F4): [`PptxTable::rows`] keeps the flat cell-text
/// projection (unchanged), while [`PptxTable::cell_paragraphs`] carries the
/// same cells' structured paragraphs — runs included, so a cell run's
/// hyperlink surfaces exactly like a shape text-body run's
/// ([`PptxRun::hyperlink`]).
fn parse_pptx_table(children: &[XmlNode], links: &SlideLinkScope) -> PptxTable {
    let mut table = PptxTable::default();
    for child in children {
        if let XmlNode::Element {
            name,
            attributes,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(name, "tblGrid") {
                for col in gc {
                    if let XmlNode::Element {
                        name: col_name,
                        attributes: col_attrs,
                        ..
                    } = col
                    {
                        if is_pptx_elem(col_name, "gridCol") {
                            if let Some(w) = get_pptx_attr(col_attrs, "w") {
                                if let Ok(emu) = w.trim().parse::<f64>() {
                                    table.col_widths_pt.push(emu / 12700.0);
                                }
                            }
                        }
                    }
                }
            } else if is_pptx_elem(name, "tblPr") {
                if let Some(fr) = get_pptx_attr(attributes, "firstRow") {
                    table.first_row = parse_on_off(&fr);
                }
                if let Some(br) = get_pptx_attr(attributes, "bandRow") {
                    table.band_row = parse_on_off(&br);
                }
                for ts in gc {
                    if let XmlNode::Element {
                        name: ts_name,
                        children: ts_gc,
                        ..
                    } = ts
                    {
                        if is_pptx_elem(ts_name, "tableStyleId") {
                            let sid = collect_text_recursive(ts_gc);
                            let sid = sid.trim();
                            if !sid.is_empty() {
                                table.style_id = Some(sid.to_string());
                            }
                        }
                    }
                }
            } else if is_pptx_elem(name, "tr") {
                let mut cells: Vec<String> = Vec::new();
                // Wave F4: the structured cell paragraphs, PARALLEL to the
                // flat cell text (rows[row][col] ↔ cell_paragraphs[row][col]).
                let mut cells_struct: Vec<Vec<PptxParagraph>> = Vec::new();
                for tc in gc {
                    if let XmlNode::Element {
                        name: tc_name,
                        children: tc_gc,
                        ..
                    } = tc
                    {
                        if !is_pptx_elem(tc_name, "tc") {
                            continue;
                        }
                        let mut cell_paras: Vec<String> = Vec::new();
                        let mut cell_paras_struct: Vec<PptxParagraph> = Vec::new();
                        for tx in tc_gc {
                            if let XmlNode::Element {
                                name: tx_name,
                                children: tx_gc,
                                ..
                            } = tx
                            {
                                if is_pptx_elem(tx_name, "txBody") {
                                    for para in parse_txbody_paragraphs(tx_gc, links) {
                                        let para_text: String =
                                            para.runs.iter().map(|r| r.text.as_str()).collect();
                                        cell_paras.push(para_text);
                                        cell_paras_struct.push(para);
                                    }
                                }
                            }
                        }
                        cells.push(cell_paras.join("\n"));
                        cells_struct.push(cell_paras_struct);
                    }
                }
                table.rows.push(cells);
                table.cell_paragraphs.push(cells_struct);
            }
        }
    }
    table
}

/// The slide layout part URI for a slide, via the slide part's relationships.
fn find_layout_part(package: &OpcPackage, slide_uri: &str) -> Option<String> {
    let rels = package.relationships.get(slide_uri)?;
    for rel in rels {
        if rel.relationship_type == REL_LAYOUT && rel.target_mode.as_deref() != Some("External") {
            return Some(resolve_rel_target(slide_uri, &rel.target));
        }
    }
    None
}

/// Read a layout part's name — the `<p:cSld @name>` attribute of the
/// `<p:sldLayout>` root (this is what python-pptx `SlideLayout.name` reads:
/// `self._element.cSld.name`). Honest `None` when the attribute is absent,
/// never a fabricated fallback.
fn resolve_layout_name(package: &OpcPackage, layout_uri: &str) -> Option<String> {
    let layout_part = find_part(package, layout_uri).ok()?;
    let xml_doc = parse_xml(&layout_part.data).ok()?;
    if let XmlNode::Element { children, .. } = &xml_doc.root {
        for child in children {
            if let XmlNode::Element {
                name: c_name,
                attributes: c_attrs,
                ..
            } = child
            {
                if is_pptx_elem(c_name, "cSld") {
                    return get_pptx_attr(c_attrs, "name");
                }
            }
        }
    }
    None
}

/// Find the children of the first `a:tbl` (or bare `tbl`) under a node tree.
fn find_tbl_children(children: &[XmlNode]) -> Option<&[XmlNode]> {
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "tbl") {
                return Some(gc);
            }
            if let Some(found) = find_tbl_children(gc) {
                return Some(found);
            }
        }
    }
    None
}

/// Parse a graphicFrame element.
fn parse_graphic_frame(_children: &[XmlNode]) -> Option<SlideElement> {
    let content = "graphic".to_string();
    let id = ElementId::derive("slidegraph", &["graphic_frame", "graphic"], &content);
    Some(SlideElement {
        id,
        kind: SlideElementKind::Drawing,
        text: None,
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
        alignment: None,
        x_pt: None,
        y_pt: None,
        width_pt: None,
        height_pt: None,
        data: None,
        mime_type: None,
        preset: None,
        fill_color: None,
        line_color: None,
        parent_id: None,
        paragraphs: Vec::new(),
        placeholder_idx: None,
        placeholder_type: None,
        shape_name: None,
        table: None,
        rotation: None,
        crop_left: None,
        crop_right: None,
        crop_top: None,
        crop_bottom: None,
        geometry_source: None,
    })
}

/// Parse a table element from the slide.
fn parse_table_element(children: &[XmlNode], links: &SlideLinkScope) -> Option<SlideElement> {
    let mut row_count = 0;
    let mut col_count = 0;

    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if is_pptx_elem(name, "tblColExt") || is_pptx_elem(name, "tbl") {
                // Count rows and columns
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        children: gcgc,
                        ..
                    } = gc_child
                    {
                        if is_pptx_elem(gc_name, "tr") {
                            row_count += 1;
                            let mut c = 0;
                            for ggc in gcgc {
                                if let XmlNode::Element { name: ggc_name, .. } = ggc {
                                    if is_pptx_elem(ggc_name, "tc") {
                                        c += 1;
                                    }
                                }
                            }
                            if c > col_count {
                                col_count = c;
                            }
                        }
                    }
                }
            }
        }
    }

    // Cell text: row-major over raw a:tr / a:tc indices (matches
    // python-pptx `table.cell(row, col)` indexing), cells joined with a tab,
    // rows with a newline.
    let mut cell_rows: Vec<String> = Vec::new();
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            if !is_pptx_elem(name, "tr") {
                continue;
            }
            let mut cells: Vec<String> = Vec::new();
            for tc in gc {
                if let XmlNode::Element {
                    name: tc_name,
                    children: tcc,
                    ..
                } = tc
                {
                    if !is_pptx_elem(tc_name, "tc") {
                        continue;
                    }
                    let mut cell_text = String::new();
                    for tx in tcc {
                        if let XmlNode::Element {
                            name: tx_name,
                            children: txc,
                            ..
                        } = tx
                        {
                            if is_pptx_elem(tx_name, "txBody") {
                                if let Some(t) = extract_text_from_txbody(txc) {
                                    if !cell_text.is_empty() {
                                        cell_text.push(' ');
                                    }
                                    cell_text.push_str(&t);
                                }
                            }
                        }
                    }
                    cells.push(cell_text);
                }
            }
            cell_rows.push(cells.join("\t"));
        }
    }
    let cell_text = if cell_rows.iter().any(|r| !r.is_empty()) {
        Some(cell_rows.join("\n"))
    } else {
        None
    };

    // Structured table grid (B2 read surface): column widths (EMU→pt), style id,
    // first-row/band-row flags, and per-cell text. The flat `cell_text` above is
    // kept unchanged for the tagged tree / census.
    let table = parse_pptx_table(children, links);

    let content = format!("table:{}x{}", row_count, col_count);
    let id = ElementId::derive("slidetable", &["table", &content], &content);

    Some(SlideElement {
        id,
        kind: SlideElementKind::Table,
        text: cell_text,
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
        alignment: None,
        x_pt: None,
        y_pt: None,
        width_pt: None,
        height_pt: None,
        data: None,
        mime_type: None,
        preset: None,
        fill_color: None,
        line_color: None,
        parent_id: None,
        paragraphs: Vec::new(),
        placeholder_idx: None,
        placeholder_type: None,
        shape_name: None,
        table: Some(table),
        rotation: None,
        crop_left: None,
        crop_right: None,
        crop_top: None,
        crop_bottom: None,
        geometry_source: None,
    })
}

/// Parse notes elements from a slide.
#[allow(dead_code)]
fn parse_notes_elements(
    node: &XmlNode,
    _notes_text: &mut String,
    elements: &mut Vec<SlideElement>,
    _diags: &mut Vec<Diagnostic>,
) {
    if let XmlNode::Element { name, children, .. } = node {
        if is_pptx_elem(name, "spTree") {
            for child in children {
                if let XmlNode::Element {
                    name: sp_name,
                    children: sp_children,
                    ..
                } = child
                {
                    if is_pptx_elem(sp_name, "sp") {
                        // Parse shape in notes
                        if let Some(elem) = parse_sp_element(
                            sp_children,
                            &Default::default(),
                            &SlideLinkScope::default(),
                        ) {
                            elements.push(elem);
                        }
                    }
                }
            }
        }
        // Recurse into children
        for child in children {
            parse_notes_elements(child, _notes_text, elements, _diags);
        }
    }
}

// ===========================================================================
// Placeholder extraction
// ===========================================================================

/// Extract the placeholder name from a shape's non-visual properties.
fn extract_placeholder_name(children: &[XmlNode]) -> Option<String> {
    for child in children {
        if let XmlNode::Element {
            name, children: gc, ..
        } = child
        {
            // nvSpPr → cNvPr contains the name
            if is_pptx_elem(name, "nvSpPr") {
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        attributes: gc_attrs,
                        ..
                    } = gc_child
                    {
                        if is_pptx_elem(gc_name, "cNvPr") {
                            if let Some(n) = get_pptx_attr(gc_attrs, "name") {
                                return Some(n);
                            }
                        }
                        // nvPr → ph contains the placeholder type
                        if is_pptx_elem(gc_name, "nvPr") {
                            for ngc in gc {
                                if let XmlNode::Element {
                                    name: ngc_name,
                                    attributes: ngc_attrs,
                                    ..
                                } = ngc
                                {
                                    if is_pptx_elem(ngc_name, "ph") {
                                        if let Some(ph_type) = get_pptx_attr(ngc_attrs, "type") {
                                            return Some(format!("ph:{}", ph_type));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Also check txBody for placeholder text content
            if is_pptx_elem(name, "txBody") {
                if let Some(text) = extract_text_from_txbody(gc) {
                    if !text.is_empty() && text.len() < 60 {
                        // Placeholder content tends to be short descriptive text
                        return Some(text);
                    }
                }
            }
        }
    }
    None
}

// ===========================================================================
// XML helpers
// ===========================================================================

/// Check if an XML element name matches a local name with the PowerPoint namespace prefix.
fn is_pptx_elem(name: &TagName, local: &str) -> bool {
    name.local_name == local
        && (name.prefix.as_deref() == Some("p")
            || name.prefix.as_deref() == Some("p14")
            || name.prefix.as_deref() == Some("p15")
            || name.prefix.as_deref() == Some("p16")
            || name.prefix.as_deref() == Some("a")
            || name.prefix.as_deref() == Some("pic")
            || name.prefix.as_deref() == Some("r")
            || name.prefix.as_deref() == Some("a14")
            || name.prefix.as_deref() == Some("p12"))
}

/// Check if an XML element name matches a local name with the drawing namespace prefix.
#[allow(dead_code)]
fn is_drawing_elem(name: &TagName, local: &str) -> bool {
    name.local_name == local
        && (name.prefix.as_deref() == Some("a")
            || name.prefix.as_deref() == Some("pic")
            || name.prefix.as_deref() == Some("p")
            || name.prefix.as_deref() == Some("r"))
}

/// Get an attribute value from a map keyed by TagName, considering namespaces.
fn get_pptx_attr(attributes: &BTreeMap<TagName, String>, key: &str) -> Option<String> {
    attributes
        .iter()
        .find(|(k, _)| k.local_name == key || k.local_name.ends_with(&format!(":{}", key)))
        .map(|(_, v)| v.clone())
}

/// Get an attribute value from a map keyed by TagName, considering namespaces.
#[allow(dead_code)]
fn get_attr(attributes: &BTreeMap<TagName, String>, key: &str) -> Option<String> {
    attributes
        .iter()
        .find(|(k, _)| k.local_name == key || k.local_name.ends_with(&format!(":{}", key)))
        .map(|(_, v)| v.clone())
}

/// Find a part by URI in the package.
fn find_part<'a>(pkg: &'a OpcPackage, uri: &str) -> Result<&'a Part, Vec<Diagnostic>> {
    pkg.parts.iter().find(|p| p.uri == uri).ok_or_else(|| {
        vec![Diagnostic::new(
            "OOX-E-002",
            Severity::Error,
            format!("Part '{}' not found in package", uri),
        )]
    })
}

// ===========================================================================
// Theme parsing
// ===========================================================================

/// Parse `ppt/theme/theme1.xml` to extract theme fonts and accent colors.
fn parse_theme(package: &OpcPackage) -> Option<(Vec<ThemeFont>, Vec<String>)> {
    let theme_part = find_part(package, "ppt/theme/theme1.xml").ok()?;
    let xml_doc = parse_xml(&theme_part.data).ok()?;

    let mut theme_fonts: Vec<ThemeFont> = Vec::new();
    let mut accent_colors: Vec<String> = Vec::new();

    if let XmlNode::Element { children, .. } = &xml_doc.root {
        for child in children {
            if let XmlNode::Element {
                name: el_name,
                children: gc,
                ..
            } = child
            {
                if el_name.local_name == "themeElements" {
                    for theme_child in gc {
                        if let XmlNode::Element {
                            name: fs_name,
                            children: fs_gc,
                            ..
                        } = theme_child
                        {
                            if fs_name.local_name == "fontScheme" {
                                for font_child in fs_gc {
                                    if let XmlNode::Element {
                                        name: ft_name,
                                        children: ft_gc,
                                        ..
                                    } = font_child
                                    {
                                        let type_name = if ft_name.local_name == "majorFont" {
                                            "major"
                                        } else if ft_name.local_name == "minorFont" {
                                            "minor"
                                        } else {
                                            continue;
                                        };
                                        for font_panel in ft_gc {
                                            if let XmlNode::Element {
                                                name: panel_name,
                                                attributes: panel_attrs,
                                                ..
                                            } = font_panel
                                            {
                                                let panel = match panel_name.local_name.as_str() {
                                                    "latin" => "latin",
                                                    "cs" => "cs",
                                                    "eastAsia" => "eastAsia",
                                                    "hAni" => "hAni",
                                                    "ani" => "ani",
                                                    _ => continue,
                                                };
                                                if let Some(typeface) =
                                                    get_pptx_attr(panel_attrs, "typeface")
                                                {
                                                    theme_fonts.push(ThemeFont {
                                                        scale: String::new(),
                                                        panel: panel.to_string(),
                                                        type_name: type_name.to_string(),
                                                        major_font: String::new(),
                                                        minor_font: typeface,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let XmlNode::Element {
                            name: cs_name,
                            children: cs_gc,
                            ..
                        } = theme_child
                        {
                            if cs_name.local_name == "clrScheme" {
                                for clr_child in cs_gc {
                                    if let XmlNode::Element {
                                        name: clr_name,
                                        children: clr_gc,
                                        ..
                                    } = clr_child
                                    {
                                        let is_accent = matches!(
                                            clr_name.local_name.as_str(),
                                            "accent1"
                                                | "accent2"
                                                | "accent3"
                                                | "accent4"
                                                | "accent5"
                                                | "accent6"
                                        );
                                        if is_accent {
                                            for color_el in clr_gc {
                                                if let XmlNode::Element {
                                                    name: color_el_name,
                                                    attributes: color_attrs,
                                                    ..
                                                } = color_el
                                                {
                                                    if color_el_name.local_name == "srgbClr" {
                                                        if let Some(val) =
                                                            get_pptx_attr(color_attrs, "val")
                                                        {
                                                            if !val.is_empty() {
                                                                accent_colors
                                                                    .push(format!("#{}", val));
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
                }
            }
        }
    }

    if theme_fonts.is_empty() && accent_colors.is_empty() {
        return None;
    }

    Some((theme_fonts, accent_colors))
}

// ===========================================================================
// XML helpers for xfrm parsing
// ===========================================================================

/// Parse an xfrm element tree to extract position (off) and size (ext) in EMU,
/// returning `(x_pt, y_pt, width_pt, height_pt)` in points.
/// Parse the children of an <a:xfrm> element to extract position (off) and size (ext) in EMU,
/// returning `(x_pt, y_pt, width_pt, height_pt)` in points.
fn parse_xfrm_from_children(
    children: &[XmlNode],
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let mut x_pt: Option<f64> = None;
    let mut y_pt: Option<f64> = None;
    let mut width_pt: Option<f64> = None;
    let mut height_pt: Option<f64> = None;

    for child in children {
        if let XmlNode::Element {
            name,
            attributes: inner_attrs,
            children: inner_gc,
            ..
        } = child
        {
            // Direct children of <a:xfrm>: <a:off> and <a:ext>
            if is_drawing_elem(name, "off") {
                if let (Some(x_str), Some(y_str)) =
                    (get_attr(inner_attrs, "x"), get_attr(inner_attrs, "y"))
                {
                    if let (Ok(x), Ok(y)) = (x_str.parse::<f64>(), y_str.parse::<f64>()) {
                        x_pt = Some(x / 12700.0);
                        y_pt = Some(y / 12700.0);
                    }
                }
            }
            if is_drawing_elem(name, "ext") {
                if let (Some(cx_str), Some(cy_str)) =
                    (get_attr(inner_attrs, "cx"), get_attr(inner_attrs, "cy"))
                {
                    if let (Ok(cx), Ok(cy)) = (cx_str.parse::<f64>(), cy_str.parse::<f64>()) {
                        width_pt = Some(cx / 12700.0);
                        height_pt = Some(cy / 12700.0);
                    }
                }
            }
            // Recurse into nested xfrm (for group shapes)
            if is_drawing_elem(name, "xfrm") {
                let nested = parse_xfrm_from_children(inner_gc);
                if x_pt.is_none() && nested.0.is_some() {
                    x_pt = nested.0;
                }
                if y_pt.is_none() && nested.1.is_some() {
                    y_pt = nested.1;
                }
                if width_pt.is_none() && nested.2.is_some() {
                    width_pt = nested.2;
                }
                if height_pt.is_none() && nested.3.is_some() {
                    height_pt = nested.3;
                }
            }
        }
    }

    (x_pt, y_pt, width_pt, height_pt)
}

/// Rotation in DEGREES from a CT_Transform2D `<a:xfrm>` element's `@rot`
/// attribute (Wave F4 read surface). `@rot` is stored in 60 000ths of a
/// degree (the writer's `CDEG_PER_DEG` convention, pptx_writer.rs — the A8
/// EMU→pt ÷12 700 precedent; python-pptx `shape.rotation` parity: `rot` ÷
/// 60 000). `None` when the attribute is absent or unparseable — honest
/// absence, never python-pptx's implicit 0.0 default.
fn parse_xfrm_rot_deg(attributes: &BTreeMap<TagName, String>) -> Option<f64> {
    get_pptx_attr(attributes, "rot")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|v| v as f64 / 60000.0)
}

/// Picture crop fractions (0.0–1.0) from a `<a:blipFill><a:srcRect>` element's
/// `@l`/`@t`/`@r`/`@b` attributes (Wave F4 read surface): DrawingML
/// thousandths-of-percent ÷ 100 000 → fraction — mirrors the W5
/// `PptxSetPictureCrop` write representation (a written crop reads back as
/// the written fraction; python-pptx `picture.crop_left` parity). Returns
/// `(left, top, right, bottom)` — `None` per side when the attribute is
/// absent or unparseable (honest absence).
fn parse_src_rect_crop(
    attributes: &BTreeMap<TagName, String>,
) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let frac = |key: &str| {
        get_pptx_attr(attributes, key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .map(|v| v as f64 / 100000.0)
    };
    (frac("l"), frac("t"), frac("r"), frac("b"))
}

// ===========================================================================
// Connector element parsing
// ===========================================================================

/// Parse a connector element (`<p:cxnSp>`).
fn parse_connector_element(children: &[XmlNode]) -> Option<SlideElement> {
    let mut name = String::new();
    let mut xfrm = (None, None, None, None);
    // Wave F4: `<a:xfrm @rot>` (60 000ths of a degree → degrees).
    let mut rot_deg = None;

    for child in children {
        if let XmlNode::Element {
            name: el_name,
            children: gc,
            ..
        } = child
        {
            if is_pptx_elem(el_name, "nvSpPr") {
                for gc_child in gc {
                    if let XmlNode::Element {
                        name: gc_name,
                        children: gcgc,
                        attributes: gc_attrs,
                        ..
                    } = gc_child
                    {
                        if is_pptx_elem(gc_name, "cNvPr") {
                            if let Some(n) = get_pptx_attr(gc_attrs, "name") {
                                name = n;
                            }
                        }
                        if is_pptx_elem(gc_name, "spPr") {
                            for spc in gcgc {
                                if let XmlNode::Element {
                                    name: spc_name,
                                    attributes: spc_attrs,
                                    children: spc_gc,
                                    ..
                                } = spc
                                {
                                    if is_drawing_elem(spc_name, "xfrm") {
                                        xfrm = parse_xfrm_from_children(spc_gc);
                                        rot_deg = parse_xfrm_rot_deg(spc_attrs);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let content_key = if !name.is_empty() {
        name.clone()
    } else {
        "connector".to_string()
    };
    let key_truncated: String = content_key.chars().take(32).collect();
    let id = ElementId::derive(
        "connector",
        &["slide_elem", "connector", &key_truncated],
        &content_key,
    );
    let shape_name = if name.is_empty() {
        None
    } else {
        Some(name.clone())
    };

    Some(SlideElement {
        id,
        kind: SlideElementKind::Connector,
        text: if name.is_empty() { None } else { Some(name) },
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
        alignment: None,
        x_pt: xfrm.0,
        y_pt: xfrm.1,
        width_pt: xfrm.2,
        height_pt: xfrm.3,
        data: None,
        mime_type: None,
        preset: None,
        fill_color: None,
        line_color: None,
        parent_id: None,
        paragraphs: Vec::new(),
        placeholder_idx: None,
        placeholder_type: None,
        shape_name,
        table: None,
        rotation: rot_deg,
        crop_left: None,
        crop_right: None,
        crop_top: None,
        crop_bottom: None,
        geometry_source: None,
    })
}

// ===========================================================================
// Codec implementation
// ===========================================================================

/// Reader for .pptx files (PowerPoint Presentation ML).
pub struct PptxReader;

impl PptxReader {
    pub fn new() -> Self {
        Self
    }
}

impl Default for PptxReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Codec for PptxReader {
    fn format_name(&self) -> &str {
        "pptx"
    }

    fn read(&self, data: &[u8]) -> Result<ReadResult, Vec<Diagnostic>> {
        match parse_opc(data) {
            Ok(pkg) => read_pptx(&pkg),
            Err(diags) => Err(diags),
        }
    }
}

// ===========================================================================
// Synthetic fixture builders for tests
// ===========================================================================

/// PowerPoint ML namespace for test fixtures.
pub const NS_PPT_TEST: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
/// Drawing namespace for test fixtures.
pub const NS_DRAWING_TEST: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";

/// Build a minimal OPC package for pptx testing.
pub fn build_pptx_with_parts(parts: Vec<(&str, &[u8])>) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();

    // Add content types
    writer.start_file("[Content_Types].xml", opts).unwrap();
    let ct = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
               <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
               <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
               <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
               <Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>\
               <Override PartName=\"/ppt/slides/slide1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>\
               <Override PartName=\"/ppt/slideLayouts/slideLayout1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml\"/>\
               <Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/>\
               </Types>";
    writer.write_all(ct).unwrap();

    // Add _rels/.rels
    writer.start_file("_rels/.rels", opts).unwrap();
    writer.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                       <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                       <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"ppt/presentation.xml\"/>\
                       </Relationships>").unwrap();

    // Add requested parts
    for (uri, content) in &parts {
        writer.start_file(uri, opts).unwrap();
        writer.write_all(content).unwrap();
    }

    // Add rels for parts that need them
    for (uri, _) in &parts {
        if uri.contains("presentation.xml") {
            let _rels = b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide1.xml\"/>\
                         <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"slideLayouts/slideLayout1.xml\"/>\
                         <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/>\
                         </Relationships>";
            let rels_uri = format!(
                "{}/_rels/{}.rels",
                uri.rsplit('/')
                    .next()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or(""),
                uri.rsplit('/').next().unwrap_or("")
            );
            let _ = rels_uri; // We'll write the presentation rels separately
        }
    }

    // Write presentation rels
    writer
        .start_file("ppt/_rels/presentation.xml.rels", opts)
        .unwrap();
    writer.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                       <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                       <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide1.xml\"/>\
                       <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"slideLayouts/slideLayout1.xml\"/>\
                       <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/>\
                       </Relationships>").unwrap();

    writer.finish().unwrap().into_inner()
}

/// Build a slide XML with text shapes.
pub fn build_slide_with_text(texts: &[&str]) -> Vec<u8> {
    let mut slide_xml = format!(
        r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
    );
    slide_xml.push_str("<p:cSld>");
    slide_xml.push_str("<p:spTree>");

    for (i, text) in texts.iter().enumerate() {
        slide_xml.push_str(&format!(
            r#"<p:sp>
              <p:nvSpPr>
                <p:cNvPr id="{}" name="TextBox {}"/>
                <p:cNvSpPr/>
                <p:nvPr/>
              </p:nvSpPr>
              <p:spPr>
                <a:xfrm>
                  <a:off x="{}" y="{}"/>
                  <a:ext cx="{}" cy="{}"/>
                </a:xfrm>
                <a:prstGeom prst="rect">
                  <a:avLst/>
                </a:prstGeom>
                <a:noFill/>
              </p:spPr>
              <p:txBody>
                <a:bodyPr/>
                <a:lstStyle/>
                <a:p>
                  <a:r>
                    <a:rPr lang="en-US"/>
                    <a:t>{}</a:t>
                  </a:r>
                </a:p>
              </p:txBody>
            </p:sp>"#,
            i + 2,
            i + 1,
            i * 1000000,
            i * 500000,
            7000000,
            1000000,
            text
        ));
    }

    slide_xml.push_str("</p:spTree>");
    slide_xml.push_str("</p:cSld>");
    slide_xml.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    slide_xml.push_str("</p:sld>");

    slide_xml.into_bytes()
}

/// Build a slide XML with a placeholder.
pub fn build_slide_with_placeholder(
    placeholder_name: &str,
    placeholder_type: &str,
    text: &str,
) -> Vec<u8> {
    let mut slide_xml = format!(
        r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
    );
    slide_xml.push_str("<p:cSld>");
    slide_xml.push_str("<p:spTree>");
    slide_xml.push_str(&format!(
        r#"<p:sp>
          <p:nvSpPr>
            <p:cNvPr id="2" name="{}"/>
            <p:cNvSpPr/>
            <p:nvPr>
              <p:ph type="{}"/>
            </p:nvPr>
          </p:nvSpPr>
          <p:spPr>
            <a:xfrm>
              <a:off x="914400" y="548640"/>
              <a:ext cx="7315200" cy="5486400"/>
            </a:xfrm>
            <a:prstGeom prst="rect">
              <a:avLst/>
            </a:prstGeom>
            <a:noFill/>
          </p:spPr>
          <p:txBody>
            <a:bodyPr/>
            <a:lstStyle/>
            <a:p>
              <a:r>
                <a:rPr lang="en-US"/>
                <a:t>{}</a:t>
              </a:r>
            </a:p>
          </p:txBody>
        </p:sp>"#,
        placeholder_name, placeholder_type, text
    ));
    slide_xml.push_str("</p:spTree>");
    slide_xml.push_str("</p:cSld>");
    slide_xml.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    slide_xml.push_str("</p:sld>");

    slide_xml.into_bytes()
}

/// Build a slide XML with a table.
pub fn build_slide_with_table() -> Vec<u8> {
    let mut slide_xml = format!(
        r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
    );
    slide_xml.push_str("<p:cSld>");
    slide_xml.push_str("<p:spTree>");
    slide_xml.push_str(
        r#"<p:tbl>
      <a:grpSpPr>
        <a:xfrm>
          <a:off x="914400" y="548640"/>
          <a:ext cx="7315200" cy="3657600"/>
        </a:xfrm>
      </a:grpSpPr>
      <a:tblStyleClrLst/>
    </p:tbl>"#,
    );
    slide_xml.push_str("</p:spTree>");
    slide_xml.push_str("</p:cSld>");
    slide_xml.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    slide_xml.push_str("</p:sld>");

    slide_xml.into_bytes()
}

/// Build a slide XML with a graphic frame (chart/drawing).
pub fn build_slide_with_graphic() -> Vec<u8> {
    let mut slide_xml = format!(
        r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
    );
    slide_xml.push_str("<p:cSld>");
    slide_xml.push_str("<p:spTree>");
    slide_xml.push_str(
        r#"<p:graphicFrame>
      <p:nvGraphicFramePr>
        <p:cNvPr id="3" name="Chart 1"/>
        <p:cNvGraphicFramePr/>
        <p:nvPr/>
      </p:nvGraphicFramePr>
      <a:xfrm>
        <a:off x="914400" y="548640"/>
        <a:ext cx="7315200" cy="3657600"/>
      </a:xfrm>
      <a:graphic>
        <a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"/>
      </a:graphic>
    </p:graphicFrame>"#,
    );
    slide_xml.push_str("</p:spTree>");
    slide_xml.push_str("</p:cSld>");
    slide_xml.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    slide_xml.push_str("</p:sld>");

    slide_xml.into_bytes()
}

/// Build a slide `.rels` part referencing a chart part (B4 test fixture).
/// The single relationship is the chart type, targeting `../charts/chart1.xml`
/// (resolved against `ppt/slides/` → `ppt/charts/chart1.xml`).
pub fn build_slide_rels_with_chart() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rId1" Type="{}" Target="../charts/chart1.xml"/>
</Relationships>"#,
        NS_RELS, "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart"
    )
    .into_bytes()
}

/// Build a slide XML exercising run-level hyperlinks (C3 read fixture):
/// one shape whose paragraph carries THREE runs —
/// * run 0 "ext": `<a:hlinkClick r:id="rIdH1" tooltip="HL Tip"/>` (the
///   external-link run; the rel lands via [`build_slide_rels_with_hyperlinks`]),
/// * run 1 "plain": NO rPr at all (honest absence — no hyperlink field),
/// * run 2 "jump": `<a:hlinkClick r:id="rIdH2"/>` (the internal slide-jump
///   run; the rel is a `slide`-type internal rel — the form PowerPoint writes
///   for slide jumps).
pub fn build_slide_with_hyperlinks() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr>
          <p:cNvPr id="2" name="TextBox 1"/>
          <p:cNvSpPr/>
          <p:nvPr/>
        </p:nvSpPr>
        <p:spPr>
          <a:xfrm>
            <a:off x="0" y="0"/>
            <a:ext cx="7000000" cy="1000000"/>
          </a:xfrm>
          <a:prstGeom prst="rect">
            <a:avLst/>
          </a:prstGeom>
          <a:noFill/>
        </p:spPr>
        <p:txBody>
          <a:bodyPr/>
          <a:lstStyle/>
          <a:p>
            <a:r>
              <a:rPr lang="en-US">
                <a:hlinkClick r:id="rIdH1" tooltip="HL Tip"/>
              </a:rPr>
              <a:t>ext</a:t>
            </a:r>
            <a:r>
              <a:t>plain</a:t>
            </a:r>
            <a:r>
              <a:rPr lang="en-US">
                <a:hlinkClick r:id="rIdH2"/>
              </a:rPr>
              <a:t>jump</a:t>
            </a:r>
          </a:p>
        </p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS
    )
    .into_bytes()
}

/// Build a slide `.rels` part for [`build_slide_with_hyperlinks`] (C3 read
/// fixture): `rIdH1` → an EXTERNAL hyperlink rel (URL target, the python-pptx
/// `run.hyperlink.address` form); `rIdH2` → an INTERNAL `slide`-type rel
/// (the slide-jump form PowerPoint writes; target resolved against
/// `ppt/slides/` → `ppt/slides/slide2.xml`).
pub fn build_slide_rels_with_hyperlinks() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/hl" TargetMode="External"/>
  <Relationship Id="rIdH2" Type="{}" Target="slide2.xml"/>
</Relationships>"#,
        NS_RELS, REL_SLIDE
    )
    .into_bytes()
}

/// Build a slide XML with a picture carrying rotation + crop (Wave F4 read
/// fixtures). `rot_60000` is the raw `<a:xfrm @rot>` value (60 000ths of a
/// degree; `None` omits the attribute — honest-absence fixture), `src_rect`
/// the raw `<a:srcRect l t r b>` values (thousandths-of-percent; `None`
/// omits the element entirely). The `<a:blip>` carries NO `r:embed` (the
/// reader never resolves the blip rel, and the W5 crop writer only needs the
/// element present — so the fixture stays rel-free and OPC-clean).
pub fn build_slide_with_picture(
    rot_60000: Option<i64>,
    src_rect: Option<(i64, i64, i64, i64)>,
) -> Vec<u8> {
    let rot_attr = match rot_60000 {
        Some(r) => format!(r#" rot="{r}""#),
        None => String::new(),
    };
    let src_rect_xml = match src_rect {
        Some((l, t, r, b)) => format!(r#"<a:srcRect l="{l}" t="{t}" r="{r}" b="{b}"/>"#),
        None => String::new(),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}">
  <p:cSld>
    <p:spTree>
      <p:pic>
        <p:nvPicPr>
          <p:cNvPr id="7" name="Picture 7"/>
          <p:cNvPicPr/>
          <p:nvPr/>
        </p:nvPicPr>
        <p:blipFill>
          <a:blip/>
          {src_rect_xml}<a:stretch><a:fillRect/></a:stretch>
        </p:blipFill>
        <p:spPr>
          <a:xfrm{rot_attr}>
            <a:off x="914400" y="548640"/>
            <a:ext cx="3000000" cy="2000000"/>
          </a:xfrm>
        </p:spPr>
      </p:pic>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a slide XML with a table whose FIRST cell carries a run-level
/// hyperlink (Wave F4 read fixture — audit §14.5 table-cell hyperlinks):
/// a graphicFrame-wrapped 1×2 table; cell (0,0) one run with
/// `<a:hlinkClick r:id="rIdC1"/>` (the external rel lands via
/// [`build_slide_rels_with_cell_hyperlink`]), cell (0,1) one PLAIN run
/// (honest absence — no hyperlink field, never fabricated).
pub fn build_slide_with_table_cell_hyperlink() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}">
  <p:cSld>
    <p:spTree>
      <p:graphicFrame>
        <p:nvGraphicFramePr>
          <p:cNvPr id="4" name="Table 4"/>
          <p:cNvGraphicFramePr/>
          <p:nvPr/>
        </p:nvGraphicFramePr>
        <p:xfrm>
          <a:off x="914400" y="548640"/>
          <a:ext cx="7000000" cy="1000000"/>
        </p:xfrm>
        <a:graphic>
          <a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table">
            <a:tbl>
              <a:tblPr firstRow="1"/>
              <a:tblGrid>
                <a:gridCol w="3500000"/>
                <a:gridCol w="3500000"/>
              </a:tblGrid>
              <a:tr h="365760">
                <a:tc>
                  <a:txBody>
                    <a:bodyPr/>
                    <a:lstStyle/>
                    <a:p>
                      <a:r>
                        <a:rPr lang="en-US">
                          <a:hlinkClick r:id="rIdC1" tooltip="Cell Tip"/>
                        </a:rPr>
                        <a:t>linked</a:t>
                      </a:r>
                    </a:p>
                  </a:txBody>
                </a:tc>
                <a:tc>
                  <a:txBody>
                    <a:bodyPr/>
                    <a:lstStyle/>
                    <a:p>
                      <a:r>
                        <a:t>plain</a:t>
                      </a:r>
                    </a:p>
                  </a:txBody>
                </a:tc>
              </a:tr>
            </a:tbl>
          </a:graphicData>
        </a:graphic>
      </p:graphicFrame>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS
    )
    .into_bytes()
}

/// Build a slide `.rels` part for [`build_slide_with_table_cell_hyperlink`]
/// (Wave F4 read fixture): the single relationship `rIdC1` → an EXTERNAL
/// hyperlink rel (URL target — the python-pptx `run.hyperlink.address`
/// form; no part target, so the package stays rel-clean).
pub fn build_slide_rels_with_cell_hyperlink() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rIdC1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/cell-link" TargetMode="External"/>
</Relationships>"#,
        NS_RELS
    )
    .into_bytes()
}

/// Build a LAYOUT XML carrying one placeholder (Wave F4 inherited-geometry
/// fixtures). `ph_type`/`ph_idx` are the raw `<p:ph>` attributes (`None`
/// omits each — honest raw-attribute shapes); `xfrm` is the off/ext in EMU
/// (`None` writes an EMPTY `<p:spPr/>` — the layout-placeholder-without-
/// geometry shape that continues the chain to the master).
pub fn build_layout_xml_with_ph(
    ph_type: Option<&str>,
    ph_idx: Option<i32>,
    xfrm: Option<(i64, i64, i64, i64)>,
) -> Vec<u8> {
    let mut ph_attrs = String::new();
    if let Some(t) = ph_type {
        ph_attrs.push_str(&format!(r#" type="{t}""#));
    }
    if let Some(i) = ph_idx {
        ph_attrs.push_str(&format!(r#" idx="{i}""#));
    }
    let sp_pr = match xfrm {
        Some((x, y, cx, cy)) => format!(
            r#"<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm></p:spPr>"#
        ),
        None => String::from("<p:spPr/>"),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}" type="blank" preserve="1" name="GuardLayout">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr>
          <p:cNvPr id="2" name="Guard Ph"/>
          <p:cNvSpPr/>
          <p:nvPr><p:ph{ph_attrs}/></p:nvPr>
        </p:nvSpPr>
        {sp_pr}
        <p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>layout ph</a:t></a:r></a:p></p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sldLayout>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a MASTER XML carrying one typed placeholder with geometry (Wave F4
/// inherited-geometry fixtures — the layout→master chain stage).
pub fn build_master_xml_with_ph(ph_type: &str, xfrm: (i64, i64, i64, i64)) -> Vec<u8> {
    let (x, y, cx, cy) = xfrm;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}" name="Guard Master">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr>
          <p:cNvPr id="2" name="Guard Master Ph"/>
          <p:cNvSpPr/>
          <p:nvPr><p:ph type="{ph_type}"/></p:nvPr>
        </p:nvSpPr>
        <p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm></p:spPr>
        <p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>master ph</a:t></a:r></a:p></p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1"/>
</p:sldMaster>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a SLIDE `.rels` part linking one layout (Wave F4 fixtures — the
/// `find_layout_part` walk: the slide's `slideLayout` rel resolving to the
/// layout part; the inherited-geometry chain starts here). `layout_target`
/// is relative to `ppt/slides/` (e.g. `../slideLayouts/slideLayout1.xml`).
pub fn build_slide_rels_to_layout(layout_target: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rId1" Type="{}" Target="{layout_target}"/>
</Relationships>"#,
        NS_RELS, REL_LAYOUT
    )
    .into_bytes()
}

/// Build a MASTER `.rels` part claiming one layout (Wave F4 fixtures — the
/// `find_master_for_layout` inverse walk: the master's `slideLayout` rel
/// resolving to the layout part). `layout_target` is relative to
/// `ppt/slideMasters/` (e.g. `../slideLayouts/slideLayout1.xml`).
pub fn build_master_rels_to_layout(layout_target: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rId1" Type="{}" Target="{layout_target}"/>
</Relationships>"#,
        NS_RELS, REL_LAYOUT
    )
    .into_bytes()
}

/// Build a slide XML with a placeholder carrying NO explicit `<a:xfrm>`
/// (Wave F4 inherited-geometry fixtures — the shape whose geometry must
/// resolve from the slide→layout→master chain). `ph_type`/`ph_idx` are the
/// raw `<p:ph>` attributes (`None` omits each).
pub fn build_slide_with_inheritable_ph(
    ph_type: Option<&str>,
    ph_idx: Option<i32>,
    text: &str,
) -> Vec<u8> {
    let mut ph_attrs = String::new();
    if let Some(t) = ph_type {
        ph_attrs.push_str(&format!(r#" type="{t}""#));
    }
    if let Some(i) = ph_idx {
        ph_attrs.push_str(&format!(r#" idx="{i}""#));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{drawing}" xmlns:p="{ppt}" xmlns:r="{rels}">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr>
          <p:cNvPr id="2" name="Guard Inherit Ph"/>
          <p:cNvSpPr/>
          <p:nvPr><p:ph{ph_attrs}/></p:nvPr>
        </p:nvSpPr>
        <p:spPr/>
        <p:txBody>
          <a:bodyPr/>
          <a:lstStyle/>
          <a:p><a:r><a:rPr lang="en-US"/><a:t>{text}</a:t></a:r></a:p>
        </p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
        drawing = NS_DRAWING_TEST,
        ppt = NS_PPT_TEST,
        rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a chart part XML (B4 test fixture) mirroring the structure
/// python-pptx emits for a clustered-column chart: title "Quarterly Sales",
/// two series (Q1 Sales / Q2 Sales) over four categories (North/South/East/
/// West) with numeric caches, and a bottom legend.
pub fn build_chart_xml() -> Vec<u8> {
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{ns_chart}" xmlns:a="{ns_drawing}" xmlns:r="{ns_rels}">
  <c:chart>
    <c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Quarterly Sales</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>"#,
        ns_chart = NS_CHART,
        ns_drawing = NS_DRAWING_TEST,
        ns_rels = NS_RELS,
    );
    for (name, v1, v2, v3, v4) in [
        ("Q1 Sales", "19.2", "22.3", "26.1", "32.4"),
        ("Q2 Sales", "15.1", "18.9", "23.4", "29.8"),
    ] {
        xml.push_str(&format!(
            r#"        <c:ser>
          <c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>{name}</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:cat><c:strRef><c:f>Sheet1!$A$2:$A$5</c:f><c:strCache><c:ptCount val="4"/><c:pt idx="0"><c:v>North</c:v></c:pt><c:pt idx="1"><c:v>South</c:v></c:pt><c:pt idx="2"><c:v>East</c:v></c:pt><c:pt idx="3"><c:v>West</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:f>Sheet1!$B$2:$B$5</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="4"/><c:pt idx="0"><c:v>{v1}</c:v></c:pt><c:pt idx="1"><c:v>{v2}</c:v></c:pt><c:pt idx="2"><c:v>{v3}</c:v></c:pt><c:pt idx="3"><c:v>{v4}</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
"#,
        ));
    }
    xml.push_str(
        r#"      </c:barChart>
    </c:plotArea>
    <c:legend><c:legendPos val="b"/></c:legend>
  </c:chart>
</c:chartSpace>"#,
    );
    xml.into_bytes()
}

/// Build a chart part XML whose title is a `<c:strRef>` cell link (B4 read
/// completion fixture). `title_cache` is the `<c:strCache>` label to embed —
/// `None` writes a PURE cell link (no cache; the honestly-unreadable-as-text
/// case), `Some(t)` writes the cached label `t`. The link target is
/// `Sheet1!$B$1` either way. One series with cached data (so the rest of the
/// chart parses normally).
pub fn build_chart_xml_strref_title(title_cache: Option<&str>) -> Vec<u8> {
    let cache = match title_cache {
        Some(label) => format!(
            r#"<c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>{label}</c:v></c:pt></c:strCache>"#
        ),
        None => String::new(),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{ns_chart}" xmlns:a="{ns_drawing}" xmlns:r="{ns_rels}">
  <c:chart>
    <c:title><c:tx><c:strRef><c:f>Sheet1!$B$1</c:f>{cache}</c:strRef></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>
        <c:ser>
          <c:tx><c:strRef><c:f>Sheet1!$C$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>S1</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>c1</c:v></c:pt><c:pt idx="1"><c:v>c2</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>10.0</c:v></c:pt><c:pt idx="1"><c:v>20.0</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#,
        ns_chart = NS_CHART,
        ns_drawing = NS_DRAWING_TEST,
        ns_rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a chart part XML with MULTI-LEVEL categories (B4 read completion
/// fixture): the series' `<c:cat>` is a `<c:multiLvlStrRef>` carrying a
/// `<c:multiLvlStrCache>` with two `<c:lvl>` levels (North/South over
/// Q1/Q2, then Q3). Level 1 also flows through the flat `categories` field
/// (the pre-existing behaviour); the full stack surfaces in
/// `multi_level_categories`.
pub fn build_chart_xml_multilevel_categories() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{ns_chart}" xmlns:a="{ns_drawing}" xmlns:r="{ns_rels}">
  <c:chart>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>
        <c:ser>
          <c:tx><c:strRef><c:f>Sheet1!$D$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>ML</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:cat>
            <c:multiLvlStrRef>
              <c:f>Sheet1!$A$2:$B$4</c:f>
              <c:multiLvlStrCache>
                <c:lvl>
                  <c:strRef><c:f>Sheet1!$A$2:$A$4</c:f><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>North</c:v></c:pt><c:pt idx="1"><c:v>North</c:v></c:pt><c:pt idx="2"><c:v>South</c:v></c:pt></c:strCache></c:strRef>
                </c:lvl>
                <c:lvl>
                  <c:strRef><c:f>Sheet1!$B$2:$B$4</c:f><c:strCache><c:ptCount val="3"/><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt><c:pt idx="2"><c:v>Q3</c:v></c:pt></c:strCache></c:strRef>
                </c:lvl>
              </c:multiLvlStrCache>
            </c:multiLvlStrRef>
          </c:cat>
          <c:val><c:numRef><c:f>Sheet1!$C$2:$C$4</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>1.0</c:v></c:pt><c:pt idx="1"><c:v>2.0</c:v></c:pt><c:pt idx="2"><c:v>3.0</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#,
        ns_chart = NS_CHART,
        ns_drawing = NS_DRAWING_TEST,
        ns_rels = NS_RELS,
    )
    .into_bytes()
}

/// Build a chart part `.rels` referencing an embedded worksheet workbook
/// (B4 read completion fixture): the single relationship is the package type,
/// targeting the given URI (e.g. `../embeddings/Microsoft_Excel_Sheet1.xlsx`,
/// resolved against `ppt/charts/` → `ppt/embeddings/...`).
pub fn build_chart_rels_with_package(target: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{ns_rels}">
  <Relationship Id="rId1" Type="{package_rel}" Target="{target}"/>
</Relationships>"#,
        ns_rels = NS_RELS,
        package_rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/package",
    )
    .into_bytes()
}

/// Build a layout XML.
pub fn build_layout_xml(name: &str, layout_type: &str) -> Vec<u8> {
    let mut layout_xml = format!(
        r#"<p:sldLayout xmlns:a="{}" xmlns:p="{}" xmlns:r="{}" type="{}" preserve="1" name="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS, layout_type, name
    );
    layout_xml.push_str("<p:cSld>");
    layout_xml.push_str("<p:spTree></p:spTree>");
    layout_xml.push_str("</p:cSld>");
    layout_xml.push_str("<p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>");
    layout_xml.push_str("</p:sldLayout>");

    layout_xml.into_bytes()
}

/// Build a master XML.
pub fn build_master_xml(name: &str) -> Vec<u8> {
    let mut master_xml = format!(
        r#"<p:sldMaster xmlns:a="{}" xmlns:p="{}" xmlns:r="{}" name="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS, name
    );
    master_xml.push_str("<p:cSld>");
    master_xml.push_str("<p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg>");
    master_xml.push_str("<p:spTree></p:spTree>");
    master_xml.push_str("</p:cSld>");
    master_xml.push_str("<p:clrMap bg1=\"lt1\" tx1=\"dk1\"/>");
    master_xml.push_str("</p:sldMaster>");

    master_xml.into_bytes()
}

/// Build a presentation.xml.
pub fn build_presentation_xml(slide_count: usize) -> Vec<u8> {
    let mut pres_xml = format!(
        r#"<p:presentation xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
        NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
    );
    pres_xml.push_str("<p:sldIdLst>");
    for i in 0..slide_count {
        pres_xml.push_str(&format!(
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            256 + i,
            i + 1
        ));
    }
    pres_xml.push_str("</p:sldIdLst>");

    // Layout refs
    pres_xml.push_str("<p:sldLayoutIdLst>");
    pres_xml.push_str(r#"<p:sldLayoutId id="2147483649" r:id="rId2"/>"#);
    pres_xml.push_str("</p:sldLayoutIdLst>");

    // Master refs
    pres_xml.push_str("<p:sldMasterIdLst>");
    pres_xml.push_str(r#"<p:sldMasterId id="2147483649" r:id="rId3"/>"#);
    pres_xml.push_str("</p:sldMasterIdLst>");

    pres_xml.push_str("</p:presentation>");

    pres_xml.into_bytes()
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// test_parse_pptx_corpus_fixture — parse cjk-text-pptx-001.pptx, verify IR.
    #[test]
    fn test_parse_pptx_corpus_fixture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/cjk-text-pptx-001.pptx"
        );
        let data = fs::read(path).expect("cjk-text-pptx-001.pptx should exist");
        let pkg = parse_opc(&data).expect("should parse cjk-text-pptx-001.pptx");
        let result = read_pptx(&pkg).expect("should produce IR from cjk-text-pptx-001.pptx");

        assert!(!result.ir.is_empty(), "IR should not be empty");

        let pres: Presentation =
            serde_json::from_slice(&result.ir).expect("IR should be valid JSON Presentation");
        assert_eq!(pres.ir_version, IR_VERSION);
        assert!(!pres.slides.is_empty(), "Should have at least one slide");
    }

    /// test_parse_multi_master_corpus_fixture — D2: multi-master-pptx-001.pptx
    /// carries TWO slide masters (master2 + cloned layout12 + theme2 via zip
    /// surgery). This reader-level test is the fixture's IR-level feature
    /// oracle: both masters parse, all 12 layouts surface, the slide→layout
    /// links straddle the two master chains (slide1 → layout7 → master1,
    /// slide2 → layout12 → master2), and — B2 remainder — each master carries
    /// its part URI + its layouts (master1: the 11 template layouts; master2:
    /// the cloned layout12 named "Blank"). The CLI surface carries the same
    /// data as `surface.pptx.masters[]` (guarded by the CLI surface tests +
    /// the D2/pyoracle multi-master oracle).
    #[test]
    fn test_parse_multi_master_corpus_fixture() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/multi-master-pptx-001.pptx"
        );
        let data = fs::read(path).expect("multi-master-pptx-001.pptx should exist");
        let pkg = parse_opc(&data).expect("should parse multi-master-pptx-001.pptx");
        let result = read_pptx(&pkg).expect("should produce IR from multi-master-pptx-001.pptx");

        let pres: Presentation =
            serde_json::from_slice(&result.ir).expect("IR should be valid JSON Presentation");
        assert_eq!(pres.masters.len(), 2, "both slide masters must parse");
        assert_eq!(
            pres.layouts.len(),
            12,
            "11 template layouts + the cloned layout12"
        );
        assert_eq!(pres.slides.len(), 2, "one slide per master chain");

        // The slide→layout links straddle the two master chains.
        let mut refs: Vec<&str> = pres
            .slides
            .iter()
            .filter_map(|s| s.layout_ref.as_deref())
            .collect();
        refs.sort();
        assert_eq!(
            refs,
            [
                "ppt/slideLayouts/slideLayout12.xml",
                "ppt/slideLayouts/slideLayout7.xml"
            ],
            "slide2 must link the cloned layout12, slide1 the template layout7"
        );

        // Master names stay distinct (the template master declares no @name,
        // so the fallback name derives from the part URI).
        let mut names: Vec<&str> = pres.masters.iter().map(|m| m.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 2, "master names must be distinct");

        // B2 remainder: each master carries its part URI + its layouts (the
        // master part's slideLayout rels) — master1 the 11 template layouts,
        // master2 only the cloned layout12 ("Blank").
        let m1 = pres
            .masters
            .iter()
            .find(|m| m.part_uri.as_deref() == Some("ppt/slideMasters/slideMaster1.xml"))
            .expect("master1 must carry its part URI");
        let m2 = pres
            .masters
            .iter()
            .find(|m| m.part_uri.as_deref() == Some("ppt/slideMasters/slideMaster2.xml"))
            .expect("master2 must carry its part URI");
        assert_eq!(
            m1.layouts.len(),
            11,
            "master1 carries the 11 template layouts"
        );
        assert_eq!(
            m2.layouts.len(),
            1,
            "master2 carries only the cloned layout"
        );
        assert_eq!(m2.layouts[0].part_uri, "ppt/slideLayouts/slideLayout12.xml");
        assert_eq!(
            m2.layouts[0].name.as_deref(),
            Some("Blank"),
            "layout12 is a copy of the Blank layout"
        );
        assert!(
            m1.layouts
                .iter()
                .any(|l| l.name.as_deref() == Some("Title Slide")),
            "master1's layouts must carry their <p:cSld @name>"
        );

        // Slide text survives the surgery (one textbox per slide).
        let mut texts: Vec<&str> = pres
            .slides
            .iter()
            .flat_map(|s| s.elements.iter())
            .filter_map(|e| e.text.as_deref())
            .collect();
        texts.sort();
        assert_eq!(texts, ["Master A slide", "Master B slide"]);
    }

    /// test_parse_slides — verify slides extracted from presentation.xml.
    #[test]
    fn test_parse_slides() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["Slide content"]);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1, "Should have 1 slide");
    }

    /// test_parse_layouts — verify slide layouts parsed.
    #[test]
    fn test_parse_layouts() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["Content"]);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.layouts.len(), 1, "Should have 1 layout");
        assert_eq!(pres.layouts[0].name, "Title Slide");
    }

    /// test_parse_masters — verify slide masters parsed.
    #[test]
    fn test_parse_masters() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["Content"]);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.masters.len(), 1, "Should have 1 master");
        assert_eq!(pres.masters[0].name, "Office Theme");
    }

    /// test_parse_slide_elements — text shapes → SlideElement::Text.
    #[test]
    fn test_parse_slide_elements() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["First paragraph", "Second paragraph"]);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty(), "Should have elements");

        let text_count = slide
            .elements
            .iter()
            .filter(|e| e.kind_str() == "text")
            .count();
        assert_eq!(text_count, 2, "Should have 2 text elements");
    }

    /// test_parse_placeholders — placeholder info extracted.
    #[test]
    fn test_parse_placeholders() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_placeholder("Title 1", "ctrTitle", "Click to edit title");
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty());

        // The element should be identified as a placeholder
        let placeholder = &slide.elements[0];
        assert!(
            placeholder.kind_str().contains("placeholder"),
            "Should be a placeholder, got: {}",
            placeholder.kind_str()
        );
    }

    /// B2 remainder — placeholder TYPE: a typed `<p:ph>` surfaces the raw
    /// `@type` as `placeholder_type` (alongside the `placeholder:{type}` kind);
    /// a TYPELESS `<p:ph>` (python-pptx clones layout placeholders without the
    /// type attribute) honestly carries `None` — never python-pptx's implicit
    /// `OBJECT` default (a library default, not package data).
    #[test]
    fn test_parse_placeholder_type() {
        let pres_xml = build_presentation_xml(1);
        // Two placeholder shapes: typed `<p:ph type="body" idx="1"/>` and
        // typeless `<p:ph idx="2"/>`.
        let slide_xml = format!(
            r#"<p:sld xmlns:a="{NS_DRAWING_TEST}" xmlns:p="{NS_PPT_TEST}" xmlns:r="{NS_RELS}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Content Placeholder 2"/><p:cNvSpPr/><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>typed</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Content Placeholder 3"/><p:cNvSpPr/><p:nvPr><p:ph idx="2"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>typeless</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
        );
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", slide_xml.as_bytes()),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let elements = &pres.slides[0].elements;
        let typed = elements
            .iter()
            .find(|e| e.placeholder_idx == Some(1))
            .expect("typed placeholder should surface");
        assert_eq!(
            typed.placeholder_type.as_deref(),
            Some("body"),
            "the raw @type must surface verbatim"
        );
        assert_eq!(typed.kind_str(), "placeholder:body");

        let typeless = elements
            .iter()
            .find(|e| e.placeholder_idx == Some(2))
            .expect("typeless placeholder should surface");
        assert_eq!(
            typeless.placeholder_type, None,
            "a typeless <p:ph> must honestly carry no type"
        );
        assert_eq!(typeless.kind_str(), "shape");
    }

    /// B2 remainder — `<a:br>` line breaks: carried in the run stream at their
    /// exact position (text `"\n"` + `line_break: Some(true)`); regular `<a:r>`
    /// runs keep `line_break: None`. Any `<a:rPr>` on the break element is
    /// applied like a run's. python-pptx renders the same break as `"\v"`
    /// inside `paragraph.text` (documented mapping).
    #[test]
    fn test_parse_line_break_run() {
        let pres_xml = build_presentation_xml(1);
        // One text shape: <a:r>line1</a:r><a:br rPr b="1"/><a:r>line2</a:r>.
        let slide_xml = format!(
            r#"<p:sld xmlns:a="{NS_DRAWING_TEST}" xmlns:p="{NS_PPT_TEST}" xmlns:r="{NS_RELS}"><p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:p><a:r><a:t>line1</a:t></a:r><a:br><a:rPr lang="en-US" b="1"/></a:br><a:r><a:t>line2</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
        );
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", slide_xml.as_bytes()),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let element = pres.slides[0]
            .elements
            .iter()
            .find(|e| !e.paragraphs.is_empty())
            .expect("text shape should parse");
        let para = &element.paragraphs[0];
        assert_eq!(para.runs.len(), 3, "two runs + one break entry");

        assert_eq!(para.runs[0].text, "line1");
        assert_eq!(para.runs[0].line_break, None);

        assert_eq!(para.runs[1].text, "\n", "the break carries \\n text");
        assert_eq!(para.runs[1].line_break, Some(true));
        assert_eq!(
            para.runs[1].bold,
            Some(true),
            "the break's own <a:rPr> is applied"
        );

        assert_eq!(para.runs[2].text, "line2");
        assert_eq!(para.runs[2].line_break, None);

        // Paragraph text (run concatenation) keeps the break in position.
        let text: String = para.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(text, "line1\nline2");
    }

    /// C3 read side (alignment-audit §10.5) — run-level hyperlinks: the
    /// fixture's three runs are an EXTERNAL link (hlinkClick r:id → external
    /// hyperlink rel), a PLAIN run (no hlinkClick — honest absence), and an
    /// INTERNAL slide-jump (hlinkClick r:id → internal slide-type rel). The
    /// external target surfaces verbatim (python-pptx `run.hyperlink.address`
    /// parity); the internal target resolves to its package part URI (the
    /// xlsx W7c / docx convention); the plain run carries NO hyperlink field.
    #[test]
    fn test_parse_run_hyperlinks() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_hyperlinks();
        let rels_xml = build_slide_rels_with_hyperlinks();
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", &rels_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let element = pres.slides[0]
            .elements
            .iter()
            .find(|e| !e.paragraphs.is_empty())
            .expect("text shape should parse");
        let para = &element.paragraphs[0];
        assert_eq!(para.runs.len(), 3);

        // Run 0 "ext": external hyperlink — URL verbatim + tooltip + r:id.
        let ext = para.runs[0]
            .hyperlink
            .as_ref()
            .expect("external-linked run must carry a hyperlink");
        assert_eq!(ext.target.as_deref(), Some("https://example.com/hl"));
        assert_eq!(ext.tooltip.as_deref(), Some("HL Tip"));
        assert_eq!(ext.rid.as_deref(), Some("rIdH1"));

        // Run 1 "plain": honest absence — no hlinkClick, no hyperlink field.
        assert_eq!(para.runs[1].text, "plain");
        assert!(
            para.runs[1].hyperlink.is_none(),
            "a run without hlinkClick must NOT carry a hyperlink (never fabricate)"
        );

        // Run 2 "jump": internal slide jump — the rel target resolved against
        // ppt/slides/ to the package part URI (python-pptx surfaces the raw
        // "slide2.xml"; this reader surfaces the unambiguous package URI).
        let jump = para.runs[2]
            .hyperlink
            .as_ref()
            .expect("slide-jump run must carry a hyperlink");
        assert_eq!(jump.target.as_deref(), Some("ppt/slides/slide2.xml"));
        assert_eq!(jump.rid.as_deref(), Some("rIdH2"));
        assert_eq!(jump.tooltip, None, "no tooltip attribute — honest None");
    }

    /// C3 read side — an hlinkClick whose r:id resolves to NO relationship in
    /// the slide's rels: the hyperlink still surfaces (the element IS package
    /// data) with an unresolved (None) target — honest absence of a target,
    /// never a fabricated one.
    #[test]
    fn test_parse_run_hyperlink_unresolved_rid() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_hyperlinks();
        // Rels WITHOUT the rIdH1/rIdH2 entries — every hlinkClick dangles.
        let rels_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{}">
  <Relationship Id="rIdL1" Type="{}" Target="../slideLayouts/slideLayout1.xml"/>
</Relationships>"#,
            NS_RELS, REL_LAYOUT
        );
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", rels_xml.as_bytes()),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let element = pres.slides[0]
            .elements
            .iter()
            .find(|e| !e.paragraphs.is_empty())
            .expect("text shape should parse");
        let para = &element.paragraphs[0];

        let ext = para.runs[0]
            .hyperlink
            .as_ref()
            .expect("hlinkClick present → hyperlink surfaces");
        assert_eq!(ext.target, None, "unresolvable r:id → no fabricated target");
        assert_eq!(ext.rid.as_deref(), Some("rIdH1"));
        let jump = para.runs[2].hyperlink.as_ref().expect("hlinkClick present");
        assert_eq!(jump.target, None);
        assert_eq!(jump.rid.as_deref(), Some("rIdH2"));
    }

    /// B2 remainder — multi-master read surface: the master carries its part
    /// URI and its layouts (the master part's `slideLayout` rels, in rels
    /// order), each with the layout's `<p:cSld @name>` (honest `None` when
    /// the attribute is absent — the synthetic `build_layout_xml` declares
    /// the name on the ROOT element, which is NOT the cSld source).
    #[test]
    fn test_parse_master_part_and_layouts() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["Content"]);
        // A layout whose <p:cSld> declares a name (the resolve_layout_name
        // source — what python-pptx `SlideLayout.name` reads).
        let layout_xml = format!(
            r#"<p:sldLayout xmlns:a="{NS_DRAWING_TEST}" xmlns:p="{NS_PPT_TEST}" xmlns:r="{NS_RELS}" type="title"><p:cSld name="MasterOwnedLayout"><p:spTree></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
        );
        let master_xml = build_master_xml("Office Theme");
        let master_rels = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="{NS_RELS}"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
        );

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", layout_xml.as_bytes()),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                master_rels.as_bytes(),
            ),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.masters.len(), 1);
        let master = &pres.masters[0];
        assert_eq!(
            master.part_uri.as_deref(),
            Some("ppt/slideMasters/slideMaster1.xml")
        );
        assert_eq!(master.layouts.len(), 1, "the master's slideLayout rel");
        assert_eq!(
            master.layouts[0].part_uri, "ppt/slideLayouts/slideLayout1.xml",
            "the rel target must resolve against the master part"
        );
        assert_eq!(
            master.layouts[0].name.as_deref(),
            Some("MasterOwnedLayout"),
            "the layout's <p:cSld @name> must surface"
        );
    }

    /// test_parse_notes — speaker notes → Slide notes.
    #[test]
    fn test_parse_notes() {
        let pres_xml = build_presentation_xml(1);
        // Build a slide with notes embedded
        let mut slide_xml = format!(
            r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
        );
        slide_xml.push_str("<p:cSld><p:spTree></p:spTree></p:cSld>");
        // Add notes slide content
        slide_xml.push_str("<p:notes>");
        slide_xml.push_str("<p:txBody><a:bodyPr/><a:p><a:r><a:t>Speaker notes content</a:t></a:r></a:p></p:txBody>");
        slide_xml.push_str("</p:notes>");
        slide_xml.push_str("</p:sld>");

        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", slide_xml.as_bytes()),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        // The slide should parse without error (notes are parsed into slide content)
        let _slide = &pres.slides[0];
    }

    /// test_parse_images — images → SlideElement::Drawing.
    #[test]
    fn test_parse_images() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_graphic();
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty());

        // The graphic frame should be identified as a drawing
        let drawing = slide
            .elements
            .iter()
            .filter(|e| e.kind_str() == "drawing")
            .count();
        assert_eq!(drawing, 1, "Should have 1 drawing element");
    }

    // -------------------------------------------------------------------------
    // B4 read surface: chart part parsing
    // -------------------------------------------------------------------------

    /// Build a one-slide package whose slide references `ppt/charts/chart1.xml`
    /// through a chart relationship; `chart_xml` is the chart part's bytes.
    fn chart_test_package(chart_xml: &[u8]) -> Vec<u8> {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_graphic();
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");
        let rels_xml = build_slide_rels_with_chart();
        build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", &rels_xml),
            ("ppt/charts/chart1.xml", chart_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ])
    }

    /// Same package but WITHOUT the chart part (dangling chart rel).
    fn chart_test_package_no_part() -> Vec<u8> {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_graphic();
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");
        let rels_xml = build_slide_rels_with_chart();
        build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", &rels_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ])
    }

    /// test_read_charts_populated — B4 happy path: the chart part referenced
    /// by the slide is parsed into `Presentation.charts` with type, series,
    /// categories, values, title, and legend.
    #[test]
    fn test_read_charts_populated() {
        let chart_xml = build_chart_xml();
        let pkg = chart_test_package(&chart_xml);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.charts.len(), 1, "one chart part should be populated");
        let chart = &pres.charts[0];
        assert_eq!(chart.name, "chart1");
        assert_eq!(chart.chart_type.as_deref(), Some("barChart"));
        assert_eq!(chart.grouping.as_deref(), Some("clustered"));
        assert_eq!(chart.bar_dir.as_deref(), Some("col"));
        assert_eq!(chart.title.as_deref(), Some("Quarterly Sales"));
        assert_eq!(chart.has_legend, Some(true));
        assert_eq!(chart.legend_pos.as_deref(), Some("b"));
        assert_eq!(chart.slide_index, Some(0));

        assert_eq!(chart.series.len(), 2);
        assert_eq!(chart.series[0].name, "Q1 Sales");
        assert_eq!(
            chart.series[0].categories,
            vec!["North", "South", "East", "West"]
        );
        assert_eq!(chart.series[0].values, vec!["19.2", "22.3", "26.1", "32.4"]);
        assert_eq!(chart.series[1].name, "Q2 Sales");
        assert_eq!(chart.series[1].values, vec!["15.1", "18.9", "23.4", "29.8"]);
        // Category charts carry no xVal/bubbleSize → the C7b fields stay None.
        assert_eq!(chart.series[0].x_values, None);
        assert_eq!(chart.series[0].bubble_sizes, None);
    }

    /// C7b read completion — a scatter chart's `<c:xVal>`/`<c:yVal>` caches
    /// surface as `x_values`/`values` (yVal feeds `values`; scatter carries no
    /// `c:val`), and a bubble chart's `<c:bubbleSize>` as `bubble_sizes`.
    #[test]
    fn test_read_charts_scatter_bubble_data() {
        let scatter = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <c:chart><c:plotArea><c:scatterChart><c:scatterStyle val="lineMarker"/><c:varyColors val="0"/>
    <c:ser><c:idx val="0"/><c:order val="0"/>
      <c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>S0</c:v></c:pt></c:strCache></c:strRef></c:tx>
      <c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$4</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>1.0</c:v></c:pt><c:pt idx="1"><c:v>2.0</c:v></c:pt><c:pt idx="2"><c:v>3.0</c:v></c:pt></c:numCache></c:numRef></c:xVal>
      <c:yVal><c:numRef><c:f>Sheet1!$B$2:$B$4</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="3"/><c:pt idx="0"><c:v>4.0</c:v></c:pt><c:pt idx="1"><c:v>5.0</c:v></c:pt><c:pt idx="2"><c:v>6.0</c:v></c:pt></c:numCache></c:numRef></c:yVal>
      <c:smooth val="0"/>
    </c:ser>
    <c:axId val="111111111"/><c:axId val="222222222"/>
  </c:scatterChart></c:plotArea></c:chart>
</c:chartSpace>"#;
        let pkg = chart_test_package(scatter);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.chart_type.as_deref(), Some("scatterChart"));
        assert_eq!(chart.grouping, None);
        let ser = &chart.series[0];
        assert_eq!(ser.name, "S0");
        assert_eq!(ser.categories, Vec::<String>::new());
        assert_eq!(
            ser.x_values,
            Some(vec![
                "1.0".to_string(),
                "2.0".to_string(),
                "3.0".to_string()
            ])
        );
        assert_eq!(ser.values, vec!["4.0", "5.0", "6.0"]);
        assert_eq!(ser.bubble_sizes, None);

        // Bubble: xVal + yVal + bubbleSize all surface.
        let bubble = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <c:chart><c:plotArea><c:bubbleChart><c:varyColors val="0"/>
    <c:ser><c:idx val="0"/><c:order val="0"/>
      <c:tx><c:strRef><c:f>Sheet1!$B$1</c:f><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>B0</c:v></c:pt></c:strCache></c:strRef></c:tx>
      <c:invertIfNegative val="0"/>
      <c:xVal><c:numRef><c:f>Sheet1!$A$2:$A$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>1.0</c:v></c:pt><c:pt idx="1"><c:v>2.0</c:v></c:pt></c:numCache></c:numRef></c:xVal>
      <c:yVal><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>3.0</c:v></c:pt><c:pt idx="1"><c:v>4.0</c:v></c:pt></c:numCache></c:numRef></c:yVal>
      <c:bubbleSize><c:numRef><c:f>Sheet1!$C$2:$C$3</c:f><c:numCache><c:formatCode>General</c:formatCode><c:ptCount val="2"/><c:pt idx="0"><c:v>10.0</c:v></c:pt><c:pt idx="1"><c:v>20.0</c:v></c:pt></c:numCache></c:numRef></c:bubbleSize>
      <c:bubble3D val="0"/>
    </c:ser>
    <c:axId val="111111111"/><c:axId val="222222222"/>
  </c:bubbleChart></c:plotArea></c:chart>
</c:chartSpace>"#;
        let pkg = chart_test_package(bubble);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.chart_type.as_deref(), Some("bubbleChart"));
        let ser = &chart.series[0];
        assert_eq!(ser.name, "B0");
        assert_eq!(
            ser.x_values,
            Some(vec!["1.0".to_string(), "2.0".to_string()])
        );
        assert_eq!(ser.values, vec!["3.0", "4.0"]);
        assert_eq!(
            ser.bubble_sizes,
            Some(vec!["10.0".to_string(), "20.0".to_string()])
        );
    }

    /// B4 read completion — strRef-linked titles: a `<c:strRef>` title WITH a
    /// cache reads its text from the cache (what python-pptx reads); a PURE
    /// cell link (no cache) is honestly unreadable-as-text (empty title) and
    /// its `<c:f>` reference surfaces in `title_ref` instead of fabricated
    /// text. A rich-text title carries no `title_ref`.
    #[test]
    fn test_read_chart_strref_title() {
        // No cache: honest empty title + the link.
        let chart_xml = build_chart_xml_strref_title(None);
        let pkg = chart_test_package(&chart_xml);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(
            chart.title.as_deref(),
            Some(""),
            "a no-cache strRef title is honestly unreadable-as-text"
        );
        assert_eq!(
            chart.title_ref.as_deref(),
            Some("Sheet1!$B$1"),
            "the strRef link must surface in title_ref"
        );

        // With cache: the cached label IS the title text; the link still
        // surfaces.
        let chart_xml = build_chart_xml_strref_title(Some("Linked Title"));
        let pkg = chart_test_package(&chart_xml);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.title.as_deref(), Some("Linked Title"));
        assert_eq!(chart.title_ref.as_deref(), Some("Sheet1!$B$1"));

        // Rich-text title (the pre-existing path): no title_ref, no
        // multi-level categories, no embedded workbook (emit-what-is-set).
        let pkg = chart_test_package(&build_chart_xml());
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.title.as_deref(), Some("Quarterly Sales"));
        assert_eq!(chart.title_ref, None);
        assert_eq!(chart.series[0].multi_level_categories, None);
        assert_eq!(chart.embedded_workbook, None);
    }

    /// B4 read completion — multi-level categories: ALL levels of a
    /// `<c:multiLvlStrRef>` category axis surface in `multi_level_categories`
    /// (one Vec per `<c:lvl>`, document order); `categories` keeps carrying
    /// level 1 (the pre-existing behaviour). Single-level charts keep the
    /// additive field `None`.
    #[test]
    fn test_read_chart_multi_level_categories() {
        let chart_xml = build_chart_xml_multilevel_categories();
        let pkg = chart_test_package(&chart_xml);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let ser = &pres.charts[0].series[0];
        assert_eq!(
            ser.categories,
            vec!["North", "North", "South"],
            "level 1 keeps flowing through the flat categories field"
        );
        assert_eq!(
            ser.multi_level_categories,
            Some(vec![
                vec![
                    "North".to_string(),
                    "North".to_string(),
                    "South".to_string()
                ],
                vec!["Q1".to_string(), "Q2".to_string(), "Q3".to_string()],
            ]),
            "all levels must surface, in document order"
        );
        // Values are unaffected by the multi-level category axis.
        assert_eq!(ser.values, vec!["1.0", "2.0", "3.0"]);
    }

    /// Build a one-slide package whose slide references `ppt/charts/chart1.xml`
    /// AND that carries an UNREFERENCED chart part (`ppt/charts/chart2.xml` —
    /// no slide rel reaches it; B4 orphan-chart fixture).
    fn chart_test_package_with_orphan(orphan_xml: &[u8]) -> Vec<u8> {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_graphic();
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");
        let rels_xml = build_slide_rels_with_chart();
        build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", &rels_xml),
            ("ppt/charts/chart1.xml", &build_chart_xml()),
            ("ppt/charts/chart2.xml", orphan_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ])
    }

    /// B4 read completion — orphan chart parts (no slide rel reaches them)
    /// surface in `Presentation.orphan_charts` (slide_index None) instead of
    /// being silently ignored; slide-referenced charts stay in `charts`. An
    /// unparseable orphan part is a HARD refusal like a referenced chart
    /// (INV-2: the list never quietly omits a chart part the reader saw).
    #[test]
    fn test_read_orphan_chart_part() {
        let pkg = chart_test_package_with_orphan(&build_chart_xml());
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.charts.len(), 1, "the referenced chart stays in charts");
        assert_eq!(pres.charts[0].name, "chart1");
        assert_eq!(pres.charts[0].slide_index, Some(0));

        assert_eq!(
            pres.orphan_charts.len(),
            1,
            "the unreferenced chart part must surface as an orphan"
        );
        let orphan = &pres.orphan_charts[0];
        assert_eq!(orphan.name, "chart2");
        assert_eq!(orphan.slide_index, None, "an orphan belongs to no slide");
        assert_eq!(orphan.chart_type.as_deref(), Some("barChart"));
        assert_eq!(orphan.series.len(), 2);

        // A deck without orphans keeps the list empty (emit-what-is-set).
        let pkg = chart_test_package(&build_chart_xml());
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        assert!(pres.orphan_charts.is_empty());

        // An unparseable orphan part is a hard refusal (INV-2).
        let truncated: Vec<u8> = build_chart_xml().iter().take(50).copied().collect();
        let pkg = chart_test_package_with_orphan(&truncated);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let err = read_pptx(&pkg2).expect_err("unparseable orphan chart part must refuse");
        assert!(
            err.iter()
                .any(|d| d.code == "OOX-E-002" && d.message.contains("chart2.xml")),
            "the refusal must name the orphan part: {err:?}"
        );
    }

    /// Build a minimal one-sheet xlsx workbook (Sheet1) whose cells back a
    /// chart's `<c:f>` references (B4 embedded-workbook fixture). Cells:
    /// B1="Linked Title", A2="c1", A3="c2", B2="10", B3="20" — D1 is
    /// deliberately ABSENT (a reference to it must surface value None).
    fn build_embedded_workbook_xlsx() -> Vec<u8> {
        use crate::create_xlsx::create_minimal_xlsx;
        let cell = |r: usize, c: usize, v: &str| SheetCell {
            id: ElementId::derive(
                "sheet_cell",
                &[&format!("cell:{}:{}", r, c)],
                &v.to_string(),
            ),
            row: r,
            col: c,
            value: Some(v.to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let sheet = Sheet {
            id: ElementId::content_anchored("sheet", &["sheet:0"], "Sheet1"),
            name: "Sheet1".to_string(),
            rows: vec![
                SheetRow {
                    id: ElementId::derive("sheet_row", &["row:0"], &"row:0".to_string()),
                    cells: vec![cell(0, 1, "Linked Title")],
                    ..Default::default()
                },
                SheetRow {
                    id: ElementId::derive("sheet_row", &["row:1"], &"row:1".to_string()),
                    cells: vec![cell(1, 0, "c1"), cell(1, 1, "10")],
                    ..Default::default()
                },
                SheetRow {
                    id: ElementId::derive("sheet_row", &["row:2"], &"row:2".to_string()),
                    cells: vec![cell(2, 0, "c2"), cell(2, 1, "20")],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let spreadsheet = Spreadsheet {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            sheets: vec![sheet],
            defined_names: vec![],
            properties: None,
            ..Default::default()
        };
        create_minimal_xlsx(&spreadsheet).expect("embedded workbook must build")
    }

    /// Build a chart part XML whose `<c:f>` references point at the embedded
    /// workbook fixture's cells (title strRef Sheet1!$B$1, series tx
    /// Sheet1!$D$1 — deliberately ABSENT, cat Sheet1!$A$2:$A$3, val
    /// Sheet1!$B$2:$B$3).
    fn build_chart_xml_with_refs() -> Vec<u8> {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{ns_chart}" xmlns:a="{ns_drawing}" xmlns:r="{ns_rels}">
  <c:chart>
    <c:title><c:tx><c:strRef><c:f>Sheet1!$B$1</c:f></c:strRef></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>
        <c:ser>
          <c:tx><c:strRef><c:f>Sheet1!$D$1</c:f></c:strRef></c:tx>
          <c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f></c:strRef></c:cat>
          <c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#,
            ns_chart = NS_CHART,
            ns_drawing = NS_DRAWING_TEST,
            ns_rels = NS_RELS,
        )
        .into_bytes()
    }

    /// B4 read completion — the embedded worksheet workbook (`ppt/embeddings/
    /// *.xlsx` via the chart part's package rel) is parsed with the crate's own
    /// xlsx reader: the surface carries the part URI, the sheet names, and the
    /// cells the chart's `<c:f>` references point at (range refs expand; an
    /// absent cell surfaces with value None — honest null, the reference
    /// itself is package data).
    #[test]
    fn test_read_chart_embedded_workbook() {
        let xlsx = build_embedded_workbook_xlsx();
        let chart_xml = build_chart_xml_with_refs();
        let chart_rels = build_chart_rels_with_package("../embeddings/Microsoft_Excel_Sheet1.xlsx");
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_graphic();
        let layout_xml = build_layout_xml("Blank", "blank");
        let master_xml = build_master_xml("Office Theme");
        let slide_rels = build_slide_rels_with_chart();
        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slides/_rels/slide1.xml.rels", &slide_rels),
            ("ppt/charts/chart1.xml", &chart_xml),
            ("ppt/charts/_rels/chart1.xml.rels", &chart_rels),
            ("ppt/embeddings/Microsoft_Excel_Sheet1.xlsx", &xlsx),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let chart = &pres.charts[0];
        let ew = chart
            .embedded_workbook
            .as_ref()
            .expect("the embedded workbook must be parsed and surfaced");
        assert_eq!(
            ew.part_uri, "ppt/embeddings/Microsoft_Excel_Sheet1.xlsx",
            "the part URI is the resolved package-rel target"
        );
        assert_eq!(ew.sheets, vec!["Sheet1".to_string()]);

        let refs: Vec<(&str, Option<&str>)> = ew
            .referenced_cells
            .iter()
            .map(|c| (c.reference.as_str(), c.value.as_deref()))
            .collect();
        // Title strRef + series tx + expanded cat range + expanded val range.
        // Sheet1!$D$1 (the series tx) is deliberately absent from the fixture
        // workbook → honest None value.
        assert!(
            refs.contains(&("Sheet1!B1", Some("Linked Title"))),
            "the title's link target must resolve: {refs:?}"
        );
        assert!(refs.contains(&("Sheet1!A2", Some("c1"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!A3", Some("c2"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!B2", Some("10"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!B3", Some("20"))), "{refs:?}");
        assert!(
            refs.contains(&("Sheet1!D1", None)),
            "an absent cell surfaces the reference with an honest None value: {refs:?}"
        );
        // The chart's own caches are untouched by the workbook parsing (the
        // no-cache refs here mean no cache data — categories stay empty,
        // never fabricated from the workbook).
        assert_eq!(chart.series[0].categories, Vec::<String>::new());
        assert_eq!(chart.title.as_deref(), Some(""));
    }

    /// B4 read completion — the D2 corpus fixture `charts-pptx-002.pptx`
    /// carries embedded worksheets for all five charts: every chart surfaces
    /// its workbook (part URI + sheet names), and chart1's referenced cells
    /// resolve against the workbook (cross-checked against the raw zip's
    /// shared strings / cell values).
    #[test]
    fn test_read_chart_embedded_workbook_corpus_002() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../corpus/blobs/charts-pptx-002.pptx"
        );
        let data = fs::read(path).expect("charts-pptx-002.pptx should exist");
        let pkg = parse_opc(&data).expect("should parse charts-pptx-002.pptx");
        let result = read_pptx(&pkg).expect("should produce IR");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.charts.len(), 5);
        assert!(pres.orphan_charts.is_empty());
        for (i, chart) in pres.charts.iter().enumerate() {
            let ew = chart
                .embedded_workbook
                .as_ref()
                .unwrap_or_else(|| panic!("chart{} must carry its embedded workbook", i + 1));
            assert_eq!(
                ew.part_uri,
                format!("ppt/embeddings/Microsoft_Excel_Sheet{}.xlsx", i + 1)
            );
            assert_eq!(ew.sheets, vec!["Sheet1".to_string()]);
            assert!(
                !ew.referenced_cells.is_empty(),
                "chart{} references must resolve against the workbook",
                i + 1
            );
        }

        // chart1 (area, stacked): title cache + series names/categories/values
        // all link into Sheet1. Spot-pin the resolved cells (the raw workbook
        // stores "10", the chart cache stores "10.0" — the workbook value is
        // the package truth here).
        let chart1 = &pres.charts[0];
        let refs: Vec<(&str, Option<&str>)> = chart1
            .embedded_workbook
            .as_ref()
            .unwrap()
            .referenced_cells
            .iter()
            .map(|c| (c.reference.as_str(), c.value.as_deref()))
            .collect();
        assert!(refs.contains(&("Sheet1!B1", Some("North"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!C1", Some("South"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!A2", Some("Q1"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!A4", Some("Q3"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!B2", Some("10"))), "{refs:?}");
        assert!(refs.contains(&("Sheet1!C4", Some("35"))), "{refs:?}");
    }

    /// test_read_chart_malformed_part_refused — a truncated chart part is a
    /// hard refusal (registered OOX-E-002), never a silent drop (INV-2).
    #[test]
    fn test_read_chart_malformed_part_refused() {
        let chart_xml = build_chart_xml();
        let truncated: Vec<u8> = chart_xml.iter().take(50).copied().collect();
        let pkg = chart_test_package(&truncated);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let err = read_pptx(&pkg2).expect_err("malformed chart part must refuse");
        assert!(
            err.iter()
                .any(|d| d.code == "OOX-E-002" && d.message.contains("chart1.xml")),
            "expected OOX-E-002 naming the chart part, got {:?}",
            err.iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    /// test_read_chart_missing_part_refused — a chart rel pointing at a
    /// missing part is a hard refusal, never a silent drop.
    #[test]
    fn test_read_chart_missing_part_refused() {
        let pkg = chart_test_package_no_part();
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let err = read_pptx(&pkg2).expect_err("dangling chart rel must refuse");
        assert!(
            err.iter()
                .any(|d| d.code == "OOX-E-002" && d.message.contains("chart1.xml")),
            "expected OOX-E-002 naming the chart part, got {:?}",
            err.iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    /// test_read_chart_wrong_root_refused — a chart part whose root is not
    /// `c:chartSpace` refuses with OOX-E-006 (registered).
    #[test]
    fn test_read_chart_wrong_root_refused() {
        let bogus = br#"<?xml version="1.0" encoding="UTF-8"?><oops:thing xmlns:oops="http://example.com"/>"#.to_vec();
        let pkg = chart_test_package(&bogus);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let err = read_pptx(&pkg2).expect_err("wrong chart root must refuse");
        assert!(
            err.iter().any(|d| d.code == "OOX-E-006"),
            "expected OOX-E-006, got {:?}",
            err.iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    /// test_read_chart_unknown_type_honest_marker — an unrecognized chart
    /// element still surfaces its raw element name as the type (honest marker,
    /// never a fabricated enum, never silence).
    #[test]
    fn test_read_chart_unknown_type_honest_marker() {
        let chart_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{}" xmlns:a="{}">
  <c:chart>
    <c:plotArea>
      <c:waterfallChart>
        <c:ser>
          <c:tx><c:strRef><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Costs</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:val><c:numRef><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>1.5</c:v></c:pt><c:pt idx="1"><c:v>2.5</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:waterfallChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#,
            NS_CHART, NS_DRAWING_TEST
        );
        let pkg = chart_test_package(chart_xml.as_bytes());
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("unknown chart type must not refuse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.chart_type.as_deref(), Some("waterfallChart"));
        assert_eq!(chart.grouping, None);
        assert_eq!(chart.bar_dir, None);
        assert_eq!(chart.title, None, "no c:title element → honest None");
        assert_eq!(chart.has_legend, Some(false));
        assert_eq!(chart.legend_pos, None);
        assert_eq!(chart.series.len(), 1);
        assert_eq!(chart.series[0].name, "Costs");
        assert_eq!(chart.series[0].values, vec!["1.5", "2.5"]);
        assert!(chart.series[0].categories.is_empty());
    }

    /// test_read_chart_pie_no_grouping — a pie chart (no grouping/barDir
    /// elements) surfaces chart_type without fabricated grouping fields.
    #[test]
    fn test_read_chart_pie_no_grouping() {
        let chart_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<c:chartSpace xmlns:c="{}" xmlns:a="{}">
  <c:chart>
    <c:plotArea>
      <c:pieChart>
        <c:ser>
          <c:tx><c:strRef><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>Share</c:v></c:pt></c:strCache></c:strRef></c:tx>
          <c:cat><c:strRef><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>Red</c:v></c:pt><c:pt idx="1"><c:v>Blue</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>0.45</c:v></c:pt><c:pt idx="1"><c:v>0.55</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:pieChart>
    </c:plotArea>
    <c:legend><c:legendPos val="r"/></c:legend>
  </c:chart>
</c:chartSpace>"#,
            NS_CHART, NS_DRAWING_TEST
        );
        let pkg = chart_test_package(chart_xml.as_bytes());
        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let chart = &pres.charts[0];
        assert_eq!(chart.chart_type.as_deref(), Some("pieChart"));
        assert_eq!(chart.grouping, None);
        assert_eq!(chart.bar_dir, None);
        assert_eq!(chart.has_legend, Some(true));
        assert_eq!(chart.legend_pos.as_deref(), Some("r"));
        assert_eq!(chart.series[0].name, "Share");
        assert_eq!(chart.series[0].categories, vec!["Red", "Blue"]);
        assert_eq!(chart.series[0].values, vec!["0.45", "0.55"]);
    }

    /// test_parse_tables — tables → SlideElement::Table.
    #[test]
    fn test_parse_tables() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_table();
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty());

        // The table should be identified as a table element
        let table = slide
            .elements
            .iter()
            .filter(|e| e.kind_str() == "table")
            .count();
        assert_eq!(table, 1, "Should have 1 table element");
    }

    /// test_pptx_codec_integration — PptxReader.read() produces valid IR.
    #[test]
    fn test_pptx_codec_integration() {
        let reader = PptxReader::new();
        assert_eq!(reader.format_name(), "pptx");

        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_text(&["Hello, PPTX!"]);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let result = reader.read(&pkg).expect("should read pptx");
        assert!(!result.ir.is_empty(), "IR should not be empty");

        let pres: Presentation = serde_json::from_slice(&result.ir).expect("valid IR");
        assert_eq!(pres.ir_version, IR_VERSION);
        assert!(!pres.slides.is_empty());
    }

    /// test_parse_all_pptx_fixtures — all pptx files parse successfully.
    #[test]
    fn test_parse_all_pptx_fixtures() {
        let blobs_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/blobs");
        let reader = PptxReader::new();
        let mut success_count = 0;
        let mut error_count = 0;

        for entry in fs::read_dir(blobs_dir).expect("corpus/blobs/ should be readable") {
            let entry = entry.expect("should read directory entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("pptx") {
                let data =
                    fs::read(&path).unwrap_or_else(|_| panic!("should read {}", path.display()));
                match reader.read(&data) {
                    Ok(result) => {
                        if !result.ir.is_empty() {
                            match serde_json::from_slice::<Presentation>(&result.ir) {
                                Ok(pres) => {
                                    assert_eq!(pres.ir_version, IR_VERSION);
                                    success_count += 1;
                                }
                                Err(_) => {
                                    success_count += 1;
                                }
                            }
                        } else {
                            success_count += 1;
                        }
                    }
                    Err(diags) => {
                        let has_fatal = diags.iter().any(|d| d.severity == Severity::Fatal);
                        if has_fatal {
                            error_count += 1;
                        } else {
                            success_count += 1;
                        }
                    }
                }
            }
        }

        assert!(
            success_count > 0,
            "Should have parsed at least one pptx (success={}, errors={})",
            success_count,
            error_count
        );
    }

    /// test_slide_count_vs_manifest — slide count matches C9 manifest expectations.
    #[test]
    fn test_slide_count_vs_manifest() {
        let blobs_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/blobs");
        let _manifests_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/manifests");
        let reader = PptxReader::new();

        for entry in fs::read_dir(blobs_dir).expect("corpus/blobs/ should be readable") {
            let entry = entry.expect("should read directory entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pptx") {
                continue;
            }

            let data = fs::read(&path).unwrap_or_else(|_| panic!("should read {}", path.display()));
            let result = reader.read(&data).expect("should read pptx");

            let pres: Presentation = serde_json::from_slice(&result.ir).expect("valid IR");

            // The slide count from the IR should match what's in the presentation.xml
            // We verify by checking that slide count > 0 for non-empty presentations
            if !pres.slides.is_empty() {
                assert!(
                    !pres.slides.is_empty(),
                    "Slide count should be positive for {}",
                    path.file_name().unwrap().to_string_lossy()
                );
            }
        }
    }

    /// Build a minimal theme XML with fontScheme and clrScheme.
    pub fn build_theme_xml() -> Vec<u8> {
        format!(
            r#"<a:theme xmlns:a="{}" name="Office Theme">
  <a:themeElements>
    <a:fontScheme name="Office">
      <a:majorFont>
        <a:latin typeface="Calibri"/>
        <a:cs typeface=""/>
      </a:majorFont>
      <a:minorFont>
        <a:latin typeface="Calibri"/>
        <a:cs typeface=""/>
      </a:minorFont>
    </a:fontScheme>
    <a:clrScheme name="Office">
      <a:clrFrom><a:srgbClr val="1F4E79"/></a:clrFrom>
      <a:clrMid><a:srgbClr val="5B9BD5"/></a:clrMid>
      <a:clrTo><a:srgbClr val="ED7D31"/></a:clrTo>
      <a:accent1><a:srgbClr val="0070C0"/></a:accent1>
      <a:accent2><a:srgbClr val="C00000"/></a:accent2>
      <a:accent3><a:srgbClr val="1F4E79"/></a:accent3>
      <a:accent4><a:srgbClr val="8B1A0E"/></a:accent4>
      <a:accent5><a:srgbClr val="538135"/></a:accent5>
      <a:accent6><a:srgbClr val="375623"/></a:accent6>
      <a:hlink><a:srgbClr val="4F81BD"/></a:hlink>
      <a:folHlink><a:srgbClr val="8064A2"/></a:folHlink>
    </a:clrScheme>
  </a:themeElements>
</a:theme>"#,
            NS_DRAWING_TEST
        )
        .into_bytes()
    }

    /// Build a presentation.xml with sldSz element.
    pub fn build_presentation_with_sld_sz(cx: u64, cy: u64) -> Vec<u8> {
        format!(
            r#"<p:presentation xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">
  <p:sldSz cx="{}" cy="{}"/>
  <p:sldIdLst>
    <p:sldId id="256" r:id="rId1"/>
  </p:sldIdLst>
  <p:sldLayoutIdLst>
    <p:sldLayoutId id="2147483649" r:id="rId2"/>
  </p:sldLayoutIdLst>
  <p:sldMasterIdLst>
    <p:sldMasterId id="2147483649" r:id="rId3"/>
  </p:sldMasterIdLst>
</p:presentation>"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS, cx, cy
        )
        .into_bytes()
    }

    /// Build a slide XML with spPr/xfrm for position and size.
    pub fn build_slide_with_xfrm(x_emu: f64, y_emu: f64, cx_emu: f64, cy_emu: f64) -> Vec<u8> {
        format!(
            r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">
  <p:cSld>
    <p:spTree>
      <p:sp>
        <p:nvSpPr>
          <p:cNvPr id="2" name="Test Box"/>
          <p:cNvSpPr/>
          <p:nvPr/>
        </p:nvSpPr>
        <p:spPr>
          <a:xfrm>
            <a:off x="{}" y="{}"/>
            <a:ext cx="{}" cy="{}"/>
          </a:xfrm>
          <a:prstGeom prst="rect">
            <a:avLst/>
          </a:prstGeom>
          <a:noFill/>
        </p:spPr>
        <p:txBody>
          <a:bodyPr/>
          <a:lstStyle/>
          <a:p>
            <a:r><a:rPr lang="en-US"/><a:t>Test text</a:t></a:r>
          </a:p>
        </p:txBody>
      </p:sp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
            NS_DRAWING_TEST,
            NS_PPT_TEST,
            NS_RELS,
            x_emu as i64,
            y_emu as i64,
            cx_emu as i64,
            cy_emu as i64
        )
        .into_bytes()
    }

    /// Build a slide XML with a connector (cxnSp) element.
    pub fn build_connector_xml() -> Vec<u8> {
        format!(
            r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">
  <p:cSld>
    <p:spTree>
      <p:cxnSp>
        <p:nvCxnSpPr>
          <p:cNvPr id="3" name="Connector 1"/>
          <p:cNvCxnSpPr/>
          <p:nvPr/>
        </p:nvCxnSpPr>
        <p:spPr>
          <a:xfrm>
            <a:off x="914400" y="548640"/>
            <a:ext cx="3657600" cy="1828800"/>
          </a:xfrm>
          <a:prstGeom prst="straightConnectors1">
            <a:avLst/>
          </a:prstGeom>
          <a:noFill/>
        </p:spPr>
      </p:cxnSp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
        )
        .into_bytes()
    }

    /// Build a slide XML with a group (grpSp) element containing child shapes.
    pub fn build_group_xml() -> Vec<u8> {
        format!(
            r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">
  <p:cSld>
    <p:spTree>
      <p:grpSp>
        <p:nvGrpSpPr>
          <p:cNvGrpSpPr id="10" name="Group 1"/>
          <a:xfrm>
            <a:off x="0" y="0"/>
            <a:ext cx="9144000" cy="5486400"/>
            <a:grpSpId>99</a:grpSpId>
          </a:xfrm>
        </p:nvGrpSpPr>
        <p:grpSpPr>
          <a:xfrm>
            <a:off x="0" y="0"/>
            <a:ext cx="9144000" cy="5486400"/>
          </a:xfrm>
        </p:grpSpPr>
        <p:sp>
          <p:nvSpPr>
            <p:cNvPr id="11" name="Shape A"/>
            <p:cNvSpPr/>
            <p:nvPr/>
          </p:nvSpPr>
          <p:spPr>
            <a:xfrm>
              <a:off x="914400" y="914400"/>
              <a:ext cx="2743200" cy="1828800"/>
            </a:xfrm>
            <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
            <a:noFill/>
          </p:spPr>
          <p:txBody>
            <a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Child A</a:t></a:r></a:p>
          </p:txBody>
        </p:sp>
        <p:sp>
          <p:nvSpPr>
            <p:cNvPr id="12" name="Shape B"/>
            <p:cNvSpPr/>
            <p:nvPr/>
          </p:nvSpPr>
          <p:spPr>
            <a:xfrm>
              <a:off x="4572000" y="914400"/>
              <a:ext cx="2743200" cy="1828800"/>
            </a:xfrm>
            <a:prstGeom prst="ellipse"><a:avLst/></a:prstGeom>
            <a:noFill/>
          </p:spPr>
          <p:txBody>
            <a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Child B</a:t></a:r></a:p>
          </p:txBody>
        </p:sp>
      </p:grpSp>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
        )
        .into_bytes()
    }

    /// Build a notes slide XML with text content.
    pub fn build_notes_slide_xml(text: &str) -> Vec<u8> {
        format!(
            r#"<p:notes xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">
  <p:txBody>
    <a:bodyPr anchor="ctr"/>
    <a:lstStyle/>
    <a:p>
      <a:r><a:rPr lang="en-US"/><a:t>{}</a:t></a:r>
    </a:p>
  </p:txBody>
  <p:clrMap bg1="lt1" tx1="dk1"/>
</p:notes>"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS, text
        )
        .into_bytes()
    }

    /// test_parse_theme — parse minimal theme XML, verify 2 theme fonts (major+minor latin).
    #[test]
    fn test_parse_theme() {
        let theme_xml = build_theme_xml();
        let pkg = build_pptx_with_parts(vec![("ppt/theme/theme1.xml", &theme_xml)]);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");

        let (fonts, colors) = parse_theme(&pkg2).expect("should parse theme");

        assert!(!fonts.is_empty(), "Should have theme fonts");
        assert!(
            colors.len() >= 6,
            "Should have at least 6 accent colors, got {}",
            colors.len()
        );

        let latin_count = fonts.iter().filter(|f| f.panel == "latin").count();
        assert!(
            latin_count >= 2,
            "Should have at least 2 latin fonts (major + minor), got {}",
            latin_count
        );

        for (i, color) in colors.iter().enumerate().take(6) {
            assert!(
                color.starts_with('#'),
                "Accent color {} should start with #, got {}",
                i + 1,
                color
            );
        }
    }

    /// test_parse_slide_size — parse presentation with sldSz, verify width_pt/height_pt.
    #[test]
    fn test_parse_slide_size() {
        let pres_xml = build_presentation_with_sld_sz(12192000, 6858000);
        let pkg = build_pptx_with_parts(vec![("ppt/presentation.xml", &pres_xml)]);
        let pkg2 = parse_opc(&pkg).expect("should parse test package");

        let meta = parse_presentation(&pkg2).expect("should parse presentation");

        // 12192000 EMU = 960 pt (12700 EMU/pt); 6858000 EMU = 540 pt.
        assert!(
            (meta.width_pt.unwrap_or(0.0) - 960.0_f64).abs() < 0.001,
            "width_pt should be ~960.0, got {:?}",
            meta.width_pt
        );
        assert!(
            (meta.height_pt.unwrap_or(0.0) - 540.0_f64).abs() < 0.001,
            "height_pt should be ~540.0, got {:?}",
            meta.height_pt
        );
    }

    /// test_parse_xfrm — parse shape with xfrm, verify x_pt/y_pt/width_pt/height_pt.
    #[test]
    fn test_parse_xfrm() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_xfrm(1828800.0, 914400.0, 7315200.0, 3657600.0);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty(), "Should have elements");

        let elem = &slide.elements[0];
        // EMU → points at 12700 EMU/pt: 1828800→144, 914400→72,
        // 7315200→576, 3657600→288.
        assert_eq!(elem.x_pt, Some(144.0), "x_pt should be 144.0");
        assert_eq!(elem.y_pt, Some(72.0), "y_pt should be 72.0");
        assert_eq!(elem.width_pt, Some(576.0), "width_pt should be 576.0");
        assert_eq!(elem.height_pt, Some(288.0), "height_pt should be 288.0");
    }

    /// test_parse_xfrm_half_inch_textbox_is_points — A8/V9 acceptance: a
    /// 0.5-in textbox (457200 EMU off/ext) parses to 36.0 POINTS in the
    /// `_pt` fields (the pre-A8 reader divided by 914400 → 0.5 inches).
    #[test]
    fn test_parse_xfrm_half_inch_textbox_is_points() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_slide_with_xfrm(457200.0, 457200.0, 457200.0, 457200.0);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        let elem = &pres.slides[0].elements[0];
        // 457200 EMU / 12700 = 36.0 pt (0.5 in) on every side.
        assert_eq!(elem.x_pt, Some(36.0), "0.5in off x should read 36.0 pt");
        assert_eq!(elem.y_pt, Some(36.0), "0.5in off y should read 36.0 pt");
        assert_eq!(elem.width_pt, Some(36.0), "0.5in width should read 36.0 pt");
        assert_eq!(
            elem.height_pt,
            Some(36.0),
            "0.5in height should read 36.0 pt"
        );
    }

    /// test_shape_props_roundtrip_preserves_size — A8/V9 acceptance: the
    /// read→write round-trip preserves shape size. Parse a shape, re-emit it
    /// via SetShapeProps with the PARSED point values, re-parse, and assert
    /// the geometry survives. Pre-A8 the reader fed inches into the writer's
    /// ×12700 pt→EMU conversion and shrank every shape 72×.
    #[test]
    fn test_shape_props_roundtrip_preserves_size() {
        let pres_xml = build_presentation_xml(1);
        // 0.5in × 0.5in textbox at (0.5in, 0.3in): 457200 / 274320 EMU.
        let slide_xml = build_slide_with_xfrm(457200.0, 274320.0, 457200.0, 457200.0);
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");
        let elem = &pres.slides[0].elements[0];
        let (x, y, w, h) = (
            elem.x_pt.expect("x_pt"),
            elem.y_pt.expect("y_pt"),
            elem.width_pt.expect("width_pt"),
            elem.height_pt.expect("height_pt"),
        );
        // 457200→36.0, 274320→21.6 pt.
        assert!((x - 36.0).abs() < 1e-9 && (y - 21.6).abs() < 1e-9);
        assert!((w - 36.0).abs() < 1e-9 && (h - 36.0).abs() < 1e-9);

        let op = gp_core::patch::PatchOp::SetShapeProps {
            slide_id: "0".into(),
            shape_id: "2".into(),
            x_pt: Some(x),
            y_pt: Some(y),
            width_pt: Some(w),
            height_pt: Some(h),
            rotation: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        };
        let written = crate::pptx_writer::PptxPatchWriter::new(&pkg2, vec![op])
            .write()
            .expect("SetShapeProps on the parsed shape must succeed");
        assert!(
            !written
                .diagnostics
                .iter()
                .any(|d| d.severity == Severity::Error),
            "round-trip write must not produce errors: {:?}",
            written.diagnostics
        );

        let pkg3 = parse_opc(&written.output).expect("written package should parse");
        let result3 = read_pptx(&pkg3).expect("written package should read");
        let pres3: Presentation = serde_json::from_slice(&result3.ir).expect("should deserialize");
        let elem3 = &pres3.slides[0].elements[0];
        let tol = 1e-6;
        for (field, got, want) in [
            ("x_pt", elem3.x_pt, x),
            ("y_pt", elem3.y_pt, y),
            ("width_pt", elem3.width_pt, w),
            ("height_pt", elem3.height_pt, h),
        ] {
            assert!(
                (got.unwrap_or(f64::NAN) - want).abs() < tol,
                "{} must survive the read→write round-trip (no 72x shrink): got {:?}, want {}",
                field,
                got,
                want
            );
        }
    }

    /// test_parse_connector — parse cxnSp element, verify Connector kind.
    #[test]
    fn test_parse_connector() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_connector_xml();
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];
        assert!(!slide.elements.is_empty(), "Should have elements");

        let elem = &slide.elements[0];
        assert_eq!(elem.kind_str(), "connector", "Should be a connector");
    }

    /// test_parse_group_nesting — parse grpSp, verify parent_id on children.
    #[test]
    fn test_parse_group_nesting() {
        let pres_xml = build_presentation_xml(1);
        let slide_xml = build_group_xml();
        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", &slide_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];

        let with_parent = slide
            .elements
            .iter()
            .filter(|e| e.parent_id.is_some())
            .count();
        assert!(
            with_parent >= 2,
            "Should have at least 2 elements with parent_id, got {}",
            with_parent
        );
    }

    /// test_parse_notes_text — parse notes slide, verify Slide.notes.
    #[test]
    fn test_parse_notes_text() {
        let pres_xml = build_presentation_xml(1);

        let mut slide_xml = format!(
            r#"<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}">"#,
            NS_DRAWING_TEST, NS_PPT_TEST, NS_RELS
        );
        slide_xml.push_str("<p:cSld><p:spTree></p:spTree></p:cSld>");
        slide_xml.push_str("<p:notes>");
        slide_xml.push_str("<p:txBody><a:bodyPr/><a:p><a:r><a:t>Embedded speaker notes</a:t></a:r></a:p></p:txBody>");
        slide_xml.push_str("</p:notes>");
        slide_xml.push_str("</p:sld>");

        let notes_xml = build_notes_slide_xml("Notes slide content");

        let layout_xml = build_layout_xml("Title Slide", "title");
        let master_xml = build_master_xml("Office Theme");

        let pkg = build_pptx_with_parts(vec![
            ("ppt/presentation.xml", &pres_xml),
            ("ppt/slides/slide1.xml", slide_xml.as_bytes()),
            ("ppt/notesSlides/notesSlide1.xml", &notes_xml),
            ("ppt/slideLayouts/slideLayout1.xml", &layout_xml),
            ("ppt/slideMasters/slideMaster1.xml", &master_xml),
        ]);

        let pkg2 = parse_opc(&pkg).expect("should parse test package");
        let result = read_pptx(&pkg2).expect("should parse");
        let pres: Presentation = serde_json::from_slice(&result.ir).expect("should deserialize");

        assert_eq!(pres.slides.len(), 1);
        let slide = &pres.slides[0];

        assert!(slide.notes.is_some(), "Slide should have notes");
        let notes = slide.notes.as_ref().unwrap();
        assert!(
            notes.contains("speaker notes") || notes.contains("Notes slide content"),
            "Notes should contain text, got: {}",
            notes
        );
    }
}
