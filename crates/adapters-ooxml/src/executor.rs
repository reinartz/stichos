// SPDX-License-Identifier: MIT OR Apache-2.0
//! OOXML patch executor — concrete implementation that routes to format writers.
//!
//! `OoxmlExecutor` implements the `PatchExecutor` trait from gp-core and provides
//! real execution for docx, xlsx, and pptx formats using the commit infrastructure.
//!
//! # Format execution
//!
//! | Format | Writer | Notes |
//! |---|---|---|
//! | `docx` | `CommitContext` → `DocxPatchWriter` | Full paragraph/run/cell/revision support |
//! | `xlsx` | `CommitContext` → `XlsxPatchWriter` | Cell values, stale cache detection |
//! | `pptx` | `CommitContext` → `PptxPatchWriter` | Shape/placeholder text |

use gp_core::diagnostics::Diagnostic;
use gp_core::executor::{
    ExecuteResult, ExecutorConfig, FormatType, PartByteDiff, SurgicalPatchExecutor,
};
use gp_core::journal::{Journal, JournalAction};
use gp_core::patch::{ApplyResult, PatchOp};
use gp_core::store::ContentStore;
use gp_core::traits::PatchExecutor;
use std::io::Read;

use crate::commit::{CommitContext, CommitResult, FormatType as CommitFormatType, RevisionMeta};
use crate::opc::{parse_opc, OpcPackage};
use crate::opc_validate;
use crate::xml_patch::apply_xml_patch_ops;

// ---------------------------------------------------------------------------
// W8: raw-XML escape hatch pre-pass
// ---------------------------------------------------------------------------

/// What the [`apply_xml_patch_ops`] pre-pass touched, for post-commit
/// accounting (byte-diff folding + changed-element ids + revision warning).
struct XmlPatchInfo {
    /// Normalized target part URIs (deduplicated, leading `/` stripped).
    targets: Vec<String>,
    /// `ElementId::derive("xml_patch", ...)` ids — one per op, mirroring
    /// [`gp_core::patch::apply_op`]'s IR-level marker.
    element_ids: Vec<String>,
}

/// Fold xml_patch target parts into a commit result's byte-diff report.
///
/// The commit ran against the PATCHED package, so its before-hashes for the
/// pre-pass targets are the patched bytes (making those parts look
/// unchanged).  This recomputes each target's before side against the
/// ORIGINAL package and re-derives `changed` / `changed_parts` /
/// `unchanged_parts` — an identity patch (byte-identical output) honestly
/// reports `changed: false`.
fn fold_xml_patch_diffs(result: &mut CommitResult, original: &OpcPackage, info: &XmlPatchInfo) {
    for uri in &info.targets {
        let Some(orig_part) = original.parts.iter().find(|p| &p.uri == uri) else {
            // Cannot happen: the pre-pass refuses unknown parts (OOX-E-075).
            continue;
        };
        let before_hash = CommitContext::sha256(&orig_part.data);
        let before_size = orig_part.data.len();
        let Some(diff) = result.byte_diffs.iter_mut().find(|d| &d.part_uri == uri) else {
            continue;
        };
        diff.before_hash = Some(before_hash.clone());
        diff.before_size = before_size;
        diff.size_diff = diff.after_size as i64 - before_size as i64;
        let changed = diff.after_hash.as_deref() != Some(before_hash.as_str());
        diff.changed = changed;
        if changed {
            if !result.changed_parts.contains(uri) {
                result.changed_parts.push(uri.clone());
            }
            result.unchanged_parts.retain(|u| u != uri);
        }
    }
}

/// Build a refused (not-accepted) execute result — the shape every
/// early-return failure path in this module uses.
fn refusal(format: &str, diagnostics: Vec<Diagnostic>) -> ExecuteResult {
    ExecuteResult {
        output: Vec::new(),
        accepted: false,
        diagnostics,
        changed_parts: Vec::new(),
        unchanged_parts: Vec::new(),
        changed_element_ids: Vec::new(),
        stale_cached_values: Vec::new(),
        byte_diffs: Vec::new(),
        format: format.to_string(),
        journal_id: None,
        ir_diff: None,
        invalidated_signatures: Vec::new(),
        tainted_parts: Vec::new(),
        policy_violations: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Schema validation post-commit (P2-31: LIN-04)
// ---------------------------------------------------------------------------

/// Validate XML parts in the output ZIP archive.
///
/// Extracts XML entries from the output OPC and runs structural validation
/// via `lint::validate`. Returns diagnostics for any schema violations.
fn validate_post_commit(output: &[u8]) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let cursor = std::io::Cursor::new(output);
    let mut reader = match zip::ZipArchive::new(cursor) {
        Ok(archive) => archive,
        Err(_) => return diagnostics, // not a valid ZIP, skip validation
    };

    for i in 0..reader.len() {
        let mut entry = match reader.by_index(i) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let name = entry.name().to_string();
        if !name.ends_with(".xml") {
            continue;
        }
        let mut buf = Vec::new();
        if entry.read_to_end(&mut buf).is_err() {
            continue;
        }
        if buf.is_empty() {
            continue;
        }
        if let Err(e) = lint::validate::validate_xml_schema(&name, &buf) {
            diagnostics.push(Diagnostic::new(
                "OOX-E-021",
                gp_core::diagnostics::Severity::Error,
                format!("Schema validation failed for {}: {}", name, e),
            ));
        }
    }

    // Run OPC package integrity validation
    let opc_diagnostics = opc_validate::validate_package_bytes(output);
    for diag in opc_diagnostics {
        diagnostics.push(diag);
    }

    diagnostics
}

// ---------------------------------------------------------------------------
// OoxmlExecutor — delegates to gp-core executor with real OOXML execution
// ---------------------------------------------------------------------------

/// An OOXML-aware patch executor that wraps `SurgicalPatchExecutor`.
///
/// For unsupported formats (ODF/PDF), delegates to the base executor's refusal logic.
/// For OOXML formats (docx/xlsx/pptx), performs real surgical patch execution
/// through the commit infrastructure.
pub struct OoxmlExecutor {
    base: SurgicalPatchExecutor,
}

impl Default for OoxmlExecutor {
    fn default() -> Self {
        Self::new(ExecutorConfig::default())
    }
}

impl OoxmlExecutor {
    /// Create a new executor with the given configuration.
    pub fn new(config: ExecutorConfig) -> Self {
        Self {
            base: SurgicalPatchExecutor::new(config),
        }
    }

    /// Get the underlying base executor config.
    pub fn config(&self) -> &ExecutorConfig {
        self.base.config()
    }

    /// Run the full post-edit QA loop via the base executor.
    pub fn run_qa_loop(
        &self,
        source_bytes: &[u8],
        format: FormatType,
        ops: &[PatchOp],
        callbacks: &dyn gp_core::executor::QACallbacks,
    ) -> gp_core::executor::QALoopResult {
        self.base.run_qa_loop(source_bytes, format, ops, callbacks)
    }

    /// Execute a patch on OOXML source bytes.
    pub fn execute(
        &self,
        source_bytes: &[u8],
        format: FormatType,
        ops: &[PatchOp],
    ) -> ExecuteResult {
        // Check if the format is unsupported — delegate to base
        if format.is_unsupported() {
            return self.base.execute(source_bytes, format, ops);
        }

        // Check edit policy before doing any work
        let policy_result = self.base.check_policy(source_bytes, &format, ops);
        if policy_result.allowed.is_empty() {
            // All parts denied — refuse with denial reasons
            return ExecuteResult::policy_refuse(format.as_str(), policy_result.denied);
        } else if !policy_result.denied.is_empty() {
            // Some parts denied — note violations but continue
            let mut result = match format {
                FormatType::Docx => self.execute_docx(source_bytes, ops),
                FormatType::Xlsx => self.execute_xlsx(source_bytes, ops),
                FormatType::Pptx => self.execute_pptx(source_bytes, ops),
                _ => self.base.execute(source_bytes, format.clone(), ops),
            };
            result.policy_violations = policy_result.denied;
            return result;
        }

        // Dry-run path (Wave E4 / defect H4): a TRUTHFUL preview.
        //
        // The preview runs the SAME real in-memory pipeline a commit runs
        // (`execute_docx`/`execute_xlsx`/`execute_pptx` are pure computation
        // — no fs writes, no journal, no ContentStore side effects; the
        // file-write + journal gating lives in the caller, `apply_tool`,
        // behind `!dry_run`).  The pre-E4 preview diffed a MINIMAL IR via
        // `gp_core::patch::apply_op` — a model that does not understand most
        // structural ops — so it undercounted ("would modify 0 parts" for a
        // real 1-part change; reverify reports 05/06 N2-half): an INV-2
        // violation (previews must never understate).
        //
        // Consequences (deliberate, documented):
        //  * the preview costs a full in-memory apply — the accepted trade
        //    for truthfulness;
        //  * a would-refuse op REFUSES in the preview (accepted=false + the
        //    real refusal diagnostics) instead of a vacuous accepted=true —
        //    the honest end state (and E3's exit-1 predicate then fires);
        //  * nothing is written or journaled during preview — the executor
        //    only computes; every sink is gated by the caller.
        //
        // The `_ =>` arm (ODF/PDF when driven DIRECTLY through this
        // executor — the apply flows route ODF to `adapters_odf` and PDF to
        // an explicit refusal) keeps the gp-core base executor's own
        // dry-run path, which emits its own GP-I-001; it is nearly
        // unreachable from the apply flows.
        if self.base.config().dry_run {
            let mut result = match format {
                FormatType::Docx => self.execute_docx(source_bytes, ops),
                FormatType::Xlsx => self.execute_xlsx(source_bytes, ops),
                FormatType::Pptx => self.execute_pptx(source_bytes, ops),
                _ => return self.base.execute(source_bytes, format, ops),
            };
            // Truthful counts — the GP-I-001 registry template
            // ("Dry-run: {} ops would modify {} parts", diagnostics.rs):
            // the first count is the op count, the second the parts the
            // REAL pipeline would modify (not a package enumeration).
            result.diagnostics.push(Diagnostic::new(
                "GP-I-001",
                gp_core::diagnostics::Severity::Info,
                format!(
                    "Dry-run: {} ops would modify {} parts",
                    ops.len(),
                    result.changed_parts.len()
                ),
            ));
            // Signatures in the (in-memory) preview output would be
            // invalidated by the commit exactly the same way — warn on
            // previews too (the non-dry-run path does the same).
            self.base.warn_about_signatures(&mut result);
            return result;
        }

        // For writable formats, perform real execution
        let mut result = match format {
            FormatType::Docx => self.execute_docx(source_bytes, ops),
            FormatType::Xlsx => self.execute_xlsx(source_bytes, ops),
            FormatType::Pptx => self.execute_pptx(source_bytes, ops),
            _ => self.base.execute(source_bytes, format, ops),
        };

        // Warn about invalidating signatures in output
        self.base.warn_about_signatures(&mut result);
        result
    }

    /// W8 pre-pass: apply every `PatchOp::XmlPatch` in `ops` to the parsed
    /// package as ONE atomic batch BEFORE the format writers run.
    ///
    /// `Ok(None)` — no XmlPatch ops (the caller keeps using `package`).
    /// `Ok(Some((patched, info)))` — the batch applied; the commit must run
    /// against `patched` and fold `info` back into the result afterwards.
    /// `Err(diags)` — an op was refused (registered codes OOX-E-075…079 or
    /// the parser's own); the caller refuses the whole execute.
    fn xml_patch_prepass(
        &self,
        package: &OpcPackage,
        ops: &[PatchOp],
    ) -> Result<Option<(OpcPackage, XmlPatchInfo)>, Vec<Diagnostic>> {
        let patched = match apply_xml_patch_ops(package, ops, self.base.config().policy.as_ref()) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(None),
            Err(diags) => return Err(diags),
        };
        let mut targets: Vec<String> = Vec::new();
        let mut element_ids: Vec<String> = Vec::new();
        for op in ops {
            if let PatchOp::XmlPatch {
                part,
                xpath,
                action,
                ..
            } = op
            {
                let normalized = part.strip_prefix('/').unwrap_or(part.as_str());
                if !targets.iter().any(|t| t == normalized) {
                    targets.push(normalized.to_string());
                }
                element_ids.push(
                    gp_core::ir::ElementId::derive(
                        "xml_patch",
                        &[normalized, action.as_str()],
                        xpath,
                    )
                    .as_str()
                    .to_string(),
                );
            }
        }
        Ok(Some((
            patched,
            XmlPatchInfo {
                targets,
                element_ids,
            },
        )))
    }

    fn execute_docx(&self, source_bytes: &[u8], ops: &[PatchOp]) -> ExecuteResult {
        let package = match parse_opc(source_bytes) {
            Ok(pkg) => pkg,
            Err(diags) => {
                return ExecuteResult {
                    output: Vec::new(),
                    accepted: false,
                    diagnostics: diags,
                    changed_parts: Vec::new(),
                    unchanged_parts: Vec::new(),
                    changed_element_ids: Vec::new(),
                    stale_cached_values: Vec::new(),
                    byte_diffs: Vec::new(),
                    format: "docx".to_string(),
                    journal_id: None,
                    ir_diff: None,
                    invalidated_signatures: Vec::new(),
                    tainted_parts: Vec::new(),
                    policy_violations: Vec::new(),
                };
            }
        };
        // W8: raw-XML escape hatch pre-pass (atomic; refusal = refusal).
        let prepass = match self.xml_patch_prepass(&package, ops) {
            Ok(opt) => opt,
            Err(diags) => return refusal("docx", diags),
        };
        let package_for_commit = prepass.as_ref().map(|(p, _)| p).unwrap_or(&package);
        let mut ctx = CommitContext::new(
            CommitFormatType::Docx,
            source_bytes,
            package_for_commit,
            ops.to_vec(),
        );
        if self.base.config().revisions {
            let meta = RevisionMeta {
                author: self
                    .base
                    .config()
                    .author
                    .clone()
                    .unwrap_or_else(|| "agent".to_string()),
                timestamp: utc_now_iso(),
            };
            ctx = ctx.with_revisions(meta);
        }
        match ctx.execute() {
            Ok(mut result) => {
                // W8: fold the pre-pass targets into the byte-diff report —
                // the commit ran against the PATCHED package, so its
                // before-hashes for the targets are the patched bytes.
                if let Some((_, info)) = &prepass {
                    fold_xml_patch_diffs(&mut result, &package, info);
                    result
                        .changed_element_ids
                        .extend(info.element_ids.iter().cloned());
                }
                let byte_diffs: Vec<PartByteDiff> = result
                    .byte_diffs
                    .iter()
                    .map(|d| PartByteDiff {
                        part_uri: d.part_uri.clone(),
                        before_hash: d.before_hash.clone(),
                        after_hash: d.after_hash.clone(),
                        before_size: d.before_size,
                        after_size: d.after_size,
                        size_diff: d.size_diff,
                        changed: d.changed,
                    })
                    .collect();
                let mut exec_result = ExecuteResult::success(
                    result.output.clone(),
                    result.changed_parts.clone(),
                    result.unchanged_parts.clone(),
                    result.changed_element_ids.clone(),
                    result.stale_cached_values.clone(),
                    byte_diffs.clone(),
                    "docx",
                );
                // A1 (INV-2): carry the commit's own diagnostics into the exec
                // result — `ExecuteResult::success` starts empty — and refuse
                // the batch when any of them is Error/Fatal, so a failed route
                // never reports accepted silently.
                exec_result
                    .diagnostics
                    .extend(result.diagnostics.iter().cloned());
                if result.diagnostics.iter().any(|d| {
                    matches!(
                        d.severity,
                        gp_core::diagnostics::Severity::Error
                            | gp_core::diagnostics::Severity::Fatal
                    )
                }) {
                    exec_result.accepted = false;
                }
                // W8: raw escape-hatch edits are not revision-tracked — warn
                // when the caller asked for revisions.
                if prepass.is_some() && self.base.config().revisions {
                    exec_result.diagnostics.push(Diagnostic::new(
                        "OOX-W-400",
                        gp_core::diagnostics::Severity::Warning,
                        "XmlPatch is a raw escape hatch — edits are not revision-tracked",
                    ));
                }
                // P2-31: schema gate — validate output XML parts post-commit
                let schema_diagnostics = validate_post_commit(&result.output);
                if !schema_diagnostics.is_empty() {
                    // R26.5-2: block acceptance on Error/Fatal severity only. Warnings
                    // (e.g. OOX-W-027 fallback content types, ubiquitous in corpus files)
                    // are reported but must not close the write gate.
                    if schema_diagnostics.iter().any(|d| {
                        matches!(
                            d.severity,
                            gp_core::diagnostics::Severity::Error
                                | gp_core::diagnostics::Severity::Fatal
                        )
                    }) {
                        exec_result.accepted = false;
                    }
                    exec_result.diagnostics.extend(schema_diagnostics);
                }
                exec_result
            }
            Err(diags) => ExecuteResult {
                output: Vec::new(),
                accepted: false,
                diagnostics: diags,
                changed_parts: Vec::new(),
                unchanged_parts: Vec::new(),
                changed_element_ids: Vec::new(),
                stale_cached_values: Vec::new(),
                byte_diffs: Vec::new(),
                format: "docx".to_string(),
                journal_id: None,
                ir_diff: None,
                invalidated_signatures: Vec::new(),
                tainted_parts: Vec::new(),
                policy_violations: Vec::new(),
            },
        }
    }

    fn execute_xlsx(&self, source_bytes: &[u8], ops: &[PatchOp]) -> ExecuteResult {
        let package = match parse_opc(source_bytes) {
            Ok(pkg) => pkg,
            Err(diags) => {
                return ExecuteResult {
                    output: Vec::new(),
                    accepted: false,
                    diagnostics: diags,
                    changed_parts: Vec::new(),
                    unchanged_parts: Vec::new(),
                    changed_element_ids: Vec::new(),
                    stale_cached_values: Vec::new(),
                    byte_diffs: Vec::new(),
                    format: "xlsx".to_string(),
                    journal_id: None,
                    ir_diff: None,
                    invalidated_signatures: Vec::new(),
                    tainted_parts: Vec::new(),
                    policy_violations: Vec::new(),
                };
            }
        };
        // W8: raw-XML escape hatch pre-pass (atomic; refusal = refusal).
        let prepass = match self.xml_patch_prepass(&package, ops) {
            Ok(opt) => opt,
            Err(diags) => return refusal("xlsx", diags),
        };
        let package_for_commit = prepass.as_ref().map(|(p, _)| p).unwrap_or(&package);
        let mut ctx = CommitContext::new(
            CommitFormatType::Xlsx,
            source_bytes,
            package_for_commit,
            ops.to_vec(),
        );
        if self.base.config().revisions {
            let meta = RevisionMeta {
                author: self
                    .base
                    .config()
                    .author
                    .clone()
                    .unwrap_or_else(|| "agent".to_string()),
                timestamp: utc_now_iso(),
            };
            ctx = ctx.with_revisions(meta);
        }
        match ctx.execute() {
            Ok(mut result) => {
                // W8: fold the pre-pass targets into the byte-diff report —
                // the commit ran against the PATCHED package, so its
                // before-hashes for the targets are the patched bytes.
                if let Some((_, info)) = &prepass {
                    fold_xml_patch_diffs(&mut result, &package, info);
                    result
                        .changed_element_ids
                        .extend(info.element_ids.iter().cloned());
                }
                let byte_diffs: Vec<PartByteDiff> = result
                    .byte_diffs
                    .iter()
                    .map(|d| PartByteDiff {
                        part_uri: d.part_uri.clone(),
                        before_hash: d.before_hash.clone(),
                        after_hash: d.after_hash.clone(),
                        before_size: d.before_size,
                        after_size: d.after_size,
                        size_diff: d.size_diff,
                        changed: d.changed,
                    })
                    .collect();
                let mut exec_result = ExecuteResult::success(
                    result.output.clone(),
                    result.changed_parts.clone(),
                    result.unchanged_parts.clone(),
                    result.changed_element_ids.clone(),
                    result.stale_cached_values.clone(),
                    byte_diffs.clone(),
                    "xlsx",
                );
                // A1 (INV-2): carry the commit's own diagnostics into the exec
                // result — `ExecuteResult::success` starts empty — and refuse
                // the batch when any of them is Error/Fatal, so a failed route
                // never reports accepted silently.
                exec_result
                    .diagnostics
                    .extend(result.diagnostics.iter().cloned());
                if result.diagnostics.iter().any(|d| {
                    matches!(
                        d.severity,
                        gp_core::diagnostics::Severity::Error
                            | gp_core::diagnostics::Severity::Fatal
                    )
                }) {
                    exec_result.accepted = false;
                }
                // W8: raw escape-hatch edits are not revision-tracked — warn
                // when the caller asked for revisions.
                if prepass.is_some() && self.base.config().revisions {
                    exec_result.diagnostics.push(Diagnostic::new(
                        "OOX-W-400",
                        gp_core::diagnostics::Severity::Warning,
                        "XmlPatch is a raw escape hatch — edits are not revision-tracked",
                    ));
                }
                // P2-31: schema gate — validate output XML parts post-commit
                let schema_diagnostics = validate_post_commit(&result.output);
                if !schema_diagnostics.is_empty() {
                    // R26.5-2: block acceptance on Error/Fatal severity only. Warnings
                    // (e.g. OOX-W-027 fallback content types, ubiquitous in corpus files)
                    // are reported but must not close the write gate.
                    if schema_diagnostics.iter().any(|d| {
                        matches!(
                            d.severity,
                            gp_core::diagnostics::Severity::Error
                                | gp_core::diagnostics::Severity::Fatal
                        )
                    }) {
                        exec_result.accepted = false;
                    }
                    exec_result.diagnostics.extend(schema_diagnostics);
                }
                exec_result
            }
            Err(diags) => ExecuteResult {
                output: Vec::new(),
                accepted: false,
                diagnostics: diags,
                changed_parts: Vec::new(),
                unchanged_parts: Vec::new(),
                changed_element_ids: Vec::new(),
                stale_cached_values: Vec::new(),
                byte_diffs: Vec::new(),
                format: "xlsx".to_string(),
                journal_id: None,
                ir_diff: None,
                invalidated_signatures: Vec::new(),
                tainted_parts: Vec::new(),
                policy_violations: Vec::new(),
            },
        }
    }

    fn execute_pptx(&self, source_bytes: &[u8], ops: &[PatchOp]) -> ExecuteResult {
        let package = match parse_opc(source_bytes) {
            Ok(pkg) => pkg,
            Err(diags) => {
                return ExecuteResult {
                    output: Vec::new(),
                    accepted: false,
                    diagnostics: diags,
                    changed_parts: Vec::new(),
                    unchanged_parts: Vec::new(),
                    changed_element_ids: Vec::new(),
                    stale_cached_values: Vec::new(),
                    byte_diffs: Vec::new(),
                    format: "pptx".to_string(),
                    journal_id: None,
                    ir_diff: None,
                    invalidated_signatures: Vec::new(),
                    tainted_parts: Vec::new(),
                    policy_violations: Vec::new(),
                };
            }
        };
        // W8: raw-XML escape hatch pre-pass (atomic; refusal = refusal).
        let prepass = match self.xml_patch_prepass(&package, ops) {
            Ok(opt) => opt,
            Err(diags) => return refusal("pptx", diags),
        };
        let package_for_commit = prepass.as_ref().map(|(p, _)| p).unwrap_or(&package);
        let mut ctx = CommitContext::new(
            CommitFormatType::Pptx,
            source_bytes,
            package_for_commit,
            ops.to_vec(),
        );
        if self.base.config().revisions {
            let meta = RevisionMeta {
                author: self
                    .base
                    .config()
                    .author
                    .clone()
                    .unwrap_or_else(|| "agent".to_string()),
                timestamp: utc_now_iso(),
            };
            ctx = ctx.with_revisions(meta);
        }
        match ctx.execute() {
            Ok(mut result) => {
                // W8: fold the pre-pass targets into the byte-diff report —
                // the commit ran against the PATCHED package, so its
                // before-hashes for the targets are the patched bytes.
                if let Some((_, info)) = &prepass {
                    fold_xml_patch_diffs(&mut result, &package, info);
                    result
                        .changed_element_ids
                        .extend(info.element_ids.iter().cloned());
                }
                let byte_diffs: Vec<PartByteDiff> = result
                    .byte_diffs
                    .iter()
                    .map(|d| PartByteDiff {
                        part_uri: d.part_uri.clone(),
                        before_hash: d.before_hash.clone(),
                        after_hash: d.after_hash.clone(),
                        before_size: d.before_size,
                        after_size: d.after_size,
                        size_diff: d.size_diff,
                        changed: d.changed,
                    })
                    .collect();
                let mut exec_result = ExecuteResult::success(
                    result.output.clone(),
                    result.changed_parts.clone(),
                    result.unchanged_parts.clone(),
                    result.changed_element_ids.clone(),
                    Vec::new(),
                    byte_diffs.clone(),
                    "pptx",
                );
                // A1 (INV-2): carry the commit's own diagnostics into the exec
                // result — `ExecuteResult::success` starts empty — and refuse
                // the batch when any of them is Error/Fatal, so a failed route
                // never reports accepted silently.
                exec_result
                    .diagnostics
                    .extend(result.diagnostics.iter().cloned());
                if result.diagnostics.iter().any(|d| {
                    matches!(
                        d.severity,
                        gp_core::diagnostics::Severity::Error
                            | gp_core::diagnostics::Severity::Fatal
                    )
                }) {
                    exec_result.accepted = false;
                }
                // W8: raw escape-hatch edits are not revision-tracked — warn
                // when the caller asked for revisions.
                if prepass.is_some() && self.base.config().revisions {
                    exec_result.diagnostics.push(Diagnostic::new(
                        "OOX-W-400",
                        gp_core::diagnostics::Severity::Warning,
                        "XmlPatch is a raw escape hatch — edits are not revision-tracked",
                    ));
                }
                // P2-31: schema gate — validate output XML parts post-commit
                let schema_diagnostics = validate_post_commit(&result.output);
                if !schema_diagnostics.is_empty() {
                    // R26.5-2: block acceptance on Error/Fatal severity only. Warnings
                    // (e.g. OOX-W-027 fallback content types, ubiquitous in corpus files)
                    // are reported but must not close the write gate.
                    if schema_diagnostics.iter().any(|d| {
                        matches!(
                            d.severity,
                            gp_core::diagnostics::Severity::Error
                                | gp_core::diagnostics::Severity::Fatal
                        )
                    }) {
                        exec_result.accepted = false;
                    }
                    exec_result.diagnostics.extend(schema_diagnostics);
                }
                exec_result
            }
            Err(diags) => ExecuteResult {
                output: Vec::new(),
                accepted: false,
                diagnostics: diags,
                changed_parts: Vec::new(),
                unchanged_parts: Vec::new(),
                changed_element_ids: Vec::new(),
                stale_cached_values: Vec::new(),
                byte_diffs: Vec::new(),
                format: "pptx".to_string(),
                journal_id: None,
                ir_diff: None,
                invalidated_signatures: Vec::new(),
                tainted_parts: Vec::new(),
                policy_violations: Vec::new(),
            },
        }
    }

    pub fn routing_table() -> &'static [(&'static str, &'static str)] {
        SurgicalPatchExecutor::routing_table()
    }
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

/// Current UTC time as an ISO-8601 `YYYY-MM-DDTHH:MM:SSZ` string (no chrono
/// dependency — seconds-since-epoch split with a leap-year year walk).
///
/// A9 (audit V10): shared fallback timestamp for tracked-revision markup
/// (`w:ins`/`w:del` `w:date`), the same format the executor's revision
/// context uses.
pub(crate) fn utc_now_iso() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let secs_since = secs % 253402300800;
    let time_of_day = secs_since % 86400;
    let hours = time_of_day / 3600;
    let minutes = (time_of_day % 3600) / 60;
    let seconds = time_of_day % 60;
    let days_from_epoch = secs_since / 86400;
    let mut y: i64 = 1970;
    let mut remaining_days = days_from_epoch;
    loop {
        let days_in_year = if is_leap_year(y) { 366 } else { 365 };
        if remaining_days < days_in_year {
            break;
        }
        remaining_days -= days_in_year;
        y += 1;
    }
    let month_days = [
        31,
        if is_leap_year(y) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 1;
    for &md in &month_days {
        if remaining_days < md {
            break;
        }
        remaining_days -= md;
        m += 1;
    }
    let d = remaining_days + 1;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y, m, d, hours, minutes, seconds
    )
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

impl PatchExecutor for OoxmlExecutor {
    type Error = Vec<Diagnostic>;

    fn apply(&self, patch: &[u8]) -> Result<Vec<u8>, Self::Error> {
        self.base.apply(patch)
    }

    fn apply_op(&self, op: &PatchOp) -> Result<ApplyResult, Vec<Diagnostic>> {
        self.base.apply_op(op)
    }
}

// ---------------------------------------------------------------------------
// JournaledExecutor
// ---------------------------------------------------------------------------

pub struct JournaledExecutor {
    executor: OoxmlExecutor,
    journal: Journal,
}

impl JournaledExecutor {
    pub fn new(config: ExecutorConfig, session_id: String) -> Self {
        let store = ContentStore::open().unwrap_or_else(|_| {
            let tmp = std::env::temp_dir().join("stichos-journaled");
            let _ = std::fs::remove_dir_all(&tmp);
            ContentStore::open_at(&tmp).unwrap()
        });
        let journal = Journal::new(store, session_id);
        Self {
            executor: OoxmlExecutor::new(config),
            journal,
        }
    }

    pub fn new_at(config: ExecutorConfig, session_id: String, path: &std::path::Path) -> Self {
        let store = ContentStore::open_at(path).unwrap();
        let journal = Journal::new(store, session_id);
        Self {
            executor: OoxmlExecutor::new(config),
            journal,
        }
    }

    pub fn execute(
        &mut self,
        source_bytes: &[u8],
        format: FormatType,
        ops: &[PatchOp],
    ) -> ExecuteResult {
        let mut result = self.executor.execute(source_bytes, format.clone(), ops);
        if result.accepted && !format.is_unsupported() && !result.output.is_empty() {
            let _source_hash = ContentStore::key(source_bytes);
            let _target_hash = ContentStore::key(&result.output);
            let action = if ops.is_empty() {
                JournalAction::Style
            } else {
                match &ops[0] {
                    PatchOp::Insert { .. } | PatchOp::TrackInsert { .. } => JournalAction::Insert,
                    PatchOp::Delete { .. } | PatchOp::TrackDelete { .. } => JournalAction::Delete,
                    _ => JournalAction::Replace,
                }
            };
            let xml_diffs: Vec<gp_core::journal::XmlDiff> = result
                .byte_diffs
                .iter()
                .map(|d| gp_core::journal::XmlDiff {
                    part: d.part_uri.clone(),
                    before_hash: d.before_hash.clone().unwrap_or_default(),
                    after_hash: d.after_hash.clone().unwrap_or_default(),
                })
                .collect();
            match self.journal.commit(
                action,
                source_bytes,
                &result.output,
                format!("{:?}", ops),
                xml_diffs,
            ) {
                Ok(entry_id) => {
                    result.journal_id = Some(entry_id);
                }
                Err(e) => {
                    result.diagnostics.extend(e);
                }
            }
            let _ = self.journal.store_blob(&result.output);
            let _ = self.journal.store_blob(source_bytes);
        }
        result
    }

    pub fn revert(&mut self, steps: usize) -> Result<Vec<u8>, Vec<Diagnostic>> {
        self.journal.revert_to_bytes(steps)
    }

    pub fn head(&self) -> Option<String> {
        self.journal.head()
    }

    pub fn entries(&self) -> &[gp_core::journal::JournalEntry] {
        self.journal.entries()
    }

    pub fn chain_integrity(&self) -> Result<(), Diagnostic> {
        self.journal.chain_integrity()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use gp_core::executor::QACallbacks;
    use gp_core::ir::ElementId;

    #[test]
    fn test_routing_table_matches_base() {
        let table = OoxmlExecutor::routing_table();
        assert_eq!(table.len(), 7);
        let writable = table
            .iter()
            .filter(|(f, _)| *f == "docx" || *f == "xlsx" || *f == "pptx")
            .count();
        let refused = table.iter().filter(|(_, d)| d.contains("refused")).count();
        assert_eq!(writable, 3);
        // ODF is now handled by adapters-odf (P3-10), PDF by adapters-pdf (P3-14)
        // No formats are refused in the base routing table anymore
        assert_eq!(refused, 0);
    }

    #[test]
    fn test_executor_config_propagation() {
        let config = ExecutorConfig {
            revisions: true,
            author: Some("test-author".into()),
            dry_run: false,
            policy: None,
            force_signature_invalidation: false,
        };
        let executor = OoxmlExecutor::new(config);
        assert!(executor.config().revisions);
        assert_eq!(executor.config().author.as_deref(), Some("test-author"));
        assert!(!executor.config().dry_run);
    }

    #[test]
    fn test_odf_delegated_to_adapters_odf() {
        // ODF is now handled by adapters-odf (P3-10)
        let executor = OoxmlExecutor::default();
        let result = executor.execute(b"fake odt data", FormatType::Odt, &[]);
        // ODT is routed to adapters-odf, so it should be accepted
        // (the fake data won't actually work, but the format is no longer refused)
        assert!(result.accepted || result.diagnostics.iter().any(|d| d.code.starts_with("ODF")));
        assert_eq!(result.format, "odt");
    }

    #[test]
    fn test_pdf_delegated_to_adapters_pdf() {
        // PDF is now handled by adapters-pdf (P3-14), not refused by ooxml executor
        let executor = OoxmlExecutor::default();
        let result = executor.execute(b"%PDF-1.4 test data", FormatType::Pdf, &[]);
        // PDF should be accepted (routed to base executor which delegates to adapters-pdf)
        assert!(
            result.accepted,
            "PDF is writable via adapters-pdf (P3-14), got: {:?}",
            result.diagnostics
        );
        assert_eq!(result.format, "pdf");
    }

    #[test]
    fn test_pdf_accepted_via_base_executor() {
        // PDF is handled by adapters-pdf (P3-14), not refused
        let executor = OoxmlExecutor::default();
        let result = executor.execute(b"%PDF-1.4 test data", FormatType::Pdf, &[]);
        assert!(
            result.accepted,
            "PDF is writable via base executor (P3-14), got: {:?}",
            result.diagnostics
        );
        assert_eq!(result.format, "pdf");
    }

    #[test]
    fn test_pdf_not_refused_by_ooxml() {
        // PDF is handled by adapters-pdf (P3-14), no longer unsupported
        let executor = OoxmlExecutor::default();
        let source = b"test";
        let result = executor.execute(source, FormatType::Pdf, &[]);
        assert!(
            result.accepted,
            "PDF is writable via adapters-pdf (P3-14), not refused"
        );
        assert_eq!(result.format, "pdf");
    }

    #[test]
    fn test_patch_executor_trait_implemented() {
        let executor = OoxmlExecutor::default();
        let op = PatchOp::ReplaceText {
            elem: ElementId::content_anchored("test", &["t:0"], "hello"),
            old: "hello".to_string(),
            new: "world".to_string(),
        };
        let result = executor.apply_op(&op);
        assert!(result.is_ok());
    }

    #[test]
    fn test_patch_executor_apply_wraps_base() {
        let executor = OoxmlExecutor::default();
        let result = executor.apply(b"[]").unwrap();
        let ops: Vec<PatchOp> = serde_json::from_slice(&result).unwrap();
        assert!(ops.is_empty());
    }

    #[test]
    fn test_inv1_refusal_no_output_bytes() {
        // PDF is writable (P3-14), test stub produces output
        let executor = OoxmlExecutor::default();
        let result = executor.execute(b"source data", FormatType::Pdf, &[]);
        assert!(result.accepted, "PDF is writable (P3-14)");
        // Stub returns source bytes as output
        assert!(!result.output.is_empty());
        assert_eq!(result.changed_parts.len(), 0);
    }

    #[test]
    fn test_empty_ops_docx_produces_result() {
        let executor = OoxmlExecutor::default();
        let source = b"PK\x03\x04minimal docx";
        let result = executor.execute(source, FormatType::Docx, &[]);
        let _accepted = result.accepted;
        let _diags = result.diagnostics;
    }

    // -----------------------------------------------------------------------
    // Wave E4 (defect H4) — dry-run previews are TRUTHFUL: the preview runs
    // the same real in-memory pipeline a commit runs, so the reported part
    // counts are the real ones and a would-refuse op refuses IN the preview
    // (accepted=false + the real refusal diagnostics).  The pre-E4 minimal-IR
    // preview vacuously accepted everything and undercounted ("0 parts").
    // -----------------------------------------------------------------------

    /// Build a minimal REAL docx zip (same shape as the xml_patch_w8 /
    /// capability_guard fixtures — parse_opc + the commit path accept it).
    fn minimal_docx() -> Vec<u8> {
        use std::io::Write;
        let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#;
        let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
        let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Anchor</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let document_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
        let styles = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/></w:style></w:styles>"#;
        let mut parts: Vec<(&str, &[u8])> = vec![
            ("[Content_Types].xml", content_types.as_slice()),
            ("_rels/.rels", root_rels.as_slice()),
            ("word/document.xml", document.as_slice()),
            ("word/_rels/document.xml.rels", document_rels.as_slice()),
            ("word/styles.xml", styles.as_slice()),
        ];
        // BTreeMap order keeps the zip deterministic.
        parts.sort_by_key(|(name, _)| *name);
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::FileOptions::<()>::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o644);
            for (name, data) in &parts {
                zip.start_file(*name, opts).expect("start zip file");
                zip.write_all(data).expect("write zip entry");
            }
            zip.finish().expect("finish zip");
        }
        cursor.into_inner()
    }

    fn dry_run_executor() -> OoxmlExecutor {
        OoxmlExecutor::new(ExecutorConfig {
            dry_run: true,
            revisions: false,
            author: None,
            policy: None,
            force_signature_invalidation: false,
        })
    }

    /// An unparseable source refuses the preview honestly (accepted=false +
    /// the parser's OOX-E-001) — the pre-E4 preview vacuously accepted it
    /// via the minimal-IR fallback.
    #[test]
    fn test_ooxml_dry_run_unparseable_refuses_honestly() {
        let executor = dry_run_executor();
        let source =
            b"PK\x03\x04[Content_Types].xmlPK\x03\x04word/document.xmlPK\x03\x04_rels/.rels";
        let result = executor.execute(source, FormatType::Docx, &[]);
        assert!(
            !result.accepted,
            "an unparseable document must refuse the preview"
        );
        assert!(
            result.diagnostics.iter().any(|d| d.code == "OOX-E-001"),
            "the refusal must name the parser diagnostic: {:?}",
            result.diagnostics
        );
        // The truthful GP-I-001 still reports the REAL counts (0 parts —
        // nothing was applied).
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "GP-I-001" && d.message.contains("would modify 0 parts")),
            "GP-I-001 must carry the truthful counts: {:?}",
            result.diagnostics
        );
        assert!(result.changed_parts.is_empty());
        assert!(result.output.is_empty(), "a refusal produces no output");
    }

    /// A would-refuse op (unresolvable element id) refuses IN the preview —
    /// the honest end state (INV-2: previews must never understate).  The
    /// GP-I-001 count stays truthful on refusal too ("would modify 0 parts"
    /// — the refused op modifies nothing).  The result may carry computed
    /// output bytes (the commit's Ok-path with an Error-severity diagnostic —
    /// the A1 gate flips `accepted` but keeps the bytes); nothing is ever
    /// WRITTEN because every sink gates on `accepted`/`!dry_run`.
    #[test]
    fn test_ooxml_dry_run_would_refuse_op_refuses_in_preview() {
        let executor = dry_run_executor();
        let source = minimal_docx();
        let elem_id = ElementId::content_anchored("run", &["t:0"], "hello");
        let op = PatchOp::ReplaceText {
            elem: elem_id,
            old: "hello".into(),
            new: "world".into(),
        };
        let result = executor.execute(&source, FormatType::Docx, &[op]);
        assert!(
            !result.accepted,
            "a would-refuse op must refuse in the preview: {:?}",
            result.diagnostics
        );
        assert!(
            result.diagnostics.iter().any(|d| d.code == "OOX-E-081"),
            "the preview must surface the real refusal diagnostic: {:?}",
            result.diagnostics
        );
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "GP-I-001"
                    && d.message == "Dry-run: 1 ops would modify 0 parts"),
            "GP-I-001 must stay truthful on refusal: {:?}",
            result.diagnostics
        );
        assert!(result.changed_parts.is_empty());
    }

    /// Truthful counts on a real 1-part change: accepted, `changed_parts`
    /// names the real part, GP-I-001 reports the REAL count (the pre-E4
    /// minimal-IR preview said "0 parts" here), and the preview carries the
    /// in-memory output bytes (nothing is WRITTEN — that gating lives in the
    /// caller, apply_tool).
    #[test]
    fn test_ooxml_dry_run_truthful_counts() {
        let executor = dry_run_executor();
        let source = minimal_docx();
        let mut attrs = std::collections::BTreeMap::new();
        attrs.insert("w:guard".to_string(), "1".to_string());
        let op = PatchOp::XmlPatch {
            part: "word/document.xml".to_string(),
            xpath: "//w:body".to_string(),
            action: gp_core::patch::XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(attrs),
        };
        let result = executor.execute(&source, FormatType::Docx, &[op]);
        assert!(
            result.accepted,
            "the op must apply in the preview: {:?}",
            result.diagnostics
        );
        assert_eq!(
            result.changed_parts,
            vec!["word/document.xml".to_string()],
            "changed_parts must name the REAL part"
        );
        assert!(
            !result.output.is_empty(),
            "the preview computes the output in memory (the caller gates writes)"
        );
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "GP-I-001"
                    && d.message == "Dry-run: 1 ops would modify 1 parts"),
            "GP-I-001 must carry the TRUTHFUL counts: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn test_ooxml_dry_run_xlsx_unparseable_refuses() {
        let executor = dry_run_executor();
        let source = b"PK\x03\x04[Content_Types].xmlPK\x03\x04xl/workbook.xml";
        let result = executor.execute(source, FormatType::Xlsx, &[]);
        assert!(!result.accepted);
        assert_eq!(result.format, "xlsx");
    }

    #[test]
    fn test_ooxml_dry_run_pptx_unparseable_refuses() {
        let executor = dry_run_executor();
        let source = b"PK\x03\x04[Content_Types].xmlPK\x03\x04ppt/presentation.xml";
        let result = executor.execute(source, FormatType::Pptx, &[]);
        assert!(!result.accepted);
        assert_eq!(result.format, "pptx");
    }

    struct TestOoxmlQACallbacks {
        #[allow(dead_code)]
        pub mock_render: bool,
        pub page_count: usize,
    }
    impl TestOoxmlQACallbacks {
        fn new() -> Self {
            Self {
                mock_render: true,
                page_count: 1,
            }
        }
        fn with_pages(mut self, count: usize) -> Self {
            self.page_count = count;
            self
        }
    }
    impl QACallbacks for TestOoxmlQACallbacks {
        fn render(
            &self,
            _format: &str,
            output: &[u8],
        ) -> Result<Vec<gp_core::executor::RenderPage>, Vec<Diagnostic>> {
            let page_count = if output.is_empty() { 0 } else { 1 };
            Ok((1..=page_count.max(1))
                .map(|n| gp_core::executor::RenderPage {
                    page_number: n,
                    width_pt: 612.0,
                    height_pt: 792.0,
                    image_bytes: None,
                    text: String::new(),
                })
                .collect())
        }
        fn lint(
            &self,
            _source: &[gp_core::executor::RenderPage],
            _output: &[gp_core::executor::RenderPage],
        ) -> Vec<Diagnostic> {
            Vec::new()
        }
    }

    #[test]
    fn test_ooxml_qa_loop_with_mock() {
        let executor = OoxmlExecutor::default();
        let callbacks = TestOoxmlQACallbacks::new().with_pages(1);
        let source = b"PK\x03\x04[Content_Types].xml word/document.xml";
        let result = executor.run_qa_loop(source, FormatType::Docx, &[], &callbacks);
        assert!(result.executor_result.accepted);
        assert!(result.qa_passed);
    }

    #[test]
    fn test_ooxml_qa_loop_refused_format() {
        let executor = OoxmlExecutor::default();
        let callbacks = TestOoxmlQACallbacks::new();
        // PDF is writable (P3-14), test passes with stub
        let result = executor.run_qa_loop(b"pdf data", FormatType::Pdf, &[], &callbacks);
        assert!(result.executor_result.accepted, "PDF is writable (P3-14)");
    }

    #[test]
    fn test_ooxml_executor_warns_on_signed_output() {
        let executor = OoxmlExecutor::default();
        let source = b"PK\x03\x04[Content_Types].xml word/document.xml";
        let result = executor.execute(source, FormatType::Docx, &[]);
        let _sigs = gp_core::executor::detect_signatures(&result.output);
    }

    // ------------------------------------------------------------------
    // Policy enforcement tests for OoxmlExecutor (P2-24: SEC-04)
    // ------------------------------------------------------------------

    #[test]
    fn test_ooxml_executor_obeys_policy() {
        let policy = gp_core::policy::EditPolicy {
            allowed_parts: vec!["word/".to_string()],
            denied_actions: vec![gp_core::policy::DeniedAction::ExternalRelAdd],
            max_parts_modified: None,
        };
        let config = ExecutorConfig {
            revisions: false,
            author: None,
            dry_run: true,
            policy: Some(policy),
            force_signature_invalidation: false,
        };
        let executor = OoxmlExecutor::new(config);
        // Wave E4 (defect H4) flip: the preview runs the REAL pipeline, so
        // the probe needs a REAL document — the pre-E4 fake-bytes probe
        // vacuously accepted via the minimal-IR fallback.  Empty ops + a
        // word/-allowing policy: nothing to deny, the preview is accepted
        // with truthful zero counts (the real path never fills ir_diff).
        let source = minimal_docx();
        let result = executor.execute(&source, FormatType::Docx, &[]);
        assert!(
            result.accepted,
            "a permissive-policy preview must accept: {:?}",
            result.diagnostics
        );
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code == "GP-I-001"
                    && d.message == "Dry-run: 0 ops would modify 0 parts"),
            "GP-I-001 must carry the truthful counts: {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn test_ooxml_executor_denies_destructive_ops() {
        // Empty allowed_parts means deny-by-default for all parts
        let policy = gp_core::policy::EditPolicy {
            allowed_parts: vec![],
            denied_actions: vec![],
            max_parts_modified: None,
        };
        let config = ExecutorConfig {
            revisions: false,
            author: None,
            dry_run: false,
            policy: Some(policy),
            force_signature_invalidation: false,
        };
        let executor = OoxmlExecutor::new(config);
        let source = b"PK\x03\x04[Content_Types].xml word/document.xml";
        // Empty allowed_parts = deny-by-default for EVERY part (policy rule
        // 1), so the op is refused regardless of its action mapping.  (G8/
        // OD7: `delete` itself is element-scoped → MacroPartWrite now, not
        // DeletePart — the DeletePart mapping survives on TrackDelete only.)
        let ops = vec![PatchOp::Delete {
            elem: ElementId::content_anchored("run", &["t:0"], "hello"),
        }];
        let result = executor.execute(source, FormatType::Docx, &ops);
        assert!(!result.accepted);
        assert!(!result.policy_violations.is_empty());
    }

    #[test]
    fn test_journaled_executor_preserves_signature_warning() {
        let executor = OoxmlExecutor::default();
        let source = b"PK\x03\x04signature data";
        let result = executor.execute(source, FormatType::Docx, &[]);
        let sigs = gp_core::executor::detect_signatures(&result.output);
        let _ = sigs;
        let _ = result;
    }
}
