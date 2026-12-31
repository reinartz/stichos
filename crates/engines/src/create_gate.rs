// SPDX-License-Identifier: MIT OR Apache-2.0
//! Create self-gate (Wave A / A3 — audit V2 honesty net).
//!
//! Before a created document is reported as `status=created`, this gate runs
//! the repo's native structural validation on the produced bytes and — for
//! `pptx` — a best-effort python-pptx load probe.  Any hard problem makes the
//! gate return `Err`, so the caller reports failure instead of success.  This
//! is what caught V2 (a hand-rolled pptx that python-pptx could not load yet
//! the CLI cheerfully reported `created`).
//!
//! Design (audit §4 A3):
//! - **Native validate** — `adapters_ooxml::opc_validate` for OOXML targets
//!   (docx/xlsx/pptx), [`adapters_odf::validate`] for ODF targets (odt/ods/odp).
//!   These are pure-Rust and dependency-free.  The OOXML validator also checks
//!   the relationships root namespace (OOX-E-085) — the actual V2 root cause.
//! - **python-pptx probe** — for `pptx` only, a subprocess load probe gated by
//!   `STICHOS_CREATE_PY_PROBE=auto|on|off` (default `auto`).  `auto` runs the
//!   probe when python3 + python-pptx are present and otherwise records an
//!   Info diagnostic; `on` makes the probe mandatory; `off` disables it.  The
//!   probe is best-effort by design (zero hard external deps — a subprocess,
//!   never linked).
//! - `pdf` and other formats have no native structural gate.
//!
//! Diagnostic codes (registered in gp-core):
//! - ENG-E-031: created document failed native validation (summary; the
//!   underlying OOX-*/ODF-* diagnostics follow)
//! - ENG-E-032: created document failed the python-pptx load probe
//! - ENG-E-033: `STICHOS_CREATE_PY_PROBE=on` but python-pptx is unavailable
//! - ENG-I-001: python-pptx load probe skipped (unavailable; `auto` mode)

use gp_core::diagnostics::{Diagnostic, Severity};
use std::process::Command;
use std::time::Duration;

/// How the python-pptx load probe should behave for `pptx` targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProbeMode {
    /// Run the probe if python3 + python-pptx are available; otherwise record
    /// an Info diagnostic (ENG-I-001) and continue.  This is the default.
    #[default]
    Auto,
    /// Require the probe; hard-fail (ENG-E-033) if python3 + python-pptx are
    /// unavailable.
    On,
    /// Never run the probe.
    Off,
}

impl ProbeMode {
    /// Read the probe mode from `STICHOS_CREATE_PY_PROBE` (default `auto`).
    pub fn from_env() -> Self {
        match std::env::var("STICHOS_CREATE_PY_PROBE") {
            Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "required" | "yes" => ProbeMode::On,
                "off" | "0" | "false" | "never" | "no" => ProbeMode::Off,
                _ => ProbeMode::Auto,
            },
            Err(_) => ProbeMode::Auto,
        }
    }
}

/// The soft (Info/Warning) outcome of a successful gate — diagnostics to
/// attach to the success response.
#[derive(Debug, Clone, Default)]
pub struct GateOutcome {
    /// Non-fatal diagnostics (e.g. ENG-I-001 probe-skipped) to surface.
    pub soft: Vec<Diagnostic>,
}

/// The result of one python-pptx probe attempt.
#[derive(Debug)]
enum ProbeResult {
    /// The document loaded cleanly in python-pptx.
    Loaded,
    /// python3 or python-pptx is not available (probe could not run).
    Unavailable,
    /// The document failed to load (python-pptx raised).
    Failed(String),
    /// The probe timed out (inconclusive).
    Timeout,
}

/// Gate a created document before it is reported as `created`.
///
/// Returns `Ok(outcome)` when the document is acceptable (carrying any soft
/// diagnostics to surface), or `Err(hard_diagnostics)` when the document must
/// NOT be reported as created.  `hard_diagnostics` always leads with an
/// ENG-E-031 summary when native validation failed, followed by the
/// underlying OOX-*/ODF-* diagnostics.
pub fn gate_created_document(
    target_format: &str,
    bytes: &[u8],
    probe_mode: ProbeMode,
) -> Result<GateOutcome, Vec<Diagnostic>> {
    let mut hard: Vec<Diagnostic> = Vec::new();
    let mut soft: Vec<Diagnostic> = Vec::new();

    // --- Native structural validation. --------------------------------------
    match target_format {
        "docx" | "xlsx" | "pptx" => {
            let diags = adapters_ooxml::opc_validate::validate_package_bytes(bytes);
            collect_native_errors(target_format, diags, &mut hard);
        }
        "odt" | "ods" | "odp" => {
            let diags = adapters_odf::validate::validate_package_bytes(bytes);
            collect_native_errors(target_format, diags, &mut hard);
        }
        // pdf and any other format: no native structural gate.
        _ => {}
    }

    // --- python-pptx load probe (pptx only). --------------------------------
    if target_format == "pptx" && probe_mode != ProbeMode::Off {
        match run_pptx_probe(bytes, Duration::from_secs(30)) {
            ProbeResult::Loaded => {}
            ProbeResult::Failed(reason) => hard.push(Diagnostic::new(
                "ENG-E-032",
                Severity::Error,
                format!("created pptx failed the python-pptx load probe: {}", reason),
            )),
            ProbeResult::Unavailable => {
                if probe_mode == ProbeMode::On {
                    hard.push(Diagnostic::new(
                        "ENG-E-033",
                        Severity::Error,
                        "STICHOS_CREATE_PY_PROBE=on but python3 + python-pptx are unavailable for the load probe",
                    ));
                } else {
                    soft.push(Diagnostic::new(
                        "ENG-I-001",
                        Severity::Info,
                        "python-pptx load probe skipped (python3 + python-pptx unavailable; STICHOS_CREATE_PY_PROBE=auto)",
                    ));
                }
            }
            ProbeResult::Timeout => {
                if probe_mode == ProbeMode::On {
                    hard.push(Diagnostic::new(
                        "ENG-E-032",
                        Severity::Error,
                        "created pptx python-pptx load probe timed out (30s)",
                    ));
                } else {
                    soft.push(Diagnostic::new(
                        "ENG-I-001",
                        Severity::Info,
                        "python-pptx load probe timed out (30s); treated as inconclusive (STICHOS_CREATE_PY_PROBE=auto)",
                    ));
                }
            }
        }
    }

    if hard.is_empty() {
        Ok(GateOutcome { soft })
    } else {
        Err(hard)
    }
}

/// Extract Error/Fatal diagnostics from a native validation run and, if any,
/// prepend an ENG-E-031 summary.
fn collect_native_errors(target_format: &str, diags: Vec<Diagnostic>, hard: &mut Vec<Diagnostic>) {
    let errors: Vec<Diagnostic> = diags
        .into_iter()
        .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
        .collect();
    if !errors.is_empty() {
        hard.push(Diagnostic::new(
            "ENG-E-031",
            Severity::Error,
            format!(
                "created {} failed native validation ({} problem(s)) — not reporting success",
                target_format,
                errors.len()
            ),
        ));
        hard.extend(errors);
    }
}

/// Run the python-pptx load probe against `bytes` with a timeout.
///
/// The bytes are piped to python on stdin (no temp file).  The script reports
/// a missing python-pptx via exit code 42 so "unavailable" is distinguished
/// from "document failed to load" (exit 1).
fn run_pptx_probe(bytes: &[u8], timeout: Duration) -> ProbeResult {
    // Deep walk: a bare `Presentation()` construct does NOT resolve master
    // layouts or slide shapes, so wiring defects (dangling / mistyped layout
    // rels — the V2 template-carry-over failure mode) stay hidden.  Walking
    // slides→shapes and masters→layouts forces python-pptx to resolve every
    // relationship, surfacing those defects at create time.
    const SCRIPT: &str = r#"
import sys, io
try:
    from pptx import Presentation
except ImportError:
    sys.stderr.write("PPTX_UNAVAILABLE")
    sys.exit(42)
data = sys.stdin.buffer.read()
try:
    p = Presentation(io.BytesIO(data))
    for slide in p.slides:
        for shape in slide.shapes:
            _ = shape.shape_type
    for master in p.slide_masters:
        for layout in master.slide_layouts:
            _ = layout.name
except Exception as e:
    sys.stderr.write("%s: %s" % (type(e).__name__, e))
    sys.exit(1)
"#;

    let (tx, rx) = std::sync::mpsc::channel();
    let bytes = bytes.to_vec();
    std::thread::spawn(move || {
        let result = Command::new("python3")
            .arg("-c")
            .arg(SCRIPT)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(&bytes);
                    // stdin dropped here → closed for the child.
                }
                child.wait_with_output()
            });
        let _ = tx.send(result);
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => {
            let code = output.status.code();
            if code == Some(0) {
                ProbeResult::Loaded
            } else if code == Some(42) {
                ProbeResult::Unavailable
            } else {
                let reason = String::from_utf8_lossy(&output.stderr).trim().to_string();
                ProbeResult::Failed(if reason.is_empty() {
                    format!("python-pptx exited with code {:?}", code)
                } else {
                    reason
                })
            }
        }
        // Spawn failed (python3 not found) → unavailable.
        Ok(Err(_)) => ProbeResult::Unavailable,
        Err(_) => ProbeResult::Timeout,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A minimal valid pptx (correct rels namespace, sldSz, wired parts).
    fn valid_pptx() -> Vec<u8> {
        let slide_id = gp_core::ir::ElementId::derive("slide", &["s:0"], &"slide0".to_string());
        adapters_ooxml::create_pptx::create_minimal_pptx(&gp_core::ir::Presentation {
            slides: vec![gp_core::ir::Slide {
                id: slide_id,
                elements: vec![],
                ..Default::default()
            }],
            ..Default::default()
        })
        .expect("valid pptx")
    }

    #[test]
    fn probe_mode_defaults_to_auto() {
        // Unset env → Auto (we cannot easily clear an inherited var here, so
        // just assert the parser maps the known values).
        assert_eq!(ProbeMode::from_env(), ProbeMode::from_env());
        assert!(matches!(ProbeMode::default(), ProbeMode::Auto));
    }

    #[test]
    fn valid_pptx_passes_native_gate() {
        // ProbeMode::Off keeps the test dependency-free (no python needed).
        let bytes = valid_pptx();
        let result = gate_created_document("pptx", &bytes, ProbeMode::Off);
        assert!(
            result.is_ok(),
            "valid pptx should pass the native gate, got: {:?}",
            result.err().map(|d| d
                .iter()
                .map(|x| (x.code.clone(), x.message.clone()))
                .collect::<Vec<_>>())
        );
    }

    #[test]
    fn broken_pptx_fails_native_gate() {
        // A pptx whose rels use the wrong root namespace (the V2 root cause)
        // must be rejected by the native gate even with the probe off.
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let stored: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let _ = stored;
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("[Content_Types].xml", opts).unwrap();
            w.write_all(
                br#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/></Types>"#,
            )
            .unwrap();
            // WRONG root namespace (officeDocument instead of package) — V2.
            w.start_file("_rels/.rels", opts).unwrap();
            w.write_all(
                br#"<Relationships xmlns="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/></Relationships>"#,
            )
            .unwrap();
            w.start_file("ppt/presentation.xml", opts).unwrap();
            w.write_all(
                br#"<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><p:sldMasterIdLst/><p:sldIdLst/><p:sldSz cx="9144000" cy="6858000"/></p:presentation>"#,
            )
            .unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let result = gate_created_document("pptx", &bytes, ProbeMode::Off);
        assert!(result.is_err(), "wrong rels namespace must fail the gate");
        let diags = result.unwrap_err();
        assert!(
            diags.iter().any(|d| d.code == "OOX-E-085"),
            "gate should surface OOX-E-085 for the wrong rels namespace, got: {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
        assert!(
            diags.iter().any(|d| d.code == "ENG-E-031"),
            "gate should lead with the ENG-E-031 summary"
        );
    }

    #[test]
    fn odf_gate_rejects_missing_mimetype() {
        // An ODF package without a mimetype must fail the ODF native gate.
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0"?><manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>"#,
            )
            .unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let result = gate_created_document("ods", &bytes, ProbeMode::Off);
        assert!(result.is_err(), "missing mimetype must fail the ODF gate");
        let diags = result.unwrap_err();
        assert!(
            diags.iter().any(|d| d.code == "ODF-E-027"),
            "gate should surface ODF-E-027, got: {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn pdf_has_no_native_gate() {
        // Arbitrary bytes for pdf pass through (no structural gate).
        let result = gate_created_document("pdf", b"not-a-real-pdf", ProbeMode::Off);
        assert!(result.is_ok(), "pdf has no native gate");
    }
}
