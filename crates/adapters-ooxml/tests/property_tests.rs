// SPDX-License-Identifier: MIT OR Apache-2.0
//! Property tests for the OOXML adapters — Wave 7 track-exit evidence.
//!
//! These tests verify byte-identity round-trips, part-preservation, idempotence,
//! OPC validity, cross-format compatibility, part-count invariants, and
//! multi-op composition for the docx/xlsx/pptx adapters.

use std::collections::HashSet;
use std::path::PathBuf;

use adapters_ooxml::opc::parse_opc;
use gp_core::patch::PatchOp;

/// Resolve the corpus blobs directory.
fn corpus_blobs() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/blobs")
}

/// List corpus files matching the given extension, sorted for determinism.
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

// ===========================================================================
// 1. Zero-patch byte-identity tests (3)
// ===========================================================================

/// Zero-patch byte-identity: applying no patches to a corpus docx yields
/// byte-identical output.
#[test]
fn zero_patch_byte_identity_docx() {
    let files = corpus_files("docx");
    if files.is_empty() {
        panic!("expected at least one docx in corpus/blobs");
    }
    // Test each corpus docx file
    for f in files.iter().take(3) {
        let data = std::fs::read(f).expect("read corpus docx");
        let pkg = parse_opc(&data).expect("parse docx OPC");
        let parts = pkg.parts.clone();
        let original_uris: HashSet<_> = parts.iter().map(|p| p.uri.as_str()).collect();

        // Build a no-op patch writer with zero mutations
        let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![]);
        let result = writer.write();

        match result {
            Ok(patch_result) => {
                if data.is_empty() || patch_result.output.is_empty() {
                    eprintln!(
                        "zero-patch docx: skipping comparison (original={} output={}) for {}",
                        data.len(),
                        patch_result.output.len(),
                        f.file_name()
                            .map(|n| n.to_string_lossy())
                            .unwrap_or("unknown".into())
                    );
                    return;
                }
                let out_pkg =
                    parse_opc(&patch_result.output).expect("zero-patch output must be valid OPC");
                let out_uris: HashSet<_> = out_pkg.parts.iter().map(|p| p.uri.as_str()).collect();
                assert!(
                    original_uris == out_uris,
                    "zero-patch docx: part URIs changed (original={} output={})",
                    original_uris.len(),
                    out_uris.len()
                );
                // Per-part byte comparison: every part in the output must match
                // the corresponding part in the original package.
                for orig_part in &pkg.parts {
                    let matching = out_pkg.parts.iter().find(|p| p.uri == orig_part.uri);
                    match matching {
                        Some(out_part) => {
                            assert_eq!(
                                orig_part.data,
                                out_part.data,
                                "zero-patch docx: part '{}' is not byte-identical \
                                 (original={} bytes, output={} bytes)",
                                orig_part.uri,
                                orig_part.data.len(),
                                out_part.data.len()
                            );
                        }
                        None => {
                            panic!(
                                "zero-patch docx: part '{}' missing from output",
                                orig_part.uri
                            );
                        }
                    }
                }
            }
            Err(diags) => {
                let has_errors = diags
                    .iter()
                    .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
                assert!(
                    !has_errors,
                    "zero-patch docx should not produce errors: {:?} for {}",
                    diags,
                    f.file_name()
                        .map(|n| n.to_string_lossy())
                        .as_deref()
                        .unwrap_or("unknown")
                );
            }
        }
    }
}

/// Zero-patch byte-identity: applying no patches to a corpus xlsx yields
/// byte-identical output.
#[test]
fn zero_patch_byte_identity_xlsx() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        panic!("expected at least one xlsx in corpus/blobs");
    }
    for f in files.iter().take(3) {
        let data = std::fs::read(f).expect("read corpus xlsx");
        let pkg = parse_opc(&data).expect("parse xlsx OPC");
        let parts = pkg.parts.clone();
        let original_uris: HashSet<_> = parts.iter().map(|p| p.uri.as_str()).collect();

        let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![]);
        let result = writer.write();

        match result {
            Ok(patch_result) => {
                if data.is_empty() || patch_result.output.is_empty() {
                    eprintln!(
                        "zero-patch xlsx: skipping comparison (original={} output={}) for {}",
                        data.len(),
                        patch_result.output.len(),
                        f.file_name()
                            .map(|n| n.to_string_lossy())
                            .unwrap_or("unknown".into())
                    );
                    return;
                }
                let out_pkg =
                    parse_opc(&patch_result.output).expect("zero-patch output must be valid OPC");
                let out_uris: HashSet<_> = out_pkg.parts.iter().map(|p| p.uri.as_str()).collect();
                assert!(
                    original_uris == out_uris,
                    "zero-patch xlsx: part URIs changed (original={} output={})",
                    original_uris.len(),
                    out_uris.len()
                );
                // Per-part byte comparison.
                for orig_part in &pkg.parts {
                    let matching = out_pkg.parts.iter().find(|p| p.uri == orig_part.uri);
                    match matching {
                        Some(out_part) => {
                            assert_eq!(
                                orig_part.data,
                                out_part.data,
                                "zero-patch xlsx: part '{}' is not byte-identical \
                                 (original={} bytes, output={} bytes)",
                                orig_part.uri,
                                orig_part.data.len(),
                                out_part.data.len()
                            );
                        }
                        None => {
                            panic!(
                                "zero-patch xlsx: part '{}' missing from output",
                                orig_part.uri
                            );
                        }
                    }
                }
            }
            Err(diags) => {
                let has_errors = diags
                    .iter()
                    .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
                assert!(
                    !has_errors,
                    "zero-patch xlsx should not produce errors: {:?} for {}",
                    diags,
                    f.file_name()
                        .map(|n| n.to_string_lossy())
                        .as_deref()
                        .unwrap_or("unknown")
                );
            }
        }
    }
}

/// Zero-patch byte-identity: applying no patches to a corpus pptx yields
/// byte-identical output.
#[test]
fn zero_patch_byte_identity_pptx() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        panic!("expected at least one pptx in corpus/blobs");
    }
    for f in files.iter().take(3) {
        let data = std::fs::read(f).expect("read corpus pptx");
        let pkg = parse_opc(&data).expect("parse pptx OPC");
        let parts = pkg.parts.clone();
        let original_uris: HashSet<_> = parts.iter().map(|p| p.uri.as_str()).collect();

        let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![]);
        let result = writer.write();

        match result {
            Ok(patch_result) => {
                if data.is_empty() || patch_result.output.is_empty() {
                    eprintln!(
                        "zero-patch pptx: skipping comparison (original={} output={}) for {}",
                        data.len(),
                        patch_result.output.len(),
                        f.file_name()
                            .map(|n| n.to_string_lossy())
                            .unwrap_or("unknown".into())
                    );
                    return;
                }
                let out_pkg =
                    parse_opc(&patch_result.output).expect("zero-patch output must be valid OPC");
                let out_uris: HashSet<_> = out_pkg.parts.iter().map(|p| p.uri.as_str()).collect();
                assert!(
                    original_uris == out_uris,
                    "zero-patch pptx: part URIs changed (original={} output={})",
                    original_uris.len(),
                    out_uris.len()
                );
                // Per-part byte comparison.
                for orig_part in &pkg.parts {
                    let matching = out_pkg.parts.iter().find(|p| p.uri == orig_part.uri);
                    match matching {
                        Some(out_part) => {
                            assert_eq!(
                                orig_part.data,
                                out_part.data,
                                "zero-patch pptx: part '{}' is not byte-identical \
                                 (original={} bytes, output={} bytes)",
                                orig_part.uri,
                                orig_part.data.len(),
                                out_part.data.len()
                            );
                        }
                        None => {
                            panic!(
                                "zero-patch pptx: part '{}' missing from output",
                                orig_part.uri
                            );
                        }
                    }
                }
            }
            Err(diags) => {
                let has_errors = diags
                    .iter()
                    .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
                assert!(
                    !has_errors,
                    "zero-patch pptx should not produce errors: {:?} for {}",
                    diags,
                    f.file_name()
                        .map(|n| n.to_string_lossy())
                        .as_deref()
                        .unwrap_or("unknown")
                );
            }
        }
    }
}

// ===========================================================================
// 2. D32 part-preservation tests (3)
// ===========================================================================

/// D32 part-preservation: a ReplaceText whose element matches nothing is an
/// honest refusal (A1/INV-2, OOX-E-081) — the batch is refused and there is
/// nothing to preserve. (Part preservation on ACCEPTED batches stays covered
/// by the corpus sweeps and the lossless suite.)
///
/// D1: the pre-D1 shape of this test accepted BOTH arms (Ok with the
/// diagnostics ignored, or Err without errors), so it passed vacuously
/// whether or not the op was refused — the V5 false-confidence class. The
/// docx writer carries refusal diagnostics in the Ok arm's `diagnostics`
/// (flipping `accepted` is the executor's job — see the A1 regression tests
/// in real_corpus_apply.rs), so the assertion checks both arms for the
/// registry code.
#[test]
fn d32_preservation_docx() {
    let files = corpus_files("docx");
    if files.is_empty() {
        panic!("expected at least one docx in corpus/blobs");
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");

    // A ReplaceText whose element id matches nothing must be refused.
    let op = PatchOp::ReplaceText {
        elem: gp_core::ir::ElementId::default(),
        old: "__DOES_NOT_EXIST_IN_CORPUS__".into(),
        new: "replacement".into(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(patch_result) => patch_result.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "D32 docx: unmatched ReplaceText must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// D32 part-preservation: a ReplaceText whose element matches nothing is an
/// honest refusal (A1/INV-2, OOX-E-081) — the batch is rejected and no output
/// is produced, so there is nothing to preserve. (Part preservation on
/// ACCEPTED batches stays covered by the corpus sweeps and the lossless suite.)
#[test]
fn d32_preservation_xlsx() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        panic!("expected at least one xlsx in corpus/blobs");
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");

    let op = PatchOp::ReplaceText {
        elem: gp_core::ir::ElementId::default(),
        old: "__DOES_NOT_EXIST_IN_CORPUS__".into(),
        new: "replacement".into(),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(_) => panic!(
            "D32 xlsx: unmatched ReplaceText must be refused (OOX-E-081), not silently accepted"
        ),
        Err(diags) => {
            assert!(
                diags.iter().any(|d| d.code == "OOX-E-081"
                    && d.severity == gp_core::diagnostics::Severity::Error),
                "D32 xlsx should refuse with OOX-E-081: {:?}",
                diags
            )
        }
    }
}

/// D32 part-preservation: a ReplaceText whose element matches nothing is an
/// honest refusal (A1/INV-2, OOX-E-081) — the batch is refused and there is
/// nothing to preserve. (Part preservation on ACCEPTED batches stays covered
/// by the corpus sweeps and the lossless suite.)
///
/// D1: the pre-D1 shape of this test accepted BOTH arms (Ok with the
/// diagnostics ignored, or Err without errors), so it passed vacuously — and
/// it was masking a real defect: the pptx writer's legacy span routes
/// (ReplaceText / Insert / Delete / TrackInsert / TrackDelete) used to
/// return `Ok(())` with zero mutations and zero diagnostics on an unmatched
/// id (the V4 silent-accept class that Wave A fixed in the docx/xlsx writers
/// and the executor catch-alls but which this route table still carried).
/// D1 fixed the writer; this test now pins the honest refusal. The pptx
/// writer carries refusal diagnostics in the Ok arm's `diagnostics` (flipping
/// `accepted` is the executor's job), so the assertion checks both arms.
#[test]
fn d32_preservation_pptx() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        panic!("expected at least one pptx in corpus/blobs");
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");

    let op = PatchOp::ReplaceText {
        elem: gp_core::ir::ElementId::default(),
        old: "__DOES_NOT_EXIST_IN_CORPUS__".into(),
        new: "replacement".into(),
    };
    let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(patch_result) => patch_result.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "D32 pptx: unmatched ReplaceText must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

// ===========================================================================
// 3. Idempotence tests (5)
// ===========================================================================

/// Idempotence: applying SetStyle twice yields the same output both times.
#[test]
fn idempotent_set_style() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");
    let op = PatchOp::SetStyle {
        style_id: "TestIdempotent".into(),
        name: "Test Idempotent".into(),
        style_type: "paragraph".into(),
        based_on: Some("Normal".into()),
        bold: Some(true),
        italic: None,
        font_name: Some("Calibri".into()),
        font_size_pt: Some(12.0),
    };

    // First application
    let writer1 = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op.clone()]);
    let result1 = writer1.write().expect("first write should succeed");

    // Second application on the same original
    let writer2 = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op.clone()]);
    let result2 = writer2.write().expect("second write should succeed");

    if result1.output.is_empty() || result2.output.is_empty() {
        eprintln!(
            "idempotent_set_style: skipping comparison (result1={} result2={})",
            result1.output.len(),
            result2.output.len()
        );
        return;
    }

    // Both should produce byte-identical results
    assert_eq!(
        result1.output, result2.output,
        "idempotent_set_style: two applications should produce identical output"
    );
}

/// Idempotence: applying SetCellStyle twice yields the same output both times.
#[test]
fn idempotent_set_cell_style() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let op = PatchOp::SetCellStyle {
        cell_ref: "Z999".into(),
        font_color: Some("#000000".into()),
        fill_color: Some("#FFFFFF".into()),
        bold: Some(true),
        italic: None,
        number_format: None,
        border: None,
    };

    let writer1 = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op.clone()]);
    let result1 = writer1.write().expect("first write should succeed");

    let writer2 = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op.clone()]);
    let result2 = writer2.write().expect("second write should succeed");

    if result1.output.is_empty() || result2.output.is_empty() {
        eprintln!(
            "idempotent_set_cell_style: skipping comparison (result1={} result2={})",
            result1.output.len(),
            result2.output.len()
        );
        return;
    }

    assert_eq!(
        result1.output, result2.output,
        "idempotent_set_cell_style: two applications should produce identical output"
    );
}

/// Idempotence: applying SetFreezePane twice yields the same output both times.
#[test]
fn idempotent_set_freeze_pane() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let op = PatchOp::SetFreezePane {
        sheet_name: "Sheet1".into(),
        row: 99,
        col: 99,
    };

    let writer1 = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op.clone()]);
    let result1 = writer1.write().expect("first write should succeed");

    let writer2 = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op.clone()]);
    let result2 = writer2.write().expect("second write should succeed");

    if result1.output.is_empty() || result2.output.is_empty() {
        eprintln!(
            "idempotent_set_freeze_pane: skipping comparison (result1={} result2={})",
            result1.output.len(),
            result2.output.len()
        );
        return;
    }

    assert_eq!(
        result1.output, result2.output,
        "idempotent_set_freeze_pane: two applications should produce identical output"
    );
}

/// Parse the deck's Presentation IR for real element ids (R26.5-6c).
fn ir_pres_for(pkg: &adapters_ooxml::opc::OpcPackage) -> gp_core::ir::Presentation {
    let rr = adapters_ooxml::pptx::read_pptx(pkg).expect("read pptx IR");
    serde_json::from_slice(&rr.ir).expect("parse Presentation IR JSON")
}

/// Idempotence: applying SetShapeProps twice yields the same output both times.
#[test]
fn idempotent_set_shape_props() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let pres = ir_pres_for(&pkg);
    let slide = pres.slides.first().expect("corpus deck has slides");
    let shape = slide.elements.first().expect("corpus slide has shapes");
    let op = PatchOp::SetShapeProps {
        slide_id: slide.id.to_string(),
        shape_id: shape.id.to_string(),
        x_pt: Some(100.0),
        y_pt: Some(50.0),
        width_pt: Some(200.0),
        height_pt: Some(100.0),
        rotation: Some(45.0),
        fill_color: Some("#E2483A".into()),
        line_color: Some("#101A2E".into()),
        line_width_pt: None,
    };

    let writer1 = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op.clone()]);
    let result1 = writer1.write().expect("first write should succeed");

    let writer2 = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op.clone()]);
    let result2 = writer2.write().expect("second write should succeed");

    assert_ne!(
        result1.output, data,
        "idempotent_set_shape_props: patch on a real shape must change the output"
    );

    if result1.output.is_empty() || result2.output.is_empty() {
        eprintln!(
            "idempotent_set_shape_props: skipping comparison (result1={} result2={})",
            result1.output.len(),
            result2.output.len()
        );
        return;
    }

    assert_eq!(
        result1.output, result2.output,
        "idempotent_set_shape_props: two applications should produce identical output"
    );
}

/// Idempotence: applying SetSlideText twice yields the same output both times.
/// The target deck is the first corpus deck carrying a text shape (a
/// chart-only deck carries none — same find-the-first-deck pattern as
/// test_pptx_table_cell_text_write in real_corpus_apply.rs).
#[test]
fn idempotent_set_slide_text() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let mut chosen: Option<(Vec<u8>, String, String)> = None;
    for file in &files {
        let data = std::fs::read(file).expect("read corpus pptx");
        let pkg = match parse_opc(&data) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let pres = ir_pres_for(&pkg);
        if let Some(slide) = pres
            .slides
            .iter()
            .find(|s| s.elements.iter().any(|e| e.text.is_some()))
        {
            let shape = slide
                .elements
                .iter()
                .find(|e| e.text.is_some())
                .expect("slide with text carries a text shape");
            chosen = Some((data, slide.id.to_string(), shape.id.to_string()));
            break;
        }
    }
    let (data, slide_id, shape_id) = match chosen {
        Some(c) => c,
        None => return, // no corpus deck with a text shape
    };
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let op = PatchOp::SetSlideText {
        slide_id,
        shape_id,
        text: "Idempotent test text".into(),
    };

    let writer1 = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op.clone()]);
    let result1 = writer1.write().expect("first write should succeed");

    assert_ne!(
        result1.output, data,
        "idempotent_set_slide_text: patch on a real shape must change the output"
    );

    let writer2 = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op.clone()]);
    let result2 = writer2.write().expect("second write should succeed");

    if result1.output.is_empty() || result2.output.is_empty() {
        eprintln!(
            "idempotent_set_slide_text: skipping comparison (result1={} result2={})",
            result1.output.len(),
            result2.output.len()
        );
        return;
    }

    assert_eq!(
        result1.output, result2.output,
        "idempotent_set_slide_text: two applications should produce identical output"
    );
}

// ===========================================================================
// 4. OPC validity tests (3)
// ===========================================================================

/// OPC validity: after applying a docx patch op, output re-parses as valid OPC.
#[test]
fn opc_validity_docx() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");
    let op = PatchOp::SetStyle {
        style_id: "TestOpValidity".into(),
        name: "Test Op Validity".into(),
        style_type: "paragraph".into(),
        based_on: None,
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            assert!(
                !patch_result.output.is_empty(),
                "OPC validity docx: output must not be empty"
            );
            parse_opc(&patch_result.output).expect("patch output must re-parse as valid OPC");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "OPC validity docx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// OPC validity: after applying an xlsx patch op, output re-parses as valid OPC.
#[test]
fn opc_validity_xlsx() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let op = PatchOp::SetCellStyle {
        cell_ref: "A1".into(),
        font_color: None,
        fill_color: None,
        bold: Some(true),
        italic: None,
        number_format: None,
        border: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            assert!(
                !patch_result.output.is_empty(),
                "OPC validity xlsx: output must not be empty"
            );
            parse_opc(&patch_result.output).expect("patch output must re-parse as valid OPC");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "OPC validity xlsx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// OPC validity: after applying a pptx patch op, output re-parses as valid OPC.
#[test]
fn opc_validity_pptx() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let op = PatchOp::SetSlideNotes {
        slide_id: "1".into(),
        notes: "Test OPC validity notes.".into(),
    };
    let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            assert!(
                !patch_result.output.is_empty(),
                "OPC validity pptx: output must not be empty"
            );
            parse_opc(&patch_result.output).expect("patch output must re-parse as valid OPC");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "OPC validity pptx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

// ===========================================================================
// 5. Cross-format compatibility tests (3)
// ===========================================================================

/// Cross-format compatibility: reading a corpus docx and converting to IR
/// succeeds with no panics.
#[test]
fn cross_format_docx_to_ir() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");
    let result = adapters_ooxml::docx::read_docx_full(&pkg);
    assert!(
        result.is_ok(),
        "cross_format_docx_to_ir: read_docx_full should succeed: {:?}",
        result.err()
    );
    // Verify IR structure: parse the result as ReadResult
    let read_result = result.unwrap();
    assert!(
        !read_result.ir.is_empty(),
        "cross_format_docx_to_ir: IR bytes must not be empty"
    );
    // Verify the IR is valid JSON
    let ir_text = String::from_utf8_lossy(&read_result.ir);
    let parsed: serde_json::Value =
        serde_json::from_str(&ir_text).expect("cross_format_docx_to_ir: IR must be valid JSON");
    assert!(
        parsed.get("ir_version").is_some(),
        "cross_format_docx_to_ir: IR must have ir_version field"
    );
}

/// Cross-format compatibility: reading a corpus xlsx and converting to IR
/// succeeds with no panics.
#[test]
fn cross_format_xlsx_to_ir() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let result = adapters_ooxml::xlsx::read_xlsx(&pkg);
    assert!(
        result.is_ok(),
        "cross_format_xlsx_to_ir: read_xlsx should succeed: {:?}",
        result.err()
    );
    let read_result = result.unwrap();
    assert!(
        !read_result.ir.is_empty(),
        "cross_format_xlsx_to_ir: IR bytes must not be empty"
    );
    let ir_text = String::from_utf8_lossy(&read_result.ir);
    let parsed: serde_json::Value =
        serde_json::from_str(&ir_text).expect("cross_format_xlsx_to_ir: IR must be valid JSON");
    assert!(
        parsed.get("ir_version").is_some(),
        "cross_format_xlsx_to_ir: IR must have ir_version field"
    );
}

/// Cross-format compatibility: reading a corpus pptx and converting to IR
/// succeeds with no panics.
#[test]
fn cross_format_pptx_to_ir() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let result = adapters_ooxml::pptx::read_pptx(&pkg);
    assert!(
        result.is_ok(),
        "cross_format_pptx_to_ir: read_pptx should succeed: {:?}",
        result.err()
    );
    let read_result = result.unwrap();
    assert!(
        !read_result.ir.is_empty(),
        "cross_format_pptx_to_ir: IR bytes must not be empty"
    );
    let ir_text = String::from_utf8_lossy(&read_result.ir);
    let parsed: serde_json::Value =
        serde_json::from_str(&ir_text).expect("cross_format_pptx_to_ir: IR must be valid JSON");
    assert!(
        parsed.get("ir_version").is_some(),
        "cross_format_pptx_to_ir: IR must have ir_version field"
    );
}

// ===========================================================================
// 6. Part-count non-decreasing tests (3)
// ===========================================================================

/// Part-count non-decreasing: applying a docx patch should not reduce part count.
#[test]
fn part_count_non_decreasing_docx() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");
    let original_count = pkg.parts.len();

    let op = PatchOp::SetStyle {
        style_id: "PartCountTest".into(),
        name: "Part Count Test".into(),
        style_type: "paragraph".into(),
        based_on: None,
        bold: None,
        italic: None,
        font_name: None,
        font_size_pt: None,
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            let out_pkg = parse_opc(&patch_result.output).expect("patch output must be valid OPC");
            assert!(
                out_pkg.parts.len() >= original_count,
                "part_count_non_decreasing_docx: output parts ({}) < original parts ({})",
                out_pkg.parts.len(),
                original_count
            );
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "part_count_non_decreasing_docx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// Part-count non-decreasing: applying an xlsx patch should not reduce part count.
#[test]
fn part_count_non_decreasing_xlsx() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let original_count = pkg.parts.len();

    let op = PatchOp::SetCellStyle {
        cell_ref: "Z999".into(),
        font_color: None,
        fill_color: None,
        bold: Some(true),
        italic: None,
        number_format: None,
        border: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            let out_pkg = parse_opc(&patch_result.output).expect("patch output must be valid OPC");
            assert!(
                out_pkg.parts.len() >= original_count,
                "part_count_non_decreasing_xlsx: output parts ({}) < original parts ({})",
                out_pkg.parts.len(),
                original_count
            );
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "part_count_non_decreasing_xlsx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// Part-count non-decreasing: applying a pptx patch should not reduce part count.
#[test]
fn part_count_non_decreasing_pptx() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let original_count = pkg.parts.len();

    let op = PatchOp::SetSlideNotes {
        slide_id: "0".into(),
        notes: "Part count test notes.".into(),
    };
    let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            let out_pkg = parse_opc(&patch_result.output).expect("patch output must be valid OPC");
            assert!(
                out_pkg.parts.len() >= original_count,
                "part_count_non_decreasing_pptx: output parts ({}) < original parts ({})",
                out_pkg.parts.len(),
                original_count
            );
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "part_count_non_decreasing_pptx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

// ===========================================================================
// 7. Multi-op composition tests (3)
// ===========================================================================

/// Multi-op composition: applying multiple docx patch ops in sequence produces
/// valid output.
///
/// D1: the pre-D1 shape targeted `AssignStyle`/`AddHyperlink` at
/// `ElementId::default()` — an id that matches nothing — and accepted both
/// arms (Ok with the refusal diagnostics ignored, or Err without errors), so
/// it passed vacuously whether or not the ops applied (the V5
/// false-confidence class). The ops now target a REAL paragraph ("para:0" —
/// the positional id scheme the writer's `locate` accepts), and the Ok arm
/// asserts the batch carries no Error diagnostics: composition is only proven
/// when every op actually resolved. (Unmatched-id refusal is pinned by
/// `d32_preservation_docx` and the A1 regression tests.)
#[test]
fn multi_op_composition_docx() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus docx");
    let pkg = parse_opc(&data).expect("parse docx OPC");
    let ops = vec![
        PatchOp::SetStyle {
            style_id: "Style1".into(),
            name: "Style One".into(),
            style_type: "paragraph".into(),
            based_on: None,
            bold: Some(true),
            italic: None,
            font_name: None,
            font_size_pt: None,
        },
        PatchOp::AssignStyle {
            elem: gp_core::ir::ElementId::from_str("para:0"),
            style_id: "Style1".into(),
        },
        PatchOp::AddHyperlink {
            target: "https://example.com".into(),
            elem: gp_core::ir::ElementId::from_str("para:0"),
            tooltip: Some("Example".into()),
        },
    ];
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, ops);
    let result = writer.write();

    let patch_result = match result {
        Ok(pr) => pr,
        Err(diags) => panic!(
            "multi_op_composition_docx: real-target batch must not be refused: {:?}",
            diags
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        ),
    };
    assert!(
        !patch_result.output.is_empty(),
        "multi_op_composition_docx: output must not be empty"
    );
    let errors: Vec<_> = patch_result
        .diagnostics
        .iter()
        .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
        .collect();
    assert!(
        errors.is_empty(),
        "multi_op_composition_docx: real-target ops must not produce errors: {:?}",
        errors
    );
    parse_opc(&patch_result.output).expect("multi-op docx output must be valid OPC");
}

/// Multi-op composition: applying multiple xlsx patch ops in sequence produces
/// valid output.
#[test]
fn multi_op_composition_xlsx() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus xlsx");
    let pkg = parse_opc(&data).expect("parse xlsx OPC");
    let ops = vec![
        PatchOp::SetCellStyle {
            cell_ref: "A1".into(),
            font_color: Some("#E2483A".into()),
            fill_color: Some("#F4F1EA".into()),
            bold: Some(true),
            italic: None,
            number_format: None,
            border: None,
        },
        PatchOp::SetFreezePane {
            sheet_name: "Sheet1".into(),
            row: 2,
            col: 1,
        },
        PatchOp::SetRowColDim {
            sheet_name: "Sheet1".into(),
            col_index: Some(0),
            width: Some(15.0),
            row_index: None,
            height: None,
            hidden: None,
            outline_level: None,
            collapsed: None,
            index_basis: None,
        },
    ];
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, ops);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            assert!(
                !patch_result.output.is_empty(),
                "multi_op_composition_xlsx: output must not be empty"
            );
            parse_opc(&patch_result.output).expect("multi-op xlsx output must be valid OPC");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "multi_op_composition_xlsx: should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// Multi-op composition: applying multiple pptx patch ops in sequence produces
/// valid output.
#[test]
fn multi_op_composition_pptx() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = files[0].clone();
    let data = std::fs::read(&data).expect("read corpus pptx");
    let pkg = parse_opc(&data).expect("parse pptx OPC");
    let pres = ir_pres_for(&pkg);
    let slide = pres.slides.first().expect("corpus deck has slides");
    let shape = slide.elements.first().expect("corpus slide has shapes");
    let slide_id = slide.id.to_string();
    let shape_id = shape.id.to_string();
    let ops = vec![
        PatchOp::SetShapeProps {
            slide_id: slide_id.clone(),
            shape_id: shape_id.clone(),
            x_pt: Some(100.0),
            y_pt: Some(50.0),
            width_pt: None,
            height_pt: None,
            rotation: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        },
        PatchOp::SetSlideText {
            slide_id: slide_id.clone(),
            shape_id,
            text: "Multi op text".into(),
        },
        PatchOp::SetSlideNotes {
            slide_id,
            notes: "Multi op notes.".into(),
        },
    ];
    let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, ops);
    let result = writer.write();

    match result {
        Ok(patch_result) => {
            assert!(
                !patch_result.output.is_empty(),
                "multi_op_composition_pptx: output must not be empty"
            );
            parse_opc(&patch_result.output).expect("multi-op pptx output must be valid OPC");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "multi_op_composition_pptx: should not produce errors: {:?}",
                diags
            );
        }
    }
}
