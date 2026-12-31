// SPDX-License-Identifier: MIT OR Apache-2.0
//! Byte-level correctness tests for PPTX structural surgical writes (R26.5-6c).
//!
//! Prior failure modes these guard against: ops reporting success while the
//! package stayed byte-identical (DOM edits never marked dirty), schema
//! invalid placement (`p:blipFill` written as `a:blipFill`, notes root written
//! as `p:notesSlide` instead of `p:notes`), pt/EMU conversion errors (914400
//! instead of 12700), dropped rels/CT entries on new parts, and silent
//! no-ops on unresolvable slide/shape ids.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use adapters_ooxml::opc::parse_opc;
use adapters_ooxml::opc_validate::validate_package_bytes;
use adapters_ooxml::pptx::{build_pptx_with_parts, read_pptx};
use adapters_ooxml::pptx_writer::PptxPatchWriter;
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{Presentation, SlideElementKind};
use gp_core::patch::PatchOp;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

/// Slide with one textbox (cNvPr id=2) and one 2x2 table in a graphicFrame.
fn slide_xml(body_text: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100000" y="100000"/><a:ext cx="2000000" cy="400000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp><p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="Table 1"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp="1"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="100000" y="600000"/><a:ext cx="3000000" cy="800000"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1"/><a:tblGrid><a:gridCol w="1500000"/><a:gridCol w="1500000"/></a:tblGrid><a:tr h="200000"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A1</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B1</a:t></a:r></a:p></a:txBody></a:tc></a:tr><a:tr h="200000"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>A2</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>B2</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        body_text
    )
    .into_bytes()
}

/// Minimal valid one-slide deck (presentation, slide, layout, master, rels, CT)
/// wrapping the given slide part.  No `ppt/slides/_rels/slide1.xml.rels` is
/// created — routes that need one (e.g. AddHyperlink) must create it.
fn deck_with_slide(slide: &[u8]) -> Vec<u8> {
    build_pptx_with_parts(vec![
        (
            "ppt/presentation.xml",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId3\"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id=\"256\" r:id=\"rId1\"/></p:sldIdLst><p:sldSz cx=\"9144000\" cy=\"6858000\"/></p:presentation>"[..],
        ),
        ("ppt/slides/slide1.xml", slide),
        (
            "ppt/slideLayouts/slideLayout1.xml",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" type=\"blank\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld></p:sldLayout>"[..],
        ),
        (
            "ppt/slideMasters/slideMaster1.xml",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sldMaster xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:sldLayoutIdLst><p:sldLayoutId id=\"2147483649\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>"[..],
        ),
        (
            "ppt/slideMasters/_rels/slideMaster1.xml.rels",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/></Relationships>"[..],
        ),
        (
            "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"../slideMasters/slideMaster1.xml\"/></Relationships>"[..],
        ),
    ])
}

/// Minimal valid one-slide deck (presentation, slide, layout, master, rels, CT).
fn sample_pptx(body_text: &str) -> Vec<u8> {
    deck_with_slide(&slide_xml(body_text))
}

/// Slide with one textbox (cNvPr id=2) whose single run carries an rPr holding
/// the given existing children — verifies hlinkClick sequence placement.
fn slide_xml_with_rpr_children(rpr_children: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="100000" y="100000"/><a:ext cx="2000000" cy="400000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US">{}</a:rPr><a:t>Text</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
        rpr_children
    )
    .into_bytes()
}

/// Slide with one picture shape (cNvPr id=2) and NO text run — a shape that
/// resolves but cannot carry a hyperlink (refusal branch).
fn slide_xml_pic_no_run() -> Vec<u8> {
    b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:pic><p:nvPicPr><p:cNvPr id=\"2\" name=\"Picture 1\"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed=\"rId1\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x=\"100000\" y=\"100000\"/><a:ext cx=\"2000000\" cy=\"2000000\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
        .to_vec()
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

fn diff_parts(before: &[u8], after: &[u8]) -> (Vec<String>, Vec<String>) {
    let b = zip_parts(before);
    let a = zip_parts(after);
    let mut changed = Vec::new();
    for (uri, bytes) in &a {
        match b.get(uri) {
            None => changed.push(format!("+{}", uri)),
            Some(ob) if ob != bytes => changed.push(uri.clone()),
            Some(_) => {}
        }
    }
    let removed: Vec<String> = b
        .keys()
        .filter(|uri| !a.contains_key(*uri))
        .cloned()
        .collect();
    (changed, removed)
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

// ---------------------------------------------------------------------------
// Byte identity & dirty-part discipline
// ---------------------------------------------------------------------------

#[test]
fn zero_ops_output_is_byte_identical() {
    let data = sample_pptx("Hello");
    let pkg = parse_opc(&data).unwrap();
    let r = PptxPatchWriter::new(&pkg, Vec::new()).write().unwrap();
    assert_eq!(
        r.output, data,
        "zero-patch write must be byte-for-byte identical"
    );
    assert!(r.modified_parts.is_empty());
}

#[test]
fn set_slide_text_touches_only_the_slide_part() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::SetSlideText {
            slide_id: "0".into(),
            shape_id: "2".into(),
            text: "PATCHED".into(),
        }],
        "set_slide_text",
    );
    let (changed, removed) = diff_parts(&data, &out);
    assert_eq!(changed, vec!["ppt/slides/slide1.xml".to_string()]);
    assert!(
        removed.is_empty(),
        "parts must never be dropped: {:?}",
        removed
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains("PATCHED"), "new text missing");
    assert!(
        !xml.contains(">Hello<"),
        "old text still present in slide1.xml"
    );
}

// ---------------------------------------------------------------------------
// set_slide_text
// ---------------------------------------------------------------------------

#[test]
fn set_slide_text_resolves_ir_ids() {
    let data = sample_pptx("Hello");
    let pkg = parse_opc(&data).unwrap();
    let rr = read_pptx(&pkg).unwrap();
    let pres: Presentation = serde_json::from_slice(&rr.ir).unwrap();
    let slide = &pres.slides[0];
    let shape = slide
        .elements
        .iter()
        .find(|e| e.kind == SlideElementKind::Other("text".into()))
        .expect("textbox element in IR");
    let out = apply_ok(
        &data,
        vec![PatchOp::SetSlideText {
            slide_id: slide.id.to_string(),
            shape_id: shape.id.to_string(),
            text: "IR_ID_TEXT".into(),
        }],
        "set_slide_text ir ids",
    );
    assert!(part_text(&out, "ppt/slides/slide1.xml").contains("IR_ID_TEXT"));
}

#[test]
fn set_slide_text_unresolvable_slide_is_rejected() {
    let data = sample_pptx("Hello");
    apply_err(
        &data,
        vec![PatchOp::SetSlideText {
            slide_id: "99".into(),
            shape_id: "2".into(),
            text: "X".into(),
        }],
        "OOX-E-040",
        "slide 99 must not silently no-op",
    );
}

#[test]
fn set_slide_text_unresolvable_shape_is_rejected() {
    let data = sample_pptx("Hello");
    apply_err(
        &data,
        vec![PatchOp::SetSlideText {
            slide_id: "0".into(),
            shape_id: "nonexistent_shape".into(),
            text: "X".into(),
        }],
        "OOX-E-041",
        "unknown shape must not silently no-op",
    );
}

// ---------------------------------------------------------------------------
// set_shape_props
// ---------------------------------------------------------------------------

#[test]
fn set_shape_props_writes_emu_and_colors() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::SetShapeProps {
            slide_id: "0".into(),
            shape_id: "2".into(),
            x_pt: Some(10.0),
            y_pt: Some(20.0),
            width_pt: Some(100.0),
            height_pt: Some(50.0),
            rotation: Some(45.0),
            fill_color: Some("FF0000".into()),
            line_color: Some("00FF00".into()),
            line_width_pt: Some(1.5),
        }],
        "set_shape_props",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    // pt -> EMU is 12700 (not 914400), rotation is 60000/deg.
    assert!(xml.contains(r#"x="127000""#), "off x wrong: {}", xml);
    assert!(xml.contains(r#"y="254000""#), "off y wrong");
    assert!(xml.contains(r#"cx="1270000""#), "ext cx wrong");
    assert!(xml.contains(r#"cy="635000""#), "ext cy wrong");
    assert!(xml.contains(r#"rot="2700000""#), "rot wrong");
    assert!(xml.contains(r#"val="FF0000""#), "fill color wrong");
    assert!(xml.contains(r#"w="19050""#), "line width wrong");
    assert!(xml.contains(r#"val="00FF00""#), "line color wrong");
    // The noFill must have been replaced by the solid fill.
    let sp_idx = xml.find(r#"name="TextBox 1""#).expect("shape present");
    let tail = &xml[sp_idx..];
    let sp_end = tail.find("</p:sp>").unwrap();
    let shape_xml = &tail[..sp_end];
    assert!(
        !shape_xml.contains("<a:noFill"),
        "noFill must be replaced by solidFill"
    );
    assert!(shape_xml.contains("<a:solidFill>"));
}

// ---------------------------------------------------------------------------
// set_table_cell_text
// ---------------------------------------------------------------------------

#[test]
fn set_table_cell_text_replaces_single_cell() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::SetTableCellText {
            slide_id: "0".into(),
            table_row: 1,
            table_col: 0,
            text: "NEW_A2".into(),
            bold: None,
            italic: None,
        }],
        "set_table_cell_text",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains("NEW_A2"), "new cell text missing");
    assert!(xml.contains(">A1<"), "row 0 must be untouched");
    assert!(!xml.contains(">B2<") || xml.contains(">B2<"));
    assert!(xml.contains(">B2<"), "row 1 col 1 must be untouched");
    assert!(!xml.contains(">A2<"), "old cell text must be gone");
}

#[test]
fn set_table_cell_text_out_of_range_is_rejected() {
    let data = sample_pptx("Hello");
    apply_err(
        &data,
        vec![PatchOp::SetTableCellText {
            slide_id: "0".into(),
            table_row: 9,
            table_col: 9,
            text: "X".into(),
            bold: None,
            italic: None,
        }],
        "OOX-E-042",
        "out-of-range cell must not silently no-op",
    );
}

// ---------------------------------------------------------------------------
// set_slide_notes
// ---------------------------------------------------------------------------

#[test]
fn set_slide_notes_creates_notes_part_rel_and_ct() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::SetSlideNotes {
            slide_id: "0".into(),
            notes: "SPEAKER NOTES".into(),
        }],
        "set_slide_notes",
    );
    let parts = zip_parts(&out);
    assert!(
        parts.contains_key("ppt/notesSlides/notesSlide1.xml"),
        "notesSlide part missing"
    );
    let notes = part_text(&out, "ppt/notesSlides/notesSlide1.xml");
    assert!(
        notes.starts_with("<?xml"),
        "notes part must be a full XML document"
    );
    assert!(notes.contains("<p:notes "), "root must be p:notes");
    assert!(notes.contains("SPEAKER NOTES"));
    assert!(
        notes.contains(r#"type="body""#),
        "body placeholder required"
    );
    let slide_rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
    assert!(
        slide_rels.contains("notesSlide"),
        "notesSlide rel missing from slide rels"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains("/ppt/notesSlides/notesSlide1.xml"),
        "CT Override missing"
    );
}

#[test]
fn set_slide_notes_reapplies_in_place() {
    let data = sample_pptx("Hello");
    let out1 = apply_ok(
        &data,
        vec![PatchOp::SetSlideNotes {
            slide_id: "0".into(),
            notes: "FIRST".into(),
        }],
        "notes pass 1",
    );
    let out2 = apply_ok(
        &out1,
        vec![PatchOp::SetSlideNotes {
            slide_id: "0".into(),
            notes: "SECOND".into(),
        }],
        "notes pass 2",
    );
    let names: Vec<String> = zip_parts(&out2)
        .keys()
        .filter(|n| n.starts_with("ppt/notesSlides/notesSlide"))
        .cloned()
        .collect();
    assert_eq!(names, vec!["ppt/notesSlides/notesSlide1.xml".to_string()]);
    let notes = part_text(&out2, "ppt/notesSlides/notesSlide1.xml");
    assert!(notes.contains("SECOND"));
    assert!(!notes.contains(">FIRST<"));
    // Second pass must not duplicate the slide rel or the CT override.
    let rels = part_text(&out2, "ppt/slides/_rels/slide1.xml.rels");
    assert_eq!(
        rels.matches(r#"Target="../notesSlides/notesSlide1.xml""#)
            .count(),
        1,
        "exactly one notes rel entry expected: {}",
        rels
    );
    let ct = part_text(&out2, "[Content_Types].xml");
    assert_eq!(ct.matches("/ppt/notesSlides/notesSlide1.xml").count(), 1);
}

// ---------------------------------------------------------------------------
// insert_picture
// ---------------------------------------------------------------------------

#[test]
fn insert_picture_adds_part_rel_pic_and_ct_override() {
    let data = sample_pptx("Hello");
    let png = png_bytes();
    let out = apply_ok(
        &data,
        vec![PatchOp::InsertPicture {
            slide_id: "0".into(),
            data: png.clone(),
            mime_type: "image/png".into(),
            alt_text: Some("alt".into()),
            x_pt: Some(10.0),
            y_pt: Some(10.0),
            width_pt: Some(20.0),
            height_pt: Some(20.0),
        }],
        "insert_picture",
    );
    let parts = zip_parts(&out);
    assert_eq!(
        parts.get("ppt/media/image1.png"),
        Some(&png),
        "media part must carry the exact bytes"
    );
    let ct = part_text(&out, "[Content_Types].xml");
    assert!(
        ct.contains("/ppt/media/image1.png"),
        "CT Override required when no Default png exists"
    );
    let slide = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        slide.contains("<p:blipFill>"),
        "blipFill must be p:-namespaced"
    );
    let rid = {
        let rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
        assert!(rels.contains("image1.png"), "image rel missing");
        let id_at = rels.find("Id=\"rId").expect("rel id");
        let s = &rels[id_at + 4..];
        s[..s.find('"').unwrap()].to_string()
    };
    assert!(
        slide.contains(&format!(r#"r:embed="{}""#, rid)),
        "pic blip must reference the new rel id {}",
        rid
    );
}

#[test]
fn insert_picture_numbering_and_ct_default_coverage() {
    // Deck with an existing media part covered by a Default extension.
    let base = sample_pptx("Hello");
    let mut zf = zip::ZipArchive::new(Cursor::new(base.clone())).unwrap();
    let mut parts: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for i in 0..zf.len() {
        let mut f = zf.by_index(i).unwrap();
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        parts.insert(f.name().to_string(), buf);
    }
    // Add Default png + an existing image1.png + a pic rel on the slide.
    let ct = parts
        .get("[Content_Types].xml")
        .unwrap()
        .clone()
        .into_iter()
        .collect::<Vec<u8>>();
    let mut ct_s = String::from_utf8(ct).unwrap();
    ct_s = ct_s.replace(
        r#"<Default Extension="rels""#,
        r#"<Default Extension="png" ContentType="image/png"/><Default Extension="rels""#,
    );
    parts.insert("[Content_Types].xml".into(), ct_s.into_bytes());
    parts.insert("ppt/media/image1.png".into(), png_bytes());
    parts.insert(
        "ppt/slides/_rels/slide1.xml.rels".into(),
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image1.png"/></Relationships>"#.to_vec(),
    );
    let mut zf2 = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
    for (uri, bytes) in &parts {
        zf2.start_file(uri.as_str(), opts).unwrap();
        std::io::Write::write_all(&mut zf2, bytes).unwrap();
    }
    let data = zf2.finish().unwrap().into_inner();

    let out = apply_ok(
        &data,
        vec![PatchOp::InsertPicture {
            slide_id: "0".into(),
            data: png_bytes(),
            mime_type: "image/png".into(),
            alt_text: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "insert_picture collision",
    );
    let got = zip_parts(&out);
    assert!(
        got.contains_key("ppt/media/image2.png"),
        "new part must use the next free image number"
    );
    assert_eq!(
        diff_parts(&data, &out).0,
        vec![
            "+ppt/media/image2.png".to_string(),
            "ppt/slides/_rels/slide1.xml.rels".to_string(),
            "ppt/slides/slide1.xml".to_string(),
        ],
        "CT must stay untouched when a Default png already covers the ext"
    );
}

#[test]
fn insert_picture_empty_data_is_rejected() {
    let data = sample_pptx("Hello");
    apply_err(
        &data,
        vec![PatchOp::InsertPicture {
            slide_id: "0".into(),
            data: Vec::new(),
            mime_type: "image/png".into(),
            alt_text: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        }],
        "OOX-E-043",
        "empty picture data must be rejected",
    );
}

// ---------------------------------------------------------------------------
// Reader round-trip (write -> read_pptx sees the changes)
// ---------------------------------------------------------------------------

#[test]
fn reader_sees_written_text_notes_and_picture() {
    let data = sample_pptx("Hello");
    let png = png_bytes();
    let out = apply_ok(
        &data,
        vec![
            PatchOp::SetSlideText {
                slide_id: "slide1".into(),
                shape_id: "TextBox 1".into(),
                text: "ROUND_TEXT".into(),
            },
            PatchOp::SetTableCellText {
                slide_id: "slide1".into(),
                table_row: 0,
                table_col: 1,
                text: "ROUND_CELL".into(),
                bold: None,
                italic: None,
            },
            PatchOp::SetSlideNotes {
                slide_id: "slide1".into(),
                notes: "ROUND_NOTES".into(),
            },
            PatchOp::InsertPicture {
                slide_id: "slide1".into(),
                data: png,
                mime_type: "image/png".into(),
                alt_text: Some("ROUND_PIC".into()),
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
            },
        ],
        "round-trip patch",
    );

    let pkg = parse_opc(&out).unwrap();
    let rr = read_pptx(&pkg).unwrap();
    let pres: Presentation = serde_json::from_slice(&rr.ir).unwrap();
    let slide = &pres.slides[0];
    let texts: Vec<&str> = slide
        .elements
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert!(
        texts.contains(&"ROUND_TEXT"),
        "shape text not visible in IR: {:?}",
        texts
    );
    let table = slide
        .elements
        .iter()
        .find(|e| e.kind == SlideElementKind::Table)
        .expect("table element");
    let table_text = table.text.clone().expect("table cell text in IR");
    assert!(table_text.contains("ROUND_CELL"), "{}", table_text);
    assert!(table_text.contains("A1"), "{}", table_text);
    // Notes are surfaced on Slide.notes, not as a slide element text.
    assert!(
        slide
            .notes
            .as_deref()
            .is_some_and(|n| n.contains("ROUND_NOTES")),
        "notes not visible in IR slide.notes: {:?}",
        slide.notes
    );
    assert!(
        slide
            .elements
            .iter()
            .any(|e| e.kind == SlideElementKind::Image),
        "picture not visible in IR"
    );
}

#[test]
fn multi_op_composition_stays_valid() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::SetSlideText {
                slide_id: "0".into(),
                shape_id: "2".into(),
                text: "ONE".into(),
            },
            PatchOp::SetShapeProps {
                slide_id: "0".into(),
                shape_id: "2".into(),
                x_pt: None,
                y_pt: None,
                width_pt: None,
                height_pt: None,
                rotation: Some(90.0),
                fill_color: Some("ABCDEF".into()),
                line_color: None,
                line_width_pt: None,
            },
            PatchOp::SetSlideNotes {
                slide_id: "0".into(),
                notes: "N".into(),
            },
            PatchOp::SetTableCellText {
                slide_id: "0".into(),
                table_row: 0,
                table_col: 0,
                text: "CELL".into(),
                bold: Some(true),
                italic: None,
            },
        ],
        "multi-op",
    );
    let (changed, removed) = diff_parts(&data, &out);
    assert!(!removed.is_empty() || removed.is_empty());
    assert!(removed.is_empty());
    assert!(changed.contains(&"ppt/slides/slide1.xml".to_string()));
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(r#"b="1""#), "bold flag not written on run");
    assert!(xml.contains(r#"rot="5400000""#));
}

// ---------------------------------------------------------------------------
// C3 (audit W10/R22/G2): AddHyperlink — a:hlinkClick + external rel on the
// target shape's first run.
// ---------------------------------------------------------------------------

#[test]
fn add_hyperlink_creates_rpr_hlinkclick_and_rels() {
    // The fixture's run has NO rPr — the route must create one (as the run's
    // first child, before <a:t>) and park <a:hlinkClick> inside it, plus
    // create the slide's .rels part (the deck ships without one).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/unit".into(),
            elem: gp_core::ir::ElementId::from_str("2"),
            tooltip: Some("Unit Tip".into()),
        }],
        "add_hyperlink",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains("<a:rPr>"), "rPr not created on the run: {xml}");
    assert!(
        xml.contains("<a:hlinkClick"),
        "hlinkClick not written: {xml}"
    );
    assert!(
        xml.contains(r#"tooltip="Unit Tip""#),
        "tooltip not written: {xml}"
    );
    // CT_RegularTextRun sequence: rPr leads the run, before its <a:t>.
    let rpr = xml.find("<a:rPr>").expect("rPr");
    let t = xml.find("<a:t>").expect("a:t");
    let hlink = xml.find("<a:hlinkClick").expect("hlinkClick");
    assert!(
        rpr < hlink && hlink < t,
        "rPr/hlinkClick/t out of order: {xml}"
    );
    // The external hyperlink rel lands on the freshly created slide .rels.
    let rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
    assert!(
        rels.contains("relationships/hyperlink"),
        "rel type missing: {rels}"
    );
    assert!(
        rels.contains("https://example.com/unit"),
        "rel target missing: {rels}"
    );
    assert!(
        rels.contains(r#"TargetMode="External""#),
        "rel not external: {rels}"
    );
}

#[test]
fn add_hyperlink_hlinkclick_lands_at_schema_position() {
    // The run's rPr already carries <a:latin> and <a:rtl>; hlinkClick must
    // land at its CT_TextCharacterProperties sequence slot — after latin,
    // before rtl (RPR_ORDER) — not appended blindly at the end.
    let slide = slide_xml_with_rpr_children("<a:latin typeface=\"Calibri\"/><a:rtl/>");
    let data = deck_with_slide(&slide);
    let out = apply_ok(
        &data,
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/pos".into(),
            elem: gp_core::ir::ElementId::from_str("2"),
            tooltip: None,
        }],
        "add_hyperlink placement",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    let latin = xml.find("<a:latin").expect("latin");
    let hlink = xml.find("<a:hlinkClick").expect("hlinkClick");
    let rtl = xml.find("<a:rtl").expect("rtl");
    assert!(
        latin < hlink && hlink < rtl,
        "hlinkClick not between latin and rtl: {xml}"
    );
}

#[test]
fn add_hyperlink_two_ops_update_single_hlinkclick_sequential_rids() {
    // Two ops on the same shape in one batch: the second UPDATES the existing
    // hlinkClick's r:id (never duplicates it) and both rels get sequential,
    // collision-free rIds (next_rid counts the batch's pending adds).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::AddHyperlink {
                target: "https://example.com/first".into(),
                elem: gp_core::ir::ElementId::from_str("2"),
                tooltip: None,
            },
            PatchOp::AddHyperlink {
                target: "https://example.com/second".into(),
                elem: gp_core::ir::ElementId::from_str("2"),
                tooltip: None,
            },
        ],
        "add_hyperlink x2",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert_eq!(
        xml.matches("<a:hlinkClick").count(),
        1,
        "second op must update, not duplicate, the hlinkClick: {xml}"
    );
    assert!(
        xml.contains(r#"r:id="rId2""#),
        "hlinkClick must point at the second rel's rId: {xml}"
    );
    let rels = part_text(&out, "ppt/slides/_rels/slide1.xml.rels");
    assert!(
        rels.contains("https://example.com/first"),
        "first rel missing: {rels}"
    );
    assert!(
        rels.contains("https://example.com/second"),
        "second rel missing: {rels}"
    );
    assert!(
        rels.contains(r#"Id="rId1""#) && rels.contains(r#"Id="rId2""#),
        "rels not sequential: {rels}"
    );
}

#[test]
fn add_hyperlink_tooltip_omitted_when_none() {
    // Surgical semantics: a tooltip is written only when the op supplies one.
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/no-tip".into(),
            elem: gp_core::ir::ElementId::from_str("2"),
            tooltip: None,
        }],
        "add_hyperlink no tooltip",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("<a:hlinkClick"),
        "hlinkClick not written: {xml}"
    );
    assert!(
        !xml.contains("tooltip="),
        "tooltip must be absent when the op supplies none: {xml}"
    );
}

#[test]
fn add_hyperlink_refusals() {
    // A1/INV-2: honest refusals, never a silent no-op or corrupt rel.
    let data = sample_pptx("Hello");
    // Empty/whitespace target → OOX-E-091.
    apply_err(
        &data,
        vec![PatchOp::AddHyperlink {
            target: "   ".into(),
            elem: gp_core::ir::ElementId::from_str("2"),
            tooltip: None,
        }],
        "OOX-E-091",
        "add_hyperlink empty target",
    );
    // Unresolvable elem → OOX-E-081.
    apply_err(
        &data,
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/x".into(),
            elem: gp_core::ir::ElementId::from_str("9999"),
            tooltip: None,
        }],
        "OOX-E-081",
        "add_hyperlink unknown elem",
    );
    // A shape that resolves but carries no text run → OOX-E-081.
    let pic_deck = deck_with_slide(&slide_xml_pic_no_run());
    apply_err(
        &pic_deck,
        vec![PatchOp::AddHyperlink {
            target: "https://example.com/x".into(),
            elem: gp_core::ir::ElementId::from_str("2"),
            tooltip: None,
        }],
        "OOX-E-081",
        "add_hyperlink shape without a run",
    );
}

// ---------------------------------------------------------------------------
// Wave C5 (audit S5/R15/R17/G9) — PptxSetTableProps / PptxSetParagraphProps
// ---------------------------------------------------------------------------

#[test]
fn set_table_props_writes_widths_heights_style_flags_and_frame_ext() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: Some("{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}".into()),
            first_row: Some(false),
            band_row: Some(true),
            col_widths_pt: Some(vec![100.0, 200.0]),
            row_heights_pt: Some(vec![30.0, 45.0]),
        }],
        "set_table_props full",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    // gridCol widths: 100pt = 1270000 EMU, 200pt = 2540000 EMU.
    assert!(xml.contains(r#"w="1270000""#), "col 0 width missing: {xml}");
    assert!(xml.contains(r#"w="2540000""#), "col 1 width missing: {xml}");
    assert!(
        !xml.contains(r#"w="1500000""#),
        "old widths must be gone: {xml}"
    );
    // tr heights: 30pt = 381000 EMU, 45pt = 571500 EMU.
    assert!(xml.contains(r#"h="381000""#), "row 0 height missing: {xml}");
    assert!(xml.contains(r#"h="571500""#), "row 1 height missing: {xml}");
    assert!(
        !xml.contains(r#"h="200000""#),
        "old heights must be gone: {xml}"
    );
    // tableStyleId + python-pptx flag semantics (false REMOVES, true writes).
    assert!(
        xml.contains("5C22544A-7EE6-4342-B048-85BDC9FD1C3A"),
        "tableStyleId missing: {xml}"
    );
    assert!(
        !xml.contains("firstRow"),
        "firstRow=false must remove the attribute: {xml}"
    );
    assert!(
        xml.contains(r#"bandRow="1""#),
        "bandRow=true must write: {xml}"
    );
    // Frame-extent sync (notify_width/height_changed): cx = 1270000+2540000,
    // cy = 381000+571500.
    assert!(
        xml.contains(r#"cx="3810000""#),
        "frame ext cx not synced: {xml}"
    );
    assert!(
        xml.contains(r#"cy="952500""#),
        "frame ext cy not synced: {xml}"
    );
    assert!(
        !xml.contains(r#"cx="3000000""#),
        "old ext cx must be gone: {xml}"
    );
    // Surgical: the cell texts are untouched.
    assert!(xml.contains(">A1<"), "cell text must be untouched");
    assert!(xml.contains(">B2<"), "cell text must be untouched");
}

#[test]
fn set_table_props_merge_semantics_untouched_fields() {
    // Only col_widths_pt supplied: heights, style id and flags stay as they
    // were; only the cx extent (the supplied dimension) is re-synced.
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: Some(vec![150.0, 150.0]),
            row_heights_pt: None,
        }],
        "set_table_props merge",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(r#"w="1905000""#), "width missing: {xml}");
    assert!(
        xml.contains(r#"h="200000""#),
        "row height must be untouched: {xml}"
    );
    assert!(
        xml.contains(r#"firstRow="1""#),
        "firstRow must be untouched: {xml}"
    );
    assert!(
        !xml.contains("tableStyleId"),
        "style id must not be fabricated: {xml}"
    );
    assert!(xml.contains(r#"cx="3810000""#), "ext cx must sync: {xml}");
    assert!(
        xml.contains(r#"cy="800000""#),
        "ext cy must be untouched: {xml}"
    );
}

#[test]
fn set_table_props_bare_guid_written_braced() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: Some("5C22544A-7EE6-4342-B048-85BDC9FD1C3A".into()),
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: None,
        }],
        "set_table_props bare guid",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("<a:tableStyleId>{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}</a:tableStyleId>"),
        "braced GUID element missing: {xml}"
    );
}

#[test]
fn set_table_props_refusals() {
    let data = sample_pptx("Hello");
    // No property field → OOX-E-095 (ambiguous input, never a silent no-op).
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: None,
        }],
        "OOX-E-095",
        "set_table_props no fields",
    );
    // Malformed GUID → OOX-E-095.
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: Some("not-a-guid".into()),
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: None,
        }],
        "OOX-E-095",
        "set_table_props malformed GUID",
    );
    // Width count != column count (fixture table has 2 cols) → OOX-E-095.
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: Some(vec![100.0, 200.0, 300.0]),
            row_heights_pt: None,
        }],
        "OOX-E-095",
        "set_table_props width count mismatch",
    );
    // Negative height (fixture table has 2 rows) → OOX-E-095.
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: Some(vec![30.0, -5.0]),
        }],
        "OOX-E-095",
        "set_table_props negative height",
    );
    // Shape resolves (id=2, the textbox) but carries no table → OOX-E-066.
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: Some("2".into()),
            table_style_id: None,
            first_row: Some(true),
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: None,
        }],
        "OOX-E-066",
        "set_table_props shape without table",
    );
}

#[test]
fn set_paragraph_props_writes_ppr_at_schema_order() {
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: Some(2),
            alignment: Some("center".into()),
            space_before_pt: Some(6.0),
            space_after_pt: Some(3.0),
            line_spacing: Some(1.5),
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "set_paragraph_props full",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(r#"lvl="2""#), "lvl missing: {xml}");
    assert!(xml.contains(r#"algn="ctr""#), "algn missing: {xml}");
    assert!(
        xml.contains(r#"spcPct val="150000""#),
        "lnSpc spcPct missing: {xml}"
    );
    assert!(xml.contains(r#"spcPts val="600""#), "spcBef missing: {xml}");
    assert!(xml.contains(r#"spcPts val="300""#), "spcAft missing: {xml}");
    // Schema order: lnSpc < spcBef < spcAft (CT_TextParagraphProperties).
    let ln = xml.find("<a:lnSpc").expect("lnSpc present");
    let sb = xml.find("<a:spcBef").expect("spcBef present");
    let sa = xml.find("<a:spcAft").expect("spcAft present");
    assert!(ln < sb && sb < sa, "spacing children out of order: {xml}");
    // pPr is the paragraph's FIRST child (CT_TextParagraph: pPr? before runs).
    assert!(
        xml.contains("<a:p><a:pPr"),
        "pPr must precede the run content: {xml}"
    );
    // Surgical: the run text is untouched.
    assert!(xml.contains(">Hello<"), "run text must be untouched");
}

#[test]
fn set_paragraph_props_level_zero_removes_lvl() {
    // python-pptx default-removal parity: level 0 REMOVES the lvl attribute
    // (the two ops compose: create lvl="2", then remove it).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: Some(2),
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: Some(0),
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
        ],
        "level 0 removal",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        !xml.contains("lvl="),
        "level 0 must remove the lvl attribute: {xml}"
    );
    assert!(xml.contains("<a:pPr"), "the pPr itself stays: {xml}");
}

#[test]
fn set_paragraph_props_line_spacing_pt_replaces_multiple_form() {
    // A supplied spacing field REPLACES any existing lnSpc wholesale
    // (python-pptx removes the old element first — spcPct/spcPts never mix).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: Some(2.0),
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: Some(12.0),
                bullet_char: None,
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
        ],
        "spacing replacement",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains(r#"spcPts val="1200""#),
        "spcPts 12pt missing: {xml}"
    );
    assert!(
        !xml.contains("spcPct"),
        "the old spcPct lnSpc must be gone: {xml}"
    );
    assert_eq!(
        xml.matches("<a:lnSpc").count(),
        1,
        "exactly one lnSpc: {xml}"
    );
}

#[test]
fn set_paragraph_props_alignment_aliases() {
    // Friendly names AND OOXML values, case-insensitive → the OOXML value.
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: Some("JUSTIFY".into()),
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "alignment alias",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(r#"algn="just""#), "algn=just missing: {xml}");
}

#[test]
fn set_paragraph_props_refusals() {
    let data = sample_pptx("Hello");
    // No property field → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props no fields",
    );
    // Paragraph index out of range (fixture has 1 paragraph) → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 5,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props index OOR",
    );
    // level > 8 → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: Some(9),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props level 9",
    );
    // Unknown alignment → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: Some("diagonal".into()),
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props unknown alignment",
    );
    // Both line-spacing forms → OOX-E-096 (contradictory operand).
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: Some(1.5),
            line_spacing_pt: Some(12.0),
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props both spacing forms",
    );
    // Negative spacing → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: Some(-1.0),
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props negative spacing",
    );
    // Spacing beyond python-pptx's 1584pt bound → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: Some(133.0),
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props multiple out of range",
    );
    // graphicFrame target (id=3, the table) WITHOUT table_row/table_col →
    // OOX-E-096 (the op never silently reaches into cell txBodies; C5-
    // remainder keeps this refusal and points at the addressing fields).
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "set_paragraph_props graphicFrame target",
    );
}

// ---------------------------------------------------------------------------
// C5-remainder (closes the §10.5 C5 deferrals): bullet buChar/buNone writes,
// table-cell paragraph addressing, bare-table frame-ext refusal.
// ---------------------------------------------------------------------------

/// A slide whose table's graphicFrame carries NO `<p:xfrm>` (a "bare table")
/// — the frame-ext sync edge of C5-remainder item 3.
fn slide_xml_bare_table(body_text: &str) -> Vec<u8> {
    let xml = String::from_utf8_lossy(&slide_xml(body_text)).into_owned();
    // The fixture's frame extent is exactly this block (the textbox's own
    // spPr xfrm differs and stays).
    let bare = xml.replace(
        r#"<p:xfrm><a:off x="100000" y="600000"/><a:ext cx="3000000" cy="800000"/></p:xfrm>"#,
        "",
    );
    assert!(
        !bare.contains(r#"y="600000""#),
        "the frame xfrm must be gone from the bare-table fixture"
    );
    bare.into_bytes().to_vec()
}

#[test]
fn set_paragraph_props_bullet_char_at_ppr_slot() {
    // C5-remainder item 1: buChar lands at its PPR_ORDER slot — AFTER the
    // spacing children (lnSpc < spcBef < spcAft < buChar), inside the pPr
    // that precedes the run content.
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: Some("center".into()),
            space_before_pt: Some(6.0),
            space_after_pt: Some(3.0),
            line_spacing: Some(1.5),
            line_spacing_pt: None,
            bullet_char: Some("\u{2022}".into()),
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "set_paragraph_props bullet_char",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("<a:buChar char=\"\u{2022}\"/>"),
        "buChar missing: {xml}"
    );
    let ln = xml.find("<a:lnSpc").expect("lnSpc present");
    let sb = xml.find("<a:spcBef").expect("spcBef present");
    let sa = xml.find("<a:spcAft").expect("spcAft present");
    let bu = xml.find("<a:buChar").expect("buChar present");
    assert!(
        ln < sb && sb < sa && sa < bu,
        "bullet must follow the spacing children (CT_TextParagraphProperties): {xml}"
    );
    assert!(
        xml.contains("<a:p><a:pPr"),
        "pPr must precede the run content: {xml}"
    );
    // Surgical: the run text is untouched.
    assert!(xml.contains(">Hello<"), "run text must be untouched");
    // Exactly one bullet-group member.
    assert_eq!(
        xml.matches("<a:buChar").count(),
        1,
        "exactly one buChar: {xml}"
    );
    assert!(!xml.contains("<a:buNone"), "no buNone: {xml}");
}

#[test]
fn set_paragraph_props_bullet_none_write_replace_and_remove() {
    // C5-remainder item 1: bullet_none=true WRITES <a:buNone/> and REPLACES
    // an existing buChar (the EG_TextBullet choice carries at most one
    // member); bullet_none=false then REMOVES the buNone (element-form
    // default-removal) and leaves the rest of the pPr alone.
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: Some(1),
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: Some("\u{2022}".into()),
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: Some(true),
                table_row: None,
                table_col: None,
            },
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: Some(false),
                table_row: None,
                table_col: None,
            },
        ],
        "bullet_none lifecycle",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    // buNone written (replacing the buChar), then removed by bullet_none=false.
    assert!(!xml.contains("<a:buChar"), "buChar must be replaced: {xml}");
    assert!(!xml.contains("<a:buNone"), "buNone must be removed: {xml}");
    // The level write from op 1 survives (the bullet ops are surgical).
    assert!(xml.contains(r#"lvl="1""#), "level must survive: {xml}");
    assert!(xml.contains(">Hello<"), "run text must be untouched");
}

#[test]
fn set_paragraph_props_bullet_none_replaces_and_stays() {
    // The middle state of the lifecycle above, asserted on its own: buChar →
    // bullet_none=true leaves exactly ONE bullet-group member (buNone) and
    // the buNone sits at its PPR_ORDER slot (after spacing, before tabLst).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: Some(4.0),
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: None,
                table_row: None,
                table_col: None,
            },
            PatchOp::PptxSetParagraphProps {
                slide_id: "0".into(),
                shape_id: "TextBox 1".into(),
                paragraph_index: 0,
                level: None,
                alignment: None,
                space_before_pt: None,
                space_after_pt: None,
                line_spacing: None,
                line_spacing_pt: None,
                bullet_char: None,
                bullet_none: Some(true),
                table_row: None,
                table_col: None,
            },
        ],
        "bullet_none replace",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains("<a:buNone/>"), "buNone missing: {xml}");
    let sb = xml.find("<a:spcBef").expect("spcBef present");
    let bu = xml.find("<a:buNone").expect("buNone present");
    assert!(sb < bu, "buNone must follow spcBef: {xml}");
    assert!(
        xml.matches("<a:buNone").count() == 1 && !xml.contains("<a:buChar"),
        "exactly one bullet-group member: {xml}"
    );
}

#[test]
fn set_paragraph_props_bullet_refusals() {
    // C5-remainder item 1 (INV-2): a two-bullet payload, a multi-char and an
    // empty bullet_char all refuse OOX-E-096 BEFORE any mutation.
    let data = sample_pptx("Hello");
    // bullet_char + bullet_none=true → two bullet-group members.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: Some("\u{2022}".into()),
            bullet_none: Some(true),
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "bullet_char + bullet_none=true",
    );
    // Multi-char bullet_char → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: Some("ab".into()),
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "bullet_char multi-char",
    );
    // Empty bullet_char → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "TextBox 1".into(),
            paragraph_index: 0,
            level: None,
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: Some(String::new()),
            bullet_none: None,
            table_row: None,
            table_col: None,
        }],
        "OOX-E-096",
        "bullet_char empty",
    );
    // A bullet-only op is NOT a no-field op (the no-field list includes the
    // bullet fields) — the positive path is proven by the write tests above.
}

#[test]
fn set_paragraph_props_table_cell_paragraph() {
    // C5-remainder item 2: paragraph-level props on a table-cell paragraph,
    // addressed via table_row/table_col (python-pptx
    // `table.cell(1, 0).text_frame.paragraphs[0]`). The write lands in the
    // A2 cell's paragraph ONLY (surgical).
    let data = sample_pptx("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: Some("center".into()),
            space_before_pt: Some(6.0),
            space_after_pt: None,
            line_spacing: Some(1.5),
            line_spacing_pt: None,
            bullet_char: Some("\u{2022}".into()),
            bullet_none: None,
            table_row: Some(1),
            table_col: Some(0),
        }],
        "set_paragraph_props table cell",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    // Locate the (1, 0) cell — the one carrying A2 — and assert the props
    // landed inside it.
    let chunks: Vec<&str> = xml.split("<a:tc>").collect();
    let cell_idx = chunks
        .iter()
        .position(|c| c.contains(">A2<"))
        .expect("A2 cell present");
    let cell = chunks[cell_idx];
    assert!(cell.contains(r#"algn="ctr""#), "cell algn missing: {cell}");
    assert!(cell.contains(r#"lvl="1""#), "cell lvl missing: {cell}");
    assert!(
        cell.contains(r#"spcPct val="150000""#),
        "cell lnSpc missing: {cell}"
    );
    assert!(
        cell.contains(r#"spcPts val="600""#),
        "cell spcBef missing: {cell}"
    );
    assert!(
        cell.contains("<a:buChar char=\"\u{2022}\"/>"),
        "cell buChar missing: {cell}"
    );
    // Surgical: the sibling cells (B1, B2, and the shape's own textbox) are
    // untouched — no buChar outside the addressed cell.
    for (idx, other) in chunks.iter().enumerate() {
        if idx == cell_idx {
            continue;
        }
        assert!(
            !other.contains("<a:buChar"),
            "buChar leaked outside the addressed cell: {other}"
        );
    }
    assert!(
        xml.contains(">A1<") && xml.contains(">B1<"),
        "cells untouched"
    );
    assert!(xml.contains(">Hello<"), "shape run untouched");
}

#[test]
fn set_paragraph_props_table_cell_refusals() {
    // C5-remainder item 2 (INV-2): half a cell address, an out-of-range
    // cell, an out-of-range paragraph index inside a valid cell, and a
    // table-less shape target all refuse honestly.
    let data = sample_pptx("Hello");
    // Only table_row (no table_col) → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: Some(0),
            table_col: None,
        }],
        "OOX-E-096",
        "table_row without table_col",
    );
    // Only table_col → OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: Some(0),
        }],
        "OOX-E-096",
        "table_col without table_row",
    );
    // Cell out of range (the fixture table is 2x2) → OOX-E-042.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: Some(5),
            table_col: Some(0),
        }],
        "OOX-E-042",
        "cell out of range",
    );
    // Paragraph index out of range inside a valid cell (1 paragraph) →
    // OOX-E-096.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "3".into(),
            paragraph_index: 5,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: Some(0),
            table_col: Some(0),
        }],
        "OOX-E-096",
        "cell paragraph index OOR",
    );
    // Shape without a table (id=2, the textbox) + cell addressing →
    // OOX-E-066.
    apply_err(
        &data,
        vec![PatchOp::PptxSetParagraphProps {
            slide_id: "0".into(),
            shape_id: "2".into(),
            paragraph_index: 0,
            level: Some(1),
            alignment: None,
            space_before_pt: None,
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: None,
            bullet_char: None,
            bullet_none: None,
            table_row: Some(0),
            table_col: Some(0),
        }],
        "OOX-E-066",
        "shape without table + cell addressing",
    );
}

#[test]
fn set_table_props_bare_table_refuses_dimensions() {
    // C5-remainder item 3: a bare table (graphicFrame without <p:xfrm>)
    // refuses the dimension fields — python-pptx raises InvalidXmlError on
    // exactly this edge (measured 1.0.2) and ECMA-376 requires p:xfrm on a
    // graphicFrame; stichos does not fabricate geometry.
    let data = deck_with_slide(&slide_xml_bare_table("Hello"));
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: Some(vec![100.0, 200.0]),
            row_heights_pt: None,
        }],
        "OOX-E-095",
        "bare table col widths",
    );
    apply_err(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: None,
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: Some(vec![30.0, 45.0]),
        }],
        "OOX-E-095",
        "bare table row heights",
    );
    // The refusal is scoped to the extent-sync contract: the non-extent
    // fields still work on a bare table, and no xfrm is fabricated.
    let out = apply_ok(
        &data,
        vec![PatchOp::PptxSetTableProps {
            slide_id: "0".into(),
            shape_id: None,
            table_style_id: Some("{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}".into()),
            first_row: None,
            band_row: None,
            col_widths_pt: None,
            row_heights_pt: None,
        }],
        "bare table style id",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("5C22544A-7EE6-4342-B048-85BDC9FD1C3A"),
        "tableStyleId must still write on a bare table: {xml}"
    );
    assert!(
        !xml.contains("<p:xfrm>"),
        "no xfrm may be fabricated: {xml}"
    );
}

// ---------------------------------------------------------------------------
// G2 (reverify P1 / report 06 N2) — replace_text id resolution: the
// inspect-emitted ids (BOTH systems) must resolve, and the mutation must
// actually land in the output bytes.
//
// Two defects pinned here:
// 1. `route_replace_text` only searched physical XML `id`/`w:id` attributes —
//    reader-minted `id-…` ids (the `--detail full` surface id and the `--ids`
//    tagged-tree id) refused OOX-E-081 even though inspect emitted them;
// 2. the step-5 serialization gate dropped span-mutated parts (a fresh parse
//    of the spliced source is never "dirty"), so even a MATCHED replace_text
//    reported changed_parts while writing the ORIGINAL bytes.
// ---------------------------------------------------------------------------

/// The two inspect-emitted id systems for the fixture's FIRST shape: the
/// surface id (the IR element's own reader-minted id, `--detail full`) and
/// the tagged-tree id (the `ir_convert::build_slide_node` derivation,
/// `--ids`).
fn first_shape_inspect_ids(body: &str) -> (String, String) {
    let data = sample_pptx(body);
    let pkg = parse_opc(&data).expect("fixture must parse");
    let read = read_pptx(&pkg).expect("reader must read the fixture");
    let pres: Presentation = serde_json::from_slice(&read.ir).expect("IR deserializes");
    let el = pres
        .slides
        .first()
        .and_then(|s| s.elements.first())
        .expect("fixture slide carries the textbox element");
    let surface = el.id.to_string();
    let tagged =
        gp_core::ir::ElementId::derive("shape", &[&format!("shape:{}", el.kind_str())], el)
            .to_string();
    assert_ne!(surface, tagged, "the two id systems must differ");
    (surface, tagged)
}

/// IR read-back of the first shape's text after a write.
fn first_shape_text(out: &[u8]) -> String {
    let pkg = parse_opc(out).expect("output must parse");
    let read = read_pptx(&pkg).expect("reader must read the output");
    let pres: Presentation = serde_json::from_slice(&read.ir).expect("IR deserializes");
    pres.slides[0].elements[0].text.clone().unwrap_or_default()
}

#[test]
fn replace_text_resolves_inspect_surface_id() {
    let data = sample_pptx("Hello");
    let (surface, _tagged) = first_shape_inspect_ids("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&surface),
            old: "Hello".into(),
            new: "G2 Surface".into(),
        }],
        "replace_text surface id",
    );
    // The bytes must carry the new text — the pre-G2 step-5 gate wrote the
    // original part even for matched mutations.
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("G2 Surface"),
        "replaced text must land in slide1.xml: {xml}"
    );
    assert!(!xml.contains(">Hello<"), "old text must be gone: {xml}");
    // IR read-back agrees.
    assert_eq!(first_shape_text(&out), "G2 Surface");
    // Surgical scope: exactly one part changed, nothing removed.
    let (changed, removed) = diff_parts(&data, &out);
    assert!(removed.is_empty(), "no part may be removed: {removed:?}");
    assert_eq!(
        changed,
        vec!["ppt/slides/slide1.xml".to_string()],
        "exactly the target slide may change"
    );
    // The table cell text on the same slide is untouched.
    assert!(xml.contains(">A1<"), "table cell text must survive: {xml}");
}

#[test]
fn replace_text_resolves_tagged_tree_id() {
    let data = sample_pptx("Hello");
    let (_surface, tagged) = first_shape_inspect_ids("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&tagged),
            old: "Hello".into(),
            new: "G2 Tagged".into(),
        }],
        "replace_text tagged-tree id",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains("G2 Tagged"),
        "replaced text must land in slide1.xml: {xml}"
    );
    assert!(!xml.contains(">Hello<"), "old text must be gone: {xml}");
    assert_eq!(first_shape_text(&out), "G2 Tagged");
    let (changed, removed) = diff_parts(&data, &out);
    assert!(removed.is_empty(), "no part may be removed: {removed:?}");
    assert_eq!(
        changed,
        vec!["ppt/slides/slide1.xml".to_string()],
        "exactly the target slide may change"
    );
}

#[test]
fn replace_text_unknown_id_refuses() {
    // A1/INV-2: a genuinely unknown id still refuses honestly — no silent
    // no-op, no output.
    let data = sample_pptx("Hello");
    apply_err(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str("id-deadbeefdead"),
            old: "Hello".into(),
            new: "Nope".into(),
        }],
        "OOX-E-081",
        "replace_text unknown id",
    );
    // A slide-level id is not text-editable — honest refusal too (G2 scope:
    // shape/element ids resolve; slide ids do not carry text).
    let pkg = parse_opc(&data).expect("fixture must parse");
    let read = read_pptx(&pkg).expect("reader");
    let pres: Presentation = serde_json::from_slice(&read.ir).expect("IR");
    let slide_id = pres.slides[0].id.to_string();
    apply_err(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&slide_id),
            old: "Hello".into(),
            new: "Nope".into(),
        }],
        "OOX-E-081",
        "replace_text slide-level id",
    );
}

// ---------------------------------------------------------------------------
// G2 follow-up (reverify P1 corruption class, lead-verified) — the text-
// carrier guard.  `apply_element_text`'s fallback branch injects a RAW text
// child at the element level when the target subtree carries no text
// carrier (schema-invalid `<p:sp>ALPHA</p:sp>`, silently ignored by
// python-pptx read-backs).  `route_replace_text` must REFUSE such targets
// with OOX-E-100 instead — on BOTH resolution stages (reader-minted ids and
// physical XML ids).
// ---------------------------------------------------------------------------

/// Slide with an EMPTY title placeholder (`<p:ph type="title"/>`, txBody
/// holding an empty `<a:p/>` — no run, no text carrier) plus a text-bearing
/// textbox.  The lead's G2-follow-up repro: replace_text on the placeholder's
/// inspect-emitted id used to inject `ALPHA` as a raw `<p:sp>` child.
fn slide_xml_empty_title_placeholder() -> Vec<u8> {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="3" name="TextBox 2"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="914400" y="914400"/><a:ext cx="2743200" cy="457200"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:t>alpha beta gamma</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
        .as_bytes()
        .to_vec()
}

/// The lead repro at the adapter level: the EMPTY title placeholder's
/// reader-minted surface id refuses OOX-E-100 (no mutation, no output — the
/// writer returns Err, so no bytes are written at all), while the text-bearing
/// textbox's id on the SAME slide still applies (positive control).
#[test]
fn replace_text_empty_title_placeholder_refuses_not_text_editable() {
    let data = deck_with_slide(&slide_xml_empty_title_placeholder());
    let pkg = parse_opc(&data).expect("fixture must parse");
    let read = read_pptx(&pkg).expect("reader must read the fixture");
    let pres: Presentation = serde_json::from_slice(&read.ir).expect("IR deserializes");
    let placeholder = pres.slides[0]
        .elements
        .iter()
        .find(|el| el.kind_str().starts_with("placeholder"))
        .expect("fixture slide carries the title placeholder");
    let textbox = pres.slides[0]
        .elements
        .iter()
        .find(|el| el.kind_str() == "text")
        .expect("fixture slide carries the textbox");

    // REFUSAL: the placeholder id (resolved to the real `<p:sp>` but with no
    // text carrier) refuses OOX-E-100 — never the raw-text injection.
    let pkg2 = parse_opc(&data).expect("fixture must parse");
    match PptxPatchWriter::new(
        &pkg2,
        vec![PatchOp::ReplaceText {
            elem: placeholder.id.clone(),
            old: "alpha".into(),
            new: "ALPHA".into(),
        }],
    )
    .write()
    {
        Ok(r) => panic!(
            "the empty placeholder must refuse OOX-E-100, got Ok with {:?}",
            r.diagnostics
        ),
        Err(diags) => assert!(
            diags
                .iter()
                .any(|d| d.severity == Severity::Error && d.code == "OOX-E-100"),
            "expected OOX-E-100, got {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        ),
    }

    // POSITIVE CONTROL: the text-bearing textbox on the same slide applies.
    let out = apply_ok(
        &data,
        vec![PatchOp::ReplaceText {
            elem: textbox.id.clone(),
            old: "alpha beta gamma".into(),
            new: "ALPHA".into(),
        }],
        "replace_text textbox (positive control)",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(">ALPHA<"), "textbox text must land: {xml}");
    // The refusal must not have leaked into the accepted output: no raw text
    // child directly under any `<p:sp>` (the corruption signature).
    assert!(
        !xml.contains("</p:txBody>ALPHA</p:sp>"),
        "no raw-text injection at the shape level: {xml}"
    );
}

/// Physical-id variant (G2 observation #2, now proven reachable): a numeric
/// elem matching a `p:cNvPr @id` — a non-text carrier — refuses OOX-E-100
/// instead of injecting raw text into the cNvPr.
#[test]
fn replace_text_physical_cnvpr_id_refuses() {
    let data = sample_pptx("Hello");
    // cNvPr id="2" is the textbox's non-text carrier node.
    apply_err(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str("2"),
            old: "Hello".into(),
            new: "JUNK".into(),
        }],
        "OOX-E-100",
        "replace_text physical cNvPr id",
    );
}

// ---------------------------------------------------------------------------
// G5 (D4 — report 04 §4.4) — replace_text `old` validation (pptx).  A
// non-empty `old` must EQUAL the resolved target's reader-computed text (the
// `a:t` concatenation); a mismatch refuses GP-E-013 instead of blindly
// overwriting.  An empty `old` stays the unconditional-set form.
// ---------------------------------------------------------------------------

#[test]
fn replace_text_old_mismatch_refuses() {
    let data = sample_pptx("Hello");
    let (surface, _tagged) = first_shape_inspect_ids("Hello");
    let pkg = parse_opc(&data).expect("fixture must parse");
    match PptxPatchWriter::new(
        &pkg,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&surface),
            old: "Helo".into(), // typo — the actual text is "Hello"
            new: "Goodbye".into(),
        }],
    )
    .write()
    {
        Ok(r) => panic!(
            "a mismatched old must refuse GP-E-013, got Ok with {:?}",
            r.diagnostics
        ),
        Err(diags) => {
            let d = diags
                .iter()
                .find(|d| d.code == "GP-E-013")
                .expect("GP-E-013 must be emitted");
            assert_eq!(d.severity, Severity::Error);
            assert!(
                d.message.contains("Hello"),
                "the diagnostic must name the actual text: {}",
                d.message
            );
            assert!(
                d.message.contains("Helo"),
                "the diagnostic must name the expected text: {}",
                d.message
            );
        }
    }
}

#[test]
fn replace_text_matching_old_applies() {
    let data = sample_pptx("Hello");
    let (surface, _tagged) = first_shape_inspect_ids("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&surface),
            old: "Hello".into(),
            new: "Goodbye".into(),
        }],
        "replace_text matching old",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(xml.contains(">Goodbye<"), "matching old must apply: {xml}");
    assert!(!xml.contains(">Hello<"), "old text must be gone: {xml}");
}

#[test]
fn replace_text_empty_old_sets_unconditionally() {
    let data = sample_pptx("Hello");
    let (surface, _tagged) = first_shape_inspect_ids("Hello");
    let out = apply_ok(
        &data,
        vec![PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&surface),
            old: "".into(),
            new: "Unconditional".into(),
        }],
        "replace_text empty old",
    );
    let xml = part_text(&out, "ppt/slides/slide1.xml");
    assert!(
        xml.contains(">Unconditional<"),
        "empty old must set unconditionally: {xml}"
    );
}
