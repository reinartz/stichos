// SPDX-License-Identifier: MIT OR Apache-2.0
//! W6.5 ODF acceptance harness — bidirectional corpus sweep.
//!
//! Doctrine (mirrors `crates/adapters-ooxml/tests/real_corpus_apply.rs`,
//! lean per the W6.5 scope):
//! * **read half** — every corpus ODF blob must parse and decode through its
//!   format reader without a fatal diagnostic;
//! * **write half** — one representative op per format runs over the whole
//!   corpus; every file either applies (accepted, marker-visible, output
//!   re-parses through package + reader) or is declared in the gap registry
//!   with a stable machine-readable reason.  Undeclared failures and stale
//!   registry entries are BOTH hard failures — the registry can only shrink
//!   when a gap genuinely closes.
//! * **limitation registry** — the W6.5 deferred limitations are cross-checked
//!   against `gp_core::capability::CAPABILITIES` (a limitation is only honest
//!   while the matrix row matches its expected state) and, where the
//!   behaviour is probeable, asserted against the real executor.
//!
//! The corpus-wide sweeps use the most robust route per format (odt:
//! `docx_add_paragraph` — any file with a paragraph; ods: `add_sheet` — needs
//! no target; odp: `set_slide_text` on the first shape).  The remaining write
//! routes are guarded in `tests/capability_guard.rs` (synthetic fixtures) and
//! `harness/pyoracle/test_write_parity.py` (read-back oracle).

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use adapters_odf::manifest::{parse_odf, OdfPackage};
use adapters_odf::odp::read_odp;
use adapters_odf::ods::read_ods;
use adapters_odf::odt::read_odt;
use adapters_odf::patch_executor::OdfPatchExecutor;
use gp_core::capability::{FeatureState, CAPABILITIES};
use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::executor::FormatType;
use gp_core::ir::{Document, Presentation, SectionItem, Spreadsheet};
use gp_core::patch::{PatchOp, XmlPatchAction};

type FileOpts = zip::write::FileOptions<'static, ()>;

const MIME_ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
const MIME_ODT: &str = "application/vnd.oasis.opendocument.text";
const MIME_ODP: &str = "application/vnd.oasis.opendocument.presentation";

const SWEEP_MARKER: &str = "ZZ corpus sweep";
const SWEEP_SHEET: &str = "ZZSweepSheet";

// ---------------------------------------------------------------------------
// Corpus discovery (same pattern as adapters-ooxml/tests/real_corpus_apply.rs)
// ---------------------------------------------------------------------------

fn corpus_blobs() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidate1 = crate_dir.join("../..").join("corpus").join("blobs");
    if candidate1.is_dir() {
        return candidate1;
    }
    let candidate2 = crate_dir.join("../../..").join("corpus").join("blobs");
    if candidate2.is_dir() {
        return candidate2;
    }
    crate_dir.join("../../../corpus/blobs")
}

fn corpus_files(ext: &str) -> Vec<PathBuf> {
    let blobs = corpus_blobs();
    let mut files: Vec<PathBuf> = if blobs.is_dir() {
        std::fs::read_dir(&blobs)
            .unwrap_or_else(|_| {
                panic!(
                    "corpus_blobs() should resolve to a directory: {}",
                    blobs.display()
                )
            })
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                if p.is_file() && p.extension().is_some_and(|e| e == ext) {
                    Some(p)
                } else {
                    None
                }
            })
            .collect()
    } else {
        vec![]
    };
    files.sort();
    files
}

fn odf_format(ext: &str) -> Option<(&'static str, FormatType)> {
    match ext {
        "odt" => Some(("odt", FormatType::Odt)),
        "ods" => Some(("ods", FormatType::Ods)),
        "odp" => Some(("odp", FormatType::Odp)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Read half — every corpus ODF blob parses and decodes
// ---------------------------------------------------------------------------

/// Parse + run the format reader + decode the IR.  `Err` is a fatal failure
/// (the read sweep has no registry: a corpus file that cannot be read is a
/// hard failure, not a gap).
fn read_corpus(format: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let pkg = parse_odf(data).map_err(|d| format!("parse_odf failed: {}", fmt_diags(&d)))?;
    match format {
        "odt" => {
            let rr = read_odt(&pkg).map_err(|d| format!("read_odt failed: {}", fmt_diags(&d)))?;
            let _doc: Document =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Document decode: {e}"))?;
            Ok(rr.ir)
        }
        "ods" => {
            let rr = read_ods(&pkg).map_err(|d| format!("read_ods failed: {}", fmt_diags(&d)))?;
            let _ss: Spreadsheet =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Spreadsheet decode: {e}"))?;
            Ok(rr.ir)
        }
        "odp" => {
            let rr = read_odp(&pkg).map_err(|d| format!("read_odp failed: {}", fmt_diags(&d)))?;
            let _pres: Presentation =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Presentation decode: {e}"))?;
            Ok(rr.ir)
        }
        other => panic!("unknown ODF format `{other}`"),
    }
}

fn fmt_diags(diags: &[Diagnostic]) -> String {
    diags
        .iter()
        .map(|d| format!("{}({:?}): {}", d.code, d.severity, d.message))
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn corpus_odf_readable() {
    let mut total = 0usize;
    for ext in ["odt", "ods", "odp"] {
        let files = corpus_files(ext);
        assert!(
            !files.is_empty(),
            "read sweep: no corpus .{ext} files found (corpus missing?)"
        );
        let (format, _) = odf_format(ext).unwrap();
        let mut unreadable = Vec::new();
        for p in &files {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let data = std::fs::read(p).expect("read corpus file");
            if let Err(reason) = read_corpus(format, &data) {
                unreadable.push(format!("{name}: {reason}"));
            }
        }
        assert!(
            unreadable.is_empty(),
            "read sweep .{ext}: {} unreadable file(s):\n{}",
            unreadable.len(),
            unreadable.join("\n")
        );
        println!("[sweep read] .{ext}: {} files readable", files.len());
        total += files.len();
    }
    assert!(total >= 60, "corpus sanity: only {total} ODF blobs found");
}

// ---------------------------------------------------------------------------
// Gap registry — declared, machine-readable coverage gaps
// ---------------------------------------------------------------------------

mod gap_registry {
    /// `(op, file, reason)` — the declared, machine-readable coverage gaps.
    ///
    /// Reasons are stable machine-readable strings with a `prefix:` tag:
    /// `no-resolvable-target:*` for files that carry no valid operand for the
    /// op, `executor-refusal:*` for files the executor honestly refuses
    /// (INV-2), `input-already-has-marker:*` for files where the
    /// absent-before half cannot be proven.
    static GAPS: &[(&str, &str, &str)] = &[
        // set_slide_text × odp: the kind-degenerate shape id addresses only
        // the FIRST shape of each kind; in these four decks the first frame
        // is a picture frame with no text container, so the v1 op honestly
        // refuses (ODF-E-022).  The text shapes deeper in these decks are
        // unreachable through the degenerate id.
        (
            "set_slide_text",
            "image-textwrap-odp-001.odp",
            "executor-refusal:ODF-E-022 the first shape (kind-degenerate id) \
             is a picture frame with no text container — set_slide_text v1 \
             supports text shapes only",
        ),
        (
            "set_slide_text",
            "image-textwrap-odp-002.odp",
            "executor-refusal:ODF-E-022 the first shape (kind-degenerate id) \
             is a picture frame with no text container — set_slide_text v1 \
             supports text shapes only",
        ),
        (
            "set_slide_text",
            "scanned-ocr-odp-001.odp",
            "executor-refusal:ODF-E-022 the first shape (kind-degenerate id) \
             is a picture frame with no text container — set_slide_text v1 \
             supports text shapes only",
        ),
        (
            "set_slide_text",
            "scanned-ocr-odp-002.odp",
            "executor-refusal:ODF-E-022 the first shape (kind-degenerate id) \
             is a picture frame with no text container — set_slide_text v1 \
             supports text shapes only",
        ),
    ];

    pub fn gaps_for(op: &str) -> Vec<(&'static str, &'static str)> {
        GAPS.iter()
            .filter(|(o, _, _)| *o == op)
            .map(|(_, f, r)| (*f, *r))
            .collect()
    }

    pub fn gap(op: &str, file: &str) -> Option<&'static str> {
        GAPS.iter()
            .find(|(o, f, _)| *o == op && *f == file)
            .map(|(_, _, r)| *r)
    }
}

// ---------------------------------------------------------------------------
// Write half — one representative op per format over the whole corpus
// ---------------------------------------------------------------------------

fn format_type(format: &str) -> FormatType {
    match format {
        "odt" => FormatType::Odt,
        "ods" => FormatType::Ods,
        "odp" => FormatType::Odp,
        other => panic!("unknown ODF format `{other}`"),
    }
}

/// Apply `ops`, then verify: accepted, no Error diagnostics, marker visible
/// in `part_path`, and the output re-parses through package + reader.
fn apply_and_verify(
    format: &str,
    src: &[u8],
    ops: &[PatchOp],
    marker: &str,
    part_path: &str,
) -> Result<(), String> {
    let res = OdfPatchExecutor::new().execute(src, format_type(format), ops);
    if !res.accepted {
        return Err(format!(
            "executor-refusal: executor rejected the batch: {}",
            fmt_diags(&res.diagnostics)
        ));
    }
    if let Some(err) = res
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error)
    {
        return Err(format!("executor-refusal: error diagnostic: {err:?}"));
    }
    let pkg = parse_odf(&res.output)
        .map_err(|d| format!("output package does not parse: {}", fmt_diags(&d)))?;
    let part = pkg
        .parts
        .iter()
        .find(|p| p.path == part_path)
        .ok_or_else(|| format!("output is missing part `{part_path}`"))?;
    let text = String::from_utf8_lossy(&part.data);
    if !text.contains(marker) {
        return Err(format!(
            "marker `{marker}` not visible in {part_path} after apply"
        ));
    }
    reparse(format, &pkg)
}

fn reparse(format: &str, pkg: &OdfPackage) -> Result<(), String> {
    match format {
        "odt" => {
            let rr = read_odt(pkg).map_err(|d| format!("read_odt failed: {}", fmt_diags(&d)))?;
            let _doc: Document =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Document decode: {e}"))?;
        }
        "ods" => {
            let rr = read_ods(pkg).map_err(|d| format!("read_ods failed: {}", fmt_diags(&d)))?;
            let _ss: Spreadsheet =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Spreadsheet decode: {e}"))?;
        }
        "odp" => {
            let rr = read_odp(pkg).map_err(|d| format!("read_odp failed: {}", fmt_diags(&d)))?;
            let _pres: Presentation =
                serde_json::from_slice(&rr.ir).map_err(|e| format!("Presentation decode: {e}"))?;
        }
        other => panic!("unknown ODF format `{other}`"),
    }
    Ok(())
}

/// Run one op over its whole corpus and reconcile the failure set with the
/// gap registry — both directions are hard failures (same doctrine as the
/// adapters-ooxml sweep).
fn run_sweep(
    op: &'static str,
    ext: &str,
    mut body: impl FnMut(&Path, &[u8]) -> Result<(), String>,
) {
    let files = corpus_files(ext);
    assert!(!files.is_empty(), "sweep {op}: no corpus {ext} files found");
    let mut failures: BTreeMap<String, String> = BTreeMap::new();
    for p in &files {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let data = std::fs::read(p).expect("read corpus file");
        if let Err(reason) = body(p, &data) {
            failures.insert(name, reason);
        }
    }
    let declared = gap_registry::gaps_for(op);
    let mut problems: Vec<String> = Vec::new();
    for (file, reason) in &failures {
        if gap_registry::gap(op, file).is_none() {
            problems.push(format!(
                "UNEXPECTED FAILURE — {op} × {file} fails but is not in the gap registry: {reason}"
            ));
        }
    }
    let present: Vec<String> = files
        .iter()
        .map(|f| f.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for (file, why) in &declared {
        if !present.iter().any(|p| p == file) {
            problems.push(format!(
                "REGISTRY STALE — {op} × {file} is registered ({why:?}) but the file is not in the corpus"
            ));
            continue;
        }
        if !failures.contains_key(*file) {
            problems.push(format!(
                "REGISTRY STALE — {op} × {file} is registered as a gap ({why:?}) but the apply now PASSES"
            ));
        }
    }
    println!(
        "[sweep {op}] files={} passed={} failed={} registered={}",
        files.len(),
        files.len() - failures.len(),
        failures.len(),
        declared.len()
    );
    assert!(
        problems.is_empty(),
        "sweep {op} found {} problem(s):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn corpus_odt_add_paragraph_sweep() {
    run_sweep("docx_add_paragraph", "odt", |path, data| {
        let _ = path;
        let ir = read_corpus("odt", data)?;
        let doc: Document = serde_json::from_slice(&ir).expect("document");
        let para = doc
            .sections
            .iter()
            .flat_map(|s| s.items.iter())
            .find_map(|item| match item {
                SectionItem::Paragraph(p) => Some(p),
                _ => None,
            })
            .ok_or_else(|| {
                "no-resolvable-target: no top-level paragraph in the IR to anchor after".to_string()
            })?;
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: para.id.clone(),
            content: SWEEP_MARKER.to_string(),
            style: None,
            runs: None,
        }];
        apply_and_verify("odt", data, &ops, SWEEP_MARKER, "content.xml")
    });
}

#[test]
fn corpus_ods_add_sheet_sweep() {
    run_sweep("add_sheet", "ods", |_path, data| {
        read_corpus("ods", data)?; // target-free op: the read is a sanity gate only
        let ops = vec![PatchOp::AddSheet {
            sheet_name: SWEEP_SHEET.to_string(),
            position: None,
        }];
        apply_and_verify("ods", data, &ops, SWEEP_SHEET, "content.xml")
    });
}

#[test]
fn corpus_odp_set_slide_text_sweep() {
    run_sweep("set_slide_text", "odp", |_path, data| {
        let ir = read_corpus("odp", data)?;
        let pres: Presentation = serde_json::from_slice(&ir).expect("presentation");
        let slide = pres
            .slides
            .first()
            .ok_or("no-resolvable-target: the deck has no slides")?;
        let shape = slide
            .elements
            .first()
            .ok_or("no-resolvable-target: slide 0 has no shapes")?;
        let ops = vec![PatchOp::SetSlideText {
            slide_id: slide.id.as_str().to_string(),
            shape_id: shape.id.as_str().to_string(),
            text: SWEEP_MARKER.to_string(),
        }];
        apply_and_verify("odp", data, &ops, SWEEP_MARKER, "content.xml")
    });
}

// ---------------------------------------------------------------------------
// Behavioural limitations — probed against the real executor
// ---------------------------------------------------------------------------

fn build_ods(content_xml: &str) -> Vec<u8> {
    build_odf(MIME_ODS, content_xml)
}

/// Minimal ODF package (mimetype + content.xml + manifest) for an arbitrary
/// media type — the shape `detect_odf_type` + `execute_internal` need before
/// planning starts.
fn build_odf(mime: &str, content_xml: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
        let stored: FileOpts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflate: FileOpts =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        w.start_file("mimetype", stored).unwrap();
        w.write_all(mime.as_bytes()).unwrap();
        w.start_file("content.xml", deflate).unwrap();
        w.write_all(content_xml.as_bytes()).unwrap();
        w.start_file("META-INF/manifest.xml", deflate).unwrap();
        let manifest = format!(
            "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"{}\"/><manifest:default manifest:full-path=\"\" manifest:media-type=\"text/xml\"/></manifest:manifest>",
            mime
        );
        w.write_all(manifest.as_bytes()).unwrap();
        w.finish().unwrap();
    }
    buf
}

fn minimal_odt() -> Vec<u8> {
    build_odf(
        MIME_ODT,
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello</text:p></office:text></office:body></office:document-content>"#,
    )
}

fn minimal_odp() -> Vec<u8> {
    build_odf(
        MIME_ODP,
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"><office:body><office:presentation><draw:page draw:name="Page1"/></office:presentation></office:body></office:document-content>"#,
    )
}

const ODF_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet>"#;
const ODF_TAIL: &str = "</office:spreadsheet></office:document-content>";

/// 3×3 grid of plain string cells (A1..C3), same shape as the executor's
/// `create_ods_grid` fixture.
fn grid_fixture() -> Vec<u8> {
    let mut rows = String::new();
    for r in 1..=3 {
        rows.push_str("<table:table-row>");
        for c in ['A', 'B', 'C'] {
            rows.push_str(&format!(
                "<table:table-cell office:value-type=\"string\" office:string-value=\"G{c}{r}\"><text:p>G{c}{r}</text:p></table:table-cell>"
            ));
        }
        rows.push_str("</table:table-row>");
    }
    build_ods(&format!(
        "{ODF_HEAD}<table:table table:name=\"Data\">{rows}</table:table>{ODF_TAIL}"
    ))
}

/// Two rows, one column each (for the full-width multi-row merge refusal).
fn one_col_fixture() -> Vec<u8> {
    let content = format!(
        "{ODF_HEAD}<table:table table:name=\"Data\"><table:table-row><table:table-cell office:value-type=\"string\" office:string-value=\"A1\"><text:p>A1</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type=\"string\" office:string-value=\"A2\"><text:p>A2</text:p></table:table-cell></table:table-row></table:table>{ODF_TAIL}"
    );
    build_ods(&content)
}

/// A sheet that already contains a fully-covered row (row 2 is a single
/// covered placeholder repeated across both columns) — the misaddress guard
/// fixture, same shape as the executor's `create_ods_fully_covered_row`.
fn fully_covered_row_fixture() -> Vec<u8> {
    let content = format!(
        "{ODF_HEAD}<table:table table:name=\"Data\"><table:table-row><table:table-cell table:number-columns-spanned=\"2\" table:number-rows-spanned=\"2\" office:value-type=\"string\" office:string-value=\"A1\"><text:p>A1</text:p></table:table-cell><table:covered-table-cell/></table:table-row><table:table-row><table:covered-table-cell table:number-columns-repeated=\"2\"/></table:table-row></table:table>{ODF_TAIL}"
    );
    build_ods(&content)
}

fn exec_ods(src: &[u8], ops: &[PatchOp]) -> gp_core::executor::ExecuteResult {
    OdfPatchExecutor::new().execute(src, FormatType::Ods, ops)
}

fn part_text(out: &[u8], path: &str) -> String {
    let pkg = parse_odf(out).expect("output package parses");
    let data = pkg
        .parts
        .iter()
        .find(|p| p.path == path)
        .unwrap_or_else(|| panic!("part `{path}` missing"))
        .data
        .clone();
    String::from_utf8_lossy(&data).into_owned()
}

/// Limitation: merge/unmerge is LOSSY — the covered placeholders' values are
/// discarded at merge time and come back EMPTY after unmerge (the master's
/// own value survives).  Documented in the executor's round-trip test.
#[test]
fn limitation_merge_unmerge_is_lossy() {
    let src = grid_fixture();
    let merged = exec_ods(
        &src,
        &[PatchOp::MergeCells {
            sheet_name: "Data".to_string(),
            range: "A1:B2".to_string(),
        }],
    );
    assert!(merged.accepted, "{:?}", merged.diagnostics);
    let unmerged = exec_ods(
        &merged.output,
        &[PatchOp::UnmergeCells {
            sheet_name: "Data".to_string(),
            range: "A1:B2".to_string(),
        }],
    );
    assert!(unmerged.accepted, "{:?}", unmerged.diagnostics);
    let out = part_text(&unmerged.output, "content.xml");
    assert!(
        !out.contains("covered-table-cell"),
        "merge structure survived unmerge: {out}"
    );
    assert!(
        out.contains("office:string-value=\"GA1\""),
        "master value lost: {out}"
    );
    // The covered cells (GB1, GA2, GB2) came back EMPTY — documented loss.
    for lost in ["GB1", "GA2", "GB2"] {
        assert!(
            !out.contains(&format!("office:string-value=\"{lost}\"")),
            "expected `{lost}` to be lost at merge time: {out}"
        );
    }
}

/// Limitation: full-width multi-row merges are REFUSED (the row below the
/// master would become a fully-covered row the coordinate layer skips).
#[test]
fn limitation_full_width_multi_row_merge_refused() {
    let src = one_col_fixture();
    let res = exec_ods(
        &src,
        &[PatchOp::MergeCells {
            sheet_name: "Data".to_string(),
            range: "A1:A2".to_string(),
        }],
    );
    assert!(!res.accepted, "{:?}", res.diagnostics);
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.code == "ODF-E-022" && d.message.contains("would fully cover row")),
        "{:?}",
        res.diagnostics
    );
}

/// Limitation: slot ops (write_formula et al.) REFUSE on a sheet containing a
/// fully-covered row — A1 coordinates below it would misaddress.
#[test]
fn limitation_fully_covered_row_refuses_slot_ops() {
    let src = fully_covered_row_fixture();
    let res = exec_ods(
        &src,
        &[PatchOp::WriteFormula {
            cell_ref: "A1".to_string(),
            formula: "=1+1".to_string(),
        }],
    );
    assert!(!res.accepted, "{:?}", res.diagnostics);
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.code == "ODF-E-022" && d.message.contains("fully-covered row")),
        "{:?}",
        res.diagnostics
    );
}

/// Limitation (W8): the raw-XML escape hatch is OOXML-scoped — the ODF
/// executor refuses `xml_patch` honestly with `ODF-E-020` on ALL THREE
/// formats (plan_op catch-all).  No silent no-op on any ODF route.
#[test]
fn limitation_xml_patch_refused_for_odf() {
    let mut attrs = BTreeMap::new();
    attrs.insert("test:guard".to_string(), "1".to_string());
    for (format, src) in [
        ("odt", minimal_odt()),
        ("ods", grid_fixture()),
        ("odp", minimal_odp()),
    ] {
        let res = OdfPatchExecutor::new().execute(
            &src,
            format_type(format),
            &[PatchOp::XmlPatch {
                part: "content.xml".to_string(),
                xpath: "//draw:page".to_string(),
                action: XmlPatchAction::SetAttr,
                xml: None,
                attrs: Some(attrs.clone()),
            }],
        );
        assert!(
            !res.accepted,
            "{format}: xml_patch must be refused, got accepted output"
        );
        assert!(
            res.diagnostics.iter().any(|d| d.code == "ODF-E-020"),
            "{format}: xml_patch refusal must carry ODF-E-020, got {:?}",
            res.diagnostics
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }
}

/// C2 (alignment-audit §9.5 B1): `set_core_props` is routed for ALL THREE
/// ODF formats — the executor merge-edits (or creates) `meta.xml`.  The
/// create path runs here: the minimal fixtures carry no `meta.xml`, so the
/// writer must add the part AND wire the manifest.
#[test]
fn route_set_core_props_accepted_for_odf() {
    for (format, src) in [
        ("odt", minimal_odt()),
        ("ods", grid_fixture()),
        ("odp", minimal_odp()),
    ] {
        let res = OdfPatchExecutor::new().execute(
            &src,
            format_type(format),
            &[PatchOp::SetCoreProps {
                title: Some("Guard".to_string()),
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: None,
                last_modified_by: None,
                revision: None,
                created: None,
                modified: None,
                last_printed: None,
                language: None,
            }],
        );
        assert!(
            res.accepted,
            "{format}: set_core_props must be accepted, got {:?}",
            res.diagnostics
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
        // The created part carries the term and the manifest is wired
        // (parse_odf would fail on an unwired part).
        let meta = part_text(&res.output, "meta.xml");
        assert!(
            meta.contains("<dc:title>Guard</dc:title>"),
            "{format}: meta.xml missing dc:title, got {meta}"
        );
        let pkg = parse_odf(&res.output)
            .unwrap_or_else(|d| panic!("{format}: output does not parse: {d:?}"));
        reparse(format, &pkg).unwrap_or_else(|e| panic!("{format}: {e}"));
    }
}

/// Operand honesty on the routed `set_core_props` op: operands with no ODF
/// equivalent (`category`, `revision`, `last_modified_by`), an empty op, and
/// an invalid W3CDTF date all refuse with `ODF-E-022` (same operand codes as
/// the OOXML route — no new diagnostics).
#[test]
fn limitation_set_core_props_unsupported_terms_refused() {
    let cases: Vec<(&str, PatchOp)> = vec![
        (
            "last_modified_by",
            PatchOp::SetCoreProps {
                title: None,
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: None,
                last_modified_by: Some("someone".to_string()),
                revision: None,
                created: None,
                modified: None,
                last_printed: None,
                language: None,
            },
        ),
        (
            "category",
            PatchOp::SetCoreProps {
                title: None,
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: Some("memo".to_string()),
                last_modified_by: None,
                revision: None,
                created: None,
                modified: None,
                last_printed: None,
                language: None,
            },
        ),
        (
            "revision",
            PatchOp::SetCoreProps {
                title: None,
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: None,
                last_modified_by: None,
                revision: Some(7),
                created: None,
                modified: None,
                last_printed: None,
                language: None,
            },
        ),
        (
            "empty-op",
            PatchOp::SetCoreProps {
                title: None,
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: None,
                last_modified_by: None,
                revision: None,
                created: None,
                modified: None,
                last_printed: None,
                language: None,
            },
        ),
        (
            "bad-date",
            PatchOp::SetCoreProps {
                title: None,
                creator: None,
                subject: None,
                description: None,
                keywords: None,
                category: None,
                last_modified_by: None,
                revision: None,
                created: Some("not-a-date".to_string()),
                modified: None,
                last_printed: None,
                language: None,
            },
        ),
    ];
    for (format, src) in [
        ("odt", minimal_odt()),
        ("ods", grid_fixture()),
        ("odp", minimal_odp()),
    ] {
        for (name, op) in &cases {
            let res = OdfPatchExecutor::new().execute(
                &src,
                format_type(format),
                std::slice::from_ref(op),
            );
            assert!(
                !res.accepted,
                "{format}/{name}: set_core_props must be refused, got accepted output"
            );
            assert!(
                res.diagnostics.iter().any(|d| d.code == "ODF-E-022"),
                "{format}/{name}: refusal must carry ODF-E-022, got {:?}",
                res.diagnostics
                    .iter()
                    .map(|d| (&d.code, &d.message))
                    .collect::<Vec<_>>()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Limitation registry — the 13 known limitations (W6.5 + W8), cross-checked
// ---------------------------------------------------------------------------

/// Matrix-backed limitations: `(format, feature, expected state, code,
/// recorded_in)`.  A limitation is only honest while the matrix row matches
/// the expected state; if a route grows, the cross-check fails and the
/// registry (and the matrix) must be updated together.
static MATRIX_LIMITATIONS: &[(&str, &str, FeatureState, &str, &str)] = &[
    (
        "ods",
        "merges",
        FeatureState::Write,
        "—",
        "capability.rs comment + capability_guard.rs \
         odf_none_and_write_only_rows_stay_honest",
    ),
    (
        "odt",
        "comments",
        FeatureState::Read,
        "—",
        "capability.rs comment + capability_guard.rs probe table (no write probe)",
    ),
    (
        "odp",
        "shape_ops",
        FeatureState::Write,
        "ODF-E-022",
        "capability.rs comment + executor plan_set_shape_props (geometry-only v1)",
    ),
    (
        "odp",
        "text",
        FeatureState::Write,
        "—",
        "capability.rs comment + executor plan_set_slide_text (plain-text v1)",
    ),
    (
        "odp",
        "slide_ops",
        FeatureState::None,
        "ODF-E-020",
        "capability.rs comment (odp slide lifecycle deferred)",
    ),
    (
        "ods",
        "row_col_shift",
        FeatureState::None,
        "ODF-E-020",
        "capability.rs comment (ods shift ops deferred)",
    ),
    (
        "ods",
        "sort",
        FeatureState::None,
        "ODF-E-020",
        "capability.rs comment (ods sort deferred)",
    ),
    (
        "ods",
        "conditional_formatting",
        FeatureState::None,
        "ODF-E-020",
        "capability.rs comment (ods conditional formatting deferred)",
    ),
    (
        "ods",
        "data_validation",
        FeatureState::None,
        "ODF-E-020",
        "capability.rs comment (ods data validation deferred)",
    ),
];

/// Behavioural limitations: `(probe test name, code, recorded_in)`.  Each is
/// asserted by a probe test in THIS file — the cross-check below verifies the
/// probe exists (source self-reference), so the registry cannot go stale
/// silently.
static BEHAVIORAL_LIMITATIONS: &[(&str, &str, &str)] = &[
    (
        "limitation_merge_unmerge_is_lossy",
        "—",
        "probe in this file + executor test_merge_unmerge_roundtrip_partial_width",
    ),
    (
        "limitation_full_width_multi_row_merge_refused",
        "ODF-E-022",
        "probe in this file + executor test_merge_cells_full_width_multi_row_refused",
    ),
    (
        "limitation_fully_covered_row_refuses_slot_ops",
        "ODF-E-022",
        "probe in this file + executor test_slot_ops_fully_covered_row_refused",
    ),
    (
        "limitation_xml_patch_refused_for_odf",
        "ODF-E-020",
        "probe in this file + executor test_unsupported_ops_rejected (W8)",
    ),
];

#[test]
fn limitation_registry_matches_capability_matrix() {
    for (format, feature, expected, _code, recorded) in MATRIX_LIMITATIONS {
        let state = CAPABILITIES
            .iter()
            .find(|(f, _)| f == format)
            .unwrap_or_else(|| panic!("format `{format}` missing from the matrix"))
            .1
            .iter()
            .find(|(k, _)| k == feature)
            .unwrap_or_else(|| panic!("{format}.{feature} missing from the matrix"))
            .1;
        assert_eq!(
            state, *expected,
            "{format}.{feature}: limitation registry is stale (recorded in {recorded})"
        );
    }
    let self_source = include_str!("real_corpus_apply.rs");
    for (probe, _code, recorded) in BEHAVIORAL_LIMITATIONS {
        assert!(
            self_source.contains(&format!("fn {probe}()")),
            "behavioural limitation probe `{probe}` vanished (recorded in {recorded})"
        );
    }
    let total = MATRIX_LIMITATIONS.len() + BEHAVIORAL_LIMITATIONS.len();
    assert_eq!(
        total, 13,
        "the limitation registry (W6.5 + W8) has exactly 13 entries"
    );
    println!(
        "[limitations] {total} registered ({} matrix + {} behavioural), all cross-checked",
        MATRIX_LIMITATIONS.len(),
        BEHAVIORAL_LIMITATIONS.len()
    );
}
// ---------------------------------------------------------------------------
// Op coverage — every ODF patch route has at least one acceptance source
// ---------------------------------------------------------------------------

/// Every ODF patch route dispatched by `OdfPatchExecutor` must be covered by
/// at least one of:
/// (a) a corpus sweep in THIS file (the op runs over the whole corpus),
/// (b) a synthetic probe in `tests/capability_guard.rs` (source-checked for
///     the real `PatchOp::` construction), or
/// (c) a test in `harness/pyoracle/test_write_parity.py` (source-checked for
///     the snake_case op name used in the ops JSON).
/// A route with no coverage is a hard failure — the capability matrix would
/// be lying about it.
#[test]
fn odf_op_coverage() {
    // (snake_case wire name, Rust variant, format)
    const OP_ROUTES: &[(&str, &str, &str)] = &[
        ("replace_text", "ReplaceText", "odt"),
        ("delete", "Delete", "odt"),
        ("set_cell_value", "SetCellValue", "ods"),
        ("set_run_props", "SetRunProps", "odt"),
        ("docx_add_paragraph", "DocxAddParagraph", "odt"),
        ("docx_set_table_cell", "DocxSetTableCell", "odt+ods"),
        ("set_style", "SetStyle", "odt"),
        ("assign_style", "AssignStyle", "odt"),
        ("set_cell_comment", "SetCellComment", "ods"),
        ("write_formula", "WriteFormula", "ods"),
        ("merge_cells", "MergeCells", "ods"),
        ("unmerge_cells", "UnmergeCells", "ods"),
        ("add_sheet", "AddSheet", "ods"),
        ("delete_sheet", "DeleteSheet", "ods"),
        ("rename_sheet", "RenameSheet", "ods"),
        ("reorder_sheet", "ReorderSheet", "ods"),
        ("copy_sheet", "CopySheet", "ods"),
        ("set_shape_props", "SetShapeProps", "odp"),
        ("set_slide_text", "SetSlideText", "odp"),
        ("set_core_props", "SetCoreProps", "odt+ods+odp"),
    ];

    let sweep_src = include_str!("real_corpus_apply.rs");
    let guard_src = include_str!("capability_guard.rs");
    let py_src = include_str!("../../../harness/pyoracle/test_write_parity.py");

    let mut uncovered: Vec<String> = Vec::new();
    for (wire, variant, _format) in OP_ROUTES {
        // (a) corpus sweep: the op is the body of a run_sweep call here.
        let in_sweep = sweep_src.contains(&format!("run_sweep(\"{wire}\""));
        // (b) synthetic guard probe: the real PatchOp construction appears.
        let in_guard = guard_src.contains(&format!("PatchOp::{variant}"));
        // (c) pyoracle: the snake_case op name appears in the ops JSON.
        let in_pyoracle = py_src.contains(wire);
        if !in_sweep && !in_guard && !in_pyoracle {
            uncovered.push(format!("{wire} ({variant})"));
        }
    }
    assert!(
        uncovered.is_empty(),
        "ODF routes with NO acceptance coverage (sweep, guard probe, or \
         pyoracle test): {}",
        uncovered.join(", ")
    );
    println!(
        "[op-coverage] {} ODF routes, all covered (sweep/guard/pyoracle)",
        OP_ROUTES.len()
    );
}
