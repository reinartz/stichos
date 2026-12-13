// SPDX-License-Identifier: MIT OR Apache-2.0
//! W7.3 PDF acceptance harness — redaction + form corpus sweep.
//!
//! Doctrine (mirrors `crates/adapters-odf/tests/real_corpus_apply.rs`, lean
//! per the W7.3 scope):
//! * **read half** — every corpus PDF blob must parse through the internal
//!   parser and surface the probe-verified annotation count (post-A2:
//!   same-type annotations on one page no longer collide);
//! * **redact half** — every unsigned corpus PDF runs through the full
//!   redaction route (page-tree-resolved, full-page rect); every file must
//!   come back accepted, append-only, strictly parseable by lopdf, with the
//!   fixture text gone from a re-extraction and a /Redaction marker present;
//! * **signed half** — signature policy is asserted against the real blobs:
//!   detected signatures refuse with PDF-E-007 (and proceed under `force`
//!   with GP-S-002);
//! * **form half** — W7: AcroForm read invariants on every blob (fields
//!   carry resolvable object numbers) + fill policy on the real signed blobs
//!   (PDF-E-007 refusal; honest Plain field lookup with and without force);
//! * **limitation registry** — deferred W7.3 limitations are listed with the
//!   code or reason they surface under.  The registry can only shrink when a
//!   limitation genuinely closes.  Where a registry entry is probeable
//!   against the corpus (the signed-pdf-002 detection defect), the probe is
//!   asserted here rather than trusted.

use std::path::PathBuf;

use adapters_pdf::annot_write::redact_route;
use adapters_pdf::parser::parse_pdf_data;

const FIXTURE_TEXT: &str = "stichos PDF fixture";

// ---------------------------------------------------------------------------
// Corpus discovery (same pattern as adapters-odf/tests/real_corpus_apply.rs)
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

fn corpus_pdf_files() -> Vec<PathBuf> {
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
                if p.is_file() && p.extension().is_some_and(|e| e == "pdf") {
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

fn file_name(path: &std::path::Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

fn fmt_diags(diags: &[gp_core::diagnostics::Diagnostic]) -> String {
    diags
        .iter()
        .map(|d| format!("[{}] {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ")
}

// ---------------------------------------------------------------------------
// Read half — parse + annotation census per blob
// ---------------------------------------------------------------------------

/// Probe-verified annotation counts (measured 2026-12-09 against the corpus;
/// highlight-002 is 2 *because* of the A2 occurrence-ordinal fix — before it
/// the second Highlight collided and was dropped).
const EXPECTED_ANNOT_COUNTS: &[(&str, usize)] = &[
    ("pdf-a-pdf-001.pdf", 0),
    ("pdf-annot-comment-pdf-001.pdf", 1),
    ("pdf-annot-damaged-pdf-001.pdf", 1), // orphan annotation (GP-A-004)
    ("pdf-annot-freetext-pdf-001.pdf", 1),
    ("pdf-annot-highlight-pdf-001.pdf", 1),
    ("pdf-annot-highlight-pdf-002.pdf", 2), // A2: both highlights survive
    ("pdf-annot-mixed-pdf-001.pdf", 4),
    ("pdf-annot-multipage-pdf-001.pdf", 3),
    ("pdf-annot-multipage-pdf-002.pdf", 2),
    ("pdf-annot-stamp-pdf-001.pdf", 1),
    ("pdf-signed-pdf-001.pdf", 0),
    ("pdf-signed-pdf-002.pdf", 0),
];

fn expected_count(name: &str) -> Option<usize> {
    EXPECTED_ANNOT_COUNTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, c)| *c)
}

#[test]
fn read_half_every_corpus_pdf_parses_with_expected_annotation_counts() {
    let files = corpus_pdf_files();
    assert!(
        files.len() >= 12,
        "expected the 12 PDF corpus blobs, found {}: {:?}",
        files.len(),
        files.iter().map(|p| file_name(p)).collect::<Vec<_>>()
    );

    for path in &files {
        let name = file_name(path);
        let expected = expected_count(&name).unwrap_or_else(|| {
            panic!(
                "{}: no expected annotation count — update the registry",
                name
            )
        });
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: read: {}", name, e));

        let mut doc = parse_pdf_data(&bytes)
            .unwrap_or_else(|d| panic!("{}: parse failed: {}", name, fmt_diags(&d)));
        let anns = adapters_pdf::annot::extract_annotations(&mut doc);
        assert_eq!(
            anns.len(),
            expected,
            "{}: annotation count mismatch (ids must stay distinct post-A2)",
            name
        );

        // The annot fixtures all carry the marker text in their content
        // streams (A1: /Contents arrays resolve to the non-empty members).
        if name.starts_with("pdf-annot-") {
            let text = adapters_pdf::text::extract_text_bytes(&bytes)
                .unwrap_or_else(|d| panic!("{}: text extraction: {}", name, fmt_diags(&d)));
            let joined: String = text
                .iter()
                .map(|t| t.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                joined.contains(FIXTURE_TEXT),
                "{}: fixture text not extracted (A1 /Contents-array regression?): {:?}",
                name,
                joined
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Redact half — full-page redaction over every unsigned blob
// ---------------------------------------------------------------------------

#[test]
fn redact_half_unsigned_corpus_pdfs_redact_cleanly() {
    let files = corpus_pdf_files();
    let mut swept = 0;

    for path in &files {
        let name = file_name(path);
        if name.contains("signed") {
            continue; // policy asserted in redact_half_signed_*
        }
        let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{}: read: {}", name, e));
        let doc = parse_pdf_data(&bytes)
            .unwrap_or_else(|d| panic!("{}: parse failed: {}", name, fmt_diags(&d)));
        let page = doc
            .pages
            .first()
            .unwrap_or_else(|| panic!("{}: page tree is empty", name));
        let rect = [0.0, 0.0, page.width_pt, page.height_pt];

        let had_text = {
            let t = adapters_pdf::text::extract_text_bytes(&bytes).unwrap_or_default();
            t.iter().any(|item| item.text.contains(FIXTURE_TEXT))
        };

        let result = redact_route(&bytes, 1, rect, None, false, false)
            .unwrap_or_else(|d| panic!("{}: route refused: {}", name, fmt_diags(&d)));
        assert!(result.accepted, "{}: write not accepted", name);
        assert!(
            result.output.starts_with(&bytes[..]),
            "{}: append-only prefix violated",
            name
        );

        // Strict-ish consumer check: lopdf must load the incremental output.
        lopdf::Document::load_mem(&result.output)
            .unwrap_or_else(|e| panic!("{}: lopdf cannot parse output: {}", name, e));

        // Re-extraction: page 1's fixture text must be gone when it was
        // there.  Redaction is per-page: other pages keep their text.
        let text = adapters_pdf::text::extract_text_bytes(&result.output)
            .unwrap_or_else(|d| panic!("{}: re-extraction: {}", name, fmt_diags(&d)));
        let joined: String = text
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        if had_text {
            let page1_marker = format!("Page 1: {}", FIXTURE_TEXT);
            assert!(
                !joined.contains(&page1_marker),
                "{}: page-1 fixture text survived redaction: {:?}",
                name,
                joined
            );
        }

        // The /Redaction marker must be present in the re-read.
        let mut out_doc = parse_pdf_data(&result.output)
            .unwrap_or_else(|d| panic!("{}: output reparse: {}", name, fmt_diags(&d)));
        let anns = adapters_pdf::annot::extract_annotations(&mut out_doc);
        assert!(
            anns.iter().any(|a| a.annotation_type == "Redaction"),
            "{}: /Redaction marker missing from output annotations",
            name
        );

        swept += 1;
    }

    assert!(
        swept >= 10,
        "expected 10 unsigned blobs swept, got {}",
        swept
    );
}

// ---------------------------------------------------------------------------
// Signed half — signature policy against the real blobs
// ---------------------------------------------------------------------------

#[test]
fn redact_half_signed_corpus_pdfs_policy() {
    // signed-pdf-001: detect_signatures finds ETSI.CAdES.detached →
    // refusal PDF-E-007 without force; the forced write proceeds and
    // records GP-S-002 (C13 policy override).
    let p1 = corpus_pdf_files()
        .into_iter()
        .find(|p| file_name(p) == "pdf-signed-pdf-001.pdf")
        .expect("pdf-signed-pdf-001.pdf in corpus");
    let bytes = std::fs::read(&p1).unwrap();
    assert!(
        adapters_pdf::incremental::detect_signatures(&bytes).is_some(),
        "signed-pdf-001 must be detected as signed"
    );

    let doc = parse_pdf_data(&bytes).expect("signed-pdf-001 parses");
    let page = doc.pages.first().expect("page 1");
    let rect = [0.0, 0.0, page.width_pt, page.height_pt];

    let refused = redact_route(&bytes, 1, rect, None, false, false)
        .expect_err("signed-pdf-001 must refuse without force");
    assert!(
        refused.iter().any(|d| d.code == "PDF-E-007"),
        "refusal must carry PDF-E-007: {}",
        fmt_diags(&refused)
    );

    let forced = redact_route(&bytes, 1, rect, None, false, true).expect("force proceeds");
    assert!(forced.accepted);
    assert!(
        forced.diagnostics.iter().any(|d| d.code == "GP-S-002"),
        "forced write must record GP-S-002: {}",
        fmt_diags(&forced.diagnostics)
    );
    assert!(forced.output.starts_with(&bytes[..]));

    // signed-pdf-002: LIMITATION REGISTRY — this blob writes
    // `/Subtype (/Adbe.pkcs7.detached)` (capital A) with `/Adobe.PPKLite`,
    // `/SigFlags 3` and a parenthesised `/Type (/Sig)`; detect_signatures
    // scans the lowercase `/adbe.pkcs7.detached` and `/Adobe.PPKMS` spellings
    // only, so the blob is treated as UNSIGNED and redaction proceeds.
    // Out of W7.3 scope — reported, not fixed.  The registry entry is
    // asserted against the real blob here rather than trusted.
    let p2 = corpus_pdf_files()
        .into_iter()
        .find(|p| file_name(p) == "pdf-signed-pdf-002.pdf")
        .expect("pdf-signed-pdf-002.pdf in corpus");
    let bytes2 = std::fs::read(&p2).unwrap();
    assert!(
        bytes2
            .windows(b"/Adbe.pkcs7.detached".len())
            .any(|w| w == b"/Adbe.pkcs7.detached"),
        "signed-pdf-002 fixture shape changed — re-check the registry entry"
    );
    assert!(
        adapters_pdf::incremental::detect_signatures(&bytes2).is_none(),
        "signed-pdf-002 detection defect closed — shrink the limitation registry"
    );

    let doc2 = parse_pdf_data(&bytes2).expect("signed-pdf-002 parses");
    let page2 = doc2.pages.first().expect("page 1");
    let rect2 = [0.0, 0.0, page2.width_pt, page2.height_pt];
    let result = redact_route(&bytes2, 1, rect2, None, false, false)
        .expect("unsigned-per-detector: route proceeds");
    assert!(result.accepted);
    assert!(result.output.starts_with(&bytes2[..]));
}

// ---------------------------------------------------------------------------
// Form half — W7: AcroForm read invariants on the corpus + fill policy
// against the real signed blobs.
// ---------------------------------------------------------------------------

/// Read half: every corpus PDF must surface AcroForm state honestly —
/// `parse_acroform` runs on every blob; every field it returns carries either
/// a resolvable object number (W7 A1: the fill route addresses exactly that
/// dict) or the obj_num 0 inline sentinel (W7 lead fix-up: /Fields entries
/// embedded as inline dicts — the signed-pdf corpus shape — surface with
/// PDF-W-010 instead of being silently dropped).  Also pins the current
/// corpus fact: NO blob exposes an ADDRESSABLE form field (the two signed
/// blobs each embed one inline signature dict), so the fill write path is
/// proven by the synthetic fixtures in `form_fill::tests` + the capability
/// guard — recorded in the limitation registry below.  If a future corpus
/// blob adds a real field, this test fails and points at the extension
/// point.
#[test]
fn form_half_corpus_acroform_read_invariants() {
    let mut addressable_fields = 0usize;
    let mut inline_fields = 0usize;
    let mut acroform_blobs = 0usize;
    for path in corpus_pdf_files() {
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {}", path.display(), e));
        let doc = parse_pdf_data(&bytes)
            .unwrap_or_else(|e| panic!("{} must parse: {}", path.display(), fmt_diags(&e)));
        let (fields, diags) = adapters_pdf::form::parse_acroform(&doc);
        if adapters_pdf::form::has_acroform(&doc) {
            acroform_blobs += 1;
        }
        for f in &fields {
            if f.obj_num == 0 {
                inline_fields += 1;
                assert!(
                    diags.iter().any(|d| d.code == "PDF-W-010"),
                    "{}: inline field '{}' must carry PDF-W-010",
                    path.display(),
                    f.name
                );
            } else {
                addressable_fields += 1;
                assert!(
                    doc.objects.contains_key(&f.obj_num),
                    "{}: field '{}' carries unresolvable obj_num {}",
                    path.display(),
                    f.name,
                    f.obj_num
                );
            }
        }
    }
    assert!(
        acroform_blobs >= 2,
        "expected the signed blobs' /AcroForm, found {}",
        acroform_blobs
    );
    assert_eq!(
        addressable_fields, 0,
        "corpus gained {} addressable form field(s) — extend the form half \
         with a fill-write assertion (see form_fill::tests for the fixture \
         pattern)",
        addressable_fields
    );
    assert_eq!(
        inline_fields, 2,
        "expected exactly the two signed blobs' inline /Sig field dicts, \
         found {} — revisit the form half if this changed",
        inline_fields
    );
}

/// Write half (policy on real blobs): the two signed corpus PDFs carry
/// /AcroForm whose only /Fields entry is an inline signature dict (surfaced
/// with the obj_num 0 sentinel — not addressable for fill).
///
/// * signed-pdf-001 IS detected as signed → fill refuses with PDF-E-007
///   (no force).  Under force the signature gate passes and the route then
///   reports the honest state fact (no such field) — a `Plain`, not a code.
/// * signed-pdf-002 is NOT detected (limitation registry: capitalised
///   /Subtype spelling) → the route proceeds straight to the field lookup
///   and reports the same honest `Plain`.
#[test]
fn form_half_signed_corpus_pdfs_policy() {
    use adapters_pdf::form_fill::{fill_route, FieldSelector, FormFillError};

    let p1 = corpus_pdf_files()
        .into_iter()
        .find(|p| file_name(p) == "pdf-signed-pdf-001.pdf")
        .expect("pdf-signed-pdf-001.pdf in corpus");
    let bytes1 = std::fs::read(&p1).unwrap();

    // Detected as signed: refusal PDF-E-007 without force.
    let refused = fill_route(
        &bytes1,
        &FieldSelector::Name("NoSuchField".into()),
        "x",
        false,
        false,
    )
    .expect_err("signed blob must refuse without force");
    match refused {
        FormFillError::Refused(diags) => assert!(
            diags.iter().any(|d| d.code == "PDF-E-007"),
            "refusal must carry PDF-E-007: {}",
            fmt_diags(&diags)
        ),
        other => panic!("expected Refused, got {:?}", other),
    }

    // Force: signature gate passes (transparency recorded downstream), then
    // the honest field lookup refuses with a Plain state fact.
    let forced = fill_route(
        &bytes1,
        &FieldSelector::Name("NoSuchField".into()),
        "x",
        false,
        true,
    );
    match forced {
        Err(FormFillError::Plain(m)) => assert!(
            m.contains("no AcroForm field named 'NoSuchField'"),
            "force must reach the honest field lookup: {}",
            m
        ),
        Ok(_) => panic!("no such field — fill cannot succeed"),
        Err(other) => panic!("expected Plain, got {:?}", other),
    }

    // signed-pdf-002: undetected per the limitation registry → straight to
    // the field lookup, same honest Plain.
    let p2 = corpus_pdf_files()
        .into_iter()
        .find(|p| file_name(p) == "pdf-signed-pdf-002.pdf")
        .expect("pdf-signed-pdf-002.pdf in corpus");
    let bytes2 = std::fs::read(&p2).unwrap();
    let r2 = fill_route(
        &bytes2,
        &FieldSelector::Name("NoSuchField".into()),
        "x",
        false,
        false,
    );
    match r2 {
        Err(FormFillError::Plain(m)) => assert!(
            m.contains("no AcroForm field named 'NoSuchField'"),
            "undetected-signed blob proceeds to field lookup: {}",
            m
        ),
        Ok(_) => panic!("no such field — fill cannot succeed"),
        Err(other) => panic!("expected Plain, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Limitation registry — W7.3 deferred limitations (INV-2 honesty)
// ---------------------------------------------------------------------------

/// Every entry is a behaviour the redaction route does NOT provide, with the
/// code or reason it surfaces under.  Undeclared silent gaps are hard
/// failures; the registry can only shrink when a limitation genuinely closes.
const LIMITATION_REGISTRY: &[(&str, &str)] = &[
    (
        "signed-pdf-002 is not detected as signed",
        "blob writes /Subtype (/Adbe.pkcs7.detached) capitalised, /Adobe.PPKLite (not /Adobe.PPKMS), /SigFlags 3 (< 4) and /Type (/Sig) parenthesised; detect_signatures scans lowercase spellings only, so redaction proceeds on a document a strict reader would treat as signed. Out of W7.3 scope — reported, not fixed; asserted in redact_half_signed_corpus_pdfs_policy.",
    ),
    (
        "encrypted-PDF refusal is synthetic-only",
        "no encrypted blob in the corpus; PDF-E-008 is covered by annot_write::tests::test_redact_route_encrypted_refused (trailer /Encrypt fixture).",
    ),
    (
        "non-Flate filters and DecodeParms chains",
        "surgery operates on the parser's decompressed bytes; streams the parser cannot decode stay raw, their text operators are invisible, and the route reports honest PDF-W-006 rather than claiming success.",
    ),
    (
        "image-only pages",
        "pages whose content is raster images have no text operators to strip: PDF-W-006 + marker annotation; pixels are not redacted.",
    ),
    (
        "marker annotation not linked into the page /Annots",
        "the /Redaction marker is an appended indirect object with a valid /P reference but is not spliced into the page's /Annots array (pre-existing AnnotOp::Add gap); readers surface it via orphan pickup (GP-A-004).",
    ),
    (
        "no journaling",
        "redact_region writes no journal entry and reports no journal_id (unlike resolve_annotations).",
    ),
    (
        "no fillable form fields in the corpus",
        "no corpus blob exposes an ADDRESSABLE AcroForm field: the two signed blobs embed their /Fields entry as an inline signature dict (surfaced with the obj_num 0 sentinel + PDF-W-010, refused by the fill route as unaddressable). The fill write path is proven by form_fill::tests synthetic fixtures + the capability-guard probes, and form_half_corpus_acroform_read_invariants fails loudly if the corpus gains a real field.",
    ),
];

#[test]
fn limitation_registry_is_honest_and_non_empty() {
    assert!(!LIMITATION_REGISTRY.is_empty());
    for (name, reason) in LIMITATION_REGISTRY {
        assert!(
            !name.is_empty() && reason.len() > 20,
            "registry entry '{}' lacks a real reason",
            name
        );
    }
}
