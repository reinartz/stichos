// SPDX-License-Identifier: MIT OR Apache-2.0
/// `stichos form` subcommand — list/fill PDF AcroForm fields (W7).
///
/// Subcommands:
/// - `list` — list AcroForm fields (name, type, current value, object number)
/// - `fill` — fill one field in place (/V Replace; stale /AP dropped)
///
/// The shared route functions below are PRINT-FREE: `handle_form` owns all
/// stdout writing, because the MCP stdio transport must never see stray
/// prints on its JSON-RPC channel.
use anyhow::Result;
use clap::Subcommand;
use gp_core::file_access::read_document_bytes;
use serde_json::json;

#[derive(Subcommand)]
pub enum FormCommand {
    /// List AcroForm fields in a PDF document.
    List {
        /// Path to the PDF document.
        #[arg(long)]
        path: String,
    },
    /// Fill an AcroForm field in place: the field's /V is replaced at its own
    /// object number and the stale /AP appearance reference is dropped
    /// (viewers re-render from /V; PDF-W-008 records this).
    Fill {
        /// Path to the PDF document.
        #[arg(long)]
        path: String,
        /// Field name (/T). Exactly one of --name / --obj-num is required.
        #[arg(long)]
        name: Option<String>,
        /// Field object number (from `form list`). Exactly one of
        /// --name / --obj-num is required.
        #[arg(long)]
        obj_num: Option<u32>,
        /// New value for the field.
        #[arg(long)]
        value: String,
        /// Output path. Default: <stem>.filled.pdf beside the source.
        #[arg(long)]
        output: Option<String>,
        /// Preview without writing the output file.
        #[arg(long)]
        dry_run: bool,
        /// Proceed even if the document is signed (invalidates signatures) or
        /// the field is readonly (records PDF-W-009 transparency).
        #[arg(long)]
        force: bool,
    },
}

/// A refusal that still carries a structured envelope: the CLI prints the
/// envelope to stdout (so `--json` consumers see the codes) and then fails
/// with the message; the MCP arm maps the message into its Err channel.
pub struct FillRefusal {
    pub envelope: serde_json::Value,
    pub message: String,
}

/// Handle the `stichos form` subcommand.
pub async fn handle_form(cmd: FormCommand) -> Result<()> {
    match cmd {
        FormCommand::List { path } => {
            let result = list_form_fields(&path)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
        }
        FormCommand::Fill {
            path,
            name,
            obj_num,
            value,
            output,
            dry_run,
            force,
        } => {
            let selector = match (name, obj_num) {
                (Some(n), None) => adapters_pdf::form_fill::FieldSelector::Name(n),
                (None, Some(num)) => adapters_pdf::form_fill::FieldSelector::ObjNum(num),
                (Some(_), Some(_)) => {
                    anyhow::bail!("exactly one of --name or --obj-num is required");
                }
                (None, None) => {
                    anyhow::bail!("exactly one of --name or --obj-num is required");
                }
            };
            match fill_form_field(&path, &selector, &value, output.as_deref(), dry_run, force) {
                Ok(result) => {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                }
                Err(refusal) => {
                    // Refusal envelope on stdout (codes visible to JSON
                    // consumers), then a non-zero exit via the message.
                    println!("{}", serde_json::to_string_pretty(&refusal.envelope)?);
                    anyhow::bail!(refusal.message);
                }
            }
        }
    }
    Ok(())
}

/// List AcroForm fields from a PDF document.
///
/// Read-only and idempotent.  Returns JSON with the field array, counts,
/// document version hash, and any form diagnostics (e.g. the PDF-W-004 XFA
/// warning — never vanishes).
pub fn list_form_fields(path: &str) -> Result<serde_json::Value> {
    let bytes = read_document_bytes(path).with_context(|| format!("failed to read {}", path))?;

    let doc = adapters_pdf::parser::parse_pdf_data(&bytes).map_err(|diags| {
        anyhow::anyhow!(
            "failed to parse PDF {}: diagnostics: {}",
            path,
            diags
                .iter()
                .map(|d| format!("[{}] {}", d.code, d.message))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;

    let has_acroform = adapters_pdf::form::has_acroform(&doc);
    let (fields, form_diags) = adapters_pdf::form::parse_acroform(&doc);

    let doc_version = format!("{:x}", sha2::Sha256::digest(&bytes));

    let field_json: Vec<serde_json::Value> = fields
        .iter()
        .map(|f| {
            json!({
                "id": f.id.to_string(),
                "name": f.name,
                "type": f.field_type,
                "value": f.value,
                "obj_num": f.obj_num,
                "rect": f.rect,
                "readonly": f.flags.as_ref().map(|fl| fl.readonly).unwrap_or(false),
                "required": f.flags.as_ref().map(|fl| fl.required).unwrap_or(false),
            })
        })
        .collect();

    Ok(json!({
        "tool": "list_form_fields",
        "path": path,
        "doc_version": doc_version,
        "has_acroform": has_acroform,
        "field_count": field_json.len(),
        "fields": field_json,
        "diagnostics": form_diags.iter().map(|d| {
            json!({
                "code": d.code,
                "severity": format!("{:?}", d.severity),
                "message": d.message
            })
        }).collect::<Vec<_>>()
    }))
}

/// Fill one AcroForm field in place (shared CLI/MCP route — print-free).
///
/// Default output: `<stem>.filled.pdf` beside the source.  On refusal the
/// returned [`FillRefusal`] carries both the structured envelope (codes) and
/// the message; callers decide how to surface it.
#[allow(clippy::too_many_arguments)]
pub fn fill_form_field(
    path: &str,
    selector: &adapters_pdf::form_fill::FieldSelector,
    value: &str,
    output: Option<&str>,
    dry_run: bool,
    force: bool,
) -> std::result::Result<serde_json::Value, FillRefusal> {
    let bytes = match read_document_bytes(path) {
        Ok(b) => b,
        Err(e) => {
            let message = format!("failed to read {}: {}", path, e);
            return Err(FillRefusal {
                envelope: refusal_envelope(path, selector, &message, &[]),
                message,
            });
        }
    };

    let result = match adapters_pdf::form_fill::fill_route(&bytes, selector, value, dry_run, force)
    {
        Ok(r) => r,
        Err(adapters_pdf::form_fill::FormFillError::Refused(diags)) => {
            let codes: Vec<String> = diags
                .iter()
                .map(|d| format!("[{}] {}", d.code, d.message))
                .collect();
            let message = format!("form fill refused: {}", codes.join("; "));
            return Err(FillRefusal {
                envelope: refusal_envelope(path, selector, &message, &diags),
                message,
            });
        }
        Err(adapters_pdf::form_fill::FormFillError::Plain(m)) => {
            let message = format!("form fill not applied: {}", m);
            return Err(FillRefusal {
                envelope: refusal_envelope(path, selector, &message, &[]),
                message,
            });
        }
    };

    // Output path: explicit --output, else <stem>.filled.pdf beside source.
    let out_path: String = match output {
        Some(o) => o.to_string(),
        None => {
            let p = std::path::Path::new(path);
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
            let parent = p
                .parent()
                .filter(|s| !s.as_os_str().is_empty())
                .map(|s| s.to_path_buf())
                .unwrap_or_else(|| std::path::PathBuf::from("."));
            parent
                .join(format!("{}.filled.pdf", stem))
                .to_string_lossy()
                .into_owned()
        }
    };

    let mut wrote = false;
    if let Some(out_bytes) = &result.output {
        std::fs::write(&out_path, out_bytes).map_err(|e| {
            let message = format!("failed to write {}: {}", out_path, e);
            FillRefusal {
                envelope: refusal_envelope(path, selector, &message, &[]),
                message,
            }
        })?;
        wrote = true;
    }

    Ok(json!({
        "tool": "fill_form_field",
        "path": path,
        "output_path": if wrote { json!(out_path) } else { json!(null) },
        "accepted": result.accepted,
        "field": result.field,
        "dry_run": dry_run,
        "force": force,
        "byte_diff": {
            "original_size": result.original_size,
            "output_size": result.output_size,
            "byte_delta": result.output_size as i64 - result.original_size as i64
        },
        "signature_count": result.signature_count,
        "diagnostics": result.diagnostics.iter().map(|d| {
            json!({
                "code": d.code,
                "severity": format!("{:?}", d.severity),
                "message": d.message
            })
        }).collect::<Vec<_>>()
    }))
}

/// Structured refusal envelope (no diagnostic codes for Plain state facts).
fn refusal_envelope(
    path: &str,
    selector: &adapters_pdf::form_fill::FieldSelector,
    message: &str,
    diags: &[gp_core::diagnostics::Diagnostic],
) -> serde_json::Value {
    json!({
        "tool": "fill_form_field",
        "path": path,
        "selector": match selector {
            adapters_pdf::form_fill::FieldSelector::Name(n) => json!({ "name": n }),
            adapters_pdf::form_fill::FieldSelector::ObjNum(num) => json!({ "obj_num": num }),
        },
        "accepted": false,
        "message": message,
        "diagnostics": diags.iter().map(|d| {
            json!({
                "code": d.code,
                "severity": format!("{:?}", d.severity),
                "message": d.message
            })
        }).collect::<Vec<_>>()
    })
}

// Re-export for use in main.rs
use anyhow::Context;
use sha2::Digest;
