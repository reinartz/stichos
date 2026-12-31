// SPDX-License-Identifier: MIT OR Apache-2.0
//! Create a valid pptx from a `gp_core::ir::Presentation` IR.
//!
//! Writes a valid PresentationML package with:
//!   - `[Content_Types].xml` — content-type defaults + an explicit Override for
//!     every part (no fallback-content-type parts)
//!   - `_rels/.rels` — package-level relationships (presentation + docProps)
//!   - `ppt/presentation.xml` — sldMasterIdLst / sldIdLst / sldSz (schema order)
//!   - `ppt/_rels/presentation.xml.rels` — slide + slideMaster relationships
//!   - `ppt/slides/slideN.xml` + `ppt/slides/_rels/slideN.xml.rels` — slide
//!     content + layout/media relationships (every `r:id`/`r:embed` resolves)
//!   - `ppt/notesSlides/notesSlideN.xml` + rels — speaker notes for every IR
//!     slide whose `notes` is non-empty (G3/P3; the SAME part bytes the edit
//!     path's `set_slide_notes` synthesizes — `pptx_writer::
//!     build_notes_slide_bytes`).  No notesMaster is emitted: python-pptx
//!     reads an existing notesSlide without one, mirroring the edit path's
//!     notesMaster-optional wiring.
//!   - `ppt/slideMasters/slideMasterN.xml` + rels — clrMap (scheme-color
//!     NAME attributes), sldLayoutIdLst wiring to the layouts, theme rel
//!   - `ppt/slideLayouts/slideLayoutN.xml` + rels — layout → master rel
//!   - `ppt/theme/theme1.xml` — theme (referenced by the master's rels)
//!   - `ppt/media/imageK.<ext>` — embedded image data, when the IR supplies it
//!
//! Relationship wiring (audit V2 / alignment-audit-2026-12-13 §2):
//!   - every `.rels` file uses the OPC package root namespace
//!     `http://schemas.openxmlformats.org/package/2006/relationships`
//!     (the `officeDocument/2006/relationships` namespace is for relationship
//!     TYPE URIs and the `r:` prefix only — using it as a rels root namespace
//!     is what made python-pptx crash with the `relationship_lst` AttributeError)
//!   - every part in the package has an incoming relationship (no orphans):
//!     presentation.xml.rels → slides + masters; slideMaster rels → layouts +
//!     theme; slideLayout rels → master; slide rels → layout (+ media)
//!   - `sldSz` is always emitted (default 4:3 `9144000`×`6858000` EMU —
//!     10in×7.5in, matching the python-pptx default template; IR
//!     `width_pt`/`height_pt` override it, points → EMU ×12700)
//!
//! Element geometry: IR `x_pt`/`y_pt`/`width_pt`/`height_pt` are POINTS
//! (gp_core::ir docstrings) and are converted ×12700 → EMU; run font sizes
//! are written as `a:rPr/@sz` in hundredths-of-a-point.

use gp_core::diagnostics::Diagnostic;
use gp_core::ir::*;

use crate::pptx::REL_NOTES;
use crate::pptx_writer::{build_notes_slide_bytes, NOTES_SLIDE_CT};
use std::io::{Cursor, Write};

// ===========================================================================
// Namespace + relationship-type constants
// ===========================================================================

const NS_PPT: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
/// `xmlns:r` prefix + relationship TYPE URIs (officeDocument namespace).
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
/// ROOT namespace of every `.rels` file (OPC package relationships).
/// ECMA-376 Part 2 §10.2.8 / §12.2 — never use `NS_R` for this.
const NS_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";

const REL_OFFICE_DOCUMENT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
const REL_SLIDE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
const REL_SLIDE_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
const REL_SLIDE_MASTER: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
const REL_THEME: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
const REL_IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_CORE_PROPERTIES: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";
const REL_EXTENDED_PROPERTIES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties";

/// Default slide size when the IR does not specify one: 4:3, 10in × 7.5in
/// (9144000 × 6858000 EMU) — the python-pptx default-template geometry.
const DEFAULT_SLIDE_CX_EMU: i64 = 9_144_000;
const DEFAULT_SLIDE_CY_EMU: i64 = 6_858_000;
/// ECMA-376: `sldMasterId`/`sldLayoutId` ids live at or above 2^31.
const ID_MASTER_BASE: u32 = 2_147_483_648;

// ===========================================================================
// Public API
// ===========================================================================

/// Create a minimal pptx from an IR Presentation.
pub fn create_minimal_pptx(presentation: &Presentation) -> Result<Vec<u8>, Vec<Diagnostic>> {
    create_minimal_pptx_with_properties(presentation, None)
}

/// Create a pptx with optional core/extended document properties (W2.5).
pub fn create_minimal_pptx_with_properties(
    presentation: &Presentation,
    properties: Option<&Properties>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let parts = build_parts(presentation, properties);
    Ok(pack_opc(&parts))
}

// ===========================================================================
// OPC packaging
// ===========================================================================

/// Pack a list of parts into an OPC ZIP package.
fn pack_opc(parts: &[(String, Vec<u8>)]) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zip_writer = zip::ZipWriter::new(cursor);
    let stored_opts: zip::write::FileOptions<'static, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (uri, data) in parts {
        let _ = zip_writer.start_file(uri, stored_opts);
        let _ = zip_writer.write_all(data);
    }
    let cursor = zip_writer.finish().expect("ZIP finish");
    cursor.into_inner()
}

// ===========================================================================
// XML helpers
// ===========================================================================

/// Escape XML special characters in text content.
fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Resolve element position from IR fields, falling back to grid layout.
fn element_position(element: &SlideElement) -> (f64, f64, f64, f64) {
    let x = element.x_pt.unwrap_or(1.0);
    let y = element.y_pt.unwrap_or(1.0);
    let w = element.width_pt.unwrap_or(3.0);
    let h = element.height_pt.unwrap_or(1.5);
    (x, y, w, h)
}

// ===========================================================================
// Build all parts
// ===========================================================================

/// A collected media part (embedded image data from the IR).
struct MediaPart {
    uri: String,
    data: Vec<u8>,
    ext: String,
    content_type: String,
}

/// Map a MIME type to a media file extension (mirrors the docx create path).
fn mime_to_media_ext(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/webp" => "webp",
        "image/tiff" | "image/tif" => "tif",
        "image/svg+xml" => "svg",
        _ => "bin",
    }
}

/// Map a MIME type to an OPC content type for [Content_Types].xml.
fn mime_to_content_type(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/bmp" => "image/bmp",
        "image/webp" => "image/webp",
        "image/tiff" | "image/tif" => "image/tiff",
        "image/svg+xml" => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Collect media parts from every slide element that carries `data`.
///
/// Returns `(media_parts, per-slide rel targets)`: for slide `i` (0-based),
/// the image elements with data map to media indices in emission order, and
/// each gets a slide-level relationship id starting at `rId2` (`rId1` is the
/// slide's layout relationship).
fn collect_media_parts(presentation: &Presentation) -> (Vec<MediaPart>, Vec<Vec<usize>>) {
    let mut media: Vec<MediaPart> = Vec::new();
    let mut per_slide: Vec<Vec<usize>> = Vec::new();

    for slide in &presentation.slides {
        let mut slide_media: Vec<usize> = Vec::new();
        for element in &slide.elements {
            let has_data = matches!(
                element.kind,
                SlideElementKind::Image | SlideElementKind::Drawing | SlideElementKind::Graphic
            ) && element.data.is_some();
            if !has_data {
                continue;
            }
            let data = element.data.clone().unwrap_or_default();
            let mime = element.mime_type.as_deref().unwrap_or("image/png");
            let ext = mime_to_media_ext(mime);
            let uri = format!("ppt/media/image{}.{}", media.len() + 1, ext);
            media.push(MediaPart {
                uri,
                data,
                ext: ext.to_string(),
                content_type: mime_to_content_type(mime).to_string(),
            });
            slide_media.push(media.len() - 1);
        }
        per_slide.push(slide_media);
    }

    (media, per_slide)
}

fn build_parts(
    presentation: &Presentation,
    properties: Option<&Properties>,
) -> Vec<(String, Vec<u8>)> {
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    let num_slides = presentation.slides.len();
    // A PresentationML package always carries at least one master and one
    // layout (the IR may list none — the defaults below are emitted).
    let num_layouts = presentation.layouts.len().max(1);
    let num_masters = presentation.masters.len().max(1);

    let (media, slide_media) = collect_media_parts(presentation);

    // Speaker notes (G3/P3): a slide whose IR `notes` is Some(non-empty) gets
    // a notesSlide part, numbered sequentially over the notes-bearing slides
    // (notesSlide1..K).  Empty/absent notes emit nothing — the reader maps an
    // empty notes text back to `None`, so skipping keeps the round-trip exact.
    let slide_notes: Vec<Option<&str>> = presentation
        .slides
        .iter()
        .map(|s| s.notes.as_deref().filter(|t| !t.is_empty()))
        .collect();
    let mut notes_counter = 0usize;
    let slide_notes_no: Vec<Option<usize>> = slide_notes
        .iter()
        .map(|n| {
            if n.is_some() {
                notes_counter += 1;
                Some(notes_counter)
            } else {
                None
            }
        })
        .collect();
    let num_notes = notes_counter;

    parts.push((
        "[Content_Types].xml".to_string(),
        build_content_types(num_slides, num_layouts, num_masters, num_notes, &media),
    ));
    parts.push(("_rels/.rels".to_string(), build_package_rels()));
    parts.push((
        "docProps/core.xml".to_string(),
        build_core_properties(properties),
    ));
    parts.push((
        "docProps/app.xml".to_string(),
        build_app_properties(properties),
    ));
    parts.push((
        "ppt/presentation.xml".to_string(),
        build_presentation_xml(presentation, num_slides, num_layouts, num_masters),
    ));
    parts.push((
        "ppt/_rels/presentation.xml.rels".to_string(),
        build_presentation_rels(num_slides, num_masters),
    ));
    parts.push(("ppt/theme/theme1.xml".to_string(), build_theme()));

    // Master parts + their rels (layouts + theme).
    for i in 1..=num_masters {
        let master = match presentation.masters.get(i - 1) {
            Some(m) => m,
            None => &default_master_ir(),
        };
        parts.push((
            format!("ppt/slideMasters/slideMaster{}.xml", i),
            build_master_xml(master, num_layouts, num_masters, i == 1),
        ));
        parts.push((
            format!("ppt/slideMasters/_rels/slideMaster{}.xml.rels", i),
            build_master_rels(num_layouts),
        ));
    }

    // Layout parts + their rels (→ master1).
    for i in 1..=num_layouts {
        let layout = match presentation.layouts.get(i - 1) {
            Some(l) => l,
            None => &default_layout_ir(),
        };
        parts.push((
            format!("ppt/slideLayouts/slideLayout{}.xml", i),
            build_layout_xml(layout),
        ));
        parts.push((
            format!("ppt/slideLayouts/_rels/slideLayout{}.xml.rels", i),
            build_layout_rels(),
        ));
    }

    // Slide parts + their rels (layout + media + notesSlide when the IR
    // carries notes).
    for (i, slide) in presentation.slides.iter().enumerate() {
        let slide_no = i + 1;
        let media_ids = &slide_media[i];
        parts.push((
            format!("ppt/slides/slide{}.xml", slide_no),
            build_slide_xml(slide, media_ids),
        ));
        parts.push((
            format!("ppt/slides/_rels/slide{}.xml.rels", slide_no),
            build_slide_rels(&media, media_ids, slide_notes_no[i]),
        ));
        if let Some(notes_no) = slide_notes_no[i] {
            let notes_uri = format!("ppt/notesSlides/notesSlide{}.xml", notes_no);
            parts.push((
                notes_uri.clone(),
                build_notes_slide_bytes(slide_notes[i].unwrap()),
            ));
            parts.push((
                format!("ppt/notesSlides/_rels/notesSlide{}.xml.rels", notes_no),
                build_notes_slide_back_rels(slide_no),
            ));
        }
    }

    // Media parts (explicit CT overrides are emitted in [Content_Types].xml).
    for m in &media {
        parts.push((m.uri.clone(), m.data.clone()));
    }

    parts
}

/// The IR Layout used when the IR lists fewer layouts than the package emits.
fn default_layout_ir() -> Layout {
    let name = "Default Layout".to_string();
    Layout {
        id: ElementId::derive("layout", &["layout:0"], &name),
        name,
        layout_type: None,
        placeholders: vec![],
    }
}

/// The IR Master used when the IR lists fewer masters than the package emits.
fn default_master_ir() -> Master {
    let name = "Office Theme".to_string();
    Master {
        id: ElementId::derive("master", &["master:0"], &name),
        name,
        background_color: None,
        part_uri: None,
        layouts: vec![],
    }
}

// ===========================================================================
// [Content_Types].xml
// ===========================================================================

/// Build [Content_Types].xml with Defaults for the extensions in use and an
/// explicit Override for EVERY part (audit V2 root cause 3: missing overrides
/// for slideLayout/slideMaster/theme produced OOX-W-027 fallback warnings).
fn build_content_types(
    num_slides: usize,
    num_layouts: usize,
    num_masters: usize,
    num_notes: usize,
    media: &[MediaPart],
) -> Vec<u8> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    );

    // Defaults for exactly the media extensions in use.
    let mut seen_exts: Vec<&str> = Vec::new();
    for m in media {
        if !seen_exts.contains(&m.ext.as_str()) {
            seen_exts.push(&m.ext);
            xml.push_str(&format!(
                "\n<Default Extension=\"{}\" ContentType=\"{}\"/>",
                m.ext, m.content_type
            ));
        }
    }

    xml.push_str(
        "\n<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
         \n<Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-package.application-properties+xml\"/>\
         \n<Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>\
         \n<Override PartName=\"/ppt/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>",
    );

    for i in 1..=num_masters {
        xml.push_str(&format!(
            "\n<Override PartName=\"/ppt/slideMasters/slideMaster{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/>",
            i
        ));
    }

    for i in 1..=num_layouts {
        xml.push_str(&format!(
            "\n<Override PartName=\"/ppt/slideLayouts/slideLayout{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml\"/>",
            i
        ));
    }

    for i in 1..=num_slides {
        xml.push_str(&format!(
            "\n<Override PartName=\"/ppt/slides/slide{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>",
            i
        ));
    }

    for i in 1..=num_notes {
        xml.push_str(&format!(
            "\n<Override PartName=\"/ppt/notesSlides/notesSlide{}.xml\" ContentType=\"{}\"/>",
            i, NOTES_SLIDE_CT
        ));
    }

    for m in media {
        xml.push_str(&format!(
            "\n<Override PartName=\"/{}\" ContentType=\"{}\"/>",
            m.uri, m.content_type
        ));
    }

    xml.push_str("\n</Types>");
    xml.into_bytes()
}

// ===========================================================================
// _rels/.rels
// ===========================================================================

fn build_package_rels() -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{NS_REL}\">\
         <Relationship Id=\"rId1\" Type=\"{REL_OFFICE_DOCUMENT}\" Target=\"ppt/presentation.xml\"/>\
         <Relationship Id=\"rId2\" Type=\"{REL_CORE_PROPERTIES}\" Target=\"docProps/core.xml\"/>\
         <Relationship Id=\"rId3\" Type=\"{REL_EXTENDED_PROPERTIES}\" Target=\"docProps/app.xml\"/>\
         </Relationships>"
    )
    .into_bytes()
}

// ===========================================================================
// docProps/core.xml
// ===========================================================================

fn build_core_properties(properties: Option<&Properties>) -> Vec<u8> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" \
         xmlns:dcterms=\"http://purl.org/dc/terms/\" \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">",
    );
    let p = properties.cloned().unwrap_or_default();
    let created = p
        .created
        .clone()
        .unwrap_or_else(|| "2026-01-01T00:00:00Z".to_string());
    let modified = p.modified.clone().unwrap_or_else(|| created.clone());
    let creator = p.creator.clone().unwrap_or_else(|| "stichos".to_string());
    xml.push_str(&format!(
        "<dcterms:created xsi:type=\"dcterms:W3CDTF\">{}</dcterms:created>\
         <dcterms:modified xsi:type=\"dcterms:W3CDTF\">{}</dcterms:modified>\
         <dc:creator>{}</dc:creator>",
        escape_xml(&created),
        escape_xml(&modified),
        escape_xml(&creator)
    ));
    if let Some(v) = &p.last_modified_by {
        xml.push_str(&format!(
            "<cp:lastModifiedBy>{}</cp:lastModifiedBy>",
            escape_xml(v)
        ));
    }
    if let Some(v) = &p.title {
        xml.push_str(&format!("<dc:title>{}</dc:title>", escape_xml(v)));
    }
    if let Some(v) = &p.subject {
        xml.push_str(&format!("<dc:subject>{}</dc:subject>", escape_xml(v)));
    }
    if let Some(v) = &p.description {
        xml.push_str(&format!(
            "<dc:description>{}</dc:description>",
            escape_xml(v)
        ));
    }
    if let Some(v) = &p.keywords {
        xml.push_str(&format!("<cp:keywords>{}</cp:keywords>", escape_xml(v)));
    }
    if let Some(v) = &p.category {
        xml.push_str(&format!("<cp:category>{}</cp:category>", escape_xml(v)));
    }
    if let Some(v) = p.revision {
        xml.push_str(&format!("<cp:revision>{v}</cp:revision>"));
    }
    xml.push_str("</cp:coreProperties>");
    xml.into_bytes()
}

// ===========================================================================
// docProps/app.xml
// ===========================================================================

fn build_app_properties(properties: Option<&Properties>) -> Vec<u8> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" \
         xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">\
         <Application>stichos</Application>",
    );
    if let Some(p) = properties {
        if let Some(v) = &p.company {
            xml.push_str(&format!("<Company>{}</Company>", escape_xml(v)));
        }
        if let Some(v) = &p.manager {
            xml.push_str(&format!("<Manager>{}</Manager>", escape_xml(v)));
        }
        if let Some(v) = &p.version {
            xml.push_str(&format!("<AppVersion>{}</AppVersion>", escape_xml(v)));
        }
    }
    xml.push_str("</Properties>");
    xml.into_bytes()
}

// ===========================================================================
// ppt/presentation.xml
// ===========================================================================

/// Build `ppt/presentation.xml`.
///
/// Child order follows CT_Presentation (ECMA-376): sldMasterIdLst,
/// notesMasterIdLst, sldIdLst, sldSz.  `sldSz` is always emitted (audit V2
/// root cause 4); IR `width_pt`/`height_pt` (points) override the 4:3
/// default via ×12700 → EMU.  Layout ids live on the slide MASTER
/// (`p:sldLayoutIdLst`), never here.
fn build_presentation_xml(
    presentation: &Presentation,
    num_slides: usize,
    _num_layouts: usize,
    num_masters: usize,
) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:presentation xmlns:p=\"{}\" xmlns:r=\"{}\">",
        NS_PPT, NS_R
    );

    // sldMasterIdLst — masters occupy presentation rels rId(num_slides+1..).
    xml.push_str("<p:sldMasterIdLst>");
    for i in 0..num_masters {
        xml.push_str(&format!(
            "<p:sldMasterId id=\"{}\" r:id=\"rId{}\"/>",
            ID_MASTER_BASE + i as u32,
            num_slides + i + 1
        ));
    }
    xml.push_str("</p:sldMasterIdLst>");

    // notesMasterIdLst — empty: the create route emits notesSlide parts for
    // IR notes (G3/P3) but no notesMaster; python-pptx reads an existing
    // notesSlide without one (the edit path wires a notesMaster rel only when
    // the package already has one — same policy here).
    xml.push_str("<p:notesMasterIdLst/>");

    // sldIdLst — slides occupy presentation rels rId1..rId(num_slides).
    xml.push_str("<p:sldIdLst>");
    for i in 0..num_slides {
        xml.push_str(&format!(
            "<p:sldId id=\"{}\" r:id=\"rId{}\"/>",
            65536 + i as u32, // slide ids must be >= 256; 65536 base is safe
            i + 1
        ));
    }
    xml.push_str("</p:sldIdLst>");

    // sldSz — audit V2 root cause 4.
    let (cx, cy) = slide_size_emu(presentation);
    xml.push_str(&format!(
        "<p:sldSz cx=\"{}\" cy=\"{}\" type=\"screen\"/>",
        cx, cy
    ));

    xml.push_str("\n</p:presentation>");
    xml.into_bytes()
}

/// Slide size in EMU: IR `width_pt`/`height_pt` (points, ×12700) when both
/// are present, else the 4:3 default (9144000 × 6858000).
fn slide_size_emu(presentation: &Presentation) -> (i64, i64) {
    match (presentation.width_pt, presentation.height_pt) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
            ((w * 12700.0).round() as i64, (h * 12700.0).round() as i64)
        }
        _ => (DEFAULT_SLIDE_CX_EMU, DEFAULT_SLIDE_CY_EMU),
    }
}

// ===========================================================================
// ppt/_rels/presentation.xml.rels
// ===========================================================================

/// Build `ppt/_rels/presentation.xml.rels`.
///
/// Root namespace is the OPC package relationships namespace (`NS_REL`) —
/// audit V2 root cause 1: the old builder used the officeDocument namespace
/// here, which is what made python-pptx crash on load.  Slides get rId1..M,
/// masters rId(M+1)..; layouts and the theme are wired from the MASTER's
/// rels, never from here (audit V2 root cause 2).
fn build_presentation_rels(num_slides: usize, num_masters: usize) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{}\">",
        NS_REL
    );

    let mut rel_id = 1;

    // Slides
    for i in 1..=num_slides {
        xml.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"slides/slide{}.xml\"/>",
            rel_id, REL_SLIDE, i
        ));
        rel_id += 1;
    }

    // Masters
    for i in 1..=num_masters {
        xml.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"slideMasters/slideMaster{}.xml\"/>",
            rel_id, REL_SLIDE_MASTER, i
        ));
        rel_id += 1;
    }

    xml.push_str("\n</Relationships>");
    xml.into_bytes()
}

/// Build `ppt/slideMasters/_rels/slideMasterN.xml.rels`: the master's
/// layouts (rId1..L) + the theme (rId(L+1)).  This is what gives the
/// layout and theme parts their incoming relationships (audit V2 root
/// cause 2 — they were orphans before).
fn build_master_rels(num_layouts: usize) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{}\">",
        NS_REL
    );

    for i in 1..=num_layouts {
        xml.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"../slideLayouts/slideLayout{}.xml\"/>",
            i, REL_SLIDE_LAYOUT, i
        ));
    }

    xml.push_str(&format!(
        "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"../theme/theme1.xml\"/>",
        num_layouts + 1,
        REL_THEME
    ));

    xml.push_str("\n</Relationships>");
    xml.into_bytes()
}

/// Build `ppt/slideLayouts/_rels/slideLayoutN.xml.rels`: the layout's
/// incoming-from side is the master's sldLayoutIdLst; the layout itself
/// references its master here.
fn build_layout_rels() -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{}\">\
         <Relationship Id=\"rId1\" Type=\"{}\" Target=\"../slideMasters/slideMaster1.xml\"/>\
         </Relationships>",
        NS_REL, REL_SLIDE_MASTER
    )
    .into_bytes()
}

/// Build `ppt/slides/_rels/slideN.xml.rels`: rId1 → the slide's layout,
/// rId2.. → embedded media (audit V2 root cause 5: image `r:embed` values
/// used to dangle because no image relationships were ever emitted), then —
/// when the IR slide carries notes (G3/P3) — the notesSlide rel (the same
/// wiring the edit path's `set_slide_notes` uses: the rel hangs off the SLIDE
/// part, never off presentation.xml).
fn build_slide_rels(media: &[MediaPart], media_ids: &[usize], notes_no: Option<usize>) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{}\">\
         <Relationship Id=\"rId1\" Type=\"{}\" Target=\"../slideLayouts/slideLayout1.xml\"/>",
        NS_REL, REL_SLIDE_LAYOUT
    );

    for (slot, media_idx) in media_ids.iter().enumerate() {
        let m = &media[*media_idx];
        xml.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"../{}\"/>",
            slot + 2,
            REL_IMAGE,
            // strip the leading "ppt/" — targets are relative to ppt/slides/
            m.uri.trim_start_matches("ppt/")
        ));
    }

    if let Some(n) = notes_no {
        xml.push_str(&format!(
            "\n<Relationship Id=\"rId{}\" Type=\"{}\" Target=\"../notesSlides/notesSlide{}.xml\"/>",
            media_ids.len() + 2,
            REL_NOTES,
            n
        ));
    }

    xml.push_str("\n</Relationships>");
    xml.into_bytes()
}

/// Build `ppt/notesSlides/_rels/notesSlideN.xml.rels`: the back-relation to
/// the owning slide (rId1).  A notesMaster rel is only emitted by the edit
/// path when the package HAS a notesMaster — the create route emits none, so
/// there is nothing to relate to (python-pptx reads notes without one).
fn build_notes_slide_back_rels(slide_no: usize) -> Vec<u8> {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"{}\">\
         <Relationship Id=\"rId1\" Type=\"{}\" Target=\"../slides/slide{}.xml\"/>\
         </Relationships>",
        NS_REL, REL_SLIDE, slide_no
    )
    .into_bytes()
}

// ===========================================================================
// ppt/slides/slideN.xml
// ===========================================================================

fn build_slide_xml(slide: &Slide, media_ids: &[usize]) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:sld xmlns:p=\"{}\" xmlns:r=\"{}\" xmlns:a=\"{}\">\n\
         <p:cSld>\n\
         <p:spTree>\n\
         <p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\n\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>",
        NS_PPT, NS_R, NS_A
    );

    // Shape ids must be unsigned integers >= 2 (1 is taken by the group
    // shape's cNvPr above); IR ElementIds are content hashes, not integers.
    // Media slot: the n-th image element WITH data owns slide rel rId(n+2)
    // (rId1 is the layout rel) — mirrors build_slide_rels ordering.
    let mut media_slot = 0usize;

    for (shape_id, elem) in (2_u32..).zip(slide.elements.iter()) {
        let media_rel = if element_has_media(elem) {
            let rid = format!("rId{}", media_slot + 2);
            media_slot += 1;
            Some(rid)
        } else {
            None
        };

        xml.push_str(&build_slide_element_xml(
            elem,
            shape_id,
            media_rel.as_deref(),
        ));
    }
    debug_assert_eq!(media_slot, media_ids.len());

    xml.push_str("\n</p:spTree>\n</p:cSld>\n</p:sld>");

    xml.into_bytes()
}

/// True when this element carries embedded image data (mirrors
/// `collect_media_parts`' selection exactly, so rId ordering stays in sync).
fn element_has_media(elem: &SlideElement) -> bool {
    matches!(
        elem.kind,
        SlideElementKind::Image | SlideElementKind::Drawing | SlideElementKind::Graphic
    ) && elem.data.is_some()
}

/// Build XML for a single slide element based on its kind.
fn build_slide_element_xml(elem: &SlideElement, shape_id: u32, media_rel: Option<&str>) -> String {
    match &elem.kind {
        SlideElementKind::Text => build_text_element(elem, shape_id),
        SlideElementKind::Shape => build_shape_element(elem, shape_id),
        SlideElementKind::Image => build_image_element(elem, shape_id, media_rel),
        SlideElementKind::Table => build_table_element(elem, shape_id),
        SlideElementKind::Drawing | SlideElementKind::Graphic => {
            build_image_element(elem, shape_id, media_rel)
        }
        _ => build_shape_element(elem, shape_id),
    }
}

/// Normalize an IR color ("#4472C4" / "4472c4") to an srgbClr hex value.
/// Returns None when the value is not a plausible hex color (the fill/line
/// is then omitted rather than emitting invalid XML).
fn normalize_srgb(color: &str) -> Option<String> {
    let v = color.trim().trim_start_matches('#');
    let ok = match v.len() {
        3 | 4 | 6 | 8 => v.chars().all(|c| c.is_ascii_hexdigit()),
        _ => false,
    };
    if ok {
        Some(v.to_ascii_uppercase())
    } else {
        None
    }
}

/// Points → EMU (1pt = 12700 EMU).  IR position/size fields are points.
fn pt_to_emu(pt: f64) -> i64 {
    (pt * 12700.0).round() as i64
}

/// Map an IR alignment string to the DrawingML `algn` attribute value.
fn align_attr(alignment: Option<&str>) -> Option<&'static str> {
    match alignment {
        Some("center") => Some("ctr"),
        Some("right") => Some("r"),
        Some("left") => Some("l"),
        _ => None,
    }
}

/// Build a run-properties element from the IR run formatting.
fn build_rpr(element: &SlideElement) -> String {
    let mut attrs = String::from("lang=\"en-US\"");
    if let Some(size) = element.font_size_pt {
        if size > 0.0 {
            // a:rPr/@sz is in hundredths of a point.
            attrs.push_str(&format!(" sz=\"{}\"", (size * 100.0).round() as i32));
        }
    }
    if element.bold == Some(true) {
        attrs.push_str(" b=\"1\"");
    }
    if element.italic == Some(true) {
        attrs.push_str(" i=\"1\"");
    }

    let mut children = String::new();
    if let Some(font) = element.font_name.as_deref() {
        if !font.is_empty() {
            // DrawingML run fonts are a:latin/a:ea/a:cs — a:rFonts is
            // WordprocessingML and invalid here.
            children.push_str(&format!("<a:latin typeface=\"{}\"/>", escape_xml(font)));
        }
    }

    format!("<a:rPr {}>{}</a:rPr>", attrs, children)
}

/// Build a text element (text box) with a proper <p:txBody>.
fn build_text_element(element: &SlideElement, shape_id: u32) -> String {
    let (x, y, w, h) = element_position(element);
    let text_content = escape_xml(element.text.as_deref().unwrap_or("Text content"));
    let rpr = build_rpr(element);
    let align = align_attr(element.alignment.as_deref());
    let ppr = match align {
        Some(a) => format!("<a:pPr algn=\"{}\"/>", a),
        None => String::new(),
    };

    format!(
        "<p:sp>\
         <p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Text {id}\"/><p:cNvSpPr txBox=\"1\"/><p:nvPr/></p:nvSpPr>\
         <p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr>\
         <p:txBody><a:bodyPr wrap=\"square\" rtlCol=\"0\" anchor=\"t\"/><a:lstStyle/>\
         <a:p>{ppr}<a:r>{rpr}<a:t>{text}</a:t></a:r></a:p></p:txBody>\
         </p:sp>",
        id = shape_id,
        x = pt_to_emu(x),
        y = pt_to_emu(y),
        w = pt_to_emu(w),
        h = pt_to_emu(h),
        ppr = ppr,
        rpr = rpr,
        text = text_content
    )
}

/// Build a shape element with configurable preset geometry.
fn build_shape_element(element: &SlideElement, shape_id: u32) -> String {
    let (x, y, w, h) = element_position(element);

    let preset = element.preset.as_deref().unwrap_or("rect");
    let text_content = escape_xml(element.text.as_deref().unwrap_or("Shape"));

    let mut sp_pr = format!(
        "<a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm>\
         <a:prstGeom prst=\"{preset}\"><a:avLst/></a:prstGeom>",
        x = pt_to_emu(x),
        y = pt_to_emu(y),
        w = pt_to_emu(w),
        h = pt_to_emu(h),
        preset = escape_xml(preset)
    );
    if let Some(fill) = element.fill_color.as_deref().and_then(normalize_srgb) {
        sp_pr.push_str(&format!(
            "<a:solidFill><a:srgbClr val=\"{}\"/></a:solidFill>",
            fill
        ));
    }
    if let Some(line) = element.line_color.as_deref().and_then(normalize_srgb) {
        sp_pr.push_str(&format!(
            "<a:ln w=\"38100\"><a:solidFill><a:srgbClr val=\"{}\"/></a:solidFill></a:ln>",
            line
        ));
    }

    format!(
        "<p:sp>\
         <p:nvSpPr><p:cNvPr id=\"{id}\" name=\"Shape {id}\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>\
         <p:spPr>{sp_pr}</p:spPr>\
         <p:txBody><a:bodyPr wrap=\"square\" rtlCol=\"0\" anchor=\"ctr\"/><a:lstStyle/>\
         <a:p><a:pPr algn=\"ctr\"/><a:r><a:rPr lang=\"en-US\"/><a:t>{text}</a:t></a:r></a:p></p:txBody>\
         </p:sp>",
        id = shape_id,
        sp_pr = sp_pr,
        text = text_content
    )
}

/// Build an image element with a proper <p:pic>.
///
/// `media_rel` is the slide-level rId of the embedded image part when the IR
/// supplied data; without data the blip is emitted empty (geometry kept, no
/// dangling r:embed — audit V2 root cause 5).
fn build_image_element(element: &SlideElement, shape_id: u32, media_rel: Option<&str>) -> String {
    let (x, y, w, h) = element_position(element);

    let blip = match media_rel {
        Some(rid) => format!("<a:blip r:embed=\"{}\"/>", rid),
        None => "<a:blip/>".to_string(),
    };

    format!(
        "<p:pic>\
         <p:nvPicPr><p:cNvPr id=\"{id}\" name=\"Picture {id}\"/><p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr>\
         <p:blipFill>{blip}<a:stretch><a:fillRect/></a:stretch></p:blipFill>\
         <p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr>\
         </p:pic>",
        id = shape_id,
        blip = blip,
        x = pt_to_emu(x),
        y = pt_to_emu(y),
        w = pt_to_emu(w),
        h = pt_to_emu(h)
    )
}

/// Build a table element: a DrawingML `a:tbl` inside a `p:graphicFrame`
/// (the old builder emitted a schema-invalid bare `p:tbl` directly in the
/// spTree).
///
/// A3 (workplan 2026-12-30): when the IR carries the table's cell grid
/// (`SlideElement.table` — filled by the engines csv/markdown-table→pptx
/// import, and by the reader for a parsed `a:tbl`), the REAL grid is
/// written: one `a:tr` per IR row, one `a:gridCol` per column, the cell
/// texts verbatim.  The `firstRow`/`bandRow` flags come from the IR
/// (defaulting to the previous hardcoded `1`/`1`).  An IR table with no
/// cell data keeps the legacy 3×2 placeholder grid with generated cell text
/// (the pre-A3 contract, unchanged).
fn build_table_element(element: &SlideElement, shape_id: u32) -> String {
    let (x, y, w, h) = element_position(element);
    let w_emu = pt_to_emu(w);
    let h_emu = pt_to_emu(h);

    let ir_rows: &[Vec<String>] = element
        .table
        .as_ref()
        .map(|t| t.rows.as_slice())
        .unwrap_or(&[]);
    let (rows, cols) = if ir_rows.is_empty() {
        (3usize, 2usize)
    } else {
        (
            ir_rows.len().max(1),
            ir_rows.iter().map(Vec::len).max().unwrap_or(1).max(1),
        )
    };
    let first_row = element
        .table
        .as_ref()
        .and_then(|t| t.first_row)
        .unwrap_or(true);
    let band_row = element
        .table
        .as_ref()
        .and_then(|t| t.band_row)
        .unwrap_or(true);
    // The W5 writer's boolean-attribute convention (`set_boolean_attr`):
    // `"1"` when set, the attribute omitted when not — `parse_on_off` reads
    // both forms on the way back.
    let mut tbl_pr_attrs = String::new();
    if first_row {
        tbl_pr_attrs.push_str(" firstRow=\"1\"");
    }
    if band_row {
        tbl_pr_attrs.push_str(" bandRow=\"1\"");
    }
    let col_w = w_emu / cols as i64;
    let row_h = h_emu / rows as i64;

    let mut rows_xml = String::new();
    if ir_rows.is_empty() {
        for r in 0..rows {
            let mut cells_xml = String::new();
            for c in 0..cols {
                let cell_text = format!("Row {} Col {}", r + 1, c + 1);
                cells_xml.push_str(&format!(
                    "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>",
                    escape_xml(&cell_text)
                ));
            }
            rows_xml.push_str(&format!("<a:tr h=\"{}\">{}</a:tr>", row_h, cells_xml));
        }
    } else {
        for row in ir_rows {
            let mut cells_xml = String::new();
            for c in 0..cols {
                let cell_text = row.get(c).map(String::as_str).unwrap_or("");
                cells_xml.push_str(&format!(
                    "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>",
                    escape_xml(cell_text)
                ));
            }
            rows_xml.push_str(&format!("<a:tr h=\"{}\">{}</a:tr>", row_h, cells_xml));
        }
    }

    let mut grid_xml = String::new();
    for _ in 0..cols {
        grid_xml.push_str(&format!("<a:gridCol w=\"{}\"/>", col_w));
    }

    format!(
        "<p:graphicFrame>\
         <p:nvGraphicFramePr><p:cNvPr id=\"{id}\" name=\"Table {id}\"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp=\"1\"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr>\
         <p:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></p:xfrm>\
         <a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/table\">\
         <a:tbl><a:tblPr{tbl_pr_attrs}/><a:tblGrid>{grid}</a:tblGrid>{rows}</a:tbl>\
         </a:graphicData></a:graphic>\
         </p:graphicFrame>",
        id = shape_id,
        x = pt_to_emu(x),
        y = pt_to_emu(y),
        w = w_emu,
        h = h_emu,
        tbl_pr_attrs = tbl_pr_attrs,
        grid = grid_xml,
        rows = rows_xml
    )
}

// ===========================================================================
// ppt/slideLayouts/slideLayoutN.xml
// ===========================================================================

fn build_layout_xml(layout: &Layout) -> Vec<u8> {
    // `type="blank"` is a valid ST_SlideLayoutType; the `name` attribute is
    // outside ECMA-376 but is what the stichos pptx reader surfaces as the
    // layout name (python-pptx ignores unknown attributes).
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:sldLayout xmlns:p=\"{}\" xmlns:r=\"{}\" xmlns:a=\"{}\" type=\"blank\" name=\"{}\" preserve=\"1\">\n\
         <p:cSld>\n\
         <p:spTree>\n\
         <p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\n\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\n\
         </p:spTree>\n\
         </p:cSld>\n\
         </p:sldLayout>",
        NS_PPT, NS_R, NS_A, escape_xml(&layout.name),
    );

    xml.into_bytes()
}

// ===========================================================================
// ppt/slideMasters/slideMasterN.xml
// ===========================================================================

/// Build a slide master.
///
/// `owns_layouts` marks the master that the package's layouts belong to
/// (master 1); only that master emits a `sldLayoutIdLst`.  The clrMap uses
/// scheme-color NAME values as ATTRIBUTES (audit V2 root cause 6: the old
/// builder emitted child elements with namespace-URI values, which is
/// schema-invalid).  Child order follows CT_SlideMaster: cSld, clrMap,
/// sldLayoutIdLst, txStyles.
fn build_master_xml(
    master: &Master,
    num_layouts: usize,
    num_masters: usize,
    owns_layouts: bool,
) -> Vec<u8> {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:sldMaster xmlns:p=\"{}\" xmlns:r=\"{}\" xmlns:a=\"{}\" name=\"{}\" preserve=\"1\">\n\
         <p:cSld>\n\
         <p:spTree>\n\
         <p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\n\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\n\
         </p:spTree>\n\
         </p:cSld>\n\
         <p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/>\n",
        NS_PPT, NS_R, NS_A, escape_xml(&master.name),
    );

    // sldLayoutIdLst — layout ids live at/above 2^31 and must not collide
    // with the master ids (ID_MASTER_BASE .. +num_masters-1).
    if owns_layouts {
        xml.push_str("<p:sldLayoutIdLst>");
        for j in 1..=num_layouts {
            xml.push_str(&format!(
                "<p:sldLayoutId id=\"{}\" r:id=\"rId{}\"/>",
                ID_MASTER_BASE + num_masters as u32 + j as u32,
                j
            ));
        }
        xml.push_str("</p:sldLayoutIdLst>\n");
    }

    // Minimal but schema-valid text styles (title/body/other).
    xml.push_str(
        "<p:txStyles>\n\
         <p:titleStyle><a:lvl1pPr algn=\"l\" defTabSz=\"914400\" rtl=\"0\" eaLnBrk=\"1\" latinLnBrk=\"0\" hangingPunct=\"1\"><a:defRPr sz=\"4400\" b=\"1\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:defRPr></a:lvl1pPr></p:titleStyle>\n\
         <p:bodyStyle><a:lvl1pPr algn=\"l\" defTabSz=\"914400\" rtl=\"0\" eaLnBrk=\"1\" latinLnBrk=\"0\" hangingPunct=\"1\"><a:defRPr sz=\"1800\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:defRPr></a:lvl1pPr></p:bodyStyle>\n\
         <p:otherStyle><a:lvl1pPr algn=\"l\" defTabSz=\"914400\" rtl=\"0\" eaLnBrk=\"1\" latinLnBrk=\"0\" hangingPunct=\"1\"><a:defRPr sz=\"1800\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/><a:ea typeface=\"\"/><a:cs typeface=\"\"/></a:defRPr></a:lvl1pPr></p:otherStyle>\n\
         </p:txStyles>\n",
    );

    xml.push_str("</p:sldMaster>");

    xml.into_bytes()
}

// ===========================================================================
// ppt/theme/theme1.xml
// ===========================================================================

fn build_theme() -> Vec<u8> {
    // Schema-clean minimal theme: sysClr uses val/lastClr (the old builder's
    // lastR/lastG/lastB/windowText attributes are not CT_SystemColor
    // members), the gradient fill carries no bogus path element, and every
    // schemeClr val is a valid ST_SchemeColorVal (the old "bg3" is not).
    let xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme">
<a:themeElements>
<a:clrScheme name="Office">
<a:dk1><a:sysClr val="windowText" lastClr="000000"/></a:dk1>
<a:lt1><a:sysClr val="window" lastClr="FFFFFF"/></a:lt1>
<a:dk2><a:srgbClr val="1F497D"/></a:dk2>
<a:lt2><a:srgbClr val="EEEED1"/></a:lt2>
<a:accent1><a:srgbClr val="4472C4"/></a:accent1>
<a:accent2><a:srgbClr val="E25840"/></a:accent2>
<a:accent3><a:srgbClr val="92D050"/></a:accent3>
<a:accent4><a:srgbClr val="393939"/></a:accent4>
<a:accent5><a:srgbClr val="00B0F0"/></a:accent5>
<a:accent6><a:srgbClr val="85BBD6"/></a:accent6>
<a:hlink><a:srgbClr val="0563C1"/></a:hlink>
<a:folHlink><a:srgbClr val="95A7CB"/></a:folHlink>
</a:clrScheme>
<a:fontScheme name="Office">
<a:majorFont><a:latin typeface="Calibri Light"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
<a:minorFont><a:latin typeface="Calibri"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
</a:fontScheme>
<a:fmtScheme name="Office">
<a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:gradFill rotWithShape="1"><a:gsLst><a:gs pos="0"><a:schemeClr val="lt1"/><a:alpha val="85000"/></a:gs><a:gs pos="50000"><a:schemeClr val="lt1"/><a:alpha val="30000"/></a:gs><a:gs pos="100000"><a:schemeClr val="lt1"/><a:alpha val="0"/></a:gs></a:gsLst><a:lin ang="10800000" scaled="1"/></a:gradFill><a:solidFill><a:schemeClr val="tx1"/></a:solidFill></a:fillStyleLst>
<a:lnStyleLst><a:ln w="9525" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill></a:ln><a:ln w="25400" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill></a:ln><a:ln w="38100" cap="flat" cmpd="sng" algn="ctr"><a:solidFill><a:schemeClr val="tx1"/></a:solidFill></a:ln></a:lnStyleLst>
<a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>
<a:bgFillStyleLst><a:solidFill><a:schemeClr val="bg1"/></a:solidFill><a:solidFill><a:schemeClr val="bg2"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
</a:fmtScheme>
</a:themeElements>
</a:theme>"#;
    xml.as_bytes().to_vec()
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn make_id(kind: &str, path: &[&str], content: &str) -> ElementId {
        let s = String::from(content);
        ElementId::derive(kind, path, &s)
    }

    fn read_zip_entry_str(archive: &mut zip::ZipArchive<Cursor<&Vec<u8>>>, name: &str) -> String {
        String::from_utf8(read_zip_entry_bytes(archive, name)).expect("Entry should be valid UTF-8")
    }

    fn read_zip_entry_bytes(
        archive: &mut zip::ZipArchive<Cursor<&Vec<u8>>>,
        name: &str,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        archive
            .by_name(name)
            .unwrap_or_else(|_| panic!("Entry '{}' should exist", name))
            .read_to_end(&mut buf)
            .unwrap_or_else(|_| panic!("Should read entry '{}'", name));
        buf
    }

    fn make_empty_presentation() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        }
    }

    fn make_presentation_with_slides() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![
                Slide {
                    id: make_id("slide", &["slide:0"], "Slide 1"),
                    elements: vec![
                        SlideElement {
                            id: make_id("elem", &["elem:0"], "title"),
                            kind: SlideElementKind::Text,
                            text: Some("Title Text".to_string()),
                            bold: Some(true),
                            italic: None,
                            font_name: Some("Calibri".to_string()),
                            font_size_pt: Some(36.0),
                            alignment: Some("left".to_string()),
                            x_pt: Some(1.0),
                            y_pt: Some(0.5),
                            width_pt: Some(8.0),
                            height_pt: Some(1.5),
                            data: None,
                            mime_type: None,
                            preset: None,
                            fill_color: None,
                            line_color: None,
                            ..Default::default()
                        },
                        SlideElement {
                            id: make_id("elem", &["elem:1"], "body"),
                            kind: SlideElementKind::Shape,
                            text: Some("Shape Content".to_string()),
                            bold: None,
                            italic: None,
                            font_name: None,
                            font_size_pt: None,
                            alignment: None,
                            x_pt: Some(1.0),
                            y_pt: Some(2.5),
                            width_pt: Some(5.0),
                            height_pt: Some(2.0),
                            data: None,
                            mime_type: None,
                            preset: Some("rect".to_string()),
                            fill_color: Some("#4472C4".to_string()),
                            line_color: Some("#333333".to_string()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                },
                Slide {
                    id: make_id("slide", &["slide:1"], "Slide 2"),
                    elements: vec![SlideElement {
                        id: make_id("elem", &["elem:2"], "image"),
                        kind: SlideElementKind::Image,
                        text: None,
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(2.0),
                        y_pt: Some(1.0),
                        width_pt: Some(4.0),
                        height_pt: Some(3.0),
                        data: None,
                        mime_type: Some("image/png".to_string()),
                        preset: None,
                        fill_color: None,
                        line_color: None,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        }
    }

    fn make_presentation_with_text_elements() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "Text Slide"),
                elements: vec![
                    SlideElement {
                        id: make_id("elem", &["elem:0"], "Title"),
                        kind: SlideElementKind::Text,
                        text: Some("Main Title".to_string()),
                        bold: Some(true),
                        italic: None,
                        font_name: Some("Calibri".to_string()),
                        font_size_pt: Some(44.0),
                        alignment: Some("center".to_string()),
                        x_pt: Some(2.0),
                        y_pt: Some(0.5),
                        width_pt: Some(7.0),
                        height_pt: Some(1.5),
                        data: None,
                        mime_type: None,
                        preset: None,
                        fill_color: None,
                        line_color: None,
                        ..Default::default()
                    },
                    SlideElement {
                        id: make_id("elem", &["elem:1"], "Content"),
                        kind: SlideElementKind::Text,
                        text: Some("Body content here".to_string()),
                        bold: None,
                        italic: Some(true),
                        font_name: Some("Calibri".to_string()),
                        font_size_pt: Some(18.0),
                        alignment: Some("left".to_string()),
                        x_pt: Some(1.0),
                        y_pt: Some(2.5),
                        width_pt: Some(8.0),
                        height_pt: Some(3.0),
                        data: None,
                        mime_type: None,
                        preset: None,
                        fill_color: None,
                        line_color: None,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        }
    }

    fn make_presentation_with_layouts_masters() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "Slide 1"),
                elements: vec![SlideElement {
                    id: make_id("elem", &["elem:0"], "test"),
                    kind: SlideElementKind::Text,
                    text: Some("Test content".to_string()),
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
                    ..Default::default()
                }],
                ..Default::default()
            }],
            layouts: vec![
                Layout {
                    id: make_id("layout", &["layout:0"], "Title Slide"),
                    name: "Title Slide".to_string(),
                    layout_type: None,
                    placeholders: vec![],
                },
                Layout {
                    id: make_id("layout", &["layout:1"], "Content"),
                    name: "Content".to_string(),
                    layout_type: None,
                    placeholders: vec![],
                },
            ],
            masters: vec![Master {
                id: make_id("master", &["master:0"], "Office Theme"),
                name: "Office Theme".to_string(),
                background_color: None,
                part_uri: None,
                layouts: vec![],
            }],
            ..Default::default()
        }
    }

    /// test_minimal_pptx_creation
    #[test]
    fn test_minimal_pptx_creation() {
        let presentation = make_empty_presentation();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx from empty presentation");
        let bytes = result.unwrap();
        assert!(!bytes.is_empty(), "Pptx bytes should not be empty");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        assert!(!archive.is_empty(), "ZIP should have entries");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert!(
            entry_names.iter().any(|n| n == "[Content_Types].xml"),
            "Should have [Content_Types].xml"
        );
        assert!(
            entry_names.iter().any(|n| n == "_rels/.rels"),
            "Should have _rels/.rels"
        );
        assert!(
            entry_names.iter().any(|n| n == "ppt/presentation.xml"),
            "Should have ppt/presentation.xml"
        );
        assert!(
            entry_names.iter().any(|n| n == "ppt/theme/theme1.xml"),
            "Should have ppt/theme/theme1.xml"
        );
        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/slideLayouts/slideLayout1.xml"),
            "Should have default layout"
        );
        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/slideMasters/slideMaster1.xml"),
            "Should have default master"
        );
    }

    /// test_pptx_with_slides
    #[test]
    fn test_pptx_with_slides() {
        let presentation = make_presentation_with_slides();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with slides");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert!(
            entry_names.iter().any(|n| n == "ppt/slides/slide1.xml"),
            "Should have slide1.xml"
        );
        assert!(
            entry_names.iter().any(|n| n == "ppt/slides/slide2.xml"),
            "Should have slide2.xml"
        );
        let pres_xml = read_zip_entry_str(&mut archive, "ppt/presentation.xml");
        assert!(pres_xml.contains("<p:sldIdLst>"), "Should have sldIdLst");
        assert!(pres_xml.contains("<p:sldId"), "Should have sldId elements");
    }

    /// test_pptx_text_element
    #[test]
    fn test_pptx_text_element() {
        let presentation = make_presentation_with_text_elements();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with text elements");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(slide_xml.contains("<p:sld"), "Should have slide element");
        assert!(
            slide_xml.contains("<p:cSld"),
            "Should have cSld (content shape list)"
        );
        assert!(
            slide_xml.contains("<p:spTree"),
            "Should have spTree (shape tree)"
        );
        // Text elements now use <p:sp> with <p:txBody>
        assert!(
            slide_xml.contains("<p:txBody"),
            "Should have txBody for text elements"
        );
        // DrawingML run fonts are a:latin — a:rFonts is WordprocessingML and
        // invalid here (test updated with the V2 rewrite).
        assert!(
            slide_xml.contains("<a:latin typeface=\"Calibri\""),
            "Should have a:latin run font for text elements"
        );
    }

    /// test_pptx_layouts_masters
    #[test]
    fn test_pptx_layouts_masters() {
        let presentation = make_presentation_with_layouts_masters();
        let result = create_minimal_pptx(&presentation);
        assert!(
            result.is_ok(),
            "Should create pptx with layouts and masters"
        );
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/slideLayouts/slideLayout1.xml"),
            "Should have layout1.xml"
        );
        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/slideLayouts/slideLayout2.xml"),
            "Should have layout2.xml"
        );
        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/slideMasters/slideMaster1.xml"),
            "Should have master1.xml"
        );
        let layout_xml = read_zip_entry_str(&mut archive, "ppt/slideLayouts/slideLayout1.xml");
        assert!(
            layout_xml.contains("Title Slide"),
            "Layout should have title slide name"
        );
        let master_xml = read_zip_entry_str(&mut archive, "ppt/slideMasters/slideMaster1.xml");
        assert!(
            master_xml.contains("Office Theme"),
            "Master should have office theme name"
        );
    }

    /// test_pptx_roundtrip
    #[test]
    fn test_pptx_roundtrip() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let pres_xml = read_zip_entry_str(&mut archive, "ppt/presentation.xml");
        assert!(
            pres_xml.contains("<?xml version=\"1.0\""),
            "Should have XML declaration"
        );
        assert!(
            pres_xml
                .contains("xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\""),
            "Should have PPT namespace"
        );
        assert!(pres_xml.contains("<p:sldIdLst>"), "Should have sldIdLst");
        // sldLayoutIdLst lives on the slide MASTER, never in presentation.xml
        // (test updated with the V2 rewrite).
        assert!(
            !pres_xml.contains("<p:sldLayoutIdLst>"),
            "presentation.xml must not carry sldLayoutIdLst"
        );
        assert!(
            pres_xml.contains("<p:sldMasterIdLst>"),
            "Should have master list"
        );
        // sldSz is always emitted (audit V2 root cause 4).
        assert!(
            pres_xml.contains("<p:sldSz"),
            "Should have sldSz (slide size)"
        );
        let master_xml = read_zip_entry_str(&mut archive, "ppt/slideMasters/slideMaster1.xml");
        assert!(
            master_xml.contains("<p:sldLayoutIdLst>"),
            "Master should carry the layout list"
        );
        let rels_xml = read_zip_entry_str(&mut archive, "ppt/_rels/presentation.xml.rels");
        assert!(
            rels_xml.contains("<Relationship"),
            "Should have relationships"
        );
        assert!(rels_xml.contains("slide"), "Should reference slides");
    }

    /// test_pptx_with_shapes
    #[test]
    fn test_pptx_with_shapes() {
        let presentation = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "Shapes"),
                elements: vec![
                    SlideElement {
                        id: make_id("elem", &["elem:0"], "rect"),
                        kind: SlideElementKind::Shape,
                        text: Some("Rectangle".to_string()),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(1.0),
                        y_pt: Some(1.0),
                        width_pt: Some(4.0),
                        height_pt: Some(2.0),
                        data: None,
                        mime_type: None,
                        preset: Some("rect".to_string()),
                        fill_color: Some("#4472C4".to_string()),
                        line_color: Some("#333333".to_string()),
                        ..Default::default()
                    },
                    SlideElement {
                        id: make_id("elem", &["elem:1"], "circle"),
                        kind: SlideElementKind::Shape,
                        text: Some("Ellipse".to_string()),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(6.0),
                        y_pt: Some(1.0),
                        width_pt: Some(3.0),
                        height_pt: Some(2.0),
                        data: None,
                        mime_type: None,
                        preset: Some("ellipse".to_string()),
                        fill_color: Some("#E25840".to_string()),
                        line_color: Some("#666666".to_string()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with shapes");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(slide_xml.contains("<p:sp>"), "Should have shape elements");
        assert!(
            slide_xml.contains("<p:nvSpPr"),
            "Should have non-visual shape properties"
        );
        assert!(slide_xml.contains("<p:txBody>"), "Should have text body");
        assert!(
            slide_xml.contains("<a:prstGeom prst=\"rect\""),
            "Should have rect geometry"
        );
        assert!(
            slide_xml.contains("<a:prstGeom prst=\"ellipse\""),
            "Should have ellipse geometry"
        );
    }

    /// test_pptx_with_images
    #[test]
    fn test_pptx_with_images() {
        let presentation = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "Images"),
                elements: vec![
                    SlideElement {
                        id: make_id("elem", &["elem:0"], "logo"),
                        kind: SlideElementKind::Image,
                        text: None,
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(1.0),
                        y_pt: Some(1.0),
                        width_pt: Some(3.0),
                        height_pt: Some(2.0),
                        data: None,
                        mime_type: Some("image/png".to_string()),
                        preset: None,
                        fill_color: None,
                        line_color: None,
                        ..Default::default()
                    },
                    SlideElement {
                        id: make_id("elem", &["elem:1"], "photo"),
                        kind: SlideElementKind::Drawing,
                        text: None,
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(5.0),
                        y_pt: Some(1.0),
                        width_pt: Some(4.0),
                        height_pt: Some(3.0),
                        data: None,
                        mime_type: Some("image/jpeg".to_string()),
                        preset: None,
                        fill_color: None,
                        line_color: None,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with images");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("<p:pic>"),
            "Should have picture elements"
        );
        assert!(
            slide_xml.contains("<p:nvPicPr>"),
            "Should have non-visual picture properties"
        );
        // No data in the IR → no media parts and no dangling r:embed
        // (audit V2 root cause 5; test updated with the V2 rewrite).
        assert!(
            !slide_xml.contains("r:embed"),
            "Data-less images must not emit dangling r:embed"
        );
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert!(
            !entry_names.iter().any(|n| n.starts_with("ppt/media/")),
            "Data-less images must not emit media parts"
        );
    }

    /// test_pptx_with_table
    #[test]
    fn test_pptx_with_table() {
        let presentation = Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "Tables"),
                elements: vec![SlideElement {
                    id: make_id("elem", &["elem:0"], "data"),
                    kind: SlideElementKind::Table,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: Some(1.0),
                    y_pt: Some(1.0),
                    width_pt: Some(6.0),
                    height_pt: Some(3.0),
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            layouts: vec![],
            masters: vec![],
            ..Default::default()
        };
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with table");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        // Tables are a:tbl inside a p:graphicFrame — a bare p:tbl in the
        // spTree is schema-invalid (test updated with the V2 rewrite).
        assert!(
            slide_xml.contains("<p:graphicFrame>"),
            "Should have graphicFrame for table element"
        );
        assert!(slide_xml.contains("<a:tbl>"), "Should have table element");
    }

    /// test_escape_xml
    #[test]
    fn test_escape_xml() {
        assert_eq!(escape_xml("a&b"), "a&amp;b");
        assert_eq!(escape_xml("a<b"), "a&lt;b");
        assert_eq!(escape_xml("a>b"), "a&gt;b");
        assert_eq!(escape_xml("a\"b"), "a&quot;b");
        assert_eq!(escape_xml("a'b"), "a&apos;b");
    }

    /// test_content_types
    #[test]
    fn test_content_types() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let ct_xml = read_zip_entry_str(&mut archive, "[Content_Types].xml");
        assert!(
            ct_xml.contains("presentationml"),
            "Should have presentation content type"
        );
        assert!(ct_xml.contains("slide"), "Should have slide content type");
    }

    /// test_theme
    #[test]
    fn test_theme() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let theme_xml = read_zip_entry_str(&mut archive, "ppt/theme/theme1.xml");
        assert!(
            theme_xml.contains("Office Theme"),
            "Should have Office Theme"
        );
        assert!(theme_xml.contains("clrScheme"), "Should have color scheme");
        assert!(theme_xml.contains("fontScheme"), "Should have font scheme");
    }

    /// test_pptx_text_element_with_content
    #[test]
    fn test_pptx_text_element_with_content() {
        let presentation = make_presentation_with_text_content();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with text content");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("Title text"),
            "Should contain title text content"
        );
        assert!(
            slide_xml.contains("<a:t>"),
            "Should contain <a:t> text element"
        );
        assert!(
            !slide_xml.contains("text-0"),
            "Should not contain placeholder name"
        );
    }

    /// test_pptx_image_element_with_data
    #[test]
    fn test_pptx_image_element_with_data() {
        let presentation = make_presentation_with_images();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with images");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("<p:pic>"),
            "Should contain <p:pic> element"
        );
        assert!(slide_xml.contains("<a:blip"), "Should contain blip element");
        // r:embed must resolve through the slide's own .rels (audit V2 root
        // cause 5 — the old builder emitted dangling r:embed values).
        assert!(
            slide_xml.contains("r:embed=\"rId2\""),
            "First image should reference rId2"
        );
        let slide_rels = read_zip_entry_str(&mut archive, "ppt/slides/_rels/slide1.xml.rels");
        assert!(
            slide_rels.contains("Target=\"../media/image1.png\""),
            "Slide rels should point at the media part"
        );
        assert!(
            slide_rels.contains("/relationships/image"),
            "Slide rels should use the image relationship type"
        );
        // The media part itself must exist with the IR bytes (PNG magic).
        let media = read_zip_entry_bytes(&mut archive, "ppt/media/image1.png");
        assert_eq!(
            media,
            vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
            "Media part should carry the IR image bytes"
        );
    }

    /// test_pptx_table_with_cells
    #[test]
    fn test_pptx_table_with_cells() {
        let presentation = make_presentation_with_table();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with table");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        // DrawingML table elements (a:tbl/a:tr/a:tc) inside p:graphicFrame —
        // test updated with the V2 rewrite (the old builder emitted invalid
        // p:tbl/p:tr/p:tc directly in the spTree).
        assert!(
            slide_xml.contains("<a:tbl>"),
            "Should contain <a:tbl> element"
        );
        assert!(
            slide_xml.contains("<a:tr h="),
            "Should contain <a:tr> row element"
        );
        assert!(
            slide_xml.contains("<a:tc>"),
            "Should contain <a:tc> cell element"
        );
        assert!(
            !slide_xml.contains("rowRef"),
            "Should not contain placeholder rowRef"
        );
    }

    /// A3 (workplan 2026-12-30): a Table element whose IR carries the cell
    /// grid (`SlideElement.table` — the engines csv/markdown-table→pptx
    /// import feeds it; the reader also fills it from a parsed `a:tbl`)
    /// writes the REAL grid: the parsed rows/cells, never the placeholder
    /// grid, never zero rows.
    #[test]
    fn test_pptx_table_with_ir_cell_data() {
        let mut presentation = make_presentation_with_table();
        let grid = vec![
            vec!["name".to_string(), "score".to_string()],
            vec!["alice".to_string(), "42".to_string()],
            vec!["bob".to_string(), "17".to_string()],
        ];
        presentation.slides[0].elements[0].table = Some(PptxTable {
            col_widths_pt: Vec::new(),
            style_id: None,
            first_row: Some(true),
            band_row: Some(true),
            rows: grid,
            cell_paragraphs: Vec::new(),
        });
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("<p:graphicFrame>"),
            "table stays inside a graphicFrame: {slide_xml}"
        );
        assert_eq!(
            slide_xml.matches("<a:tr h=").count(),
            3,
            "one row per IR row: {slide_xml}"
        );
        assert_eq!(
            slide_xml.matches("<a:gridCol ").count(),
            2,
            "one gridCol per column: {slide_xml}"
        );
        for cell in ["name", "score", "alice", "42", "bob", "17"] {
            assert!(
                slide_xml.contains(&format!("<a:t>{cell}</a:t>")),
                "cell text {cell:?} missing: {slide_xml}"
            );
        }
        assert!(
            !slide_xml.contains("Row 1 Col 1"),
            "the placeholder grid must not leak into a data-carrying table: {slide_xml}"
        );
        assert!(
            slide_xml.contains("<a:tblPr firstRow=\"1\" bandRow=\"1\"/>"),
            "the IR first_row/band_row flags are honored (the W5 writer's \"1\" convention): {slide_xml}"
        );
    }

    /// test_pptx_shape_with_preset
    #[test]
    fn test_pptx_shape_with_preset() {
        let presentation = make_presentation_with_shapes();
        let result = create_minimal_pptx(&presentation);
        assert!(result.is_ok(), "Should create pptx with shapes");
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("<a:prstGeom"),
            "Should contain <a:prstGeom>"
        );
        assert!(
            slide_xml.contains("<a:solidFill"),
            "Should contain <a:solidFill>"
        );
    }

    /// test_pptx_with_positions
    #[test]
    fn test_pptx_with_positions() {
        let presentation = make_presentation_with_text_content();
        let result = create_minimal_pptx(&presentation);
        assert!(
            result.is_ok(),
            "Should create pptx with positioned elements"
        );
        let bytes = result.unwrap();
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        assert!(
            slide_xml.contains("<a:off"),
            "Should contain <a:off> element"
        );
    }

    fn make_presentation_with_text_content() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "slide0"),
                elements: vec![SlideElement {
                    id: make_id("elem", &["elem:0"], "title"),
                    kind: SlideElementKind::Text,
                    text: Some("Title text".to_string()),
                    bold: Some(true),
                    italic: None,
                    font_name: Some("Calibri".to_string()),
                    font_size_pt: Some(24.0),
                    alignment: None,
                    x_pt: Some(0.5),
                    y_pt: Some(0.5),
                    width_pt: Some(8.0),
                    height_pt: Some(1.0),
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            layouts: vec![Layout {
                id: make_id("layout", &["layout:0"], "default"),
                name: "Default".to_string(),
                layout_type: Some("blank".to_string()),
                placeholders: vec![],
            }],
            masters: vec![Master {
                id: make_id("master", &["master:0"], "default"),
                name: "Default".to_string(),
                background_color: None,
                part_uri: None,
                layouts: vec![],
            }],
            ..Default::default()
        }
    }

    fn make_presentation_with_images() -> Presentation {
        let img_data = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "slide0"),
                elements: vec![SlideElement {
                    id: make_id("elem", &["elem:0"], "image0"),
                    kind: SlideElementKind::Image,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: Some(1.0),
                    y_pt: Some(1.0),
                    width_pt: Some(4.0),
                    height_pt: Some(3.0),
                    data: Some(img_data),
                    mime_type: Some("image/png".to_string()),
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            layouts: vec![Layout {
                id: make_id("layout", &["layout:0"], "default"),
                name: "Default".to_string(),
                layout_type: Some("blank".to_string()),
                placeholders: vec![],
            }],
            masters: vec![Master {
                id: make_id("master", &["master:0"], "default"),
                name: "Default".to_string(),
                background_color: None,
                part_uri: None,
                layouts: vec![],
            }],
            ..Default::default()
        }
    }

    fn make_presentation_with_table() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "slide0"),
                elements: vec![SlideElement {
                    id: make_id("elem", &["elem:0"], "table0"),
                    kind: SlideElementKind::Table,
                    text: None,
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    alignment: None,
                    x_pt: Some(0.5),
                    y_pt: Some(1.0),
                    width_pt: Some(9.0),
                    height_pt: Some(4.0),
                    data: None,
                    mime_type: None,
                    preset: None,
                    fill_color: None,
                    line_color: None,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            layouts: vec![Layout {
                id: make_id("layout", &["layout:0"], "default"),
                name: "Default".to_string(),
                layout_type: Some("blank".to_string()),
                placeholders: vec![],
            }],
            masters: vec![Master {
                id: make_id("master", &["master:0"], "default"),
                name: "Default".to_string(),
                background_color: None,
                part_uri: None,
                layouts: vec![],
            }],
            ..Default::default()
        }
    }

    fn make_presentation_with_shapes() -> Presentation {
        Presentation {
            ir_version: IR_VERSION.to_string(),
            ir_version_migration: None,
            slides: vec![Slide {
                id: make_id("slide", &["slide:0"], "slide0"),
                elements: vec![
                    SlideElement {
                        id: make_id("elem", &["elem:0"], "rect0"),
                        kind: SlideElementKind::Shape,
                        text: Some("Button".to_string()),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(1.0),
                        y_pt: Some(2.0),
                        width_pt: Some(2.0),
                        height_pt: Some(0.8),
                        data: None,
                        mime_type: None,
                        preset: Some("rect".to_string()),
                        fill_color: Some("#4472C4".to_string()),
                        line_color: Some("#333333".to_string()),
                        ..Default::default()
                    },
                    SlideElement {
                        id: make_id("elem", &["elem:1"], "ellipse0"),
                        kind: SlideElementKind::Shape,
                        text: None,
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        alignment: None,
                        x_pt: Some(4.0),
                        y_pt: Some(2.0),
                        width_pt: Some(2.0),
                        height_pt: Some(1.5),
                        data: None,
                        mime_type: None,
                        preset: Some("ellipse".to_string()),
                        fill_color: Some("#E25840".to_string()),
                        line_color: None,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            layouts: vec![Layout {
                id: make_id("layout", &["layout:0"], "default"),
                name: "Default".to_string(),
                layout_type: Some("blank".to_string()),
                placeholders: vec![],
            }],
            masters: vec![Master {
                id: make_id("master", &["master:0"], "default"),
                name: "Default".to_string(),
                background_color: None,
                part_uri: None,
                layouts: vec![],
            }],
            ..Default::default()
        }
    }

    // ===========================================================================
    // V2 acceptance tests (audit V2 / alignment-audit-2026-12-13 §2)
    // ===========================================================================

    /// Root cause 1: every `.rels` file must use the OPC package relationships
    /// root namespace — the officeDocument namespace as root is what made
    /// python-pptx crash with the `relationship_lst` AttributeError.
    #[test]
    fn test_package_rels_root_namespace() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        let rels_entries: Vec<String> = entry_names
            .iter()
            .filter(|n| n.ends_with(".rels"))
            .cloned()
            .collect();
        assert!(!rels_entries.is_empty(), "Package should have .rels files");
        for name in &rels_entries {
            let xml = read_zip_entry_str(&mut archive, name);
            assert!(
                xml.contains(&format!("<Relationships xmlns=\"{}\"", NS_REL)),
                "{} must use the OPC package relationships root namespace",
                name
            );
            assert!(
                !xml.contains(&format!("<Relationships xmlns=\"{}\"", NS_R)),
                "{} must not use the officeDocument namespace as root",
                name
            );
        }
    }

    /// Root cause 4: `sldSz` is always emitted.  Default is 4:3 (10in × 7.5in);
    /// IR `width_pt`/`height_pt` (points) override it via ×12700 → EMU.
    #[test]
    fn test_sld_sz_default_and_ir() {
        let presentation = make_empty_presentation();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let pres_xml = read_zip_entry_str(&mut archive, "ppt/presentation.xml");
        assert!(
            pres_xml.contains(&format!(
                "<p:sldSz cx=\"{}\" cy=\"{}\" type=\"screen\"/>",
                DEFAULT_SLIDE_CX_EMU, DEFAULT_SLIDE_CY_EMU
            )),
            "Default slide size should be 4:3 9144000×6858000 EMU"
        );

        // IR size in points → EMU (×12700).  10in = 720pt, 7.5in = 540pt.
        let mut pres = make_empty_presentation();
        pres.width_pt = Some(720.0);
        pres.height_pt = Some(540.0);
        let bytes = create_minimal_pptx(&pres).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let pres_xml = read_zip_entry_str(&mut archive, "ppt/presentation.xml");
        assert!(
            pres_xml.contains("<p:sldSz cx=\"9144000\" cy=\"6858000\""),
            "IR 720×540pt should map to 9144000×6858000 EMU"
        );
    }

    /// Root cause 6: `clrMap` uses scheme-color NAME values as ATTRIBUTES —
    /// not child elements with namespace-URI values (schema-invalid).
    #[test]
    fn test_clr_map_scheme_color_attributes() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let master_xml = read_zip_entry_str(&mut archive, "ppt/slideMasters/slideMaster1.xml");
        assert!(
            master_xml.contains("<p:clrMap "),
            "Master should have a clrMap element"
        );
        for attr in [
            "bg1=\"lt1\"",
            "tx1=\"dk1\"",
            "bg2=\"lt2\"",
            "tx2=\"dk2\"",
            "accent1=\"accent1\"",
            "accent6=\"accent6\"",
            "hlink=\"hlink\"",
            "folHlink=\"folHlink\"",
        ] {
            assert!(
                master_xml.contains(attr),
                "clrMap should carry {} as an attribute",
                attr
            );
        }
        // The old builder emitted child elements with namespace-URI values —
        // assert those are gone.
        assert!(
            !master_xml.contains("<a:bg1>"),
            "clrMap must not use child elements"
        );
    }

    /// Shape ids must be unsigned integers (≥ 2), not the IR's string ElementIds.
    #[test]
    fn test_shape_ids_are_integers() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        // The group shape owns id 1; slide elements start at 2.
        assert!(
            slide_xml.contains("<p:cNvPr id=\"1\""),
            "Group shape should own id 1"
        );
        assert!(
            slide_xml.contains("<p:cNvPr id=\"2\""),
            "First slide element should own id 2"
        );
        // No string ids leak into cNvPr (the old builder used id.as_str()).
        assert!(
            !slide_xml.contains("cNvPr id=\"id-"),
            "cNvPr ids must be integers, not IR string ids"
        );
    }

    /// IR positions are POINTS → EMU via ×12700 (the old builder multiplied by
    /// 914400, i.e. treated points as inches).
    #[test]
    fn test_geometry_emu_conversion() {
        let mut pres = make_empty_presentation();
        pres.slides = vec![Slide {
            id: make_id("slide", &["slide:0"], "geom"),
            elements: vec![SlideElement {
                id: make_id("elem", &["elem:0"], "box"),
                kind: SlideElementKind::Shape,
                text: Some("Box".to_string()),
                x_pt: Some(1.0),
                y_pt: Some(2.0),
                width_pt: Some(3.0),
                height_pt: Some(4.0),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let bytes = create_minimal_pptx(&pres).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        // 1pt = 12700 EMU → (1,2) offset, (3,4) extent in points.
        assert!(
            slide_xml.contains("<a:off x=\"12700\" y=\"25400\"/>"),
            "1×2pt should map to 12700×25400 EMU"
        );
        assert!(
            slide_xml.contains("<a:ext cx=\"38100\" cy=\"50800\"/>"),
            "3×4pt should map to 38100×50800 EMU"
        );
    }

    /// A8/V9 create→read consistency: the create path emits IR points ×12700
    /// → EMU, and the fixed reader divides EMU by 12700 back into points — so
    /// a shape created at x_pt=36.0 (0.5 in) reads back as ≈36.0 pt, not 0.5.
    #[test]
    fn test_create_geometry_reads_back_as_points() {
        let mut pres = make_empty_presentation();
        pres.slides = vec![Slide {
            id: make_id("slide", &["slide:0"], "rt-geom"),
            elements: vec![SlideElement {
                id: make_id("elem", &["elem:0"], "box"),
                kind: SlideElementKind::Shape,
                text: Some("Box".to_string()),
                x_pt: Some(36.0),
                y_pt: Some(18.0),
                width_pt: Some(288.0),
                height_pt: Some(54.0),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let bytes = create_minimal_pptx(&pres).expect("Should create pptx");
        let package = crate::opc::parse_opc(&bytes).expect("Should parse OPC");
        let result = crate::pptx::read_pptx(&package).expect("Should read pptx");
        let ir: Presentation = serde_json::from_slice(&result.ir).expect("IR should deserialize");
        let elem = &ir.slides[0].elements[0];
        let tol = 1e-6;
        for (field, got, want) in [
            ("x_pt", elem.x_pt, 36.0_f64),
            ("y_pt", elem.y_pt, 18.0),
            ("width_pt", elem.width_pt, 288.0),
            ("height_pt", elem.height_pt, 54.0),
        ] {
            assert!(
                (got.unwrap_or(f64::NAN) - want).abs() < tol,
                "created {} should read back as {} pt (create ×12700 / reader /12700), got {:?}",
                field,
                want,
                got
            );
        }
    }

    /// Run font sizes are written as `a:rPr/@sz` in hundredths-of-a-point.
    #[test]
    fn test_run_font_size_hundredths() {
        let mut pres = make_empty_presentation();
        pres.slides = vec![Slide {
            id: make_id("slide", &["slide:0"], "font"),
            elements: vec![SlideElement {
                id: make_id("elem", &["elem:0"], "t"),
                kind: SlideElementKind::Text,
                text: Some("Text".to_string()),
                font_size_pt: Some(24.0),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let bytes = create_minimal_pptx(&pres).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let slide_xml = read_zip_entry_str(&mut archive, "ppt/slides/slide1.xml");
        // 24pt → sz="2400" (hundredths).
        assert!(
            slide_xml.contains("sz=\"2400\""),
            "24pt should map to a:rPr/@sz=2400"
        );
        // The old builder emitted an invalid <a:sz val> child element.
        assert!(
            !slide_xml.contains("<a:sz "),
            "a:rPr must use the @sz attribute, not an a:sz child"
        );
    }

    /// Acceptance: the created package must be clean under the repo's own
    /// structural validator (the gate that caught V2: 3× OOX-E-023 orphans +
    /// 2× OOX-W-027 missing overrides).
    #[test]
    fn test_validate_package_clean() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let diags = crate::opc_validate::validate_package_bytes(&bytes);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| matches!(d.severity, gp_core::diagnostics::Severity::Error))
            .collect();
        assert!(
            errors.is_empty(),
            "Created pptx should have no structural errors, got: {:?}",
            errors
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        let warnings: Vec<_> = diags
            .iter()
            .filter(|d| matches!(d.severity, gp_core::diagnostics::Severity::Warning))
            .collect();
        assert!(
            warnings.is_empty(),
            "Created pptx should have no warnings, got: {:?}",
            warnings
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    /// Acceptance: the created package must round-trip through the repo's own
    /// reader (parse_opc + read_pptx) — the python-pptx load path equivalent.
    #[test]
    fn test_roundtrip_parse_opc_read_pptx() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let package = crate::opc::parse_opc(&bytes).expect("Should parse OPC");
        let result = crate::pptx::read_pptx(&package).expect("Should read pptx");
        // Only the informational OOX-R200 summary is expected.
        let problems: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| !matches!(d.severity, gp_core::diagnostics::Severity::Info))
            .collect();
        assert!(
            problems.is_empty(),
            "Round-trip should produce no errors/warnings, got: {:?}",
            problems
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        // The IR bytes deserialize back to a Presentation with the right slide count.
        let ir: gp_core::ir::Presentation =
            serde_json::from_slice(&result.ir).expect("IR should deserialize");
        assert_eq!(ir.slides.len(), 2, "Round-trip should preserve slide count");
    }

    /// Root cause 5: every `r:id`/`r:embed` in a part must resolve through that
    /// part's own `.rels` — no dangling relationship references.
    #[test]
    fn test_no_dangling_rids() {
        // Use the data-bearing image presentation so the slide actually
        // carries an r:embed reference that must resolve through its .rels.
        let presentation = make_presentation_with_images();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();

        for name in &entry_names {
            if !name.ends_with(".xml") || name == "[Content_Types].xml" {
                continue;
            }
            let xml = read_zip_entry_str(&mut archive, name);

            // The rels file for this part (if any).
            let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
            let rels_name = if dir.is_empty() {
                format!("_rels/{}.rels", file)
            } else {
                format!("{}/_rels/{}.rels", dir, file)
            };

            // Collect r:id / r:embed references in this part.
            let mut refs: Vec<String> = Vec::new();
            for prefix in ["r:id=\"", "r:embed=\""] {
                let mut search = xml.as_str();
                while let Some(pos) = search.find(prefix) {
                    let after = &search[pos + prefix.len()..];
                    if let Some(end) = after.find('"') {
                        refs.push(after[..end].to_string());
                    }
                    search = &search[pos + prefix.len()..];
                }
            }

            if refs.is_empty() {
                continue;
            }

            // This part references relationships, so it must have a .rels file.
            assert!(
                entry_names.contains(&rels_name),
                "{} references r: ids but has no {} ",
                name,
                rels_name
            );
            let rels_xml = read_zip_entry_str(&mut archive, &rels_name);
            for rid in &refs {
                assert!(
                    rels_xml.contains(&format!("Id=\"{}\"", rid)),
                    "{} references {} which is not in {}",
                    name,
                    rid,
                    rels_name
                );
            }
        }
    }

    /// Root cause 3: every part in the package must be covered by a Default or
    /// Override in [Content_Types].xml (the old builder omitted overrides for
    /// layouts/masters/theme → OOX-W-027 fallback warnings).
    #[test]
    fn test_every_part_has_content_type() {
        let presentation = make_presentation_with_slides();
        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let ct_xml = read_zip_entry_str(&mut archive, "[Content_Types].xml");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();

        for name in &entry_names {
            if name == "[Content_Types].xml" {
                continue;
            }
            // .rels parts are covered by the rels Default extension.
            if name.ends_with(".rels") {
                assert!(
                    ct_xml.contains("Extension=\"rels\""),
                    "rels Default should be present"
                );
                continue;
            }
            // Every other part needs an explicit Override.
            assert!(
                ct_xml.contains(&format!("PartName=\"/{}\"", name)),
                "{} should have an explicit Content_Types Override",
                name
            );
        }
    }

    // =======================================================================
    // G3/P3: IR slide notes on create
    // =======================================================================

    /// A slide whose IR `notes` is non-empty must get a notesSlide part with
    /// the SAME encoding the edit path's `set_slide_notes` synthesizes, the
    /// slide rels must carry the notesSlide relationship (never a
    /// presentation.xml rel), the notes part must back-relate its slide, and
    /// [Content_Types].xml must Override the new part.
    #[test]
    fn test_pptx_notes_emitted_on_create() {
        let mut presentation = make_presentation_with_slides();
        presentation.slides[0].notes = Some("Speaker notes one".to_string());
        // slide 2 keeps notes: None.

        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();

        assert!(
            entry_names
                .iter()
                .any(|n| n == "ppt/notesSlides/notesSlide1.xml"),
            "notes-bearing slide must emit a notesSlide part"
        );
        assert!(
            !entry_names
                .iter()
                .any(|n| n.starts_with("ppt/notesSlides/notesSlide2")),
            "notes-less slide must not emit a notesSlide part"
        );

        // The notes part carries the text in a body placeholder — the same
        // bytes the edit path synthesizes (python-pptx resolves the notes
        // text frame through `ph type="body"`).
        let notes_xml = read_zip_entry_str(&mut archive, "ppt/notesSlides/notesSlide1.xml");
        assert!(notes_xml.contains("<p:notes"), "notesSlide root element");
        assert!(
            notes_xml.contains("Speaker notes one"),
            "notes text must be emitted"
        );
        assert!(
            notes_xml.contains("<p:ph") && notes_xml.contains("type=\"body\""),
            "notes body placeholder must be present (attribute order is alphabetical — idx before type)"
        );

        // The SLIDE part's rels carry the notesSlide relationship.
        let slide_rels = read_zip_entry_str(&mut archive, "ppt/slides/_rels/slide1.xml.rels");
        assert!(
            slide_rels.contains("relationships/notesSlide"),
            "slide1 rels must carry the notesSlide relationship: {slide_rels}"
        );
        assert!(
            slide_rels.contains("Target=\"../notesSlides/notesSlide1.xml\""),
            "slide1 rels must target the notesSlide part"
        );
        let slide2_rels = read_zip_entry_str(&mut archive, "ppt/slides/_rels/slide2.xml.rels");
        assert!(
            !slide2_rels.contains("notesSlide"),
            "notes-less slide rels must not carry a notesSlide relationship"
        );

        // The notes part back-relates its slide.
        let notes_rels =
            read_zip_entry_str(&mut archive, "ppt/notesSlides/_rels/notesSlide1.xml.rels");
        assert!(
            notes_rels.contains("Target=\"../slides/slide1.xml\""),
            "notesSlide rels must back-relate the owning slide: {notes_rels}"
        );

        // Content types: explicit Override for the notes part.
        let ct_xml = read_zip_entry_str(&mut archive, "[Content_Types].xml");
        assert!(
            ct_xml.contains("PartName=\"/ppt/notesSlides/notesSlide1.xml\""),
            "notesSlide part needs a Content_Types Override"
        );
        assert!(
            ct_xml.contains("presentationml.notesSlide+xml"),
            "notesSlide content type must be the notesSlide CT"
        );

        // The package must still validate cleanly (no orphans, every rel
        // resolves, every part covered).
        let diags = crate::opc_validate::validate_package_bytes(&bytes);
        let problems: Vec<_> = diags
            .iter()
            .filter(|d| !matches!(d.severity, gp_core::diagnostics::Severity::Info))
            .collect();
        assert!(
            problems.is_empty(),
            "created deck with notes must validate cleanly, got: {:?}",
            problems
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    /// Empty notes emit nothing (the reader maps an empty notes text back to
    /// `None`, so skipping keeps the create→read round-trip exact).
    #[test]
    fn test_pptx_empty_notes_emit_nothing() {
        let mut presentation = make_presentation_with_slides();
        presentation.slides[0].notes = Some(String::new());

        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let cursor = Cursor::new(&bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("Should be valid ZIP");
        let entry_names: Vec<String> = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|e| e.name().to_string()))
            .collect();
        assert!(
            !entry_names
                .iter()
                .any(|n| n.starts_with("ppt/notesSlides/")),
            "empty notes must not emit notesSlide parts"
        );
        let slide_rels = read_zip_entry_str(&mut archive, "ppt/slides/_rels/slide1.xml.rels");
        assert!(
            !slide_rels.contains("notesSlide"),
            "empty notes must not emit a notesSlide relationship"
        );
    }

    /// IR notes round-trip through the repo's own reader.  NOTE: the reader
    /// joins `<a:t>` runs with SPACES (pre-existing `extract_text_recursive`
    /// behavior, identical for edit-path notes), so only single-line notes
    /// round-trip exactly here; multi-line notes are verified through
    /// python-pptx (which joins paragraphs with '\n') in the pyoracle probes.
    #[test]
    fn test_pptx_notes_roundtrip_through_reader() {
        let mut presentation = make_presentation_with_slides();
        presentation.slides[0].notes = Some("speaker remarks".to_string());

        let bytes = create_minimal_pptx(&presentation).expect("Should create pptx");
        let package = crate::opc::parse_opc(&bytes).expect("Should parse OPC");
        let result = crate::pptx::read_pptx(&package).expect("Should read pptx");
        let ir: gp_core::ir::Presentation =
            serde_json::from_slice(&result.ir).expect("IR should deserialize");
        assert_eq!(
            ir.slides[0].notes.as_deref(),
            Some("speaker remarks"),
            "IR notes must survive create→read"
        );
        assert_eq!(
            ir.slides[1].notes, None,
            "notes-less slide must read back as None"
        );
    }
}
