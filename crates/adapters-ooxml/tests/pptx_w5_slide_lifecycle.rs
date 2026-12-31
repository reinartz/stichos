// SPDX-License-Identifier: MIT OR Apache-2.0
//! W5 slide-lifecycle tests: PptxAddSlide / PptxDeleteSlide /
//! PptxDuplicateSlide / PptxMoveSlide — package-level surgery (sldIdLst,
//! OPC rels, part add/remove, [Content_Types].xml overrides) plus the
//! delete cascade (notesSlide, unreferenced media) and its batch-composition
//! interactions (SetSlideNotes / InsertPicture queued in the same batch).
//!
//! Failure modes guarded against: ops reporting success while sldIdLst stayed
//! untouched; dangling rels / orphan parts after deletion; media deleted while
//! a remaining part (or a same-batch duplicate copy) still references it;
//! notesSlide parts surviving a slide deletion; sldId values below the ECMA
//! §19.2.1.14 floor of 256; silent clamping of out-of-range move positions;
//! zero-slide packages (OOX-E-025) produced by deleting the last slide.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::Presentation;
use gp_core::patch::PatchOp;

// ---------------------------------------------------------------------------
// Namespace / content-type constants
// ---------------------------------------------------------------------------

const NS_P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const NS_RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const NS_CT: &str = "http://schemas.openxmlformats.org/package/2006/content-types";

const CT_PRES: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
const CT_SLIDE: &str = "application/vnd.openxmlformats-officedocument.presentationml.slide+xml";
const CT_LAYOUT: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml";
const CT_MASTER: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml";
const CT_NOTES: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml";
const CT_RELS: &str = "application/vnd.openxmlformats-package.relationships+xml";

const PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

fn build_zip(uri_map: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (uri, data) in uri_map {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

fn zip_parts(data: &[u8]) -> BTreeMap<String, Vec<u8>> {
    let mut zf = zip::ZipArchive::new(Cursor::new(data.to_vec())).expect("output must be a zip");
    let mut out = BTreeMap::new();
    for i in 0..zf.len() {
        let mut f = zf.by_index(i).expect("zip entry");
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).expect("read zip entry");
        out.insert(f.name().to_string(), buf);
    }
    out
}

fn part_bytes(data: &[u8], uri: &str) -> Option<Vec<u8>> {
    zip_parts(data).get(uri).cloned()
}

fn part_text(data: &[u8], uri: &str) -> String {
    let p = zip_parts(data);
    let bytes = p
        .get(uri)
        .unwrap_or_else(|| panic!("{} missing from output package", uri));
    String::from_utf8_lossy(bytes).into_owned()
}

fn has_errors(diags: &[Diagnostic]) -> bool {
    diags.iter().any(|d| d.severity == Severity::Error)
}

fn apply_ok(data: &[u8], ops: Vec<PatchOp>, context: &str) -> Vec<u8> {
    let pkg = parse_opc(data).expect("fixture must parse");
    let result = PptxPatchWriter::new(&pkg, ops)
        .write()
        .unwrap_or_else(|d| panic!("{}: patch returned Err: {:?}", context, d));
    assert!(
        !has_errors(&result.diagnostics),
        "{}: unexpected errors: {:?}",
        context,
        result.diagnostics
    );
    let vdiags = validate_package_bytes(&result.output);
    assert!(
        !has_errors(&vdiags),
        "{}: opc validate failed: {:?}",
        context,
        vdiags
    );
    result.output
}

fn apply_err(data: &[u8], ops: Vec<PatchOp>, want_code: &str, context: &str) {
    let pkg = parse_opc(data).expect("fixture must parse");
    match PptxPatchWriter::new(&pkg, ops).write() {
        Ok(r) => panic!(
            "{}: expected rejection ({}), got Ok with {:?}",
            context, want_code, r.diagnostics
        ),
        Err(diags) => assert!(
            diags
                .iter()
                .any(|d| d.severity == Severity::Error && d.code == want_code),
            "{}: expected error {}, got {:?}",
            context,
            want_code,
            diags
        ),
    }
}

/// The `<p:sldIdLst>…</p:sldIdLst>` substring of a presentation.xml.
fn sld_id_lst(presentation_xml: &str) -> String {
    let start = presentation_xml
        .find("<p:sldIdLst>")
        .expect("sldIdLst present");
    let end = presentation_xml
        .find("</p:sldIdLst>")
        .expect("/sldIdLst present");
    presentation_xml[start..end + "</p:sldIdLst>".len()].to_string()
}

fn sld_count(presentation_xml: &str) -> usize {
    sld_id_lst(presentation_xml).matches("<p:sldId ").count()
}

/// 1x1 red PNG.
fn png_bytes() -> Vec<u8> {
    hex::decode(
        "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000\
         000c4944415408d763f8cfc000000301010018dd8db00000000049454e44ae426082",
    )
    .expect("valid png hex")
}

// ---------------------------------------------------------------------------
// Fixture XML builders
// ---------------------------------------------------------------------------

fn pres_xml(sld_ids: &[(u64, &str)]) -> Vec<u8> {
    let mut entries = String::new();
    for (id, rid) in sld_ids {
        entries.push_str(&format!(r#"<p:sldId id="{}" r:id="{}"/>"#, id, rid));
    }
    format!(
        r#"{}<p:presentation xmlns:p="{}" xmlns:r="{}"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId3"/></p:sldMasterIdLst><p:sldIdLst>{}</p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#,
        PROLOG, NS_P, NS_R, entries
    )
    .into_bytes()
}

fn pres_rels_xml(slide_targets: &[(&str, &str)]) -> Vec<u8> {
    // slide_targets: (rId, slideN.xml); master rel is always rId3.
    let mut out = String::new();
    out.push_str(&format!(r#"{}<Relationships xmlns="{}">"#, PROLOG, NS_RELS));
    for (rid, target) in slide_targets {
        out.push_str(&format!(
            r#"<Relationship Id="{}" Type="{}/slide" Target="slides/{}"/>"#,
            rid, NS_R, target
        ));
    }
    out.push_str(&format!(
        r#"<Relationship Id="rId3" Type="{}/slideMaster" Target="slideMasters/slideMaster1.xml"/></Relationships>"#,
        NS_R
    ));
    out.into_bytes()
}

fn slide_xml(text: &str) -> Vec<u8> {
    format!(
        r#"{}<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100000" y="100000"/><a:ext cx="2000000" cy="400000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        PROLOG, NS_A, NS_P, NS_R, text
    )
    .into_bytes()
}

/// Slide carrying a picture whose blip embeds `rid` (an image rel on the
/// slide part).
fn pic_slide_xml(text: &str, rid: &str) -> Vec<u8> {
    format!(
        r#"{}<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp><p:pic><p:nvPicPr><p:cNvPr id="4" name="Picture 1"/><p:cNvPicPr><a:picLocks noGrp="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        PROLOG, NS_A, NS_P, NS_R, text, rid
    )
    .into_bytes()
}

/// Layout with a title and a body placeholder (the add-slide clone source).
fn layout_xml() -> Vec<u8> {
    format!(
        r#"{}<p:sldLayout xmlns:a="{}" xmlns:p="{}" xmlns:r="{}" type="title"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Click to edit Title</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="Content Placeholder 2"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld></p:sldLayout>"#,
        PROLOG, NS_A, NS_P, NS_R
    )
    .into_bytes()
}

fn master_xml() -> Vec<u8> {
    format!(
        r#"{}<p:sldMaster xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst></p:sldMaster>"#,
        PROLOG, NS_A, NS_P, NS_R
    )
    .into_bytes()
}

fn notes_slide_xml(text: &str) -> Vec<u8> {
    format!(
        r#"{}<p:notes xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Notes Placeholder 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
        PROLOG, NS_A, NS_P, NS_R, text
    )
    .into_bytes()
}

fn ct_xml(extra_overrides: &str, png_default: bool) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(&format!(
        r#"{}<Types xmlns="{}"><Default Extension="rels" ContentType="{}"/><Default Extension="xml" ContentType="application/xml"/>"#,
        PROLOG, NS_CT, CT_RELS
    ));
    if png_default {
        out.push_str(r#"<Default Extension="png" ContentType="image/png"/>"#);
    }
    out.push_str(&format!(
        r#"<Override PartName="/ppt/presentation.xml" ContentType="{}"/><Override PartName="/ppt/slides/slide1.xml" ContentType="{}"/><Override PartName="/ppt/slides/slide2.xml" ContentType="{}"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="{}"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="{}"/>{}"#,
        CT_PRES, CT_SLIDE, CT_SLIDE, CT_LAYOUT, CT_MASTER, extra_overrides
    ));
    out.push_str("</Types>");
    out.into_bytes()
}

fn root_rels_xml() -> Vec<u8> {
    format!(
        r#"{}<Relationships xmlns="{}"><Relationship Id="rId1" Type="{}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#,
        PROLOG, NS_RELS, NS_R
    )
    .into_bytes()
}

fn layout_rels_xml() -> Vec<u8> {
    format!(
        r#"{}<Relationships xmlns="{}"><Relationship Id="rId1" Type="{}/slideMaster" Target="../slideMasters/slideMaster1.xml"/></Relationships>"#,
        PROLOG, NS_RELS, NS_R
    )
    .into_bytes()
}

fn master_rels_xml() -> Vec<u8> {
    format!(
        r#"{}<Relationships xmlns="{}"><Relationship Id="rId1" Type="{}/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#,
        PROLOG, NS_RELS, NS_R
    )
    .into_bytes()
}

fn slide_rels_xml(entries: &[(&str, &str, &str)]) -> Vec<u8> {
    // entries: (rId, rel-type-suffix, target)
    let mut out = String::new();
    out.push_str(&format!(r#"{}<Relationships xmlns="{}">"#, PROLOG, NS_RELS));
    for (rid, type_suffix, target) in entries {
        out.push_str(&format!(
            r#"<Relationship Id="{}" Type="{}/{}" Target="{}"/>"#,
            rid, NS_R, type_suffix, target
        ));
    }
    out.push_str("</Relationships>");
    out.into_bytes()
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Minimal valid two-slide deck (sldIds 256/257, one layout, one master).
fn deck_2slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml("", false));
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert(
        "ppt/presentation.xml".into(),
        pres_xml(&[(256, "rId1"), (257, "rId2")]),
    );
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml"), ("rId2", "slide2.xml")]),
    );
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Slide One"));
    m.insert("ppt/slides/slide2.xml".into(), slide_xml("Slide Two"));
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert(
        "ppt/slides/_rels/slide2.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Three-slide deck (sldIds 256/257/258) for move/delete batching.
fn deck_3slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml("", false));
    m.insert("_rels/.rels".into(), root_rels_xml());
    // Master rel moves to rId4 so slide rels keep rId1..rId3.
    let mut pres_rels = String::new();
    pres_rels.push_str(&format!(r#"{}<Relationships xmlns="{}">"#, PROLOG, NS_RELS));
    for (rid, target) in [
        ("rId1", "slide1.xml"),
        ("rId2", "slide2.xml"),
        ("rId3", "slide3.xml"),
    ] {
        pres_rels.push_str(&format!(
            r#"<Relationship Id="{}" Type="{}/slide" Target="slides/{}"/>"#,
            rid, NS_R, target
        ));
    }
    pres_rels.push_str(&format!(
        r#"<Relationship Id="rId4" Type="{}/slideMaster" Target="slideMasters/slideMaster1.xml"/></Relationships>"#,
        NS_R
    ));
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels.into_bytes(),
    );
    // sldMasterId in presentation.xml must point at the master rel (rId4).
    m.insert(
        "ppt/presentation.xml".into(),
        format!(
            r#"{}<p:presentation xmlns:p="{}" xmlns:r="{}"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId4"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId3"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#,
            PROLOG, NS_P, NS_R
        )
        .into_bytes(),
    );
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Slide One"));
    m.insert("ppt/slides/slide2.xml".into(), slide_xml("Slide Two"));
    m.insert("ppt/slides/slide3.xml".into(), slide_xml("Slide Three"));
    for n in ["slide1", "slide2", "slide3"] {
        m.insert(
            format!("ppt/slides/_rels/{}.xml.rels", n),
            slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
        );
    }
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Single-slide deck (OOX-E-058 refusal fixture).
fn deck_1slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml("", false));
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert("ppt/presentation.xml".into(), pres_xml(&[(256, "rId1")]));
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml")]),
    );
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Only"));
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Two-slide deck whose slide1 carries a notesSlide (package notes fixture).
fn deck_with_notes() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert(
        "[Content_Types].xml".into(),
        ct_xml(
            &format!(
                r#"<Override PartName="/ppt/notesSlides/notesSlide1.xml" ContentType="{}"/>"#,
                CT_NOTES
            ),
            false,
        ),
    );
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert(
        "ppt/presentation.xml".into(),
        pres_xml(&[(256, "rId1"), (257, "rId2")]),
    );
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml"), ("rId2", "slide2.xml")]),
    );
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Slide One"));
    m.insert("ppt/slides/slide2.xml".into(), slide_xml("Slide Two"));
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[
            ("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", "notesSlide", "../notesSlides/notesSlide1.xml"),
        ]),
    );
    m.insert(
        "ppt/slides/_rels/slide2.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert(
        "ppt/notesSlides/notesSlide1.xml".into(),
        notes_slide_xml("Speaker notes"),
    );
    m.insert(
        "ppt/notesSlides/_rels/notesSlide1.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slide", "../slides/slide1.xml")]),
    );
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Two-slide deck; slide1 has a PRIVATE image, slide2 has none.
fn deck_private_media() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml("", true));
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert(
        "ppt/presentation.xml".into(),
        pres_xml(&[(256, "rId1"), (257, "rId2")]),
    );
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml"), ("rId2", "slide2.xml")]),
    );
    m.insert(
        "ppt/slides/slide1.xml".into(),
        pic_slide_xml("Slide One", "rId2"),
    );
    m.insert("ppt/slides/slide2.xml".into(), slide_xml("Slide Two"));
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[
            ("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", "image", "../media/image1.png"),
        ]),
    );
    m.insert(
        "ppt/slides/_rels/slide2.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert("ppt/media/image1.png".into(), png_bytes());
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Two-slide deck; BOTH slides reference the same image (shared media).
fn deck_shared_media() -> Vec<u8> {
    let mut deck = deck_private_media();
    // Rewrite slide2 to carry the picture too (rId2 image rel).
    let mut m = zip_parts(&deck);
    m.insert(
        "ppt/slides/slide2.xml".into(),
        pic_slide_xml("Slide Two", "rId2"),
    );
    m.insert(
        "ppt/slides/_rels/slide2.xml.rels".into(),
        slide_rels_xml(&[
            ("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", "image", "../media/image1.png"),
        ]),
    );
    deck = build_zip(&m);
    deck
}

/// Deck whose sldId is below the ECMA floor (id=5) — add must mint ≥ 256.
fn deck_low_ids() -> Vec<u8> {
    let mut deck = deck_2slide();
    let mut m = zip_parts(&deck);
    m.insert(
        "ppt/presentation.xml".into(),
        pres_xml(&[(5, "rId1"), (6, "rId2")]),
    );
    deck = build_zip(&m);
    deck
}

/// Deck with slides but NO presentation.xml (OOX-E-060 fixture).
fn deck_no_presentation() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert(
        "[Content_Types].xml".into(),
        format!(
            r#"{}<Types xmlns="{}"><Default Extension="rels" ContentType="{}"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="{}"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="{}"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="{}"/></Types>"#,
            PROLOG, NS_CT, CT_RELS, CT_SLIDE, CT_LAYOUT, CT_MASTER
        )
        .into_bytes(),
    );
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Orphan deck"));
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

fn corpus_blob(name: &str) -> Vec<u8> {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("corpus")
        .join("blobs");
    std::fs::read(dir.join(name))
        .unwrap_or_else(|e| panic!("corpus blob {} unreadable: {}", name, e))
}

// ---------------------------------------------------------------------------
// PptxAddSlide
// ---------------------------------------------------------------------------

#[test]
fn add_slide_appends_with_cloned_placeholders() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: None,
        }],
        "add_slide append",
    );

    // New slide part exists, is well-formed XML, and carries the layout's
    // placeholders cloned verbatim (title + body ph, cNvPr ids untouched).
    let slide3 = part_bytes(&out, "ppt/slides/slide3.xml").expect("slide3.xml added");
    let xml = String::from_utf8_lossy(&slide3).into_owned();
    assert!(xml.starts_with(PROLOG), "slide3 has the XML prolog");
    assert!(xml.contains("<p:sld "), "slide3 root is p:sld");
    assert!(
        xml.contains(r#"<p:ph type="title"/>"#),
        "title placeholder cloned"
    );
    // Attribute order in the re-serialized clone follows the parser's
    // BTreeMap order (idx before type) — assert on the attributes, not the
    // exact spelling.
    assert!(
        xml.contains(r#"type="body""#) && xml.contains(r#"idx="1""#),
        "body placeholder cloned"
    );
    assert!(
        adapters_ooxml::xml::parse_xml(&slide3).is_ok(),
        "slide3.xml is well-formed"
    );

    // Slide → layout rel part created, pointing at layout1.
    let rels = part_text(&out, "ppt/slides/_rels/slide3.xml.rels");
    assert!(
        rels.contains("slideLayout"),
        "slide3 rels carry a layout rel"
    );
    assert!(
        rels.contains("slideLayout1.xml"),
        "layout target is slideLayout1"
    );

    // Presentation → slide rel + sldIdLst entry (fresh id 258, trailing).
    let pres_rels = part_text(&out, "ppt/_rels/presentation.xml.rels");
    assert!(
        pres_rels.contains(r#"Target="slides/slide3.xml""#),
        "presentation rels wire slide3"
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 3, "sldIdLst has three entries");
    let lst = sld_id_lst(&pres);
    assert!(lst.contains(r#"id="258""#), "new sldId is 258");
    assert!(
        lst.rfind(r#"id="258""#) > lst.rfind(r#"id="257""#),
        "new sldId is trailing"
    );

    // CT override for the new slide.
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains("/ppt/slides/slide3.xml") && ct.contains(CT_SLIDE),
        "CT override added for slide3"
    );

    // Original slides untouched (byte identity).
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide1.xml"),
        part_bytes(&out, "ppt/slides/slide1.xml"),
        "slide1 byte-identical"
    );
}

#[test]
fn add_slide_position_inserts_at_index() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: Some(0),
        }],
        "add_slide position 0",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    assert_eq!(sld_count(&pres), 3);
    assert!(
        lst.find(r#"id="258""#) < lst.find(r#"id="256""#),
        "new sldId inserted at the front: {}",
        lst
    );
}

#[test]
fn add_slide_position_beyond_length_clamps() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: Some(99),
        }],
        "add_slide position clamp",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    assert_eq!(sld_count(&pres), 3);
    assert!(
        lst.rfind(r#"id="258""#) > lst.rfind(r#"id="257""#),
        "clamped position appends at the end: {}",
        lst
    );
}

#[test]
fn add_slide_enforces_sld_id_floor() {
    // Existing sldIds 5/6 are below the ECMA floor; the new id must still be
    // max(existing, 255) + 1 = 256.
    let deck = deck_low_ids();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: None,
        }],
        "add_slide sldId floor",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    assert!(
        lst.contains(r#"id="256""#),
        "new sldId is 256 (floor): {}",
        lst
    );
    assert!(!lst.contains(r#"id="7""#), "no id collision");
}

#[test]
fn add_slide_layout_reference_forms() {
    let deck = deck_2slide();
    for layout_ref in [
        "slideLayout1",
        "ppt/slideLayouts/slideLayout1.xml",
        "slideLayouts/slideLayout1.xml",
    ] {
        let out = apply_ok(
            &deck,
            vec![PatchOp::PptxAddSlide {
                layout_ref: layout_ref.into(),
                position: None,
            }],
            &format!("add_slide layout_ref {}", layout_ref),
        );
        let rels = part_text(&out, "ppt/slides/_rels/slide3.xml.rels");
        assert!(
            rels.contains("slideLayout1.xml"),
            "layout_ref {} resolved to slideLayout1: {}",
            layout_ref,
            rels
        );
    }
}

#[test]
fn add_slide_unresolvable_layout_refused() {
    let deck = deck_2slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "99".into(),
            position: None,
        }],
        "OOX-E-057",
        "add_slide bad ordinal",
    );
    apply_err(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "slideLayout99".into(),
            position: None,
        }],
        "OOX-E-057",
        "add_slide bad layout name",
    );
    apply_err(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "id-nonexistent".into(),
            position: None,
        }],
        "OOX-E-057",
        "add_slide bad IR layout id",
    );
}

#[test]
fn corpus_merged_cells_layout_ordinals_are_package_order() {
    // merged-cells-pptx-001 has 11 layouts; the ZIP order is lexicographic
    // (slideLayout1, slideLayout10, slideLayout11, slideLayout2, …), so
    // ordinal "1" must resolve to slideLayout10.xml — the IR Presentation
    // .layouts order for well-formed packages.
    let deck = corpus_blob("merged-cells-pptx-001.pptx");
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "1".into(),
            position: None,
        }],
        "corpus add_slide ordinal 1",
    );
    let rels = part_text(&out, "ppt/slides/_rels/slide2.xml.rels");
    assert!(
        rels.contains("slideLayout10.xml"),
        "ordinal 1 resolved to slideLayout10 (package order): {}",
        rels
    );

    let out0 = apply_ok(
        &deck,
        vec![PatchOp::PptxAddSlide {
            layout_ref: "0".into(),
            position: None,
        }],
        "corpus add_slide ordinal 0",
    );
    let rels0 = part_text(&out0, "ppt/slides/_rels/slide2.xml.rels");
    assert!(
        rels0.contains("slideLayout1.xml"),
        "ordinal 0 resolved to slideLayout1: {}",
        rels0
    );
}

// ---------------------------------------------------------------------------
// PptxDeleteSlide
// ---------------------------------------------------------------------------

#[test]
fn delete_slide_removes_wiring_part_and_ct() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "delete_slide 0",
    );

    // Part + rels sibling + CT override gone.
    assert!(
        part_bytes(&out, "ppt/slides/slide1.xml").is_none(),
        "slide1 part removed"
    );
    assert!(
        part_bytes(&out, "ppt/slides/_rels/slide1.xml.rels").is_none(),
        "slide1 rels sibling removed"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        !ct.contains("/ppt/slides/slide1.xml"),
        "slide1 CT override removed"
    );

    // sldIdLst entry + presentation rel gone; slide2 untouched.
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1, "one sldId remains");
    let lst = sld_id_lst(&pres);
    assert!(lst.contains(r#"id="257""#), "remaining sldId is 257");
    assert!(!lst.contains(r#"rId1""#), "presentation rel rId1 dropped");
    let pres_rels = part_text(&out, "ppt/_rels/presentation.xml.rels");
    assert!(
        !pres_rels.contains("slides/slide1.xml"),
        "presentation rels drop the slide1 rel"
    );
    assert!(
        pres_rels.contains("slides/slide2.xml"),
        "slide2 rel preserved"
    );
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide2.xml"),
        part_bytes(&out, "ppt/slides/slide2.xml"),
        "slide2 byte-identical"
    );
}

#[test]
fn delete_slide_by_part_uri() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "ppt/slides/slide2.xml".into(),
        }],
        "delete_slide by URI",
    );
    assert!(part_bytes(&out, "ppt/slides/slide2.xml").is_none());
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1);
    assert!(sld_id_lst(&pres).contains(r#"id="256""#));

    // The "slides/"-relative form (relative to ppt/) resolves too.
    let out2 = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "slides/slide1.xml".into(),
        }],
        "delete_slide by slides/-relative URI",
    );
    assert!(part_bytes(&out2, "ppt/slides/slide1.xml").is_none());
    let pres2 = part_text(&out2, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres2), 1);
    assert!(sld_id_lst(&pres2).contains(r#"id="257""#));
}

#[test]
fn delete_last_slide_refused() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "OOX-E-058",
        "delete only slide",
    );
    // Also refused when it is the last remaining entry of a larger deck.
    // A2: the second delete addresses the POST-delete deck (the ordinal map
    // re-derives after the first delete), so "0" is the remaining slide2 —
    // the deck's last slide → OOX-E-058.
    let deck2 = deck_2slide();
    apply_err(
        &deck2,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "OOX-E-058",
        "delete all slides",
    );
    // A2 ghost doctrine: a same-batch delete of an ALREADY-deleted slide (the
    // out-of-range ordinal fell back to the deleted part) refuses OOX-E-104
    // instead of re-cascading a ghost.
    apply_err(
        &deck2,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "1".into(),
            },
        ],
        "OOX-E-104",
        "delete an already-deleted slide",
    );
}

#[test]
fn delete_slide_cascades_notes() {
    let deck = deck_with_notes();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "delete_slide with notes",
    );
    assert!(
        part_bytes(&out, "ppt/notesSlides/notesSlide1.xml").is_none(),
        "notesSlide part cascaded"
    );
    assert!(
        part_bytes(&out, "ppt/notesSlides/_rels/notesSlide1.xml.rels").is_none(),
        "notesSlide rels sibling cascaded"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        !ct.contains("notesSlide1.xml"),
        "notesSlide CT override removed"
    );
    // The slide→notes rel went away with the slide's rels part (removed).
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1);
}

#[test]
fn delete_slide_cascades_private_media() {
    let deck = deck_private_media();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "delete_slide private media",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_none(),
        "unreferenced media cascaded"
    );
    // slide2 remains and never referenced the media.
    assert!(part_bytes(&out, "ppt/slides/slide2.xml").is_some());
}

#[test]
fn delete_slide_keeps_shared_media() {
    let deck = deck_shared_media();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "delete_slide shared media",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_some(),
        "media referenced by slide2 survives"
    );
    let rels2 = part_text(&out, "ppt/slides/_rels/slide2.xml.rels");
    assert!(rels2.contains("image1.png"), "slide2 media rel intact");
}

#[test]
fn delete_unwired_slide_part_allowed() {
    // An orphan slide part (in the package, NOT in sldIdLst) is deletable —
    // the OOX-E-058 refusal only guards wired slides.
    let mut m = zip_parts(&deck_2slide());
    // Add an extra slide part + CT override + rels, but no sldIdLst entry.
    m.insert("ppt/slides/slide9.xml".into(), slide_xml("Orphan"));
    m.insert(
        "ppt/slides/_rels/slide9.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    let mut ct =
        String::from_utf8(part_bytes(&deck_2slide(), "[Content_Types].xml").unwrap()).unwrap();
    ct.insert_str(
        ct.len() - "</Types>".len(),
        r#"<Override PartName="/ppt/slides/slide9.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#,
    );
    m.insert("[Content_Types].xml".into(), ct.into_bytes());
    let deck = build_zip(&m);

    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "ppt/slides/slide9.xml".into(),
        }],
        "delete orphan slide",
    );
    assert!(part_bytes(&out, "ppt/slides/slide9.xml").is_none());
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 2, "sldIdLst untouched");
}

#[test]
fn delete_without_presentation_refused() {
    let deck = deck_no_presentation();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "OOX-E-060",
        "delete without presentation.xml",
    );
}

// ---------------------------------------------------------------------------
// PptxDuplicateSlide
// ---------------------------------------------------------------------------

#[test]
fn duplicate_slide_appends_byte_copy() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDuplicateSlide {
            slide_id: "0".into(),
        }],
        "duplicate_slide 0",
    );

    // Copy is byte-identical to the source slide.
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide1.xml"),
        part_bytes(&out, "ppt/slides/slide3.xml"),
        "copy is a byte copy of the source"
    );

    // Rels cloned (layout rel), presentation rel + trailing sldId 258.
    let rels = part_text(&out, "ppt/slides/_rels/slide3.xml.rels");
    assert!(rels.contains("slideLayout1.xml"), "layout rel cloned");
    let pres_rels = part_text(&out, "ppt/_rels/presentation.xml.rels");
    assert!(
        pres_rels.contains("slides/slide3.xml"),
        "presentation rel added"
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 3);
    let lst = sld_id_lst(&pres);
    assert!(
        lst.rfind(r#"id="258""#) > lst.rfind(r#"id="257""#),
        "copy sldId is trailing"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(ct.contains("/ppt/slides/slide3.xml"), "CT override added");

    // Originals untouched.
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide1.xml"),
        part_bytes(&out, "ppt/slides/slide1.xml")
    );
}

#[test]
fn duplicate_excludes_notes_rel() {
    let deck = deck_with_notes();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDuplicateSlide {
            slide_id: "0".into(),
        }],
        "duplicate slide with notes",
    );
    // The copy's rels must NOT carry the notesSlide rel (notes are never
    // duplicated — v1 limitation); the original keeps its notes.
    let copy_rels = part_text(&out, "ppt/slides/_rels/slide3.xml.rels");
    assert!(
        !copy_rels.contains("notesSlide"),
        "copy rels exclude the notesSlide rel: {}",
        copy_rels
    );
    assert!(
        part_bytes(&out, "ppt/notesSlides/notesSlide1.xml").is_some(),
        "original notesSlide untouched"
    );
    let orig_rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
    assert!(
        orig_rels.contains("notesSlide1.xml"),
        "original notes rel intact"
    );
}

#[test]
fn duplicate_keeps_shared_media_when_original_deleted() {
    // Batch: duplicate slide1, then delete slide1. The copy's cloned rels
    // (queued in ctx.rels_add) keep the shared image referenced, so the
    // delete cascade must NOT drop it.
    let deck = deck_shared_media();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDuplicateSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "duplicate then delete (shared media)",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_some(),
        "media kept alive by slide2 + the copy"
    );
    assert!(
        part_bytes(&out, "ppt/slides/slide3.xml").is_some(),
        "copy remains"
    );
    let copy_rels = part_text(&out, "ppt/slides/_rels/slide3.xml.rels");
    assert!(copy_rels.contains("image1.png"), "copy media rel intact");
}

#[test]
fn duplicate_unresolvable_slide_refused() {
    let deck = deck_2slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDuplicateSlide {
            slide_id: "42".into(),
        }],
        "OOX-E-040",
        "duplicate bad slide_id",
    );
}

// ---------------------------------------------------------------------------
// PptxMoveSlide
// ---------------------------------------------------------------------------

#[test]
fn move_slide_reorders_sld_id_lst() {
    let deck = deck_3slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxMoveSlide {
            slide_id: "0".into(),
            position: 2,
        }],
        "move slide 0 to 2",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    assert_eq!(sld_count(&pres), 3);
    // Original [256, 257, 258]; move 256 → final position 2: [257, 258, 256].
    let i256 = lst.find(r#"id="256""#).expect("256 present");
    let i257 = lst.find(r#"id="257""#).expect("257 present");
    let i258 = lst.find(r#"id="258""#).expect("258 present");
    assert!(
        i257 < i258 && i258 < i256,
        "order is 257, 258, 256: {}",
        lst
    );

    // Move is rels-neutral: presentation rels unchanged.
    assert_eq!(
        part_bytes(&deck, "ppt/_rels/presentation.xml.rels"),
        part_bytes(&out, "ppt/_rels/presentation.xml.rels"),
        "move touches no rels"
    );
    // Parts byte-identical.
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide1.xml"),
        part_bytes(&out, "ppt/slides/slide1.xml")
    );
}

#[test]
fn move_slide_to_first() {
    let deck = deck_3slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxMoveSlide {
            slide_id: "2".into(),
            position: 0,
        }],
        "move slide 2 to 0",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    let i256 = lst.find(r#"id="256""#).expect("256");
    let i258 = lst.find(r#"id="258""#).expect("258");
    assert!(i258 < i256, "258 moved to the front: {}", lst);
}

#[test]
fn move_position_out_of_range_refused() {
    let deck = deck_2slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxMoveSlide {
            slide_id: "0".into(),
            position: 5,
        }],
        "OOX-E-059",
        "move out of range",
    );
    // position == len is ALSO out of range (valid final positions are
    // 0..=len-1) — never a silent clamp.
    apply_err(
        &deck,
        vec![PatchOp::PptxMoveSlide {
            slide_id: "0".into(),
            position: 2,
        }],
        "OOX-E-059",
        "move position == len",
    );
}

#[test]
fn move_unwired_slide_part_refused() {
    // slide9 exists as a part but is not wired into sldIdLst → nothing to
    // reorder (OOX-E-061).
    let mut m = zip_parts(&deck_2slide());
    m.insert("ppt/slides/slide9.xml".into(), slide_xml("Orphan"));
    m.insert(
        "ppt/slides/_rels/slide9.xml.rels".into(),
        slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
    );
    let deck = build_zip(&m);
    apply_err(
        &deck,
        vec![PatchOp::PptxMoveSlide {
            slide_id: "ppt/slides/slide9.xml".into(),
            position: 0,
        }],
        "OOX-E-061",
        "move unwired slide",
    );
}

// ---------------------------------------------------------------------------
// Batch composition + cascades
// ---------------------------------------------------------------------------

#[test]
fn batch_add_then_delete_composes() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddSlide {
                layout_ref: "0".into(),
                position: None,
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "batch add+delete",
    );
    // Ordinals resolve against the ORIGINAL deck: delete "0" removed the
    // original slide1; the added slide3 survives → [257, 258].
    assert!(part_bytes(&out, "ppt/slides/slide1.xml").is_none());
    assert!(part_bytes(&out, "ppt/slides/slide3.xml").is_some());
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 2);
    let lst = sld_id_lst(&pres);
    assert!(lst.contains(r#"id="258""#));
    assert!(!lst.contains(r#"id="256""#));
}

#[test]
fn batch_delete_then_move_composes() {
    let deck = deck_3slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxMoveSlide {
                slide_id: "1".into(),
                position: 0,
            },
        ],
        "batch delete+move",
    );
    // Delete removed slide1 (256); the ordinal map re-derives after the
    // mutation (A2 sequential semantics), so move "1" = post-delete ordinal 1
    // = old slide3 (258) → front.
    let pres = part_text(&out, "ppt/presentation.xml");
    let lst = sld_id_lst(&pres);
    assert_eq!(sld_count(&pres), 2);
    assert!(!lst.contains(r#"id="256""#), "256 deleted");
    let i257 = lst.find(r#"id="257""#).expect("257");
    let i258 = lst.find(r#"id="258""#).expect("258");
    assert!(i258 < i257, "258 moved to front: {}", lst);
}

#[test]
fn batch_notes_then_delete_dequeues_notes() {
    // Regression: SetSlideNotes queues the slide→notes rel in ctx.rels_add;
    // a same-batch delete must cascade the batch-created notesSlide too
    // (part + CT + back-rels), not leave a dangling orphan.
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::SetSlideNotes {
                slide_id: "0".into(),
                notes: "batch notes".into(),
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "batch notes+delete",
    );
    assert!(
        part_bytes(&out, "ppt/notesSlides/notesSlide1.xml").is_none(),
        "batch-created notesSlide dequeued"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        !ct.contains("notesSlide1.xml"),
        "notesSlide CT add dequeued"
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1);
}

#[test]
fn batch_picture_then_delete_dequeues_media() {
    // Regression: InsertPicture queues the slide→image rel in ctx.rels_add;
    // a same-batch delete must dequeue the batch-created media part.
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::InsertPicture {
                slide_id: "0".into(),
                data: png_bytes(),
                mime_type: "image/png".into(),
                alt_text: None,
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "batch picture+delete",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_none(),
        "batch-created media dequeued"
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1);
}

#[test]
fn batch_duplicate_then_delete_keeps_media_shared_with_copy() {
    // On the private-media deck: duplicate slide1 (copy shares the image via
    // cloned rels), then delete slide1 — the copy keeps the media alive.
    let deck = deck_private_media();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDuplicateSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "duplicate then delete (private media)",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_some(),
        "media kept alive by the copy's cloned rels"
    );
    // [257 (slide2), 258 (copy)] — slide1 deleted, copy appended.
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 2);
    assert!(part_bytes(&out, "ppt/slides/slide3.xml").is_some());
}

// ---------------------------------------------------------------------------
// Corpus integration
// ---------------------------------------------------------------------------

#[test]
fn corpus_two_slide_deck_delete() {
    let deck = corpus_blob("protected-readonly-pptx-002.pptx");
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "corpus delete",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1, "corpus deck had 2 slides");
}

#[test]
fn corpus_long_deck_delete_leading() {
    let deck = corpus_blob("long-deck-300-pptx-001.pptx");
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteSlide {
            slide_id: "0".into(),
        }],
        "corpus long deck delete",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 299, "300-slide deck minus one");
}

#[test]
fn corpus_image_deck_add_then_delete_cascades_media() {
    // image-textwrap-pptx-001: 1 slide + ppt/media/image1.png. Add a slide,
    // then delete the image slide — the media has no remaining referent and
    // must cascade away.
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddSlide {
                layout_ref: "0".into(),
                position: None,
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
        ],
        "corpus image deck add+delete",
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_none(),
        "orphaned media cascaded"
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 1, "the added slide remains");
}

// ---------------------------------------------------------------------------
// A2 (2026-12-30, carried G12 / audit 06 N5): same-batch sequential slide
// targeting. Within ONE batch, a slide-structurally-relevant op
// (duplicate/delete/move/add) shifts the ordinal→part mapping used by LATER
// ops (sequential semantics — what a python-pptx-style batch user expects);
// the residual snapshot-resolution path (an out-of-range ordinal falling
// back to the slideN part-name convention against the batch-start part map)
// emits a Warning; and a target that resolves to a slide an earlier op in
// the batch deleted refuses (never a silently discarded ghost edit).
// ---------------------------------------------------------------------------

/// Four-slide deck (sldIds 256..259) for same-batch ordinal targeting.
fn deck_4slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml("", false));
    m.insert("_rels/.rels".into(), root_rels_xml());
    // Slide rels rId1..rId4, master rel rId5.
    let mut pres_rels = String::new();
    pres_rels.push_str(&format!(r#"{}<Relationships xmlns="{}">"#, PROLOG, NS_RELS));
    for (rid, target) in [
        ("rId1", "slide1.xml"),
        ("rId2", "slide2.xml"),
        ("rId3", "slide3.xml"),
        ("rId4", "slide4.xml"),
    ] {
        pres_rels.push_str(&format!(
            r#"<Relationship Id="{}" Type="{}/slide" Target="slides/{}"/>"#,
            rid, NS_R, target
        ));
    }
    pres_rels.push_str(&format!(
        r#"<Relationship Id="rId5" Type="{}/slideMaster" Target="slideMasters/slideMaster1.xml"/></Relationships>"#,
        NS_R
    ));
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels.into_bytes(),
    );
    m.insert(
        "ppt/presentation.xml".into(),
        format!(
            r#"{}<p:presentation xmlns:p="{}" xmlns:r="{}"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId5"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="rId3"/><p:sldId id="259" r:id="rId4"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#,
            PROLOG, NS_P, NS_R
        )
        .into_bytes(),
    );
    m.insert("ppt/slides/slide1.xml".into(), slide_xml("Slide One"));
    m.insert("ppt/slides/slide2.xml".into(), slide_xml("Slide Two"));
    m.insert("ppt/slides/slide3.xml".into(), slide_xml("Slide Three"));
    m.insert("ppt/slides/slide4.xml".into(), slide_xml("Slide Four"));
    for n in ["slide1", "slide2", "slide3", "slide4"] {
        m.insert(
            format!("ppt/slides/_rels/{}.xml.rels", n),
            slide_rels_xml(&[("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")]),
        );
    }
    m.insert("ppt/slideLayouts/slideLayout1.xml".into(), layout_xml());
    m.insert(
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// The N5 repro (audit 06 E17b shape): ONE batch [duplicate_slide 0,
/// move_slide 4 → 0] on a 4-slide deck. Sequential semantics: by the time
/// the move runs, the deck has 5 slides and ordinal 4 IS the duplicate —
/// not the slide4.xml part-name fallback (the pre-A2 behaviour moved the
/// wrong slide silently).
#[test]
fn duplicate_then_move_sequential_ordinal_moves_the_duplicate() {
    let deck = deck_4slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDuplicateSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxMoveSlide {
                slide_id: "4".into(),
                position: 0,
            },
        ],
        "batch duplicate+move 4",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 5);
    let lst = sld_id_lst(&pres);
    let i256 = lst.find(r#"id="256""#).expect("256");
    let i257 = lst.find(r#"id="257""#).expect("257");
    let i258 = lst.find(r#"id="258""#).expect("258");
    let i259 = lst.find(r#"id="259""#).expect("259");
    let i260 = lst.find(r#"id="260""#).expect("260 (the duplicate)");
    assert!(
        i260 < i256 && i256 < i257 && i257 < i258 && i258 < i259,
        "the duplicate moved to the front, originals keep order: {}",
        lst
    );
    // The moved part is the COPY of slide 0 (byte copy), not old slide4.
    assert_eq!(
        part_bytes(&deck, "ppt/slides/slide1.xml"),
        part_bytes(&out, "ppt/slides/slide5.xml"),
        "the duplicate (slide5) was the move target"
    );
}

/// Same-batch delete then an ordinal-addressed edit: ordinal 0 must address
/// the POST-delete deck's first slide (old slide2), not the deleted ghost.
#[test]
fn delete_then_ordinal_edit_addresses_the_post_delete_deck() {
    let deck = deck_4slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::SetSlideText {
                slide_id: "0".into(),
                shape_id: "2".into(),
                text: "NEW".into(),
            },
        ],
        "batch delete+edit ordinal 0",
    );
    assert!(part_bytes(&out, "ppt/slides/slide1.xml").is_none());
    let s2 = part_text(&out, "ppt/slides/slide2.xml");
    assert!(s2.contains(">NEW<"), "the edit landed on the new slide 0");
    assert!(!s2.contains("Slide Two"), "old text replaced");
}

/// Same-batch add then a package-level op addressing the NEW slide by
/// ordinal: the recomputed map resolves ordinal 2 to the batch-created part,
/// so the delete dequeues it (part + CT + rels never reach the output) and
/// the move rewires it via the batch-queued presentation rel.
#[test]
fn add_then_delete_or_move_the_new_slide_by_ordinal() {
    let deck = deck_2slide();
    // delete "2" = the batch-created slide3 → dequeued, deck back to [257].
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddSlide {
                layout_ref: "0".into(),
                position: None,
            },
            PatchOp::PptxDeleteSlide {
                slide_id: "2".into(),
            },
        ],
        "batch add+delete the new slide",
    );
    assert!(part_bytes(&out, "ppt/slides/slide3.xml").is_none());
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 2, "back to the original two slides");
    let lst = sld_id_lst(&pres);
    assert!(
        lst.contains(r#"id="256""#) && lst.contains(r#"id="257""#) && !lst.contains(r#"id="258""#),
        "the batch-created slide's wiring is gone: {}",
        lst
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(!ct.contains("/ppt/slides/slide3.xml"), "CT add dequeued");

    // move "2" → 0 rewires the batch-created slide via its queued rel.
    let out2 = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddSlide {
                layout_ref: "0".into(),
                position: None,
            },
            PatchOp::PptxMoveSlide {
                slide_id: "2".into(),
                position: 0,
            },
        ],
        "batch add+move the new slide",
    );
    let pres2 = part_text(&out2, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres2), 3);
    let lst2 = sld_id_lst(&pres2);
    let i258 = lst2.find(r#"id="258""#).expect("258 (the new slide)");
    let i256 = lst2.find(r#"id="256""#).expect("256");
    assert!(i258 < i256, "the new slide moved to front: {}", lst2);
    assert!(
        part_bytes(&out2, "ppt/slides/slide3.xml").is_some(),
        "the moved new slide part exists"
    );
}

/// Same-batch duplicate then an ordinal-addressed part-level edit: the
/// recomputed map resolves ordinal 4 to the duplicate (slide5) — a part the
/// batch created, whose bytes are queued for commit. Part-level ops cannot
/// address it in-batch (the documented chain-batch limit), so the batch
/// refuses OOX-E-105 instead of the pre-A2 silent wrong-slide edit (which
/// landed on the slide4.xml part-name fallback).
#[test]
fn duplicate_then_editing_the_copy_refused_chain_batches() {
    let deck = deck_4slide();
    apply_err(
        &deck,
        vec![
            PatchOp::PptxDuplicateSlide {
                slide_id: "0".into(),
            },
            PatchOp::SetSlideText {
                slide_id: "4".into(),
                shape_id: "2".into(),
                text: "COPY".into(),
            },
        ],
        "OOX-E-105",
        "batch duplicate+edit the copy",
    );
}

/// Same-batch delete then a move by ordinal: post-delete ordinal 1 is old
/// slide3 — not old slide2 (the pre-A2 stale-map resolution, which made the
/// move an identity no-op on the wrong slide).
#[test]
fn delete_then_move_sequential_ordinal_moves_the_right_slide() {
    let deck = deck_4slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::PptxMoveSlide {
                slide_id: "1".into(),
                position: 0,
            },
        ],
        "batch delete+move ordinal 1",
    );
    let pres = part_text(&out, "ppt/presentation.xml");
    assert_eq!(sld_count(&pres), 3);
    let lst = sld_id_lst(&pres);
    assert!(!lst.contains(r#"id="256""#), "256 deleted");
    let i257 = lst.find(r#"id="257""#).expect("257");
    let i258 = lst.find(r#"id="258""#).expect("258");
    let i259 = lst.find(r#"id="259""#).expect("259");
    assert!(
        i258 < i257 && i257 < i259,
        "258 (post-delete ordinal 1) moved to front: {}",
        lst
    );
}

/// Residual snapshot-resolution warning (A2 requirement): an ordinal that
/// falls out of the CURRENT deck's range and resolves via the slideN
/// part-name convention against the batch-start part map — after an earlier
/// op in the batch already restructured the slide list — emits OOX-W-401.
#[test]
fn delete_then_out_of_range_ordinal_fallback_warns() {
    let deck = deck_4slide();
    let pkg = parse_opc(&deck).expect("fixture must parse");
    let result = PptxPatchWriter::new(
        &pkg,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::SetSlideText {
                // Out of range of the post-delete 3-slide deck; slide3.xml
                // exists in the batch-start part map → fallback + warning.
                slide_id: "3".into(),
                shape_id: "2".into(),
                text: "FALLBACK".into(),
            },
        ],
    )
    .write()
    .expect("the batch applies (no error severity)");
    assert!(
        !has_errors(&result.diagnostics),
        "unexpected errors: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning && d.code == "OOX-W-401"),
        "expected the OOX-W-401 snapshot-fallback warning, got: {:?}",
        result.diagnostics
    );
    // The fallback still resolves deterministically: the edit lands on
    // slide3.xml (the part the convention names).
    assert!(
        part_text(&result.output, "ppt/slides/slide3.xml").contains(">FALLBACK<"),
        "the fallback edit landed on slide3.xml"
    );
}

/// Ghost-target refusal (A2 honesty net): a later op that resolves (via an
/// IR id) to a slide part an earlier op in the SAME batch deleted would be
/// silently discarded (step-5 Remove wins) — the batch refuses instead
/// (INV-2: never a silent no-op).
#[test]
fn ghost_target_after_batch_delete_refused() {
    let deck = deck_4slide();
    let pkg = parse_opc(&deck).expect("fixture must parse");
    let rr = adapters_ooxml::pptx::read_pptx(&pkg).unwrap();
    let pres: Presentation = serde_json::from_slice(&rr.ir).unwrap();
    let ghost_id = pres.slides[0].id.to_string();
    match PptxPatchWriter::new(
        &pkg,
        vec![
            PatchOp::PptxDeleteSlide {
                slide_id: "0".into(),
            },
            PatchOp::SetSlideText {
                slide_id: ghost_id,
                shape_id: "2".into(),
                text: "GHOST".into(),
            },
        ],
    )
    .write()
    {
        Ok(r) => panic!(
            "expected the OOX-E-104 ghost-target refusal, got Ok with {:?}",
            r.diagnostics
        ),
        Err(diags) => assert!(
            diags
                .iter()
                .any(|d| d.severity == Severity::Error && d.code == "OOX-E-104"),
            "expected OOX-E-104, got {:?}",
            diags
        ),
    }
}
