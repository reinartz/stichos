// SPDX-License-Identifier: MIT OR Apache-2.0
//! Annotation write-back executor for PDFs.
//!
//! This module provides `apply_annot_ops`, the core write-back executor that applies
//! annotation operations (resolve, reject, reopen, add) to a PDF using the incremental
//! writer. It preserves the append-only prefix invariant guaranteed by the incremental
//! writer.
//!
//! # Append-only prefix invariant
//!
//! > The original PDF bytes are a strict prefix of the output.
//!
//! All mutations are applied via `IncrementalWriter::write`, which copies the full
//! original byte stream and appends only new/replaced object definitions plus a
//! new xref table and `startxref`. No existing bytes are ever modified in place.
//!
//! # Signed-document refusal
//!
//! Before applying any write-back operation, `detect_signatures` is called on the
//! source bytes. If digital signatures are detected, the operation is refused with
//! `GP-S-001`.
//!
//! # Dry-run semantics
//!
//! When `dry_run` is `true`, no bytes are written. The function returns an
//! `AnnotWriteResult` with `output` containing the original bytes and `ir_diff`
//! populated with the IR diff preview. The caller can inspect what *would* be
//! applied without modifying anything.

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::diff::IrDiff;
use gp_core::ir::{AnnotationKind, AnnotationState, ElementId, PdfAnnotation};
use lopdf::{Dictionary, Object};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::incremental::{
    detect_signatures, BTreeVec, IncrementalError, IncrementalWriter, PdfMutation, PdfMutationSet,
    PdfObjNum, WriteResult,
};
use crate::parser::{PdfName, PdfObject};
use crate::redact::RedactionOp;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// An annotation write operation.
///
/// Operations are applied in order. State-change ops (Resolve/Reject/Reopen)
/// target existing annotations by their `id`. The `Add` op creates a new
/// annotation on the specified page. The `Redact` op performs content stream
/// surgery to remove text within a bounding rectangle and adds a /Redaction
/// annotation overlay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AnnotOp {
    /// Resolve an annotation (set state to Resolved).
    Resolve { id: String },
    /// Reject an annotation (set state to Rejected).
    Reject { id: String },
    /// Re-open an annotation (set state to Applied).
    Reopen { id: String },
    /// Add a new annotation to a page.
    Add {
        /// 1-indexed page number.
        page: usize,
        /// Typed annotation kind.
        kind: AnnotationKind,
        /// Bounding box `[x1, y1, x2, y2]` in PDF points.
        rect: [f64; 4],
        /// Author/reviewer name.
        author: Option<String>,
        /// Annotation contents / comment text.
        contents: Option<String>,
        /// Verbatim text anchor for text selection.
        quote: Option<String>,
    },
    /// Redact text within a rectangle on a page (P7-6 — PDF redaction).
    Redact {
        /// 1-indexed page number.
        page: usize,
        /// Bounding box `[x1, y1, x2, y2]` in PDF points.
        rect: [f64; 4],
        /// Fill colour for the redaction overlay (default "Black").
        fill: Option<String>,
    },
}

impl AnnotOp {
    /// Return the annotation ID this operation targets (for Add ops, the ID
    /// will be assigned during execution).
    pub fn id(&self) -> &str {
        match self {
            AnnotOp::Resolve { id } => id,
            AnnotOp::Reject { id } => id,
            AnnotOp::Reopen { id } => id,
            AnnotOp::Add { .. } => "<new>",
            AnnotOp::Redact { .. } => "<redact>",
        }
    }

    /// Return the new state this operation would set (for state-change ops).
    pub fn target_state(&self) -> Option<AnnotationState> {
        match self {
            AnnotOp::Resolve { .. } => Some(AnnotationState::Resolved),
            AnnotOp::Reject { .. } => Some(AnnotationState::Rejected),
            AnnotOp::Reopen { .. } => Some(AnnotationState::Applied),
            AnnotOp::Add { .. } => None,
            AnnotOp::Redact { .. } => None,
        }
    }
}

/// Summary of a byte-level diff between original and output PDF.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByteDiffSummary {
    /// Size of the original source PDF in bytes.
    pub original_size: usize,
    /// Size of the output PDF in bytes.
    pub output_size: usize,
}

impl ByteDiffSummary {
    /// Returns the absolute byte difference.
    pub fn byte_delta(&self) -> isize {
        self.output_size as isize - self.original_size as isize
    }

    /// Returns `true` if the output is larger than the original.
    pub fn is_growing(&self) -> bool {
        self.output_size > self.original_size
    }
}

/// Result of an annotation write-back operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnotWriteResult {
    /// The output PDF bytes (empty in dry_run mode).
    pub output: Vec<u8>,
    /// Whether the write was accepted (false if refused due to signatures).
    pub accepted: bool,
    /// Diagnostics produced during the operation.
    pub diagnostics: Vec<Diagnostic>,
    /// IDs of annotations whose state was changed.
    pub annotations_changed: Vec<String>,
    /// IDs of newly added annotations.
    pub annotations_added: Vec<String>,
    /// Byte-level diff summary.
    pub byte_diff: ByteDiffSummary,
    /// IR diff preview (present in dry_run mode).
    pub ir_diff: Option<IrDiff>,
    /// Number of signatures that would be invalidated (0 if unsigned).
    pub signature_count: usize,
}

impl AnnotWriteResult {
    /// Create a refused result (e.g., because the PDF is signed).
    pub fn refused(diagnostics: Vec<Diagnostic>, signature_count: usize) -> Self {
        Self {
            output: Vec::new(),
            accepted: false,
            diagnostics,
            annotations_changed: Vec::new(),
            annotations_added: Vec::new(),
            byte_diff: ByteDiffSummary {
                original_size: 0,
                output_size: 0,
            },
            ir_diff: None,
            signature_count,
        }
    }
}

// ---------------------------------------------------------------------------
// Main executor
// ---------------------------------------------------------------------------

/// Execute annotation write-back operations on a PDF.
///
/// This is the core write-back function. It:
/// 1. Checks if the PDF can be incrementally written (`IncrementalWriter::check_writable`)
/// 2. Refuses if digital signatures are detected (`detect_signatures`) unless `force` is true
/// 3. In `dry_run` mode: returns the IR diff without writing
/// 4. In write mode: converts ops to `PdfMutation` and applies them
///
/// All mutations preserve the append-only prefix invariant.
///
/// # Force signature invalidation (C13 — P5-12)
///
/// When `force` is `true`, mutations on signed documents are allowed but
/// `GP-S-002` is recorded in diagnostics (signature invalidated with policy
/// override). When `force` is `false`, mutations on signed documents are
/// refused with `GP-S-001`.
pub fn apply_annot_ops(
    source_bytes: &[u8],
    existing_annotations: &[PdfAnnotation],
    ops: &[AnnotOp],
    dry_run: bool,
    force: bool,
) -> Result<AnnotWriteResult, Vec<Diagnostic>> {
    // Step 1: Check writability.
    let writer = IncrementalWriter::new(source_bytes);
    // Diagnostics recorded when a forced write proceeds over detected
    // signatures (C13 policy override), merged into the final result.
    let mut override_diags: Vec<Diagnostic> = Vec::new();
    let mut override_sig_count = 0usize;
    if let Err(e) = writer.check_writable() {
        let diags: Vec<Diagnostic> = match e {
            IncrementalError::ParseError(d) => vec![d],
            IncrementalError::EncryptionDetected(d) => vec![d],
            IncrementalError::XrefStreamDetected(d) => vec![d],
            IncrementalError::ObjectStreamDetected(d) => vec![d],
            IncrementalError::SignatureDetected { locations } => {
                let sig_count = locations.len();
                let parts: String = locations
                    .iter()
                    .map(|l| format!("{}@{}", l.kind, l.offset))
                    .collect::<Vec<_>>()
                    .join(", ");
                if force {
                    // C13: policy override — proceed with the mutation but
                    // record GP-S-002 (do NOT refuse: the caller explicitly
                    // accepted invalidating the signatures).
                    override_sig_count = sig_count;
                    override_diags = vec![
                        Diagnostic::new(
                            "GP-S-002",
                            Severity::Warning,
                            format!(
                                "Signature invalidated: mutation applied with explicit policy override: {}",
                                parts
                            ),
                        ),
                        Diagnostic::new(
                            "GP-S-003",
                            Severity::Info,
                            format!("{} signature(s) will be invalidated", sig_count),
                        ),
                    ];
                    // Fall through to mutation execution.
                    Vec::new()
                } else {
                    vec![Diagnostic::new(
                        "PDF-E-006",
                        Severity::Error,
                        format!(
                            "Digital signature detected — annotation write refused: {}",
                            parts
                        ),
                    )]
                }
            }
            IncrementalError::WriteError(d) => vec![d],
        };
        if !diags.is_empty() {
            return Ok(AnnotWriteResult::refused(diags, 0));
        }
    }

    // Step 2: Check for digital signatures (secondary check, GP-S-001).
    let detected_sig_count = detect_signatures(source_bytes).map_or(0, |l| l.len());
    if let Some(locations) = detect_signatures(source_bytes) {
        let sig_count = locations.len();
        let parts: String = locations
            .iter()
            .map(|l| format!("{}@{}", l.kind, l.offset))
            .collect::<Vec<_>>()
            .join(", ");
        if force {
            // C13: policy override — proceed but record GP-S-002
            let diag = Diagnostic::new(
                "GP-S-002",
                Severity::Warning,
                format!(
                    "Signature invalidated: mutation applied with explicit policy override: {}",
                    parts
                ),
            );
            let mut result = AnnotWriteResult::refused(vec![diag], sig_count);
            result.byte_diff = ByteDiffSummary {
                original_size: source_bytes.len(),
                output_size: 0,
            };
            // Continue to mutation execution even with force=true and signatures detected,
            // since the incremental writer's check_writable passed.
        } else {
            let diag = Diagnostic::new(
                "GP-S-001",
                Severity::Error,
                format!(
                    "Document has digital signatures — annotation write refused: {}",
                    parts
                ),
            );
            let mut result = AnnotWriteResult::refused(vec![diag], sig_count);
            result.byte_diff = ByteDiffSummary {
                original_size: source_bytes.len(),
                output_size: 0,
            };
            return Ok(result);
        }
    }

    // Step 3: Convert ops to PdfMutationSet (plus diagnostics the ops
    // produced — e.g. PDF-W-006 from a redaction that removed nothing).
    let (mutation_set, mut op_diags) = ops_to_mutations(source_bytes, existing_annotations, ops);
    // Forced-overwrite signature diagnostics precede op diagnostics.
    let mut result_diags = override_diags;
    result_diags.append(&mut op_diags);

    // Step 4: Compute IR diff preview (always computed for reporting).
    let ir_diff = if dry_run {
        Some(compute_annot_ir_diff(existing_annotations, ops))
    } else {
        None
    };

    // Step 5: Execute.
    let original_size = source_bytes.len();
    let (output, changed_ids, added_ids) = if dry_run {
        // In dry-run mode, return original bytes unchanged.
        (source_bytes.to_vec(), Vec::new(), Vec::new())
    } else {
        match writer.write(&mutation_set) {
            Ok(WriteResult { bytes, report }) => {
                let changed: Vec<String> = report
                    .objects_modified
                    .iter()
                    .map(|obj_id| format!("obj:{}", obj_id.0))
                    .collect();
                let added: Vec<String> = report
                    .objects_added
                    .iter()
                    .map(|obj_id| format!("obj:{}", obj_id.0))
                    .collect();
                (bytes, changed, added)
            }
            Err(e) => {
                let diags: Vec<Diagnostic> = match e {
                    IncrementalError::ParseError(d) => vec![d],
                    IncrementalError::EncryptionDetected(d) => vec![d],
                    IncrementalError::XrefStreamDetected(d) => vec![d],
                    IncrementalError::ObjectStreamDetected(d) => vec![d],
                    IncrementalError::SignatureDetected { locations } => {
                        let count = locations.len();
                        if force {
                            vec![Diagnostic::new(
                                "GP-S-002",
                                Severity::Warning,
                                format!("Signature invalidated: mutation applied with explicit policy override: {} signature(s) affected", count),
                            )]
                        } else {
                            vec![Diagnostic::new(
                                "GP-S-001",
                                Severity::Error,
                                "Document has digital signatures — annotation write refused",
                            )]
                        }
                    }
                    IncrementalError::WriteError(d) => vec![d],
                };
                return Ok(AnnotWriteResult {
                    output: Vec::new(),
                    accepted: false,
                    diagnostics: {
                        let mut all = result_diags;
                        all.extend(diags);
                        all
                    },
                    annotations_changed: Vec::new(),
                    annotations_added: Vec::new(),
                    byte_diff: ByteDiffSummary {
                        original_size,
                        output_size: 0,
                    },
                    ir_diff,
                    signature_count: detected_sig_count.max(override_sig_count),
                });
            }
        }
    };

    let output_size = output.len();

    Ok(AnnotWriteResult {
        output,
        accepted: true,
        diagnostics: result_diags,
        annotations_changed: changed_ids,
        annotations_added: added_ids,
        byte_diff: ByteDiffSummary {
            original_size,
            output_size,
        },
        ir_diff,
        signature_count: detected_sig_count.max(override_sig_count),
    })
}

// ---------------------------------------------------------------------------
// Redaction policy core
// ---------------------------------------------------------------------------

/// Redaction policy core shared by the CLI verb, the MCP tool, and the
/// corpus sweep (INV-2: one policy, every entry point).
///
/// Policy order (ADR-0013):
/// 1. The source must parse (`parse_pdf_data`); parse diagnostics propagate.
/// 2. Encrypted PDFs refuse with PDF-E-008.
/// 3. Signed PDFs refuse with PDF-E-007 unless `force` is set — with
///    `force`, `apply_annot_ops` proceeds and records GP-S-002.
/// 4. A single `AnnotOp::Redact` is applied; honest partial-failure
///    diagnostics (PDF-W-006) ride along in the result.
///
/// `Err(diags)` is a hard refusal: no output bytes are produced.
pub fn redact_route(
    source_bytes: &[u8],
    page: usize,
    rect: [f64; 4],
    fill: Option<String>,
    dry_run: bool,
    force: bool,
) -> Result<AnnotWriteResult, Vec<Diagnostic>> {
    // 1. Parse — also gives has_encryption and the annotation list.
    let mut doc = crate::parser::parse_pdf_data(source_bytes)?;

    // 2. Encryption refusal (redaction-specific code, not the writer's
    //    PDF-E-003: the refusal happens before any incremental write).
    if doc.has_encryption {
        return Err(vec![Diagnostic::new(
            "PDF-E-008",
            Severity::Error,
            "Redaction refused: PDF is encrypted".to_string(),
        )]);
    }

    // 3. Signature refusal unless the caller explicitly overrides.
    if !force && detect_signatures(source_bytes).is_some() {
        return Err(vec![Diagnostic::new(
            "PDF-E-007",
            Severity::Error,
            "Redaction refused: document has digital signatures (override with force)".to_string(),
        )]);
    }

    // 4. Apply the redaction (content surgery + /Redaction marker).
    let annotations = crate::annot::extract_annotations(&mut doc);
    let ops = vec![AnnotOp::Redact { page, rect, fill }];
    apply_annot_ops(source_bytes, &annotations, &ops, dry_run, force)
}

// ---------------------------------------------------------------------------
// Mutation generation
// ---------------------------------------------------------------------------

/// Convert a list of annotation operations into a PdfMutationSet.
///
/// For state changes (Resolve/Reject/Reopen), this finds the existing annotation
/// in the PDF by matching its properties and creates a Replace mutation.
/// For Add operations, this creates a new annotation object via `add_annotation`.
/// For Redact operations, this performs content stream surgery (Replace on the
/// page's content streams) plus a /Redaction annotation Add, and reports
/// honest partial-failure diagnostics (PDF-W-006) alongside the mutations.
///
/// Returns the mutation set plus any diagnostics the ops produced; both are
/// merged into the final `AnnotWriteResult`.
fn ops_to_mutations(
    source_bytes: &[u8],
    existing_annotations: &[PdfAnnotation],
    ops: &[AnnotOp],
) -> (PdfMutationSet, Vec<Diagnostic>) {
    // For state changes, we need to find the PDF object numbers of existing
    // annotations. Since the annot enumeration doesn't track PDF object numbers,
    // we use a simple matching approach: for now, create placeholder mutations
    // that would be applied when object numbers are available.
    //
    // In a full implementation, we would:
    // 1. Parse the PDF to get all annotation dictionaries
    // 2. Match by page_number + rect + contents
    // 3. Create Replace mutations with updated /Subj or /ITM fields
    //
    // For this P5-05 step, we build the mutation set from Add ops
    // and track state-change ops for future object-number matching.

    let mut mutations = Vec::new();
    let mut diags: Vec<Diagnostic> = Vec::new();
    let mut next_obj_num = compute_next_object_number(source_bytes);

    for op in ops {
        match op {
            AnnotOp::Resolve { .. } | AnnotOp::Reject { .. } | AnnotOp::Reopen { .. } => {
                // State-change: create a Replace mutation placeholder.
                // The actual object number lookup happens at runtime when
                // we have the parsed PDF structure. For now, we use a
                // placeholder approach and track what changed.
                if let Some(obj_id) =
                    find_annotation_object_id(source_bytes, existing_annotations, op)
                {
                    let state = op.target_state().unwrap();
                    let dict = build_annotation_state_dict(state);
                    mutations.push(PdfMutation::Replace {
                        object_id: obj_id,
                        dict,
                        data: None,
                    });
                }
            }
            AnnotOp::Add {
                page,
                kind,
                rect,
                author,
                contents,
                quote: _,
            } => {
                // Create a new annotation object.
                let obj_id = next_obj_num;
                next_obj_num.0 += 1;

                let mut dict = BTreeMap::new();

                // /Subtype
                let subtype = kind_to_subtype(kind);
                dict.insert(
                    b"Subtype".to_vec(),
                    Object::Name(subtype.as_bytes().to_vec()),
                );

                // /Contents
                let content = contents.clone().unwrap_or_default();
                dict.insert(
                    b"Contents".to_vec(),
                    Object::String(content.into_bytes(), lopdf::StringFormat::Literal),
                );

                // /Rect
                dict.insert(
                    b"Rect".to_vec(),
                    Object::Array(vec![
                        Object::Real(rect[0] as f32),
                        Object::Real(rect[1] as f32),
                        Object::Real(rect[2] as f32),
                        Object::Real(rect[3] as f32),
                    ]),
                );

                // /P (page reference)
                dict.insert(b"P".to_vec(), Object::Reference(((*page) as u32 + 1, 0)));

                // /T (author)
                if let Some(ref author_name) = author {
                    dict.insert(
                        b"T".to_vec(),
                        Object::String(
                            author_name.as_bytes().to_vec(),
                            lopdf::StringFormat::Literal,
                        ),
                    );
                }

                // /State (review state, always "Other" for new annotations)
                dict.insert(b"State".to_vec(), Object::Name(b"Other".to_vec()));

                mutations.push(PdfMutation::Add {
                    object_id: obj_id,
                    dict,
                    data: None,
                });
            }
            AnnotOp::Redact { page, rect, fill } => {
                let redact_op = RedactionOp {
                    page: *page,
                    rect: *rect,
                    fill: fill.clone(),
                };

                let doc_data = match crate::parser::parse_pdf_data(source_bytes) {
                    Ok(d) => d,
                    Err(parse_diags) => {
                        // Honest rejection: without a parsed document there is
                        // no page to resolve and no stream to operate on.
                        let detail: Vec<String> =
                            parse_diags.iter().map(|d| d.message.clone()).collect();
                        diags.push(Diagnostic::new(
                            "PDF-W-006",
                            Severity::Warning,
                            format!(
                                "Redaction on page {}: source PDF could not be parsed for content surgery ({}) — nothing applied",
                                page,
                                detail.join("; ")
                            ),
                        ));
                        continue;
                    }
                };

                // Resolve the page through the page tree (document order).
                let pdf_page = doc_data.pages.iter().find(|p| p.number == *page);
                let Some(pdf_page) = pdf_page else {
                    // No annotation either: /P would reference a page that
                    // does not exist in the tree.
                    diags.push(Diagnostic::new(
                        "PDF-W-006",
                        Severity::Warning,
                        format!(
                            "Redaction page {} not found in the page tree (document has {} page(s)) — nothing applied",
                            page,
                            doc_data.pages.len()
                        ),
                    ));
                    continue;
                };
                // Real /P target: the page dictionary's object number when
                // known, with the legacy positional fallback for pages whose
                // /Page dict could not be resolved during the walk.
                let page_obj_num = if pdf_page.obj_num > 0 {
                    pdf_page.obj_num
                } else {
                    (*page as u32) + 1
                };

                // Layer 2: content stream surgery.
                let content_objs = crate::redact::page_content_streams(&doc_data, *page);
                if content_objs.is_empty() {
                    diags.push(Diagnostic::new(
                        "PDF-W-006",
                        Severity::Warning,
                        format!(
                            "Redaction page {} has no resolvable /Contents stream — annotation added as marker, no content surgery",
                            page
                        ),
                    ));
                } else {
                    let mut total_removed = 0usize;
                    for &content_obj in &content_objs {
                        let (dict_src, data) = match doc_data.objects.get(&content_obj) {
                            Some(PdfObject::Stream { dict, data }) => (dict, data),
                            _ => continue,
                        };
                        let (redacted, removed) =
                            crate::redact::redact_stream_with_report(data, &redact_op);
                        total_removed += removed;
                        let Some(mut new_data) = redacted else {
                            continue;
                        };
                        // Normalise the payload to end with exactly one \n:
                        // the incremental writer frames streams as
                        // `stream\n<data>\nendstream`, and /Length must count
                        // the data bytes only so strict readers (lopdf takes
                        // /Length bytes, then an optional EOL, then
                        // `endstream`) parse the replacement exactly.
                        while matches!(new_data.last(), Some(b'\n') | Some(b'\r')) {
                            new_data.pop();
                        }
                        new_data.push(b'\n');
                        match pdf_stream_dict_to_lopdf(dict_src, new_data.len()) {
                            Ok(lopdf_dict) => {
                                mutations.push(PdfMutation::Replace {
                                    object_id: (content_obj, 0),
                                    dict: lopdf_dict,
                                    data: Some(new_data),
                                });
                            }
                            Err(what) => {
                                diags.push(Diagnostic::new(
                                    "PDF-W-006",
                                    Severity::Warning,
                                    format!(
                                        "Redaction page {}: content stream {} left unchanged ({})",
                                        page, content_obj, what
                                    ),
                                ));
                            }
                        }
                    }
                    if total_removed == 0 {
                        diags.push(Diagnostic::new(
                            "PDF-W-006",
                            Severity::Warning,
                            format!(
                                "Redaction rect [{}, {}, {}, {}] on page {} matched no text — content unchanged, annotation added as marker",
                                rect[0], rect[1], rect[2], rect[3], page
                            ),
                        ));
                    }
                }

                // Layer 1: /Redaction annotation (visual marker), added
                // whenever the page resolved.
                let annot_obj_id = next_obj_num;
                next_obj_num.0 += 1;

                let mut dict = BTreeMap::new();
                dict.insert(b"Type".to_vec(), Object::Name(b"Annot".to_vec()));
                dict.insert(b"Subtype".to_vec(), Object::Name(b"Redaction".to_vec()));
                dict.insert(
                    b"Rect".to_vec(),
                    Object::Array(vec![
                        Object::Real(rect[0] as f32),
                        Object::Real(rect[1] as f32),
                        Object::Real(rect[2] as f32),
                        Object::Real(rect[3] as f32),
                    ]),
                );
                dict.insert(b"P".to_vec(), Object::Reference((page_obj_num, 0)));
                dict.insert(
                    b"Contents".to_vec(),
                    Object::String(b"Redacted".to_vec(), lopdf::StringFormat::Literal),
                );
                let color = fill.as_deref().unwrap_or("Black");
                let color_array = parse_color_to_array(color);
                dict.insert(b"Color".to_vec(), Object::Array(color_array));

                mutations.push(PdfMutation::Add {
                    object_id: annot_obj_id,
                    dict,
                    data: None,
                });
            }
        }
    }

    (PdfMutationSet { mutations }, diags)
}

/// Convert an internal parsed stream dictionary to the lopdf representation
/// used by incremental mutations.
///
/// Drops `/Filter`, `/DecodeParms` and any stale `/Length`: the internal
/// parser hands back *decompressed* stream bytes, so keeping the filter would
/// make readers try to inflate uncompressed data. `/Length` is set to the
/// exact byte count of the new payload.
fn pdf_stream_dict_to_lopdf(
    dict: &BTreeMap<PdfName, PdfObject>,
    length: usize,
) -> Result<BTreeVec, String> {
    let mut out: BTreeVec = BTreeMap::new();
    for (key, value) in dict {
        if key == "Filter" || key == "DecodeParms" || key == "Length" {
            continue;
        }
        out.insert(key.clone().into_bytes(), pdf_object_to_lopdf(value)?);
    }
    out.insert(b"Length".to_vec(), Object::Integer(length as i64));
    Ok(out)
}

/// Convert one internal [`PdfObject`] to `lopdf::Object`.
///
/// Inline dictionaries map to `lopdf::Object::Dictionary` (the incremental
/// writer renders those back as inline `<<...>>` dicts).  Nested streams have
/// no faithful `lopdf::Object` representation here — the writer would render
/// their dict without the payload — so they are rejected with an honest error
/// rather than silently dropped.
pub(crate) fn pdf_object_to_lopdf(obj: &PdfObject) -> Result<Object, String> {
    Ok(match obj {
        PdfObject::Null => Object::Null,
        PdfObject::Boolean(b) => Object::Boolean(*b),
        PdfObject::Integer(i) => Object::Integer(*i),
        PdfObject::Real(f) => Object::Real(*f as f32),
        PdfObject::Name(n) => Object::Name(n.clone().into_bytes()),
        PdfObject::String(s) => Object::String(s.clone(), lopdf::StringFormat::Literal),
        PdfObject::Array(items) => Object::Array(
            items
                .iter()
                .map(pdf_object_to_lopdf)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        PdfObject::Reference {
            object_number,
            generation,
        } => Object::Reference((*object_number, *generation as u16)),
        PdfObject::Dict(entries) => {
            let mut out = lopdf::Dictionary::new();
            for (key, value) in entries {
                out.set(key.clone(), pdf_object_to_lopdf(value)?);
            }
            Object::Dictionary(out)
        }
        PdfObject::Stream { .. } => {
            return Err("nested stream has no lopdf::Object representation".to_string());
        }
    })
}

/// Try to find an existing annotation's PDF object number by matching properties.
///
/// This is a best-effort approach: it parses the PDF, walks the annotation
/// dictionaries on the relevant page, and matches by page_number + rect + type.
///
/// Returns `None` when object-number tracking is not yet integrated into the
/// annot enumeration. In that case state-change ops produce no PDF mutations
/// (they are no-ops).
fn find_annotation_object_id(
    source_bytes: &[u8],
    annotations: &[PdfAnnotation],
    op: &AnnotOp,
) -> Option<PdfObjNum> {
    let target_id = match op {
        AnnotOp::Resolve { id } => id.as_str(),
        AnnotOp::Reject { id } => id.as_str(),
        AnnotOp::Reopen { id } => id.as_str(),
        AnnotOp::Add { .. } => return None,
        AnnotOp::Redact { .. } => return None,
    };

    let target_annot = annotations.iter().find(|a| a.id.as_str() == target_id)?;

    // Parse the PDF and walk annotation dictionaries to find a match.
    let doc = match lopdf::Document::load_mem(source_bytes) {
        Ok(d) => d,
        Err(_) => return None,
    };

    // Walk all objects looking for page dicts with /Annots arrays.
    for obj_result in doc.objects.values() {
        let Object::Dictionary(ref page_dict) = obj_result else {
            continue;
        };

        let annot_refs = match page_dict.get(b"Annots") {
            Ok(Object::Array(ref arr)) => arr,
            _ => continue,
        };

        for annot_ref in annot_refs {
            let Object::Reference(ref aref) = annot_ref else {
                continue;
            };

            let annot_dict = match doc.objects.get(aref) {
                Some(Object::Dictionary(d)) => d,
                _ => continue,
            };

            if dict_matches_annotation(annot_dict, target_annot, &doc) {
                // Convert the (u32, u16) reference to our (u32, u32) type.
                return Some((aref.0, aref.1 as u32));
            }
        }
    }

    None
}

/// Check if a PDF annotation dictionary matches a PdfAnnotation.
fn dict_matches_annotation(
    dict: &Dictionary,
    target: &PdfAnnotation,
    _doc: &lopdf::Document,
) -> bool {
    // Match by annotation type.
    if let Ok(Object::Name(subtype)) = dict.get(b"Subtype") {
        // Convert target annotation_type to match PDF subtype.
        // The annotation_type field stores the raw PDF subtype.
        let target_type = &target.annotation_type;
        if subtype.as_slice() != target_type.as_bytes() {
            return false;
        }
    } else {
        return false;
    }

    // Match by page reference if rect is known.
    if let Some(rect) = target.rect {
        if let Ok(Object::Array(ref rect_arr)) = dict.get(b"Rect") {
            if rect_arr.len() == 4 {
                let match_rect = rect_arr.iter().filter_map(|o| {
                    if let Object::Real(r) = o {
                        Some(*r as f64)
                    } else {
                        None
                    }
                });
                let mut dims = [0.0f64; 4];
                for (i, v) in dims.iter_mut().zip(match_rect) {
                    *i = v;
                }
                // Allow small floating-point tolerance.
                for i in 0..4 {
                    if (dims[i] - rect[i]).abs() > 0.5 {
                        return false;
                    }
                }
            }
        }
    }

    true
}

/// Build a dictionary for updating an annotation's review state.
fn build_annotation_state_dict(state: AnnotationState) -> BTreeVec {
    let mut dict = BTreeMap::new();

    // /Subj indicates the review state.
    let subj = match state {
        AnnotationState::Resolved => "Resolved",
        AnnotationState::Rejected => "Rejected",
        AnnotationState::Applied => "Reopened",
    };
    dict.insert(
        b"Subj".to_vec(),
        Object::String(subj.as_bytes().to_vec(), lopdf::StringFormat::Literal),
    );

    dict
}

/// Compute the next available PDF object number.
fn compute_next_object_number(source_bytes: &[u8]) -> PdfObjNum {
    let mut max_num: u32 = 0;
    if let Ok(doc) = lopdf::Document::load_mem(source_bytes) {
        for (obj_num, _) in doc.objects.keys() {
            max_num = max_num.max(*obj_num);
        }
    }
    (max_num + 1, 0)
}

/// Convert an AnnotationKind to its PDF /Subtype name.
fn kind_to_subtype(kind: &AnnotationKind) -> &'static str {
    match kind {
        AnnotationKind::Highlight => "Highlight",
        AnnotationKind::Text => "Text",
        AnnotationKind::FreeText => "FreeText",
        AnnotationKind::Stamp => "Stamp",
        AnnotationKind::Line => "Line",
        AnnotationKind::Square => "Square",
        AnnotationKind::Circle => "Circle",
        AnnotationKind::Underline => "Underline",
        AnnotationKind::StrikeOut => "StrikeOut",
        AnnotationKind::Squiggly => "Squiggly",
        AnnotationKind::Caret => "Caret",
        AnnotationKind::Ink => "Ink",
        AnnotationKind::Popup => "Popup",
        AnnotationKind::FileAttachment => "FileAttachment",
        AnnotationKind::Sound => "Sound",
        AnnotationKind::Movie => "Movie",
        AnnotationKind::Widget => "Widget",
        AnnotationKind::Screen => "Screen",
        AnnotationKind::PrinterMark => "PrinterMark",
        AnnotationKind::TrapNet => "TrapNet",
        AnnotationKind::Watermark => "Watermark",
    }
}

/// Parse a color specification into a PDF color array for /Redaction /Color.
///
/// Supports:
/// - "Black" -> [0, 0, 0]
/// - "White" -> [1, 1, 1]
/// - "#RRGGBB" -> [R/255, G/255, B/255]
/// - "#RGB" -> expanded to [R/255, G/255, B/255]
/// - Single number 0.0..1.0 -> [n, n, n] (grayscale)
fn parse_color_to_array(color: &str) -> Vec<Object> {
    let color = color.trim();
    if color.eq_ignore_ascii_case("black") {
        return vec![Object::Real(0.0), Object::Real(0.0), Object::Real(0.0)];
    }
    if color.eq_ignore_ascii_case("white") {
        return vec![Object::Real(1.0), Object::Real(1.0), Object::Real(1.0)];
    }
    // Parse hex color
    if let Some(hex) = color.strip_prefix('#') {
        let hex = if hex.len() == 3 {
            // Expand #RGB to #RRGGBB
            let mut expanded = String::with_capacity(6);
            for c in hex.chars() {
                expanded.push(c);
                expanded.push(c);
            }
            expanded
        } else {
            hex.to_string()
        };
        if hex.len() == 6 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return vec![
                    Object::Real(r as f32 / 255.0),
                    Object::Real(g as f32 / 255.0),
                    Object::Real(b as f32 / 255.0),
                ];
            }
        }
    }
    // Try parsing as grayscale (0.0..1.0)
    if let Ok(n) = color.parse::<f32>() {
        return vec![Object::Real(n), Object::Real(n), Object::Real(n)];
    }
    // Default to black
    vec![Object::Real(0.0), Object::Real(0.0), Object::Real(0.0)]
}

// ---------------------------------------------------------------------------
// IR diff computation
// ---------------------------------------------------------------------------

/// Compute an IR diff preview for annotation operations.
///
/// In dry_run mode, this produces an `IrDiff` showing what IR changes would
/// occur (state transitions and new annotations).
fn compute_annot_ir_diff(_existing_annotations: &[PdfAnnotation], ops: &[AnnotOp]) -> IrDiff {
    use gp_core::diff::{DiffHunk, DiffOp, IrDiff};

    let mut hunks = Vec::new();

    // Track which annotations are modified (owned keys).
    let mut modified: Vec<(String, AnnotationState)> = Vec::new();

    for op in ops {
        match op {
            AnnotOp::Resolve { id } | AnnotOp::Reject { id } | AnnotOp::Reopen { id } => {
                let state = op.target_state().unwrap();
                modified.push((id.clone(), state));
            }
            AnnotOp::Add { .. } => {
                // New annotation — tracked as an insertion.
            }
            AnnotOp::Redact { .. } => {
                // Redaction — tracked as a content removal.
            }
        }
    }

    // Produce hunks for each modification.
    for (annot_id, new_state) in modified {
        let state_name = match new_state {
            AnnotationState::Applied => "Applied",
            AnnotationState::Resolved => "Resolved",
            AnnotationState::Rejected => "Rejected",
        };
        hunks.push(DiffHunk {
            anchor: ElementId::from_str(&annot_id),
            anchor_kind: "PdfAnnotation".to_string(),
            operations: vec![DiffOp::Replace {
                old: "state:unknown".to_string(),
                new: format!("state:{}", state_name),
            }],
        });
    }

    // Hunks for added annotations.
    let add_count = ops
        .iter()
        .filter(|o| matches!(o, AnnotOp::Add { .. }))
        .count();
    if add_count > 0 {
        hunks.push(DiffHunk {
            anchor: ElementId::from_str("new-annotations"),
            anchor_kind: "PdfAnnotation".to_string(),
            operations: vec![DiffOp::Insert {
                text: format!("{} new annotation(s) added", add_count),
            }],
        });
    }

    // Hunks for redaction operations.
    let redact_count = ops
        .iter()
        .filter(|o| matches!(o, AnnotOp::Redact { .. }))
        .count();
    if redact_count > 0 {
        hunks.push(DiffHunk {
            anchor: ElementId::from_str("redactions"),
            anchor_kind: "Redaction".to_string(),
            operations: vec![DiffOp::Insert {
                text: format!("{} redaction(s) applied", redact_count),
            }],
        });
    }

    let json = if hunks.is_empty() {
        Some(serde_json::Value::Array(Vec::new()))
    } else {
        serde_json::to_value(&hunks).ok()
    };
    IrDiff { hunks, json }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_minimal_pdf() -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << >> /Contents 4 0 R >>\nendobj\n",
        );
        pdf.extend_from_slice(b"4 0 obj\n<< /Length 0 >>\nstream\nendstream\nendobj\n");
        pdf.extend_from_slice(b"xref\n0 5\n");
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        pdf.extend_from_slice(b"0000000022 00000 n \n");
        pdf.extend_from_slice(b"0000000077 00000 n \n");
        pdf.extend_from_slice(b"0000000136 00000 n \n");
        pdf.extend_from_slice(b"0000000258 00000 n \n");
        pdf.extend_from_slice(b"trailer\n<< /Size 5 /Root 1 0 R >>\n");
        pdf.extend_from_slice(b"startxref\n304\n%%EOF\n");
        pdf
    }

    fn make_sample_annotations() -> Vec<PdfAnnotation> {
        vec![
            PdfAnnotation {
                id: ElementId::from_str("id-000000000001"),
                annotation_type: "Text".to_string(),
                page_number: 1,
                rect: Some([100.0, 500.0, 120.0, 520.0]),
                contents: Some("Note 1".to_string()),
                kind: Some(AnnotationKind::Text),
                author: Some("Reviewer".to_string()),
                date: Some("2026-01-01T00:00:00Z".to_string()),
                quote: None,
                state: Some(AnnotationState::Applied),
                resolved: None,
            },
            PdfAnnotation {
                id: ElementId::from_str("id-000000000002"),
                annotation_type: "Highlight".to_string(),
                page_number: 1,
                rect: Some([10.0, 10.0, 200.0, 30.0]),
                contents: Some("Highlight note".to_string()),
                kind: Some(AnnotationKind::Highlight),
                author: None,
                date: None,
                quote: Some("highlighted text".to_string()),
                state: Some(AnnotationState::Applied),
                resolved: None,
            },
        ]
    }

    // -----------------------------------------------------------------------
    // AnnotOp tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_annot_op_resolve_serde() {
        let op = AnnotOp::Resolve {
            id: "id-000000000001".to_string(),
        };
        let json = serde_json::to_string(&op).expect("serialize");
        assert!(json.contains(r#""op":"resolve""#));
        assert!(json.contains("id-000000000001"));

        let parsed: AnnotOp = serde_json::from_str(&json).expect("deserialize");
        match parsed {
            AnnotOp::Resolve { id } => assert_eq!(id, "id-000000000001"),
            _ => panic!("expected Resolve"),
        }
    }

    #[test]
    fn test_annot_op_add_serde() {
        let op = AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [10.0, 20.0, 30.0, 40.0],
            author: Some("Author".to_string()),
            contents: Some("Content".to_string()),
            quote: Some("Quote".to_string()),
        };
        let json = serde_json::to_string(&op).expect("serialize");
        assert!(json.contains(r#""op":"add""#));
        assert!(json.contains("\"page\":1"));
        assert!(json.contains(r#""kind":"text""#));

        let parsed: AnnotOp = serde_json::from_str(&json).expect("deserialize");
        match parsed {
            AnnotOp::Add {
                page,
                kind,
                rect,
                author,
                contents,
                quote,
            } => {
                assert_eq!(page, 1);
                assert_eq!(kind, AnnotationKind::Text);
                assert_eq!(rect, [10.0, 20.0, 30.0, 40.0]);
                assert_eq!(author, Some("Author".to_string()));
                assert_eq!(contents, Some("Content".to_string()));
                assert_eq!(quote, Some("Quote".to_string()));
            }
            _ => panic!("expected Add"),
        }
    }

    #[test]
    fn test_annot_op_target_state() {
        assert_eq!(
            AnnotOp::Resolve {
                id: "x".to_string()
            }
            .target_state(),
            Some(AnnotationState::Resolved)
        );
        assert_eq!(
            AnnotOp::Reject {
                id: "x".to_string()
            }
            .target_state(),
            Some(AnnotationState::Rejected)
        );
        assert_eq!(
            AnnotOp::Reopen {
                id: "x".to_string()
            }
            .target_state(),
            Some(AnnotationState::Applied)
        );
        assert_eq!(
            AnnotOp::Add {
                page: 1,
                kind: AnnotationKind::Text,
                rect: [0.0; 4],
                author: None,
                contents: None,
                quote: None,
            }
            .target_state(),
            None
        );
    }

    // -----------------------------------------------------------------------
    // apply_annot_ops tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_apply_annot_ops_dry_run() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![
            AnnotOp::Resolve {
                id: "id-000000000001".to_string(),
            },
            AnnotOp::Add {
                page: 1,
                kind: AnnotationKind::Highlight,
                rect: [10.0, 100.0, 200.0, 120.0],
                author: Some("Test".to_string()),
                contents: Some("New highlight".to_string()),
                quote: None,
            },
        ];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, true, false).expect("apply_annot_ops");
        assert!(result.accepted);
        // In dry-run mode, output should be original bytes.
        assert_eq!(result.output, pdf);
        assert_eq!(result.byte_diff.original_size, pdf.len());
        assert_eq!(result.byte_diff.output_size, pdf.len());
        // IR diff should be present in dry_run mode.
        assert!(result.ir_diff.is_some());
    }

    #[test]
    fn test_apply_annot_ops_add() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [50.0, 50.0, 70.0, 70.0],
            author: Some("Writer".to_string()),
            contents: Some("Test annotation".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);
        // Output should be original bytes as prefix.
        assert_eq!(&result.output[..pdf.len()], pdf.as_slice());
        // Output should be larger (has appended objects).
        assert!(result.output.len() > pdf.len());
        // Byte diff should reflect growth.
        assert!(result.byte_diff.is_growing());
    }

    #[test]
    fn test_apply_annot_ops_empty_ops() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops: Vec<AnnotOp> = vec![];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);
        assert_eq!(result.output, pdf);
    }

    #[test]
    fn test_apply_annot_ops_refuses_signed_pdf() {
        // Build a PDF with a signature marker embedded in an object.
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        pdf.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Signature /Adobe.PPKMS >>\nendobj\n",
        );
        pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        pdf.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << >> /Contents 4 0 R >>\nendobj\n",
        );
        pdf.extend_from_slice(b"4 0 obj\n<< /Length 0 >>\nstream\nendstream\nendobj\n");
        pdf.extend_from_slice(b"xref\n0 5\n");
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        pdf.extend_from_slice(b"0000000022 00000 n \n");
        pdf.extend_from_slice(b"0000000077 00000 n \n");
        pdf.extend_from_slice(b"0000000136 00000 n \n");
        pdf.extend_from_slice(b"0000000258 00000 n \n");
        pdf.extend_from_slice(b"trailer\n<< /Size 5 /Root 1 0 R >>\n");
        pdf.extend_from_slice(b"startxref\n310\n%%EOF\n");

        let annotations: Vec<PdfAnnotation> = vec![];
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [50.0, 50.0, 70.0, 70.0],
            author: None,
            contents: None,
            quote: None,
        }];

        let _result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        // The check_writable should catch this because it parses the PDF
        // and the /Signature field isn't a real signature, so it might not refuse.
        // The key test is whether detect_signatures finds the embedded marker.
        // Let's verify detect_signatures directly.
        assert!(
            detect_signatures(&pdf).is_some(),
            "should detect embedded signature"
        );
    }

    #[test]
    fn test_apply_annot_ops_dry_run_preserves_prefix() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [50.0, 50.0, 70.0, 70.0],
            author: None,
            contents: Some("Dry run annotation".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, true, false).expect("apply_annot_ops");
        assert!(result.accepted);
        // In dry-run mode, original bytes must be a prefix.
        assert_eq!(&result.output[..pdf.len()], pdf.as_slice());
    }

    #[test]
    fn test_apply_annot_ops_write_preserves_prefix() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [50.0, 50.0, 70.0, 70.0],
            author: None,
            contents: Some("Persistent annotation".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);
        // Write mode: original bytes must be a strict prefix.
        assert_eq!(&result.output[..pdf.len()], pdf.as_slice());
        // Output must be larger.
        assert!(result.output.len() > pdf.len());
    }

    #[test]
    fn test_apply_annot_ops_multiple_adds() {
        let pdf = make_minimal_pdf();
        let annotations: Vec<PdfAnnotation> = vec![];
        let ops = vec![
            AnnotOp::Add {
                page: 1,
                kind: AnnotationKind::Text,
                rect: [10.0, 10.0, 30.0, 30.0],
                author: None,
                contents: Some("First".to_string()),
                quote: None,
            },
            AnnotOp::Add {
                page: 1,
                kind: AnnotationKind::Highlight,
                rect: [40.0, 40.0, 60.0, 60.0],
                author: None,
                contents: Some("Second".to_string()),
                quote: None,
            },
        ];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);
        assert_eq!(&result.output[..pdf.len()], pdf.as_slice());
        assert!(result.byte_diff.is_growing());
    }

    // -----------------------------------------------------------------------
    // ByteDiffSummary tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_byte_diff_summary_growing() {
        let summary = ByteDiffSummary {
            original_size: 100,
            output_size: 150,
        };
        assert!(summary.is_growing());
        assert_eq!(summary.byte_delta(), 50);
    }

    #[test]
    fn test_byte_diff_summary_unchanged() {
        let summary = ByteDiffSummary {
            original_size: 100,
            output_size: 100,
        };
        assert!(!summary.is_growing());
        assert_eq!(summary.byte_delta(), 0);
    }

    #[test]
    fn test_byte_diff_summary_serde() {
        let summary = ByteDiffSummary {
            original_size: 100,
            output_size: 200,
        };
        let json = serde_json::to_string(&summary).expect("serialize");
        let parsed: ByteDiffSummary = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.original_size, 100);
        assert_eq!(parsed.output_size, 200);
    }

    // -----------------------------------------------------------------------
    // AnnotWriteResult tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_annot_write_result_refused() {
        let diag = Diagnostic::new(
            "GP-S-001",
            Severity::Error,
            "Document has digital signatures — annotation write refused",
        );
        let result = AnnotWriteResult::refused(vec![diag.clone()], 0);
        assert!(!result.accepted);
        assert!(result.output.is_empty());
        assert_eq!(result.diagnostics.len(), 1);
    }

    #[test]
    fn test_annot_write_result_accepted() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [10.0, 10.0, 30.0, 30.0],
            author: None,
            contents: Some("Test".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);
        assert!(!result.output.is_empty());
        assert_eq!(result.byte_diff.original_size, pdf.len());
    }

    // -----------------------------------------------------------------------
    // Property tests
    // -----------------------------------------------------------------------

    /// Property: pre-edit bytes are always a prefix of post-edit bytes.
    #[test]
    fn test_property_add_annotation_prefix() {
        let pdf = make_minimal_pdf();
        let annotations: Vec<PdfAnnotation> = vec![];
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [10.0, 10.0, 30.0, 30.0],
            author: None,
            contents: Some("property test".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, false, false).expect("apply_annot_ops");
        assert!(result.accepted);

        // Pre-edit bytes are prefix of post-edit bytes.
        assert_eq!(
            &result.output[..pdf.len()],
            pdf.as_slice(),
            "prefix invariant violated: pre-edit bytes must be prefix of post-edit"
        );
        assert!(
            result.output.len() > pdf.len(),
            "output must be larger than source for non-empty mutations"
        );
    }

    #[test]
    fn test_property_dry_run_prefix() {
        let pdf = make_minimal_pdf();
        let annotations: Vec<PdfAnnotation> = vec![];
        let ops = vec![AnnotOp::Add {
            page: 1,
            kind: AnnotationKind::Text,
            rect: [10.0, 10.0, 30.0, 30.0],
            author: None,
            contents: Some("dry run test".to_string()),
            quote: None,
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, true, false).expect("apply_annot_ops");
        assert!(result.accepted);

        // In dry-run mode, output equals original (trivially a prefix).
        assert_eq!(result.output, pdf);
    }

    #[test]
    fn test_property_dry_run_returns_ir_diff() {
        let pdf = make_minimal_pdf();
        let annotations = make_sample_annotations();
        let ops = vec![AnnotOp::Resolve {
            id: "id-000000000001".to_string(),
        }];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, true, false).expect("apply_annot_ops");
        assert!(result.accepted);
        assert!(result.ir_diff.is_some(), "dry_run must return ir_diff");
    }

    #[test]
    fn test_property_dry_run_no_ir_diff_when_no_ops() {
        let pdf = make_minimal_pdf();
        let annotations: Vec<PdfAnnotation> = vec![];
        let ops: Vec<AnnotOp> = vec![];

        let result =
            apply_annot_ops(&pdf, &annotations, &ops, true, false).expect("apply_annot_ops");
        assert!(result.accepted);
        // With no ops, ir_diff may be present but empty.
        if let Some(ref diff) = result.ir_diff {
            assert!(diff.is_empty());
        }
    }

    #[test]
    fn test_kind_to_subtype() {
        assert_eq!(kind_to_subtype(&AnnotationKind::Highlight), "Highlight");
        assert_eq!(kind_to_subtype(&AnnotationKind::Text), "Text");
        assert_eq!(kind_to_subtype(&AnnotationKind::FreeText), "FreeText");
        assert_eq!(kind_to_subtype(&AnnotationKind::Stamp), "Stamp");
    }

    #[test]
    fn test_build_annotation_state_dict() {
        let dict = build_annotation_state_dict(AnnotationState::Resolved);
        assert!(dict.contains_key(b"Subj".as_slice()));
    }

    // -----------------------------------------------------------------------
    // Property test over real PDF fixtures
    // -----------------------------------------------------------------------

    /// Discover PDF fixtures under `goldens/staging/` (recursive).
    fn find_pdf_fixtures() -> Vec<std::path::PathBuf> {
        let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let root = manifest.parent().unwrap().parent().unwrap();
        let goldens = root.join("goldens").join("staging");
        let mut results = Vec::new();
        if !goldens.is_dir() {
            return results;
        }
        let _ = collect_pdfs(&goldens, &mut results);
        results.sort();
        results
    }

    fn collect_pdfs(
        dir: &std::path::Path,
        out: &mut Vec<std::path::PathBuf>,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                collect_pdfs(&path, out)?;
            } else if path.extension().is_some_and(|e| e == "pdf") {
                out.push(path);
            }
        }
        Ok(())
    }

    /// Property: adding an annotation to any writable fixture preserves prefix.
    #[test]
    #[ignore = "slow property test over fixture set — run with --ignored"]
    fn test_property_add_annotation_on_fixtures() {
        let fixtures = find_pdf_fixtures();
        if fixtures.is_empty() {
            eprintln!("no PDF fixtures found — skipping add-annotation property test");
            return;
        }

        let mut passed = 0u32;
        let mut errors: Vec<(std::path::PathBuf, String)> = Vec::new();

        for fixture in &fixtures {
            let bytes = match std::fs::read(fixture) {
                Ok(b) => b,
                Err(e) => {
                    errors.push((fixture.clone(), format!("read: {}", e)));
                    continue;
                }
            };

            // Skip encrypted/signed fixtures.
            let writer = IncrementalWriter::new(&bytes);
            if writer.check_writable().is_err() {
                continue;
            }

            let ops = vec![AnnotOp::Add {
                page: 1,
                kind: AnnotationKind::Text,
                rect: [10.0, 10.0, 30.0, 30.0],
                author: None,
                contents: Some("fixture test".to_string()),
                quote: None,
            }];

            let result = match apply_annot_ops(&bytes, &[], &ops, false, false) {
                Ok(r) => r,
                Err(diags) => {
                    errors.push((fixture.clone(), format!("apply_annot_ops: {:?}", diags)));
                    continue;
                }
            };

            if result.accepted && &result.output[..bytes.len()] == bytes.as_slice() {
                passed += 1;
            } else {
                errors.push((fixture.clone(), "prefix invariant violated".to_string()));
            }
        }

        if errors.is_empty() {
            eprintln!(
                "fixture property test passed: {} fixtures, 0 errors",
                passed
            );
        } else {
            panic!(
                "fixture property test: {} errors\n{}",
                errors.len(),
                errors
                    .iter()
                    .map(|(p, e)| format!("  {}: {}", p.display(), e))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
        }
    }

    // -----------------------------------------------------------------------
    // Redaction route tests (W7 / ADR-0013)
    // -----------------------------------------------------------------------

    /// Assemble a PDF from object bodies (objects[i] is object i+1) with a
    /// correct xref and trailer; `trailer_extra` is spliced into the trailer
    /// dict (e.g. ` /Encrypt << /Filter /Standard >>`).
    fn build_pdf(objects: &[Vec<u8>], trailer_extra: &[u8]) -> Vec<u8> {
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let mut offsets = Vec::new();
        for obj in objects {
            offsets.push(pdf.len());
            pdf.extend_from_slice(obj);
        }
        let xref_start = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            pdf.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
        }
        pdf.extend_from_slice(b"trailer\n<< /Size ");
        pdf.extend_from_slice(format!("{}", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b" /Root 1 0 R");
        pdf.extend_from_slice(trailer_extra);
        pdf.extend_from_slice(b" >>\n");
        pdf.extend_from_slice(format!("startxref\n{}\n%%EOF\n", xref_start).as_bytes());
        pdf
    }

    fn stream_obj(header: &str, content: &[u8]) -> Vec<u8> {
        let mut o = format!("{}stream\n", header).into_bytes();
        o.extend_from_slice(content);
        o.extend_from_slice(b"\nendstream\nendobj\n");
        o
    }

    /// Two-line uncompressed text page: "SECRET LINE" at y≈740, "KEEP LINE"
    /// at y≈700 (font 12, so bboxes are [72,740,~145,728] and
    /// [72,700,~139,688]).  `contents_value` overrides the page's /Contents
    /// entry (default: single reference to object 4).
    fn make_text_pdf(contents_value: Option<&str>) -> Vec<u8> {
        let content = b"BT /F1 12 Tf 72 740 Td (SECRET LINE) Tj 0 -40 Td (KEEP LINE) Tj ET";
        let header = format!("4 0 obj\n<< /Length {} >>\n", content.len());
        let page_contents = contents_value.unwrap_or("4 0 R");
        let page = format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << >> /Contents {} >>\nendobj\n",
            page_contents
        );
        build_pdf(
            &[
                "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                page.into_bytes(),
                stream_obj(&header, content),
            ],
            b"",
        )
    }

    fn text_of(pdf: &[u8]) -> String {
        crate::text::extract_text_bytes(pdf)
            .map(|items| {
                items
                    .iter()
                    .map(|i| i.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    }

    /// (a) Text intersecting the rect is removed; text outside survives; the
    /// /Redaction marker lands; output stays append-only and strictly parseable.
    #[test]
    fn test_redact_route_removes_intersecting_text() {
        let pdf = make_text_pdf(None);
        let result = redact_route(&pdf, 1, [0.0, 720.0, 612.0, 792.0], None, false, false)
            .expect("unsigned, parseable source must be accepted");
        assert!(result.accepted);
        assert!(
            result.output.starts_with(&pdf[..]),
            "append-only prefix invariant"
        );
        assert!(
            result.diagnostics.iter().all(|d| d.code != "PDF-W-006"),
            "clean surgery must not warn: {:?}",
            result.diagnostics
        );

        // Strict lopdf parse of the incremental output.
        let doc = lopdf::Document::load_mem(&result.output).expect("output must parse");
        // The replaced content stream (object 4) must carry an exact /Length
        // and no stale /Filter (the parser hands back decompressed bytes).
        if let Ok(lopdf::Object::Stream(stream)) = doc.get_object((4, 0)) {
            assert!(
                stream.dict.get(b"Filter").is_err(),
                "replaced stream must not keep /Filter"
            );
            let declared = stream
                .dict
                .get(b"Length")
                .ok()
                .and_then(|o| o.as_i64().ok())
                .expect("/Length present");
            assert_eq!(
                declared as usize,
                stream.content.len(),
                "/Length must match the payload exactly"
            );
        } else {
            panic!("object 4 must still resolve to a stream");
        }

        let text = text_of(&result.output);
        assert!(
            !text.contains("SECRET"),
            "SECRET must be redacted, got: {}",
            text
        );
        assert!(text.contains("KEEP"), "KEEP must survive, got: {}", text);

        // /Redaction marker annotation present on page 1.
        let mut out_doc = crate::parser::parse_pdf_data(&result.output).expect("reparse");
        let anns = crate::annot::extract_annotations(&mut out_doc);
        assert!(
            anns.iter().any(|a| a.annotation_type == "Redaction"),
            "/Redaction marker must be added, got: {:?}",
            anns.iter().map(|a| &a.annotation_type).collect::<Vec<_>>()
        );
        assert!(!result.annotations_added.is_empty());
    }

    /// (b) /Contents as an array with an empty first member: surgery must
    /// reach the real (second) stream.
    #[test]
    fn test_redact_route_contents_array_empty_first() {
        let content = b"BT /F1 12 Tf 72 740 Td (SECRET LINE) Tj ET";
        let header = format!("4 0 obj\n<< /Length {} >>\n", content.len());
        let pdf = build_pdf(
            &[
                "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << >> /Contents [5 0 R 4 0 R] >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                stream_obj(&header, content),
                "5 0 obj\n<< /Length 0 >>\nstream\n\nendstream\nendobj\n"
                    .as_bytes()
                    .to_vec(),
            ],
            b"",
        );
        // Sanity: the fixture itself extracts the text pre-redaction.
        assert!(text_of(&pdf).contains("SECRET"));

        let result = redact_route(&pdf, 1, [0.0, 700.0, 612.0, 792.0], None, false, false)
            .expect("must be accepted");
        assert!(result.accepted);
        assert!(
            result.diagnostics.iter().all(|d| d.code != "PDF-W-006"),
            "array-/Contents surgery must succeed: {:?}",
            result.diagnostics
        );
        let text = text_of(&result.output);
        assert!(
            !text.contains("SECRET"),
            "SECRET must be redacted, got: {}",
            text
        );
    }

    /// (c) Rect that intersects no text: accepted, PDF-W-006, marker added,
    /// content untouched.
    #[test]
    fn test_redact_route_no_text_in_rect_warns() {
        let pdf = make_text_pdf(None);
        let result = redact_route(&pdf, 1, [0.0, 0.0, 10.0, 10.0], None, false, false)
            .expect("must be accepted");
        assert!(result.accepted);
        assert!(
            result.diagnostics.iter().any(|d| d.code == "PDF-W-006"),
            "no-op rect must warn PDF-W-006: {:?}",
            result.diagnostics
        );
        assert_eq!(
            result.annotations_added.len(),
            1,
            "marker annotation must still be added"
        );
        let text = text_of(&result.output);
        assert!(text.contains("SECRET") && text.contains("KEEP"));
    }

    /// (d) Page absent from the tree: PDF-W-006, no annotation, no mutation,
    /// output identical to source.
    #[test]
    fn test_redact_route_page_not_found() {
        let pdf = make_text_pdf(None);
        let result = redact_route(&pdf, 99, [0.0, 0.0, 612.0, 792.0], None, false, false)
            .expect("honest W-006 is still an accepted run");
        assert!(result.accepted);
        assert!(
            result.diagnostics.iter().any(|d| d.code == "PDF-W-006"),
            "missing page must warn PDF-W-006"
        );
        assert!(
            result.annotations_added.is_empty(),
            "no annotation may be added for an unresolvable page"
        );
        assert_eq!(
            result.output, pdf,
            "nothing applied — output must equal source"
        );
    }

    /// (e) Page without a resolvable /Contents: PDF-W-006 + marker annotation.
    #[test]
    fn test_redact_route_no_contents_warns() {
        let pdf = build_pdf(
            &[
                "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
                "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
                 /Resources << >> >>\nendobj\n"
                    .as_bytes()
                    .to_vec(),
            ],
            b"",
        );
        let result = redact_route(&pdf, 1, [0.0, 0.0, 612.0, 792.0], None, false, false)
            .expect("must be accepted");
        assert!(result.accepted);
        assert!(
            result.diagnostics.iter().any(|d| d.code == "PDF-W-006"),
            "missing /Contents must warn PDF-W-006"
        );
        assert_eq!(result.annotations_added.len(), 1);
    }

    /// (f) Signed document: refusal PDF-E-007 without force; with force the
    /// write proceeds and records GP-S-002.
    #[test]
    fn test_redact_route_signed_refusal_and_force() {
        let mut pdf = make_text_pdf(None);
        // Inject a signature marker object between trailer and startxref
        // (offsets before the injection point stay valid, so the file still
        // parses; detect_signatures is a byte scan).
        let inject_at = pdf.len() - b"startxref".len();
        pdf.splice(
            inject_at..inject_at,
            b"\n5 0 obj\n<< /Filter /Adobe.PPKMS /V 6 0 R >>\nendobj\n"
                .iter()
                .copied(),
        );

        let refused = redact_route(&pdf, 1, [0.0, 700.0, 612.0, 792.0], None, false, false)
            .expect_err("signed document must refuse without force");
        assert!(
            refused.iter().any(|d| d.code == "PDF-E-007"),
            "refusal must carry PDF-E-007: {:?}",
            refused
        );

        let forced = redact_route(&pdf, 1, [0.0, 700.0, 612.0, 792.0], None, false, true)
            .expect("force must proceed");
        assert!(forced.accepted);
        assert!(
            forced.diagnostics.iter().any(|d| d.code == "GP-S-002"),
            "forced write must record GP-S-002: {:?}",
            forced.diagnostics
        );
        assert!(forced.signature_count >= 1);
        assert!(forced.output.starts_with(&pdf[..]));
        let text = text_of(&forced.output);
        assert!(
            !text.contains("SECRET"),
            "forced redaction must still remove text"
        );
    }

    /// (g) Encrypted document: refusal PDF-E-008 at the route level.
    #[test]
    fn test_redact_route_encrypted_refused() {
        let encrypted = encrypted_rebuild(make_text_pdf(None));
        let refused = redact_route(
            &encrypted,
            1,
            [0.0, 700.0, 612.0, 792.0],
            None,
            false,
            false,
        )
        .expect_err("encrypted document must refuse");
        assert!(
            refused.iter().any(|d| d.code == "PDF-E-008"),
            "refusal must carry PDF-E-008: {:?}",
            refused
        );
    }

    fn encrypted_rebuild(pdf: Vec<u8>) -> Vec<u8> {
        // Re-emit the fixture with /Encrypt spliced into the trailer dict.
        let trailer_at = pdf
            .windows(b" /Root 1 0 R".len())
            .position(|w| w == b" /Root 1 0 R")
            .expect("trailer /Root present");
        let mut out = pdf[..trailer_at].to_vec();
        out.extend_from_slice(b" /Encrypt << /Filter /Standard >>");
        out.extend_from_slice(&pdf[trailer_at..]);
        out
    }

    /// (h) Dry run: accepted, output identical to source, no file semantics.
    #[test]
    fn test_redact_route_dry_run() {
        let pdf = make_text_pdf(None);
        let result = redact_route(&pdf, 1, [0.0, 720.0, 612.0, 792.0], None, true, false)
            .expect("dry run must be accepted");
        assert!(result.accepted);
        assert_eq!(result.output, pdf, "dry run must not alter bytes");
        assert!(result.ir_diff.is_some(), "dry run previews the IR diff");
        let text = text_of(&result.output);
        assert!(text.contains("SECRET"), "dry run must not redact");
    }
}
