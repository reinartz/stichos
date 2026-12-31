// SPDX-License-Identifier: MIT OR Apache-2.0
//! Script tool: execute a sandboxed Rhai script against the document store.
//!
//! W8: the script can also run against an ATTACHED document (`--doc`) — the
//! `doc` handle's structural functions (`add_paragraph` / `append` /
//! `add_slide` / `xml_patch`) queue ops that `doc.commit()` applies as one
//! atomic batch through [`CliDocumentApplier`], which routes them through the
//! same format executors as the `apply` verb. W8 follow-up (INV-2): with a
//! document attached, the `apply_patch` host function executes against the
//! ATTACHED document through the same applier (the path argument is a
//! consistency check, not a selector); without one it stays the legacy
//! store-scoped stub.

use anyhow::{anyhow, bail, Context, Result};
use gp_core::diagnostics::Diagnostic;
use gp_core::executor::{ExecutorConfig, FormatType};
use gp_core::file_access::read_document_bytes;
use gp_core::ir::IRDocument;
use gp_core::patch::PatchOp;
use gp_core::script::{run_script_with_doc, DocumentApplier, ScriptConfig, ScriptDoc};
use serde_json::Value;
use std::sync::{Arc, Mutex};

/// W8 — document attachment request for [`run_script_cli`].
pub struct ScriptDocRequest<'a> {
    /// Path to the document file.
    pub path: &'a std::path::Path,
    /// Output path for committed bytes (default: `<stem>.edited.<ext>` beside the source).
    pub output: Option<&'a std::path::Path>,
    /// Apply without a revision-tracking context (committed batches are never
    /// wrapped in revision markup — A9 / audit V10).
    pub direct: bool,
    /// Author name for revision markup.
    pub author: &'a str,
}

/// W8 — host-side [`DocumentApplier`]: runs the queued ops through the format
/// executor (same routing as the `apply` verb) and captures the output bytes
/// in a shared sink for the CLI to write.
pub struct CliDocumentApplier {
    source: Vec<u8>,
    format: FormatType,
    direct: bool,
    author: String,
    output_sink: Arc<Mutex<Option<Vec<u8>>>>,
}

impl CliDocumentApplier {
    pub fn new(
        source: Vec<u8>,
        format: FormatType,
        direct: bool,
        author: impl Into<String>,
        output_sink: Arc<Mutex<Option<Vec<u8>>>>,
    ) -> Self {
        Self {
            source,
            format,
            direct,
            author: author.into(),
            output_sink,
        }
    }
}

impl DocumentApplier for CliDocumentApplier {
    fn apply_batch(&self, ops: Vec<PatchOp>) -> Result<Vec<u8>, Vec<Diagnostic>> {
        let config = ExecutorConfig {
            revisions: !self.direct,
            dry_run: false,
            author: if self.direct {
                None
            } else {
                Some(self.author.clone())
            },
            policy: None,
            force_signature_invalidation: false,
        };
        let result = match &self.format {
            FormatType::Docx | FormatType::Xlsx | FormatType::Pptx => {
                adapters_ooxml::executor::OoxmlExecutor::new(config).execute(
                    &self.source,
                    self.format.clone(),
                    &ops,
                )
            }
            FormatType::Odt | FormatType::Ods | FormatType::Odp => {
                adapters_odf::patch_executor::OdfPatchExecutor::new().execute(
                    &self.source,
                    self.format.clone(),
                    &ops,
                )
            }
            FormatType::Pdf => gp_core::executor::ExecuteResult::refuse(
                "pdf",
                "PDF write-back is not yet supported (GP-I-005)",
            ),
        };
        if result.accepted && !result.output.is_empty() {
            *self.output_sink.lock().unwrap() = Some(result.output.clone());
            Ok(result.output)
        } else {
            // Refusal (or an empty-output edge): hand the executor's
            // diagnostics to doc.commit(), which surfaces them as RHI-E-008.
            Err(result.diagnostics)
        }
    }
}

fn diag_list(diags: &[Diagnostic]) -> String {
    diags
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Execute a sandboxed Rhai script and return the result as JSON.
///
/// With `doc_req` set, the W8 document API is attached: the script's `doc`
/// handle operates on the document, and committed output bytes are written to
/// `doc_req.output` (or `<stem>.edited.<ext>` beside the source). The JSON
/// result carries `output_path` when bytes were written.
pub fn run_script_cli(
    script_path: &std::path::Path,
    ir_json: Option<&str>,
    max_ops: u64,
    max_size: usize,
    doc_req: Option<ScriptDocRequest>,
) -> Result<Value> {
    // Read the script file
    let script_source = std::fs::read_to_string(script_path)
        .with_context(|| format!("failed to read script: {}", script_path.display()))?;

    // Parse optional IR document
    let initial_ir: Option<IRDocument> = ir_json.and_then(|s| serde_json::from_str(s).ok());

    // Build config
    let config = ScriptConfig {
        max_operations: max_ops,
        max_script_size: max_size,
        ..ScriptConfig::default()
    };

    // W8 — attach the document (if requested)
    let mut sink: Option<Arc<Mutex<Option<Vec<u8>>>>> = None;
    let mut written_output_path: Option<String> = None;
    let doc_handle = if let Some(req) = &doc_req {
        let bytes = read_document_bytes(req.path)
            .with_context(|| format!("failed to read document '{}'", req.path.display()))?;
        let ext = req.path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let format = FormatType::from_extension(ext)
            .ok_or_else(|| anyhow!("could not determine format from extension: '{}'", ext))?;
        let format_str = format.as_str().to_string();

        // XLSX: resolve the first sheet's extent so ws.append tracks rows.
        let (next_row, sheet_part) = if format == FormatType::Xlsx {
            let pkg = adapters_ooxml::opc::parse_opc(&bytes)
                .map_err(|diags| anyhow!("failed to parse workbook: {}", diag_list(&diags)))?;
            let (_name, part, max_row) = adapters_ooxml::xlsx::first_sheet_extent(&pkg)
                .map_err(|diags| anyhow!("failed to resolve first sheet: {}", diag_list(&diags)))?;
            (max_row + 1, Some(part))
        } else {
            (0, None)
        };

        let s: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let applier =
            CliDocumentApplier::new(bytes, format, req.direct, req.author, Arc::clone(&s));
        sink = Some(s);
        // W8 follow-up (INV-2): the attached document's path travels with the
        // handle so `apply_patch` can consistency-check its path argument.
        Some(ScriptDoc::new(
            Some(Arc::new(applier)),
            format_str,
            next_row,
            sheet_part,
            Some(req.path.to_string_lossy().into_owned()),
        ))
    } else {
        None
    };

    // Execute
    let result = run_script_with_doc(
        &config,
        &script_source,
        initial_ir.as_ref(),
        100,
        doc_handle,
    );

    // W8 — write committed output bytes (if the script committed)
    if let Some(s) = sink {
        let bytes = s.lock().unwrap().take();
        if let Some(b) = bytes {
            if let Some(req) = &doc_req {
                let out_path = match req.output {
                    Some(o) => o.to_path_buf(),
                    None => {
                        let base = req.path;
                        let stem = base
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("edited");
                        let ext = base.extension().and_then(|e| e.to_str()).unwrap_or("bin");
                        base.with_file_name(format!("{}.edited.{}", stem, ext))
                    }
                };
                std::fs::write(&out_path, &b)
                    .with_context(|| format!("failed to write output: {}", out_path.display()))?;
                written_output_path = Some(out_path.to_string_lossy().to_string());
            }
        }
    }

    // Serialize result
    Ok(script_result_to_json(result, written_output_path))
}

fn script_result_to_json(
    result: gp_core::script::ScriptResult,
    output_path: Option<String>,
) -> Value {
    serde_json::json!({
        "success": result.success,
        "output": result.output,
        "operations_used": result.operations_used,
        "journal_ids": result.journal_ids,
        "diagnostics": result.diagnostics,
        "output_path": output_path,
    })
}

/// Try to parse IR from a file path.
pub fn try_parse_ir(path: &std::path::Path) -> Result<String> {
    let ir_str = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read IR file: {}", path.display()))?;
    // Validate it parses as IR
    if serde_json::from_str::<IRDocument>(&ir_str).is_ok() {
        Ok(ir_str)
    } else {
        bail!("invalid IR JSON in file: {}", path.display());
    }
}
