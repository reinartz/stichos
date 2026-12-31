// SPDX-License-Identifier: MIT OR Apache-2.0
//! W5 part-2 shape/table/text tests: PptxAddShape / PptxDeleteShape /
//! PptxAddTable / PptxDeleteTable / PptxAddTableRow / PptxAddTableCol /
//! PptxSetTableCellProps / PptxAddRunText / PptxSetPictureCrop -- slide-DOM
//! surgery on spTree (shape nodes, graphicFrame tables, cell properties,
//! rich-text runs, picture source-rect crops) plus the picture-deletion
//! media cascade and a same-batch composition chain.
//!
//! Failure modes guarded against: shapes reported as added while spTree stayed
//! untouched; duplicate cNvPr ids after add; dangling image rels / orphan media
//! parts after picture deletion (and media wrongly deleted while a remaining
//! part still references it); gridCol/tc count divergence after row/col ops;
//! stale text surviving a cloned row; tcPr ordering violations (txBody must
//! precede tcPr per CT_TableCell, verified against python-pptx); silently
//! clamped crop values; tree-corrupting deletes (spTree root / group props).

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;

use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx::read_pptx;
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{ElementId, Presentation, SlideElementKind};
use gp_core::patch::{PatchOp, RichRun};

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

/// 1x1 red PNG.
fn png_bytes() -> Vec<u8> {
    hex::decode(
        "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000\
         000c4944415408d763f8cfc000000301010018dd8db00000000049454e44ae426082",
    )
    .expect("valid png hex")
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

/// Slide with a single textbox (cNvPr id=2, name "TextBox 1").
fn slide_xml(text: &str) -> Vec<u8> {
    format!(
        r#"{}<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100000" y="100000"/><a:ext cx="2000000" cy="400000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        PROLOG, NS_A, NS_P, NS_R, text
    )
    .into_bytes()
}

/// Slide carrying a picture whose blip embeds `rid` (an image rel on the
/// slide part), plus a textbox.
fn pic_slide_xml(text: &str, rid: &str) -> Vec<u8> {
    format!(
        r#"{}<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp><p:pic><p:nvPicPr><p:cNvPr id="4" name="Picture 1"/><p:cNvPicPr><a:picLocks noGrp="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="{}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        PROLOG, NS_A, NS_P, NS_R, text, rid
    )
    .into_bytes()
}

/// Slide with a single graphicFrame table (cNvPr id=2, name "Table 1"):
/// 2 rows x 3 cols, cell texts R0C0..R1C2, every tc carrying an empty tcPr
/// (CT_TableCell order: txBody first, tcPr second -- python-pptx order).
fn table_slide_xml() -> Vec<u8> {
    let mut cells = String::new();
    for r in 0..2usize {
        cells.push_str(r#"<a:tr h="370205">"#);
        for c in 0..3usize {
            cells.push_str(&format!(
                r#"<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>R{}C{}</a:t></a:r></a:p></a:txBody><a:tcPr/></a:tc>"#,
                r, c
            ));
        }
        cells.push_str("</a:tr>");
    }
    format!(
        r#"{}<p:sld xmlns:a="{}" xmlns:p="{}" xmlns:r="{}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="2" name="Table 1"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="914400"/><a:ext cx="5486400" cy="740410"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"/><a:tblGrid><a:gridCol w="1828800"/><a:gridCol w="1828800"/><a:gridCol w="1828800"/></a:tblGrid>{}</a:tbl></a:graphicData></a:graphic></p:graphicFrame></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        PROLOG, NS_A, NS_P, NS_R, cells
    )
    .into_bytes()
}

fn layout_xml() -> Vec<u8> {
    format!(
        r#"{}<p:sldLayout xmlns:a="{}" xmlns:p="{}" xmlns:r="{}" type="title"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>Click to edit Title</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sldLayout>"#,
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

fn ct_xml(png_default: bool) -> Vec<u8> {
    let mut out = String::new();
    out.push_str(&format!(
        r#"{}<Types xmlns="{}"><Default Extension="rels" ContentType="{}"/><Default Extension="xml" ContentType="application/xml"/>"#,
        PROLOG, NS_CT, CT_RELS
    ));
    if png_default {
        out.push_str(r#"<Default Extension="png" ContentType="image/png"/>"#);
    }
    out.push_str(&format!(
        r#"<Override PartName="/ppt/presentation.xml" ContentType="{}"/><Override PartName="/ppt/slides/slide1.xml" ContentType="{}"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="{}"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="{}"/></Types>"#,
        CT_PRES, CT_SLIDE, CT_LAYOUT, CT_MASTER
    ));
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

/// One-slide deck with a single textbox (shapes id 1=group, 2=textbox).
fn deck_1slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml(false));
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
        "ppt/slides/_rels/slideLayout1.xml.rels".into(),
        layout_rels_xml(),
    );
    m.insert("ppt/slideMasters/slideMaster1.xml".into(), master_xml());
    m.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".into(),
        master_rels_xml(),
    );
    build_zip(&m)
}

/// Two-slide deck (textbox on each slide).
fn deck_2slide() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), {
        let mut s = String::from_utf8_lossy(&ct_xml(false)).into_owned();
        let end = s.rfind("</Types>").unwrap();
        s.insert_str(
            end,
            r#"<Override PartName="/ppt/slides/slide2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>"#,
        );
        s.into_bytes()
    });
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

/// One-slide deck carrying a 2x3 graphicFrame table (id=2).
fn deck_1slide_table() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml(false));
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert("ppt/presentation.xml".into(), pres_xml(&[(256, "rId1")]));
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml")]),
    );
    m.insert("ppt/slides/slide1.xml".into(), table_slide_xml());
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

/// One-slide deck with a picture (rId2 -> private image1.png).
fn deck_pic_media() -> Vec<u8> {
    let mut m: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    m.insert("[Content_Types].xml".into(), ct_xml(true));
    m.insert("_rels/.rels".into(), root_rels_xml());
    m.insert("ppt/presentation.xml".into(), pres_xml(&[(256, "rId1")]));
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml")]),
    );
    m.insert(
        "ppt/slides/slide1.xml".into(),
        pic_slide_xml("Pic Slide", "rId2"),
    );
    m.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        slide_rels_xml(&[
            ("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", "image", "../media/image1.png"),
        ]),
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
    let mut m = zip_parts(&deck_pic_media());
    m.insert(
        "ppt/presentation.xml".into(),
        pres_xml(&[(256, "rId1"), (257, "rId2")]),
    );
    m.insert(
        "ppt/_rels/presentation.xml.rels".into(),
        pres_rels_xml(&[("rId1", "slide1.xml"), ("rId2", "slide2.xml")]),
    );
    m.insert(
        "ppt/slides/slide2.xml".into(),
        pic_slide_xml("Pic Slide Two", "rId2"),
    );
    m.insert(
        "ppt/slides/_rels/slide2.xml.rels".into(),
        slide_rels_xml(&[
            ("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml"),
            ("rId2", "image", "../media/image1.png"),
        ]),
    );
    let ct = String::from_utf8_lossy(&m["[Content_Types].xml"]).into_owned();
    m.insert(
        "[Content_Types].xml".into(),
        ct.replace(
            "</Types>",
            r#"<Override PartName="/ppt/slides/slide2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/></Types>"#,
        )
        .into_bytes(),
    );
    build_zip(&m)
}

// ---------------------------------------------------------------------------
// PptxAddShape
// ---------------------------------------------------------------------------

#[test]
fn add_shape_textbox_defaults() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "textbox".into(),
            preset: None,
            text: None,
            runs: None,
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "add_shape textbox defaults",
    );

    assert_ne!(out, deck, "output bytes must differ from input");
    let slide = part_text(&out, "ppt/slides/slide1.xml");

    // New shape appended to spTree with a unique cNvPr id (max=2 -> 3).
    assert_eq!(
        slide.matches(r#"<p:cNvPr id="3""#).count(),
        1,
        "new cNvPr id must be unique: {}",
        slide
    );
    assert!(
        slide.contains(r#"name="TextBox 3""#),
        "default name: {}",
        slide
    );
    // Textbox marker + rect geometry.
    assert!(
        slide.contains(r#"<p:cNvSpPr txBox="1"/>"#),
        "txBox marker: {}",
        slide
    );
    assert!(
        slide.contains(r#"<a:prstGeom prst="rect"><a:avLst/></a:prstGeom>"#),
        "rect prstGeom: {}",
        slide
    );
    // Default geometry EMU: x=914400 y=914400, 3200400x365760.
    assert!(
        slide.contains(r#"<a:off x="914400" y="914400"/>"#),
        "default off: {}",
        slide
    );
    assert!(
        slide.contains(r#"<a:ext cx="3200400" cy="365760"/>"#),
        "default ext: {}",
        slide
    );
    // No text -> one empty paragraph (bodyPr + lstStyle + p).
    assert!(
        slide.contains("<a:lstStyle/><a:p/>"),
        "empty para: {}",
        slide
    );
}

#[test]
fn add_shape_autoshape_preset_and_alias() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "autoshape".into(),
            preset: Some("roundRect".into()),
            text: Some("Hi".into()),
            runs: None,
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "add_shape autoshape",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        slide.contains(r#"<a:prstGeom prst="roundRect">"#),
        "preset geometry: {}",
        slide
    );
    // The original textbox keeps the only txBox marker; the autoshape adds none.
    assert_eq!(
        slide.matches(r#"txBox="1""#).count(),
        1,
        "autoshape must not add a txBox marker: {}",
        slide
    );
    // Autoshape default geometry: 9144002.
    assert!(
        slide.contains(r#"<a:ext cx="914400" cy="914400"/>"#),
        "autoshape default ext: {}",
        slide
    );
    // text -> one plain run.
    assert!(slide.contains("<a:t>Hi</a:t>"), "{}", slide);

    // "shape" alias for autoshape.
    let out2 = apply_ok(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "shape".into(),
            preset: Some("ellipse".into()),
            text: None,
            runs: None,
            name: Some("My Ellipse".into()),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "add_shape shape alias",
    );
    let slide2 = part_text(&out2, "ppt/slides/slide1.xml");
    assert!(slide2.contains(r#"prst="ellipse""#), "{}", slide2);
    assert!(slide2.contains(r#"name="My Ellipse""#), "{}", slide2);
}

#[test]
fn add_shape_unknown_kind() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "blob".into(),
            preset: None,
            text: None,
            runs: None,
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "OOX-E-062",
        "add_shape unknown kind",
    );
}

#[test]
fn add_shape_runs_precedence_and_formatting() {
    let deck = deck_1slide();
    let runs = vec![
        RichRun {
            text: "Bold".into(),
            bold: true,
            italic: false,
            underline: Some(true),
            font_name: Some("Inter".into()),
            font_size_pt: Some(14.0),
            color: Some("#E2483A".into()),
        },
        RichRun {
            text: " plain".into(),
            bold: false,
            italic: true,
            underline: None,
            font_name: None,
            font_size_pt: None,
            color: None,
        },
    ];
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "textbox".into(),
            preset: None,
            text: Some("IGNORED -- runs win".into()),
            runs: Some(runs),
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }],
        "add_shape runs",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        !slide.contains("IGNORED"),
        "runs must win over text: {}",
        slide
    );
    assert!(slide.contains("<a:t>Bold</a:t>"), "{}", slide);
    assert!(slide.contains("<a:t> plain</a:t>"), "{}", slide);
    // Formatted run: rPr carries lang, sz (hundredths), b, i, u; solidFill
    // BEFORE latin (CT_TextCharacterProperties sequence).
    let rpr_start = slide
        .find("<a:rPr ")
        .expect("rPr present for formatted run");
    let rpr_end = slide.find("</a:rPr>").expect("rPr closed") + "</a:rPr>".len();
    let rpr = &slide[rpr_start..rpr_end];
    assert!(rpr.contains(r#"lang="en-US""#), "rPr lang: {}", rpr);
    assert!(rpr.contains(r#"sz="1400""#), "rPr sz: {}", rpr);
    assert!(rpr.contains(r#"b="1""#), "rPr bold: {}", rpr);
    assert!(rpr.contains(r#"u="sng""#), "rPr underline: {}", rpr);
    assert!(
        rpr.contains(r#"<a:srgbClr val="E2483A"/>"#),
        "rPr color: {}",
        rpr
    );
    assert!(
        rpr.contains(r#"<a:latin typeface="Inter"/>"#),
        "rPr latin: {}",
        rpr
    );
    let fill_at = rpr.find("<a:solidFill>").expect("solidFill in rPr");
    let latin_at = rpr.find("<a:latin ").expect("latin in rPr");
    assert!(fill_at < latin_at, "solidFill must precede latin: {}", rpr);
    // Plain run: no b/u attrs, italic only.
    assert!(
        slide.contains(r#"<a:rPr i="1" lang="en-US"/>"#),
        "{}",
        slide
    );
}

#[test]
fn add_shape_geometry_fill_line() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddShape {
            slide_id: "0".into(),
            kind: "autoshape".into(),
            preset: None,
            text: None,
            runs: None,
            name: None,
            x_pt: Some(72.0),
            y_pt: Some(36.0),
            width_pt: Some(200.0),
            height_pt: Some(100.0),
            fill_color: Some("#101A2E".into()),
            line_color: Some("#93A0B8".into()),
            line_width_pt: Some(2.5),
        }],
        "add_shape geometry/fill/line",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // 72pt = 914400 EMU, 36pt = 457200, 200pt = 2540000, 100pt = 1270000.
    assert!(
        slide.contains(r#"<a:off x="914400" y="457200"/>"#),
        "pt->EMU off: {}",
        slide
    );
    assert!(
        slide.contains(r#"<a:ext cx="2540000" cy="1270000"/>"#),
        "pt->EMU ext: {}",
        slide
    );
    // spPr sequence: xfrm, prstGeom, solidFill, ln.
    let sp_pr_start = slide.rfind("<p:spPr>").expect("spPr");
    let sp_pr_rest = &slide[sp_pr_start..];
    let sp_pr_end = sp_pr_rest.find("</p:spPr>").expect("/spPr") + "</p:spPr>".len();
    let sp_pr = &sp_pr_rest[..sp_pr_end];
    let geom_at = sp_pr.find("<a:prstGeom").expect("prstGeom");
    let fill_at = sp_pr.find("<a:solidFill>").expect("fill");
    let ln_at = sp_pr.find("<a:ln ").expect("ln");
    assert!(
        geom_at < fill_at && fill_at < ln_at,
        "spPr order: {}",
        sp_pr
    );
    assert!(
        sp_pr.contains(r#"<a:srgbClr val="101A2E"/>"#),
        "fill color: {}",
        sp_pr
    );
    assert!(
        sp_pr.contains(r#"<a:ln w="31750">"#),
        "line width 2.5pt: {}",
        sp_pr
    );
    assert!(
        sp_pr.contains(r#"<a:srgbClr val="93A0B8"/>"#),
        "line color: {}",
        sp_pr
    );
}

// ---------------------------------------------------------------------------
// PptxDeleteShape
// ---------------------------------------------------------------------------

#[test]
fn delete_shape_removes_node() {
    let deck = deck_2slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "2".into(),
        }],
        "delete_shape by id",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains(r#"id="2""#), "shape node gone: {}", slide);
    assert!(!slide.contains("Slide One"), "shape text gone: {}", slide);
    // The group properties (id=1) must survive.
    assert!(
        slide.contains(r#"<p:cNvPr id="1""#),
        "group props intact: {}",
        slide
    );
    // Slide2 untouched.
    let slide2 = part_text(&out, "ppt/slides/slide2.xml");
    assert!(slide2.contains("Slide Two"), "{}", slide2);
}

#[test]
fn delete_shape_picture_cascades_media_corpus() {
    // image-textwrap-pptx-001: slide1 has Picture 1 (id=2, blip rId2 ->
    // ../media/image1.png) and TextBox 2 (id=3).
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "2".into(),
        }],
        "delete_shape pic cascade (corpus)",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains("<p:pic>"), "pic node gone: {}", slide);
    assert!(!slide.contains("r:embed"), "blip rel ref gone: {}", slide);
    // The textbox survives.
    assert!(slide.contains(r#"id="3""#), "textbox survives: {}", slide);
    // Image rel removed from the slide part; media part cascaded away.
    let rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
    assert!(!rels.contains("rId2"), "image rel removed: {}", rels);
    assert!(!rels.contains("/image"), "no image rel remains: {}", rels);
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_none(),
        "unreferenced media cascaded away"
    );
    // Layout rel intact (slide still valid).
    assert!(rels.contains("slideLayout"), "layout rel intact: {}", rels);
}

#[test]
fn delete_shape_shared_media_kept() {
    // Two slides reference the same image1.png; deleting the picture from
    // slide1 must NOT delete the media part (slide2 still references it).
    let deck = deck_shared_media();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "4".into(),
        }],
        "delete_shape shared media kept",
    );
    let slide1 = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        !slide1.contains("<p:pic>"),
        "pic gone from slide1: {}",
        slide1
    );
    assert!(
        part_bytes(&out, "ppt/media/image1.png").is_some(),
        "shared media must survive"
    );
    let rels2 = part_text(&out, "ppt/slides/_rels/slide2.xml.rels");
    assert!(rels2.contains("rId2"), "slide2 image rel intact: {}", rels2);
    let slide2 = part_text(&out, "ppt/slides/slide2.xml");
    assert!(
        slide2.contains("<p:pic>"),
        "slide2 pic untouched: {}",
        slide2
    );
}

#[test]
fn delete_shape_unknown_id() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "99".into(),
        }],
        "OOX-E-041",
        "delete_shape unknown id",
    );
}

#[test]
fn delete_shape_tree_root_guard() {
    // shape_id "1" names the spTree group-properties cNvPr (id=1 on every
    // slide) -- deleting it would corrupt the tree; must be refused with
    // OOX-E-063, never removed.
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "1".into(),
        }],
        "OOX-E-063",
        "delete_shape group-props guard",
    );
}

#[test]
fn delete_last_shape_allowed() {
    // A slide may legitimately end up with zero shapes.
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteShape {
            slide_id: "0".into(),
            shape_id: "2".into(),
        }],
        "delete last shape",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains("<p:sp>"), "no sp left: {}", slide);
    assert!(slide.contains("<p:spTree>"), "spTree intact: {}", slide);
    assert!(
        slide.contains("<p:nvGrpSpPr>"),
        "group props intact: {}",
        slide
    );
}

// ---------------------------------------------------------------------------
// PptxAddTable
// ---------------------------------------------------------------------------

#[test]
fn add_table_structure_and_data() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 2,
            cols: 3,
            data: Some(vec![
                vec!["a".into(), "b".into(), "c".into()],
                vec!["d".into(), "e".into(), "f".into()],
            ]),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "add_table 2x3",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // graphicFrame with a table data uri.
    assert!(slide.contains("<p:graphicFrame>"), "{}", slide);
    assert!(
        slide.contains("application/vnd.openxmlformats-officedocument/drawingml/2006/table")
            || slide.contains("http://schemas.openxmlformats.org/drawingml/2006/table"),
        "table data uri: {}",
        slide
    );
    assert!(slide.contains("<a:tbl>"), "tbl present: {}", slide);
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        3,
        "3 gridCols: {}",
        slide
    );
    assert_eq!(slide.matches("<a:tr ").count(), 2, "2 rows: {}", slide);
    assert_eq!(slide.matches("<a:tc>").count(), 6, "6 cells: {}", slide);
    for t in ["a", "b", "c", "d", "e", "f"] {
        assert!(
            slide.contains(&format!("<a:t>{}</a:t>", t)),
            "cell {} missing",
            t
        );
    }
    // New shape id unique (max=2 -> 3).
    assert_eq!(
        slide.matches(r#"<p:cNvPr id="3""#).count(),
        1,
        "unique id: {}",
        slide
    );
}

#[test]
fn add_table_geometry_defaults() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 2,
            cols: 3,
            data: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "add_table defaults",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // Defaults: off 914400/914400; total w 5486400 split evenly (1828800x3);
    // row h 370205 each -> ext cy 740410.
    assert!(
        slide.contains(r#"<a:off x="914400" y="914400"/>"#),
        "{}",
        slide
    );
    assert!(
        slide.contains(r#"<a:ext cx="5486400" cy="740410"/>"#),
        "default ext: {}",
        slide
    );
    assert_eq!(
        slide.matches(r#"<a:gridCol w="1828800"/>"#).count(),
        3,
        "even column split: {}",
        slide
    );
    assert_eq!(
        slide.matches(r#"<a:tr h="370205">"#).count(),
        2,
        "default row height: {}",
        slide
    );

    // Explicit width replaces the total and splits evenly (300pt = 3810000
    // -> 1270000 each).
    let out2 = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 1,
            cols: 3,
            data: None,
            x_pt: Some(10.0),
            y_pt: Some(20.0),
            width_pt: Some(300.0),
            height_pt: Some(30.0),
        }],
        "add_table explicit geometry",
    );
    let slide2 = part_text(&out2, "ppt/slides/slide1.xml");
    assert!(
        slide2.contains(r#"<a:off x="127000" y="254000"/>"#),
        "pt->EMU off: {}",
        slide2
    );
    assert!(
        slide2.contains(r#"<a:ext cx="3810000" cy="381000"/>"#),
        "pt->EMU ext: {}",
        slide2
    );
    assert_eq!(
        slide2.matches(r#"<a:gridCol w="1270000"/>"#).count(),
        3,
        "explicit width split: {}",
        slide2
    );
}

#[test]
fn add_table_data_exceeds_grid() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 1,
            cols: 2,
            data: Some(vec![vec!["a".into(), "b".into(), "c".into()]]),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "OOX-E-064",
        "add_table data too wide",
    );
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 1,
            cols: 2,
            data: Some(vec![vec!["a".into()], vec!["b".into()]]),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "OOX-E-064",
        "add_table data too tall",
    );
}

#[test]
fn add_table_zero_rows_or_cols() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 0,
            cols: 3,
            data: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "OOX-E-065",
        "add_table zero rows",
    );
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTable {
            slide_id: "0".into(),
            rows: 2,
            cols: 0,
            data: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "OOX-E-065",
        "add_table zero cols",
    );
}

// ---------------------------------------------------------------------------
// PptxDeleteTable
// ---------------------------------------------------------------------------

#[test]
fn delete_table_first_by_default() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteTable {
            slide_id: "0".into(),
            shape_id: None,
        }],
        "delete_table default",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains("<p:graphicFrame>"), "frame gone: {}", slide);
    assert!(!slide.contains("<a:tbl>"), "tbl gone: {}", slide);
    assert!(slide.contains("<p:spTree>"), "spTree intact: {}", slide);
}

#[test]
fn delete_table_by_shape_id() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxDeleteTable {
            slide_id: "0".into(),
            shape_id: Some("2".into()),
        }],
        "delete_table by id",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains("<a:tbl>"), "tbl gone: {}", slide);
}

#[test]
fn delete_table_none_present() {
    // deck_1slide has no table at all.
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteTable {
            slide_id: "0".into(),
            shape_id: None,
        }],
        "OOX-E-042",
        "delete_table no table on slide",
    );
}

#[test]
fn delete_table_shape_without_tbl() {
    // Target resolves but carries no a:tbl.
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxDeleteTable {
            slide_id: "0".into(),
            shape_id: Some("2".into()),
        }],
        "OOX-E-066",
        "delete_table shape without tbl",
    );
}

// ---------------------------------------------------------------------------
// PptxAddTableRow
// ---------------------------------------------------------------------------

#[test]
fn add_table_row_append_with_data() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: None,
            position: None,
            data: Some(vec!["x".into(), "y".into(), "z".into()]),
        }],
        "add_table_row append",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(slide.matches("<a:tr ").count(), 3, "3 rows: {}", slide);
    // Grid untouched (still 3 cols).
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        3,
        "grid untouched: {}",
        slide
    );
    // New row carries the data; old cell text did not survive the clone.
    let last_tr_start = slide.rfind("<a:tr ").expect("last tr");
    let last_tr = &slide[last_tr_start..];
    for t in ["x", "y", "z"] {
        assert!(
            last_tr.contains(&format!("<a:t>{}</a:t>", t)),
            "data {} missing: {}",
            t,
            last_tr
        );
    }
    assert!(
        !last_tr.contains("R0C0") && !last_tr.contains("R1C2"),
        "stale text cleared: {}",
        last_tr
    );
    // Cloned cells keep their tcPr (style parity) -- the fixture tcPr is empty,
    // so assert the element is present in the new row.
    assert!(
        last_tr.contains("<a:tcPr"),
        "tcPr kept on clone: {}",
        last_tr
    );
    // CT_TableCell order preserved in the new row: txBody BEFORE tcPr.
    let tx_at = last_tr.find("<a:txBody>").expect("txBody");
    let tcpr_at = last_tr.find("<a:tcPr").expect("tcPr");
    assert!(tx_at < tcpr_at, "txBody must precede tcPr: {}", last_tr);
}

#[test]
fn add_table_row_position_insert() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: None,
            position: Some(0),
            data: Some(vec!["first".into(), "row".into(), "!".into()]),
        }],
        "add_table_row insert at 0",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(slide.matches("<a:tr ").count(), 3, "3 rows: {}", slide);
    // Insert-BEFORE semantics: the new row is the FIRST tr in the document.
    let first_tr_at = slide.find("<a:tr ").expect("first tr");
    let first_tr_end = slide.find("</a:tr>").expect("/tr") + "</a:tr>".len();
    let first_tr = &slide[first_tr_at..first_tr_end];
    assert!(
        first_tr.contains("<a:t>first</a:t>"),
        "new row first: {}",
        first_tr
    );
    assert!(
        !first_tr.contains("R0C0"),
        "clone source text cleared: {}",
        first_tr
    );
}

#[test]
fn add_table_row_out_of_range_appends() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: None,
            position: Some(99),
            data: Some(vec!["end".into()]),
        }],
        "add_table_row out-of-range position appends",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(slide.matches("<a:tr ").count(), 3, "3 rows: {}", slide);
    let last_tr_start = slide.rfind("<a:tr ").expect("last tr");
    let last_tr = &slide[last_tr_start..];
    assert!(
        last_tr.contains("<a:t>end</a:t>"),
        "appended at end: {}",
        last_tr
    );
}

#[test]
fn add_table_row_data_exceeds_cols() {
    let deck = deck_1slide_table();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: None,
            position: None,
            data: Some(vec!["a".into(), "b".into(), "c".into(), "d".into()]),
        }],
        "OOX-E-067",
        "add_table_row data exceeds cols",
    );
}

#[test]
fn add_table_row_no_table() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: None,
            position: None,
            data: None,
        }],
        "OOX-E-042",
        "add_table_row no table on slide",
    );
    // Shape resolves but carries no tbl.
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTableRow {
            slide_id: "0".into(),
            shape_id: Some("2".into()),
            position: None,
            data: None,
        }],
        "OOX-E-066",
        "add_table_row shape without tbl",
    );
}

// ---------------------------------------------------------------------------
// PptxAddTableCol
// ---------------------------------------------------------------------------

#[test]
fn add_table_col_append_invariant() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableCol {
            slide_id: "0".into(),
            shape_id: None,
            position: None,
            width_pt: None,
        }],
        "add_table_col append",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // Invariant: gridCol count == tc count in EVERY row.
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        4,
        "4 gridCols: {}",
        slide
    );
    for tr in slide.match_indices("<a:tr ").map(|(i, _)| i) {
        let end = slide[tr..].find("</a:tr>").expect("/tr") + tr + "</a:tr>".len();
        let tr_xml = &slide[tr..end];
        assert_eq!(
            tr_xml.matches("<a:tc>").count(),
            4,
            "every row must have 4 tc: {}",
            tr_xml
        );
    }
    // Default added-column width: 96pt = 1219200 EMU, appended last.
    assert!(
        slide.contains(r#"<a:gridCol w="1219200"/>"#),
        "default col width: {}",
        slide
    );
    let grid_start = slide.find("<a:tblGrid>").expect("tblGrid");
    let grid_end = slide.find("</a:tblGrid>").expect("/tblGrid") + "</a:tblGrid>".len();
    let grid = &slide[grid_start..grid_end];
    assert!(
        grid.rfind(r#"w="1219200""#).expect("new width in grid")
            > grid.find("w=\"1828800\"").expect("orig width"),
        "new gridCol appended last: {}",
        grid
    );
    // New tcs are txBody-reset (no stale text from the clone source).
    for tr in slide.match_indices("<a:tr ").map(|(i, _)| i) {
        let end = slide[tr..].find("</a:tr>").expect("/tr") + tr + "</a:tr>".len();
        let tr_xml = &slide[tr..end];
        assert_eq!(
            tr_xml.matches("<a:t>").count(),
            3,
            "only the 3 original texts survive (new tc empty): {}",
            tr_xml
        );
    }
}

#[test]
fn add_table_col_position_and_width() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableCol {
            slide_id: "0".into(),
            shape_id: None,
            position: Some(1),
            width_pt: Some(50.0),
        }],
        "add_table_col position 1 width 50pt",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        4,
        "4 gridCols: {}",
        slide
    );
    // 50pt = 635000 EMU at grid index 1 (between the two 1828800s).
    let grid_start = slide.find("<a:tblGrid>").expect("tblGrid");
    let grid_end = slide.find("</a:tblGrid>").expect("/tblGrid") + "</a:tblGrid>".len();
    let grid = &slide[grid_start..grid_end];
    let cols: Vec<&str> = grid
        .match_indices("<a:gridCol ")
        .map(|(i, _)| {
            let end = grid[i..].find("/>").expect("/>") + i + 2;
            &grid[i..end]
        })
        .collect();
    assert_eq!(cols.len(), 4, "4 gridCol entries: {:?}", cols);
    assert_eq!(
        cols[1], r#"<a:gridCol w="635000"/>"#,
        "inserted at index 1: {:?}",
        cols
    );
    // Every row gained a tc at the same index (4 tc per row).
    for tr in slide.match_indices("<a:tr ").map(|(i, _)| i) {
        let end = slide[tr..].find("</a:tr>").expect("/tr") + tr + "</a:tr>".len();
        assert_eq!(
            slide[tr..end].matches("<a:tc>").count(),
            4,
            "row tc count: {}",
            &slide[tr..end]
        );
    }
}

#[test]
fn add_table_col_out_of_range() {
    let deck = deck_1slide_table();
    // Table has 3 cols; position 4 is beyond the append slot (3) -> refused.
    apply_err(
        &deck,
        vec![PatchOp::PptxAddTableCol {
            slide_id: "0".into(),
            shape_id: None,
            position: Some(4),
            width_pt: None,
        }],
        "OOX-E-068",
        "add_table_col position out of range",
    );
    // position == col_count (3) is the append slot -- allowed.
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddTableCol {
            slide_id: "0".into(),
            shape_id: None,
            position: Some(3),
            width_pt: None,
        }],
        "add_table_col position == col_count appends",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        4,
        "4 gridCols: {}",
        slide
    );
}

// ---------------------------------------------------------------------------
// PptxSetTableCellProps
// ---------------------------------------------------------------------------

#[test]
fn set_cell_fill_valign_margins() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxSetTableCellProps {
            slide_id: "0".into(),
            shape_id: None,
            row: 0,
            col: 0,
            fill_color: Some("#FF0000".into()),
            bold: None,
            italic: None,
            font_size_pt: None,
            color: None,
            valign: Some("center".into()),
            margin_top_pt: Some(0.1),
            margin_bottom_pt: Some(0.2),
            margin_left_pt: Some(0.3),
            margin_right_pt: Some(0.4),
        }],
        "set_cell fill/valign/margins",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // tcPr carries fill + anchor + margins; CT_TableCell order: txBody then tcPr.
    let tc_at = slide.find("<a:tc>").expect("tc");
    let tc_end = slide[tc_at..].find("</a:tc>").expect("/tc") + tc_at + "</a:tc>".len();
    let tc = &slide[tc_at..tc_end];
    let tx_at = tc.find("<a:txBody>").expect("txBody");
    let tcpr_at = tc.find("<a:tcPr").expect("tcPr");
    assert!(tx_at < tcpr_at, "tcPr after txBody: {}", tc);
    assert!(
        tc.contains(r#"<a:srgbClr val="FF0000"/>"#),
        "fill color: {}",
        tc
    );
    assert!(
        tc.contains(r#"anchor="ctr""#),
        "valign center -> anchor ctr: {}",
        tc
    );
    // Margins in EMU: 0.1pt=1270, 0.2pt=2540, 0.3pt=3810, 0.4pt=5080.
    assert!(tc.contains(r#"marT="1270""#), "marT: {}", tc);
    assert!(tc.contains(r#"marB="2540""#), "marB: {}", tc);
    assert!(tc.contains(r#"marL="3810""#), "marL: {}", tc);
    assert!(tc.contains(r#"marR="5080""#), "marR: {}", tc);
    // Only cell (0,0) changed -- cell (0,1) untouched.
    let tc1_at = slide.find("</a:tc>").expect("first tc end");
    let rest = &slide[tc1_at..];
    let tc1_end = rest.find("</a:tc>").expect("second tc end") + "</a:tc>".len();
    let tc1 = &rest[..tc1_end];
    assert!(!tc1.contains("anchor="), "other cell untouched: {}", tc1);
}

#[test]
fn set_cell_valign_aliases() {
    let deck = deck_1slide_table();
    for (input, expected) in [
        ("t", r#"anchor="t""#),
        ("b", r#"anchor="b""#),
        ("CTR", r#"anchor="ctr""#),
        ("BOTTOM", r#"anchor="b""#),
    ] {
        let out = apply_ok(
            &deck,
            vec![PatchOp::PptxSetTableCellProps {
                slide_id: "0".into(),
                shape_id: None,
                row: 1,
                col: 2,
                fill_color: None,
                bold: None,
                italic: None,
                font_size_pt: None,
                color: None,
                valign: Some(input.into()),
                margin_top_pt: None,
                margin_bottom_pt: None,
                margin_left_pt: None,
                margin_right_pt: None,
            }],
            &format!("set_cell valign alias {}", input),
        );
        let slide = part_text(&out, "ppt/slides/slide1.xml");
        assert!(slide.contains(expected), "alias {}: {}", input, slide);
    }
}

#[test]
fn set_cell_run_formatting() {
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxSetTableCellProps {
            slide_id: "0".into(),
            shape_id: None,
            row: 0,
            col: 1,
            fill_color: None,
            bold: Some(true),
            italic: None,
            font_size_pt: Some(14.0),
            color: Some("#E2483A".into()),
            valign: None,
            margin_top_pt: None,
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
        }],
        "set_cell run formatting",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // The run in cell (0,1) ("R0C1") gained an rPr with b/sz + solidFill.
    let rpr_start = slide.find("<a:rPr ").expect("rPr created on run");
    let rpr_end = slide.find("</a:rPr>").expect("/rPr") + "</a:rPr>".len();
    let rpr = &slide[rpr_start..rpr_end];
    assert!(rpr.contains(r#"b="1""#), "bold: {}", rpr);
    assert!(rpr.contains(r#"sz="1400""#), "size: {}", rpr);
    assert!(
        rpr.contains(r#"<a:srgbClr val="E2483A"/>"#),
        "color: {}",
        rpr
    );
    // Other cells' runs untouched (no rPr there).
    assert_eq!(
        slide.matches("<a:rPr ").count(),
        1,
        "only one run formatted: {}",
        slide
    );
}

#[test]
fn set_cell_zero_runs_noop() {
    // A cell whose paragraph has zero runs: formatting fields are a documented
    // no-op -- never an error. Add a row WITHOUT data first (cloned rows reset
    // to empty paragraphs), then format a cell of that row.
    let deck = deck_1slide_table();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddTableRow {
                slide_id: "0".into(),
                shape_id: None,
                position: None,
                data: None,
            },
            PatchOp::PptxSetTableCellProps {
                slide_id: "0".into(),
                shape_id: None,
                row: 2,
                col: 0,
                fill_color: Some("#00FF00".into()),
                bold: Some(true),
                italic: Some(true),
                font_size_pt: Some(10.0),
                color: Some("#0000FF".into()),
                valign: None,
                margin_top_pt: None,
                margin_bottom_pt: None,
                margin_left_pt: None,
                margin_right_pt: None,
            },
        ],
        "set_cell zero-run no-op",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // Fill still applied on the zero-run cell.
    assert!(
        slide.contains(r#"<a:srgbClr val="00FF00"/>"#),
        "fill applied: {}",
        slide
    );
    // No rPr was invented for the empty cell.
    assert_eq!(
        slide.matches("<a:rPr ").count(),
        0,
        "no rPr on zero runs: {}",
        slide
    );
}

#[test]
fn set_cell_out_of_range() {
    let deck = deck_1slide_table();
    apply_err(
        &deck,
        vec![PatchOp::PptxSetTableCellProps {
            slide_id: "0".into(),
            shape_id: None,
            row: 5,
            col: 0,
            fill_color: Some("#FF0000".into()),
            bold: None,
            italic: None,
            font_size_pt: None,
            color: None,
            valign: None,
            margin_top_pt: None,
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
        }],
        "OOX-E-042",
        "set_cell row out of range",
    );
    apply_err(
        &deck,
        vec![PatchOp::PptxSetTableCellProps {
            slide_id: "0".into(),
            shape_id: None,
            row: 0,
            col: 9,
            fill_color: Some("#FF0000".into()),
            bold: None,
            italic: None,
            font_size_pt: None,
            color: None,
            valign: None,
            margin_top_pt: None,
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
        }],
        "OOX-E-042",
        "set_cell col out of range",
    );
}

#[test]
fn set_cell_unknown_valign() {
    let deck = deck_1slide_table();
    apply_err(
        &deck,
        vec![PatchOp::PptxSetTableCellProps {
            slide_id: "0".into(),
            shape_id: None,
            row: 0,
            col: 0,
            fill_color: None,
            bold: None,
            italic: None,
            font_size_pt: None,
            color: None,
            valign: Some("middle".into()),
            margin_top_pt: None,
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
        }],
        "OOX-E-069",
        "set_cell unknown valign",
    );
}

// ---------------------------------------------------------------------------
// PptxAddRunText
// ---------------------------------------------------------------------------

#[test]
fn add_run_text_append() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddRunText {
            slide_id: "0".into(),
            shape_id: "2".into(),
            runs: vec![RichRun {
                text: " + more".into(),
                bold: false,
                italic: false,
                underline: None,
                font_name: None,
                font_size_pt: None,
                color: None,
            }],
            replace: None,
        }],
        "add_run_text append",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // Appended to the LAST paragraph: original text survives, run added after.
    let only_at = slide.find("<a:t>Only</a:t>").expect("original text");
    let more_at = slide.find("<a:t> + more</a:t>").expect("appended run");
    assert!(only_at < more_at, "append order: {}", slide);
    assert_eq!(
        slide.matches("<a:p>").count(),
        1,
        "still one paragraph: {}",
        slide
    );
}

#[test]
fn add_run_text_replace() {
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxAddRunText {
            slide_id: "0".into(),
            shape_id: "2".into(),
            runs: vec![
                RichRun {
                    text: "New".into(),
                    bold: true,
                    italic: false,
                    underline: None,
                    font_name: None,
                    font_size_pt: None,
                    color: None,
                },
                RichRun {
                    text: " text".into(),
                    bold: false,
                    italic: false,
                    underline: None,
                    font_name: None,
                    font_size_pt: None,
                    color: None,
                },
            ],
            replace: Some(true),
        }],
        "add_run_text replace",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(!slide.contains("Only"), "old text gone: {}", slide);
    assert!(slide.contains("<a:t>New</a:t>"), "new text: {}", slide);
    assert!(slide.contains("<a:t> text</a:t>"), "second run: {}", slide);
    assert_eq!(
        slide.matches("<a:p>").count(),
        1,
        "ONE paragraph after replace: {}",
        slide
    );
}

#[test]
fn add_run_text_empty_refused() {
    let deck = deck_1slide();
    apply_err(
        &deck,
        vec![PatchOp::PptxAddRunText {
            slide_id: "0".into(),
            shape_id: "2".into(),
            runs: vec![],
            replace: None,
        }],
        "OOX-E-070",
        "add_run_text empty runs",
    );
}

// ---------------------------------------------------------------------------
// PptxSetPictureCrop
// ---------------------------------------------------------------------------

#[test]
fn set_picture_crop_corpus_insert_and_merge() {
    // image-textwrap-pptx-001: Picture 1 (id=2) blip rId2.
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    let out = apply_ok(
        &deck,
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "2".into(),
            crop_left: Some(0.1),
            crop_right: None,
            crop_top: None,
            crop_bottom: None,
        }],
        "set_picture_crop corpus",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // srcRect sits immediately after the blip, before stretch, with
    // thousandths-of-percent values (0.1 -> 10000).
    assert!(
        slide.contains(r#"r:embed="rId2"/><a:srcRect l="10000"/><a:stretch>"#)
            || slide.contains(r#"<a:srcRect l="10000"/>"#),
        "srcRect after blip: {}",
        slide
    );
    let blip_at = slide.find("<a:blip ").expect("blip");
    let src_at = slide.find("<a:srcRect").expect("srcRect");
    let stretch_at = slide.find("<a:stretch>").expect("stretch");
    assert!(
        blip_at < src_at && src_at < stretch_at,
        "CT_BlipFillProperties order blip->srcRect->stretch: {}",
        slide
    );

    // Second call merges: crop_top added, crop_left preserved.
    let out2 = apply_ok(
        &out,
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "2".into(),
            crop_left: None,
            crop_right: None,
            crop_top: Some(0.25),
            crop_bottom: None,
        }],
        "set_picture_crop merge",
    );
    let slide2 = part_text(&out2, "ppt/slides/slide1.xml");
    assert_eq!(
        slide2.matches("<a:srcRect").count(),
        1,
        "single srcRect merged: {}",
        slide2
    );
    assert!(
        slide2.contains(r#"l="10000""#) && slide2.contains(r#"t="25000""#),
        "merged attrs: {}",
        slide2
    );
}

#[test]
fn set_picture_crop_out_of_range() {
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    for (field, val) in [
        ("left", -0.1),
        ("top", 1.5),
        ("right", -0.001),
        ("bottom", 2.0),
    ] {
        let op = match field {
            "left" => PatchOp::PptxSetPictureCrop {
                slide_id: "0".into(),
                shape_id: "2".into(),
                crop_left: Some(val),
                crop_right: None,
                crop_top: None,
                crop_bottom: None,
            },
            "top" => PatchOp::PptxSetPictureCrop {
                slide_id: "0".into(),
                shape_id: "2".into(),
                crop_left: None,
                crop_right: None,
                crop_top: Some(val),
                crop_bottom: None,
            },
            "right" => PatchOp::PptxSetPictureCrop {
                slide_id: "0".into(),
                shape_id: "2".into(),
                crop_left: None,
                crop_right: Some(val),
                crop_top: None,
                crop_bottom: None,
            },
            _ => PatchOp::PptxSetPictureCrop {
                slide_id: "0".into(),
                shape_id: "2".into(),
                crop_left: None,
                crop_right: None,
                crop_top: None,
                crop_bottom: Some(val),
            },
        };
        apply_err(
            &deck,
            vec![op],
            "OOX-E-072",
            &format!("set_picture_crop {} out of range", field),
        );
    }
}

#[test]
fn set_picture_crop_non_pic_target() {
    // TextBox 2 (id=3) is not a picture.
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    apply_err(
        &deck,
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "3".into(),
            crop_left: Some(0.1),
            crop_right: None,
            crop_top: None,
            crop_bottom: None,
        }],
        "OOX-E-071",
        "set_picture_crop non-pic target",
    );
}

#[test]
fn set_picture_crop_no_field_refused() {
    let deck = corpus_blob("image-textwrap-pptx-001.pptx");
    apply_err(
        &deck,
        vec![PatchOp::PptxSetPictureCrop {
            slide_id: "0".into(),
            shape_id: "2".into(),
            crop_left: None,
            crop_right: None,
            crop_top: None,
            crop_bottom: None,
        }],
        "OOX-E-073",
        "set_picture_crop no crop field",
    );
}

// ---------------------------------------------------------------------------
// Batch composition + IR round-trip
// ---------------------------------------------------------------------------

#[test]
fn batch_chain_shape_table_text() {
    // One batch exercising add -> mutate -> delete against the shared DOM:
    //   add_shape (id 3) -> add_table (id 4) -> add_table_row(id 4) ->
    //   add_table_col(id 4) -> add_run_text(id 2) -> set_table_cell_props(id 4)
    //   -> delete_shape(id 2). Later ops target shapes added EARLIER IN THE
    //   SAME BATCH (the DOM is shared and mutated in place).
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddShape {
                slide_id: "0".into(),
                kind: "textbox".into(),
                preset: None,
                text: Some("Chain TB".into()),
                runs: None,
                name: Some("Chain TB".into()),
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                fill_color: None,
                line_color: None,
                line_width_pt: None,
            },
            PatchOp::PptxAddTable {
                slide_id: "0".into(),
                rows: 2,
                cols: 2,
                data: Some(vec![
                    vec!["t".into(), "u".into()],
                    vec!["v".into(), "w".into()],
                ]),
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
            },
            PatchOp::PptxAddTableRow {
                slide_id: "0".into(),
                shape_id: Some("4".into()),
                position: None,
                data: Some(vec!["x".into(), "y".into()]),
            },
            PatchOp::PptxAddTableCol {
                slide_id: "0".into(),
                shape_id: Some("4".into()),
                position: None,
                width_pt: None,
            },
            PatchOp::PptxAddRunText {
                slide_id: "0".into(),
                shape_id: "3".into(),
                runs: vec![RichRun {
                    text: " appended".into(),
                    bold: true,
                    italic: false,
                    underline: None,
                    font_name: None,
                    font_size_pt: None,
                    color: None,
                }],
                replace: None,
            },
            PatchOp::PptxSetTableCellProps {
                slide_id: "0".into(),
                shape_id: Some("4".into()),
                row: 0,
                col: 0,
                fill_color: Some("#101A2E".into()),
                bold: None,
                italic: None,
                font_size_pt: None,
                color: None,
                valign: Some("center".into()),
                margin_top_pt: None,
                margin_bottom_pt: None,
                margin_left_pt: None,
                margin_right_pt: None,
            },
            PatchOp::PptxDeleteShape {
                slide_id: "0".into(),
                shape_id: "2".into(),
            },
        ],
        "batch chain",
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    // Chain TB (added in-batch, kept) with its text AND the in-batch run
    // append targeting that same in-batch shape.
    assert!(
        slide.contains("<a:t>Chain TB</a:t>"),
        "in-batch shape kept: {}",
        slide
    );
    assert!(
        slide.contains("<a:t> appended</a:t>"),
        "in-batch run append landed: {}",
        slide
    );
    // Original textbox deleted in-batch.
    assert!(!slide.contains("Only"), "original shape deleted: {}", slide);
    // Table: 2+1 rows x 2+1 cols, data + cell props landed.
    assert_eq!(slide.matches("<a:tr ").count(), 3, "3 rows: {}", slide);
    assert_eq!(
        slide.matches("<a:gridCol ").count(),
        3,
        "3 gridCols: {}",
        slide
    );
    for t in ["t", "u", "v", "w", "x", "y"] {
        assert!(
            slide.contains(&format!("<a:t>{}</a:t>", t)),
            "cell {} present: {}",
            t,
            slide
        );
    }
    assert!(
        slide.contains(r#"<a:srgbClr val="101A2E"/>"#),
        "cell fill: {}",
        slide
    );
    assert!(slide.contains(r#"anchor="ctr""#), "cell anchor: {}", slide);
    // Invariant held through the whole chain.
    for tr in slide.match_indices("<a:tr ").map(|(i, _)| i) {
        let end = slide[tr..].find("</a:tr>").expect("/tr") + tr + "</a:tr>".len();
        assert_eq!(
            slide[tr..end].matches("<a:tc>").count(),
            3,
            "row tc invariant: {}",
            &slide[tr..end]
        );
    }
}

#[test]
fn ir_roundtrip_surfaces_new_content() {
    // The writer's output must re-parse: new shape + new table surface in IR.
    let deck = deck_1slide();
    let out = apply_ok(
        &deck,
        vec![
            PatchOp::PptxAddShape {
                slide_id: "0".into(),
                kind: "textbox".into(),
                preset: None,
                text: Some("IR Shape".into()),
                runs: None,
                name: None,
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                fill_color: None,
                line_color: None,
                line_width_pt: None,
            },
            PatchOp::PptxAddTable {
                slide_id: "0".into(),
                rows: 1,
                cols: 2,
                data: Some(vec![vec!["cell-a".into(), "cell-b".into()]]),
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
            },
        ],
        "ir roundtrip inputs",
    );
    let pkg = parse_opc(&out).expect("output must parse");
    let rr = read_pptx(&pkg).expect("IR must re-parse");
    let pres: Presentation = serde_json::from_slice(&rr.ir).expect("IR deserialize");
    assert_eq!(pres.slides.len(), 1, "one slide");
    let slide = &pres.slides[0];
    // New textbox surfaces as a text element.
    assert!(
        slide
            .elements
            .iter()
            .any(|e| e.kind == SlideElementKind::Other("text".into())
                && e.text.as_deref().is_some_and(|t| t.contains("IR Shape"))),
        "new textbox in IR: {:?}",
        slide.elements
    );
    // New table surfaces as a Table element with its cell text.
    assert!(
        slide
            .elements
            .iter()
            .any(|e| e.kind == SlideElementKind::Table
                && e.text
                    .as_deref()
                    .is_some_and(|t| t.contains("cell-a") && t.contains("cell-b"))),
        "new table in IR: {:?}",
        slide.elements
    );
}

// ---------------------------------------------------------------------------
// G8/OD7 delete-family audit: the generic physical-id delete route is
// REFUSED on pptx.  Pre-G8 it matched bare `id` attributes and emitted a
// plain DeleteNode — on pptx the only reachable matches were nodes whose
// removal corrupts the deck (<p:cNvPr> is a REQUIRED child of every nv*Pr;
// removing it yields python-pptx InvalidXmlError while the post-commit
// schema gate — well-formedness + element pairs only — stayed silent).
// The dedicated W5 ops (pptx_delete_shape / pptx_delete_slide /
// pptx_delete_table) are the honest delete surface; see pptx_writer
// route_ops for the refusal arms.
// ---------------------------------------------------------------------------

#[test]
fn test_generic_delete_refused_on_pptx() {
    let deck = deck_1slide();
    // The physical cNvPr id the pre-G8 route matched (and corrupted).
    apply_err(
        &deck,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("2"),
        }],
        "OOX-E-080",
        "generic delete on pptx",
    );
    // An IR-style id refuses through the same arm (pre-G8 it fell through to
    // OOX-E-081 not-found; the refusal is now uniform, not match-dependent).
    apply_err(
        &deck,
        vec![PatchOp::Delete {
            elem: ElementId::from_str("id-000000000000"),
        }],
        "OOX-E-080",
        "generic delete (IR id) on pptx",
    );
    // TrackDelete refuses too — policy-denied before the writer under the
    // default policy; the arm keeps custom-policy callers honest (and the
    // old route emitted a PLAIN delete anyway, no tracked semantics).
    apply_err(
        &deck,
        vec![PatchOp::TrackDelete {
            elem: ElementId::from_str("2"),
            author: "tester".into(),
            timestamp: "2026-12-29T00:00:00Z".into(),
        }],
        "OOX-E-080",
        "track_delete on pptx",
    );
}
