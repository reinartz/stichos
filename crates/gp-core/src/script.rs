// SPDX-License-Identifier: MIT OR Apache-2.0
//! Rhai-script sandbox: execute untrusted scripts with strict limits and scoped host functions.
//!
//! This module provides a sandboxed Rhai scripting engine for the escape-hatch use case
//! described in ADR-0005. Scripts execute with deny-by-default access — no filesystem,
//! network, or environment access. Only explicitly registered host functions are available,
//! scoped to store/IR/patch primitives.
//!
//! ## Sandbox contract
//!
//! - **Deny-by-default**: no `std::fs`, `std::net`, `std::env`, or `register_package`.
//! - **Limits**: max operations, max script size, max call depth, wall-clock budget.
//! - **Host functions**: `store_get`, `store_put`, `ir_read`, `ir_write`, `apply_patch`,
//!   `apply_revision_patch` — all scoped to gp-core primitives.
//! - **Journaling**: any patch applied by a script is recorded in the journal with its
//!   own journal entry (like `apply_patch`).
//!
//! ## `apply_patch` honesty (W8 follow-up, INV-2)
//!
//! With a document ATTACHED ([`run_script_with_doc`] with a [`ScriptDoc`] that
//! carries an applier), `apply_patch(path, ops_json)` EXECUTES for real: the
//! ops are parsed as `Vec<PatchOp>` and applied as ONE atomic batch through
//! the same applier as `doc.commit()` (output bytes land in the host's sink;
//! a `script-…` journal id is pushed on success, exactly like commit).  The
//! `path` argument is a CONSISTENCY CHECK, not a selector — it must name the
//! attached document (trimmed string equality); a mismatch refuses with
//! `RHI-E-007`, invalid ops JSON refuses with the parser's message, unknown
//! payload keys refuse with `GP-E-012` diagnostics (Wave E1 / defect H1 —
//! the whole batch, atomically), and a refused batch surfaces as
//! `RHI-E-008` (formatted like the commit path).
//!
//! WITHOUT an applier, `apply_patch` remains the legacy store-scoped stub:
//! it journals a content-hash entry WITHOUT executing anything (v1 limitation
//! — with no applier there is nothing to execute against; pinned by
//! `test_apply_patch_records_journal`).
//!
//! ## Document API (W8 — lib-parity plan: "the lxml answer", scripting half)
//!
//! [`run_script_with_doc`] attaches a [`ScriptDoc`] handle as the global `doc`, giving
//! scripts the structural-edit ergonomics of the op library on top of a host-provided
//! [`DocumentApplier`] (implemented by the CLI/MCP host — gp-core never touches the
//! filesystem itself):
//!
//! - `doc.add_paragraph(anchor, text)` / `doc.add_paragraph(anchor, text, style)` —
//!   queues [`PatchOp::DocxAddParagraph`] (DOCX documents only). An empty `style`
//!   string means "no style".
//! - `doc.append([v1, v2, ...])` — queues one [`PatchOp::XmlPatch`] `append_child`
//!   that adds a whole `<row>` of cells to the workbook's FIRST sheet (XLSX
//!   documents only). Values: int/float → numeric `<v>` cells, bool → `t="b"`
//!   cells, string → `t="inlineStr"` cells (XML-escaped; XML-invalid control
//!   characters are refused up front). The row index is tracked by the handle
//!   (host supplies the first free row); the `dimension` ref is NOT updated
//!   (advisory in OOXML — Excel/LibreOffice tolerate a stale dimension).
//! - `doc.add_slide(layout)` / `doc.add_slide(layout, position)` — queues
//!   [`PatchOp::PptxAddSlide`] (PPTX documents only).
//! - `doc.xml_patch(part, xpath, action[, operand])` — the RAW escape hatch:
//!   queues [`PatchOp::XmlPatch`] against ANY part of the attached document.
//!   FORMAT-AGNOSTIC (no format gate — the op is not format-specific); an
//!   ODF/PDF document refuses at `doc.commit()` with the executor's own
//!   code (`ODF-E-020` / `GP-I-005`) surfaced as `RHI-E-008` — the honest
//!   path. Actions (wire names): `"remove"` (no operand), `"append_child"` +
//!   an XML fragment string (single well-formed root), `"set_attr"` + a map
//!   of string attribute values (`#{ "attr": "value" }`). Unknown action
//!   strings and missing/mistyped operands refuse BEFORE queueing (an op
//!   that cannot apply is never queued). The XPath subset is strict — see
//!   the `adapters_ooxml::xml_patch` module docs for the grammar and the
//!   `OOX-E-075`…`079` refusal codes.
//! - `doc.pending()` — number of queued operations.
//! - `doc.commit()` — applies ALL queued ops as ONE atomic batch through the
//!   applier (multi-op transaction in one call), journals a `script-…` entry
//!   on success and returns its id. A refused batch surfaces as `RHI-E-008`
//!   and aborts the script (fail-fast; nothing partial is ever applied).
//!
//! Format gating is honest: a doc function called on the wrong format (or with no
//! document attached) refuses with `RHI-E-007`. ODF/PDF documents attached via
//! `--doc` are visible to `doc.pending()`/`doc.commit()` but every format-specific
//! structural function refuses (the W8 script API is OOXML-scoped; ODF op parity
//! is not part of the W8 script surface). The exception is `doc.xml_patch` —
//! format-AGNOSTIC by design (the raw op is not format-specific): it queues on
//! any attached document and an ODF/PDF refusal surfaces at `doc.commit()`
//! with the executor's own code (`ODF-E-020` / `GP-I-005`) as `RHI-E-008`.
//!
//! ## Diagnostic codes
//!
//! - `RHI-E-001` — Sandbox violation
//! - `RHI-W-001` — Script warning
//! - `RHI-E-002` — Script execution error
//! - `RHI-E-003` — Script too large
//! - `RHI-E-004` — Operation limit exceeded
//! - `RHI-E-005` — Call depth exceeded
//! - `RHI-E-006` — Wall-clock limit exceeded
//! - `RHI-E-007` — Doc function without an attached document / incompatible format /
//!   `apply_patch` path inconsistent with the attached document (W8)
//! - `RHI-E-008` — `doc.commit()` or `apply_patch` batch refused by the executor (W8)

use crate::diagnostics::Diagnostic;
use crate::diagnostics::Severity;
use crate::ir::{ElementId, IRDocument};
use crate::patch::{PatchOp, XmlPatchAction};
use crate::store::ContentStore;
use rhai::{Array, Dynamic, Engine, EvalAltResult, Map, Scope};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Sandbox configuration for script execution.
#[derive(Debug, Clone)]
pub struct ScriptConfig {
    /// Maximum number of evaluation steps (operations).
    pub max_operations: u64,
    /// Maximum script size in bytes.
    pub max_script_size: usize,
    /// Maximum call stack depth.
    pub max_call_depth: u32,
    /// Maximum wall-clock time in milliseconds.
    pub max_wall_clock_ms: u64,
}

impl Default for ScriptConfig {
    fn default() -> Self {
        Self {
            max_operations: 1_000_000,
            max_script_size: 512 * 1024, // 512 KB
            max_call_depth: 64,
            max_wall_clock_ms: 30_000, // 30 seconds
        }
    }
}

// ---------------------------------------------------------------------------
// Result
// ---------------------------------------------------------------------------

/// Result of a script execution.
#[derive(Debug, Clone)]
pub struct ScriptResult {
    /// Whether the script completed successfully without sandbox violations.
    pub success: bool,
    /// Standard output captured from the script (Rhai `print()` output).
    pub output: String,
    /// Number of patch operations the script ACTUALLY submitted — the
    /// doc-API queue (`doc.add_paragraph`/`doc.append`/`doc.add_slide`/
    /// `doc.xml_patch`, counted at queue time; refused calls never queue and
    /// are not counted; `doc.commit()` does not re-count them) plus the ops
    /// passed to the `apply_patch` host function (with a document attached:
    /// counted after strict parse succeeds; without one: best-effort lenient
    /// parse — 0 when unparseable).  Wave E4 (defect H5b): this is NOT the
    /// Rhai step cap ([`ScriptConfig::max_operations`]) — the pre-E4 echo
    /// reported the cap ("operations_used: 1000000" for a 2-op script).
    pub operations_used: u64,
    /// Journal entry IDs for any patches applied during execution.
    pub journal_ids: Vec<String>,
    /// Diagnostics produced during execution.
    pub diagnostics: Vec<Diagnostic>,
}

// ---------------------------------------------------------------------------
// Shared context passed to Rhai engine
// ---------------------------------------------------------------------------

/// In-memory blob store for sandboxed scripts.
struct StoreState {
    data: HashMap<String, Vec<u8>>,
    lru: Vec<String>,
    max_blobs: usize,
}

impl StoreState {
    fn new(max_blobs: usize) -> Self {
        Self {
            data: HashMap::new(),
            lru: Vec::new(),
            max_blobs,
        }
    }

    fn store(&mut self, data: &[u8]) -> String {
        let key = ContentStore::key(data);
        let already_exists = self.data.contains_key(&key);
        if !already_exists {
            // Evict LRU if at capacity
            while self.data.len() >= self.max_blobs && !self.lru.is_empty() {
                let evict_key = self.lru.remove(0);
                self.data.remove(&evict_key);
            }
            self.data.insert(key.clone(), data.to_vec());
            self.lru.push(key.clone());
        } else {
            // Move to end (most recently used)
            if let Some(pos) = self.lru.iter().position(|k| k == &key) {
                self.lru.remove(pos);
                self.lru.push(key.clone());
            }
        }
        key
    }

    fn retrieve(&mut self, key: &str) -> Result<Vec<u8>, String> {
        if let Some(data) = self.data.get(key) {
            if let Some(pos) = self.lru.iter().position(|k| k == key) {
                self.lru.remove(pos);
                self.lru.push(key.to_string());
            }
            Ok(data.clone())
        } else {
            Err(format!("blob not found: {}", key))
        }
    }
}

/// Shared context holding store, journal, and IR references.
struct SandboxShared {
    store: Mutex<StoreState>,
    /// Journal entry ids — SHARED with the attached [`ScriptDoc`] (W8) so that
    /// `doc.commit()` ids and `apply_patch` ids interleave in true order.
    journal_entries: Arc<Mutex<Vec<String>>>,
    ir_data: Mutex<Option<Vec<u8>>>,
    /// W8 follow-up (INV-2): the attached document's context, present when a
    /// doc with an applier is attached. Makes `host_apply_patch` execute for
    /// real instead of journaling the legacy stub entry; `None` (no document
    /// attached) keeps the legacy stub behavior byte-identical.
    doc_ctx: Option<DocContext>,
    /// Wave E4 (defect H5b): cumulative count of ops the script ACTUALLY
    /// submitted — SHARED with the attached [`ScriptDoc`]'s queue counter
    /// (same [`Arc`], the journal-sharing pattern) so `ScriptResult::
    /// operations_used` reflects doc-API queues + `apply_patch` host calls
    /// instead of the Rhai step cap.  `host_apply_patch` increments it; the
    /// doc-API side increments at queue time (see `ScriptDoc::enqueue`).
    ops_used: Arc<AtomicU64>,
}

/// The document context that makes `apply_patch` honest (W8 follow-up):
/// the applier + the attached document's path (as the host saw it).
struct DocContext {
    applier: Arc<dyn DocumentApplier>,
    /// The attached document's path; `apply_patch`'s first argument is a
    /// consistency check against this (trimmed string equality), not a
    /// selector. `None` when the host did not declare a path — then no
    /// consistency check is possible (v1 limitation, documented).
    path: Option<String>,
}

impl SandboxShared {
    fn with_journal(
        max_blobs: usize,
        journal: Arc<Mutex<Vec<String>>>,
        doc_ctx: Option<DocContext>,
        ops_used: Arc<AtomicU64>,
    ) -> Self {
        Self {
            store: Mutex::new(StoreState::new(max_blobs)),
            journal_entries: journal,
            ir_data: Mutex::new(None),
            doc_ctx,
            ops_used,
        }
    }
}

// ---------------------------------------------------------------------------
// Error helpers for Rhai closures
// ---------------------------------------------------------------------------

fn rhai_err(msg: impl Into<String>) -> Box<EvalAltResult> {
    let msg = msg.into();
    Box::new(EvalAltResult::ErrorSystem(
        msg.clone(),
        Box::new(std::io::Error::other(msg)),
    ))
}

// ---------------------------------------------------------------------------
// Host functions — registered with the Rhai engine
// ---------------------------------------------------------------------------

/// Host function: `store_put(data) -> key`
fn host_store_put(shared: &Arc<SandboxShared>, data: &str) -> Result<String, Box<EvalAltResult>> {
    let mut store = shared
        .store
        .lock()
        .map_err(|e| rhai_err(format!("store lock: {}", e)))?;
    Ok(store.store(data.as_bytes()))
}

/// Host function: `store_get(key) -> data_or_null`
/// Returns the blob data as a string, or "null" if not found.
fn host_store_get(shared: &Arc<SandboxShared>, key: &str) -> Result<String, Box<EvalAltResult>> {
    let mut store = shared
        .store
        .lock()
        .map_err(|e| rhai_err(format!("store lock: {}", e)))?;
    match store.retrieve(key) {
        Ok(data) => Ok(String::from_utf8_lossy(&data[..]).to_string()),
        Err(_) => Ok("null".to_string()),
    }
}

/// Host function: `ir_read() -> json_or_null`
/// Returns the IR document as a JSON string, or "null" if not set.
fn host_ir_read(shared: &Arc<SandboxShared>) -> Result<String, Box<EvalAltResult>> {
    let ir = shared
        .ir_data
        .lock()
        .map_err(|e| rhai_err(format!("ir lock: {}", e)))?;
    match ir.as_ref() {
        Some(bytes) => Ok(String::from_utf8_lossy(&bytes[..]).to_string()),
        None => Ok("null".to_string()),
    }
}

/// Host function: `ir_write(json_string) -> "ok"`
fn host_ir_write(
    shared: &Arc<SandboxShared>,
    json_str: &str,
) -> Result<String, Box<EvalAltResult>> {
    if serde_json::from_str::<serde_json::Value>(json_str).is_err() {
        return Err(rhai_err("ir_write: invalid JSON"));
    }
    let mut ir = shared
        .ir_data
        .lock()
        .map_err(|e| rhai_err(format!("ir lock: {}", e)))?;
    *ir = Some(json_str.as_bytes().to_vec());
    Ok("ok".to_string())
}

/// Host function: `apply_patch(path, ops_json) -> journal_id`.
///
/// W8 follow-up (INV-2): with a document attached (applier present in the
/// shared context) this EXECUTES the ops against the ATTACHED document —
/// `path` is a consistency check, not a selector (see the module docs).
/// Without an applier it remains the legacy store-scoped stub: journal a
/// content-hash entry WITHOUT executing anything (v1 limitation; pinned by
/// `test_apply_patch_records_journal` — the stub behavior is byte-identical).
fn host_apply_patch(
    shared: &Arc<SandboxShared>,
    path: &str,
    ops_json: &str,
) -> Result<String, Box<EvalAltResult>> {
    if let Some(ctx) = shared.doc_ctx.as_ref() {
        return host_apply_patch_with_doc(shared, ctx, path, ops_json);
    }
    // Legacy stub (UNCHANGED — no applier to execute against):
    // Wave E4 (defect H5b): count the ops the script SUBMITTED via a
    // best-effort LENIENT parse (`Vec<serde_json::Value>` — the stub itself
    // never parses ops, it only journals a content hash; a strict parse here
    // would change the stub's refusal behavior, which is pinned by
    // `test_apply_patch_records_journal`).  Unparseable input counts 0 —
    // documented best-effort: without an applier there is no real parse
    // stage to count against.
    let submitted = serde_json::from_str::<Vec<serde_json::Value>>(ops_json)
        .map(|v| v.len() as u64)
        .unwrap_or(0);
    shared.ops_used.fetch_add(submitted, Ordering::Relaxed);
    let hash = ContentStore::key(ops_json.as_bytes());
    let entry_id = format!("script-{}", &hash[..16.min(hash.len())]);
    let mut entries = shared
        .journal_entries
        .lock()
        .map_err(|e| rhai_err(format!("journal lock: {}", e)))?;
    entries.push(entry_id.clone());
    Ok(entry_id)
}

/// `host_apply_patch` with a document attached: consistency-check the path,
/// parse the ops, execute the batch through the applier, journal on success.
fn host_apply_patch_with_doc(
    shared: &Arc<SandboxShared>,
    ctx: &DocContext,
    path: &str,
    ops_json: &str,
) -> Result<String, Box<EvalAltResult>> {
    // (a) Consistency check: the path argument must name the attached document
    // (trimmed string equality — gp-core never touches the filesystem, so no
    // canonicalization; the host passes the real path through).
    if let Some(want) = ctx.path.as_deref() {
        if path.trim() != want.trim() {
            return Err(rhai_err(format!(
                "[RHI-E-007] apply_patch: path '{}' does not match the attached document '{}' — with a document attached, apply_patch executes against the ATTACHED document; the path argument is a consistency check, not a selector",
                path, want
            )));
        }
    }
    // (b) Parse the ops — an honest failure carrying the parser's message.
    // Strict payload validation (Wave E1 / defect H1): unknown top-level
    // payload keys refuse the whole batch with GP-E-012 diagnostics naming
    // the key AND the op, instead of serde silently ignoring them.
    let ops: Vec<PatchOp> = match crate::patch_payload::parse_ops_strict(ops_json) {
        Ok(ops) => ops,
        Err(crate::patch_payload::OpsError::UnknownFields(diags)) => {
            let detail = if diags.is_empty() {
                "the payload validator refused the batch (no diagnostics reported)".to_string()
            } else {
                diags
                    .iter()
                    .map(|d| d.message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            return Err(rhai_err(format!("[GP-E-012] apply_patch: {}", detail)));
        }
        Err(crate::patch_payload::OpsError::Malformed(e)) => {
            return Err(rhai_err(format!("apply_patch: invalid ops JSON: {}", e)));
        }
    };
    // Wave E4 (defect H5b): count the ops the script SUBMITTED — after the
    // strict parse succeeds (the batch really reached the applier), so a
    // refused batch still counts what the script queued (the refusal is the
    // executor's verdict, not a counting miss).
    shared
        .ops_used
        .fetch_add(ops.len() as u64, Ordering::Relaxed);
    // (c) Execute as ONE atomic batch through the same applier as doc.commit()
    // (the host applier stashes the output bytes in its sink for the CLI/MCP
    // to write).
    match ctx.applier.apply_batch(ops.clone()) {
        Ok(_bytes) => {
            // Journal with the SAME convention as doc.commit() — one
            // content-hash entry per applied batch.
            let json = serde_json::to_string(&ops).unwrap_or_default();
            let hash = ContentStore::key(json.as_bytes());
            let entry_id = format!("script-{}", &hash[..16.min(hash.len())]);
            let mut entries = shared
                .journal_entries
                .lock()
                .map_err(|e| rhai_err(format!("journal lock: {}", e)))?;
            entries.push(entry_id.clone());
            Ok(entry_id)
        }
        Err(diags) => {
            let detail = if diags.is_empty() {
                "the executor refused the batch (no diagnostics reported)".to_string()
            } else {
                diags
                    .iter()
                    .map(|d| format!("{}: {}", d.code, d.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            Err(rhai_err(format!("[RHI-E-008] apply_patch: {}", detail)))
        }
    }
}

/// Host function: `apply_revision_patch(path, diff_json, author) -> journal_id`
fn host_apply_revision_patch(
    shared: &Arc<SandboxShared>,
    _path: &str,
    diff_json: &str,
    _author: &str,
) -> Result<String, Box<EvalAltResult>> {
    let hash = ContentStore::key(diff_json.as_bytes());
    let entry_id = format!("script-rev-{}", &hash[..16.min(hash.len())]);
    let mut entries = shared
        .journal_entries
        .lock()
        .map_err(|e| rhai_err(format!("journal lock: {}", e)))?;
    entries.push(entry_id.clone());
    Ok(entry_id)
}

// ---------------------------------------------------------------------------
// W8 — Document API (the scripting half of the escape hatch)
// ---------------------------------------------------------------------------

/// Host-provided document access for the `script` tool's document API (W8).
///
/// gp-core never touches the filesystem: the host (CLI/MCP) reads the document,
/// implements this trait, and [`ScriptDoc`] queues structural [`PatchOp`]s that
/// are applied as ONE atomic batch per `doc.commit()` call.
pub trait DocumentApplier: Send + Sync {
    /// Apply `ops` as a single batch to the attached document.
    ///
    /// Returns the new document bytes on success; on refusal returns the
    /// executor's diagnostics (the batch is all-or-nothing — a refused batch
    /// never produces output).
    fn apply_batch(&self, ops: Vec<PatchOp>) -> Result<Vec<u8>, Vec<Diagnostic>>;
}

/// The document handle exposed to scripts as the global `doc` (W8).
///
/// Thin `Arc` wrapper with interior mutability. Methods are registered as Rhai
/// functions with `&mut ScriptDoc` receivers — the dispatch pattern verified
/// against rhai 1.26 for scope-pushed custom types (bare function name +
/// receiver first argument; `Type::method` names do NOT resolve for method
/// calls).
#[derive(Clone)]
pub struct ScriptDoc {
    shared: Arc<DocShared>,
}

struct DocShared {
    applier: Option<Arc<dyn DocumentApplier>>,
    /// Format tag of the attached document ("docx"/"xlsx"/"pptx"/"odt"/…;
    /// "" when none). Gates the structural functions.
    format: String,
    /// Journal-id list — SHARED with the script run's [`SandboxShared`] so
    /// commit ids and `apply_patch` ids interleave in true order.
    journal: Arc<Mutex<Vec<String>>>,
    /// Wave E4 (defect H5b): cumulative count of ops queued through the doc
    /// API — SHARED with the script run's [`SandboxShared`] (same [`Arc`]).
    /// Incremented per op in [`ScriptDoc::enqueue`]; refused calls never
    /// queue and are not counted; `commit()` does not increment (its ops
    /// were counted at queue time).  Echoed as `ScriptResult::
    /// operations_used`.
    ops_queued: Arc<AtomicU64>,
    /// Queued structural ops awaiting `doc.commit()`.
    queue: Mutex<Vec<PatchOp>>,
    /// XLSX only: the next 1-based row `append` writes to (host-initialized
    /// from the workbook's first-sheet extent).
    next_row: Mutex<usize>,
    /// XLSX only: worksheet part URI `append` targets (first sheet in
    /// workbook order).
    sheet_part: Option<String>,
    /// The attached document's path (as the host saw it) — the consistency
    /// check for `apply_patch` (W8 follow-up, INV-2); `None` when the host
    /// did not declare one.
    path: Option<String>,
}

/// The action operand of [`ScriptDoc::xml_patch`] (W8 follow-up): what the
/// fourth argument carries after the action string.
enum XmlPatchOperand<'a> {
    /// No operand (`remove`).
    None,
    /// The XML fragment (`append_child`).
    Xml(&'a str),
    /// The attribute map (`set_attr`) — string values only (the DOM stores
    /// attribute values as strings; no silent coercion).
    Attrs(BTreeMap<String, String>),
}

impl ScriptDoc {
    /// Build a doc handle.
    ///
    /// `format` gates the structural functions; `next_row` is the first free
    /// 1-based row for `append` (XLSX); `sheet_part` is the worksheet part URI
    /// `append` targets (XLSX); `path` is the attached document's path — the
    /// consistency check for `apply_patch` (W8 follow-up, INV-2).
    pub fn new(
        applier: Option<Arc<dyn DocumentApplier>>,
        format: impl Into<String>,
        next_row: usize,
        sheet_part: Option<String>,
        path: Option<String>,
    ) -> Self {
        Self {
            shared: Arc::new(DocShared {
                applier,
                format: format.into(),
                journal: Arc::new(Mutex::new(Vec::new())),
                ops_queued: Arc::new(AtomicU64::new(0)),
                queue: Mutex::new(Vec::new()),
                next_row: Mutex::new(next_row),
                sheet_part,
                path,
            }),
        }
    }

    /// Wave E4 (defect H5b): the cumulative doc-API queue counter, shared
    /// with the script run's [`SandboxShared`] so `ScriptResult::
    /// operations_used` reports the REAL submitted-op count.
    pub fn ops_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.shared.ops_queued)
    }

    /// A doc handle with no applier — every doc function refuses with
    /// `RHI-E-007` (honest, registered — never a silent no-op).
    pub fn empty() -> Self {
        Self::new(None, "", 0, None, None)
    }

    /// The journal-id list shared with the script run (commit ids land here).
    pub fn journal(&self) -> Arc<Mutex<Vec<String>>> {
        Arc::clone(&self.shared.journal)
    }

    /// The attached document's context for `apply_patch` honesty (W8
    /// follow-up): applier + declared path. `None` when no document is
    /// attached (the legacy stub path).
    fn doc_context(&self) -> Option<DocContext> {
        self.shared.applier.as_ref().map(|applier| DocContext {
            applier: Arc::clone(applier),
            path: self.shared.path.clone(),
        })
    }

    /// Number of queued (uncommitted) ops — Rust-side introspection.
    pub fn queued(&self) -> usize {
        self.shared
            .queue
            .lock()
            .expect("script doc queue lock poisoned")
            .len()
    }

    // --- Rhai-facing implementations (&mut receivers; state behind locks) ---

    /// `doc.add_paragraph(anchor, text[, style])` — queue a DocxAddParagraph.
    fn add_paragraph(
        &mut self,
        anchor: &str,
        text: &str,
        style: Option<&str>,
    ) -> Result<usize, Box<EvalAltResult>> {
        self.require_format("doc.add_paragraph", "docx")?;
        if anchor.is_empty() {
            return Err(rhai_err(
                "doc.add_paragraph: anchor must not be empty (e.g. \"para:0\")",
            ));
        }
        let op = PatchOp::DocxAddParagraph {
            anchor: ElementId::from_str(anchor),
            content: text.to_string(),
            // An empty style string means "no style" (the 2-arg overload).
            style: style.map(|s| s.to_string()).filter(|s| !s.is_empty()),
            runs: None,
        };
        Ok(self.enqueue(op))
    }

    /// `doc.append([v1, v2, ...])` — queue one XmlPatch append_child adding a
    /// whole `<row>` to the workbook's first sheet (XLSX only).
    fn append(&mut self, values: Array) -> Result<usize, Box<EvalAltResult>> {
        self.require_format("doc.append", "xlsx")?;
        let part = self.shared.sheet_part.clone().ok_or_else(|| {
            rhai_err("[RHI-E-007] doc.append: no worksheet part resolved for the attached workbook")
        })?;
        let row = *self
            .shared
            .next_row
            .lock()
            .expect("script doc next_row lock poisoned");
        let row_xml = build_row_xml(row, &values)?;
        *self
            .shared
            .next_row
            .lock()
            .expect("script doc next_row lock poisoned") = row + 1;
        let op = PatchOp::XmlPatch {
            part,
            xpath: "//sheetData".to_string(),
            action: XmlPatchAction::AppendChild,
            xml: Some(row_xml),
            attrs: None,
        };
        Ok(self.enqueue(op))
    }

    /// `doc.add_slide(layout[, position])` — queue a PptxAddSlide.
    fn add_slide(
        &mut self,
        layout: &str,
        position: Option<usize>,
    ) -> Result<usize, Box<EvalAltResult>> {
        self.require_format("doc.add_slide", "pptx")?;
        if layout.is_empty() {
            return Err(rhai_err(
                "doc.add_slide: layout_ref must not be empty (e.g. \"0\" for the first layout)",
            ));
        }
        let op = PatchOp::PptxAddSlide {
            layout_ref: layout.to_string(),
            position,
        };
        Ok(self.enqueue(op))
    }

    /// `doc.xml_patch(part, xpath, action[, operand])` — queue the raw
    /// XmlPatch escape hatch (W8 follow-up).
    ///
    /// FORMAT-AGNOSTIC: no format gate (the op is not format-specific — an
    /// ODF/PDF document refuses at `doc.commit()` with the executor's own
    /// code, the honest path). Requires an attached document (applier), else
    /// `RHI-E-007`. Unknown action strings and missing/mistyped operands
    /// refuse BEFORE queueing — an op that cannot apply is never queued.
    /// `part`/`xpath` are NOT validated here: the executor refuses a missing
    /// part (`OOX-E-075`) or a malformed xpath (`OOX-E-077`) at commit time
    /// with its own registered codes.
    fn xml_patch(
        &mut self,
        part: &str,
        xpath: &str,
        action: &str,
        operand: XmlPatchOperand<'_>,
    ) -> Result<usize, Box<EvalAltResult>> {
        if self.shared.applier.is_none() {
            return Err(rhai_err(
                "[RHI-E-007] doc.xml_patch: no document attached — pass --doc <path>",
            ));
        }
        let op = match action {
            "remove" => {
                if !matches!(operand, XmlPatchOperand::None) {
                    return Err(rhai_err(
                        "doc.xml_patch: remove takes no operand — call doc.xml_patch(part, xpath, \"remove\")",
                    ));
                }
                PatchOp::XmlPatch {
                    part: part.to_string(),
                    xpath: xpath.to_string(),
                    action: XmlPatchAction::Remove,
                    xml: None,
                    attrs: None,
                }
            }
            "append_child" => {
                let xml = match operand {
                    XmlPatchOperand::Xml(s) => {
                        if s.is_empty() {
                            return Err(rhai_err(
                                "doc.xml_patch: append_child requires a non-empty xml fragment operand",
                            ));
                        }
                        s
                    }
                    XmlPatchOperand::Attrs(_) => {
                        return Err(rhai_err(
                            "doc.xml_patch: append_child requires a string xml operand (got a map — use \"set_attr\" for attributes)",
                        ));
                    }
                    XmlPatchOperand::None => {
                        return Err(rhai_err(
                            "doc.xml_patch: append_child requires an xml fragment operand — call doc.xml_patch(part, xpath, \"append_child\", xml)",
                        ));
                    }
                };
                PatchOp::XmlPatch {
                    part: part.to_string(),
                    xpath: xpath.to_string(),
                    action: XmlPatchAction::AppendChild,
                    xml: Some(xml.to_string()),
                    attrs: None,
                }
            }
            "set_attr" => {
                let attrs = match operand {
                    XmlPatchOperand::Attrs(m) => {
                        if m.is_empty() {
                            return Err(rhai_err(
                                "doc.xml_patch: set_attr requires a non-empty attrs operand — call doc.xml_patch(part, xpath, \"set_attr\", #{ \"attr\": \"value\" })",
                            ));
                        }
                        m
                    }
                    XmlPatchOperand::Xml(_) => {
                        return Err(rhai_err(
                            "doc.xml_patch: set_attr requires a map/table attrs operand of string values (got a string — use \"append_child\" for XML)",
                        ));
                    }
                    XmlPatchOperand::None => {
                        return Err(rhai_err(
                            "doc.xml_patch: set_attr requires an attrs operand — call doc.xml_patch(part, xpath, \"set_attr\", #{ \"attr\": \"value\" })",
                        ));
                    }
                };
                PatchOp::XmlPatch {
                    part: part.to_string(),
                    xpath: xpath.to_string(),
                    action: XmlPatchAction::SetAttr,
                    xml: None,
                    attrs: Some(attrs),
                }
            }
            other => {
                return Err(rhai_err(format!(
                    "doc.xml_patch: unknown action '{}' (expected \"remove\", \"append_child\" or \"set_attr\")",
                    other
                )));
            }
        };
        Ok(self.enqueue(op))
    }

    /// `doc.commit()` — apply ALL queued ops as ONE atomic batch through the
    /// applier; journal a `script-…` entry on success and return its id.
    /// A refused batch surfaces as `RHI-E-008` and aborts the script
    /// (fail-fast; nothing partial is ever applied — the queue stays intact).
    fn commit(&mut self) -> Result<String, Box<EvalAltResult>> {
        let applier = self.shared.applier.as_ref().ok_or_else(|| {
            rhai_err("[RHI-E-007] doc.commit: no document attached — pass --doc <path>")
        })?;
        let ops = self
            .shared
            .queue
            .lock()
            .expect("script doc queue lock poisoned")
            .clone();
        if ops.is_empty() {
            return Ok("no operations pending".to_string());
        }
        match applier.apply_batch(ops.clone()) {
            Ok(_bytes) => {
                self.shared
                    .queue
                    .lock()
                    .expect("script doc queue lock poisoned")
                    .clear();
                let json = serde_json::to_string(&ops).unwrap_or_default();
                let hash = ContentStore::key(json.as_bytes());
                let entry_id = format!("script-{}", &hash[..16.min(hash.len())]);
                self.shared
                    .journal
                    .lock()
                    .expect("script doc journal lock poisoned")
                    .push(entry_id.clone());
                Ok(entry_id)
            }
            Err(diags) => {
                let detail = if diags.is_empty() {
                    "the executor refused the batch (no diagnostics reported)".to_string()
                } else {
                    diags
                        .iter()
                        .map(|d| format!("{}: {}", d.code, d.message))
                        .collect::<Vec<_>>()
                        .join("; ")
                };
                Err(rhai_err(format!("[RHI-E-008] doc.commit: {}", detail)))
            }
        }
    }

    /// `doc.pending()` — number of queued ops.
    fn pending(&mut self) -> usize {
        self.queued()
    }

    fn enqueue(&mut self, op: PatchOp) -> usize {
        let mut q = self
            .shared
            .queue
            .lock()
            .expect("script doc queue lock poisoned");
        q.push(op);
        // Wave E4 (defect H5b): count the op at QUEUE time — refused calls
        // (which return before `enqueue`) never count, and `commit()` does
        // not re-count (its ops were counted here).
        self.shared.ops_queued.fetch_add(1, Ordering::Relaxed);
        q.len()
    }

    fn require_format(&self, fn_name: &str, want: &str) -> Result<(), Box<EvalAltResult>> {
        if self.shared.applier.is_none() {
            return Err(rhai_err(format!(
                "[RHI-E-007] {}: no document attached — pass --doc <path>",
                fn_name
            )));
        }
        if self.shared.format != want {
            return Err(rhai_err(format!(
                "[RHI-E-007] {}: document format is '{}', operation requires '{}'",
                fn_name, self.shared.format, want
            )));
        }
        Ok(())
    }
}

/// Column letters for `append` (inverse of `adapters_ooxml::xlsx::col_to_index`):
/// 0 → "A", 25 → "Z", 26 → "AA", 701 → "ZZ", 702 → "AAA" (bijective base-26).
fn col_letter(idx: usize) -> String {
    let mut n = idx + 1;
    let mut s = String::new();
    while n > 0 {
        n -= 1;
        s.insert(0, (b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    s
}

/// Escape XML text content (`&`, `<`, `>`). Attribute values built by this
/// module are cell references (safe characters by construction).
fn xml_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// XML 1.0 character validity for content (the ranges that may appear).
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&c)
        || ('\u{E000}'..='\u{FFFD}').contains(&c)
        || c >= '\u{10000}'
}

fn check_xml_string(s: &str, index: usize) -> Result<(), Box<EvalAltResult>> {
    if let Some(c) = s.chars().find(|c| !is_xml_char(*c)) {
        return Err(rhai_err(format!(
            "doc.append: string at index {} contains character U+{:04X}, which is not valid in XML 1.0",
            index, c as u32
        )));
    }
    Ok(())
}

/// Build the `<row>` XML for `append` at 1-based `row` from Rhai values.
///
/// Value mapping: int/float → numeric `<v>` cell (non-finite floats refused —
/// Excel has no NaN/Inf cell); bool → `t="b"` cell; string/char →
/// `t="inlineStr"` cell with escaped content (XML-invalid control characters
/// refused). Any other value type is refused — never silently coerced.
fn build_row_xml(row: usize, values: &[Dynamic]) -> Result<String, Box<EvalAltResult>> {
    let mut cells = String::new();
    for (i, v) in values.iter().enumerate() {
        let r = format!("{}{}", col_letter(i), row);
        if v.is_int() {
            let n = v.as_int().map_err(|e| {
                rhai_err(format!("doc.append: int read failed at index {}: {}", i, e))
            })?;
            cells.push_str(&format!(r#"<c r="{}"><v>{}</v></c>"#, r, n));
        } else if v.is_float() {
            let f = v.as_float().map_err(|e| {
                rhai_err(format!(
                    "doc.append: float read failed at index {}: {}",
                    i, e
                ))
            })?;
            if !f.is_finite() {
                return Err(rhai_err(format!(
                    "doc.append: float value at index {} is not finite — Excel has no NaN/Inf cell",
                    i
                )));
            }
            cells.push_str(&format!(r#"<c r="{}"><v>{}</v></c>"#, r, f));
        } else if v.is_bool() {
            let b = v.as_bool().map_err(|e| {
                rhai_err(format!(
                    "doc.append: bool read failed at index {}: {}",
                    i, e
                ))
            })?;
            cells.push_str(&format!(
                r#"<c r="{}" t="b"><v>{}</v></c>"#,
                r,
                if b { 1 } else { 0 }
            ));
        } else if v.is_string() {
            let s: String = v.clone().try_cast().ok_or_else(|| {
                rhai_err(format!("doc.append: string read failed at index {}", i))
            })?;
            check_xml_string(&s, i)?;
            cells.push_str(&format!(
                r#"<c r="{}" t="inlineStr"><is><t>{}</t></is></c>"#,
                r,
                xml_escape_text(&s)
            ));
        } else if v.is_char() {
            let c: char = v
                .clone()
                .try_cast()
                .ok_or_else(|| rhai_err(format!("doc.append: char read failed at index {}", i)))?;
            if !is_xml_char(c) {
                return Err(rhai_err(format!(
                    "doc.append: char at index {} is not valid in XML 1.0",
                    i
                )));
            }
            cells.push_str(&format!(
                r#"<c r="{}" t="inlineStr"><is><t>{}</t></is></c>"#,
                r,
                xml_escape_text(&c.to_string())
            ));
        } else {
            return Err(rhai_err(format!(
                "doc.append: unsupported value type at index {} (expected int, float, bool, string or char)",
                i
            )));
        }
    }
    Ok(format!(r#"<row r="{}">{}</row>"#, row, cells))
}

// ---------------------------------------------------------------------------
// Main entry point
// ---------------------------------------------------------------------------

/// Run a Rhai script with the given configuration and context (no document).
///
/// The `doc` global is still registered — every doc function refuses with
/// `RHI-E-007` ("no document attached"), which is the honest, registered error
/// for scripts that assume a document without one being passed.
pub fn run_script(
    config: &ScriptConfig,
    script_source: &str,
    initial_ir: Option<&IRDocument>,
    max_blobs: usize,
) -> ScriptResult {
    run_script_with_doc(config, script_source, initial_ir, max_blobs, None)
}

/// Run a Rhai script with an optional attached document (W8 document API).
///
/// The `doc` global is ALWAYS registered: without an applier every doc
/// function refuses with `RHI-E-007` (honest, registered — never a silent
/// no-op and never a cryptic "unknown variable"). With an applier, the
/// structural functions queue ops and `doc.commit()` applies them as one
/// atomic batch (see the module docs).
pub fn run_script_with_doc(
    config: &ScriptConfig,
    script_source: &str,
    initial_ir: Option<&IRDocument>,
    max_blobs: usize,
    doc: Option<ScriptDoc>,
) -> ScriptResult {
    // Check script size limit
    if script_source.len() > config.max_script_size {
        return ScriptResult {
            success: false,
            output: String::new(),
            operations_used: 0,
            journal_ids: Vec::new(),
            diagnostics: vec![diagnostic_size_exceeded(
                script_source.len(),
                config.max_script_size,
            )],
        };
    }

    // Build shared context — the journal list is SHARED with the doc handle so
    // commit ids and apply_patch ids interleave in true order.  The doc
    // context (applier + path) travels with it so `apply_patch` can execute
    // for real when a document is attached (W8 follow-up, INV-2); with no
    // document it stays `None` and `apply_patch` keeps the legacy stub.
    // Wave E4 (defect H5b): the doc handle's queue counter is shared into the
    // sandbox context (the journal-sharing pattern) so `apply_patch` host
    // calls and doc-API queues accumulate into ONE `operations_used` count.
    let doc_handle = doc.unwrap_or_else(ScriptDoc::empty);
    let ops_used = doc_handle.ops_counter();
    let shared = Arc::new(SandboxShared::with_journal(
        max_blobs,
        doc_handle.journal(),
        doc_handle.doc_context(),
        Arc::clone(&ops_used),
    ));

    // Set IR if provided
    if let Some(ir) = initial_ir {
        if let Ok(json) = serde_json::to_vec(ir) {
            let mut ir_data = shared.ir_data.lock().unwrap();
            *ir_data = Some(json);
        }
    }

    // Create the Rhai engine with sandbox features
    let mut engine = Engine::new();

    // Apply sandbox limits
    engine.set_max_operations(config.max_operations);
    engine.set_max_call_levels(config.max_call_depth as usize);

    // Register host functions with shared context (clone Arc for each closure)
    let s = Arc::clone(&shared);
    engine.register_fn("store_put", move |data: &str| host_store_put(&s, data));

    let s = Arc::clone(&shared);
    engine.register_fn("store_get", move |key: &str| host_store_get(&s, key));

    let s = Arc::clone(&shared);
    engine.register_fn("ir_read", move || host_ir_read(&s));

    let s = Arc::clone(&shared);
    engine.register_fn("ir_write", move |json: &str| host_ir_write(&s, json));

    let s = Arc::clone(&shared);
    engine.register_fn("apply_patch", move |path: &str, ops: &str| {
        host_apply_patch(&s, path, ops)
    });

    let s = Arc::clone(&shared);
    engine.register_fn(
        "apply_revision_patch",
        move |path: &str, diff: &str, author: &str| {
            host_apply_revision_patch(&s, path, diff, author)
        },
    );

    // W8 — register the document API on the `doc` global (bare function names
    // with a `&mut ScriptDoc` receiver: the rhai 1.26 method-dispatch pattern
    // for scope-pushed custom types; overloads resolve by arity).
    engine.register_type::<ScriptDoc>();
    // NOTE: rhai's Dynamic has no From<usize> — queue-depth results are cast
    // to i64 (rhai's native int) at the registration boundary.
    engine.register_fn(
        "add_paragraph",
        |d: &mut ScriptDoc, anchor: &str, text: &str| -> Result<i64, Box<EvalAltResult>> {
            d.add_paragraph(anchor, text, None).map(|n| n as i64)
        },
    );
    engine.register_fn(
        "add_paragraph",
        |d: &mut ScriptDoc,
         anchor: &str,
         text: &str,
         style: &str|
         -> Result<i64, Box<EvalAltResult>> {
            d.add_paragraph(anchor, text, Some(style)).map(|n| n as i64)
        },
    );
    engine.register_fn(
        "append",
        |d: &mut ScriptDoc, values: Array| -> Result<i64, Box<EvalAltResult>> {
            d.append(values).map(|n| n as i64)
        },
    );
    engine.register_fn(
        "add_slide",
        |d: &mut ScriptDoc, layout: &str| -> Result<i64, Box<EvalAltResult>> {
            d.add_slide(layout, None).map(|n| n as i64)
        },
    );
    engine.register_fn(
        "add_slide",
        |d: &mut ScriptDoc, layout: &str, position: i64| -> Result<i64, Box<EvalAltResult>> {
            if position < 0 {
                return Err(rhai_err(
                    "doc.add_slide: position must be >= 0 (0-based insert index in sldIdLst)",
                ));
            }
            d.add_slide(layout, Some(position as usize))
                .map(|n| n as i64)
        },
    );
    // W8 follow-up — the raw escape hatch binding: three overloads resolve by
    // arity (remove) and by fourth-argument type (fragment string vs attrs
    // map).  Attribute values are strings only — the DOM stores attribute
    // values as strings, so there is nothing honest to coerce.
    engine.register_fn(
        "xml_patch",
        |d: &mut ScriptDoc,
         part: &str,
         xpath: &str,
         action: &str|
         -> Result<i64, Box<EvalAltResult>> {
            d.xml_patch(part, xpath, action, XmlPatchOperand::None)
                .map(|n| n as i64)
        },
    );
    engine.register_fn(
        "xml_patch",
        |d: &mut ScriptDoc,
         part: &str,
         xpath: &str,
         action: &str,
         xml: &str|
         -> Result<i64, Box<EvalAltResult>> {
            d.xml_patch(part, xpath, action, XmlPatchOperand::Xml(xml))
                .map(|n| n as i64)
        },
    );
    engine.register_fn(
        "xml_patch",
        |d: &mut ScriptDoc,
         part: &str,
         xpath: &str,
         action: &str,
         attrs: Map|
         -> Result<i64, Box<EvalAltResult>> {
            let mut map = BTreeMap::new();
            for (k, v) in attrs {
                let s: String = v.clone().try_cast().ok_or_else(|| {
                    rhai_err(format!(
                        "doc.xml_patch: attrs values must be strings (key '{}' has type '{}')",
                        k.as_str(),
                        v.type_name()
                    ))
                })?;
                map.insert(k.as_str().to_string(), s);
            }
            d.xml_patch(part, xpath, action, XmlPatchOperand::Attrs(map))
                .map(|n| n as i64)
        },
    );
    engine.register_fn("commit", |d: &mut ScriptDoc| d.commit());
    engine.register_fn("pending", |d: &mut ScriptDoc| -> i64 { d.pending() as i64 });

    // Capture print() output by overriding the print function
    let output = Arc::new(Mutex::new(String::new()));
    let output_clone = Arc::clone(&output);
    engine.on_print(move |msg: &str| {
        let mut out = output_clone.lock().unwrap();
        out.push_str(msg);
        out.push('\n');
    });

    // Evaluate the script with the doc handle in scope
    let mut scope = Scope::new();
    scope.push("doc", doc_handle);
    let result: Result<Dynamic, Box<EvalAltResult>> =
        engine.eval_with_scope(&mut scope, script_source);

    // Collect output
    let output_str = match Arc::try_unwrap(output) {
        Ok(mutex) => mutex.into_inner().unwrap_or_default(),
        Err(rc) => (*rc.lock().unwrap()).clone(),
    };

    // Collect journal IDs
    let journal_ids = match shared.journal_entries.lock() {
        Ok(entries) => entries.clone(),
        Err(_) => Vec::new(),
    };

    // Wave E4 (defect H5b): the REAL submitted-op count (doc-API queues +
    // `apply_patch` host calls) — NOT the Rhai step cap.  Read after eval:
    // every counting site (ScriptDoc::enqueue, host_apply_patch) has run by
    // then.
    let operations_used = ops_used.load(Ordering::Relaxed);

    match result {
        Ok(dynamic) => {
            let output_val = dynamic.to_string();
            ScriptResult {
                success: true,
                output: if output_val.is_empty() || output_val == "()" {
                    output_str
                } else {
                    format!("{}\n{}", output_str, output_val)
                },
                operations_used,
                journal_ids,
                diagnostics: Vec::new(),
            }
        }
        Err(e) => {
            let err_msg = format!("{}", e);
            let diag = if let Some(detail) = code_detail(&err_msg, "GP-E-012") {
                diagnostic_unknown_field(&detail)
            } else if let Some(detail) = code_detail(&err_msg, "RHI-E-007") {
                diagnostic_doc_required(&detail)
            } else if let Some(detail) = code_detail(&err_msg, "RHI-E-008") {
                diagnostic_commit_failed(&detail)
            } else if err_msg.contains("sandbox") || err_msg.contains("denied") {
                diagnostic_sandbox_violation(&err_msg)
            } else {
                diagnostic_script_error(&err_msg)
            };
            ScriptResult {
                success: false,
                output: output_str,
                operations_used,
                journal_ids,
                diagnostics: vec![diag],
            }
        }
    }
}

/// Extract the detail text after a `[CODE] ` token in a Rhai error message.
///
/// The doc-API host functions prefix their refusals with the registered
/// diagnostic code so [`run_script_with_doc`] can map them to the matching
/// `RHI-E-007`/`RHI-E-008`/`GP-E-012` diagnostics instead of the generic
/// script error.
fn code_detail(msg: &str, code: &str) -> Option<String> {
    let token = format!("[{}]", code);
    let idx = msg.find(&token)? + token.len();
    let detail = msg[idx..].trim();
    if detail.is_empty() {
        None
    } else {
        Some(detail.to_string())
    }
}

// ---------------------------------------------------------------------------
// Diagnostic helpers
// ---------------------------------------------------------------------------

fn diagnostic_sandbox_violation(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-001",
        Severity::Error,
        format!("Sandbox violation: {} — operation denied", detail),
    )
}

fn diagnostic_script_error(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-002",
        Severity::Error,
        format!("Script execution error: {}", detail),
    )
}

/// W8 — a doc function ran without an attached document or on the wrong format.
/// Message shape matches the registered `RHI-E-007` description.
fn diagnostic_doc_required(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-007",
        Severity::Error,
        format!(
            "Script operation requires an attached document (--doc) or an incompatible document format: {}",
            detail
        ),
    )
}

/// W8 — `doc.commit()` was refused by the executor (batch all-or-nothing).
/// Message shape matches the registered `RHI-E-008` description.
fn diagnostic_commit_failed(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-008",
        Severity::Error,
        format!(
            "Script transaction commit failed — the executor refused the batch: {}",
            detail
        ),
    )
}

/// Wave E1 — an op batch carried unknown top-level payload keys (defect H1).
/// The validator is format-neutral and lives in gp-core, so the refusal
/// carries the registered `GP-E-012` code (not a RHI- code).  The message
/// keeps the validator's per-key naming: `unknown field '<key>' in op
/// '<variant>'`.
fn diagnostic_unknown_field(detail: &str) -> Diagnostic {
    Diagnostic::new(
        "GP-E-012",
        Severity::Error,
        format!("Unknown payload field in op batch: {}", detail),
    )
}

fn diagnostic_size_exceeded(actual: usize, max: usize) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-003",
        Severity::Error,
        format!("Script too large: {} bytes (max: {} bytes)", actual, max),
    )
}

#[allow(dead_code)]
fn diagnostic_op_limit(exceeded: u64, max: u64) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-004",
        Severity::Error,
        format!(
            "Script exceeded operation limit: {} operations (max: {})",
            exceeded, max
        ),
    )
}

#[allow(dead_code)]
fn diagnostic_depth_limit(exceeded: u32, max: u32) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-005",
        Severity::Error,
        format!("Script exceeded call depth: {} (max: {})", exceeded, max),
    )
}

#[allow(dead_code)]
fn diagnostic_wall_clock_limit(exceeded_ms: u64, max_ms: u64) -> Diagnostic {
    Diagnostic::new(
        "RHI-E-006",
        Severity::Error,
        format!(
            "Script exceeded wall-clock limit: {}ms (max: {}ms)",
            exceeded_ms, max_ms
        ),
    )
}

/// Get journal entry IDs from a completed script execution.
pub fn script_journal_ids(result: &ScriptResult) -> &[String] {
    &result.journal_ids
}

/// Check if a script result has sandbox violations.
pub fn has_sandbox_violations(result: &ScriptResult) -> bool {
    result.diagnostics.iter().any(|d| d.code == "RHI-E-001")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::TaggedNode;

    /// test_config_defaults — default limits are reasonable.
    #[test]
    fn test_config_defaults() {
        let config = ScriptConfig::default();
        assert!(config.max_operations > 0);
        assert!(config.max_script_size > 0);
        assert!(config.max_call_depth > 0);
        assert!(config.max_wall_clock_ms > 0);
    }

    /// test_rejects_oversized_script — scripts exceeding size limit are rejected.
    #[test]
    fn test_rejects_oversized_script() {
        let config = ScriptConfig {
            max_script_size: 10,
            ..ScriptConfig::default()
        };
        let result = run_script(&config, "this script is way too long", None, 100);
        assert!(!result.success);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RHI-E-003");
    }

    /// test_empty_script_succeeds — empty script runs successfully.
    #[test]
    fn test_empty_script_succeeds() {
        let config = ScriptConfig::default();
        let result = run_script(&config, "", None, 100);
        assert!(result.success);
        assert!(result.diagnostics.is_empty());
    }

    /// test_simple_expression — simple Rhai expressions evaluate.
    #[test]
    fn test_simple_expression() {
        let config = ScriptConfig::default();
        let result = run_script(&config, "1 + 2", None, 100);
        assert!(result.success);
        assert_eq!(result.output.trim(), "3");
    }

    /// test_string_operations — string operations work in sandbox.
    #[test]
    fn test_string_operations() {
        let config = ScriptConfig::default();
        let result = run_script(&config, r#""hello " + "world""#, None, 100);
        assert!(result.success);
        assert_eq!(result.output.trim(), "hello world");
    }

    /// test_diagnostic_codes_valid — all RHI codes match the pattern.
    #[test]
    fn test_diagnostic_codes_valid() {
        use crate::diagnostics::is_valid_code_pattern;
        assert!(is_valid_code_pattern("RHI-E-001"));
        assert!(is_valid_code_pattern("RHI-W-001"));
        assert!(is_valid_code_pattern("RHI-E-002"));
        assert!(is_valid_code_pattern("RHI-E-003"));
        assert!(is_valid_code_pattern("RHI-E-004"));
        assert!(is_valid_code_pattern("RHI-E-005"));
        assert!(is_valid_code_pattern("RHI-E-006"));
    }

    /// test_diagnostic_codes_registered — codes exist in the global registry.
    #[test]
    fn test_diagnostic_codes_registered() {
        for code in &[
            "RHI-E-001",
            "RHI-W-001",
            "RHI-E-002",
            "RHI-E-003",
            "RHI-E-004",
            "RHI-E-005",
            "RHI-E-006",
        ] {
            let entry = crate::diagnostics::get_code(code);
            assert!(
                entry.is_some(),
                "Diagnostic code {} not found in registry",
                code
            );
        }
    }

    /// test_store_put_get — sandboxed store works for put/get.
    #[test]
    fn test_store_put_get() {
        let config = ScriptConfig::default();
        let script = r#"
            let key = store_put("hello world");
            let retrieved = store_get(key);
            retrieved;
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert_eq!(result.output.trim(), "hello world");
    }

    /// test_ir_write_read — sandboxed IR store works for write/read.
    #[test]
    fn test_ir_write_read() {
        let config = ScriptConfig::default();
        let script = r#"
            let data = "{\"title\":\"test\"}";
            ir_write(data);
            let read_back = ir_read();
            read_back;
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert!(result.output.contains("test"));
    }

    /// test_apply_patch_records_journal — apply_patch adds journal entry IDs.
    #[test]
    fn test_apply_patch_records_journal() {
        let config = ScriptConfig::default();
        let script = r#"
            let id = apply_patch("doc.docx", "[{\"op\":\"replace\"}]");
            id;
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert!(!result.journal_ids.is_empty());
        assert!(result.journal_ids[0].starts_with("script-"));
    }

    /// test_apply_revision_patch_records_journal — revision patch also journals.
    #[test]
    fn test_apply_revision_patch_records_journal() {
        let config = ScriptConfig::default();
        let script = r#"
            let id = apply_revision_patch("doc.docx", "{\"ins\":\"new\"}", "author");
            id;
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert!(!result.journal_ids.is_empty());
        assert!(result.journal_ids[0].starts_with("script-rev-"));
    }

    /// test_script_error_on_syntax_error — bad syntax produces error.
    #[test]
    fn test_script_error_on_syntax_error() {
        let config = ScriptConfig::default();
        let result = run_script(&config, "this is not valid rhai syntax @@@", None, 100);
        assert!(!result.success);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RHI-E-002");
    }

    /// test_multiple_journal_entries — multiple patches produce multiple entries.
    #[test]
    fn test_multiple_journal_entries() {
        let config = ScriptConfig::default();
        let script = r#"
            apply_patch("a", "[]");
            apply_patch("b", "[]");
            apply_patch("c", "[]");
            "done";
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert_eq!(result.journal_ids.len(), 3);
    }

    /// test_has_sandbox_violations — helper correctly identifies violations.
    #[test]
    fn test_has_sandbox_violations() {
        let config = ScriptConfig::default();
        let result = run_script(&config, "1 + 2", None, 100);
        assert!(!has_sandbox_violations(&result));
    }

    /// test_script_journal_ids — journal_ids helper works.
    #[test]
    fn test_script_journal_ids() {
        let config = ScriptConfig::default();
        let script = r#"
            apply_patch("x", "[]");
            "ok";
        "#;
        let result = run_script(&config, script, None, 100);
        assert_eq!(script_journal_ids(&result), &result.journal_ids);
    }

    /// test_ir_with_initial_document — initial IR is available.
    #[test]
    fn test_ir_with_initial_document() {
        let config = ScriptConfig::default();
        let id = crate::ir::ElementId::content_anchored("document", &[], "000000000000");
        let ir = IRDocument {
            ir_version: "1.0.0".to_string(),
            root: TaggedNode {
                id,
                tag: "document".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![],
            },
            resolved_styles: None,
        };
        let script = r#"
            let read_back = ir_read();
            read_back;
        "#;
        let result = run_script(&config, script, Some(&ir), 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert!(result.output.contains("1.0.0"));
    }

    /// test_print_output_captured — print() calls are captured.
    #[test]
    fn test_print_output_captured() {
        let config = ScriptConfig::default();
        let script = r#"
            print("hello from script");
            "return value";
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success);
        assert!(result.output.contains("hello from script"));
    }

    // -----------------------------------------------------------------------
    // W8 — document API tests
    // -----------------------------------------------------------------------

    /// Mock applier: records every batch; succeeds or refuses on demand.
    #[derive(Clone)]
    struct MockApplier {
        ok: bool,
        /// The refusal diagnostic for `ok: false` appliers (default: the
        /// OOX-E-076 zero-match refusal).
        diag: Option<(&'static str, &'static str)>,
        calls: Arc<Mutex<Vec<Vec<PatchOp>>>>,
    }

    impl MockApplier {
        fn new(ok: bool) -> Self {
            Self {
                ok,
                diag: None,
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// A refusing applier carrying a custom diagnostic (e.g. the ODF
        /// executor's ODF-E-020).
        fn with_diag(code: &'static str, message: &'static str) -> Self {
            Self {
                ok: false,
                diag: Some((code, message)),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl DocumentApplier for MockApplier {
        fn apply_batch(&self, ops: Vec<PatchOp>) -> Result<Vec<u8>, Vec<Diagnostic>> {
            self.calls.lock().unwrap().push(ops);
            if self.ok {
                Ok(b"OUTPUT-BYTES".to_vec())
            } else {
                let (code, message) = self
                    .diag
                    .unwrap_or(("OOX-E-076", "xpath matched zero elements"));
                Err(vec![Diagnostic::new(code, Severity::Error, message)])
            }
        }
    }

    /// W8: add_paragraph (both overloads) queues DocxAddParagraph ops and a
    /// single commit applies them as ONE batch with a journal id.
    #[test]
    fn test_doc_add_paragraph_commit() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let script = r#"
            doc.add_paragraph("para:0", "Hello");
            doc.add_paragraph("para:0", "Styled", "Heading1");
            doc.commit();
        "#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert_eq!(result.journal_ids.len(), 1);
        assert!(result.journal_ids[0].starts_with("script-"));
        // Wave E4 (H5b): the REAL queued-op count, not the step cap.
        assert_eq!(result.operations_used, 2);

        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "multi-op transaction = one batch");
        assert_eq!(calls[0].len(), 2);
        match &calls[0][0] {
            PatchOp::DocxAddParagraph {
                anchor,
                content,
                style,
                runs,
            } => {
                assert_eq!(anchor.as_str(), "para:0");
                assert_eq!(content, "Hello");
                assert!(style.is_none(), "2-arg overload → no style");
                assert!(runs.is_none());
            }
            other => panic!("unexpected op: {:?}", other),
        }
        match &calls[0][1] {
            PatchOp::DocxAddParagraph { content, style, .. } => {
                assert_eq!(content, "Styled");
                assert_eq!(style.as_deref(), Some("Heading1"));
            }
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8: an empty style string means "no style" (normalized to None).
    #[test]
    fn test_doc_add_paragraph_empty_style_is_none() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            "doc.add_paragraph(\"para:0\", \"x\", \"\"); doc.commit();",
            None,
            100,
            Some(doc),
        );
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        let calls = mock.calls.lock().unwrap().clone();
        match &calls[0][0] {
            PatchOp::DocxAddParagraph { style, .. } => assert!(style.is_none()),
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8: doc functions on the wrong format refuse with RHI-E-007.
    #[test]
    fn test_doc_format_mismatch_refuses() {
        let doc = ScriptDoc::new(
            Some(Arc::new(MockApplier::new(true))),
            "xlsx",
            1,
            Some("xl/worksheets/sheet1.xml".to_string()),
            None,
        );
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            "doc.add_paragraph(\"para:0\", \"x\")",
            None,
            100,
            Some(doc),
        );
        assert!(!result.success);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, "RHI-E-007");
        assert!(
            result.diagnostics[0].message.contains("requires 'docx'"),
            "message: {}",
            result.diagnostics[0].message
        );
        // append on a pptx doc also refuses
        let doc2 = ScriptDoc::new(
            Some(Arc::new(MockApplier::new(true))),
            "pptx",
            0,
            None,
            None,
        );
        let result2 = run_script_with_doc(&config, "doc.append([1])", None, 100, Some(doc2));
        assert!(!result2.success);
        assert_eq!(result2.diagnostics[0].code, "RHI-E-007");
        assert!(result2.diagnostics[0].message.contains("requires 'xlsx'"));
    }

    /// W8: without an attached document every doc mutation refuses with
    /// RHI-E-007 (never a silent no-op, never "unknown variable").
    #[test]
    fn test_doc_without_applier_refuses() {
        let config = ScriptConfig::default();
        for script in [
            "doc.add_paragraph(\"para:0\", \"x\")",
            "doc.append([1])",
            "doc.add_slide(\"0\")",
            "doc.commit()",
        ] {
            let result = run_script(&config, script, None, 100);
            assert!(!result.success, "script should refuse: {}", script);
            assert_eq!(
                result.diagnostics[0].code, "RHI-E-007",
                "script: {}",
                script
            );
            assert!(
                result.diagnostics[0]
                    .message
                    .contains("no document attached"),
                "script {}: message: {}",
                script,
                result.diagnostics[0].message
            );
        }
        // pending() is introspection — it answers 0 without an applier
        let result = run_script(&config, "doc.pending()", None, 100);
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert!(
            result.output.contains('0'),
            "output was: {:?}",
            result.output
        );
    }

    /// W8: ws.append queues ONE XmlPatch append_child with the full row XML
    /// (escaping, numeric, bool cells) targeting the resolved sheet part.
    #[test]
    fn test_ws_append_row_xml() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "xlsx",
            3,
            Some("xl/worksheets/sheet1.xml".to_string()),
            None,
        );
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            r#"doc.append(["a<b&c", 1, 2.5, true]); doc.commit();"#,
            None,
            100,
            Some(doc),
        );
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].len(), 1);
        match &calls[0][0] {
            PatchOp::XmlPatch {
                part,
                xpath,
                action,
                xml,
                attrs,
            } => {
                assert_eq!(part, "xl/worksheets/sheet1.xml");
                assert_eq!(xpath, "//sheetData");
                assert!(matches!(action, XmlPatchAction::AppendChild));
                assert!(attrs.is_none());
                let xml = xml.as_deref().unwrap();
                assert!(xml.starts_with(r#"<row r="3">"#), "xml: {}", xml);
                assert!(
                    xml.contains(r#"<c r="A3" t="inlineStr"><is><t>a&lt;b&amp;c</t></is></c>"#),
                    "xml: {}",
                    xml
                );
                assert!(xml.contains(r#"<c r="B3"><v>1</v></c>"#), "xml: {}", xml);
                assert!(xml.contains(r#"<c r="C3"><v>2.5</v></c>"#), "xml: {}", xml);
                assert!(
                    xml.contains(r#"<c r="D3" t="b"><v>1</v></c>"#),
                    "xml: {}",
                    xml
                );
                assert!(xml.ends_with("</row>"), "xml: {}", xml);
            }
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8: consecutive appends increment the tracked row (1-based, host-seeded).
    #[test]
    fn test_ws_append_rows_increment() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "xlsx",
            1,
            Some("xl/worksheets/sheet1.xml".to_string()),
            None,
        );
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            "doc.append([1]); doc.append([2, 3]); doc.commit();",
            None,
            100,
            Some(doc),
        );
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls[0].len(), 2, "both rows in one batch");
        for (i, op) in calls[0].iter().enumerate() {
            match op {
                PatchOp::XmlPatch { xml, .. } => {
                    let xml = xml.as_deref().unwrap();
                    assert!(
                        xml.contains(&format!(r#"<row r="{}">"#, i + 1)),
                        "row {}: {}",
                        i + 1,
                        xml
                    );
                }
                other => panic!("unexpected op: {:?}", other),
            }
        }
    }

    /// W8: append refuses unsupported value types and XML-invalid strings —
    /// never silently coerced.
    #[test]
    fn test_ws_append_bad_values_refused() {
        let config = ScriptConfig::default();
        let mk = |mock: MockApplier| {
            ScriptDoc::new(
                Some(Arc::new(mock)),
                "xlsx",
                1,
                Some("xl/worksheets/sheet1.xml".to_string()),
                None,
            )
        };
        // nested array value
        let result = run_script_with_doc(
            &config,
            "doc.append([[1]])",
            None,
            100,
            Some(mk(MockApplier::new(true))),
        );
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-002");
        assert!(result.diagnostics[0]
            .message
            .contains("unsupported value type"));

        // control character in a string (built from the Rust side)
        let mut doc = mk(MockApplier::new(true));
        let err = doc
            .append(vec![Dynamic::from("a\u{1}b")])
            .expect_err("control char must be refused");
        assert!(
            err.to_string().contains("not valid in XML 1.0"),
            "got: {}",
            err
        );

        // non-finite float (built from the Rust side)
        let mut doc2 = mk(MockApplier::new(true));
        let err2 = doc2
            .append(vec![Dynamic::from(f64::NAN)])
            .expect_err("NaN must be refused");
        assert!(err2.to_string().contains("not finite"), "got: {}", err2);

        // nothing was queued by the refusals
        assert_eq!(doc.queued(), 0);
        assert_eq!(doc2.queued(), 0);
    }

    /// W8: add_slide (both overloads) queues PptxAddSlide ops.
    #[test]
    fn test_prs_add_slide() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "pptx", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            "doc.add_slide(\"0\"); doc.add_slide(\"2\", 1); doc.commit();",
            None,
            100,
            Some(doc),
        );
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls[0].len(), 2);
        match &calls[0][0] {
            PatchOp::PptxAddSlide {
                layout_ref,
                position,
            } => {
                assert_eq!(layout_ref, "0");
                assert!(position.is_none());
            }
            other => panic!("unexpected op: {:?}", other),
        }
        match &calls[0][1] {
            PatchOp::PptxAddSlide {
                layout_ref,
                position,
            } => {
                assert_eq!(layout_ref, "2");
                assert_eq!(*position, Some(1));
            }
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8: a refused commit surfaces as RHI-E-008 carrying the executor's
    /// diagnostics, and aborts the script (fail-fast).
    #[test]
    fn test_commit_refusal_rhi_e_008() {
        let mock = MockApplier::new(false);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            "doc.add_paragraph(\"para:0\", \"x\"); doc.commit();",
            None,
            100,
            Some(doc),
        );
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-008");
        assert!(
            result.diagnostics[0].message.contains("OOX-E-076"),
            "message: {}",
            result.diagnostics[0].message
        );
        // the refused batch WAS handed to the applier (all-or-nothing refusal)
        assert_eq!(mock.calls.lock().unwrap().len(), 1);
    }

    /// W8: committing an empty queue is a no-op success without a journal id.
    #[test]
    fn test_commit_empty_queue() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(&config, "doc.commit();", None, 100, Some(doc));
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert!(result.output.contains("no operations pending"));
        assert!(result.journal_ids.is_empty());
        assert!(mock.calls.lock().unwrap().is_empty());
    }

    /// W8: pending() tracks the queue depth; commit drains it.
    #[test]
    fn test_pending_tracks_queue() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            r#"
            let a = doc.pending();
            doc.add_paragraph("para:0", "x");
            let b = doc.pending();
            doc.commit();
            let c = doc.pending();
            print(a); print(b); print(c);
        "#,
            None,
            100,
            Some(doc),
        );
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        let lines: Vec<&str> = result.output.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines,
            vec!["0", "1", "0"],
            "output was: {:?}",
            result.output
        );
    }

    /// W8: col_letter is the inverse of the workbook column mapping.
    #[test]
    fn test_col_letter() {
        assert_eq!(col_letter(0), "A");
        assert_eq!(col_letter(25), "Z");
        assert_eq!(col_letter(26), "AA");
        assert_eq!(col_letter(51), "AZ");
        assert_eq!(col_letter(701), "ZZ");
        assert_eq!(col_letter(702), "AAA");
    }

    /// W8: XML text escaping.
    #[test]
    fn test_xml_escape_text() {
        assert_eq!(xml_escape_text("a<b&c>d"), "a&lt;b&amp;c&gt;d");
        assert_eq!(xml_escape_text("plain"), "plain");
        assert_eq!(xml_escape_text(""), "");
    }

    // -----------------------------------------------------------------------
    // W8 follow-up — doc.xml_patch (the raw escape hatch binding)
    // -----------------------------------------------------------------------

    /// W8 follow-up: all three actions queue XmlPatch ops (remove with no
    /// operand, append_child with a fragment string, set_attr with a map) and
    /// ONE commit delivers them as a single batch — the Rhai overloads
    /// resolve by arity (3) and by fourth-argument type (string vs map).
    #[test]
    fn test_doc_xml_patch_queues_all_actions() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("in.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"
            doc.xml_patch("word/document.xml", "//w:body/w:p[1]", "remove");
            doc.xml_patch("word/document.xml", "//w:body/w:p[1]", "append_child", "<w:r><w:t xml:space=\"preserve\"> APPENDED</w:t></w:r>");
            doc.xml_patch("word/document.xml", "//w:body", "set_attr", #{ "w:guard": "ZZNET" });
            doc.commit();
        "#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert_eq!(result.journal_ids.len(), 1);

        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "one commit = one batch");
        assert_eq!(calls[0].len(), 3);
        match &calls[0][0] {
            PatchOp::XmlPatch {
                part,
                xpath,
                action,
                xml,
                attrs,
            } => {
                assert_eq!(part, "word/document.xml");
                assert_eq!(xpath, "//w:body/w:p[1]");
                assert!(matches!(action, XmlPatchAction::Remove));
                assert!(xml.is_none() && attrs.is_none());
            }
            other => panic!("unexpected op: {:?}", other),
        }
        match &calls[0][1] {
            PatchOp::XmlPatch {
                action, xml, attrs, ..
            } => {
                assert!(matches!(action, XmlPatchAction::AppendChild));
                assert_eq!(
                    xml.as_deref(),
                    Some(r#"<w:r><w:t xml:space="preserve"> APPENDED</w:t></w:r>"#)
                );
                assert!(attrs.is_none());
            }
            other => panic!("unexpected op: {:?}", other),
        }
        match &calls[0][2] {
            PatchOp::XmlPatch {
                action, xml, attrs, ..
            } => {
                assert!(matches!(action, XmlPatchAction::SetAttr));
                assert!(xml.is_none());
                let attrs = attrs.as_ref().expect("attrs present");
                assert_eq!(attrs.get("w:guard").map(|s| s.as_str()), Some("ZZNET"));
                assert_eq!(attrs.len(), 1);
            }
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8 follow-up: an unknown action string refuses BEFORE queueing — an op
    /// that cannot apply is never queued (queue depth stays 0).
    #[test]
    fn test_doc_xml_patch_unknown_action_refused() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let handle = doc.clone();
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            r#"doc.xml_patch("word/document.xml", "//w:body", "frobnicate")"#,
            None,
            100,
            Some(doc),
        );
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-002");
        assert!(
            result.diagnostics[0]
                .message
                .contains("unknown action 'frobnicate'"),
            "message: {}",
            result.diagnostics[0].message
        );
        assert_eq!(handle.queued(), 0, "nothing was queued");
        assert!(mock.calls.lock().unwrap().is_empty());
    }

    /// W8 follow-up: missing or mistyped operands refuse BEFORE queueing
    /// (append_child needs a fragment string, set_attr needs an attrs map,
    /// remove takes NO operand; attr values must be strings).
    #[test]
    fn test_doc_xml_patch_bad_operands_refused() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let handle = doc.clone();
        let config = ScriptConfig::default();
        for (script, needle) in [
            (
                r#"doc.xml_patch("p", "//x", "append_child")"#,
                "append_child requires an xml fragment operand",
            ),
            (
                r#"doc.xml_patch("p", "//x", "set_attr")"#,
                "set_attr requires an attrs operand",
            ),
            (
                r#"doc.xml_patch("p", "//x", "remove", "extra")"#,
                "remove takes no operand",
            ),
            (
                r#"doc.xml_patch("p", "//x", "set_attr", "not-a-map")"#,
                "set_attr requires a map/table attrs operand",
            ),
            (
                r#"doc.xml_patch("p", "//x", "append_child", #{ "a": "b" })"#,
                "append_child requires a string xml operand",
            ),
            (
                r#"doc.xml_patch("p", "//x", "set_attr", #{ "a": 1 })"#,
                "attrs values must be strings",
            ),
            (
                r#"doc.xml_patch("p", "//x", "append_child", "")"#,
                "non-empty xml fragment",
            ),
            (
                r#"doc.xml_patch("p", "//x", "set_attr", #{})"#,
                "non-empty attrs operand",
            ),
        ] {
            let result = run_script_with_doc(&config, script, None, 100, Some(doc.clone()));
            assert!(!result.success, "script should refuse: {}", script);
            assert!(
                result.diagnostics[0].message.contains(needle),
                "script {} — message: {}",
                script,
                result.diagnostics[0].message
            );
        }
        assert_eq!(handle.queued(), 0, "no refusal queued an op");
        assert!(mock.calls.lock().unwrap().is_empty());
    }

    /// W8 follow-up: xml_patch without an attached document refuses with
    /// RHI-E-007 (all three arities).
    #[test]
    fn test_doc_xml_patch_without_doc_refuses() {
        let config = ScriptConfig::default();
        for script in [
            r#"doc.xml_patch("p", "//x", "remove")"#,
            r#"doc.xml_patch("p", "//x", "append_child", "<w:r/>")"#,
            r#"doc.xml_patch("p", "//x", "set_attr", #{ "a": "b" })"#,
        ] {
            let result = run_script(&config, script, None, 100);
            assert!(!result.success, "script should refuse: {}", script);
            assert_eq!(
                result.diagnostics[0].code, "RHI-E-007",
                "script: {}",
                script
            );
            assert!(
                result.diagnostics[0]
                    .message
                    .contains("no document attached"),
                "script {}: message: {}",
                script,
                result.diagnostics[0].message
            );
        }
    }

    /// W8 follow-up: xml_patch has NO format gate — it queues on any attached
    /// document (the op is format-agnostic); a refusing executor surfaces at
    /// commit as RHI-E-008 carrying the executor's own code (the ODF path is
    /// ODF-E-020 in the real executor — verified at the CLI layer).
    #[test]
    fn test_doc_xml_patch_no_format_gate() {
        // Queues on an ODF-format handle without a format refusal.
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "odt", 0, None, None);
        let config = ScriptConfig::default();
        let result = run_script_with_doc(
            &config,
            r#"doc.xml_patch("content.xml", "//text:p", "remove"); doc.commit();"#,
            None,
            100,
            Some(doc),
        );
        assert!(
            result.success,
            "xml_patch must queue on any format (no gate): {:?}",
            result.diagnostics
        );
        assert_eq!(mock.calls.lock().unwrap().len(), 1);

        // A refusing executor (e.g. the ODF one with ODF-E-020) surfaces the
        // refusal at commit as RHI-E-008 — the honest path.
        let mock2 =
            MockApplier::with_diag("ODF-E-020", "patch op `xml_patch` is not supported for odt");
        let doc2 = ScriptDoc::new(Some(Arc::new(mock2.clone())), "odt", 0, None, None);
        let result2 = run_script_with_doc(
            &config,
            r#"doc.xml_patch("content.xml", "//text:p", "remove"); doc.commit();"#,
            None,
            100,
            Some(doc2),
        );
        assert!(!result2.success);
        assert_eq!(result2.diagnostics[0].code, "RHI-E-008");
        assert!(
            result2.diagnostics[0].message.contains("ODF-E-020"),
            "message: {}",
            result2.diagnostics[0].message
        );
    }

    // -----------------------------------------------------------------------
    // W8 follow-up — apply_patch honesty (INV-2)
    // -----------------------------------------------------------------------

    /// W8 follow-up: WITH an attached document, apply_patch EXECUTES — the
    /// ops flow through the applier as a real batch and a `script-…` journal
    /// id (the commit convention) is returned.
    #[test]
    fn test_apply_patch_with_doc_executes() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("attached.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"
            let id = apply_patch("attached.docx", "[{\"op\":\"xml_patch\",\"part\":\"word/document.xml\",\"xpath\":\"//w:body\",\"action\":\"remove\"}]");
            id;
        "#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert_eq!(result.journal_ids.len(), 1);
        assert!(result.journal_ids[0].starts_with("script-"));

        let calls = mock.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "one apply_patch = one batch");
        assert_eq!(calls[0].len(), 1);
        match &calls[0][0] {
            PatchOp::XmlPatch {
                part,
                xpath,
                action,
                ..
            } => {
                assert_eq!(part, "word/document.xml");
                assert_eq!(xpath, "//w:body");
                assert!(matches!(action, XmlPatchAction::Remove));
            }
            other => panic!("unexpected op: {:?}", other),
        }
    }

    /// W8 follow-up: a path argument inconsistent with the attached document
    /// refuses honestly (RHI-E-007) — the applier is NEVER called (the path
    /// argument is a consistency check, not a selector).
    #[test]
    fn test_apply_patch_path_mismatch_refused() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("attached.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"apply_patch("other.docx", "[]")"#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-007");
        assert!(
            result.diagnostics[0]
                .message
                .contains("does not match the attached document"),
            "message: {}",
            result.diagnostics[0].message
        );
        assert!(mock.calls.lock().unwrap().is_empty(), "applier not called");
        assert!(result.journal_ids.is_empty(), "no journal on refusal");
    }

    /// W8 follow-up: invalid ops JSON refuses honestly carrying the parser's
    /// message — the applier is never called.
    #[test]
    fn test_apply_patch_invalid_ops_refused() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("attached.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"apply_patch("attached.docx", "not json at all")"#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-002");
        assert!(
            result.diagnostics[0].message.contains("invalid ops JSON"),
            "message: {}",
            result.diagnostics[0].message
        );
        assert!(mock.calls.lock().unwrap().is_empty(), "applier not called");
        assert!(result.journal_ids.is_empty(), "no journal on refusal");
    }

    /// W8 follow-up: a refused batch surfaces as RHI-E-008 formatted like the
    /// commit path (`[RHI-E-008] apply_patch: {code}: {message}; ...`).
    #[test]
    fn test_apply_patch_batch_refusal_rhi_e_008() {
        let mock = MockApplier::new(false);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("attached.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"apply_patch("attached.docx", "[]")"#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-008");
        assert!(
            result.diagnostics[0].message.contains("apply_patch"),
            "message: {}",
            result.diagnostics[0].message
        );
        assert!(
            result.diagnostics[0].message.contains("OOX-E-076"),
            "message: {}",
            result.diagnostics[0].message
        );
        // The refused batch WAS handed to the applier (all-or-nothing refusal).
        assert_eq!(mock.calls.lock().unwrap().len(), 1);
        assert!(result.journal_ids.is_empty(), "no journal on refusal");
    }

    /// W8 follow-up: WITHOUT an applier the legacy stub behavior is UNCHANGED
    /// (mirrors test_apply_patch_records_journal — garbage ops JSON still
    /// journals a content-hash entry without executing anything; v1
    /// limitation).
    #[test]
    fn test_apply_patch_legacy_stub_unchanged() {
        let config = ScriptConfig::default();
        let script = r#"
            let id = apply_patch("doc.docx", "[{\"op\":\"replace\"}]");
            id;
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "script failed: {:?}", result.diagnostics);
        assert!(!result.journal_ids.is_empty());
        assert!(result.journal_ids[0].starts_with("script-"));
        // The stub journals WITHOUT parsing or executing: even invalid ops
        // and any path succeed.
        let result2 = run_script(
            &config,
            r#"apply_patch("any/path.bin", "not json")"#,
            None,
            100,
        );
        assert!(result2.success);
        assert_eq!(result2.journal_ids.len(), 1);
    }

    // -----------------------------------------------------------------------
    // Wave E4 (defect H5b) — `operations_used` is the REAL submitted-op count
    // (doc-API queues + `apply_patch` host calls), NOT the Rhai step cap
    // (`ScriptConfig::max_operations` = 1_000_000 — the pre-E4 echo reported
    // the cap: "a successful 2-op script run reports operations_used:
    // 1000000", reverify reports 04 #20 / 05 / 06 N9).
    // -----------------------------------------------------------------------

    /// A doc-API script queueing N ops reports `operations_used == N` — the
    /// queue-time count, not the step cap.
    #[test]
    fn test_operations_used_counts_queued_doc_ops() {
        let mock = MockApplier::new(true);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let script = r#"
            doc.add_paragraph("para:0", "One");
            doc.add_paragraph("para:0", "Two");
            doc.add_paragraph("para:0", "Three");
            doc.commit();
        "#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert_eq!(
            result.operations_used, 3,
            "3 queued ops — not the {} step cap",
            config.max_operations
        );
        // commit() does NOT re-count: the ops were counted at queue time.
        assert_eq!(mock.calls.lock().unwrap().len(), 1);
    }

    /// A script whose commit is REFUSED still reports the ops it queued —
    /// the count is the queue-time count (the refusal is the executor's
    /// verdict on the batch, not a counting miss: the ops really were
    /// submitted to the doc API).
    #[test]
    fn test_operations_used_counts_ops_on_refused_commit() {
        let mock = MockApplier::new(false);
        let doc = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let config = ScriptConfig::default();
        let script = r#"
            doc.add_paragraph("para:0", "One");
            doc.add_paragraph("para:0", "Two");
            doc.commit();
        "#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success, "the refused commit must surface");
        assert_eq!(result.diagnostics[0].code, "RHI-E-008");
        assert_eq!(
            result.operations_used, 2,
            "ops queued BEFORE the refusal still count"
        );
    }

    /// Refused doc-API calls never queue and never count: a format-mismatch
    /// call refuses (RHI-E-007) BEFORE `enqueue`, so nothing is counted.
    #[test]
    fn test_operations_used_refused_doc_call_not_counted() {
        let mock = MockApplier::new(true);
        // An xlsx doc: add_paragraph requires docx → RHI-E-007 at the gate.
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "xlsx",
            1,
            Some("xl/worksheets/sheet1.xml".to_string()),
            None,
        );
        let config = ScriptConfig::default();
        let script = r#"doc.add_paragraph("para:0", "x")"#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-007");
        assert_eq!(result.operations_used, 0, "a refused call never queued");
        // An empty-anchor refusal (pre-enqueue validation) is likewise not
        // counted — it refuses before the queue helper runs.
        let doc2 = ScriptDoc::new(Some(Arc::new(mock.clone())), "docx", 0, None, None);
        let result2 = run_script_with_doc(
            &config,
            r#"doc.add_paragraph("", "x")"#,
            None,
            100,
            Some(doc2),
        );
        assert!(!result2.success);
        assert_eq!(result2.operations_used, 0);
    }

    /// A non-doc script calling `apply_patch` with M ops reports M — the
    /// legacy stub's best-effort LENIENT parse (`Vec<serde_json::Value>`;
    /// the stub itself never parses ops, so a strict parse would change its
    /// pinned behavior).
    #[test]
    fn test_operations_used_apply_patch_lenient_count() {
        let config = ScriptConfig::default();
        let script = r#"
            apply_patch("doc.docx", "[{\"op\":\"replace\"},{\"op\":\"insert\"}]");
            "done";
        "#;
        let result = run_script(&config, script, None, 100);
        assert!(result.success, "diagnostics: {:?}", result.diagnostics);
        assert_eq!(result.operations_used, 2, "2 ops in the apply_patch batch");
    }

    /// The legacy stub's count is best-effort: unparseable ops JSON counts 0
    /// (documented — without an applier there is no real parse stage to
    /// count against; the stub still journals its content-hash entry).
    #[test]
    fn test_operations_used_apply_patch_unparseable_counts_zero() {
        let config = ScriptConfig::default();
        let result = run_script(
            &config,
            r#"apply_patch("any/path.bin", "not json")"#,
            None,
            100,
        );
        assert!(result.success);
        assert_eq!(result.operations_used, 0, "best-effort: unparseable → 0");
    }

    /// With a document attached, `apply_patch` counts after the strict parse
    /// succeeds — a refused BATCH still counts what the script submitted
    /// (the executor's refusal is the verdict, not a counting miss).
    #[test]
    fn test_operations_used_apply_patch_with_doc_counts_submitted() {
        let mock = MockApplier::new(false);
        let doc = ScriptDoc::new(
            Some(Arc::new(mock.clone())),
            "docx",
            0,
            None,
            Some("attached.docx".to_string()),
        );
        let config = ScriptConfig::default();
        let script = r#"apply_patch("attached.docx", "[{\"op\":\"xml_patch\",\"part\":\"word/document.xml\",\"xpath\":\"//w:body\",\"action\":\"remove\"}]")"#;
        let result = run_script_with_doc(&config, script, None, 100, Some(doc));
        assert!(!result.success);
        assert_eq!(result.diagnostics[0].code, "RHI-E-008");
        assert_eq!(
            result.operations_used, 1,
            "the submitted op counts even though the batch was refused"
        );
    }
}
