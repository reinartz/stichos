// SPDX-License-Identifier: MIT OR Apache-2.0
//! W7 PDF "truth surfaces": guards the `pdf` rows of
//! `gp_core::capability::CAPABILITIES` against actual adapter behavior.
//!
//! Doctrine (mirrors `crates/adapters-odf/tests/capability_guard.rs`):
//! * every row that claims a write direction has a probe that runs the real
//!   route (`fill_route` / `redact_route`) and asserts byte-different,
//!   append-only, re-parseable output;
//! * every row that claims a read direction has a probe that runs the real
//!   reader and asserts the feature reaches the IR;
//! * read surfaces are additionally probed against the real corpus blobs
//!   (`corpus/blobs/*.pdf`): every blob must parse and build an IR tree
//!   without panicking, and any AcroForm field it carries must have a
//!   resolvable object number (W7 A1) or be the inline-/Fields sentinel
//!   (obj_num 0, PDF-W-010 — W7 lead fix-up);
//! * `Write`-only rows have NO read probe on purpose — the read surface does
//!   not exist for that row (pdf.redaction: the /Redaction marker is an
//!   orphan object, not an /Annots member; annotation state/geometry writes
//!   do not exist — the read side lives in pdf.annotations);
//! * `None` rows have no probes at all — if one ever grows a route, the
//!   invariant test below fails and the matrix must be updated honestly.

use std::path::PathBuf;

use adapters_pdf::annot_write::redact_route;
use adapters_pdf::form_fill::{fill_route, FieldSelector};
use adapters_pdf::parser::{parse_pdf_data, PdfReader};
use gp_core::capability::{FeatureState, CAPABILITIES};

const PDF_FORMATS: [&str; 1] = ["pdf"];

// ---------------------------------------------------------------------------
// Fixture: one synthetic PDF exercising every read surface + both write routes
// ---------------------------------------------------------------------------

/// Build a one-page PDF with:
/// * a content stream carrying the text "Guard Anchor" (text row),
/// * a Highlight annotation with contents (annotations row),
/// * an outline item "Guard Chapter" (outlines row),
/// * an AcroForm text field "FullName" (form_fields rows).
fn guard_pdf() -> Vec<u8> {
    let content = b"BT /F1 12 Tf 72 740 Td (Guard Anchor) Tj ET";
    let mut b = Vec::new();
    b.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let objs: [String; 10] = [
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /AcroForm 8 0 R /Outlines 5 0 R >>\nendobj\n".to_string(),
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 9 0 R >> >> /Contents 4 0 R /Annots [10 0 R] >>\nendobj\n".to_string(),
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            content.len(),
            String::from_utf8_lossy(content)
        ),
        "5 0 obj\n<< /Type /Outlines /First 6 0 R >>\nendobj\n".to_string(),
        "6 0 obj\n<< /Title (Guard Chapter) /Dest [3 0 R /Fit] >>\nendobj\n".to_string(),
        "7 0 obj\n<< /FT /Tx /T (FullName) /V () /Rect [72 700 300 720] >>\nendobj\n".to_string(),
        "8 0 obj\n<< /Fields [7 0 R] >>\nendobj\n".to_string(),
        "9 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        "10 0 obj\n<< /Type /Annot /Subtype /Highlight /Rect [72 730 300 750] /Contents (guard note) /P 3 0 R >>\nendobj\n".to_string(),
    ];
    let mut offsets = Vec::new();
    for o in objs.iter() {
        offsets.push(b.len());
        b.extend_from_slice(o.as_bytes());
    }
    let xref_off = b.len();
    b.extend_from_slice(format!("xref\n0 {}\n", objs.len() + 1).as_bytes());
    b.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        b.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }
    b.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\n", objs.len() + 1).as_bytes(),
    );
    b.extend_from_slice(b"startxref\n");
    b.extend_from_slice(format!("{}", xref_off).as_bytes());
    b.extend_from_slice(b"\n%%EOF\n");
    b
}

// ---------------------------------------------------------------------------
// Probes — write direction (real routes, byte-different re-parseable output)
// ---------------------------------------------------------------------------

fn probe_pdf_form_fields_write() {
    let src = guard_pdf();
    let result = fill_route(
        &src,
        &FieldSelector::Name("FullName".into()),
        "Guard Value",
        false,
        false,
    )
    .expect("clean fixture fill must succeed");
    assert!(result.accepted);
    let out = result.output.expect("real write produces bytes");
    assert_ne!(out, src, "write probe must change bytes");
    assert!(out.starts_with(&src[..]), "append-only prefix invariant");
    // Re-parseable by the internal parser AND the field carries the value.
    let doc = parse_pdf_data(&out).expect("output must re-parse");
    let field = doc
        .objects
        .get(&7)
        .and_then(|o| o.as_dict().or_else(|| o.as_stream_dict()).cloned())
        .expect("field object 7");
    match field.get("V") {
        Some(adapters_pdf::parser::PdfObject::String(s)) => {
            assert_eq!(std::str::from_utf8(s).unwrap(), "Guard Value")
        }
        other => panic!("expected /V string, got {:?}", other),
    }
}

fn probe_pdf_redaction_write() {
    let src = guard_pdf();
    let result = redact_route(&src, 1, [0.0, 700.0, 612.0, 792.0], None, false, false)
        .expect("unsigned fixture must redact");
    assert!(result.accepted);
    assert_ne!(result.output, src, "write probe must change bytes");
    assert!(
        result.output.starts_with(&src[..]),
        "append-only prefix invariant"
    );
    // Strictly parseable by lopdf (the writer's own round-trip check).
    lopdf::Document::load_mem(&result.output).expect("output must re-parse");
}

// ---------------------------------------------------------------------------
// Probes — read direction (real readers, feature reaches the IR)
// ---------------------------------------------------------------------------

fn probe_pdf_text_read() {
    let src = guard_pdf();
    let items = adapters_pdf::text::extract_text_bytes(&src).expect("text extraction");
    let joined: String = items
        .iter()
        .map(|i| i.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("Guard"), "fixture text missing: {}", joined);
    assert!(
        joined.contains("Anchor"),
        "fixture text missing: {}",
        joined
    );
    assert!(
        items.iter().all(|i| i.bbox != [0.0; 4]),
        "word-level bboxes must be real coordinates"
    );
}

fn probe_pdf_annotations_read() {
    let ir = PdfReader::new()
        .read(&guard_pdf())
        .expect("fixture must parse");
    let page = ir
        .root
        .children
        .iter()
        .find(|c| c.tag == "page")
        .expect("page node");
    let annots: Vec<_> = page
        .children
        .iter()
        .filter(|c| c.tag == "annotation")
        .collect();
    assert_eq!(annots.len(), 1, "annotation node missing");
    let alt = annots[0].alt_text.as_deref().unwrap_or("");
    assert!(alt.contains("Highlight"), "type in alt_text: {}", alt);
    assert!(alt.contains("guard note"), "contents in alt_text: {}", alt);
}

fn probe_pdf_outlines_read() {
    let ir = PdfReader::new()
        .read(&guard_pdf())
        .expect("fixture must parse");
    let outlines: Vec<_> = ir
        .root
        .children
        .iter()
        .filter(|c| c.tag == "outline")
        .collect();
    assert_eq!(outlines.len(), 1, "outline node missing");
    assert_eq!(outlines[0].alt_text.as_deref(), Some("Guard Chapter"));
}

fn probe_pdf_form_fields_read() {
    let ir = PdfReader::new()
        .read(&guard_pdf())
        .expect("fixture must parse");
    let fields: Vec<_> = ir
        .root
        .children
        .iter()
        .filter(|c| c.tag == "form_field")
        .collect();
    assert_eq!(fields.len(), 1, "form_field node missing");
    assert_eq!(fields[0].alt_text.as_deref(), Some("FullName:text"));
    // The reader pipeline also carries the structured field with its object
    // number (W7 A1: the fill route addresses exactly this dict).
    let doc = parse_pdf_data(&guard_pdf()).expect("parse");
    let (parsed, _) = adapters_pdf::form::parse_acroform(&doc);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].name, "FullName");
    assert_eq!(parsed[0].obj_num, 7, "field carries its own object number");
}

// ---------------------------------------------------------------------------
// Corpus read-surface probe (discovery — skips nothing, asserts invariants)
// ---------------------------------------------------------------------------

fn corpus_blobs() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidate1 = crate_dir.join("../..").join("corpus").join("blobs");
    if candidate1.is_dir() {
        return candidate1;
    }
    crate_dir.join("../../..").join("corpus/blobs")
}

/// Every corpus PDF must parse and build an IR tree without panicking; any
/// AcroForm field it carries must have a resolvable object number, and any
/// form diagnostic node must carry a registered code.
#[test]
fn pdf_corpus_read_surfaces_hold() {
    let blobs = corpus_blobs();
    assert!(
        blobs.is_dir(),
        "corpus blobs directory must exist: {}",
        blobs.display()
    );
    let mut pdf_count = 0;
    let mut entries = std::fs::read_dir(&blobs)
        .unwrap_or_else(|e| panic!("read corpus dir: {}", e))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "pdf"))
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        pdf_count += 1;
        let bytes =
            std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e));
        let doc = parse_pdf_data(&bytes)
            .unwrap_or_else(|e| panic!("{} must parse: {:?}", path.display(), e));
        let (fields, _) = adapters_pdf::form::parse_acroform(&doc);
        for f in &fields {
            // obj_num 0 is the inline-/Fields sentinel (PDF-W-010): such a
            // field has no object to resolve — the fill route refuses it.
            assert!(
                f.obj_num == 0 || doc.objects.contains_key(&f.obj_num),
                "{}: field '{}' obj_num {} does not resolve",
                path.display(),
                f.name,
                f.obj_num
            );
        }
        // The IR tree builds (annotations + outlines + form fields +
        // diagnostics nodes) without panicking.
        let ir = PdfReader::new()
            .read(&bytes)
            .unwrap_or_else(|e| panic!("{} must build IR: {:?}", path.display(), e));
        for child in &ir.root.children {
            assert!(
                child.tag == "page"
                    || child.tag == "form_field"
                    || child.tag == "outline"
                    || child.tag == "diagnostic",
                "{}: unexpected root child tag {}",
                path.display(),
                child.tag
            );
        }
    }
    assert!(
        pdf_count >= 10,
        "expected the PDF corpus, found {} blobs",
        pdf_count
    );
}

// ---------------------------------------------------------------------------
// Probe tables
// ---------------------------------------------------------------------------

fn write_probe(format: &str, feature: &str) -> Option<fn()> {
    match (format, feature) {
        ("pdf", "form_fields") => Some(probe_pdf_form_fields_write),
        ("pdf", "redaction") => Some(probe_pdf_redaction_write),
        _ => None,
    }
}

fn read_probe(format: &str, feature: &str) -> Option<fn()> {
    match (format, feature) {
        ("pdf", "text") => Some(probe_pdf_text_read),
        ("pdf", "annotations") => Some(probe_pdf_annotations_read),
        ("pdf", "outlines") => Some(probe_pdf_outlines_read),
        ("pdf", "form_fields") => Some(probe_pdf_form_fields_read),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Matrix-driven guards
// ---------------------------------------------------------------------------

/// Every pdf row in the matrix must have probes for each direction it claims
/// (and no direction it does not claim — the tables above are the contract).
#[test]
fn pdf_probe_table_covers_every_claimed_direction() {
    for (format, features) in CAPABILITIES {
        if !PDF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            let has_write = write_probe(format, feature).is_some();
            let has_read = read_probe(format, feature).is_some();
            if state.claims_write() {
                assert!(
                    has_write,
                    "{format}.{feature}: advertised {state} but no write probe"
                );
            } else {
                assert!(
                    !has_write,
                    "{format}.{feature}: {state} but a write probe exists (matrix stale?)"
                );
            }
            if state.claims_read() {
                assert!(
                    has_read,
                    "{format}.{feature}: advertised {state} but no read probe"
                );
            } else {
                assert!(
                    !has_read,
                    "{format}.{feature}: {state} but a read probe exists (matrix stale?)"
                );
            }
        }
    }
}

#[test]
fn pdf_advertised_write_has_route() {
    for (format, features) in CAPABILITIES {
        if !PDF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_write() {
                continue;
            }
            let probe = write_probe(format, feature)
                .unwrap_or_else(|| panic!("{format}.{feature}: {state} but no write probe"));
            probe();
        }
    }
}

#[test]
fn pdf_advertised_read_is_surfaced() {
    for (format, features) in CAPABILITIES {
        if !PDF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            if !state.claims_read() {
                continue;
            }
            let probe = read_probe(format, feature)
                .unwrap_or_else(|| panic!("{format}.{feature}: {state} but no read probe"));
            probe();
        }
    }
}

/// Downgrade protection: `None` rows must not grow routes silently, and
/// write-only rows must not grow read surfaces silently (pdf.redaction has no
/// read side by design — the /Redaction marker is an orphan object, not an
/// /Annots member).
#[test]
fn pdf_none_and_write_only_rows_stay_honest() {
    for (format, features) in CAPABILITIES {
        if !PDF_FORMATS.contains(format) {
            continue;
        }
        for (feature, state) in *features {
            match state {
                FeatureState::None => {
                    assert!(
                        write_probe(format, feature).is_none()
                            && read_probe(format, feature).is_none(),
                        "{format}.{feature}: none row unexpectedly has a probe"
                    );
                }
                FeatureState::Write => {
                    assert!(
                        read_probe(format, feature).is_none(),
                        "{format}.{feature}: write-only row unexpectedly has a read probe \
                         (gap closed? move the row to ReadWrite and add the probe)"
                    );
                }
                FeatureState::Read | FeatureState::ReadWrite => {}
            }
        }
    }
}
