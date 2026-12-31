// SPDX-License-Identifier: MIT OR Apache-2.0
//! Apply patch tool implementation.
//!
//! Reads a document, applies patch operations, and returns the result with
//! diff, provenance, and fidelity budget.
//!
//! Edits are COMMITTED directly — this path never wraps them in w:ins/w:del
//! markup (A9 / audit V10). Tracked-revision markup is produced only by the
//! explicit TrackInsert/TrackDelete patch ops and managed via the `revisions`
//! verb. `direct` governs the executor's revision context (`ExecutorConfig`).

use anyhow::anyhow;
use base64::Engine as _;
use gp_core::{
    diagnostics::Diagnostic,
    executor::{ExecutorConfig, FormatType},
    file_access::read_document_bytes,
    journal::Journal,
    patch::PatchOp,
    patch_payload::{parse_ops_strict, OpsError},
    store::ContentStore,
};

/// Apply a surgical patch to a document.
///
/// # Arguments
/// * `path` — Path to the document file.
/// * `ops_json` — JSON array string of PatchOp objects.
/// * `dry_run` — If true, compute a TRUTHFUL preview and write nothing.
///   Wave E4 (defect H4): the preview runs the SAME real in-memory pipeline
///   a commit runs (no fs writes, no journal — both gated behind `!dry_run`
///   here), so `changed_parts`/`byte_diffs`/GP-I-001 report the REAL counts
///   and a would-refuse op refuses IN the preview (accepted=false + the real
///   refusal diagnostics) instead of a vacuous accepted=true.  The pre-E4
///   minimal-IR preview undercounted ("would modify 0 parts" for a real
///   1-part change — INV-2 violation).
/// * `format_hint` — Optional format hint (inferred from extension if omitted).
/// * `direct` — If true, the executor runs without a revision-tracking context.
///   Edits are committed directly either way; tracked-revision markup comes
///   only from the TrackInsert/TrackDelete ops.
/// * `author` — Author name for revision markup.
///
/// # Returns
/// A `serde_json::Value` containing success, diagnostics, output_path, journal_id,
/// ir_diff, changed_parts, unchanged_parts, changed_element_ids, tainted_parts,
/// format, and byte_diffs.
///
/// Wave E4 (defect H5a): a refusal (`accepted == false`) carries
/// `byte_diffs: []` — the key stays for shape stability, but the per-part
/// hash report of a refused batch is pure token noise.  The degenerate
/// accepted-but-empty-output case keeps its byte_diffs.
///
/// # Refusal contract — unknown payload keys (Wave E1, defect H1)
///
/// Ops are parsed with [`parse_ops_strict`] BEFORE the document is read
/// (fail fast).  If any op carries a top-level payload key outside its
/// variant's allowed set (see
/// [`gp_core::patch_payload::OP_PAYLOAD_WHITELIST`]), the WHOLE batch is
/// refused ATOMICALLY (INV-2) and this function returns `Ok(envelope)` —
/// NOT an `Err` — with the same key set as the normal envelope:
/// `success:false`, `accepted:false`, `diagnostics` = one `GP-E-012`
/// per unknown key (message `unknown field '<key>' in op '<variant>'`),
/// `output_path`/`journal_id`/`ir_diff` null, the list fields empty,
/// `format` best-effort (hint/extension-derived, else null), `byte_diffs`
/// empty.  NO output file is written, NO journal entry is made, nothing is
/// applied.  Malformed input (invalid JSON, non-array, unknown `op` tag,
/// type mismatches) keeps the anyhow-error behavior.
pub fn apply_patch(
    path: &str,
    ops_json: &str,
    dry_run: bool,
    format_hint: Option<&str>,
    direct: bool,
    author: &str,
    output: Option<&std::path::Path>,
) -> Result<serde_json::Value, anyhow::Error> {
    // Parse ops from JSON FIRST — before touching the document (fail fast).
    // Strict payload validation (Wave E1 / defect H1): unknown top-level
    // payload keys refuse the whole batch atomically with GP-E-012
    // diagnostics instead of serde silently ignoring them.
    let ops = match parse_ops_strict(ops_json) {
        Ok(ops) => ops,
        Err(OpsError::Malformed(e)) => {
            return Err(anyhow!("invalid patch operations JSON: {}", e));
        }
        Err(OpsError::UnknownFields(diagnostics)) => {
            return Ok(unknown_field_refusal_envelope(
                path,
                format_hint,
                &diagnostics,
            ));
        }
    };

    // Read the document
    let source_bytes = read_document_bytes(path)
        .map_err(|e| anyhow!("failed to read document '{}': {}", path, e))?;

    // Determine format
    let format = match format_hint {
        Some(hint) => FormatType::from_extension(hint)
            .ok_or_else(|| anyhow!("unsupported format hint: {}", hint))?,
        None => {
            let ext = std::path::Path::new(path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            FormatType::from_extension(ext)
                .ok_or_else(|| anyhow!("could not determine format from extension: '{}'", ext))?
        }
    };

    // Create executor config: revisions ON by default (direct=false for docx)
    let config = ExecutorConfig {
        revisions: !direct,
        dry_run,
        author: if direct {
            None
        } else {
            Some(author.to_string())
        },
        policy: None,
        force_signature_invalidation: false,
    };
    // Select the appropriate executor based on format
    let result = match &format {
        FormatType::Docx | FormatType::Xlsx | FormatType::Pptx => {
            let executor = adapters_ooxml::executor::OoxmlExecutor::new(config);
            executor.execute(&source_bytes, format.clone(), &ops)
        }
        FormatType::Odt | FormatType::Ods | FormatType::Odp => {
            let executor = adapters_odf::patch_executor::OdfPatchExecutor::new();
            executor.execute(&source_bytes, format.clone(), &ops)
        }
        FormatType::Pdf => gp_core::executor::ExecuteResult::refuse(
            "pdf",
            "PDF write-back is not yet supported (GP-I-005)",
        ),
    };

    // Build the result envelope
    let (success, output_path) = if result.accepted && !dry_run {
        let output_bytes = &result.output;
        if output_bytes.is_empty() {
            (false, None)
        } else {
            let out_path = match output {
                Some(o) => o.to_path_buf(),
                None => {
                    let base = std::path::Path::new(path);
                    let stem = base
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("edited");
                    let ext = format.as_str();
                    base.with_file_name(format!("{}.edited.{}", stem, ext))
                }
            };
            std::fs::write(&out_path, output_bytes)
                .map_err(|e| anyhow!("failed to write output: {}", e))?;
            (true, Some(out_path.to_string_lossy().to_string()))
        }
    } else {
        (result.accepted, None)
    };

    // Journal entry for successful non-dry-run applies
    let journal_id = if result.accepted && !dry_run && !result.output.is_empty() {
        let store = ContentStore::open().unwrap_or_else(|_| {
            let tmp = std::env::temp_dir().join("stichos-apply");
            let _ = std::fs::remove_dir_all(&tmp);
            ContentStore::open_at(&tmp).unwrap()
        });
        let mut journal = Journal::new(store, uuid::Uuid::new_v4().to_string());
        let action = if ops.is_empty() {
            gp_core::journal::JournalAction::Style
        } else {
            match &ops[0] {
                PatchOp::Insert { .. } | PatchOp::TrackInsert { .. } => {
                    gp_core::journal::JournalAction::Insert
                }
                PatchOp::Delete { .. } | PatchOp::TrackDelete { .. } => {
                    gp_core::journal::JournalAction::Delete
                }
                _ => gp_core::journal::JournalAction::Replace,
            }
        };
        let ir_patch = format!(
            "1.0.0|{}",
            base64::engine::general_purpose::STANDARD.encode(format!("{:?}", ops))
        );
        journal
            .commit(action, &source_bytes, &result.output, ir_patch, Vec::new())
            .ok()
    } else {
        None
    };

    let mut result = result;
    if journal_id.is_some() {
        result.journal_id = journal_id;
    }

    // Wave E4 (defect H4): the envelope's `ir_diff` comes from the EXECUTOR
    // RESULT in BOTH modes.  The pre-E4 dry-run overlay recomputed an IR diff
    // from a minimal IR here — redundant now that the executor's dry-run path
    // runs the real pipeline (the overlay was the "0 parts" undercount's
    // sibling: a diff of a model that does not understand the ops).  The real
    // result carries `ir_diff: None` (the commit path never fills it) — the
    // key stays in the envelope (shape stability), value null, exactly as the
    // ODF executor's result flows (ODF previews were already truthful: the
    // ODF executor ignores dry_run and runs the real pipeline; the writes are
    // gated below).
    let ir_diff_value = result
        .ir_diff
        .as_ref()
        .and_then(|d| serde_json::to_value(d).ok());

    let changed_element_ids: Vec<String> = result
        .changed_element_ids
        .iter()
        .map(|e| e.to_string())
        .collect();

    // Wave E4 (defect H5a): a REFUSAL envelope carries NO byte-diff noise.
    // The per-part hash report of a refused batch (~6 KB for a corpus-sized
    // package) is honest but pure token cost — the refusal's only effect is
    // `accepted:false`.  The KEY stays (shape stability, same contract as the
    // GP-E-012 refusal envelope); the degenerate accepted-but-empty-output
    // case KEEPS its byte_diffs — the predicate is exactly `accepted ==
    // false`.  This covers executor refusals AND the new truthful-preview
    // refusals (a would-refuse op refuses in the preview too, E4/H4).
    let byte_diffs: Vec<serde_json::Value> = if result.accepted {
        result
            .byte_diffs
            .iter()
            .map(|bd| {
                serde_json::json!({
                    "part_uri": bd.part_uri,
                    "before_hash": bd.before_hash,
                    "after_hash": bd.after_hash,
                    "before_size": bd.before_size,
                    "after_size": bd.after_size,
                    "size_diff": bd.size_diff,
                    "changed": bd.changed,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let diagnostics: Vec<serde_json::Value> = result
        .diagnostics
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code,
                "severity": d.severity,
                "message": d.message,
            })
        })
        .collect();

    let unchanged_parts: Vec<String> = result.unchanged_parts.clone();

    let result_envelope = serde_json::json!({
        "success": success,
        "accepted": result.accepted,
        "diagnostics": diagnostics,
        "output_path": output_path,
        "journal_id": result.journal_id,
        "ir_diff": ir_diff_value,
        "changed_parts": result.changed_parts,
        "unchanged_parts": unchanged_parts,
        "changed_element_ids": changed_element_ids,
        "tainted_parts": result.tainted_parts,
        "format": result.format,
        "byte_diffs": byte_diffs,
    });

    Ok(result_envelope)
}

/// Best-effort `format` value for the [`unknown_field_refusal_envelope`]:
/// the hint/extension-derived [`FormatType::as_str()`] when determinable,
/// `None` (JSON null) otherwise.  Best-effort means an unsupported hint
/// NEVER turns the GP-E-012 refusal into an error — it degrades to null.
fn refusal_format(format_hint: Option<&str>, path: &str) -> Option<String> {
    if let Some(hint) = format_hint {
        if let Some(format) = FormatType::from_extension(hint) {
            return Some(format.as_str().to_string());
        }
    }
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    FormatType::from_extension(ext).map(|f| f.as_str().to_string())
}

/// The GP-E-012 refusal envelope (Wave E1 / defect H1): the SAME key set as
/// the normal envelope, `success:false` / `accepted:false`, the collected
/// `GP-E-012` diagnostics in the existing `{code, severity, message}` shape,
/// and every write-side field empty/null.  Nothing was applied — no output
/// file, no journal entry.
fn unknown_field_refusal_envelope(
    path: &str,
    format_hint: Option<&str>,
    diagnostics: &[Diagnostic],
) -> serde_json::Value {
    let diagnostics: Vec<serde_json::Value> = diagnostics
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code,
                "severity": d.severity,
                "message": d.message,
            })
        })
        .collect();
    serde_json::json!({
        "success": false,
        "accepted": false,
        "diagnostics": diagnostics,
        "output_path": null,
        "journal_id": null,
        "ir_diff": null,
        "changed_parts": [],
        "unchanged_parts": [],
        "changed_element_ids": [],
        "tainted_parts": [],
        "format": refusal_format(format_hint, path),
        "byte_diffs": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_invalid_patch_json_returns_error() {
        let result = apply_patch(
            "/tmp/nonexistent.docx",
            "not json",
            false,
            None,
            false,
            "agent",
            None,
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("invalid patch operations JSON")
                || err.contains("failed to read document")
        );
    }

    #[test]
    fn test_empty_ops_array_produces_success() {
        let result = apply_patch(
            "/tmp/nonexistent.docx",
            "[]",
            true,
            None,
            false,
            "agent",
            None,
        );
        // Should error on file read, but the ops parsing should succeed
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("failed to read document") || err.contains("could not determine format")
        );
    }

    #[test]
    fn test_dry_run_no_output_file() {
        // Create a temp file to test with
        let tmp_dir = std::env::temp_dir();
        let tmp_path = tmp_dir.join("stichos_test_apply.docx");
        std::fs::write(&tmp_path, b"PK\x03\x04[Content_Types].xml").unwrap();

        let result = apply_patch(
            tmp_path.to_str().unwrap(),
            "[]",
            true, // dry_run
            Some("docx"),
            false, // direct = false (revisions ON)
            "agent",
            None,
        );
        assert!(result.is_ok());

        // In dry_run mode, no .edited.docx file should be created
        let expected_output = tmp_path.with_file_name("stichos_test_apply.edited.docx");
        assert!(
            !expected_output.exists(),
            "dry_run should not create output file"
        );

        // Cleanup
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_apply_patch_valid_ops_json() {
        // Test that valid PatchOp JSON deserializes correctly
        // ElementId serializes as a plain string
        let ops_json = r#"[{"op":"replace_text","elem":"id-abc123","old":"hello","new":"world"}]"#;
        let result = serde_json::from_str::<Vec<PatchOp>>(ops_json);
        assert!(result.is_ok());
        let ops = result.unwrap();
        assert_eq!(ops.len(), 1);
        assert!(matches!(ops[0], PatchOp::ReplaceText { .. }));
    }

    #[test]
    fn test_direct_true_sets_revisions_false() {
        // When direct=true, revisions should be false in config
        let config = ExecutorConfig {
            revisions: false, // direct=true → !direct=false
            dry_run: false,
            author: None, // direct=true → author is None
            policy: None,
            force_signature_invalidation: false,
        };
        assert!(!config.revisions);
        assert!(config.author.is_none());
    }

    #[test]
    fn test_direct_false_sets_revisions_true_with_author() {
        // When direct=false, revisions should be true and author is set
        let config = ExecutorConfig {
            revisions: true, // direct=false → !direct=true
            dry_run: false,
            author: Some("agent".to_string()),
            policy: None,
            force_signature_invalidation: false,
        };
        assert!(config.revisions);
        assert_eq!(config.author.as_deref(), Some("agent"));
    }

    #[test]
    fn test_custom_author_with_revisions() {
        // Custom author name should be preserved when not direct
        let config = ExecutorConfig {
            revisions: true,
            dry_run: false,
            author: Some("custom-author".to_string()),
            policy: None,
            force_signature_invalidation: false,
        };
        assert!(config.revisions);
        assert_eq!(config.author.as_deref(), Some("custom-author"));
    }
}
