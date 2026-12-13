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

/// Minimal valid one-slide deck (presentation, slide, layout, master, rels, CT).
fn sample_pptx(body_text: &str) -> Vec<u8> {
    build_pptx_with_parts(vec![
        (
            "ppt/presentation.xml",
            &b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?><p:presentation xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId3\"/></p:sldMasterIdLst><p:sldIdLst><p:sldId id=\"256\" r:id=\"rId1\"/></p:sldIdLst><p:sldSz cx=\"9144000\" cy=\"6858000\"/></p:presentation>"[..],
        ),
        ("ppt/slides/slide1.xml", &slide_xml(body_text)),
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
