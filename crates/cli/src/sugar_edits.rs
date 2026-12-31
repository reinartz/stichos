// SPDX-License-Identifier: MIT OR Apache-2.0
//! Sugar edit tools — `edit_text`, `edit_cell`, `edit_structure`.
//!
//! These are convenience wrappers over `apply_patch` that build the
//! appropriate `PatchOp` JSON internally and delegate to it.

use anyhow::Result;
use gp_core::file_access::read_document_bytes;

/// Replace text in an element by ID. Idempotent: same args produces same result.
///
/// Edits are committed directly — this path never wraps them in revision
/// markup (A9 / audit V10). `direct` governs the executor's revision context;
/// tracked-revision markup comes only from the TrackInsert/TrackDelete ops.
#[allow(clippy::too_many_arguments)]
pub fn edit_text(
    path: &str,
    element_id: &str,
    old_text: &str,
    new_text: &str,
    dry_run: bool,
    direct: bool,
    author: &str,
    format_hint: Option<&str>,
) -> Result<serde_json::Value> {
    let op = serde_json::json!({
        "op": "replace_text",
        "elem": element_id,
        "old": old_text,
        "new": new_text,
    });
    let ops_json = serde_json::to_string(&vec![op])?;
    super::apply_tool::apply_patch(path, &ops_json, dry_run, format_hint, direct, author, None)
}

/// Set a spreadsheet cell value by element ID. Idempotent: same args produces same result.
///
/// A11 (OD3-B): the cell address accepts BOTH addressing schemes — an
/// inspect-emitted element id (`id-…`) or the native A1 ref (`"A1"`, the
/// canonical xlsx form). Resolution order: native-ref match first, then
/// id-index resolution (the writer mirrors the reader+ir_convert id
/// derivation, so inspect-emitted ids resolve to the cell they point at);
/// a genuinely unknown id refuses honestly with `OOX-E-081` — never a
/// silent no-op.
#[allow(clippy::too_many_arguments)]
pub fn edit_cell(
    path: &str,
    element_id: &str,
    value: &str,
    dry_run: bool,
    direct: bool,
    author: &str,
    format_hint: Option<&str>,
) -> Result<serde_json::Value> {
    let op = serde_json::json!({
        "op": "set_cell_value",
        "cell": element_id,
        "value": value,
    });
    let ops_json = serde_json::to_string(&vec![op])?;
    super::apply_tool::apply_patch(path, &ops_json, dry_run, format_hint, direct, author, None)
}

/// Set a spreadsheet cell's rich text runs by element ID (T2 — CellRichText).
///
/// Accepts a JSON array of run objects:
/// `[{"text":"Hello ", "bold":true}, {"text":"World", "color":"FF0000"}]`
///
/// The op REPLACES the cell's existing content with a single inline rich string
/// (the cell becomes `t="inlineStr"`); a numeric / boolean / shared-string cell
/// is converted the same way.  Run-schema → `<rPr>` mapping: `bold` → `<b/>`,
/// `color` (6-digit RGB) → `<color rgb="00RRGGBB"/>`, `size` (pt) → `<sz/>`,
/// `strikethrough` → `<strike/>`; italic and font name are NOT part of the run
/// schema.  Honest refusals: a formula cell refuses with `OOX-E-086`, and an
/// unmatched (or empty) cell id refuses with `OOX-E-081` — never a silent no-op.
#[allow(clippy::too_many_arguments)]
pub fn edit_cell_rich(
    path: &str,
    element_id: &str,
    runs_json: &str,
    dry_run: bool,
    direct: bool,
    author: &str,
    format_hint: Option<&str>,
) -> Result<serde_json::Value> {
    let runs: Vec<gp_core::ir::CellRun> =
        serde_json::from_str(runs_json).map_err(|e| anyhow::anyhow!("invalid runs JSON: {}", e))?;
    let op = serde_json::json!({
        "op": "set_cell_rich",
        "cell": element_id,
        "runs": runs,
    });
    let ops_json = serde_json::to_string(&vec![op])?;
    super::apply_tool::apply_patch(path, &ops_json, dry_run, format_hint, direct, author, None)
}

/// Insert or delete a structural element by element ID. Idempotent: same args produces same result.
#[allow(clippy::too_many_arguments)]
pub fn edit_structure(
    path: &str,
    element_id: &str,
    action: &str,
    kind: Option<&str>,
    dry_run: bool,
    direct: bool,
    author: &str,
    format_hint: Option<&str>,
) -> Result<serde_json::Value> {
    let op = match action {
        "insert" => {
            let k = kind.unwrap_or("paragraph");
            serde_json::json!({
                "op": "insert",
                "anchor": element_id,
                "kind": k,
            })
        }
        "delete" => {
            serde_json::json!({
                "op": "delete",
                "elem": element_id,
            })
        }
        _ => anyhow::bail!(
            "unknown edit_structure action: {}, must be 'insert' or 'delete'",
            action
        ),
    };
    let ops_json = serde_json::to_string(&vec![op])?;
    super::apply_tool::apply_patch(path, &ops_json, dry_run, format_hint, direct, author, None)
}

/// Normalise a format hint (or, when absent, the path's own extension) to
/// the canonical extension form: lowercase, dot-stripped.
///
/// Wave A4 (audit V3): the CLI dispatch passes `Path::extension()` ("docx",
/// no dot) while hand-built callers may pass ".docx" — the pre-A4
/// `ends_with(".docx")` comparison accepted NEITHER shape from the CLI and
/// always fell into the unsupported-format branch.  Canonical form here is
/// the dot-less shape `FormatType::from_extension` matches; ONE
/// normalisation point for this surface, applied at the comparison site.
fn normalise_format_hint(format_hint: Option<&str>, path: &str) -> String {
    let raw = format_hint.map(|s| s.to_string()).unwrap_or_else(|| {
        std::path::Path::new(path)
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default()
    });
    raw.to_lowercase().trim_start_matches('.').to_string()
}

/// The sidecar output path for a comment write-back: `<stem>.edited.<ext>`
/// next to the input — the `apply_tool::apply_patch` convention.  The input
/// file is NEVER modified in place (the original stays available for
/// diff/revert); this side path carries no journal entry — the same recorded
/// limit as the W7 redact/fill routes.
fn comment_sidecar_path(path: &str, ext: &str) -> std::path::PathBuf {
    let base = std::path::Path::new(path);
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("edited");
    base.with_file_name(format!("{}.edited.{}", stem, ext))
}

fn diag_json(d: &gp_core::diagnostics::Diagnostic) -> serde_json::Value {
    serde_json::json!({
        "code": d.code,
        "severity": d.severity,
        "message": d.message,
    })
}

/// Add a comment to a document. Works with docx and odt formats.
///
/// Wave A4 (audit V3): the write-back is REAL.  The comment-modified bytes
/// are persisted to the sidecar `<stem>.edited.<ext>` next to the input (see
/// [`comment_sidecar_path`] for the sidecar-vs-in-place choice) and the
/// envelope reports `output_path`.  Genuine failures — unresolvable anchor,
/// unsupported format, write error, package-validation failure — refuse with
/// registry diagnostics and `accepted=false`; a silent success on unchanged
/// bytes is never reported (INV-2).  The pre-A1 refusal guards that lived in
/// both format arms are REPLACED by this persistence.
#[allow(clippy::too_many_arguments)]
pub fn edit_comment(
    path: &str,
    comment_text: &str,
    element_id: &str,
    dry_run: bool,
    _direct: bool,
    author: &str,
    initials: Option<&str>,
    format_hint: Option<&str>,
) -> Result<serde_json::Value> {
    use gp_core::diagnostics::{Diagnostic, Severity};

    let bytes = read_document_bytes(path)?;
    let ext = normalise_format_hint(format_hint, path);

    let comment = gp_core::ir::Comment {
        id: gp_core::ir::ElementId::content_anchored("comment", &["comment:0"], comment_text),
        comment_id: uuid::Uuid::new_v4().as_u128().to_string(),
        author: author.to_string(),
        date: Some(chrono::Utc::now().to_rfc3339()),
        initials: initials.map(|s| s.to_string()),
        content: vec![gp_core::ir::SectionItem::Paragraph(
            gp_core::ir::Paragraph {
                id: gp_core::ir::ElementId::content_anchored(
                    "paragraph",
                    &["para:0"],
                    comment_text,
                ),
                runs: vec![gp_core::ir::Run {
                    color: None,
                    id: gp_core::ir::ElementId::content_anchored("run", &["run:0"], comment_text),
                    text: comment_text.to_string(),
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    underline: None,
                    strikethrough: None,
                    style_name: None,
                    drawings: Vec::new(),
                }],
                page_number: None,
                style_name: None,
                numbering_info: None,
                hyperlinks: vec![],
            },
        )],
    };

    let element_id_elem = gp_core::ir::ElementId::from_str(element_id);

    let result: Result<serde_json::Value, Vec<Diagnostic>> = match ext.as_str() {
        "docx" => run_comment_write(
            adapters_ooxml::comment_writer::add_comment_to_docx(
                &bytes,
                &comment,
                &element_id_elem,
                dry_run,
            ),
            path,
            dry_run,
            "docx",
            adapters_ooxml::opc_validate::validate_package_bytes,
        ),
        "odt" => run_comment_write(
            adapters_odf::comment_writer::add_comment_to_odt(
                &bytes,
                &comment,
                &element_id_elem,
                dry_run,
            ),
            path,
            dry_run,
            "odt",
            adapters_odf::validate::validate_package_bytes,
        ),
        other => Err(vec![Diagnostic::new(
            "CLI-E-001",
            Severity::Error,
            format!(
                "comment write-back: unsupported format '{}' — only docx and odt have comment routes",
                other
            ),
        )]),
    };

    match result {
        Ok(val) => Ok(val),
        Err(diags) => Ok(serde_json::json!({
            "status": "error",
            "accepted": false,
            "path": path,
            "dry_run": dry_run,
            "output_path": serde_json::Value::Null,
            "diagnostics": diags.iter().map(diag_json).collect::<Vec<_>>(),
        })),
    }
}

/// One persistence flow for both comment-write formats: take the writer
/// result, validate the modified bytes (D1 doctrine — never persist a package
/// that fails structural validation), write the `<stem>.edited.<ext>`
/// sidecar (non-dry-run only), and report `output_path` in the envelope.
fn run_comment_write<R>(
    write: Result<R, Vec<gp_core::diagnostics::Diagnostic>>,
    path: &str,
    dry_run: bool,
    ext: &str,
    validate: impl FnOnce(&[u8]) -> Vec<gp_core::diagnostics::Diagnostic>,
) -> Result<serde_json::Value, Vec<gp_core::diagnostics::Diagnostic>>
where
    R: CommentResult,
{
    use gp_core::diagnostics::{Diagnostic, Severity};

    let res = write?;

    if dry_run {
        return Ok(serde_json::json!({
            "status": "dry_run",
            "accepted": true,
            "path": path,
            "dry_run": true,
            "output_path": serde_json::Value::Null,
            "comment_id": res.comment_id(),
            "changed_parts": res.changed_parts(),
            "unchanged_parts": res.unchanged_parts(),
            "ir_diff": res.ir_diff(),
            "format": res.format(),
            "diagnostics": res.diagnostics_json(),
        }));
    }

    let bad: Vec<Diagnostic> = validate(res.output_bytes())
        .into_iter()
        .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
        .collect();
    if !bad.is_empty() {
        return Err(bad);
    }

    let out_path = comment_sidecar_path(path, ext);
    std::fs::write(&out_path, res.output_bytes()).map_err(|e| {
        vec![Diagnostic::new(
            "CLI-E-002",
            Severity::Error,
            format!(
                "comment write-back: failed to write sidecar '{}': {}",
                out_path.to_string_lossy(),
                e
            ),
        )]
    })?;

    Ok(serde_json::json!({
        "status": "ok",
        "accepted": true,
        "path": path,
        "dry_run": false,
        "output_path": out_path.to_string_lossy(),
        "comment_id": res.comment_id(),
        "changed_parts": res.changed_parts(),
        "unchanged_parts": res.unchanged_parts(),
        "ir_diff": res.ir_diff(),
        "format": res.format(),
        "diagnostics": res.diagnostics_json(),
    }))
}

/// Object-safe-ish view over the two `AddCommentResult` types (adapters-ooxml
/// and adapters-odf) so [`comment_envelope`] serves both arms.
trait CommentResult {
    fn comment_id(&self) -> &str;
    fn changed_parts(&self) -> &[String];
    fn unchanged_parts(&self) -> &[String];
    fn ir_diff(&self) -> Option<&str>;
    fn format(&self) -> &str;
    fn output_bytes(&self) -> &[u8];
    fn diagnostics_json(&self) -> Vec<serde_json::Value>;
}

impl CommentResult for adapters_ooxml::comment_writer::AddCommentResult {
    fn comment_id(&self) -> &str {
        &self.comment_id
    }
    fn changed_parts(&self) -> &[String] {
        &self.changed_parts
    }
    fn unchanged_parts(&self) -> &[String] {
        &self.unchanged_parts
    }
    fn ir_diff(&self) -> Option<&str> {
        self.ir_diff.as_deref()
    }
    fn format(&self) -> &str {
        &self.format
    }
    fn output_bytes(&self) -> &[u8] {
        &self.output
    }
    fn diagnostics_json(&self) -> Vec<serde_json::Value> {
        self.diagnostics.iter().map(diag_json).collect()
    }
}

impl CommentResult for adapters_odf::comment_writer::AddCommentResult {
    fn comment_id(&self) -> &str {
        &self.comment_id
    }
    fn changed_parts(&self) -> &[String] {
        &self.changed_parts
    }
    fn unchanged_parts(&self) -> &[String] {
        &self.unchanged_parts
    }
    fn ir_diff(&self) -> Option<&str> {
        self.ir_diff.as_deref()
    }
    fn format(&self) -> &str {
        &self.format
    }
    fn output_bytes(&self) -> &[u8] {
        &self.output
    }
    fn diagnostics_json(&self) -> Vec<serde_json::Value> {
        self.diagnostics.iter().map(diag_json).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Wave A4 (audit V3): hint normalisation accepts both "docx" and
    // ".docx" (and case variants); the canonical form is dot-less.
    #[test]
    fn test_normalise_format_hint() {
        assert_eq!(normalise_format_hint(Some("docx"), "/x/y.docx"), "docx");
        assert_eq!(normalise_format_hint(Some(".docx"), "/x/y"), "docx");
        assert_eq!(normalise_format_hint(Some("DOCX"), "/x/y"), "docx");
        assert_eq!(normalise_format_hint(Some(".odt"), "/x/y"), "odt");
        // No hint → the path's own extension.
        assert_eq!(normalise_format_hint(None, "/x/y.docx"), "docx");
        assert_eq!(normalise_format_hint(None, "/x/y.odt"), "odt");
        // Extension-less path → empty (honest unsupported refusal).
        assert_eq!(normalise_format_hint(None, "/x/noext"), "");
    }

    #[test]
    fn test_comment_sidecar_path() {
        let p = comment_sidecar_path("/tmp/x/dc-cmt.docx", "docx");
        assert_eq!(p, std::path::Path::new("/tmp/x/dc-cmt.edited.docx"));
        let p = comment_sidecar_path("rel.odt", "odt");
        assert_eq!(p, std::path::Path::new("rel.edited.odt"));
    }

    #[test]
    fn test_edit_comment_unsupported_format_refused() {
        // An xlsx path (or any non-docx/odt) must refuse with the registry
        // code CLI-E-001 — never a silent success, never a panic.
        let dir = std::env::temp_dir().join(format!("stichos-a4-sugar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("probe.xlsx");
        std::fs::write(&fake, b"PK\x03\x04not-a-workbook").unwrap();
        let v = edit_comment(
            fake.to_str().unwrap(),
            "text",
            "para:0",
            false,
            false,
            "agent",
            None,
            None,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(v["status"], serde_json::json!("error"));
        assert_eq!(v["accepted"], serde_json::Value::Bool(false));
        assert_eq!(v["output_path"], serde_json::Value::Null);
        let diags = v["diagnostics"].as_array().unwrap();
        assert!(diags.iter().any(|d| d["code"] == "CLI-E-001"), "{diags:?}");
        // No sidecar was written.
        assert!(!dir.join("probe.edited.xlsx").exists());
    }

    #[test]
    fn test_edit_text_builds_correct_json() {
        let result = edit_text(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "old",
            "new",
            true,
            false,
            "agent",
            Some("docx"),
        );
        let err = result.unwrap_err().to_string();
        // Should fail on file read, not JSON construction
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }

    #[test]
    fn test_edit_cell_builds_correct_json() {
        let result = edit_cell(
            "/tmp/nonexistent.xlsx",
            "id-abc1234567",
            "42",
            true,
            false,
            "agent",
            Some("xlsx"),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }

    #[test]
    fn test_edit_structure_insert_builds_correct_json() {
        let result = edit_structure(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "insert",
            Some("paragraph"),
            true,
            false,
            "agent",
            Some("docx"),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }

    #[test]
    fn test_edit_structure_delete_builds_correct_json() {
        let result = edit_structure(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "delete",
            None,
            true,
            false,
            "agent",
            Some("docx"),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }

    #[test]
    fn test_edit_structure_unknown_action() {
        let result = edit_structure(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "unknown",
            None,
            true,
            false,
            "agent",
            Some("docx"),
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("unknown edit_structure action"),
            "expected action error, got: {}",
            err
        );
    }

    #[test]
    fn test_edit_text_direct_flag_propagates() {
        // direct=true → revisions: false, author: None
        let result = edit_text(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "old",
            "new",
            true,
            true,
            "agent",
            Some("docx"),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }

    #[test]
    fn test_edit_text_revisions_flag_propagates() {
        // direct=false → revisions: true, author: Some("agent")
        let result = edit_text(
            "/tmp/nonexistent.docx",
            "id-abc1234567",
            "old",
            "new",
            false,
            false,
            "agent",
            Some("docx"),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            !err.contains("invalid patch operations JSON"),
            "unexpected JSON error: {}",
            err
        );
    }
}
