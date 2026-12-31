// SPDX-License-Identifier: MIT OR Apache-2.0
//! pptx read-remainder guard tests (the non-chart leftovers of the alignment
//! audit): placeholder TYPE, `<a:br>` line breaks, and the multi-master
//! `surface.pptx.masters[]` block.
//!
//! Contract under test (additive-only — C7 schema stays 1.9.0; the surface is
//! a projection, new keys are additive):
//! - `shapes[].placeholder_type` — the raw `<p:ph @type>` (B2 remainder),
//!   emitted only when the shape's `<p:ph>` carries one. A TYPELESS `<p:ph>`
//!   honestly carries NO `placeholder_type` (the inherited type is not package
//!   data on the shape — never python-pptx's implicit `OBJECT` default, the
//!   `Chart::legend_pos` precedent). `kind` keeps its pre-existing shape
//!   (`placeholder:{type}` when typed, `shape` when typeless).
//! - `paragraphs[].runs[]` — an `<a:br>` line break is carried at its exact
//!   position as a run with `text: "\n"` + `line_break: true` (B2 remainder;
//!   python-pptx renders the same break as `"\v"` inside `paragraph.text`),
//!   so the paragraph `text` (run concatenation) keeps the break in place.
//!   Regular `<a:r>` runs carry no `line_break` key (emit-what-is-set).
//! - `masters[]` — B2 remainder (multi-master read surface): deck-level
//!   `{name, part_uri?, layouts[]}` per master, each layout `{part_uri,
//!   name?}` (`name` = the layout's `<p:cSld @name>`, honestly omitted when
//!   absent). Master count = array length. The block is emitted only when the
//!   package carries masters (honest absence — no `masters` key otherwise).
//! - Regression: the pre-existing surface (slides/layout link/shapes/
//!   paragraphs/pagination) is unchanged.
//!
//! All fixtures are SYNTHETIC (built in-test), following the
//! `inspect_surface_b2.rs` pattern (corpus blobs are gitignored; D2 forbids
//! adding corpus fixtures).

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

/// The remainder fixture deck (1 slide), parameterized by master count:
///
/// - Slide shapes (tree order):
///   - title placeholder `<p:ph type="title" idx="0"/>` — "Remainder Title";
///   - typed body placeholder `<p:ph type="body" idx="1"/>` — "Typed body";
///   - TYPELESS placeholder `<p:ph idx="2"/>` — "Typeless body";
///   - text box "TextBox 4" with one paragraph carrying an `<a:br/>`:
///     `<a:r>line1</a:r><a:br/><a:r>line2</a:r>` (python-pptx renders this
///     as `paragraph.text == "line1\vline2"`).
/// - `masters` slide masters (0, 1, or 2): master1 declares NO `<p:sldMaster
///   @name>` (the reader's URI-derived fallback name applies — the same shape
///   as the multi-master corpus fixture); master2 declares
///   `@name="Second Master"`. Each master's rels point at one layout
///   (`slideLayout1` cSld name "AlphaLayout" / `slideLayout2` cSld name
///   "BetaLayout").
/// - The slide's layout rel points at `slideLayout1`.
///
/// Element stream: 4 shapes × 1 paragraph = 4 elements.
fn build_remainder_fixture(master_count: usize) -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideLayouts/slideLayout2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/><Override PartName="/ppt/slideMasters/slideMaster2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/></Types>"#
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
<p:sld xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld name="Remainder Slide"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr/><p:nvPr><p:ph type="title" idx="0"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Remainder Title</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="3" name="Content Placeholder 2"/><p:cNvSpPr/><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Typed body</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="4" name="Content Placeholder 3"/><p:cNvSpPr/><p:nvPr><p:ph idx="2"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Typeless body</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="5" name="TextBox 4"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="2400000"/><a:ext cx="3000000" cy="1000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>line1</a:t></a:r><a:br><a:rPr lang="en-US"/></a:br><a:r><a:rPr lang="en-US"/><a:t>line2</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
    );

    let slide1_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
    );

    // Layouts: cSld-declared names (the resolve_layout_name source — what
    // python-pptx `SlideLayout.name` reads).
    let layout1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" type="title"><p:cSld name="AlphaLayout"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
    );
    let layout2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" type="blank"><p:cSld name="BetaLayout"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
    );

    // Master 1: NO root @name (the reader's URI-derived fallback applies —
    // the multi-master corpus fixture carries the same shape).
    let master1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1"/></p:sldMaster>"#
    );
    // Master 2: declares @name.
    let master2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" name="Second Master"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1"/></p:sldMaster>"#
    );

    let master1_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
    );
    let master2_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL_LAYOUT}" Target="../slideLayouts/slideLayout2.xml"/></Relationships>"#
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
        "ppt/slideLayouts/slideLayout2.xml".to_string(),
        layout2.into_bytes(),
    );
    if master_count >= 1 {
        parts.insert(
            "ppt/slideMasters/slideMaster1.xml".to_string(),
            master1.into_bytes(),
        );
        parts.insert(
            "ppt/slideMasters/_rels/slideMaster1.xml.rels".to_string(),
            master1_rels.into_bytes(),
        );
    }
    if master_count >= 2 {
        parts.insert(
            "ppt/slideMasters/slideMaster2.xml".to_string(),
            master2.into_bytes(),
        );
        parts.insert(
            "ppt/slideMasters/_rels/slideMaster2.xml.rels".to_string(),
            master2_rels.into_bytes(),
        );
    }
    build_zip(&parts)
}

fn surface_of(master_count: usize) -> serde_json::Value {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(
        &dir,
        "remainder.pptx",
        &build_remainder_fixture(master_count),
    );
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

// ---------------------------------------------------------------------------
// Item 1 — placeholder TYPE (B2 remainder)
// ---------------------------------------------------------------------------

/// A typed `<p:ph>` surfaces its raw `@type` as `placeholder_type` (alongside
/// the pre-existing `placeholder:{type}` kind + `placeholder_idx`); a TYPELESS
/// `<p:ph>` honestly carries NO `placeholder_type` (kind stays `shape`).
#[test]
fn placeholder_type_surfaces() {
    let pptx = surface_of(1);
    let slide = &pptx["slides"][0];
    let shapes = slide["shapes"].as_array().expect("shapes array");

    // Typed title placeholder.
    let title = shapes
        .iter()
        .find(|s| s["name"].as_str() == Some("Title 1"))
        .expect("title placeholder");
    assert_eq!(title["kind"].as_str(), Some("placeholder:title"));
    assert_eq!(title["placeholder_type"].as_str(), Some("title"));
    assert_eq!(title["placeholder_idx"].as_u64(), Some(0));

    // Typed body placeholder.
    let typed = shapes
        .iter()
        .find(|s| s["placeholder_idx"].as_u64() == Some(1))
        .expect("typed body placeholder");
    assert_eq!(typed["kind"].as_str(), Some("placeholder:body"));
    assert_eq!(typed["placeholder_type"].as_str(), Some("body"));

    // TYPELESS placeholder: honest absence — no `placeholder_type` key, kind
    // stays `shape` (the pre-existing B2 behavior, unchanged).
    let typeless = shapes
        .iter()
        .find(|s| s["placeholder_idx"].as_u64() == Some(2))
        .expect("typeless placeholder");
    assert_eq!(typeless["kind"].as_str(), Some("shape"));
    assert!(
        typeless.get("placeholder_type").is_none(),
        "a typeless <p:ph> must honestly carry no placeholder_type (never \
         python-pptx's implicit OBJECT default): {typeless}"
    );
}

// ---------------------------------------------------------------------------
// Item 2 — `<a:br>` line breaks (B2 remainder)
// ---------------------------------------------------------------------------

/// An `<a:br/>` between two runs surfaces at its exact position: a run with
/// `text: "\n"` + `line_break: true`; the paragraph `text` (run concatenation)
/// keeps the break; regular runs carry no `line_break` key.
#[test]
fn line_break_surfaces() {
    let pptx = surface_of(1);
    let slide = &pptx["slides"][0];
    let shapes = slide["shapes"].as_array().expect("shapes array");

    let tb = shapes
        .iter()
        .find(|s| s["name"].as_str() == Some("TextBox 4"))
        .expect("text box");
    let paras = tb["paragraphs"].as_array().expect("paragraphs");
    assert_eq!(paras.len(), 1);

    // Paragraph text = run concatenation, break kept in position.
    assert_eq!(paras[0]["text"].as_str(), Some("line1\nline2"));

    let runs = paras[0]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 3, "two runs + one break entry");
    assert_eq!(runs[0]["text"].as_str(), Some("line1"));
    assert!(runs[0].get("line_break").is_none());
    assert_eq!(runs[1]["text"].as_str(), Some("\n"));
    assert_eq!(runs[1]["line_break"].as_bool(), Some(true));
    assert_eq!(runs[2]["text"].as_str(), Some("line2"));
    assert!(runs[2].get("line_break").is_none());

    // The surface invariant holds: text == concatenation of run texts.
    let joined: String = runs
        .iter()
        .map(|r| r["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(joined, paras[0]["text"].as_str().unwrap());
}

// ---------------------------------------------------------------------------
// Item 3 — multi-master surface (B2 remainder / D2 §11.4 #5)
// ---------------------------------------------------------------------------

/// A two-master deck surfaces `masters[]`: per master name + part URI + its
/// layouts (part URI + `<p:cSld @name>`), in master-part order. Master 1
/// carries the reader's URI-derived fallback name (no `<p:sldMaster @name>`
/// in the package); master 2 declares `@name`.
#[test]
fn masters_surface() {
    let pptx = surface_of(2);
    let masters = pptx["masters"].as_array().expect("masters array");
    assert_eq!(masters.len(), 2, "both masters surface (master count)");

    let m1 = &masters[0];
    assert_eq!(
        m1["part_uri"].as_str(),
        Some("ppt/slideMasters/slideMaster1.xml")
    );
    assert!(
        m1["name"]
            .as_str()
            .is_some_and(|n| n.starts_with("master-")),
        "master1 declares no @name — the reader's URI-derived fallback \
         applies: {m1}"
    );
    let l1 = m1["layouts"].as_array().expect("master1 layouts");
    assert_eq!(l1.len(), 1, "layout count");
    assert_eq!(
        l1[0]["part_uri"].as_str(),
        Some("ppt/slideLayouts/slideLayout1.xml")
    );
    assert_eq!(l1[0]["name"].as_str(), Some("AlphaLayout"));

    let m2 = &masters[1];
    assert_eq!(
        m2["part_uri"].as_str(),
        Some("ppt/slideMasters/slideMaster2.xml")
    );
    assert_eq!(m2["name"].as_str(), Some("Second Master"));
    let l2 = m2["layouts"].as_array().expect("master2 layouts");
    assert_eq!(l2.len(), 1, "layout count");
    assert_eq!(
        l2[0]["part_uri"].as_str(),
        Some("ppt/slideLayouts/slideLayout2.xml")
    );
    assert_eq!(l2[0]["name"].as_str(), Some("BetaLayout"));
}

/// A single-master deck still surfaces correctly (regression): one master,
/// its layout, AND the pre-existing slide surface (layout link, shapes,
/// pagination) unchanged.
#[test]
fn single_master_regression() {
    let pptx = surface_of(1);
    let masters = pptx["masters"].as_array().expect("masters array");
    assert_eq!(masters.len(), 1);
    assert_eq!(
        masters[0]["part_uri"].as_str(),
        Some("ppt/slideMasters/slideMaster1.xml")
    );
    assert_eq!(
        masters[0]["layouts"][0]["name"].as_str(),
        Some("AlphaLayout")
    );

    // The pre-existing slide surface is intact.
    let slide = &pptx["slides"][0];
    assert_eq!(
        slide["layout"]["part_uri"].as_str(),
        Some("ppt/slideLayouts/slideLayout1.xml")
    );
    assert_eq!(slide["layout"]["name"].as_str(), Some("AlphaLayout"));
    assert_eq!(slide["shapes_total"].as_u64(), Some(4));
    let pag = &pptx["pagination"];
    assert_eq!(pag["elements_total"].as_u64(), Some(4));
    assert_eq!(pag["truncated"].as_bool(), Some(false));
}

/// Honest absence: a deck with NO master parts carries no `masters` key
/// (emit-what-is-set at block level — like `charts`).
#[test]
fn no_masters_emits_no_block() {
    let pptx = surface_of(0);
    assert!(
        pptx.get("masters").is_none(),
        "a deck without master parts must not fabricate a masters block: {pptx}"
    );
    // The rest of the surface still works.
    assert_eq!(pptx["slides"].as_array().expect("slides").len(), 1);
}

// ---------------------------------------------------------------------------
// Item 4 — run-level hyperlinks (C3 read side, alignment-audit §10.5)
// ---------------------------------------------------------------------------

/// The hyperlink fixture deck (1 slide): a text box "TextBox 1" whose single
/// paragraph carries three runs —
/// * "ext": `<a:rPr><a:hlinkClick r:id="rIdH1" tooltip="HL Tip"/></a:rPr>`
///   (the external-link run; rel `rIdH1` → external hyperlink rel, URL target),
/// * "plain": no rPr (honest absence — no hyperlink key),
/// * "jump": `<a:rPr><a:hlinkClick r:id="rIdH2"/></a:rPr>` (the internal
///   slide-jump run; rel `rIdH2` → an INTERNAL slide-type rel targeting
///   `slide2.xml` — the PowerPoint slide-jump form).
///
/// The slide's layout rel is unchanged (`rIdL1` → slideLayout1).
fn build_hyperlink_fixture() -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/></Types>"#.to_string();

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#.to_string();

    let presentation = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldIdLst><p:sldId id="256" r:id="rId1"/></p:sldIdLst></p:presentation>"#.to_string();

    let presentation_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/></Relationships>"#.to_string();

    let slide1 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3000000" cy="1000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"><a:hlinkClick r:id="rIdH1" tooltip="HL Tip"/></a:rPr><a:t>ext</a:t></a:r><a:r><a:t>plain</a:t></a:r><a:r><a:rPr lang="en-US"><a:hlinkClick r:id="rIdH2"/></a:rPr><a:t>jump</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#.to_string();

    let slide1_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rIdL1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/hl" TargetMode="External"/><Relationship Id="rIdH2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slide2.xml"/></Relationships>"#.to_string();

    let layout1 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" type="blank"><p:cSld name="BlankLayout"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#.to_string();

    let master1 = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1"/></p:sldMaster>"#.to_string();

    let master1_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#.to_string();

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

/// C3 read side (alignment-audit §10.5): a run whose `<a:rPr>` carries
/// `<a:hlinkClick>` surfaces a `hyperlink` object — the EXTERNAL target is
/// the URL verbatim (python-pptx `run.hyperlink.address` parity) with
/// `tooltip`/`rid` when set; the INTERNAL slide-jump target is the rel target
/// resolved to its package part URI (the xlsx W7c / docx convention); a run
/// WITHOUT `hlinkClick` honestly carries NO `hyperlink` key (emit-what-is-set).
#[test]
fn hyperlink_surfaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "hyperlink.pptx", &build_hyperlink_fixture());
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

    let slide = &v["surface"]["pptx"]["slides"][0];
    let shapes = slide["shapes"].as_array().expect("shapes array");
    let tb = shapes
        .iter()
        .find(|s| s["name"].as_str() == Some("TextBox 1"))
        .expect("text box");
    let runs = tb["paragraphs"][0]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 3);

    // External link: URL verbatim + tooltip + r:id.
    let h0 = &runs[0]["hyperlink"];
    assert_eq!(h0["target"].as_str(), Some("https://example.com/hl"));
    assert_eq!(h0["tooltip"].as_str(), Some("HL Tip"));
    assert_eq!(h0["rid"].as_str(), Some("rIdH1"));

    // Plain run: honest absence — no `hyperlink` key, never fabricated.
    assert!(
        runs[1].get("hyperlink").is_none(),
        "a run without hlinkClick must not carry a hyperlink: {}",
        runs[1]
    );

    // Internal slide jump: the rel target resolved to the package part URI
    // (python-pptx surfaces the raw "slide2.xml"; this surface the
    // unambiguous package URI — the documented mapping).
    let h2 = &runs[2]["hyperlink"];
    assert_eq!(h2["target"].as_str(), Some("ppt/slides/slide2.xml"));
    assert_eq!(h2["rid"].as_str(), Some("rIdH2"));
    assert!(
        h2.get("tooltip").is_none(),
        "no tooltip attribute — honest absence: {h2}"
    );
}
