// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wave F4 pptx read-remainder surface guard tests (audit §14.5 + P5):
//! bullet fields, table-cell hyperlinks, shape rotation, picture crop, and
//! placeholder inherited geometry with provenance.
//!
//! Contract under test (additive-only — C7 schema stays 1.9.0; the surface is
//! a projection, new keys are additive):
//! - `paragraphs[].bullet_char` — the `<a:buChar @char>` verbatim (an empty
//!   `@char` is dropped — the write route refuses it);
//!   `bullet_autonum_type` — the raw `<a:buAutoNum @type>`;
//!   `bullet_none` — `true` ONLY when the paragraph carries `<a:buNone/>`
//!   (an explicit "no bullet", distinct from the key's absence, which means
//!   unspecified/inherited);
//!   `bullet_size_pct` — `<a:buSzPct @val>` ÷ 1 000 (thousandths-of-percent
//!   → percent).  A paragraph with no bullet element carries NONE of the four.
//! - `table.cells[][]` — the structured cell paragraphs, PARALLEL to `rows`
//!   (same row window, `cells[row][col]` → that cell's paragraph objects with
//!   their runs, hyperlink included — audit §14.5 table-cell hyperlinks); the
//!   flat `rows` projection is unchanged.
//! - `shapes[].rotation` — degrees, `<a:xfrm @rot>` ÷ 60 000 (the writer's
//!   `CDEG_PER_DEG` convention; python-pptx `shape.rotation` parity); absent
//!   when the attribute is absent (never python-pptx's implicit 0.0).
//! - `shapes[].crop_left/crop_right/crop_top/crop_bottom` — picture-crop
//!   fractions, `<a:srcRect>` ÷ 100 000 (mirrors the W5 write
//!   representation; python-pptx `picture.crop_*` parity); absent per side
//!   when the attribute is absent.
//! - `shapes[].geometry_source` — `"layout"`/`"master"` provenance, present
//!   ONLY when the placeholder's geometry resolved from the
//!   slide→layout→master chain (the shape's own `<a:xfrm>` never carries it);
//!   RAW package attributes only — a bare `<p:ph/>` never matches (never
//!   python-pptx's implicit idx-0/OBJECT defaults, the `Chart::legend_pos`
//!   precedent).
//!
//! All fixtures are SYNTHETIC (built in-test), following the
//! `inspect_surface_pptx_remainder.rs` pattern (corpus blobs are gitignored;
//! D2 forbids adding corpus fixtures).

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::process::Command;

fn run_stichos(args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_stichos"))
        .args(args)
        .output()
        .expect("failed to run stichos");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

fn write_fixture(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> String {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("write fixture");
    path.to_string_lossy().to_string()
}

fn build_zip(parts: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (uri, data) in parts {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    zip.finish().expect("finish zip").into_inner()
}

const NS_A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const NS_P: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const REL_LAYOUT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";

/// The F4 fixture deck (1 slide), seven shapes in tree order:
///
/// 1. "BulletBox" — four paragraphs exercising the bullet group:
///    `buChar "•"` + `buSzPct 80000` (→ 80.0%), `buAutoNum arabicPeriod`,
///    `buNone` (explicit no-bullet), and a NO-bullet paragraph (honest
///    absence of all four keys);
/// 2. "TableF4" — a graphicFrame-wrapped 1×2 table; cell (0,0) one run with
///    `<a:hlinkClick r:id="rIdC1" tooltip="Cell Tip"/>` (external rel), cell
///    (0,1) one PLAIN run;
/// 3. "RotBox" — `<a:xfrm rot="2010000">` (33.5°) with off/ext;
/// 4. "PicF4" — `<a:blipFill><a:srcRect l="25000" t="10000" r="5000"
///    b="7500"/>` + `<a:xfrm rot="5400000">` (90°);
/// 5. "TitleF4" — `<p:ph type="title"/>` with an EMPTY `<p:spPr/>` (no
///    xfrm): the layout's title ph carries the geometry → `geometry_source`
///    `"layout"`;
/// 6. "BodyF4" — `<p:ph type="body"/>` with an EMPTY `<p:spPr/>`: the layout
///    body ph carries NO geometry, the MASTER body ph does →
///    `geometry_source` `"master"`;
/// 7. "PlainBox" — a plain text box with its own xfrm but no rot (honest
///    absence of `rotation`/`crop_*`/`geometry_source`).
///
/// Layout: title ph `<p:ph type="title" idx="0"/>` WITH xfrm (457200, 274320,
/// 8229600×1143000 EMU → 36.0/21.6/648.0/90.0 pt) — the real default-template
/// shape, so the idx-less slide title clone resolves through TYPE
/// UNIQUENESS — + body ph `<p:ph type="body"/>` WITHOUT xfrm. Master: body ph
/// `<p:ph type="body"/>` WITH xfrm (457200, 1600200, 8229600×3657600 EMU →
/// 36.0/126.0/648.0/288.0 pt), claimed via its slideLayout rel.
fn build_f4_fixture() -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/></Types>"#
        .to_string();

    let root_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#
    );

    let presentation = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#
    );

    let presentation_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/slide" Target="slides/slide1.xml"/></Relationships>"#
    );

    let slide1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld name="F4 Slide"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="BulletBox"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="6000000" cy="3000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/>
<a:p><a:pPr><a:buChar char="•"/><a:buSzPct val="80000"/></a:pPr><a:r><a:rPr lang="en-US"/><a:t>bullet item</a:t></a:r></a:p>
<a:p><a:pPr><a:buAutoNum type="arabicPeriod"/></a:pPr><a:r><a:rPr lang="en-US"/><a:t>numbered item</a:t></a:r></a:p>
<a:p><a:pPr><a:buNone/></a:pPr><a:r><a:rPr lang="en-US"/><a:t>no bullet item</a:t></a:r></a:p>
<a:p><a:r><a:rPr lang="en-US"/><a:t>plain item</a:t></a:r></a:p>
</p:txBody></p:sp>
<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="TableF4"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="0" y="3200000"/><a:ext cx="7000000" cy="365760"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1"/><a:tblGrid><a:gridCol w="3500000"/><a:gridCol w="3500000"/></a:tblGrid><a:tr h="365760"><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"><a:hlinkClick r:id="rIdC1" tooltip="Cell Tip"/></a:rPr><a:t>linked</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>plain</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>
<p:sp><p:nvSpPr><p:cNvPr id="4" name="RotBox"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm rot="2010000"><a:off x="6200000" y="0"/><a:ext cx="2800000" cy="900000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>rotated</a:t></a:r></a:p></p:txBody></p:sp>
<p:pic><p:nvPicPr><p:cNvPr id="5" name="PicF4"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr><p:blipFill><a:blip/><a:srcRect l="25000" t="10000" r="5000" b="7500"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm rot="5400000"><a:off x="6200000" y="1200000"/><a:ext cx="2800000" cy="2000000"/></a:xfrm></p:spPr></p:pic>
<p:sp><p:nvSpPr><p:cNvPr id="6" name="TitleF4"/><p:cNvSpPr/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Inherited title</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="7" name="BodyF4"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Inherited body</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="8" name="PlainBox"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="3600000"/><a:ext cx="3000000" cy="900000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>plain box</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
    );

    // Slide rels: the layout link (the inheritance chain's first stage) +
    // the external hyperlink rel for the table-cell run.
    let slide1_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rIdC1" Type="{NS_R}/hyperlink" Target="https://example.com/cell-link" TargetMode="External"/></Relationships>"#
    );

    // Layout: title ph WITH geometry (the layout-stage resolution source —
    // `idx="0"` like the real default template, so the idx-less slide title
    // clone resolves through TYPE UNIQUENESS, never a fabricated idx),
    // body ph WITHOUT geometry (the chain continues to the master).
    let layout1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" type="title"><p:cSld name="F4Layout"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title Ph"/><p:cNvSpPr/><p:nvPr><p:ph type="title" idx="0"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="274320"/><a:ext cx="8229600" cy="1143000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>layout title</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="3" name="Body Ph"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>layout body</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
    );

    // Master: body ph WITH geometry (the master-stage resolution source).
    let master1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" name="F4Master"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="Master Body Ph"/><p:cNvSpPr/><p:nvPr><p:ph type="body"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="457200" y="1600200"/><a:ext cx="8229600" cy="3657600"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>master body</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1"/></p:sldMaster>"#
    );

    // Master rels: claim the layout (the find_master_for_layout inverse walk).
    let master1_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
    );

    let mut parts = BTreeMap::new();
    parts.insert(
        "[Content_Types].xml".to_string(),
        content_types.into_bytes(),
    );
    parts.insert("_rels/.rels".to_string(), root_rels.into_bytes());
    parts.insert(
        "ppt/presentation.xml".to_string(),
        presentation.into_bytes(),
    );
    parts.insert(
        "ppt/_rels/presentation.xml.rels".to_string(),
        presentation_rels.into_bytes(),
    );
    parts.insert("ppt/slides/slide1.xml".to_string(), slide1.into_bytes());
    parts.insert(
        "ppt/slides/_rels/slide1.xml.rels".to_string(),
        slide1_rels.into_bytes(),
    );
    parts.insert(
        "ppt/slideLayouts/slideLayout1.xml".to_string(),
        layout1.into_bytes(),
    );
    parts.insert(
        "ppt/slideMasters/slideMaster1.xml".to_string(),
        master1.into_bytes(),
    );
    parts.insert(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(),
        master1_rels.into_bytes(),
    );
    build_zip(&parts)
}

fn surface() -> serde_json::Value {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "f4.pptx", &build_f4_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect --detail full failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let errors: Vec<_> = v
        .get("diagnostics")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|x| x["severity"].as_str() == Some("error"))
                .collect()
        })
        .unwrap_or_default();
    assert!(errors.is_empty(), "unexpected errors: {errors:?}");
    v["surface"]["pptx"].clone()
}

fn shape_by_name<'a>(pptx: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    pptx["slides"][0]["shapes"]
        .as_array()
        .expect("shapes array")
        .iter()
        .find(|s| s["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("shape {name} not surfaced"))
}

/// The fixture's single table shape (tables surface without a `name` — the
/// reader's table path does not extract cNvPr names, a pre-F4 limit).
fn table_shape(pptx: &serde_json::Value) -> &serde_json::Value {
    pptx["slides"][0]["shapes"]
        .as_array()
        .expect("shapes array")
        .iter()
        .find(|s| s["kind"].as_str() == Some("table"))
        .expect("table shape not surfaced")
}

// ---------------------------------------------------------------------------
// Item 1 — bullet fields (audit §14.5: buChar/buAutoNum/buNone read-back)
// ---------------------------------------------------------------------------

/// The four bullet-group forms surface per-paragraph (emit-what-is-set):
/// `bullet_char` verbatim + `bullet_size_pct` (÷ 1 000), `bullet_autonum_type`
/// raw, `bullet_none: true` ONLY for `<a:buNone/>`; a paragraph with no bullet
/// element carries NONE of the four keys.
#[test]
fn bullet_fields_surface() {
    let pptx = surface();
    let box_shape = shape_by_name(&pptx, "BulletBox");
    let paras = box_shape["paragraphs"].as_array().expect("paragraphs");
    assert_eq!(paras.len(), 4, "fixture paragraph count");

    // buChar "•" + buSzPct 80000 → 80.0%.
    assert_eq!(paras[0]["bullet_char"].as_str(), Some("•"));
    assert_eq!(paras[0]["bullet_size_pct"].as_f64(), Some(80.0));
    assert!(paras[0].get("bullet_autonum_type").is_none());
    assert!(paras[0].get("bullet_none").is_none());

    // buAutoNum arabicPeriod: the raw @type.
    assert_eq!(
        paras[1]["bullet_autonum_type"].as_str(),
        Some("arabicPeriod")
    );
    assert!(paras[1].get("bullet_char").is_none());
    assert!(paras[1].get("bullet_none").is_none());
    assert!(paras[1].get("bullet_size_pct").is_none());

    // buNone: the EXPLICIT "no bullet" — true ONLY here.
    assert_eq!(paras[2]["bullet_none"].as_bool(), Some(true));
    assert!(paras[2].get("bullet_char").is_none());
    assert!(paras[2].get("bullet_autonum_type").is_none());
    assert!(paras[2].get("bullet_size_pct").is_none());

    // No bullet element at all: honest absence of all four keys (never
    // fabricated — buNone stays ABSENT, not false).
    for key in [
        "bullet_char",
        "bullet_autonum_type",
        "bullet_none",
        "bullet_size_pct",
    ] {
        assert!(
            paras[3].get(key).is_none(),
            "a paragraph with no bullet element must not carry {key}: {}",
            paras[3]
        );
    }
}

// ---------------------------------------------------------------------------
// Item 2 — table-cell hyperlinks (audit §14.5)
// ---------------------------------------------------------------------------

/// `table.cells[][]` carries the structured cell paragraphs PARALLEL to
/// `rows`: the linked cell run surfaces `hyperlink {target, tooltip, rid}`
/// (the external rel resolved through the slide rels), the plain cell run
/// honestly carries no hyperlink, and the flat `rows` projection is unchanged.
#[test]
fn table_cell_hyperlink_surfaces() {
    let pptx = surface();
    let table = &table_shape(&pptx)["table"];
    let rows = table["rows"].as_array().expect("rows");
    assert_eq!(rows[0][0].as_str(), Some("linked"));
    assert_eq!(rows[0][1].as_str(), Some("plain"));

    let cells = table["cells"].as_array().expect("cells array");
    assert_eq!(cells.len(), rows.len(), "cells must stay parallel to rows");
    let linked_runs = cells[0][0].as_array().expect("cell paragraphs");
    assert_eq!(linked_runs.len(), 1);
    let hl = &linked_runs[0]["runs"][0]["hyperlink"];
    assert_eq!(hl["target"].as_str(), Some("https://example.com/cell-link"));
    assert_eq!(hl["tooltip"].as_str(), Some("Cell Tip"));
    assert_eq!(hl["rid"].as_str(), Some("rIdC1"));

    // The plain cell run: honest absence — no hyperlink key.
    let plain_runs = cells[0][1].as_array().expect("cell paragraphs");
    assert!(
        plain_runs[0]["runs"][0].get("hyperlink").is_none(),
        "a cell run without hlinkClick must not carry a hyperlink: {}",
        plain_runs[0]["runs"][0]
    );
}

// ---------------------------------------------------------------------------
// Item 3 — rotation + picture crop (audit §14.5 / P5)
// ---------------------------------------------------------------------------

/// `rotation` (degrees, `<a:xfrm @rot>` ÷ 60 000) and the `crop_*` fractions
/// (`<a:srcRect>` ÷ 100 000) surface on the shapes that carry them; a shape
/// with an xfrm but no `@rot`, and a pic side with no `@srcRect` attribute,
/// honestly carry NO key (never python-pptx's implicit 0.0 defaults).
#[test]
fn rotation_and_crop_surface() {
    let pptx = surface();

    // RotBox: rot="2010000" → 33.5°; no crop keys (not a picture).
    let rot = shape_by_name(&pptx, "RotBox");
    assert_eq!(rot["rotation"].as_f64(), Some(33.5));
    for key in ["crop_left", "crop_right", "crop_top", "crop_bottom"] {
        assert!(rot.get(key).is_none(), "RotBox must not carry {key}");
    }

    // PicF4: rot="5400000" → 90° + the four crop fractions.
    let pic = shape_by_name(&pptx, "PicF4");
    assert_eq!(pic["rotation"].as_f64(), Some(90.0));
    assert_eq!(pic["crop_left"].as_f64(), Some(0.25));
    assert_eq!(pic["crop_top"].as_f64(), Some(0.1));
    assert_eq!(pic["crop_right"].as_f64(), Some(0.05));
    assert_eq!(pic["crop_bottom"].as_f64(), Some(0.075));

    // PlainBox: an xfrm WITHOUT @rot — honest absence of the rotation key.
    let plain = shape_by_name(&pptx, "PlainBox");
    assert!(
        plain.get("rotation").is_none(),
        "a shape without @rot must not fabricate a rotation: {plain}"
    );
    assert!(plain.get("crop_left").is_none());
    assert!(plain.get("geometry_source").is_none());
}

// ---------------------------------------------------------------------------
// Item 4 — placeholder inherited geometry + provenance (audit §14.5 / P5)
// ---------------------------------------------------------------------------

/// A placeholder with no explicit `<a:xfrm>` resolves its geometry from the
/// slide→layout→master chain: the LAYOUT stage surfaces `geometry_source`
/// `"layout"` + the layout's off/ext; when the layout ph carries no geometry
/// the chain continues to the MASTER (`"master"`). A shape with its own xfrm
/// never carries `geometry_source`.
#[test]
fn inherited_geometry_surfaces_with_provenance() {
    let pptx = surface();

    // TitleF4: layout title ph has the geometry → "layout" stage.
    let title = shape_by_name(&pptx, "TitleF4");
    assert_eq!(title["geometry_source"].as_str(), Some("layout"));
    // 457200/274320/8229600/1143000 EMU ÷ 12 700 → 36.0/21.6/648.0/90.0 pt.
    assert_eq!(title["x_pt"].as_f64(), Some(36.0));
    assert_eq!(title["y_pt"].as_f64(), Some(21.6));
    assert_eq!(title["width_pt"].as_f64(), Some(648.0));
    assert_eq!(title["height_pt"].as_f64(), Some(90.0));

    // BodyF4: layout body ph has NO geometry → the master stage.
    let body = shape_by_name(&pptx, "BodyF4");
    assert_eq!(body["geometry_source"].as_str(), Some("master"));
    // 457200/1600200/8229600/3657600 EMU ÷ 12 700 → 36.0/126.0/648.0/288.0 pt.
    assert_eq!(body["x_pt"].as_f64(), Some(36.0));
    assert_eq!(body["y_pt"].as_f64(), Some(126.0));
    assert_eq!(body["width_pt"].as_f64(), Some(648.0));
    assert_eq!(body["height_pt"].as_f64(), Some(288.0));

    // RotBox/PlainBox carry their OWN xfrm — no geometry_source ever.
    let rot = shape_by_name(&pptx, "RotBox");
    assert!(
        rot.get("geometry_source").is_none(),
        "a shape with its own <a:xfrm> must not carry geometry_source: {rot}"
    );
}
