// SPDX-License-Identifier: MIT OR Apache-2.0
//! B2 guard tests: the `inspect` pptx content surface + the presentation read
//! surface it projects (structured paragraph/run text, table grid, placeholder
//! idx, slide→layout link, speaker notes, theme, core properties).
//!
//! Contract under test (additive-only, C7 schema 1.9.0 — `surface` was already
//! format-keyed in B1, so `surface.pptx` plugs in without a wire change):
//! - the default `summary` path emits NO `surface` key (byte-stable goldens);
//! - `--detail full` / `--detail feature` add `surface.pptx` with
//!   `slide_size`, `core_properties`, `theme`, `slides[]` (index/id/layout?/
//!   notes?/shapes[]/shapes_total) and `pagination`;
//! - the pagination unit is ELEMENT: a text shape contributes one element per
//!   paragraph, a table shape one per row, any other shape one — streamed
//!   across slides in deck order (`--max-elements` / `--offset`; 0 = unlimited);
//!   only shapes with ≥1 in-window element are emitted, and each carries
//!   `paragraphs_total/emitted/offset` or `rows_total/emitted/offset`; ALL
//!   slides are always emitted (structural) with `shapes_total`; notes and
//!   deck-level fields are emitted in full;
//! - `truncated` is true only when elements exist BEYOND the emission window
//!   (`window_end < elements_total`) — the B1 rule;
//! - run-level formatting surfaces (bold/italic/underline/font/size/color);
//!   colors follow the B1/B3 convention — 6-digit RGB with NO leading `#` —
//!   and `scheme:accent<N>` resolves to the theme accent hex (never a
//!   fabricated value when unresolvable);
//! - the table grid surfaces `col_widths_pt` (EMU→pt), `style_id`,
//!   `first_row`/`band_row`, and per-cell text (multi-paragraph cells joined by
//!   newlines, matching python-pptx `cell.text`);
//! - the slide→layout link surfaces as `layout.part_uri` + `layout.name` (the
//!   layout part's `<p:cSld @name>`, matching python-pptx `SlideLayout.name`);
//! - `--export <file>.json` writes the FULL (uncapped) surface and keeps
//!   stdout at summary + export metadata only (`surface: true`).
//!
//! All fixtures are SYNTHETIC (built in-test): the corpus pptx blobs are
//! gitignored, none carries the full B2 feature set (runs, table, placeholder,
//! layout link, notes, theme, core props) in one deck, and D2 forbids
//! adding corpus fixtures.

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

/// The comprehensive B2 fixture deck (2 slides):
///
/// - Slide 1:
///   - text shape "TextBox 1" with 2 paragraphs:
///     - p1 (`algn="ctr"`): run "Bold" (`sz="1800" b="1"`, srgb FF0000, latin
///       Arial) + run " Italic" (`i="1"`, schemeClr accent1);
///     - p2 (`lvl="1"`, `lnSpc/spcPct 150000`, `spcBef/spcPts 600`): run
///       "Underlined" (`u="sng"`);
///   - placeholder "Content Placeholder 2" (`<p:ph type="body" idx="1"/>`) with
///     one paragraph "Placeholder text";
///   - a 2×2 table (graphicFrame): col widths 1219200 EMU (=96pt) each,
///     `firstRow="1" bandRow="1"`, tableStyleId GUID; cell R0C0 carries TWO
///     paragraphs ("R0C0a" / "R0C0b" → joined "R0C0a\nR0C0b");
///   - speaker notes "Slide one notes";
/// - Slide 2: one text shape "TextBox 3" with a single paragraph "Slide two".
///
/// Element stream (deck order): slide1 text shape (2 paragraphs) → placeholder
/// (1) → table (2 rows) → slide2 text shape (1) = 6 elements total.
///
/// Theme: major latin "MajorFont", minor latin "MinorFont", accent1..accent6
/// with distinctive hex values (accent1 = `123456` → `#123456`). Core props:
/// creator "stichos-b2-fixture". Layout `slideLayout1` declares
/// `<p:cSld name="TestLayout">`.
fn build_surface_fixture() -> Vec<u8> {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/><Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slides/slide2.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/><Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/><Override PartName="/ppt/notesSlides/notesSlide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml"/><Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/></Types>"#
        .to_string();

    let root_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#
    );

    let presentation = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:sldIdLst><p:sldId id="256" r:id="rId1"/><p:sldId id="257" r:id="rId2"/></p:sldIdLst><p:sldSz cx="9144000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#
    );

    let presentation_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/slide" Target="slides/slide1.xml"/><Relationship Id="rId2" Type="{NS_R}/slide" Target="slides/slide2.xml"/></Relationships>"#
    );

    // Slide 1: text shape (2 paragraphs) + placeholder + 2×2 table.
    let slide1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld name="Slide 1"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 1"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3000000" cy="1000000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/>
<a:p><a:pPr algn="ctr"/><a:r><a:rPr lang="en-US" sz="1800" b="1"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill><a:latin typeface="Arial"/></a:rPr><a:t>Bold</a:t></a:r><a:r><a:rPr lang="en-US" i="1"><a:solidFill><a:schemeClr val="accent1"/></a:solidFill></a:rPr><a:t> Italic</a:t></a:r></a:p>
<a:p><a:pPr lvl="1"><a:lnSpc><a:spcPct val="150000"/></a:lnSpc><a:spcBef><a:spcPts val="600"/></a:spcBef></a:pPr><a:r><a:rPr lang="en-US" u="sng"/><a:t>Underlined</a:t></a:r></a:p></p:txBody></p:sp>
<p:sp><p:nvSpPr><p:cNvPr id="3" name="Content Placeholder 2"/><p:cNvSpPr/><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="1200000"/><a:ext cx="3000000" cy="1000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Placeholder text</a:t></a:r></a:p></p:txBody></p:sp>
<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="4" name="Table 4"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="0" y="2400000"/><a:ext cx="2438400" cy="741680"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/table"><a:tbl><a:tblPr firstRow="1" bandRow="1"><a:tableStyleId>{{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}}</a:tableStyleId></a:tblPr><a:tblGrid><a:gridCol w="1219200"/><a:gridCol w="1219200"/></a:tblGrid>
<a:tr h="370840"><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="en-US"/><a:t>R0C0a</a:t></a:r></a:p><a:p><a:r><a:rPr lang="en-US"/><a:t>R0C0b</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="en-US"/><a:t>R0C1</a:t></a:r></a:p></a:txBody></a:tc></a:tr>
<a:tr h="370840"><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="en-US"/><a:t>R1C0</a:t></a:r></a:p></a:txBody></a:tc><a:tc><a:txBody><a:bodyPr/><a:p><a:r><a:rPr lang="en-US"/><a:t>R1C1</a:t></a:r></a:p></a:txBody></a:tc></a:tr></a:tbl></a:graphicData></a:graphic></p:graphicFrame>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
    );

    let slide1_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/slideLayout" Target="../slideLayouts/slideLayout1.xml"/><Relationship Id="rId2" Type="{NS_R}/notesSlide" Target="../notesSlides/notesSlide1.xml"/></Relationships>"#
    );

    // Slide 2: a single text shape (1 paragraph).
    let slide2 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld name="Slide 2"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/>
<p:sp><p:nvSpPr><p:cNvPr id="2" name="TextBox 3"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3000000" cy="1000000"/></a:xfrm></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Slide two</a:t></a:r></a:p></p:txBody></p:sp>
</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#
    );

    let slide2_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{NS_R}/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
    );

    let layout1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}" type="blank"><p:cSld name="TestLayout"><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
    );

    let notes1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:notes xmlns:a="{NS_A}" xmlns:p="{NS_P}" xmlns:r="{NS_R}"><p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr/><p:sp><p:nvSpPr><p:cNvPr id="2" name="Notes Placeholder"/><p:cNvSpPr/><p:nvPr><p:ph type="body" idx="1"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US"/><a:t>Slide one notes</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#
    );

    let theme1 = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="{NS_A}" name="B2 Theme"><a:themeElements><a:clrScheme name="B2"><a:accent1><a:srgbClr val="123456"/></a:accent1><a:accent2><a:srgbClr val="234567"/></a:accent2><a:accent3><a:srgbClr val="345678"/></a:accent3><a:accent4><a:srgbClr val="456789"/></a:accent4><a:accent5><a:srgbClr val="567890"/></a:accent5><a:accent6><a:srgbClr val="678901"/></a:accent6></a:clrScheme><a:fontScheme name="B2"><a:majorFont><a:latin typeface="MajorFont"/></a:majorFont><a:minorFont><a:latin typeface="MinorFont"/></a:minorFont></a:fontScheme></a:themeElements></a:theme>"#
    );

    let core = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:creator>stichos-b2-fixture</dc:creator><dc:title>B2 Fixture Deck</dc:title><cp:lastModifiedBy>stichos</cp:lastModifiedBy><cp:revision>2</cp:revision></cp:coreProperties>"#
        .to_string();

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
    parts.insert("ppt/slides/slide2.xml".to_string(), slide2.into_bytes());
    parts.insert(
        "ppt/slides/_rels/slide2.xml.rels".to_string(),
        slide2_rels.into_bytes(),
    );
    parts.insert(
        "ppt/slideLayouts/slideLayout1.xml".to_string(),
        layout1.into_bytes(),
    );
    parts.insert(
        "ppt/notesSlides/notesSlide1.xml".to_string(),
        notes1.into_bytes(),
    );
    parts.insert("ppt/theme/theme1.xml".to_string(), theme1.into_bytes());
    parts.insert("docProps/core.xml".to_string(), core.into_bytes());
    build_zip(&parts)
}

/// The default summary path must NOT emit a `surface` key — goldens and the
/// C14 §7.4 sub-500-token summary gate depend on this staying byte-stable.
#[test]
fn summary_detail_emits_no_surface_pptx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json"]);
    assert_eq!(code, 0, "inspect failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(
        v.get("surface").is_none(),
        "summary detail must not emit a surface block (byte-stable goldens)"
    );
    assert_eq!(v["tool"].as_str(), Some("inspect_document"));
    assert_eq!(v["document_type"].as_str(), Some("presentation"));
}

/// `--detail full` adds the format-keyed `surface.pptx` block with the
/// deck-level fields (slide_size / core_properties / theme) + slides + pagination.
#[test]
fn full_detail_emits_pptx_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (code, stdout, stderr) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    assert_eq!(code, 0, "inspect --detail full failed: {stderr}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");

    let surface = v.get("surface").expect("full detail must emit surface");
    let pptx = surface
        .get("pptx")
        .expect("surface must be keyed by source format (pptx)");

    // slide size: 9144000×6858000 EMU → 720×540 pt.
    assert_eq!(pptx["slide_size"]["width_pt"].as_f64(), Some(720.0));
    assert_eq!(pptx["slide_size"]["height_pt"].as_f64(), Some(540.0));

    // core properties (only non-null fields).
    assert_eq!(
        pptx["core_properties"]["creator"].as_str(),
        Some("stichos-b2-fixture")
    );
    assert_eq!(
        pptx["core_properties"]["title"].as_str(),
        Some("B2 Fixture Deck")
    );
    assert_eq!(pptx["core_properties"]["revision"].as_u64(), Some(2));

    // theme: accent1 resolves to 123456 (no `#`, B1/B3 convention); major latin
    // typeface = MajorFont.
    let accents = pptx["theme"]["accent_colors"]
        .as_array()
        .expect("accent_colors");
    assert_eq!(accents[0].as_str(), Some("123456"));
    let fonts = pptx["theme"]["fonts"].as_array().expect("fonts");
    assert!(
        fonts
            .iter()
            .any(|f| f["type_name"].as_str() == Some("major")
                && f["panel"].as_str() == Some("latin")
                && f["typeface"].as_str() == Some("MajorFont")),
        "major latin theme font must surface: {fonts:?}"
    );

    // slides + pagination (6 elements total, under the default cap).
    let slides = pptx["slides"].as_array().expect("slides array");
    assert_eq!(slides.len(), 2, "both slides surface, in deck order");
    let pag = pptx.get("pagination").expect("pagination block");
    assert_eq!(pag["elements_total"].as_u64(), Some(6));
    assert_eq!(pag["elements_emitted"].as_u64(), Some(6));
    assert_eq!(pag["truncated"].as_bool(), Some(false));
    assert_eq!(pag["max_elements"].as_u64(), Some(200), "default cap");
    assert_eq!(pag["offset"].as_u64(), Some(0));

    // `--detail feature` is an alias of full (same surface subtree).
    let (_, feat_out, _) = run_stichos(&["inspect", &path, "--json", "--detail", "feature"]);
    let feat: serde_json::Value = serde_json::from_str(&feat_out).unwrap();
    assert_eq!(feat["surface"], v["surface"], "feature must alias full");
}

/// Structured paragraph/run text: run-level formatting (bold/italic/underline/
/// font/size), sRGB color normalization, and scheme:accent1 → theme-hex
/// resolution; paragraph alignment/level; paragraph text = run concatenation.
/// Wave C5: paragraph line-spacing / space-before surfacing (emit-what-is-set).
#[test]
fn pptx_text_runs_and_paragraphs_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (_, stdout, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let shapes = v["surface"]["pptx"]["slides"][0]["shapes"]
        .as_array()
        .expect("slide 0 shapes");

    let text_shape = shapes
        .iter()
        .find(|s| s["kind"].as_str() == Some("text"))
        .expect("text shape");
    assert_eq!(text_shape["name"].as_str(), Some("TextBox 1"));
    assert_eq!(text_shape["paragraphs_total"].as_u64(), Some(2));
    assert_eq!(text_shape["paragraphs_emitted"].as_u64(), Some(2));
    assert_eq!(text_shape["paragraphs_offset"].as_u64(), Some(0));

    let paras = text_shape["paragraphs"].as_array().expect("paragraphs");
    assert_eq!(paras.len(), 2);

    // p1: algn="ctr" → center; two runs.
    assert_eq!(paras[0]["text"].as_str(), Some("Bold Italic"));
    assert_eq!(paras[0]["alignment"].as_str(), Some("center"));
    let runs = paras[0]["runs"].as_array().expect("p1 runs");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["text"].as_str(), Some("Bold"));
    assert_eq!(runs[0]["bold"].as_bool(), Some(true));
    assert_eq!(runs[0]["font"].as_str(), Some("Arial"));
    assert_eq!(runs[0]["size_pt"].as_f64(), Some(18.0));
    assert_eq!(runs[0]["color"].as_str(), Some("FF0000"));
    assert_eq!(runs[1]["text"].as_str(), Some(" Italic"));
    assert_eq!(runs[1]["italic"].as_bool(), Some(true));
    // scheme:accent1 resolves to the theme's accent1 hex (123456, no `#`).
    assert_eq!(runs[1]["color"].as_str(), Some("123456"));

    // p2: lvl="1" → level 1; underline run.  Wave C5 read surface: the
    // lnSpc/spcPct multiple and the spcBef centipoints surface as pt values.
    assert_eq!(paras[1]["text"].as_str(), Some("Underlined"));
    assert_eq!(paras[1]["level"].as_u64(), Some(1));
    assert_eq!(paras[1]["line_spacing"].as_f64(), Some(1.5));
    assert_eq!(paras[1]["space_before_pt"].as_f64(), Some(6.0));
    let runs2 = paras[1]["runs"].as_array().expect("p2 runs");
    assert_eq!(runs2[0]["underline"].as_bool(), Some(true));
}

/// The table grid surfaces column widths (EMU→pt), style id, first-row/band-row
/// flags, and per-cell text (multi-paragraph cell joined by newlines).
#[test]
fn pptx_table_surfaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (_, stdout, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let shapes = v["surface"]["pptx"]["slides"][0]["shapes"]
        .as_array()
        .expect("slide 0 shapes");

    let table_shape = shapes
        .iter()
        .find(|s| s["kind"].as_str() == Some("table"))
        .expect("table shape");
    let table = &table_shape["table"];
    assert_eq!(
        table["col_widths_pt"].as_array().expect("col_widths_pt"),
        &vec![serde_json::json!(96.0), serde_json::json!(96.0)]
    );
    assert_eq!(
        table["style_id"].as_str(),
        Some("{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}")
    );
    assert_eq!(table["first_row"].as_bool(), Some(true));
    assert_eq!(table["band_row"].as_bool(), Some(true));
    assert_eq!(table["rows_total"].as_u64(), Some(2));
    assert_eq!(table["rows_emitted"].as_u64(), Some(2));
    assert_eq!(table["rows_offset"].as_u64(), Some(0));

    let rows = table["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 2);
    // R0C0 has two paragraphs joined by a newline (python-pptx cell.text).
    assert_eq!(rows[0][0].as_str(), Some("R0C0a\nR0C0b"));
    assert_eq!(rows[0][1].as_str(), Some("R0C1"));
    assert_eq!(rows[1][0].as_str(), Some("R1C0"));
    assert_eq!(rows[1][1].as_str(), Some("R1C1"));
}

/// Placeholder idx + shape name surface; the placeholder kind carries its type.
#[test]
fn pptx_placeholder_idx_and_name_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (_, stdout, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let shapes = v["surface"]["pptx"]["slides"][0]["shapes"]
        .as_array()
        .expect("slide 0 shapes");

    let ph = shapes
        .iter()
        .find(|s| s["kind"].as_str() == Some("placeholder:body"))
        .expect("placeholder:body shape");
    assert_eq!(ph["placeholder_idx"].as_i64(), Some(1));
    assert_eq!(ph["name"].as_str(), Some("Content Placeholder 2"));
    assert_eq!(
        ph["paragraphs"][0]["text"].as_str(),
        Some("Placeholder text")
    );
}

/// The slide→layout link surfaces: `layout.part_uri` (from the slide rels) and
/// `layout.name` (the layout part's `<p:cSld @name>`, matching python-pptx).
#[test]
fn pptx_layout_link_surfaces() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (_, stdout, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let slides = v["surface"]["pptx"]["slides"].as_array().expect("slides");

    assert_eq!(
        slides[0]["layout"]["part_uri"].as_str(),
        Some("ppt/slideLayouts/slideLayout1.xml")
    );
    assert_eq!(slides[0]["layout"]["name"].as_str(), Some("TestLayout"));
    // Slide 2 links the same layout.
    assert_eq!(slides[1]["layout"]["name"].as_str(), Some("TestLayout"));
}

/// Speaker notes surface in full (not paginated); a slide without notes omits
/// the key.
#[test]
fn pptx_notes_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let (_, stdout, _) = run_stichos(&["inspect", &path, "--json", "--detail", "full"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    let slides = v["surface"]["pptx"]["slides"].as_array().expect("slides");

    assert_eq!(slides[0]["notes"].as_str(), Some("Slide one notes"));
    assert!(
        slides[1].get("notes").is_none(),
        "slide 2 has no notes → key omitted"
    );
}

/// Pagination: the element stream is paragraphs (text shapes) / rows (tables)
/// across slides in deck order. Only in-window shapes are emitted (with their
/// window fields); ALL slides are always emitted with `shapes_total`; `truncated`
/// follows the B1 rule (`window_end < elements_total`).
#[test]
fn pptx_pagination_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());

    // Window [0,3): slide1 text shape (2 paras) + placeholder (1 para); the
    // table (elements 3-4) and slide2 (element 5) are outside → not emitted,
    // but slide2 is still emitted (shapes_total).
    let (_, out, _stderr) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--max-elements",
        "3",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).expect("valid JSON");
    let pptx = &v["surface"]["pptx"];
    let slides = pptx["slides"].as_array().expect("slides");
    assert_eq!(slides.len(), 2, "all slides always emitted");

    let s0 = slides[0]["shapes"].as_array().expect("slide0 shapes");
    assert_eq!(s0.len(), 2, "only the 2 in-window shapes on slide 0");
    let text0 = s0
        .iter()
        .find(|s| s["kind"].as_str() == Some("text"))
        .unwrap();
    assert_eq!(text0["paragraphs_emitted"].as_u64(), Some(2));
    assert_eq!(text0["paragraphs_total"].as_u64(), Some(2));
    let ph0 = s0
        .iter()
        .find(|s| s["kind"].as_str() == Some("placeholder:body"))
        .unwrap();
    assert_eq!(ph0["paragraphs_emitted"].as_u64(), Some(1));
    assert!(
        s0.iter().all(|s| s["kind"].as_str() != Some("table")),
        "table (elements 3-4) is outside window [0,3)"
    );
    assert_eq!(slides[0]["shapes_total"].as_u64(), Some(3));
    // slide 2: outside window → no shapes, but still emitted.
    assert_eq!(slides[1]["shapes"].as_array().unwrap().len(), 0);
    assert_eq!(slides[1]["shapes_total"].as_u64(), Some(1));

    let pag = &pptx["pagination"];
    assert_eq!(pag["elements_emitted"].as_u64(), Some(3));
    assert_eq!(pag["elements_total"].as_u64(), Some(6));
    assert_eq!(pag["truncated"].as_bool(), Some(true), "3 < 6 → truncated");

    // Window [3,6): slide1 table (rows 0-1) + slide2 text shape.
    let (_, out2, _) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--offset",
        "3",
        "--max-elements",
        "3",
    ]);
    let v2: serde_json::Value = serde_json::from_str(&out2).expect("valid JSON");
    let slides2 = v2["surface"]["pptx"]["slides"].as_array().unwrap();
    let s0b = slides2[0]["shapes"].as_array().unwrap();
    assert_eq!(s0b.len(), 1, "only the table is in window [3,6) on slide 0");
    let tbl = &s0b[0]["table"];
    assert_eq!(tbl["rows_emitted"].as_u64(), Some(2));
    assert_eq!(tbl["rows_offset"].as_u64(), Some(0));
    assert_eq!(tbl["rows_total"].as_u64(), Some(2));
    let s1b = slides2[1]["shapes"].as_array().unwrap();
    assert_eq!(s1b.len(), 1, "slide2 text shape is element 5 (in window)");
    let pag2 = &v2["surface"]["pptx"]["pagination"];
    assert_eq!(pag2["elements_emitted"].as_u64(), Some(3));
    assert_eq!(
        pag2["truncated"].as_bool(),
        Some(false),
        "window_end 6 == elements_total 6 → not truncated"
    );

    // Unlimited (0): everything, not truncated.
    let (_, out0, _) = run_stichos(&[
        "inspect",
        &path,
        "--json",
        "--detail",
        "full",
        "--max-elements",
        "0",
    ]);
    let v0: serde_json::Value = serde_json::from_str(&out0).expect("valid JSON");
    let pag0 = &v0["surface"]["pptx"]["pagination"];
    assert_eq!(pag0["elements_emitted"].as_u64(), Some(6));
    assert!(pag0["max_elements"].is_null(), "0 → unlimited (null)");
    assert_eq!(pag0["truncated"].as_bool(), Some(false));
}

/// `--export <file>.json` writes the FULL (uncapped) surface to the file and
/// keeps stdout at summary + export metadata only (`surface: true`).
#[test]
fn export_json_writes_full_pptx_surface() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_fixture(&dir, "surface.pptx", &build_surface_fixture());
    let export_str = dir.path().join("export.json").to_string_lossy().to_string();
    let (code, stdout, stderr) =
        run_stichos(&["inspect", &path, "--json", "--export", &export_str]);
    assert_eq!(code, 0, "export failed: {stderr}");

    // stdout: summary + export metadata (no surface on stdout).
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert!(v.get("surface").is_none(), "stdout stays at summary");
    let meta = v.get("export").expect("export metadata");
    assert_eq!(meta["surface"].as_bool(), Some(true));
    assert_eq!(meta["elements_total"].as_u64(), Some(6));
    assert_eq!(meta["elements_emitted"].as_u64(), Some(6));
    assert_eq!(meta["truncated"].as_bool(), Some(false));

    // The file carries the FULL surface (all 6 elements).
    let file_text = std::fs::read_to_string(&export_str).expect("read export");
    let file_v: serde_json::Value = serde_json::from_str(&file_text).expect("valid JSON");
    let pag = &file_v["surface"]["pptx"]["pagination"];
    assert_eq!(pag["elements_emitted"].as_u64(), Some(6));
    assert_eq!(pag["elements_total"].as_u64(), Some(6));
    assert!(pag["max_elements"].is_null(), "export is uncapped");
}
