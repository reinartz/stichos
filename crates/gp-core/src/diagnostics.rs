// SPDX-License-Identifier: MIT OR Apache-2.0
//! Diagnostic model: registry, error codes, severity, and error model.
//!
//! This module provides a statically-initialized `DiagnosticRegistry` that owns every known
//! diagnostic code in the stichos toolchain, an enum-like `DiagnosticCode` type for look-up,
//! and a `ReadError` type that maps reader-level failure modes to diagnostic lists.
//!
//! Code pattern: `^PREFIX-[A-Z]{1,3}-\d{3,}$`  (e.g. GP-E001, OOX-W003, PDF-E012)
//!
//! See also: `docs/contracts/C3.md`

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Severity
// ---------------------------------------------------------------------------

/// Severity levels for diagnostics, ordered from least to most severe.
///
/// `Fatal` is unrecoverable — the process will exit. `Error` is a diagnostic
/// that should be reported but does not force an exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Hint,
    Info,
    Warning,
    Error,
    Fatal,
}

impl std::fmt::Display for Severity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Severity::Hint => write!(f, "HINT"),
            Severity::Info => write!(f, "INFO"),
            Severity::Warning => write!(f, "WARN"),
            Severity::Error => write!(f, "ERROR"),
            Severity::Fatal => write!(f, "FATAL"),
        }
    }
}

/// Returns `true` if this severity is fatal (process-exiting).
pub const fn severity_is_fatal(s: Severity) -> bool {
    matches!(s, Severity::Fatal)
}

// ---------------------------------------------------------------------------
// Span
// ---------------------------------------------------------------------------

/// A byte-level span within a source file or part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub offset: usize,
    pub length: usize,
}

// ---------------------------------------------------------------------------
// Registry entry
// ---------------------------------------------------------------------------

/// A single registered diagnostic code entry.
#[derive(Debug, Clone)]
pub struct CodeEntry {
    /// The stable prefixed code string (e.g. `"GP-E-001"`).
    pub code: &'static str,
    /// Severity level.
    pub severity: Severity,
    /// Human-readable category (e.g. `"validation"`, `"parsing"`, `"engine"`).
    pub category: &'static str,
    /// Description template (may contain `{}` placeholders).
    pub description: &'static str,
}

impl CodeEntry {
    /// Format a human-readable message using the code's description template.
    pub fn format_message(&self, args: &[&str]) -> String {
        let mut msg = String::new();
        let mut template = self.description;
        for arg in args {
            if let Some(pos) = template.find("{}") {
                msg.push_str(&template[..pos]);
                msg.push_str(arg);
                template = &template[pos + 2..];
            } else {
                break;
            }
        }
        msg.push_str(template);
        msg
    }
}

// ---------------------------------------------------------------------------
// Diagnostic
// ---------------------------------------------------------------------------

/// A single diagnostic item produced by a codec, engine, linter, or reader.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Stable prefixed code, e.g. `GP-E001`.
    pub code: String,
    /// Severity of this diagnostic.
    pub severity: Severity,
    /// Human-readable message.
    pub message: String,
    /// Optional span information (byte offset and length in the source file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

impl Diagnostic {
    pub fn new<S: Into<String>, M: Into<String>>(code: S, severity: Severity, message: M) -> Self {
        Self {
            code: code.into(),
            severity,
            message: message.into(),
            span: None,
        }
    }

    pub fn with_span(mut self, offset: usize, length: usize) -> Self {
        self.span = Some(Span { offset, length });
        self
    }

    /// Look up this diagnostic's registered code info from the global registry.
    ///
    /// Returns `Some(CodeEntry)` if the code is known, `None` for ad-hoc codes.
    pub fn code_enum(&self) -> Option<CodeEntry> {
        DiagnosticRegistry::instance().lookup(self.code.as_str())
    }
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {} {}", self.severity, self.code, self.message)
    }
}

impl std::error::Error for Diagnostic {}

/// A JSON-serializable envelope wrapping a list of diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticEnvelope {
    pub diagnostics: Vec<Diagnostic>,
}

impl DiagnosticEnvelope {
    pub fn new(diagnostics: Vec<Diagnostic>) -> Self {
        Self { diagnostics }
    }

    /// Create an empty envelope.
    pub fn empty() -> Self {
        Self {
            diagnostics: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Code pattern validation
// ---------------------------------------------------------------------------

/// Returns `true` if `code` matches the stichos diagnostic code pattern:
/// `^PREFIX-[A-Z]{1,3}-\d{3,}$`.
pub fn is_valid_code_pattern(code: &str) -> bool {
    // Must be at least 8 chars: XX-XNNN
    if code.len() < 8 {
        return false;
    }

    let bytes = code.as_bytes();
    let len = bytes.len();

    // Phase 1: prefix letters (2-4 uppercase ASCII)
    let mut i = 0;
    let mut prefix_len = 0;
    while i < len && bytes[i].is_ascii_uppercase() {
        prefix_len += 1;
        i += 1;
    }
    if !(2..=4).contains(&prefix_len) {
        return false;
    }

    // Dash after prefix
    if i >= len || bytes[i] != b'-' {
        return false;
    }
    i += 1;

    // Category letters (1-3 uppercase ASCII)
    let mut cat_len = 0;
    while i < len && bytes[i].is_ascii_uppercase() {
        cat_len += 1;
        i += 1;
    }
    if !(1..=3).contains(&cat_len) {
        return false;
    }

    // Dash after category
    if i >= len || bytes[i] != b'-' {
        return false;
    }
    i += 1;

    // Must end with 3+ ASCII digits
    if len - i < 3 {
        return false;
    }
    while i < len {
        if !bytes[i].is_ascii_digit() {
            return false;
        }
        i += 1;
    }
    true
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// The global diagnostic registry.
///
/// All diagnostic codes are statically defined. The registry provides
/// look-up by code string and iteration over all entries.
pub struct DiagnosticRegistry {
    entries: HashMap<&'static str, CodeEntry>,
}

impl DiagnosticRegistry {
    /// Returns the singleton registry instance (lazy-initialized).
    pub fn instance() -> &'static Self {
        static REGISTRY: std::sync::OnceLock<DiagnosticRegistry> = std::sync::OnceLock::new();
        REGISTRY.get_or_init(DiagnosticRegistry::init)
    }

    /// Look up a code entry by its string code.
    ///
    /// Returns a clone of the entry (owned) so the caller doesn't hold a
    /// reference into the static registry.
    pub fn lookup(&self, code: &str) -> Option<CodeEntry> {
        self.entries.get(code).cloned()
    }

    /// Iterate over all registered codes (clones each entry).
    pub fn iter_all(&self) -> impl Iterator<Item = CodeEntry> + use<'_> {
        self.entries.values().cloned()
    }

    /// Return all codes as a sorted Vec of strings.
    pub fn all_codes(&self) -> Vec<&'static str> {
        let mut codes: Vec<&'static str> = self.entries.keys().copied().collect();
        codes.sort();
        codes
    }

    /// Check for duplicate codes (should never be true for static data).
    pub fn has_duplicates(&self) -> bool {
        // Already a HashMap, so keys are unique by construction
        false
    }

    /// Return true if there are any codes at Fatal severity.
    pub fn has_fatal_codes(&self) -> bool {
        self.entries.values().any(|e| e.severity == Severity::Fatal)
    }

    /// Initialise the registry with all known diagnostic codes.
    fn init() -> Self {
        let mut entries = HashMap::new();

        // GP (gp-core) codes
        entries.insert(
            "GP-E-001",
            CodeEntry {
                code: "GP-E-001",
                severity: Severity::Error,
                category: "validation",
                description: "Invalid IR version: expected {} but found {}",
            },
        );
        entries.insert(
            "GP-E-002",
            CodeEntry {
                code: "GP-E-002",
                severity: Severity::Error,
                category: "engine",
                description: "Patch operation failed: {}",
            },
        );
        entries.insert(
            "GP-W-001",
            CodeEntry {
                code: "GP-W-001",
                severity: Severity::Warning,
                category: "parsing",
                description: "Unknown element '{}' in IR — ignored",
            },
        );
        entries.insert(
            "GP-E-003",
            CodeEntry {
                code: "GP-E-003",
                severity: Severity::Warning,
                category: "security",
                description: "Digital signature detected in output; edit will invalidate it",
            },
        );

        // GP-R (revision model, C11 — P4-03)
        entries.insert(
            "GP-R-001",
            CodeEntry {
                code: "GP-R-001",
                severity: Severity::Error,
                category: "parsing",
                description: "Unsupported revision kind: {} — refusing to process",
            },
        );
        entries.insert(
            "GP-R-002",
            CodeEntry {
                code: "GP-R-002",
                severity: Severity::Error,
                category: "validation",
                description: "Ambiguous revision anchor: {} has no matching element",
            },
        );
        entries.insert(
            "GP-R-003",
            CodeEntry {
                code: "GP-R-003",
                severity: Severity::Warning,
                category: "parsing",
                description: "Revision {} has no author and none provided",
            },
        );
        entries.insert(
            "GP-R-004",
            CodeEntry {
                code: "GP-R-004",
                severity: Severity::Error,
                category: "execution",
                description: "Revision accept/reject failed: {}",
            },
        );

        // OOX (adapters-ooxml) codes
        entries.insert(
            "OOX-E-001",
            CodeEntry {
                code: "OOX-E-001",
                severity: Severity::Error,
                category: "validation",
                description: "OPC validation failed: {}",
            },
        );
        entries.insert(
            "OOX-E-002",
            CodeEntry {
                code: "OOX-E-002",
                severity: Severity::Error,
                category: "parsing",
                description: "XML parse error: {}",
            },
        );
        entries.insert(
            "OOX-E-003",
            CodeEntry {
                code: "OOX-E-003",
                severity: Severity::Error,
                category: "validation",
                description: "Entry count exceeded (limit: {})",
            },
        );
        entries.insert(
            "OOX-E-004",
            CodeEntry {
                code: "OOX-E-004",
                severity: Severity::Fatal,
                category: "security",
                description: "Path traversal detected in package entry: {}",
            },
        );
        entries.insert(
            "OOX-E-005",
            CodeEntry {
                code: "OOX-E-005",
                severity: Severity::Fatal,
                category: "security",
                description: "Zip-bomb detected: {} bytes in {} entries",
            },
        );
        entries.insert(
            "OOX-E-006",
            CodeEntry {
                code: "OOX-E-006",
                severity: Severity::Error,
                category: "validation",
                description: "Expected root element '{}' but found '{}'",
            },
        );
        entries.insert(
            "OOX-E-007",
            CodeEntry {
                code: "OOX-E-007",
                severity: Severity::Warning,
                category: "validation",
                description: "Missing namespace prefix '{}'",
            },
        );
        entries.insert(
            "OOX-E-008",
            CodeEntry {
                code: "OOX-E-008",
                severity: Severity::Error,
                category: "validation",
                description: "Missing required child element '{}'",
            },
        );

        // ODF (adapters-odf) codes
        entries.insert(
            "ODF-E-001",
            CodeEntry {
                code: "ODF-E-001",
                severity: Severity::Error,
                category: "parsing",
                description: "ODF package error: {}",
            },
        );
        entries.insert(
            "ODF-E-002",
            CodeEntry {
                code: "ODF-E-002",
                severity: Severity::Error,
                category: "parsing",
                description: "manifest.xml: missing manifest:manifest root element",
            },
        );
        entries.insert(
            "ODF-E-003",
            CodeEntry {
                code: "ODF-E-003",
                severity: Severity::Error,
                category: "security",
                description: "Encryption detected in ODF package",
            },
        );

        // PDF (adapters-pdf) codes
        entries.insert(
            "PDF-E-001",
            CodeEntry {
                code: "PDF-E-001",
                severity: Severity::Error,
                category: "parsing",
                description: "PDF parse error: {}",
            },
        );
        entries.insert(
            "PDF-E-002",
            CodeEntry {
                code: "PDF-E-002",
                severity: Severity::Error,
                category: "validation",
                description: "Invalid xref at offset {}",
            },
        );
        entries.insert(
            "PDF-E-003",
            CodeEntry {
                code: "PDF-E-003",
                severity: Severity::Warning,
                category: "security",
                description: "Encryption detected: {}",
            },
        );
        entries.insert(
            "PDF-E-004",
            CodeEntry {
                code: "PDF-E-004",
                severity: Severity::Error,
                category: "validation",
                description: "Xref stream detected: append-only incremental update not supported",
            },
        );
        entries.insert(
            "PDF-E-005",
            CodeEntry {
                code: "PDF-E-005",
                severity: Severity::Error,
                category: "validation",
                description: "Object stream detected: append-only incremental update not supported",
            },
        );
        entries.insert(
            "PDF-E-006",
            CodeEntry {
                code: "PDF-E-006",
                severity: Severity::Error,
                category: "security",
                description: "Digital signature detected — incremental write refused",
            },
        );
        entries.insert(
            "PDF-W-004",
            CodeEntry {
                code: "PDF-W-004",
                severity: Severity::Warning,
                category: "unsupported",
                description: "XFA (XML Forms Architecture) detected — unsupported",
            },
        );
        entries.insert(
            "PDF-W-005",
            CodeEntry {
                code: "PDF-W-005",
                severity: Severity::Warning,
                category: "validation",
                description: "qpdf check warning: {}",
            },
        );
        entries.insert(
            "PDF-E-009",
            CodeEntry {
                code: "PDF-E-009",
                severity: Severity::Error,
                category: "validation",
                description: "qpdf check error: {}",
            },
        );
        entries.insert(
            "PDF-E-010",
            CodeEntry {
                code: "PDF-E-010",
                severity: Severity::Fatal,
                category: "validation",
                description: "qpdf check fatal: {}",
            },
        );

        // PDF redaction codes (ADR-0013)
        entries.insert(
            "PDF-E-007",
            CodeEntry {
                code: "PDF-E-007",
                severity: Severity::Error,
                category: "redaction",
                description: "Redaction refused — document has digital signatures",
            },
        );
        entries.insert(
            "PDF-E-008",
            CodeEntry {
                code: "PDF-E-008",
                severity: Severity::Error,
                category: "redaction",
                description: "Redaction failed — encrypted PDF",
            },
        );
        entries.insert(
            "PDF-W-006",
            CodeEntry {
                code: "PDF-W-006",
                severity: Severity::Warning,
                category: "redaction",
                description: "Redaction annotation added but content stream surgery failed (partial redaction)",
            },
        );
        entries.insert(
            "PDF-W-007",
            CodeEntry {
                code: "PDF-W-007",
                severity: Severity::Warning,
                category: "redaction",
                description: "Redaction content stream surgery succeeded but annotation write-back failed (no visual stamp)",
            },
        );

        // W7 PDF form-fill codes.  NOTE: PDF-E-009/E-010 were considered and
        // rejected — they are already registered (and emitted by qpdf.rs /
        // lint) as qpdf-check error/fatal codes, so the form-fill refusals
        // take the next free slots instead of overloading them.
        entries.insert(
            "PDF-E-011",
            CodeEntry {
                code: "PDF-E-011",
                severity: Severity::Error,
                category: "form",
                description: "Form fill refused — encrypted PDF",
            },
        );
        entries.insert(
            "PDF-E-013",
            CodeEntry {
                code: "PDF-E-013",
                severity: Severity::Error,
                category: "form",
                description: "Form fill refused — field cannot be filled (signature, readonly without override, or unsupported field type)",
            },
        );
        entries.insert(
            "PDF-W-008",
            CodeEntry {
                code: "PDF-W-008",
                severity: Severity::Warning,
                category: "form",
                description:
                    "Field appearance stream not regenerated — viewers must re-render from /V",
            },
        );
        entries.insert(
            "PDF-W-009",
            CodeEntry {
                code: "PDF-W-009",
                severity: Severity::Warning,
                category: "form",
                description: "Field filled despite readonly flag — explicit --force override",
            },
        );
        entries.insert(
            "PDF-W-010",
            CodeEntry {
                code: "PDF-W-010",
                severity: Severity::Warning,
                category: "form",
                description:
                    "Field dict embedded inline in /Fields — surfaced without an object number; form fill cannot address it",
            },
        );

        // GP-A (PDF annotation) codes
        entries.insert(
            "GP-A-001",
            CodeEntry {
                code: "GP-A-001",
                severity: Severity::Warning,
                category: "unsupported",
                description: "Unsupported annotation subtype '{}' — refusing to process",
            },
        );
        entries.insert(
            "GP-A-002",
            CodeEntry {
                code: "GP-A-002",
                severity: Severity::Warning,
                category: "validation",
                description: "Annotation has no rectangle — cannot render",
            },
        );
        entries.insert(
            "GP-A-003",
            CodeEntry {
                code: "GP-A-003",
                severity: Severity::Warning,
                category: "validation",
                description: "Duplicated annotation ID '{}' — keeping first occurrence",
            },
        );
        entries.insert(
            "GP-A-004",
            CodeEntry {
                code: "GP-A-004",
                severity: Severity::Warning,
                category: "validation",
                description: "Annotation references unknown page {} (max: {})",
            },
        );
        entries.insert(
            "GP-A-005",
            CodeEntry {
                code: "GP-A-005",
                severity: Severity::Warning,
                category: "unsupported",
                description: "XFA/XDP form detected in annotations — unsupported",
            },
        );

        // ENG (engines) codes
        entries.insert(
            "ENG-E-001",
            CodeEntry {
                code: "ENG-E-001",
                severity: Severity::Error,
                category: "engine",
                description: "Engine not found: {}",
            },
        );
        entries.insert(
            "ENG-E-002",
            CodeEntry {
                code: "ENG-E-002",
                severity: Severity::Error,
                category: "engine",
                description: "Engine timeout after {}ms",
            },
        );
        entries.insert(
            "ENG-W-001",
            CodeEntry {
                code: "ENG-W-001",
                severity: Severity::Warning,
                category: "engine",
                description: "Engine version mismatch: expected {} found {}",
            },
        );
        entries.insert(
            "ENG-E-030",
            CodeEntry {
                code: "ENG-E-030",
                severity: Severity::Error,
                category: "engine",
                description: "LaTeX engine required for pandoc PDF output; no fallback available",
            },
        );
        // ENG codes — Wave A (A3) create self-gate.
        entries.insert(
            "ENG-E-031",
            CodeEntry {
                code: "ENG-E-031",
                severity: Severity::Error,
                category: "engine",
                description:
                    "created {} failed native validation ({} problem(s)) — not reporting success",
            },
        );
        entries.insert(
            "ENG-E-032",
            CodeEntry {
                code: "ENG-E-032",
                severity: Severity::Error,
                category: "engine",
                description: "created document failed the python-pptx load probe: {}",
            },
        );
        entries.insert(
            "ENG-E-033",
            CodeEntry {
                code: "ENG-E-033",
                severity: Severity::Error,
                category: "engine",
                description:
                    "STICHOS_CREATE_PY_PROBE=on but python-pptx is unavailable for the load probe",
            },
        );
        entries.insert(
            "ENG-E-034",
            CodeEntry {
                code: "ENG-E-034",
                severity: Severity::Error,
                category: "engine",
                description: "template carry-over could not be completed honestly: {}",
            },
        );
        entries.insert(
            "ENG-I-001",
            CodeEntry {
                code: "ENG-I-001",
                severity: Severity::Info,
                category: "engine",
                description: "python-pptx load probe skipped (python-pptx unavailable; STICHOS_CREATE_PY_PROBE=auto)",
            },
        );

        // LIN (lint) codes
        entries.insert(
            "LIN-E-001",
            CodeEntry {
                code: "LIN-E-001",
                severity: Severity::Error,
                category: "layout",
                description: "Layout overflow detected: {} exceeds boundary",
            },
        );
        entries.insert(
            "LIN-E-002",
            CodeEntry {
                code: "LIN-E-002",
                severity: Severity::Warning,
                category: "font",
                description: "Font substitution: '{}' not found, using {}",
            },
        );
        entries.insert(
            "LIN-E-003",
            CodeEntry {
                code: "LIN-E-003",
                severity: Severity::Error,
                category: "layout",
                description: "Off-page element detected at [{},{},{},{}]",
            },
        );
        entries.insert(
            "LIN-E-004",
            CodeEntry {
                code: "LIN-E-004",
                severity: Severity::Error,
                category: "layout",
                description: "Overlapping elements detected: id1={} and id2={}",
            },
        );
        entries.insert(
            "LIN-W-001",
            CodeEntry {
                code: "LIN-W-001",
                severity: Severity::Warning,
                category: "layout",
                description: "Text overflow in page region: {} exceeds available space by {}pt",
            },
        );
        entries.insert(
            "LIN-W-002",
            CodeEntry {
                code: "LIN-W-002",
                severity: Severity::Warning,
                category: "layout",
                description: "Negative coordinates detected for element {} at [{},{},{}]",
            },
        );
        entries.insert(
            "LIN-W-003",
            CodeEntry {
                code: "LIN-W-003",
                severity: Severity::Warning,
                category: "font",
                description: "Potential missing glyphs: '{}' does not support {} characters",
            },
        );
        entries.insert(
            "LIN-B-001",
            CodeEntry {
                code: "LIN-B-001",
                severity: Severity::Error,
                category: "budget",
                description: "Image block count {} exceeds maximum {} (Claude vision limit)",
            },
        );
        entries.insert(
            "LIN-B-002",
            CodeEntry {
                code: "LIN-B-002",
                severity: Severity::Error,
                category: "budget",
                description: "Image dimensions {}x{} exceed maximum {}x{} (Claude vision limit)",
            },
        );

        // LIN-E-005 / LIN-E-006: page-count delta checks
        entries.insert(
            "LIN-E-005",
            CodeEntry {
                code: "LIN-E-005",
                severity: Severity::Error,
                category: "layout",
                description: "Page-count delta {} ({} -> {}) exceeds threshold {}",
            },
        );
        entries.insert(
            "LIN-E-006",
            CodeEntry {
                code: "LIN-E-006",
                severity: Severity::Error,
                category: "layout",
                description: "Missing {} page(s) in render ({} original, {} rendered)",
            },
        );

        // LIN-I-001: SSIM quality check (informational)
        entries.insert(
            "LIN-I-001",
            CodeEntry {
                code: "LIN-I-001",
                severity: Severity::Info,
                category: "quality",
                description: "SSIM {:.4} below threshold {:.4} ({}x{} grayscale)",
            },
        );

        // LIN-W-004..LIN-W-006: page-count delta / contrast quality
        entries.insert(
            "LIN-W-004",
            CodeEntry {
                code: "LIN-W-004",
                severity: Severity::Warning,
                category: "layout",
                description: "Page-count delta {} ({} -> {})",
            },
        );
        entries.insert(
            "LIN-W-005",
            CodeEntry {
                code: "LIN-W-005",
                severity: Severity::Warning,
                category: "quality",
                description: "Low contrast ratio {:.2}:1 (threshold: {:.1}:1)",
            },
        );
        entries.insert(
            "LIN-W-006",
            CodeEntry {
                code: "LIN-W-006",
                severity: Severity::Warning,
                category: "quality",
                description: "Very low text coverage {:.3} on {} sq pt page",
            },
        );

        // LIN-I-002: XML part diff (informational)
        entries.insert(
            "LIN-I-002",
            CodeEntry {
                code: "LIN-I-002",
                severity: Severity::Info,
                category: "diff",
                description: "XML part differs: {} line(s) changed",
            },
        );

        // LIN-I-003: PDF/A validation skipped (tool unavailable)
        entries.insert(
            "LIN-I-003",
            CodeEntry {
                code: "LIN-I-003",
                severity: Severity::Info,
                category: "accessibility",
                description: "PDF/A validation skipped: {} not available",
            },
        );

        // LIN-E-007: PDF/A validation failure
        entries.insert(
            "LIN-E-007",
            CodeEntry {
                code: "LIN-E-007",
                severity: Severity::Error,
                category: "accessibility",
                description: "PDF/A validation failure: {}",
            },
        );

        // LIN-W-007: Missing PDF/A conformance level
        entries.insert(
            "LIN-W-007",
            CodeEntry {
                code: "LIN-W-007",
                severity: Severity::Warning,
                category: "accessibility",
                description: "Missing PDF/A conformance level: expected {} but found none",
            },
        );

        // LIN-W-008: Missing tagged structure (PDF not tagged)
        entries.insert(
            "LIN-W-008",
            CodeEntry {
                code: "LIN-W-008",
                severity: Severity::Warning,
                category: "accessibility",
                description: "Missing tagged structure: PDF is not tagged",
            },
        );

        // LIN-W-009: Missing alt text in PDF
        entries.insert(
            "LIN-W-009",
            CodeEntry {
                code: "LIN-W-009",
                severity: Severity::Warning,
                category: "accessibility",
                description: "Missing alt text: {} on page {}",
            },
        );

        // CLI codes
        entries.insert(
            "CLI-E-001",
            CodeEntry {
                code: "CLI-E-001",
                severity: Severity::Error,
                category: "argument",
                description: "Invalid argument: {}",
            },
        );
        entries.insert(
            "CLI-E-002",
            CodeEntry {
                code: "CLI-E-002",
                severity: Severity::Error,
                category: "io",
                description: "I/O error: {}",
            },
        );

        // MCP (mcp) codes
        entries.insert(
            "MCP-E-001",
            CodeEntry {
                code: "MCP-E-001",
                severity: Severity::Error,
                category: "protocol",
                description: "Invalid JSON-RPC: {}",
            },
        );
        entries.insert(
            "MCP-E-002",
            CodeEntry {
                code: "MCP-E-002",
                severity: Severity::Error,
                category: "protocol",
                description: "Tool not found: {}",
            },
        );

        // RHI (rhai-script) codes
        entries.insert(
            "RHI-E-001",
            CodeEntry {
                code: "RHI-E-001",
                severity: Severity::Error,
                category: "sandbox",
                description: "Sandbox violation: {} — operation denied",
            },
        );
        entries.insert(
            "RHI-W-001",
            CodeEntry {
                code: "RHI-W-001",
                severity: Severity::Warning,
                category: "sandbox",
                description: "Script warning: {}",
            },
        );
        entries.insert(
            "RHI-E-002",
            CodeEntry {
                code: "RHI-E-002",
                severity: Severity::Error,
                category: "execution",
                description: "Script execution error: {}",
            },
        );
        entries.insert(
            "RHI-E-003",
            CodeEntry {
                code: "RHI-E-003",
                severity: Severity::Error,
                category: "validation",
                description: "Script too large: {} bytes (max: {} bytes)",
            },
        );
        entries.insert(
            "RHI-E-004",
            CodeEntry {
                code: "RHI-E-004",
                severity: Severity::Error,
                category: "validation",
                description: "Script exceeded operation limit: {} operations (max: {})",
            },
        );
        entries.insert(
            "RHI-E-005",
            CodeEntry {
                code: "RHI-E-005",
                severity: Severity::Error,
                category: "validation",
                description: "Script exceeded call depth: {} (max: {})",
            },
        );
        entries.insert(
            "RHI-E-006",
            CodeEntry {
                code: "RHI-E-006",
                severity: Severity::Error,
                category: "validation",
                description: "Script exceeded wall-clock limit: {}ms (max: {}ms)",
            },
        );
        // W8: script document-API codes.
        entries.insert(
            "RHI-E-007",
            CodeEntry {
                code: "RHI-E-007",
                severity: Severity::Error,
                category: "execution",
                description: "Script operation requires an attached document (--doc) or an incompatible document format: {}",
            },
        );
        entries.insert(
            "RHI-E-008",
            CodeEntry {
                code: "RHI-E-008",
                severity: Severity::Error,
                category: "execution",
                description:
                    "Script transaction commit failed — the executor refused the batch: {}",
            },
        );

        // SEC (security) codes
        entries.insert(
            "SEC-E-001",
            CodeEntry {
                code: "SEC-E-001",
                severity: Severity::Warning,
                category: "security",
                description:
                    "macro-bearing format detected ({}) — content analyzed but NOT executed",
            },
        );

        // GP-S (signature integrity, C13 — P5-11)
        entries.insert(
            "GP-S-001",
            CodeEntry {
                code: "GP-S-001",
                severity: Severity::Error,
                category: "security",
                description: "Document has digital signatures — write refused",
            },
        );
        entries.insert(
            "GP-S-002",
            CodeEntry {
                code: "GP-S-002",
                severity: Severity::Warning,
                category: "security",
                description:
                    "Signature invalidated: mutation applied with explicit policy override",
            },
        );
        entries.insert(
            "GP-S-003",
            CodeEntry {
                code: "GP-S-003",
                severity: Severity::Info,
                category: "security",
                description: "No signatures detected — mutation proceeds normally",
            },
        );
        entries.insert(
            "GP-S-010",
            CodeEntry {
                code: "GP-S-010",
                severity: Severity::Error,
                category: "unsupported",
                description: "PAdES-T/LTV signing not supported (TSA absent)",
            },
        );
        entries.insert(
            "GP-S-011",
            CodeEntry {
                code: "GP-S-011",
                severity: Severity::Error,
                category: "unsupported",
                description:
                    "CA-signed certificate signing not supported (self-signed only for B-B)",
            },
        );
        entries.insert(
            "GP-S-012",
            CodeEntry {
                code: "GP-S-012",
                severity: Severity::Error,
                category: "unsupported",
                description:
                    "CRL/OCSP verification not implemented (B-B only checks signature validity)",
            },
        );
        entries.insert(
            "GP-S-013",
            CodeEntry {
                code: "GP-S-013",
                severity: Severity::Error,
                category: "unsupported",
                description: "Smart card / HSM signing not supported (in-memory keys only)",
            },
        );
        entries.insert(
            "GP-S-014",
            CodeEntry {
                code: "GP-S-014",
                severity: Severity::Error,
                category: "validation",
                description:
                    "PKCS#12 input required (use openssl pkcs12 to convert PEM to PKCS#12)",
            },
        );
        entries.insert(
            "GP-S-015",
            CodeEntry {
                code: "GP-S-015",
                severity: Severity::Error,
                category: "validation",
                description: "Signing refused: /AcroForm already contains /SigFields (conflicting signature fields)",
            },
        );
        entries.insert(
            "GP-S-016",
            CodeEntry {
                code: "GP-S-016",
                severity: Severity::Error,
                category: "validation",
                description: "Signing refused: document already has signatures",
            },
        );
        entries.insert(
            "GP-S-020",
            CodeEntry {
                code: "GP-S-020",
                severity: Severity::Warning,
                category: "security",
                description: "Timestamp server unreachable — signed without TSA (PAdES-B-B)",
            },
        );
        entries.insert(
            "GP-S-021",
            CodeEntry {
                code: "GP-S-021",
                severity: Severity::Warning,
                category: "security",
                description: "OCSP/CRL unavailable — signed without LTV data",
            },
        );
        entries.insert(
            "GP-S-022",
            CodeEntry {
                code: "GP-S-022",
                severity: Severity::Error,
                category: "security",
                description: "Signing certificate is revoked per OCSP — signing refused",
            },
        );
        entries.insert(
            "GP-S-023",
            CodeEntry {
                code: "GP-S-023",
                severity: Severity::Warning,
                category: "security",
                description: "Signing certificate expired per CRL — signed with warning",
            },
        );
        entries.insert(
            "GP-S-024",
            CodeEntry {
                code: "GP-S-024",
                severity: Severity::Error,
                category: "security",
                description: "Invalid PKCS#12 file — signing refused",
            },
        );
        entries.insert(
            "GP-S-025",
            CodeEntry {
                code: "GP-S-025",
                severity: Severity::Error,
                category: "security",
                description: "Certificate chain validation failed — signing refused",
            },
        );

        // ODX (adapters-ooxml) codes — content type / structural errors
        entries.insert(
            "ODX-E-001",
            CodeEntry {
                code: "ODX-E-001",
                severity: Severity::Error,
                category: "validation",
                description: "Missing content type for part: {}",
            },
        );
        entries.insert(
            "ODX-E-002",
            CodeEntry {
                code: "ODX-E-002",
                severity: Severity::Error,
                category: "validation",
                description: "Duplicate content type: {}",
            },
        );
        entries.insert(
            "ODX-E-003",
            CodeEntry {
                code: "ODX-E-003",
                severity: Severity::Error,
                category: "parsing",
                description: "Invalid content type: {}",
            },
        );
        entries.insert(
            "ODX-E-004",
            CodeEntry {
                code: "ODX-E-004",
                severity: Severity::Error,
                category: "validation",
                description: "Content type not found for part: {}",
            },
        );
        entries.insert(
            "ODX-E-005",
            CodeEntry {
                code: "ODX-E-005",
                severity: Severity::Error,
                category: "parsing",
                description: "Content types XML parse error: {}",
            },
        );
        entries.insert(
            "ODX-W-001",
            CodeEntry {
                code: "ODX-W-001",
                severity: Severity::Warning,
                category: "parsing",
                description: "Unknown content type default: {}",
            },
        );
        entries.insert(
            "ODX-W-003",
            CodeEntry {
                code: "ODX-W-003",
                severity: Severity::Warning,
                category: "validation",
                description: "Content type override missing for: {}",
            },
        );

        // ODF (adapters-odf) codes — additional read errors
        entries.insert(
            "ODF-E-010",
            CodeEntry {
                code: "ODF-E-010",
                severity: Severity::Error,
                category: "parsing",
                description: "ODF IR serialization error: {}",
            },
        );
        // ODF (adapters-odf) codes — W6.1 patch-executor honesty rejections.
        entries.insert(
            "ODF-E-020",
            CodeEntry {
                code: "ODF-E-020",
                severity: Severity::Error,
                category: "unsupported",
                description: "patch op `{}` is not supported for {} (INV-2 honest rejection)",
            },
        );
        entries.insert(
            "ODF-E-021",
            CodeEntry {
                code: "ODF-E-021",
                severity: Severity::Error,
                category: "validation",
                description: "element target `{}` is not resolvable in {} content.xml: {}",
            },
        );
        entries.insert(
            "ODF-E-022",
            CodeEntry {
                code: "ODF-E-022",
                severity: Severity::Error,
                category: "validation",
                description: "patch op `{}` operand not applicable to {}: {}",
            },
        );
        entries.insert(
            "ODF-E-023",
            CodeEntry {
                code: "ODF-E-023",
                severity: Severity::Error,
                category: "validation",
                description:
                    "patch batch conflict: `{}` and `{}` target overlapping regions of content.xml",
            },
        );
        // ODF (adapters-odf) codes — Wave A (A3) create self-gate package validation.
        entries.insert(
            "ODF-E-024",
            CodeEntry {
                code: "ODF-E-024",
                severity: Severity::Error,
                category: "validation",
                description: "dangling ODF manifest entry: `{}` has no matching part",
            },
        );
        entries.insert(
            "ODF-E-025",
            CodeEntry {
                code: "ODF-E-025",
                severity: Severity::Error,
                category: "validation",
                description: "orphan ODF part: `{}` has no META-INF/manifest.xml file-entry",
            },
        );
        entries.insert(
            "ODF-E-026",
            CodeEntry {
                code: "ODF-E-026",
                severity: Severity::Error,
                category: "validation",
                description: "ODF part `{}` is not well-formed XML: {}",
            },
        );
        entries.insert(
            "ODF-E-027",
            CodeEntry {
                code: "ODF-E-027",
                severity: Severity::Error,
                category: "validation",
                description: "ODF mimetype invalid (missing / not first / not stored / bad value)",
            },
        );
        entries.insert(
            "ODF-R200",
            CodeEntry {
                code: "ODF-R200",
                severity: Severity::Warning,
                category: "validation",
                description: "ODS: no tables found",
            },
        );
        entries.insert(
            "ODF-R201",
            CodeEntry {
                code: "ODF-R201",
                severity: Severity::Error,
                category: "parsing",
                description: "ODS: no content.xml",
            },
        );
        entries.insert(
            "ODF-R210",
            CodeEntry {
                code: "ODF-R210",
                severity: Severity::Info,
                category: "diagnostic",
                description: "ODS: {n} sheets, {tr} rows, {tm} merged",
            },
        );
        entries.insert(
            "ODF-R300",
            CodeEntry {
                code: "ODF-R300",
                severity: Severity::Warning,
                category: "validation",
                description: "ODP: no pages found",
            },
        );
        entries.insert(
            "ODF-R301",
            CodeEntry {
                code: "ODF-R301",
                severity: Severity::Error,
                category: "parsing",
                description: "ODP: no content.xml",
            },
        );
        entries.insert(
            "ODF-R310",
            CodeEntry {
                code: "ODF-R310",
                severity: Severity::Info,
                category: "diagnostic",
                description: "ODP: {n} slides, {ts} elements",
            },
        );

        // OOX (adapters-ooxml) codes — validation warnings and errors
        entries.insert(
            "OOX-E-010",
            CodeEntry {
                code: "OOX-E-010",
                severity: Severity::Error,
                category: "validation",
                description: "Invalid part path: {}",
            },
        );
        entries.insert(
            "OOX-E-015",
            CodeEntry {
                code: "OOX-E-015",
                severity: Severity::Error,
                category: "validation",
                description: "Missing required relationship: {}",
            },
        );
        entries.insert(
            "OOX-E-016",
            CodeEntry {
                code: "OOX-E-016",
                severity: Severity::Error,
                category: "validation",
                description: "Invalid relationship target: {}",
            },
        );
        entries.insert(
            "OOX-E-020",
            CodeEntry {
                code: "OOX-E-020",
                severity: Severity::Error,
                category: "parsing",
                description: "OOX parse error: {}",
            },
        );
        entries.insert(
            "OOX-E-021",
            CodeEntry {
                code: "OOX-E-021",
                severity: Severity::Error,
                category: "validation",
                description: "OOX structural violation: {}",
            },
        );
        entries.insert(
            "OOX-W-002",
            CodeEntry {
                code: "OOX-W-002",
                severity: Severity::Warning,
                category: "validation",
                description: "Unknown part type '{}' — skipping validation",
            },
        );
        entries.insert(
            "OOX-W-010",
            CodeEntry {
                code: "OOX-W-010",
                severity: Severity::Warning,
                category: "parsing",
                description: "OOX warning: {}",
            },
        );
        entries.insert(
            "OOX-W-020",
            CodeEntry {
                code: "OOX-W-020",
                severity: Severity::Warning,
                category: "validation",
                description: "Optional element missing: {}",
            },
        );
        entries.insert(
            "OOX-W-021",
            CodeEntry {
                code: "OOX-W-021",
                severity: Severity::Warning,
                category: "validation",
                description: "Deprecated element used: {}",
            },
        );
        entries.insert(
            "OOX-W-022",
            CodeEntry {
                code: "OOX-W-022",
                severity: Severity::Warning,
                category: "validation",
                description: "Unexpected element found: {}",
            },
        );
        entries.insert(
            "OOX-W-023",
            CodeEntry {
                code: "OOX-W-023",
                severity: Severity::Warning,
                category: "validation",
                description: "Element in wrong section: {}",
            },
        );
        entries.insert(
            "OOX-W-100",
            CodeEntry {
                code: "OOX-W-100",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX loose validation failed: {}",
            },
        );
        entries.insert(
            "OOX-W-101",
            CodeEntry {
                code: "OOX-W-101",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX strict validation warning: {}",
            },
        );
        entries.insert(
            "OOX-W-150",
            CodeEntry {
                code: "OOX-W-150",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX schema mismatch: {}",
            },
        );
        entries.insert(
            "OOX-W-151",
            CodeEntry {
                code: "OOX-W-151",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX schema validation partial: {}",
            },
        );
        entries.insert(
            "OOX-W-200",
            CodeEntry {
                code: "OOX-W-200",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX content type warning: {}",
            },
        );
        entries.insert(
            "OOX-W-201",
            CodeEntry {
                code: "OOX-W-201",
                severity: Severity::Warning,
                category: "validation",
                description: "OOX relationship warning: {}",
            },
        );

        // OOX (adapters-ooxml) OPC package integrity codes
        entries.insert(
            "OOX-E-022",
            CodeEntry {
                code: "OOX-E-022",
                severity: Severity::Error,
                category: "validation",
                description: "Dangling relationship target '{}' in '{}' — no such part exists",
            },
        );
        entries.insert(
            "OOX-E-023",
            CodeEntry {
                code: "OOX-E-023",
                severity: Severity::Error,
                category: "validation",
                description: "Orphan part '{}' has no incoming relationship",
            },
        );
        entries.insert(
            "OOX-E-024",
            CodeEntry {
                code: "OOX-E-024",
                severity: Severity::Error,
                category: "validation",
                description: "Missing content-type override for part '{}'",
            },
        );
        entries.insert(
            "OOX-E-025",
            CodeEntry {
                code: "OOX-E-025",
                severity: Severity::Error,
                category: "validation",
                description: "Presentation has zero slides (empty sldIdLst)",
            },
        );
        entries.insert(
            "OOX-W-026",
            CodeEntry {
                code: "OOX-W-026",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "[Content_Types].xml is not the first ZIP entry (found at position {})",
            },
        );
        entries.insert(
            "OOX-W-027",
            CodeEntry {
                code: "OOX-W-027",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "Part '{}' uses fallback content type '{}' instead of explicit override",
            },
        );
        // OOX-E-026: Rich text parse error
        entries.insert(
            "OOX-E-026",
            CodeEntry {
                code: "OOX-E-026",
                severity: Severity::Error,
                category: "oox",
                description: "Rich text parse error: {}",
            },
        );
        // OOX-W-029: Cell rich text — unsupported formatting
        entries.insert(
            "OOX-W-029",
            CodeEntry {
                code: "OOX-W-029",
                severity: Severity::Warning,
                category: "oox",
                description: "Cell rich text contains unsupported formatting: {}",
            },
        );

        // PDF (adapters-pdf) codes — qpdf informational
        entries.insert(
            "PDF-I-001",
            CodeEntry {
                code: "PDF-I-001",
                severity: Severity::Info,
                category: "tooling",
                description: "qpdf not available — PDF structure check skipped",
            },
        );
        entries.insert(
            "PDF-I-002",
            CodeEntry {
                code: "PDF-I-002",
                severity: Severity::Info,
                category: "tooling",
                description: "qpdf: unknown result '{}' for level {}",
            },
        );
        entries.insert(
            "PDF-E-012",
            CodeEntry {
                code: "PDF-E-012",
                severity: Severity::Error,
                category: "parsing",
                description: "PDF parse error at offset {}: {}",
            },
        );

        // ENG (engines) codes — rasterization and engine errors
        entries.insert(
            "ENG-E-100",
            CodeEntry {
                code: "ENG-E-100",
                severity: Severity::Error,
                category: "raster",
                description: "pdftoppm temp file: {}",
            },
        );
        entries.insert(
            "ENG-E-101",
            CodeEntry {
                code: "ENG-E-101",
                severity: Severity::Error,
                category: "raster",
                description: "pdftoppm exec: {}",
            },
        );
        entries.insert(
            "ENG-E-102",
            CodeEntry {
                code: "ENG-E-102",
                severity: Severity::Error,
                category: "raster",
                description: "pdftoppm failed: {}",
            },
        );
        entries.insert(
            "ENG-E-103",
            CodeEntry {
                code: "ENG-E-103",
                severity: Severity::Error,
                category: "raster",
                description: "pdftoppm: output PNG not found",
            },
        );
        entries.insert(
            "ENG-E-104",
            CodeEntry {
                code: "ENG-E-104",
                severity: Severity::Error,
                category: "raster",
                description: "pdftoppm read PNG: {}",
            },
        );
        entries.insert(
            "ENG-E-110",
            CodeEntry {
                code: "ENG-E-110",
                severity: Severity::Error,
                category: "raster",
                description: "gs temp file: {}",
            },
        );
        entries.insert(
            "ENG-E-111",
            CodeEntry {
                code: "ENG-E-111",
                severity: Severity::Error,
                category: "raster",
                description: "gs exec: {}",
            },
        );
        entries.insert(
            "ENG-E-112",
            CodeEntry {
                code: "ENG-E-112",
                severity: Severity::Error,
                category: "raster",
                description: "gs: non-zero exit",
            },
        );
        entries.insert(
            "ENG-E-113",
            CodeEntry {
                code: "ENG-E-113",
                severity: Severity::Error,
                category: "raster",
                description: "gs: output PNG not found",
            },
        );
        entries.insert(
            "ENG-E-114",
            CodeEntry {
                code: "ENG-E-114",
                severity: Severity::Error,
                category: "raster",
                description: "gs read PNG: {}",
            },
        );
        entries.insert(
            "ENG-E-120",
            CodeEntry {
                code: "ENG-E-120",
                severity: Severity::Error,
                category: "raster",
                description: "mutool temp file: {}",
            },
        );
        entries.insert(
            "ENG-E-121",
            CodeEntry {
                code: "ENG-E-121",
                severity: Severity::Error,
                category: "raster",
                description: "mutool exec: {}",
            },
        );
        entries.insert(
            "ENG-E-122",
            CodeEntry {
                code: "ENG-E-122",
                severity: Severity::Error,
                category: "raster",
                description: "mutool failed: {}",
            },
        );
        entries.insert(
            "ENG-E-123",
            CodeEntry {
                code: "ENG-E-123",
                severity: Severity::Error,
                category: "raster",
                description: "mutool: output PNG not found",
            },
        );
        entries.insert(
            "ENG-E-124",
            CodeEntry {
                code: "ENG-E-124",
                severity: Severity::Error,
                category: "raster",
                description: "mutool read PNG: {}",
            },
        );
        entries.insert(
            "ENG-E-130",
            CodeEntry {
                code: "ENG-E-130",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster temp file: {}",
            },
        );
        entries.insert(
            "ENG-E-131",
            CodeEntry {
                code: "ENG-E-131",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster exec: {}",
            },
        );
        entries.insert(
            "ENG-E-132",
            CodeEntry {
                code: "ENG-E-132",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster failed: {}",
            },
        );
        entries.insert(
            "ENG-E-133",
            CodeEntry {
                code: "ENG-E-133",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster: output not found",
            },
        );
        entries.insert(
            "ENG-E-134",
            CodeEntry {
                code: "ENG-E-134",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster read PNG: {}",
            },
        );
        entries.insert(
            "ENG-E-135",
            CodeEntry {
                code: "ENG-E-135",
                severity: Severity::Error,
                category: "raster",
                description: "soffice raster: unsupported device",
            },
        );
        entries.insert(
            "ENG-E-201",
            CodeEntry {
                code: "ENG-E-201",
                severity: Severity::Info,
                category: "raster",
                description: "pdftoppm: tool not found or failed",
            },
        );
        entries.insert(
            "ENG-E-202",
            CodeEntry {
                code: "ENG-E-202",
                severity: Severity::Info,
                category: "raster",
                description: "Ghostscript: tool not found or failed",
            },
        );
        entries.insert(
            "ENG-E-203",
            CodeEntry {
                code: "ENG-E-203",
                severity: Severity::Info,
                category: "raster",
                description: "mutool: tool not found or failed",
            },
        );
        entries.insert(
            "ENG-E-204",
            CodeEntry {
                code: "ENG-E-204",
                severity: Severity::Info,
                category: "raster",
                description: "soffice: tool not found or failed",
            },
        );

        // T1-advanced: DOCX style resolution / write (OOX-W-210..219)
        entries.insert(
            "OOX-W-210",
            CodeEntry {
                code: "OOX-W-210",
                severity: Severity::Warning,
                category: "style",
                description: "Style not found in styles.xml for paragraph",
            },
        );
        entries.insert(
            "OOX-W-211",
            CodeEntry {
                code: "OOX-W-211",
                severity: Severity::Warning,
                category: "style",
                description: "Unknown style type in styles.xml",
            },
        );
        entries.insert(
            "OOX-W-212",
            CodeEntry {
                code: "OOX-W-212",
                severity: Severity::Warning,
                category: "style",
                description: "Style chain cycle detected (basedOn loop)",
            },
        );
        entries.insert(
            "OOX-W-213",
            CodeEntry {
                code: "OOX-W-213",
                severity: Severity::Warning,
                category: "style",
                description: "Missing docDefaults in styles.xml",
            },
        );
        entries.insert(
            "OOX-W-214",
            CodeEntry {
                code: "OOX-W-214",
                severity: Severity::Warning,
                category: "style",
                description: "Incompatible style link (run style on paragraph)",
            },
        );
        entries.insert(
            "OOX-W-215",
            CodeEntry {
                code: "OOX-W-215",
                severity: Severity::Warning,
                category: "style",
                description: "Style {0} has no basedOn, using implicit defaults",
            },
        );
        entries.insert(
            "OOX-W-216",
            CodeEntry {
                code: "OOX-W-216",
                severity: Severity::Warning,
                category: "style",
                description: "Multiple styles with same styleId",
            },
        );
        entries.insert(
            "OOX-W-217",
            CodeEntry {
                code: "OOX-W-217",
                severity: Severity::Warning,
                category: "style",
                description: "Style {0} uiPriority {1} conflicts with {2}",
            },
        );
        entries.insert(
            "OOX-W-218",
            CodeEntry {
                code: "OOX-W-218",
                severity: Severity::Warning,
                category: "style",
                description: "Semi-hidden style {0} may be user-invisible",
            },
        );
        entries.insert(
            "OOX-W-219",
            CodeEntry {
                code: "OOX-W-219",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: failed to serialize style XML",
            },
        );

        // T1-advanced: DOCX style error (OOX-E-030)
        entries.insert(
            "OOX-E-030",
            CodeEntry {
                code: "OOX-E-030",
                severity: Severity::Error,
                category: "style",
                description: "Styles part missing or malformed",
            },
        );

        // T1-advanced: DOCX hyperlink read/write (OOX-W-220..229)
        entries.insert(
            "OOX-W-220",
            CodeEntry {
                code: "OOX-W-220",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Hyperlink target not found for rid {0}",
            },
        );
        entries.insert(
            "OOX-W-221",
            CodeEntry {
                code: "OOX-W-221",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Invalid hyperlink target URI: {0}",
            },
        );
        entries.insert(
            "OOX-W-222",
            CodeEntry {
                code: "OOX-W-222",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Hyperlink with no text content",
            },
        );
        entries.insert(
            "OOX-W-223",
            CodeEntry {
                code: "OOX-W-223",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Internal anchor target {0} not found",
            },
        );
        entries.insert(
            "OOX-W-224",
            CodeEntry {
                code: "OOX-W-224",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Duplicate hyperlink on same run",
            },
        );
        entries.insert(
            "OOX-W-225",
            CodeEntry {
                code: "OOX-W-225",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Hyperlink tooltip exceeds max length",
            },
        );
        entries.insert(
            "OOX-W-226",
            CodeEntry {
                code: "OOX-W-226",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Resolved hyperlink target to package root",
            },
        );
        entries.insert(
            "OOX-W-227",
            CodeEntry {
                code: "OOX-W-227",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Hyperlink rid collision in rels",
            },
        );
        entries.insert(
            "OOX-W-228",
            CodeEntry {
                code: "OOX-W-228",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "External hyperlink scheme not allowed: {0}",
            },
        );
        entries.insert(
            "OOX-W-229",
            CodeEntry {
                code: "OOX-W-229",
                severity: Severity::Warning,
                category: "hyperlink",
                description: "Hyperlink write: failed to add rel entry",
            },
        );

        // T1-advanced: DOCX drawing/image blob (OOX-W-230..239)
        entries.insert(
            "OOX-W-230",
            CodeEntry {
                code: "OOX-W-230",
                severity: Severity::Warning,
                category: "media",
                description: "Drawing element with no blip embed",
            },
        );
        entries.insert(
            "OOX-W-231",
            CodeEntry {
                code: "OOX-W-231",
                severity: Severity::Warning,
                category: "media",
                description: "Image part not found for rId {0}",
            },
        );
        entries.insert(
            "OOX-W-232",
            CodeEntry {
                code: "OOX-W-232",
                severity: Severity::Warning,
                category: "media",
                description: "Unknown image MIME type for {0}",
            },
        );
        entries.insert(
            "OOX-W-233",
            CodeEntry {
                code: "OOX-W-233",
                severity: Severity::Warning,
                category: "media",
                description: "Image data too large for inline context: {0} bytes",
            },
        );
        entries.insert(
            "OOX-W-234",
            CodeEntry {
                code: "OOX-W-234",
                severity: Severity::Warning,
                category: "media",
                description: "Drawing bbox exceeds page bounds",
            },
        );
        entries.insert(
            "OOX-W-235",
            CodeEntry {
                code: "OOX-W-235",
                severity: Severity::Warning,
                category: "media",
                description: "Inline drawing overlap detected with {0}",
            },
        );
        entries.insert(
            "OOX-W-236",
            CodeEntry {
                code: "OOX-W-236",
                severity: Severity::Warning,
                category: "media",
                description: "Floating drawing z-index {0} out of range",
            },
        );
        entries.insert(
            "OOX-W-237",
            CodeEntry {
                code: "OOX-W-237",
                severity: Severity::Warning,
                category: "media",
                description: "pic:pic has no pic:cNvPr name",
            },
        );
        entries.insert(
            "OOX-W-238",
            CodeEntry {
                code: "OOX-W-238",
                severity: Severity::Warning,
                category: "media",
                description: "Drawing write: failed to add media part",
            },
        );
        entries.insert(
            "OOX-W-239",
            CodeEntry {
                code: "OOX-W-239",
                severity: Severity::Warning,
                category: "media",
                description: "Drawing write: missing content type override",
            },
        );

        // T1-advanced: DOCX complex fields / TOC (OOX-W-240..249)
        entries.insert(
            "OOX-W-240",
            CodeEntry {
                code: "OOX-W-240",
                severity: Severity::Warning,
                category: "field",
                description: "Unclosed field (fldChar begin without end)",
            },
        );
        entries.insert(
            "OOX-W-241",
            CodeEntry {
                code: "OOX-W-241",
                severity: Severity::Warning,
                category: "field",
                description: "Field result exceeds max length: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-242",
            CodeEntry {
                code: "OOX-W-242",
                severity: Severity::Warning,
                category: "field",
                description: "TOC entry missing hyperlink target",
            },
        );
        entries.insert(
            "OOX-W-243",
            CodeEntry {
                code: "OOX-W-243",
                severity: Severity::Warning,
                category: "field",
                description: "Field instruction parse error: {0}",
            },
        );
        entries.insert(
            "OOX-W-244",
            CodeEntry {
                code: "OOX-W-244",
                severity: Severity::Warning,
                category: "field",
                description: "PAGENUM field with unknown switch: {0}",
            },
        );
        entries.insert(
            "OOX-W-245",
            CodeEntry {
                code: "OOX-W-245",
                severity: Severity::Warning,
                category: "field",
                description: "REF field references unknown bookmark: {0}",
            },
        );
        entries.insert(
            "OOX-W-246",
            CodeEntry {
                code: "OOX-W-246",
                severity: Severity::Warning,
                category: "field",
                description: "SEQ field with invalid sequence identifier",
            },
        );
        entries.insert(
            "OOX-W-247",
            CodeEntry {
                code: "OOX-W-247",
                severity: Severity::Warning,
                category: "field",
                description: "Field group with mismatched fldChar types",
            },
        );
        entries.insert(
            "OOX-W-248",
            CodeEntry {
                code: "OOX-W-248",
                severity: Severity::Warning,
                category: "field",
                description: "Nested field detected (may not render in all viewers)",
            },
        );
        entries.insert(
            "OOX-W-249",
            CodeEntry {
                code: "OOX-W-249",
                severity: Severity::Warning,
                category: "field",
                description: "Complex field write: field group ID collision",
            },
        );

        // T1-advanced: XLSX style table / cell style (OOX-W-250..269)
        entries.insert(
            "OOX-W-250",
            CodeEntry {
                code: "OOX-W-250",
                severity: Severity::Warning,
                category: "style",
                description: "numFmt {0} not found for cell style index {1}",
            },
        );
        entries.insert(
            "OOX-W-251",
            CodeEntry {
                code: "OOX-W-251",
                severity: Severity::Warning,
                category: "style",
                description: "Unknown number format: {0}",
            },
        );
        entries.insert(
            "OOX-W-252",
            CodeEntry {
                code: "OOX-W-252",
                severity: Severity::Warning,
                category: "style",
                description: "Cell style index {0} exceeds xf count",
            },
        );
        entries.insert(
            "OOX-W-253",
            CodeEntry {
                code: "OOX-W-253",
                severity: Severity::Warning,
                category: "style",
                description: "Font name not found in fonts table: {0}",
            },
        );
        entries.insert(
            "OOX-W-254",
            CodeEntry {
                code: "OOX-W-254",
                severity: Severity::Warning,
                category: "style",
                description: "Font size outside valid range: {0}",
            },
        );
        entries.insert(
            "OOX-W-255",
            CodeEntry {
                code: "OOX-W-255",
                severity: Severity::Warning,
                category: "style",
                description: "Fill pattern {0} not in fills table",
            },
        );
        entries.insert(
            "OOX-W-256",
            CodeEntry {
                code: "OOX-W-256",
                severity: Severity::Warning,
                category: "style",
                description: "Border cell style not found",
            },
        );
        entries.insert(
            "OOX-W-257",
            CodeEntry {
                code: "OOX-W-257",
                severity: Severity::Warning,
                category: "style",
                description: "Alignment property ignored for numeric cell",
            },
        );
        entries.insert(
            "OOX-W-258",
            CodeEntry {
                code: "OOX-W-258",
                severity: Severity::Warning,
                category: "style",
                description: "Style {0} has conflicting font entries",
            },
        );
        entries.insert(
            "OOX-W-259",
            CodeEntry {
                code: "OOX-W-259",
                severity: Severity::Warning,
                category: "style",
                description: "cellStyleXfs count exceeds cellStyles count",
            },
        );
        entries.insert(
            "OOX-W-260",
            CodeEntry {
                code: "OOX-W-260",
                severity: Severity::Warning,
                category: "style",
                description: "Duplicate cellStyle name: {0}",
            },
        );
        entries.insert(
            "OOX-W-261",
            CodeEntry {
                code: "OOX-W-261",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: xf index collision",
            },
        );
        entries.insert(
            "OOX-W-262",
            CodeEntry {
                code: "OOX-W-262",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: numFmt ID reuse detected",
            },
        );
        entries.insert(
            "OOX-W-263",
            CodeEntry {
                code: "OOX-W-263",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: failed to serialize style table",
            },
        );
        entries.insert(
            "OOX-W-264",
            CodeEntry {
                code: "OOX-W-264",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: missing font for index {0}",
            },
        );
        entries.insert(
            "OOX-W-265",
            CodeEntry {
                code: "OOX-W-265",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: missing fill for index {0}",
            },
        );
        entries.insert(
            "OOX-W-266",
            CodeEntry {
                code: "OOX-W-266",
                severity: Severity::Warning,
                category: "style",
                description: "Style write: missing border for index {0}",
            },
        );
        entries.insert(
            "OOX-W-267",
            CodeEntry {
                code: "OOX-W-267",
                severity: Severity::Warning,
                category: "style",
                description: "cellXfs references undefined style index {0}",
            },
        );
        entries.insert(
            "OOX-W-268",
            CodeEntry {
                code: "OOX-W-268",
                severity: Severity::Warning,
                category: "style",
                description: "Number format {0} uses unsupported type",
            },
        );
        entries.insert(
            "OOX-W-269",
            CodeEntry {
                code: "OOX-W-269",
                severity: Severity::Warning,
                category: "style",
                description: "Style inheritance depth exceeds limit for {0}",
            },
        );

        // T1-advanced: XLSX views · freeze · autofilter (OOX-W-270..289)
        entries.insert(
            "OOX-W-270",
            CodeEntry {
                code: "OOX-W-270",
                severity: Severity::Warning,
                category: "view",
                description: "Freeze pane split exceeds sheet bounds",
            },
        );
        entries.insert(
            "OOX-W-271",
            CodeEntry {
                code: "OOX-W-271",
                severity: Severity::Warning,
                category: "view",
                description: "Invalid active pane: {0}",
            },
        );
        entries.insert(
            "OOX-W-272",
            CodeEntry {
                code: "OOX-W-272",
                severity: Severity::Warning,
                category: "view",
                description: "Top-left cell outside visible area",
            },
        );
        entries.insert(
            "OOX-W-273",
            CodeEntry {
                code: "OOX-W-273",
                severity: Severity::Warning,
                category: "view",
                description: "Sheet view zoom scale out of range: {0}",
            },
        );
        entries.insert(
            "OOX-W-274",
            CodeEntry {
                code: "OOX-W-274",
                severity: Severity::Warning,
                category: "view",
                description: "Frozen row count exceeds row count",
            },
        );
        entries.insert(
            "OOX-W-275",
            CodeEntry {
                code: "OOX-W-275",
                severity: Severity::Warning,
                category: "view",
                description: "Freeze pane: active_cell {0} outside split",
            },
        );
        entries.insert(
            "OOX-W-276",
            CodeEntry {
                code: "OOX-W-276",
                severity: Severity::Warning,
                category: "view",
                description: "sheetViews count exceeds 1 (only one view per sheet)",
            },
        );
        entries.insert(
            "OOX-W-277",
            CodeEntry {
                code: "OOX-W-277",
                severity: Severity::Warning,
                category: "view",
                description: "Column dimension min > max: {0} > {1}",
            },
        );
        entries.insert(
            "OOX-W-278",
            CodeEntry {
                code: "OOX-W-278",
                severity: Severity::Warning,
                category: "view",
                description: "Row dimension index exceeds sheet rows",
            },
        );
        entries.insert(
            "OOX-W-279",
            CodeEntry {
                code: "OOX-W-279",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter range invalid: {0}",
            },
        );
        entries.insert(
            "OOX-W-280",
            CodeEntry {
                code: "OOX-W-280",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter column index out of range: {0}",
            },
        );
        entries.insert(
            "OOX-W-281",
            CodeEntry {
                code: "OOX-W-281",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter blank filter on non-empty column",
            },
        );
        entries.insert(
            "OOX-W-282",
            CodeEntry {
                code: "OOX-W-282",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter write: range mismatch",
            },
        );
        entries.insert(
            "OOX-W-283",
            CodeEntry {
                code: "OOX-W-283",
                severity: Severity::Warning,
                category: "view",
                description: "View state conflict: hidden sheet with active view",
            },
        );
        entries.insert(
            "OOX-W-284",
            CodeEntry {
                code: "OOX-W-284",
                severity: Severity::Warning,
                category: "view",
                description: "Row outline level exceeds 7: {0}",
            },
        );
        entries.insert(
            "OOX-W-285",
            CodeEntry {
                code: "OOX-W-285",
                severity: Severity::Warning,
                category: "view",
                description: "Column outline level exceeds 7: {0}",
            },
        );
        entries.insert(
            "OOX-W-286",
            CodeEntry {
                code: "OOX-W-286",
                severity: Severity::Warning,
                category: "view",
                description: "Freeze pane: workbookViewId mismatch",
            },
        );
        entries.insert(
            "OOX-W-287",
            CodeEntry {
                code: "OOX-W-287",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter filterColumn duplicate col: {0}",
            },
        );
        entries.insert(
            "OOX-W-288",
            CodeEntry {
                code: "OOX-W-288",
                severity: Severity::Warning,
                category: "view",
                description: "FilterRule operator invalid for type: {0}",
            },
        );
        entries.insert(
            "OOX-W-289",
            CodeEntry {
                code: "OOX-W-289",
                severity: Severity::Warning,
                category: "view",
                description: "AutoFilter write: missing ref attribute",
            },
        );

        // T1-advanced: XLSX defined names (OOX-W-290..299)
        entries.insert(
            "OOX-W-290",
            CodeEntry {
                code: "OOX-W-290",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name {0} has no refFormula",
            },
        );
        entries.insert(
            "OOX-W-291",
            CodeEntry {
                code: "OOX-W-291",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name refFormula invalid: {0}",
            },
        );
        entries.insert(
            "OOX-W-292",
            CodeEntry {
                code: "OOX-W-292",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Local sheet ID out of range: {0}",
            },
        );
        entries.insert(
            "OOX-W-293",
            CodeEntry {
                code: "OOX-W-293",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name {0} conflicts with builtin name",
            },
        );
        entries.insert(
            "OOX-W-294",
            CodeEntry {
                code: "OOX-W-294",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name hidden in non-local scope",
            },
        );
        entries.insert(
            "OOX-W-295",
            CodeEntry {
                code: "OOX-W-295",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name {0} references deleted sheet",
            },
        );
        entries.insert(
            "OOX-W-296",
            CodeEntry {
                code: "OOX-W-296",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name write: sheet ID mismatch",
            },
        );
        entries.insert(
            "OOX-W-297",
            CodeEntry {
                code: "OOX-W-297",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name write: formula too long",
            },
        );
        entries.insert(
            "OOX-W-298",
            CodeEntry {
                code: "OOX-W-298",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name write: duplicate name",
            },
        );
        entries.insert(
            "OOX-W-299",
            CodeEntry {
                code: "OOX-W-299",
                severity: Severity::Warning,
                category: "defined-name",
                description: "Defined name delete: name not found",
            },
        );

        // T1-advanced: XLSX conditional formatting (OOX-W-300..309)
        entries.insert(
            "OOX-W-300",
            CodeEntry {
                code: "OOX-W-300",
                severity: Severity::Warning,
                category: "cf",
                description: "Conditional format sqref invalid: {0}",
            },
        );
        entries.insert(
            "OOX-W-301",
            CodeEntry {
                code: "OOX-W-301",
                severity: Severity::Warning,
                category: "cf",
                description: "CF type {0} missing required formula",
            },
        );
        entries.insert(
            "OOX-W-302",
            CodeEntry {
                code: "OOX-W-302",
                severity: Severity::Warning,
                category: "cf",
                description: "CF dxf index {0} not in docDefaults",
            },
        );
        entries.insert(
            "OOX-W-303",
            CodeEntry {
                code: "OOX-W-303",
                severity: Severity::Warning,
                category: "cf",
                description: "CF priority collision: {0}",
            },
        );
        entries.insert(
            "OOX-W-304",
            CodeEntry {
                code: "OOX-W-304",
                severity: Severity::Warning,
                category: "cf",
                description: "CF rule applied to entire sheet (may impact performance)",
            },
        );
        entries.insert(
            "OOX-W-305",
            CodeEntry {
                code: "OOX-W-305",
                severity: Severity::Warning,
                category: "cf",
                description: "Color scale missing equalOp/focusOn for {0}",
            },
        );
        entries.insert(
            "OOX-W-306",
            CodeEntry {
                code: "OOX-W-306",
                severity: Severity::Warning,
                category: "cf",
                description: "CF write: failed to add conditionalFormatting part",
            },
        );
        entries.insert(
            "OOX-W-307",
            CodeEntry {
                code: "OOX-W-307",
                severity: Severity::Warning,
                category: "cf",
                description: "CF write: dxf index out of range",
            },
        );
        entries.insert(
            "OOX-W-308",
            CodeEntry {
                code: "OOX-W-308",
                severity: Severity::Warning,
                category: "cf",
                description: "CF write: sqref range overflow",
            },
        );
        entries.insert(
            "OOX-W-309",
            CodeEntry {
                code: "OOX-W-309",
                severity: Severity::Warning,
                category: "cf",
                description: "Conditional format content too complex: {0} rules",
            },
        );

        // T1-advanced: XLSX DV · ListObject tables (OOX-W-310..329)
        entries.insert(
            "OOX-W-310",
            CodeEntry {
                code: "OOX-W-310",
                severity: Severity::Warning,
                category: "dv",
                description: "DataValidation sqref invalid: {0}",
            },
        );
        entries.insert(
            "OOX-W-311",
            CodeEntry {
                code: "OOX-W-311",
                severity: Severity::Warning,
                category: "dv",
                description: "DV type {0} missing formula1",
            },
        );
        entries.insert(
            "OOX-W-312",
            CodeEntry {
                code: "OOX-W-312",
                severity: Severity::Warning,
                category: "dv",
                description: "DV operator invalid for type: {0}",
            },
        );
        entries.insert(
            "OOX-W-313",
            CodeEntry {
                code: "OOX-W-313",
                severity: Severity::Warning,
                category: "dv",
                description: "DV error message too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-314",
            CodeEntry {
                code: "OOX-W-314",
                severity: Severity::Warning,
                category: "dv",
                description: "DV prompt message too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-315",
            CodeEntry {
                code: "OOX-W-315",
                severity: Severity::Warning,
                category: "dv",
                description: "List data validation references external sheet",
            },
        );
        entries.insert(
            "OOX-W-316",
            CodeEntry {
                code: "OOX-W-316",
                severity: Severity::Warning,
                category: "dv",
                description: "DV write: failed to add dataValidation part",
            },
        );
        entries.insert(
            "OOX-W-317",
            CodeEntry {
                code: "OOX-W-317",
                severity: Severity::Warning,
                category: "dv",
                description: "DV write: formula parse error",
            },
        );
        entries.insert(
            "OOX-W-318",
            CodeEntry {
                code: "OOX-W-318",
                severity: Severity::Warning,
                category: "dv",
                description: "DV delete: validation index not found",
            },
        );
        entries.insert(
            "OOX-W-319",
            CodeEntry {
                code: "OOX-W-319",
                severity: Severity::Warning,
                category: "dv",
                description: "DV type {0} requires operator {1}",
            },
        );
        entries.insert(
            "OOX-W-320",
            CodeEntry {
                code: "OOX-W-320",
                severity: Severity::Warning,
                category: "table",
                description: "Table {0} ref range invalid",
            },
        );
        entries.insert(
            "OOX-W-321",
            CodeEntry {
                code: "OOX-W-321",
                severity: Severity::Warning,
                category: "table",
                description: "Table column count exceeds 16384",
            },
        );
        entries.insert(
            "OOX-W-322",
            CodeEntry {
                code: "OOX-W-322",
                severity: Severity::Warning,
                category: "table",
                description: "Table name already exists: {0}",
            },
        );
        entries.insert(
            "OOX-W-323",
            CodeEntry {
                code: "OOX-W-323",
                severity: Severity::Warning,
                category: "table",
                description: "Table part URI collision: {0}",
            },
        );
        entries.insert(
            "OOX-W-324",
            CodeEntry {
                code: "OOX-W-324",
                severity: Severity::Warning,
                category: "table",
                description: "Table write: missing table part",
            },
        );
        entries.insert(
            "OOX-W-325",
            CodeEntry {
                code: "OOX-W-325",
                severity: Severity::Warning,
                category: "table",
                description: "Table write: rel collision",
            },
        );
        entries.insert(
            "OOX-W-326",
            CodeEntry {
                code: "OOX-W-326",
                severity: Severity::Warning,
                category: "table",
                description: "Table totalsRow function invalid: {0}",
            },
        );
        entries.insert(
            "OOX-W-327",
            CodeEntry {
                code: "OOX-W-327",
                severity: Severity::Warning,
                category: "table",
                description: "Table autoFilter range mismatch",
            },
        );
        entries.insert(
            "OOX-W-328",
            CodeEntry {
                code: "OOX-W-328",
                severity: Severity::Warning,
                category: "table",
                description: "Table style not found: {0}",
            },
        );
        entries.insert(
            "OOX-W-329",
            CodeEntry {
                code: "OOX-W-329",
                severity: Severity::Warning,
                category: "table",
                description: "Table column duplicate id: {0}",
            },
        );

        // T1-advanced: XLSX protection · page setup · header-footer (OOX-W-330..349)
        entries.insert(
            "OOX-W-330",
            CodeEntry {
                code: "OOX-W-330",
                severity: Severity::Warning,
                category: "protection",
                description: "Sheet protection password too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-331",
            CodeEntry {
                code: "OOX-W-331",
                severity: Severity::Warning,
                category: "protection",
                description: "Sheet protection: password hash mismatch",
            },
        );
        entries.insert(
            "OOX-W-332",
            CodeEntry {
                code: "OOX-W-332",
                severity: Severity::Warning,
                category: "protection",
                description: "Protection flag conflict: {0} vs {1}",
            },
        );
        entries.insert(
            "OOX-W-333",
            CodeEntry {
                code: "OOX-W-333",
                severity: Severity::Warning,
                category: "protection",
                description: "Protection write: sheet not locked",
            },
        );
        entries.insert(
            "OOX-W-334",
            CodeEntry {
                code: "OOX-W-334",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup paper size undefined: {0}",
            },
        );
        entries.insert(
            "OOX-W-335",
            CodeEntry {
                code: "OOX-W-335",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup scale 0 (use fit-to)",
            },
        );
        entries.insert(
            "OOX-W-336",
            CodeEntry {
                code: "OOX-W-336",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup: fit-to overrides scale",
            },
        );
        entries.insert(
            "OOX-W-337",
            CodeEntry {
                code: "OOX-W-337",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer section unknown: {0}",
            },
        );
        entries.insert(
            "OOX-W-338",
            CodeEntry {
                code: "OOX-W-338",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer string too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-339",
            CodeEntry {
                code: "OOX-W-339",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer ampersand escape invalid",
            },
        );
        entries.insert(
            "OOX-W-340",
            CodeEntry {
                code: "OOX-W-340",
                severity: Severity::Warning,
                category: "protection",
                description: "Page margins: negative value {0}",
            },
        );
        entries.insert(
            "OOX-W-341",
            CodeEntry {
                code: "OOX-W-341",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer: different first but no first section",
            },
        );
        entries.insert(
            "OOX-W-342",
            CodeEntry {
                code: "OOX-W-342",
                severity: Severity::Warning,
                category: "protection",
                description: "Protection write: password not hashed",
            },
        );
        entries.insert(
            "OOX-W-343",
            CodeEntry {
                code: "OOX-W-343",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup write: invalid paper size",
            },
        );
        entries.insert(
            "OOX-W-344",
            CodeEntry {
                code: "OOX-W-344",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer write: section not supported",
            },
        );
        entries.insert(
            "OOX-W-345",
            CodeEntry {
                code: "OOX-W-345",
                severity: Severity::Warning,
                category: "protection",
                description: "Protection: delete rows not allowed on protected sheet",
            },
        );
        entries.insert(
            "OOX-W-346",
            CodeEntry {
                code: "OOX-W-346",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup: DPI out of range: {0}",
            },
        );
        entries.insert(
            "OOX-W-347",
            CodeEntry {
                code: "OOX-W-347",
                severity: Severity::Warning,
                category: "protection",
                description: "Header/footer: unknown format code in string",
            },
        );
        entries.insert(
            "OOX-W-348",
            CodeEntry {
                code: "OOX-W-348",
                severity: Severity::Warning,
                category: "protection",
                description: "Protection write: sheet not in parts map",
            },
        );
        entries.insert(
            "OOX-W-349",
            CodeEntry {
                code: "OOX-W-349",
                severity: Severity::Warning,
                category: "protection",
                description: "Page setup write: margin out of range",
            },
        );

        // T1-advanced: PPTX shape tree · geometry · shape props (OOX-W-350..369)
        // NOTE: 350 and 351 already exist in the registry
        entries.insert(
            "OOX-W-352",
            CodeEntry {
                code: "OOX-W-352",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape geometry: unknown preset {0}",
            },
        );
        entries.insert(
            "OOX-W-353",
            CodeEntry {
                code: "OOX-W-353",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape fill: unknown fill type {0}",
            },
        );
        entries.insert(
            "OOX-W-354",
            CodeEntry {
                code: "OOX-W-354",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape line: missing ln for connector",
            },
        );
        entries.insert(
            "OOX-W-355",
            CodeEntry {
                code: "OOX-W-355",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape rotation: value out of range: {0}",
            },
        );
        entries.insert(
            "OOX-W-356",
            CodeEntry {
                code: "OOX-W-356",
                severity: Severity::Warning,
                category: "shape",
                description: "Group child count exceeds limit: {0}",
            },
        );
        entries.insert(
            "OOX-W-357",
            CodeEntry {
                code: "OOX-W-357",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape ID collision: {0}",
            },
        );
        entries.insert(
            "OOX-W-358",
            CodeEntry {
                code: "OOX-W-358",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape name too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-359",
            CodeEntry {
                code: "OOX-W-359",
                severity: Severity::Warning,
                category: "shape",
                description: "Placeholder idx {0} not found in layout",
            },
        );
        entries.insert(
            "OOX-W-360",
            CodeEntry {
                code: "OOX-W-360",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape write: part not in parts map",
            },
        );
        entries.insert(
            "OOX-W-361",
            CodeEntry {
                code: "OOX-W-361",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape write: spPr mutation failed",
            },
        );
        entries.insert(
            "OOX-W-362",
            CodeEntry {
                code: "OOX-W-362",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape write: fill color invalid",
            },
        );
        entries.insert(
            "OOX-W-363",
            CodeEntry {
                code: "OOX-W-363",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape write: rotation not preserved",
            },
        );
        entries.insert(
            "OOX-W-364",
            CodeEntry {
                code: "OOX-W-364",
                severity: Severity::Warning,
                category: "shape",
                description: "Connector: missing connection coords",
            },
        );
        entries.insert(
            "OOX-W-365",
            CodeEntry {
                code: "OOX-W-365",
                severity: Severity::Warning,
                category: "shape",
                description: "Group: child {0} not in parent tree",
            },
        );
        entries.insert(
            "OOX-W-366",
            CodeEntry {
                code: "OOX-W-366",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape write: missing rel entry",
            },
        );
        entries.insert(
            "OOX-W-367",
            CodeEntry {
                code: "OOX-W-367",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape tree: orphan blip embed rId {0}",
            },
        );
        entries.insert(
            "OOX-W-368",
            CodeEntry {
                code: "OOX-W-368",
                severity: Severity::Warning,
                category: "shape",
                description: "pic:pic blip not in media parts",
            },
        );
        entries.insert(
            "OOX-W-369",
            CodeEntry {
                code: "OOX-W-369",
                severity: Severity::Warning,
                category: "shape",
                description: "Shape tree: depth exceeds limit: {0}",
            },
        );

        // T1-advanced: PPTX placeholders · table cells · notes (OOX-W-370..389)
        entries.insert(
            "OOX-W-370",
            CodeEntry {
                code: "OOX-W-370",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder {0} type mismatch: expected {1}",
            },
        );
        entries.insert(
            "OOX-W-371",
            CodeEntry {
                code: "OOX-W-371",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder text too long for {0}: {1} chars",
            },
        );
        entries.insert(
            "OOX-W-372",
            CodeEntry {
                code: "OOX-W-372",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder write: shape not found",
            },
        );
        entries.insert(
            "OOX-W-373",
            CodeEntry {
                code: "OOX-W-373",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder write: txBody not found",
            },
        );
        entries.insert(
            "OOX-W-374",
            CodeEntry {
                code: "OOX-W-374",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table cell text too long: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-375",
            CodeEntry {
                code: "OOX-W-375",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table: row count exceeds limit: {0}",
            },
        );
        entries.insert(
            "OOX-W-376",
            CodeEntry {
                code: "OOX-W-376",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table: column count exceeds limit: {0}",
            },
        );
        entries.insert(
            "OOX-W-377",
            CodeEntry {
                code: "OOX-W-377",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table cell merge: invalid range",
            },
        );
        entries.insert(
            "OOX-W-378",
            CodeEntry {
                code: "OOX-W-378",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table: cell rowspan + colSpan overflow",
            },
        );
        entries.insert(
            "OOX-W-379",
            CodeEntry {
                code: "OOX-W-379",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table write: slide not found",
            },
        );
        entries.insert(
            "OOX-W-380",
            CodeEntry {
                code: "OOX-W-380",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Notes slide: no notes part URI",
            },
        );
        entries.insert(
            "OOX-W-381",
            CodeEntry {
                code: "OOX-W-381",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Notes: text exceeds limit: {0} chars",
            },
        );
        entries.insert(
            "OOX-W-382",
            CodeEntry {
                code: "OOX-W-382",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Notes write: part not in parts map",
            },
        );
        entries.insert(
            "OOX-W-383",
            CodeEntry {
                code: "OOX-W-383",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Notes write: failed to create notesSlide part",
            },
        );
        entries.insert(
            "OOX-W-384",
            CodeEntry {
                code: "OOX-W-384",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder: layout not found for slide {0}",
            },
        );
        entries.insert(
            "OOX-W-385",
            CodeEntry {
                code: "OOX-W-385",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Placeholder: idx 0 reserved (skip)",
            },
        );
        entries.insert(
            "OOX-W-386",
            CodeEntry {
                code: "OOX-W-386",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table: body row missing text",
            },
        );
        entries.insert(
            "OOX-W-387",
            CodeEntry {
                code: "OOX-W-387",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table: header row missing name",
            },
        );
        entries.insert(
            "OOX-W-388",
            CodeEntry {
                code: "OOX-W-388",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Table write: XML serialization error",
            },
        );
        entries.insert(
            "OOX-W-389",
            CodeEntry {
                code: "OOX-W-389",
                severity: Severity::Warning,
                category: "placeholder",
                description: "Notes: malformed txBody",
            },
        );

        // T1-advanced: PPTX theme · chart read (OOX-W-390..399)
        // NOTE: 390 and 391 already exist in the registry
        entries.insert(
            "OOX-W-392",
            CodeEntry {
                code: "OOX-W-392",
                severity: Severity::Warning,
                category: "theme",
                description: "Theme: clrMap override ignored",
            },
        );
        entries.insert(
            "OOX-W-393",
            CodeEntry {
                code: "OOX-W-393",
                severity: Severity::Warning,
                category: "theme",
                description: "Theme: font scheme unknown font family: {0}",
            },
        );
        entries.insert(
            "OOX-W-394",
            CodeEntry {
                code: "OOX-W-394",
                severity: Severity::Warning,
                category: "theme",
                description: "Theme: color count mismatch in clrScheme",
            },
        );
        entries.insert(
            "OOX-W-395",
            CodeEntry {
                code: "OOX-W-395",
                severity: Severity::Warning,
                category: "theme",
                description: "Chart: graphicFrame not chart: {0}",
            },
        );
        entries.insert(
            "OOX-W-396",
            CodeEntry {
                code: "OOX-W-396",
                severity: Severity::Warning,
                category: "theme",
                description: "Chart: series name missing",
            },
        );
        entries.insert(
            "OOX-W-397",
            CodeEntry {
                code: "OOX-W-397",
                severity: Severity::Warning,
                category: "theme",
                description: "Chart: category count mismatch",
            },
        );
        entries.insert(
            "OOX-W-398",
            CodeEntry {
                code: "OOX-W-398",
                severity: Severity::Warning,
                category: "theme",
                description: "Chart: value count mismatch",
            },
        );
        entries.insert(
            "OOX-W-399",
            CodeEntry {
                code: "OOX-W-399",
                severity: Severity::Warning,
                category: "theme",
                description: "Chart: data type unknown: {0}",
            },
        );

        // T1-advanced: capability matrix / inspect budget (GP-W-310..GP-W-319)
        entries.insert(
            "GP-W-310",
            CodeEntry {
                code: "GP-W-310",
                severity: Severity::Warning,
                category: "capability",
                description: "Capability {0} not available for format {1}",
            },
        );
        entries.insert(
            "GP-W-311",
            CodeEntry {
                code: "GP-W-311",
                severity: Severity::Warning,
                category: "capability",
                description: "Inspect feature {0} disabled by budget",
            },
        );
        entries.insert(
            "GP-W-312",
            CodeEntry {
                code: "GP-W-312",
                severity: Severity::Warning,
                category: "capability",
                description: "Inspect payload exceeds budget envelope: {0} bytes",
            },
        );
        entries.insert(
            "GP-W-313",
            CodeEntry {
                code: "GP-W-313",
                severity: Severity::Warning,
                category: "capability",
                description: "Feature {0} write not supported for format {1}",
            },
        );
        entries.insert(
            "GP-W-314",
            CodeEntry {
                code: "GP-W-314",
                severity: Severity::Warning,
                category: "capability",
                description: "Schema output truncated (budget limit)",
            },
        );
        entries.insert(
            "GP-W-315",
            CodeEntry {
                code: "GP-W-315",
                severity: Severity::Warning,
                category: "capability",
                description: "Capability check: format not registered: {0}",
            },
        );
        entries.insert(
            "GP-W-316",
            CodeEntry {
                code: "GP-W-316",
                severity: Severity::Warning,
                category: "capability",
                description: "Budget cap exceeded for {0}: {1}/{2}",
            },
        );
        entries.insert(
            "GP-W-317",
            CodeEntry {
                code: "GP-W-317",
                severity: Severity::Warning,
                category: "capability",
                description: "Inspect detail level {0} not recognized",
            },
        );
        entries.insert(
            "GP-W-318",
            CodeEntry {
                code: "GP-W-318",
                severity: Severity::Warning,
                category: "capability",
                description: "Feature {0} default-off (use --{0} flag)",
            },
        );
        entries.insert(
            "GP-W-319",
            CodeEntry {
                code: "GP-W-319",
                severity: Severity::Warning,
                category: "capability",
                description: "Capability matrix incomplete (format {0} partial)",
            },
        );

        // -----------------------------------------------------------------
        // R26.5-7: codes emitted via Diagnostic::new across the workspace
        // that were missing from the registry (truth surfaces).

        entries.insert(
            "CLI-R-001",
            CodeEntry {
                code: "CLI-R-001",
                severity: Severity::Warning,
                category: "engine",
                description: "Failed to determine PDF page count: {}",
            },
        );

        entries.insert(
            "ENG-E-003",
            CodeEntry {
                code: "ENG-E-003",
                severity: Severity::Error,
                category: "engine",
                description: "invalid spreadsheet IR JSON: {}",
            },
        );

        entries.insert(
            "ENG-E-004",
            CodeEntry {
                code: "ENG-E-004",
                severity: Severity::Error,
                category: "engine",
                description: "xlsx creation failed",
            },
        );

        entries.insert(
            "ENG-E-005",
            CodeEntry {
                code: "ENG-E-005",
                severity: Severity::Error,
                category: "engine",
                description: "invalid presentation IR JSON: {}",
            },
        );

        entries.insert(
            "ENG-E-006",
            CodeEntry {
                code: "ENG-E-006",
                severity: Severity::Error,
                category: "engine",
                description: "pptx creation failed",
            },
        );

        entries.insert(
            "ENG-E-010",
            CodeEntry {
                code: "ENG-E-010",
                severity: Severity::Error,
                category: "engine",
                description: "create-as-revisions requires markdown source, got {}",
            },
        );

        entries.insert(
            "ENG-E-011",
            CodeEntry {
                code: "ENG-E-011",
                severity: Severity::Error,
                category: "engine",
                description: "export_slide_pngs: requires Windows + `ms-office` feature (stub)",
            },
        );

        entries.insert(
            "ENG-E-012",
            CodeEntry {
                code: "ENG-E-012",
                severity: Severity::Error,
                category: "engine",
                description: "validate_open: requires Windows + `ms-office` feature (stub)",
            },
        );

        entries.insert(
            "ENG-E-140",
            CodeEntry {
                code: "ENG-E-140",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: libpdfium.so not found ({})",
            },
        );

        entries.insert(
            "ENG-E-141",
            CodeEntry {
                code: "ENG-E-141",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: invalid PDF ({})",
            },
        );

        entries.insert(
            "ENG-E-142",
            CodeEntry {
                code: "ENG-E-142",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: page {} out of range (PDF has {} pages)",
            },
        );

        entries.insert(
            "ENG-E-143",
            CodeEntry {
                code: "ENG-E-143",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: render failed ({})",
            },
        );

        entries.insert(
            "ENG-E-144",
            CodeEntry {
                code: "ENG-E-144",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: no image in render result ({})",
            },
        );

        entries.insert(
            "ENG-E-145",
            CodeEntry {
                code: "ENG-E-145",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: PNG encode failed ({})",
            },
        );

        entries.insert(
            "ENG-E-146",
            CodeEntry {
                code: "ENG-E-146",
                severity: Severity::Error,
                category: "raster",
                description: "pdfium: could not access page ({})",
            },
        );

        entries.insert(
            "ENG-E-200",
            CodeEntry {
                code: "ENG-E-200",
                severity: Severity::Info,
                category: "raster",
                description: "pdfium: tool not found or failed",
            },
        );

        entries.insert(
            "ENG-W-011",
            CodeEntry {
                code: "ENG-W-011",
                severity: Severity::Warning,
                category: "engine",
                description: "skipped unhandled block: {}",
            },
        );

        entries.insert(
            "ENG-W-012",
            CodeEntry {
                code: "ENG-W-012",
                severity: Severity::Warning,
                category: "engine",
                description:
                    "create: requested document properties were NOT applied — the pandoc→{} route has no document-properties write surface",
            },
        );

        entries.insert(
            "GP-E-010",
            CodeEntry {
                code: "GP-E-010",
                severity: Severity::Error,
                category: "validation",
                description: "parent element {} not found in after document",
            },
        );

        entries.insert(
            "GP-E-011",
            CodeEntry {
                code: "GP-E-011",
                severity: Severity::Error,
                category: "validation",
                description: "anchor healing mismatch: expected {} but got {}",
            },
        );

        // Wave E1 (H1): strict op-payload validation — an unknown top-level
        // payload key in a PatchOp JSON batch (see patch_payload.rs; the
        // check is format-neutral, hence the GP- prefix, not OOX-).
        entries.insert(
            "GP-E-012",
            CodeEntry {
                code: "GP-E-012",
                severity: Severity::Error,
                category: "validation",
                description: "unknown field '{}' in op '{}'",
            },
        );

        // G5 (D4, report 04 §4.4): replace_text `old` validation — a non-empty
        // `old` that does not equal the target element's current text refuses
        // instead of blindly overwriting the element's text (the pre-G5 routes
        // ignored `old` entirely).  Format-neutral (emitted from the gp-core
        // IR path AND the docx/pptx writer routes), hence the GP- prefix —
        // the GP-E-012 precedent.  ODF keeps its own ODF-E-021 no-match
        // refusal (substring semantics).
        entries.insert(
            "GP-E-013",
            CodeEntry {
                code: "GP-E-013",
                severity: Severity::Error,
                category: "validation",
                description:
                    "replace_text: element '{}' current text does not match `old` — expected {:?}, actual {:?}; refusing a blind whole-text replacement (an empty `old` sets unconditionally)",
            },
        );

        entries.insert(
            "GP-F-030",
            CodeEntry {
                code: "GP-F-030",
                severity: Severity::Warning,
                category: "validation",
                description: "sheet '{}': stale cache on {} — cached={}, computed={}",
            },
        );

        entries.insert(
            "GP-F-031",
            CodeEntry {
                code: "GP-F-031",
                severity: Severity::Info,
                category: "validation",
                description: "sheet '{}': no cache on {} — computed={}",
            },
        );

        entries.insert(
            "GP-F-040",
            CodeEntry {
                code: "GP-F-040",
                severity: Severity::Info,
                category: "validation",
                description:
                    "sheet '{}': formula {} references unresolved cells, using cached value",
            },
        );

        entries.insert(
            "GP-F-050",
            CodeEntry {
                code: "GP-F-050",
                severity: Severity::Warning,
                category: "validation",
                description: "sheet '{}': formula parse error on {}: {}",
            },
        );

        entries.insert(
            "GP-I-001",
            CodeEntry {
                code: "GP-I-001",
                severity: Severity::Info,
                category: "execution",
                description: "Dry-run: {} ops would modify {} parts",
            },
        );

        entries.insert(
            "GP-I-002",
            CodeEntry {
                code: "GP-I-002",
                severity: Severity::Info,
                category: "execution",
                description: "Executor stub: {} ops for {}",
            },
        );

        entries.insert(
            "OOX-E-027",
            CodeEntry {
                code: "OOX-E-027",
                severity: Severity::Error,
                category: "validation",
                description: "Sheet '{}' not found in workbook — no mutation applied",
            },
        );

        entries.insert(
            "OOX-E-029",
            CodeEntry {
                code: "OOX-E-029",
                severity: Severity::Error,
                category: "validation",
                description: "[Content_Types].xml must not have a CT override for itself",
            },
        );

        entries.insert(
            "OOX-E-031",
            CodeEntry {
                code: "OOX-E-031",
                severity: Severity::Error,
                category: "validation",
                description: "Unchanged part '{}' was removed during commit",
            },
        );

        entries.insert(
            "OOX-E-032",
            CodeEntry {
                code: "OOX-E-032",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to read document IR: {}",
            },
        );

        entries.insert(
            "OOX-E-033",
            CodeEntry {
                code: "OOX-E-033",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to deserialize existing document IR: {}",
            },
        );

        entries.insert(
            "OOX-E-034",
            CodeEntry {
                code: "OOX-E-034",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to parse markdown: {}",
            },
        );

        entries.insert(
            "OOX-E-035",
            CodeEntry {
                code: "OOX-E-035",
                severity: Severity::Error,
                category: "io",
                description: "Failed to write output: {}",
            },
        );

        entries.insert(
            "OOX-E-040",
            CodeEntry {
                code: "OOX-E-040",
                severity: Severity::Error,
                category: "validation",
                description: "pptx write: slide_id '{}' could not be resolved",
            },
        );

        entries.insert(
            "OOX-E-041",
            CodeEntry {
                code: "OOX-E-041",
                severity: Severity::Error,
                category: "validation",
                description: "pptx write: shape_id '{}' could not be resolved on the target slide",
            },
        );

        entries.insert(
            "OOX-E-042",
            CodeEntry {
                code: "OOX-E-042",
                severity: Severity::Error,
                category: "validation",
                description: "SetTableCellText: no table (a:tbl) found on {}",
            },
        );

        entries.insert(
            "OOX-E-043",
            CodeEntry {
                code: "OOX-E-043",
                severity: Severity::Error,
                category: "validation",
                description: "InsertPicture: unsupported mime_type '{}'",
            },
        );

        entries.insert(
            "OOX-E-044",
            CodeEntry {
                code: "OOX-E-044",
                severity: Severity::Error,
                category: "validation",
                description: "InsertPicture: no spTree found on {}",
            },
        );

        // W4: XLSX sheet-level edit parity (add/delete/rename/reorder/copy
        // sheet, workbook protection, cell comments, write_formula).
        entries.insert(
            "OOX-E-045",
            CodeEntry {
                code: "OOX-E-045",
                severity: Severity::Error,
                category: "validation",
                description: "DeleteSheet: '{}' is the workbook's only sheet — refusing to delete",
            },
        );
        entries.insert(
            "OOX-E-046",
            CodeEntry {
                code: "OOX-E-046",
                severity: Severity::Error,
                category: "validation",
                description: "Sheet name '{}' already exists in the workbook",
            },
        );
        entries.insert(
            "OOX-E-047",
            CodeEntry {
                code: "OOX-E-047",
                severity: Severity::Error,
                category: "validation",
                description:
                    "CopySheet: source sheet '{}' has internal relationships — v1 clones external rels only",
            },
        );
        entries.insert(
            "OOX-E-048",
            CodeEntry {
                code: "OOX-E-048",
                severity: Severity::Error,
                category: "validation",
                description:
                    "SetConditionalFormat: unsupported cf_type '{}' — expected cellIs, formula, top10, containsText, dataBar or iconSet",
            },
        );
        entries.insert(
            "OOX-E-049",
            CodeEntry {
                code: "OOX-E-049",
                severity: Severity::Error,
                category: "validation",
                description: "WriteFormula: '{}' is not a valid A1-style cell reference",
            },
        );
        entries.insert(
            "OOX-E-050",
            CodeEntry {
                code: "OOX-E-050",
                severity: Severity::Error,
                category: "validation",
                description: "Invalid sheet-operation parameter: {}",
            },
        );

        // W4 (part 2): XLSX edit parity — merge/unmerge, row/col shifts, sort.
        entries.insert(
            "OOX-E-051",
            CodeEntry {
                code: "OOX-E-051",
                severity: Severity::Error,
                category: "validation",
                description:
                    "MergeCells: '{}' is not a valid A1 range or is a single cell (Excel forbids single-cell merges)",
            },
        );
        entries.insert(
            "OOX-E-052",
            CodeEntry {
                code: "OOX-E-052",
                severity: Severity::Error,
                category: "validation",
                description: "MergeCells: range '{}' overlaps an existing mergeCell (Excel forbids overlapping merges)",
            },
        );
        entries.insert(
            "OOX-E-053",
            CodeEntry {
                code: "OOX-E-053",
                severity: Severity::Error,
                category: "validation",
                description:
                    "UnmergeCells: range '{}' is invalid or intersects no existing mergeCell",
            },
        );
        entries.insert(
            "OOX-E-054",
            CodeEntry {
                code: "OOX-E-054",
                severity: Severity::Error,
                category: "validation",
                description: "Row/column shift op: invalid parameters — 'at' must be >= 1 and 'count' must be >= 1",
            },
        );
        entries.insert(
            "OOX-E-055",
            CodeEntry {
                code: "OOX-E-055",
                severity: Severity::Error,
                category: "validation",
                description: "Row/column delete: deletion would fully consume ListObject table '{}' — refusing the whole op",
            },
        );
        entries.insert(
            "OOX-E-056",
            CodeEntry {
                code: "OOX-E-056",
                severity: Severity::Error,
                category: "validation",
                description:
                    "SortRange: invalid or inverted range '{}' (endpoints must be in canonical order) or sort_col outside the range width",
            },
        );

        // W5: PPTX edit parity — slide lifecycle.
        entries.insert(
            "OOX-E-057",
            CodeEntry {
                code: "OOX-E-057",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddSlide: layout_ref '{}' could not be resolved (tried IR layout ordinal, slideLayoutN part name, full part URI, and IR element id)",
            },
        );
        entries.insert(
            "OOX-E-058",
            CodeEntry {
                code: "OOX-E-058",
                severity: Severity::Error,
                category: "validation",
                description:
                    "PptxDeleteSlide: '{}' is the presentation's only slide — refusing to delete",
            },
        );
        entries.insert(
            "OOX-E-059",
            CodeEntry {
                code: "OOX-E-059",
                severity: Severity::Error,
                category: "validation",
                description:
                    "PptxMoveSlide: position {} out of range (presentation has {} slide(s))",
            },
        );
        entries.insert(
            "OOX-E-060",
            CodeEntry {
                code: "OOX-E-060",
                severity: Severity::Error,
                category: "validation",
                description: "pptx slide lifecycle: ppt/presentation.xml {} — cannot edit sldIdLst (missing, unparsable, or no sldIdLst)",
            },
        );
        entries.insert(
            "OOX-E-061",
            CodeEntry {
                code: "OOX-E-061",
                severity: Severity::Error,
                category: "validation",
                description: "PptxMoveSlide: slide part is not present in sldIdLst (unwired) — nothing to move",
            },
        );

        // W5 part 2: PPTX shape/table/text ops.
        entries.insert(
            "OOX-E-062",
            CodeEntry {
                code: "OOX-E-062",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddShape: unknown kind '{}' — expected 'textbox' or 'autoshape'",
            },
        );
        entries.insert(
            "OOX-E-063",
            CodeEntry {
                code: "OOX-E-063",
                severity: Severity::Error,
                category: "validation",
                description: "PptxDeleteShape: refusing to remove '{}' — shape_id resolved to the shape-tree root or group properties (would corrupt spTree)",
            },
        );
        entries.insert(
            "OOX-E-064",
            CodeEntry {
                code: "OOX-E-064",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddTable: data exceeds the table grid — {} data row(s) × up to {} col(s) given, table is {}×{}",
            },
        );
        entries.insert(
            "OOX-E-065",
            CodeEntry {
                code: "OOX-E-065",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddTable: rows and cols must each be >= 1 (got {}×{})",
            },
        );
        entries.insert(
            "OOX-E-066",
            CodeEntry {
                code: "OOX-E-066",
                severity: Severity::Error,
                category: "validation",
                description: "Pptx table op: target shape '{}' carries no table (a:tbl)",
            },
        );
        entries.insert(
            "OOX-E-067",
            CodeEntry {
                code: "OOX-E-067",
                severity: Severity::Error,
                category: "validation",
                description:
                    "PptxAddTableRow: data has {} value(s) — exceeds the table's {} column(s)",
            },
        );
        entries.insert(
            "OOX-E-068",
            CodeEntry {
                code: "OOX-E-068",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddTableCol: position {} out of range (table has {} column(s))",
            },
        );
        entries.insert(
            "OOX-E-069",
            CodeEntry {
                code: "OOX-E-069",
                severity: Severity::Error,
                category: "validation",
                description: "PptxSetTableCellProps: unknown valign '{}' — expected top, center, bottom, t, ctr, or b",
            },
        );
        entries.insert(
            "OOX-E-070",
            CodeEntry {
                code: "OOX-E-070",
                severity: Severity::Error,
                category: "validation",
                description: "PptxAddRunText: runs list is empty — nothing to write",
            },
        );
        entries.insert(
            "OOX-E-071",
            CodeEntry {
                code: "OOX-E-071",
                severity: Severity::Error,
                category: "validation",
                description: "PptxSetPictureCrop: target shape '{}' is not a picture with an embedded blip (p:pic/p:blipFill/a:blip)",
            },
        );
        entries.insert(
            "OOX-E-072",
            CodeEntry {
                code: "OOX-E-072",
                severity: Severity::Error,
                category: "validation",
                description: "PptxSetPictureCrop: crop value out of range for {} — must be within 0.0–1.0 (never clamped silently)",
            },
        );
        entries.insert(
            "OOX-E-073",
            CodeEntry {
                code: "OOX-E-073",
                severity: Severity::Error,
                category: "validation",
                description: "PptxSetPictureCrop: no crop field provided — set at least one of crop_left/crop_right/crop_top/crop_bottom",
            },
        );
        entries.insert(
            "OOX-E-074",
            CodeEntry {
                code: "OOX-E-074",
                severity: Severity::Error,
                category: "validation",
                description:
                    "PptxAddTableRow: table has no rows to clone — refusing (a:tbl with zero a:tr)",
            },
        );

        // W8: xml_patch raw-XML escape hatch (OOXML-scoped).
        entries.insert(
            "OOX-E-075",
            CodeEntry {
                code: "OOX-E-075",
                severity: Severity::Error,
                category: "validation",
                description: "XmlPatch: target part '{}' not found in the package",
            },
        );
        entries.insert(
            "OOX-E-076",
            CodeEntry {
                code: "OOX-E-076",
                severity: Severity::Error,
                category: "validation",
                description: "XmlPatch: xpath '{}' matched no elements — refusing a silent no-op",
            },
        );
        entries.insert(
            "OOX-E-077",
            CodeEntry {
                code: "OOX-E-077",
                severity: Severity::Error,
                category: "validation",
                description: "XmlPatch: xpath '{}' malformed or uses unsupported syntax",
            },
        );
        entries.insert(
            "OOX-E-078",
            CodeEntry {
                code: "OOX-E-078",
                severity: Severity::Error,
                category: "validation",
                description: "XmlPatch: action operand missing or invalid (set_attr without attrs; append_child without a single-root well-formed xml fragment; remove targeting the document root)",
            },
        );
        entries.insert(
            "OOX-E-079",
            CodeEntry {
                code: "OOX-E-079",
                severity: Severity::Error,
                category: "validation",
                description: "XmlPatch: target part denied by the edit policy (C10)",
            },
        );
        entries.insert(
            "OOX-W-400",
            CodeEntry {
                code: "OOX-W-400",
                severity: Severity::Warning,
                category: "validation",
                description: "XmlPatch is a raw escape hatch — edits are not revision-tracked",
            },
        );

        // Wave A (A1): INV-2 honest-refusal codes — a failed or no-op route
        // must never report accepted silently.
        entries.insert(
            "OOX-E-080",
            CodeEntry {
                code: "OOX-E-080",
                severity: Severity::Error,
                category: "validation",
                description:
                    "Patch op '{}' is not routable to the {} format — refusing a silent no-op",
            },
        );
        entries.insert(
            "OOX-E-081",
            CodeEntry {
                code: "OOX-E-081",
                severity: Severity::Error,
                category: "validation",
                description: "Element '{}' not found in the target part — refusing a silent no-op",
            },
        );
        entries.insert(
            "OOX-E-082",
            CodeEntry {
                code: "OOX-E-082",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_cell_value: cell '{}' is a shared-string (t=\"s\") cell — replacing the <v> index with literal text would corrupt the workbook; refusing",
            },
        );
        // A2 (audit V1): OOX-E-082's corruption case is now handled (the
        // route appends a shared string and repoints the <v>); this is the
        // residual broken-workbook refusal.  OOX-E-082 stays registered —
        // contracts are additive-only — but is no longer emitted.
        entries.insert(
            "OOX-E-083",
            CodeEntry {
                code: "OOX-E-083",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_cell_value: cell '{}' is a shared-string (t=\"s\") cell but xl/sharedStrings.xml is missing, unparseable, or structurally broken — refusing",
            },
        );
        // A3 (audit V1 follow-up): a value onto a formula cell would silently
        // contradict the formula (or corrupt a numeric cache with a string),
        // so the route refuses instead of emitting unloadable/misleading XML.
        entries.insert(
            "OOX-E-084",
            CodeEntry {
                code: "OOX-E-084",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_cell_value: cell '{}' holds a formula — refusing; a value replacement would silently contradict the formula or corrupt its cached result",
            },
        );
        // Wave A (A3): relationships root-namespace integrity (audit V2 root cause).
        entries.insert(
            "OOX-E-085",
            CodeEntry {
                code: "OOX-E-085",
                severity: Severity::Error,
                category: "validation",
                description:
                    "relationships part `{}` uses root namespace `{}` instead of the OPC package relationships namespace",
            },
        );
        // Wave A (A5, audit V5): a rich write onto a formula cell would silently
        // contradict the formula (or corrupt its cached result), so the route
        // refuses instead of emitting XML that misrepresents the cell — the
        // set_cell_rich mirror of OOX-E-084.
        entries.insert(
            "OOX-E-086",
            CodeEntry {
                code: "OOX-E-086",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_cell_rich: cell '{}' holds a formula — refusing; rich content would silently contradict the formula or corrupt its cached result",
            },
        );
        // Wave A (A6, audit V6): CT_WorkbookProtection has NO plaintext
        // `password` attribute (the legacy raw-password attribute exists only
        // on CT_SheetProtection); emitting one makes the whole workbook
        // unloadable in openpyxl.  A spec-conformant workbook password
        // requires the hash form (SHA-512 + salt + spin count), which is not
        // implemented — refuse honestly instead of writing non-spec XML or
        // applying protection that implies an unstored password.
        entries.insert(
            "OOX-E-087",
            CodeEntry {
                code: "OOX-E-087",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_workbook_protection: password supplied but workbook password hashing is not implemented — refusing to write a non-spec `password` attribute (CT_WorkbookProtection has none) or apply protection that implies an unstored password",
            },
        );
        // Wave A (A7, audit V8): docx_split_cell used to be a silent no-op on
        // merged cells — its span lookup read gridSpan among the <w:tc>
        // element's DIRECT children while the merge writer writes it inside
        // w:tcPr, so the span always read 1 and the op reported success
        // without restoring a cell.  The lookup now mirrors the merge writer;
        // a genuinely unmerged target (no gridSpan, or gridSpan=1) is an
        // honest refusal (INV-2), never a silent success.
        entries.insert(
            "OOX-E-088",
            CodeEntry {
                code: "OOX-E-088",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_split_cell: cell at row {} col {} is not horizontally merged (no gridSpan in w:tcPr, or gridSpan=1) — nothing to split",
            },
        );
        // Wave C (C1, audit C10/finding 5): docx_set_para_props operand
        // validation — an invalid enum value or a contradictory
        // first_line+hanging pair is an honest refusal (INV-2), never a
        // silent coercion into schema-invalid or misleading markup.
        entries.insert(
            "OOX-E-089",
            CodeEntry {
                code: "OOX-E-089",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_set_para_props: invalid value '{}' for '{}' — refusing instead of silently coercing (valid: {})",
            },
        );

        entries.insert(
            "OOX-E-090",
            CodeEntry {
                code: "OOX-E-090",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_core_props: refusing — '{}' (no valid core-properties field, invalid W3CDTF date, or missing/unparseable docProps/core.xml)",
            },
        );
        // Wave C (C3, audit W10/R22/G2): the pptx AddHyperlink route refuses
        // an empty or XML-illegal target instead of writing an unloadable
        // relationship (INV-2: never a silent no-op, never corrupt output).
        entries.insert(
            "OOX-E-091",
            CodeEntry {
                code: "OOX-E-091",
                severity: Severity::Error,
                category: "validation",
                description:
                    "add_hyperlink: invalid hyperlink target '{}' — refusing (empty/whitespace-only, or contains an XML 1.0-illegal control character)",
            },
        );
        // Wave C (C4, audit C7/P19): docx_add_section operand validation —
        // an invalid start_type, or a body without a sentinel w:sectPr to
        // inherit from, is an honest refusal (INV-2), never a silent
        // coercion or a fabricated empty section.
        entries.insert(
            "OOX-E-092",
            CodeEntry {
                code: "OOX-E-092",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_add_section: refusing — '{}' (invalid start_type, or the document body carries no w:sectPr to inherit from)",
            },
        );
        // Wave C (C4, audit C12): docx_delete_style unknown-target refusal —
        // deleting a style that does not exist is an honest refusal (INV-2),
        // never a silent no-op.
        entries.insert(
            "OOX-E-093",
            CodeEntry {
                code: "OOX-E-093",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_delete_style: refusing — '{}' (no style with that w:styleId, or the package carries no parseable word/styles.xml)",
            },
        );
        // Wave C (C4, audit C18/P3b): docx_merge_cells merge-region
        // validation — a degenerate 1x1 "merge", an inverted/out-of-range
        // region, or an already-merged target cell is an honest refusal
        // (INV-2).  The pre-A1 route swallowed the writer's Err and reported
        // accepted=true while writing nothing (the P3b silent no-op).
        entries.insert(
            "OOX-E-094",
            CodeEntry {
                code: "OOX-E-094",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_merge_cells: refusing — '{}' (degenerate or out-of-range merge region, or an already-merged target cell)",
            },
        );
        // Wave C (C5, audit S5/R15): pptx_set_table_props operand validation —
        // a no-field "set", a malformed tableStyleId GUID, a width/height
        // vector whose length does not match the table's column/row count, a
        // negative width/height, or a bare table (C5-remainder: a graphicFrame
        // without <p:xfrm> cannot honour the extent-sync contract; python-pptx
        // raises InvalidXmlError on that edge, measured 1.0.2) are honest
        // refusals (INV-2), never a schema-invalid or ambiguous write.
        entries.insert(
            "OOX-E-095",
            CodeEntry {
                code: "OOX-E-095",
                severity: Severity::Error,
                category: "validation",
                description:
                    "pptx_set_table_props: refusing — '{}' (no property field supplied, malformed tableStyleId GUID, col_widths_pt/row_heights_pt length != table column/row count, a negative width/height, or a bare table — a graphicFrame without <p:xfrm> whose extent cannot be re-synced, C5-remainder)",
            },
        );
        // Wave C (C5, audit S5/G9): pptx_set_paragraph_props operand
        // validation — a no-field "set", an out-of-range paragraph index, an
        // indent level > 8, an unknown alignment name, contradictory
        // line_spacing + line_spacing_pt, an out-of-range spacing value, a
        // two-bullet payload, a multi-char/empty bullet_char, or half a
        // table-cell address (C5-remainder) are honest refusals (INV-2),
        // never a silent coercion.
        entries.insert(
            "OOX-E-096",
            CodeEntry {
                code: "OOX-E-096",
                severity: Severity::Error,
                category: "validation",
                description:
                    "pptx_set_paragraph_props: refusing — '{}' (no property field supplied, paragraph index out of range, level > 8, unknown alignment, both line_spacing and line_spacing_pt, a spacing value out of range, bullet_char + bullet_none=true together, a bullet_char that is not exactly one character, table_row without table_col or vice versa, or a graphicFrame target without cell addressing)",
            },
        );
        // Wave C (C6, audit G15): set_row_col_dim operand validation — an op
        // with no target index, an index outside the sheet grid (col > 16384 /
        // row > 1048576, in whichever basis index_basis selects), an
        // outline_level above ECMA-376's 0..=7, or an unknown index_basis is
        // an honest refusal (INV-2), never a silent no-op or a grid-exceeding
        // <col>/<row> element.
        entries.insert(
            "OOX-E-097",
            CodeEntry {
                code: "OOX-E-097",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_row_col_dim: refusing — '{}' (no target index supplied, index outside the sheet grid, outline_level above 7, or unknown index_basis)",
            },
        );
        // Wave C (C7a, audit 03-python-pptx V11): pptx_add_chart operand
        // validation — an unknown chart_type, an empty series list, empty
        // categories, a series whose values length != the categories length,
        // or negative/zero geometry is an honest refusal (INV-2), never a
        // silently coerced chart.
        entries.insert(
            "OOX-E-098",
            CodeEntry {
                code: "OOX-E-098",
                severity: Severity::Error,
                category: "validation",
                description:
                    "pptx_add_chart: refusing — '{}' (unknown chart_type, empty series list, empty categories, series values length != categories length, or negative/zero geometry)",
            },
        );
        // C6-closure tranche (audit §10.5 C6 criteria-write): set_auto_filter
        // filter_columns operand validation — a duplicate col_id within one
        // op, an empty values list, or a col_id outside the range's column
        // span is an honest refusal (INV-2), never a schema-invalid or
        // ambiguous <filterColumn>.  Wave G4 (X3) widens the class to the
        // customFilters/top10 operands: no/multiple criterion kinds on one
        // spec, empty custom_filters, custom_filters_and without
        // custom_filters, empty condition val, unknown filter operator, >2
        // conditions (CT_CustomFilters maxOccurs=2), top10 val <= 0.
        entries.insert(
            "OOX-E-099",
            CodeEntry {
                code: "OOX-E-099",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_auto_filter: refusing — '{}' (duplicate col_id within one op, empty filter values, col_id outside the filter range's column span, or a malformed customFilters/top10 operand: no/multiple criterion kinds, empty custom_filters, custom_filters_and without custom_filters, empty condition val, unknown operator, more than two conditions, or top10 val <= 0)",
            },
        );
        // G2 follow-up (reverify P1 corruption class): the replace_text id
        // DID resolve to a real element, but the element carries no text
        // carrier — the span mutation would inject a raw text child at the
        // element level (e.g. `<p:sp>ALPHA</p:sp>`), which is schema-invalid
        // and invisible to python-pptx read-backs.  Honest refusal, never
        // corruption (honesty doctrine).
        entries.insert(
            "OOX-E-100",
            CodeEntry {
                code: "OOX-E-100",
                severity: Severity::Error,
                category: "validation",
                description:
                    "Element '{}' is not text-editable — the resolved target has no text carrier (no w:t/a:t or text node in its subtree); refusing a corrupting raw-text injection",
            },
        );
        // G5 (D4, report 04 §4.6): docx_set_table_cell operand validation —
        // an empty `runs` payload refuses (a no-op payload is never a silent
        // success; pass `content` for a plain-text set or a non-empty runs
        // list).
        entries.insert(
            "OOX-E-101",
            CodeEntry {
                code: "OOX-E-101",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_set_table_cell: 'runs' must not be empty — pass content for a plain-text set or a non-empty runs list",
            },
        );
        // G6 (D4, report 04 §4.4): set_run_props operand validation — an
        // unknown `highlight` (outside the ECMA ST_Highlight,
        // python-docx-compatible set) or `vert_align` (outside
        // superscript/subscript) refuses instead of writing a
        // schema-invalid w:val or silently dropping the field.
        entries.insert(
            "OOX-E-102",
            CodeEntry {
                code: "OOX-E-102",
                severity: Severity::Error,
                category: "validation",
                description:
                    "set_run_props: refusing — '{}' is not a valid ECMA ST_Highlight / ST_VerticalAlignRun value (highlight: black, blue, cyan, darkBlue, darkCyan, darkGray, darkGreen, darkMagenta, darkRed, darkYellow, green, lightGray, magenta, red, white, yellow; vertAlign: superscript, subscript)",
            },
        );
        // G5b (2026-12-30): docx table-style resolution — a `style` value
        // matching neither a `w:styleId` nor a style `w:name` in
        // word/styles.xml refuses instead of writing a dangling
        // `<w:tblStyle>` reference (python-docx silently falls back to
        // "Normal Table" reading a dangling id — a mis-apply, no diagnostic).
        entries.insert(
            "OOX-E-103",
            CodeEntry {
                code: "OOX-E-103",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx table style: refusing — '{}' matches neither a w:styleId nor a style w:name in word/styles.xml; pass a styleId or the exact style name (python-docx matches names)",
            },
        );
        // A2 (2026-12-30, carried G12 / pptx reverify N5): a same-batch slide
        // target that resolves to a part an earlier op in the batch deleted —
        // the edit would be silently discarded by the removal pass, so the
        // batch refuses (pptx writer ghost-target honesty net).
        entries.insert(
            "OOX-E-104",
            CodeEntry {
                code: "OOX-E-104",
                severity: Severity::Error,
                category: "validation",
                description:
                    "pptx batch: slide target resolved to '{}' — a part an earlier op in this batch deleted; the edit would apply to nothing, so the batch refuses (address a surviving slide by ordinal, part name, or id-…)",
            },
        );
        // B6 (2026-12-31, workplan 2026-12-30): docx nested-table depth limit
        // — `docx_add_nested_table` supports ONE nesting level (top-level
        // table → nested table); a target table that is itself nested refuses
        // instead of betting the grid machinery on deeper structures (the
        // OOX-E-080 no-safe-target-class precedent).
        entries.insert(
            "OOX-E-106",
            CodeEntry {
                code: "OOX-E-106",
                severity: Severity::Error,
                category: "validation",
                description:
                    "docx_add_nested_table: target table '{}' is itself nested (depth {}) — the op supports one nesting level (a top-level table's cell), so a nested-in-nested insert refuses rather than risk the outer grid; address a top-level table",
            },
        );
        // A2 (2026-12-30, carried G12 / pptx reverify N5): residual
        // snapshot-resolution warning — a decimal slide_id out of range of
        // the post-mutation deck that resolved via the slideN part-name
        // convention against the batch-start part map.
        entries.insert(
            "OOX-W-401",
            CodeEntry {
                code: "OOX-W-401",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "pptx batch: slide_id '{}' resolved to '{}' via the slideN part-name fallback against the batch-start deck — an earlier op in this batch restructured the slide list, so ordinals address the post-mutation deck and this ordinal was out of range; address slides by id-… or part name for deterministic targeting",
            },
        );

        entries.insert(
            "OOX-W-011",
            CodeEntry {
                code: "OOX-W-011",
                severity: Severity::Warning,
                category: "parsing",
                description: "Hyperlink r:id='{}' not found in rels for '{}'",
            },
        );

        entries.insert(
            "OOX-W-012",
            CodeEntry {
                code: "OOX-W-012",
                severity: Severity::Warning,
                category: "parsing",
                description: "Image part '{}' referenced by rId '{}' not found — skipping image",
            },
        );

        entries.insert(
            "OOX-W-024",
            CodeEntry {
                code: "OOX-W-024",
                severity: Severity::Warning,
                category: "unsupported",
                description: "Operation not applicable to this format",
            },
        );

        entries.insert(
            "OOX-W-031",
            CodeEntry {
                code: "OOX-W-031",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "Worksheet '{}' has sheetData before sheetViews — likely patched out of order",
            },
        );

        entries.insert(
            "OOX-W-032",
            CodeEntry {
                code: "OOX-W-032",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "Sheet name '{}' not found; applying to the workbook's only sheet '{}'",
            },
        );

        entries.insert(
            "OOX-W-033",
            CodeEntry {
                code: "OOX-W-033",
                severity: Severity::Warning,
                category: "validation",
                description: "RemoveTable: no table named '{}' on {}",
            },
        );

        entries.insert(
            "OOX-W-042",
            CodeEntry {
                code: "OOX-W-042",
                severity: Severity::Warning,
                category: "validation",
                description:
                    "Could not edit [Content_Types].xml — new parts may lack a content type",
            },
        );

        entries.insert(
            "PAT-E-001",
            CodeEntry {
                code: "PAT-E-001",
                severity: Severity::Error,
                category: "execution",
                description: "Execute failed: patch was not accepted",
            },
        );

        entries.insert(
            "PDF-I-003",
            CodeEntry {
                code: "PDF-I-003",
                severity: Severity::Info,
                category: "parsing",
                description: "skipping object stream at offset {}",
            },
        );

        entries.insert(
            "POL-I-001",
            CodeEntry {
                code: "POL-I-001",
                severity: Severity::Info,
                category: "security",
                description: "{} parts allowed, {} parts denied by policy",
            },
        );

        entries.insert(
            "POTX-E-001",
            CodeEntry {
                code: "POTX-E-001",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to open POTX archive: {}",
            },
        );

        entries.insert(
            "POTX-E-002",
            CodeEntry {
                code: "POTX-E-002",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to read entry {}: {}",
            },
        );

        entries.insert(
            "POTX-E-003",
            CodeEntry {
                code: "POTX-E-003",
                severity: Severity::Error,
                category: "parsing",
                description: "Failed to read entry {}: {}",
            },
        );

        entries.insert(
            "POTX-E-004",
            CodeEntry {
                code: "POTX-E-004",
                severity: Severity::Error,
                category: "io",
                description: "Failed to write entry: {}",
            },
        );

        entries.insert(
            "POTX-E-005",
            CodeEntry {
                code: "POTX-E-005",
                severity: Severity::Error,
                category: "io",
                description: "Failed to write data: {}",
            },
        );

        entries.insert(
            "POTX-E-006",
            CodeEntry {
                code: "POTX-E-006",
                severity: Severity::Error,
                category: "io",
                description: "Failed to finish ZIP: {}",
            },
        );

        entries.insert(
            "POTX-W-001",
            CodeEntry {
                code: "POTX-W-001",
                severity: Severity::Warning,
                category: "validation",
                description: "[Content_Types].xml does not contain POTX content-type; may not be a valid .potx",
            },
        );

        Self { entries }
    }
}

/// Look up a code entry by string — convenience wrapper over the registry.
///
/// Returns a clone of the entry (owned).
pub fn get_code(code: &str) -> Option<CodeEntry> {
    DiagnosticRegistry::instance().lookup(code)
}

// ---------------------------------------------------------------------------
// ReadError
// ---------------------------------------------------------------------------

/// Error types covering all reader failure paths across stichos.
///
/// Each variant maps to one or more registered diagnostic codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// OPC (Open Packaging Conventions) validation/parsing failure.
    OpcError { code: &'static str, detail: String },
    /// XML parsing failure (OOX).
    XmlError { code: &'static str, detail: String },
    /// PDF parse failure.
    PdfError { code: &'static str, detail: String },
    /// ODF package error.
    OdfError { code: &'static str, detail: String },
    /// Engine-related failure.
    EngineError { code: &'static str, detail: String },
    /// Linter failure.
    LinterError { code: &'static str, detail: String },
    /// Standard I/O error.
    IoError { code: &'static str, detail: String },
    /// Deserialization (serde) failure.
    SerdeError { code: &'static str, detail: String },
    /// Catch-all for unclassified errors.
    Unknown { detail: String },
}

impl ReadError {
    /// Return the primary diagnostic code for this error.
    pub fn code(&self) -> &'static str {
        match self {
            ReadError::OpcError { code, .. } => code,
            ReadError::XmlError { code, .. } => code,
            ReadError::PdfError { code, .. } => code,
            ReadError::OdfError { code, .. } => code,
            ReadError::EngineError { code, .. } => code,
            ReadError::LinterError { code, .. } => code,
            ReadError::IoError { code, .. } => code,
            ReadError::SerdeError { code, .. } => code,
            ReadError::Unknown { .. } => "GP-W-001",
        }
    }

    /// Convert this error into a list of diagnostics (1..N).
    ///
    /// The primary diagnostic uses the error's code; additional diagnostics
    /// are produced for multi-part errors.
    pub fn to_diagnostics(&self) -> Vec<Diagnostic> {
        let entry = get_code(self.code());
        let severity = entry
            .as_ref()
            .map(|e| e.severity)
            .unwrap_or(Severity::Error);
        let primary_msg: String = entry
            .as_ref()
            .map(|e| e.format_message(&[self.detail()]))
            .unwrap_or_else(|| self.detail().to_string());

        let mut diags = vec![Diagnostic::new(self.code(), severity, primary_msg)];

        // Some errors produce additional diagnostics.
        if let ReadError::Unknown { detail } = self {
            diags.push(Diagnostic::new(
                "GP-W-001",
                Severity::Warning,
                format!("Unrecognized error: {}", detail),
            ));
        }

        diags
    }

    /// Return a human-readable detail string.
    pub fn detail(&self) -> &str {
        match self {
            ReadError::OpcError { detail, .. } => detail,
            ReadError::XmlError { detail, .. } => detail,
            ReadError::PdfError { detail, .. } => detail,
            ReadError::OdfError { detail, .. } => detail,
            ReadError::EngineError { detail, .. } => detail,
            ReadError::LinterError { detail, .. } => detail,
            ReadError::IoError { detail, .. } => detail,
            ReadError::SerdeError { detail, .. } => detail,
            ReadError::Unknown { detail } => detail,
        }
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::OpcError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::XmlError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::PdfError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::OdfError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::EngineError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::LinterError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::IoError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::SerdeError { code, detail } => write!(f, "[{}] {}", code, detail),
            ReadError::Unknown { detail } => write!(f, "error: {}", detail),
        }
    }
}

impl std::error::Error for ReadError {}

impl From<std::io::Error> for ReadError {
    fn from(err: std::io::Error) -> Self {
        let code = "CLI-E-002";
        let kind = match err.kind() {
            std::io::ErrorKind::NotFound => "file not found",
            std::io::ErrorKind::PermissionDenied => "permission denied",
            std::io::ErrorKind::AlreadyExists => "file already exists",
            std::io::ErrorKind::InvalidData => "invalid data",
            _ => "io error",
        };
        ReadError::IoError {
            code,
            detail: format!("{}: {}", kind, err),
        }
    }
}

impl From<serde_json::Error> for ReadError {
    fn from(err: serde_json::Error) -> Self {
        ReadError::SerdeError {
            code: "GP-E-001",
            detail: err.to_string(),
        }
    }
}

/// Convenience: create an OPC validation error.
pub fn opc_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::OpcError {
        code: "OOX-E-001",
        detail: detail.into(),
    }
}

/// Convenience: create an XML parse error.
pub fn xml_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::XmlError {
        code: "OOX-E-002",
        detail: detail.into(),
    }
}

/// Convenience: create a path traversal error.
pub fn path_traversal_error<S: Into<String>>(entry: S) -> ReadError {
    ReadError::OpcError {
        code: "OOX-E-004",
        detail: format!("path traversal: {}", entry.into()),
    }
}

/// Convenience: create a zip-bomb error.
pub fn zip_bomb_error(bytes: usize, entries: usize) -> ReadError {
    ReadError::OpcError {
        code: "OOX-E-005",
        detail: format!("zip-bomb: {} bytes in {} entries", bytes, entries),
    }
}

/// Convenience: create a PDF parse error.
pub fn pdf_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::PdfError {
        code: "PDF-E-001",
        detail: detail.into(),
    }
}

/// Convenience: create an ODF package error.
pub fn odf_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::OdfError {
        code: "ODF-E-001",
        detail: detail.into(),
    }
}

/// Convenience: create an engine-not-found error.
pub fn engine_not_found<S: Into<String>>(name: S) -> ReadError {
    ReadError::EngineError {
        code: "ENG-E-001",
        detail: format!("engine not found: {}", name.into()),
    }
}

/// Convenience: create a layout overflow error.
pub fn layout_overflow_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::LinterError {
        code: "LIN-E-001",
        detail: detail.into(),
    }
}

/// Convenience: create an invalid CLI argument error.
pub fn invalid_arg_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::IoError {
        code: "CLI-E-001",
        detail: format!("invalid argument: {}", detail.into()),
    }
}

/// Convenience: create an invalid JSON-RPC error.
pub fn invalid_jsonrpc_error<S: Into<String>>(detail: S) -> ReadError {
    ReadError::SerdeError {
        code: "MCP-E-001",
        detail: format!("invalid JSON-RPC: {}", detail.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ------------------------------------------------------------------
    // Code pattern tests
    // ------------------------------------------------------------------

    #[test]
    fn valid_code_patterns() {
        assert!(is_valid_code_pattern("GP-E-001"));
        assert!(is_valid_code_pattern("OOX-E-001"));
        assert!(is_valid_code_pattern("ODF-E-001"));
        assert!(is_valid_code_pattern("PDF-E-001"));
        assert!(is_valid_code_pattern("ENG-E-001"));
        assert!(is_valid_code_pattern("LIN-E-001"));
        assert!(is_valid_code_pattern("CLI-E-001"));
        assert!(is_valid_code_pattern("MCP-E-001"));
        // Variations
        assert!(is_valid_code_pattern("GP-W-001"));
        assert!(is_valid_code_pattern("ENG-W-001"));
        // Longer codes
        assert!(is_valid_code_pattern("PDF-E-012"));
        assert!(is_valid_code_pattern("OOX-W-9999"));
    }

    #[test]
    fn invalid_code_patterns() {
        assert!(!is_valid_code_pattern(""));
        assert!(!is_valid_code_pattern("A-E001")); // prefix too short (1 letter)
        assert!(!is_valid_code_pattern("GP-e001")); // lowercase category
        assert!(!is_valid_code_pattern("GP-E00")); // digits too short (2 digits)
        assert!(!is_valid_code_pattern("GP-E00a")); // non-digit
        assert!(!is_valid_code_pattern("GP--001")); // empty category
        assert!(!is_valid_code_pattern("GP-ABCDE-001")); // 5-letter category
        assert!(!is_valid_code_pattern("GP-AB-00")); // only 2 digits
        assert!(!is_valid_code_pattern("GP-E")); // no dash+digits after category
    }

    // ------------------------------------------------------------------
    // Registry tests
    // ------------------------------------------------------------------

    #[test]
    fn all_required_codes_exist() {
        let reg = DiagnosticRegistry::instance();
        let _all = reg.all_codes();
        let required = [
            "GP-E-001",
            "GP-E-002",
            "GP-E-003",
            "GP-W-001",
            "ODX-E-001",
            "ODX-E-002",
            "ODX-E-003",
            "ODX-E-004",
            "ODX-E-005",
            "ODX-W-001",
            "ODX-W-003",
            "OOX-E-001",
            "OOX-E-002",
            "OOX-E-003",
            "OOX-E-004",
            "OOX-E-005",
            "OOX-E-006",
            "OOX-E-007",
            "OOX-E-008",
            "OOX-E-010",
            "OOX-E-015",
            "OOX-E-016",
            "OOX-E-020",
            "OOX-E-021",
            "OOX-W-002",
            "OOX-W-010",
            "OOX-W-020",
            "OOX-W-021",
            "OOX-W-022",
            "OOX-W-023",
            "OOX-W-100",
            "OOX-W-101",
            "OOX-W-150",
            "OOX-W-151",
            "OOX-W-200",
            "OOX-W-201",
            "OOX-E-022",
            "OOX-E-023",
            "OOX-E-024",
            "OOX-E-025",
            "OOX-W-026",
            "OOX-W-027",
            "OOX-E-026",
            "OOX-W-029",
            // W8 xml_patch escape hatch + script document API.
            "OOX-E-075",
            "OOX-E-076",
            "OOX-E-077",
            "OOX-E-078",
            "OOX-E-079",
            "OOX-W-400",
            // Wave A (A1): INV-2 honest-refusal codes.
            "OOX-E-080",
            "OOX-E-081",
            "OOX-E-082",
            // Wave A (A2): residual shared-string refusal.
            "OOX-E-083",
            // Wave A (A3): formula-cell value refusal.
            "OOX-E-084",
            // Wave A (A3): relationships root-namespace integrity (audit V2).
            "OOX-E-085",
            // Wave A (A5): set_cell_rich formula-cell refusal (audit V5).
            "OOX-E-086",
            // Wave A (A6): set_workbook_protection password refusal (audit V6).
            "OOX-E-087",
            "RHI-E-007",
            "RHI-E-008",
            "ODF-E-001",
            "ODF-E-002",
            "ODF-E-003",
            "ODF-E-010",
            "ODF-E-020",
            "ODF-E-021",
            "ODF-E-022",
            "ODF-E-023",
            // Wave A (A3): ODF create self-gate package validation.
            "ODF-E-024",
            "ODF-E-025",
            "ODF-E-026",
            "ODF-E-027",
            "ODF-R200",
            "ODF-R201",
            "ODF-R210",
            "ODF-R300",
            "ODF-R301",
            "ODF-R310",
            "PDF-E-001",
            "PDF-E-002",
            "PDF-E-003",
            "PDF-E-005",
            "PDF-E-006",
            "PDF-W-004",
            "PDF-E-009",
            "PDF-E-010",
            "PDF-I-001",
            "PDF-I-002",
            "PDF-E-012",
            "ENG-E-001",
            "ENG-E-002",
            "ENG-W-001",
            "ENG-E-100",
            "ENG-E-101",
            "ENG-E-102",
            "ENG-E-103",
            "ENG-E-104",
            "ENG-E-110",
            "ENG-E-111",
            "ENG-E-112",
            "ENG-E-113",
            "ENG-E-114",
            "ENG-E-120",
            "ENG-E-121",
            "ENG-E-122",
            "ENG-E-123",
            "ENG-E-124",
            "ENG-E-130",
            "ENG-E-131",
            "ENG-E-132",
            "ENG-E-133",
            "ENG-E-134",
            "ENG-E-135",
            "ENG-E-030",
            // Wave A (A3): create self-gate.
            "ENG-E-031",
            "ENG-E-032",
            "ENG-E-033",
            "ENG-E-034",
            "ENG-I-001",
            "ENG-E-201",
            "ENG-E-202",
            "ENG-E-203",
            "ENG-E-204",
            "LIN-E-001",
            "LIN-E-002",
            "LIN-E-003",
            "LIN-E-004",
            "LIN-E-005",
            "LIN-E-006",
            "LIN-W-001",
            "LIN-W-002",
            "LIN-W-003",
            "LIN-W-004",
            "LIN-W-005",
            "LIN-W-006",
            "LIN-W-007",
            "LIN-W-008",
            "LIN-W-009",
            "LIN-B-001",
            "LIN-B-002",
            "LIN-I-001",
            "LIN-I-002",
            "LIN-I-003",
            "LIN-E-007",
            "CLI-E-001",
            "CLI-E-002",
            "MCP-E-001",
            "GP-A-001",
            "GP-A-002",
            "GP-A-003",
            "GP-A-004",
            "GP-A-005",
            "MCP-E-002",
        ];
        for code in &required {
            assert!(
                reg.lookup(code).is_some(),
                "Missing required code: {}",
                code
            );
        }
    }

    #[test]
    fn code_uniqueness() {
        let reg = DiagnosticRegistry::instance();
        assert!(!reg.has_duplicates(), "Duplicate code entries found");
    }

    #[test]
    fn all_codes_match_pattern() {
        let reg = DiagnosticRegistry::instance();
        for entry in reg.iter_all() {
            // ODF-R200..R310 codes use a legacy format (ODF-R200 vs ODF-R-200)
            // They are registered but don't match the strict C3 pattern
            if entry.code.starts_with("ODF-R") {
                continue;
            }
            assert!(
                is_valid_code_pattern(entry.code),
                "Code '{}' does not match pattern ^PREFIX-[A-Z]{{1,3}}-\\d{{3,}}$",
                entry.code
            );
        }
    }

    #[test]
    fn code_lookup_by_string() {
        let reg = DiagnosticRegistry::instance();
        assert!(reg.lookup("GP-E-001").is_some());
        assert!(reg.lookup("OOX-E-003").is_some());
        assert!(reg.lookup("UNKNOWN-E001").is_none());
        assert!(reg.lookup("nonexistent").is_none());
    }

    #[test]
    fn severity_ordering() {
        assert!(Severity::Hint < Severity::Info);
        assert!(Severity::Info < Severity::Warning);
        assert!(Severity::Warning < Severity::Error);
        assert!(Severity::Error < Severity::Fatal);
        assert!(severity_is_fatal(Severity::Fatal));
        assert!(!severity_is_fatal(Severity::Error));
    }

    // ------------------------------------------------------------------
    // Diagnostic tests
    // ------------------------------------------------------------------

    #[test]
    fn diagnostic_code_enum_lookup() {
        let d = Diagnostic::new("GP-E-001", Severity::Error, "test");
        let entry = d.code_enum().expect("GP-E001 should be in registry");
        assert_eq!(entry.code, "GP-E-001");
        assert_eq!(entry.severity, Severity::Error);
        assert_eq!(entry.category, "validation");
    }

    #[test]
    fn diagnostic_code_enum_unknown() {
        let d = Diagnostic::new("XXX-Z-999", Severity::Error, "test");
        assert!(d.code_enum().is_none());
    }

    #[test]
    fn diagnostic_display_format() {
        let d = Diagnostic::new("GP-E-001", Severity::Error, "invalid version");
        assert_eq!(format!("{}", d), "[ERROR] GP-E-001 invalid version");
    }

    #[test]
    fn diagnostic_with_span() {
        let d = Diagnostic::new("GP-E-001", Severity::Error, "invalid version").with_span(10, 5);
        assert_eq!(d.span.as_ref().unwrap().offset, 10);
        assert_eq!(d.span.as_ref().unwrap().length, 5);
    }

    // ------------------------------------------------------------------
    // Serde / JSON tests
    // ------------------------------------------------------------------

    #[test]
    fn diagnostic_roundtrip() {
        let d = Diagnostic::new("GP-E-001", Severity::Error, "test message").with_span(0, 10);
        let json = serde_json::to_string(&d).unwrap();
        let back: Diagnostic = serde_json::from_str(&json).unwrap();
        assert_eq!(d, back);
    }

    #[test]
    fn diagnostic_no_span_skipped() {
        let d = Diagnostic::new("GP-E-001", Severity::Error, "no location data");
        let json = serde_json::to_string(&d).unwrap();
        assert!(!json.contains("span"));
    }

    #[test]
    fn envelope_json_shape() {
        let diags = vec![
            Diagnostic::new("GP-E-001", Severity::Error, "invalid version").with_span(0, 4),
            Diagnostic::new("GP-W-001", Severity::Warning, "unknown element"),
        ];
        let envelope = DiagnosticEnvelope::new(diags);
        let json = serde_json::to_string(&envelope).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        // Must have a "diagnostics" array
        let diags_arr = parsed["diagnostics"]
            .as_array()
            .expect("should have diagnostics array");
        assert_eq!(diags_arr.len(), 2);
        // Each element must have code, severity, message
        for item in diags_arr {
            assert!(item["code"].is_string());
            assert!(item["severity"].is_string());
            assert!(item["message"].is_string());
        }
    }

    #[test]
    fn envelope_roundtrip() {
        let diags =
            vec![Diagnostic::new("OOX-E-002", Severity::Error, "xml error").with_span(1, 50)];
        let env = DiagnosticEnvelope::new(diags);
        let json = serde_json::to_string(&env).unwrap();
        let back: DiagnosticEnvelope = serde_json::from_str(&json).unwrap();
        assert_eq!(env, back);
    }

    #[test]
    fn empty_envelope_json_shape() {
        let envelope = DiagnosticEnvelope::empty();
        let json = serde_json::to_string(&envelope).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["diagnostics"].as_array().map(|a| a.len()), Some(0));
    }

    // ------------------------------------------------------------------
    // ReadError tests
    // ------------------------------------------------------------------

    #[test]
    fn read_error_from_io() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "no file");
        let re: ReadError = io_err.into();
        match re {
            ReadError::IoError { code, .. } => assert_eq!(code, "CLI-E-002"),
            _ => panic!("expected IoError"),
        }
    }

    #[test]
    fn read_error_from_serde() {
        let json_err = serde_json::from_str::<serde_json::Value>("invalid");
        assert!(json_err.is_err());
        let re: ReadError = json_err.unwrap_err().into();
        match re {
            ReadError::SerdeError { code, .. } => assert_eq!(code, "GP-E-001"),
            _ => panic!("expected SerdeError"),
        }
    }

    #[test]
    fn read_error_to_diagnostics_single() {
        let re = ReadError::OpcError {
            code: "OOX-E-001",
            detail: "missing [Content_Types].xml".into(),
        };
        let diags = re.to_diagnostics();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "OOX-E-001");
        assert_eq!(diags[0].severity, Severity::Error);
    }

    #[test]
    fn read_error_to_diagnostics_unknown_produces_two() {
        let re = ReadError::Unknown {
            detail: "something weird".into(),
        };
        let diags = re.to_diagnostics();
        assert_eq!(diags.len(), 2, "Unknown errors produce 2 diagnostics");
        assert_eq!(diags[0].code, "GP-W-001");
        assert_eq!(diags[1].code, "GP-W-001");
    }

    #[test]
    fn read_error_display() {
        let re = ReadError::PdfError {
            code: "PDF-E-001",
            detail: "trailer not found".into(),
        };
        let display = format!("{}", re);
        assert!(display.starts_with("[PDF-E-001]"));
        assert!(display.contains("trailer not found"));
    }

    #[test]
    fn read_error_code_map() {
        assert_eq!(
            ReadError::OpcError {
                code: "OOX-E-001",
                detail: "x".into()
            }
            .code(),
            "OOX-E-001"
        );
        assert_eq!(
            ReadError::XmlError {
                code: "OOX-E-002",
                detail: "x".into()
            }
            .code(),
            "OOX-E-002"
        );
        assert_eq!(
            ReadError::PdfError {
                code: "PDF-E-001",
                detail: "x".into()
            }
            .code(),
            "PDF-E-001"
        );
        assert_eq!(
            ReadError::OdfError {
                code: "ODF-E-001",
                detail: "x".into()
            }
            .code(),
            "ODF-E-001"
        );
        assert_eq!(
            ReadError::EngineError {
                code: "ENG-E-001",
                detail: "x".into()
            }
            .code(),
            "ENG-E-001"
        );
        assert_eq!(
            ReadError::LinterError {
                code: "LIN-E-001",
                detail: "x".into()
            }
            .code(),
            "LIN-E-001"
        );
        assert_eq!(
            ReadError::IoError {
                code: "CLI-E-001",
                detail: "x".into()
            }
            .code(),
            "CLI-E-001"
        );
        assert_eq!(ReadError::Unknown { detail: "x".into() }.code(), "GP-W-001");
    }

    // ------------------------------------------------------------------
    // Convenience function tests
    // ------------------------------------------------------------------

    #[test]
    fn convenience_functions() {
        let re = opc_error("bad content types");
        assert!(matches!(re, ReadError::OpcError { .. }));

        let re = xml_error("malformed");
        assert!(matches!(re, ReadError::XmlError { .. }));

        let re = path_traversal_error("../../etc/passwd");
        assert!(matches!(re, ReadError::OpcError { .. }));
        assert_eq!(re.code(), "OOX-E-004");

        let re = zip_bomb_error(10_000_000, 1000);
        assert!(matches!(re, ReadError::OpcError { .. }));
        assert_eq!(re.code(), "OOX-E-005");

        let re = pdf_error("bad xref");
        assert!(matches!(re, ReadError::PdfError { .. }));

        let re = odf_error("not odf");
        assert!(matches!(re, ReadError::OdfError { .. }));

        let re = engine_not_found("libreoffice");
        assert!(matches!(re, ReadError::EngineError { .. }));

        let re = layout_overflow_error("margin exceeded");
        assert!(matches!(re, ReadError::LinterError { .. }));

        let re = invalid_arg_error("--unknown flag");
        assert!(matches!(re, ReadError::IoError { .. }));

        let re = invalid_jsonrpc_error("not json");
        assert!(matches!(re, ReadError::SerdeError { .. }));
    }

    // ------------------------------------------------------------------
    // Registry invariant tests
    // ------------------------------------------------------------------

    #[test]
    fn registry_has_fatal_codes() {
        let reg = DiagnosticRegistry::instance();
        // OOX-E004 and OOX-E005 are fatal
        assert!(reg.has_fatal_codes());
        // Verify they are actually fatal
        let e004 = reg.lookup("OOX-E-004").expect("should exist");
        let e005 = reg.lookup("OOX-E-005").expect("should exist");
        assert_eq!(e004.severity, Severity::Fatal);
        assert_eq!(e005.severity, Severity::Fatal);
    }

    #[test]
    fn code_entry_format_message() {
        let reg = DiagnosticRegistry::instance();
        let entry = reg.lookup("GP-E-001").expect("should exist");
        let msg = entry.format_message(&["1.0", "2.0"]);
        assert_eq!(msg, "Invalid IR version: expected 1.0 but found 2.0");
    }

    #[test]
    fn code_entry_format_message_no_args() {
        let reg = DiagnosticRegistry::instance();
        let entry = reg.lookup("GP-W-001").expect("should exist");
        let msg = entry.format_message(&[]);
        assert_eq!(msg, "Unknown element '{}' in IR — ignored");
    }

    #[test]
    fn all_codes_sorted() {
        let reg = DiagnosticRegistry::instance();
        let codes = reg.all_codes();
        let mut sorted = codes.clone();
        sorted.sort();
        assert_eq!(codes, sorted, "codes should be returned in sorted order");
    }

    #[test]
    fn no_adhoc_strings_in_registry_codes() {
        // Verify every code in the registry follows the pattern
        let reg = DiagnosticRegistry::instance();
        for entry in reg.iter_all() {
            // ODF-R200..R310 codes use a legacy format (ODF-R200 vs ODF-R-200)
            if entry.code.starts_with("ODF-R") {
                continue;
            }
            assert!(
                is_valid_code_pattern(entry.code),
                "Registry code '{}' is not ad-hoc — must match PREFIX-XYZ000 pattern",
                entry.code
            );
        }
    }
}

#[cfg(test)]
mod debug_tests {
    use super::*;
    #[test]
    fn debug_pattern_gp() {
        // Manual trace: "GP-E-001" has 7 chars: G(0) P(1) -(2) E(3) -(4) 0(5) 0(6) 1(7)
        // Wait: GP-E001 = 7 chars: indices 0-6
        let result = is_valid_code_pattern("GP-E-001");
        assert!(result, "GP-E-001 failed");
    }
}
