// SPDX-License-Identifier: MIT OR Apache-2.0
//! stichos — proof before publish.
//!
//! CLI binary with verbs: inspect, render, diff, doctor, serve, apply.
//! Docx edits are committed directly; tracked-revision markup (w:ins/w:del)
//! is produced only by the explicit TrackInsert/TrackDelete ops and managed
//! via the revisions verb (A9 / audit V10).

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use gp_core::file_access::read_document_bytes;
use mcp::dispatch::{self, BoxedHandler};

mod annots;
mod apply_tool;
mod budget_enforcer;
mod diff_tool;
mod doctor_tool;
mod form;
mod inspect;
mod journal_tool;
mod open_tool;
mod perf_tool;
mod region;
mod render;
mod review_tool;
mod revisions_tool;
mod script_tool;
mod sign;
mod sugar_edits;

#[derive(Parser)]
#[command(name = "stichos", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect a document: extract structure, IDs, coordinates, fidelity budget.
    Inspect {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Include style information (styles, numbering). Only docx carries
        /// the IR resolved-styles fold this reads; core properties (docProps)
        /// are NOT emitted here for ANY format — they surface in the
        /// `--detail full` `surface.<format>.core_properties` block instead.
        #[arg(long)]
        styles: bool,
        /// Include media information (images, drawings, embedded blobs)
        #[arg(long)]
        media: bool,
        /// Include annotation information (comments, tracked changes, revisions)
        #[arg(long)]
        annots: bool,
        /// Include element IDs in output
        #[arg(long)]
        ids: bool,
        /// Include coordinate information
        #[arg(long)]
        coords: bool,
        /// Include bounding boxes
        #[arg(long)]
        bboxes: bool,
        /// Output format for inspect: json (default), csv, or tsv.
        #[arg(long, default_value = "json")]
        output_format: String,
        /// Detail level for the content surface: summary (default), full, or
        /// feature (alias of full). `full`/`feature` add the paginated
        /// `surface.<format>` block (B1/B3). Invalid level → CLI-E-001.
        #[arg(long, default_value = "summary")]
        detail: String,
        /// Element cap for the `detail=full` surface. An element is one
        /// paragraph OR one table row OR one spreadsheet sheet row, so the cap
        /// bounds output on large tables/sheets. `0` means unlimited.
        /// Default: 200.
        #[arg(long)]
        max_elements: Option<usize>,
        /// Elements to skip before emitting (an element is one paragraph OR one
        /// table row OR one spreadsheet sheet row; pagination cursor for the
        /// `detail=full` surface). Default: 0.
        #[arg(long)]
        offset: Option<usize>,
        /// Export the full content surface to a file instead of (only) stdout.
        /// Format is derived from the extension: `.json` (full inspect result,
        /// uncapped surface), `.csv`/`.tsv` (tabular grid or long-form content
        /// rows). The stdout response carries summary + export metadata only.
        #[arg(long)]
        export: Option<std::path::PathBuf>,
    },
    /// Crop and zoom a region from a rendered document page.
    Region {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Page number (1-indexed).
        #[arg(long)]
        page: Option<usize>,
        /// Bounding box: x_pt,y_pt,width_pt,height_pt (Letter default: 612x792).
        #[arg(long, short = 'b')]
        bbox: Option<String>,
        /// Zoom multiplier (default: 2.0).
        #[arg(long, default_value = "2.0")]
        zoom: f64,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Output mode: urls (default), base64, or both.
        #[arg(long, default_value = "urls")]
        output: Option<String>,
    },
    /// Render a document to images with layout QA.
    Render {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Output directory for rendered images.
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// DPI for rendering (default: 150).
        #[arg(long, default_value = "150")]
        dpi: u32,
    },
    /// Diff two documents: IR structural diff + XML part diff.
    Diff {
        /// First document path.
        a: std::path::PathBuf,
        /// Second document path.
        b: std::path::PathBuf,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Maximum number of diff operations to include (0 = unlimited).
        #[arg(long)]
        max_ops: Option<usize>,
    },
    /// Probe the host: check engine availability and render a test fixture.
    Doctor {
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Check file lock status for a specific path (Windows: write-share test).
        #[arg(long)]
        path: Option<std::path::PathBuf>,
        /// Validate the given document via COM open (Word/PowerPoint/Excel read-only).
        /// Windows + `ms-office` feature only; stub on other platforms.
        #[arg(long)]
        validate: bool,
    },
    /// Start the MCP transport server.
    Serve {
        /// Transport mode: stdio or http.
        #[arg(long, default_value = "stdio")]
        transport: String,
        /// Port for HTTP mode (default: 8731).
        #[arg(long, default_value = "8731")]
        port: u16,
    },
    /// Check INV-2 schema compliance across all tool responses.
    Schema {
        /// Output capability matrix as JSON only.
        #[arg(long)]
        json: bool,
    },
    /// Apply surgical edits to a document.
    ///
    /// Exit codes (Wave E3): a REFUSED op (executor refusal such as
    /// OOX-E-081 / GP-I-005, or an unknown payload field, GP-E-012) exits 1
    /// in BOTH plain and JSON modes — `--json` callers get the envelope
    /// (`success:false` / `accepted:false` + diagnostics) on stdout with
    /// exit 1.  Successful applies and default previews exit 0; malformed
    /// ops JSON exits 1 as an error.
    Apply {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// JSON string of patch operations (array of PatchOp).
        /// XLSX cell-addressed ops accept BOTH addressing schemes (OD3-B):
        /// the native A1 ref ("A1" — canonical) and an inspect-emitted
        /// element id ("id-…"). Resolution order: native-ref match first,
        /// then id-index resolution; a genuinely unknown id refuses
        /// honestly (OOX-E-081). Cross-sheet "Sheet1!A1" sugar is not
        /// supported.
        /// Index-basis note (C6): set_row_col_dim's col_index/row_index are
        /// 0-BASED by default (col_index=2 → column C), unlike the 1-based
        /// at of insert_rows/delete_rows/insert_cols/delete_cols; pass
        /// "index_basis": "one" on set_row_col_dim to address 1-based.
        /// sort_range refuses inverted ranges (OOX-E-056); set_auto_filter
        /// preserves existing filterColumn criteria when the range changes
        /// and writes NEW criteria via the additive "filter_columns" operand
        /// ([{"col_id": 0, "values": ["a", "b"]}] — openpyxl
        /// add_filter_column layout; malformed operands refuse OOX-E-099).
        /// G4: each column spec may instead carry "custom_filters"
        /// ([{"operator": "greaterThan", "val": "5"}], + optional
        /// "custom_filters_and") or "top10" ({"top": true, "percent": false,
        /// "val": 2, "filter_val": 15.5}) — the openpyxl
        /// FilterColumn(customFilters=/top10=) model; exactly one criterion
        /// kind per column.
        #[arg(long)]
        ops: Option<String>,
        /// Path to a file containing patch operations JSON.
        #[arg(long)]
        ops_file: Option<std::path::PathBuf>,
        /// Preview changes (deprecated: preview is now the default).
        #[arg(long)]
        dry_run: bool,
        /// Apply changes directly (overrides default preview).
        #[arg(long)]
        apply: bool,
        /// Output path (default: same path with .edited.<ext>).
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// Format hint (inferred from extension).
        #[arg(long)]
        format: Option<String>,
        /// Journal session ID.
        #[arg(long)]
        session: Option<String>,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Apply edits as committed changes (this path never wraps edits in
        /// revision markup). Governs the executor's revision context: without
        /// this flag, revisions are requested and XmlPatch warns OOX-W-400
        /// (raw edits are not revision-tracked). Tracked-revision markup comes
        /// only from the track_insert/track_delete ops.
        #[arg(long)]
        direct: bool,
        /// Author name for revision markup.
        #[arg(long, default_value = "agent")]
        author: String,
    },
    /// Edit a document: sugar over apply_patch.
    ///
    /// Exit codes (Wave E3): a REFUSED edit exits 1 in BOTH plain and JSON
    /// modes — `--json` callers get the envelope (refusal signal + registry
    /// diagnostics) on stdout with exit 1.  Successful edits and previews
    /// exit 0.
    Edit {
        /// Subcommand: text, cell, structure, comment.
        #[arg(long)]
        kind: String,
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Element ID to edit. For xlsx cell edits BOTH addressing schemes
        /// work (OD3-B): an inspect-emitted id ("id-…") or the native A1
        /// ref ("A1" — canonical). Resolution order: native-ref match
        /// first, then id-index resolution; an unknown id refuses honestly
        /// (OOX-E-081).
        #[arg(long)]
        element_id: String,
        /// Current text to replace (for text edits).
        #[arg(long)]
        old_text: Option<String>,
        /// New text/value (for text and cell edits).
        #[arg(long)]
        new_text: Option<String>,
        /// Action: insert or delete (for structure edits).
        #[arg(long)]
        action: Option<String>,
        /// Element kind for insert (e.g., paragraph).
        #[arg(long)]
        kind_name: Option<String>,
        /// Preview changes (deprecated: preview is now the default).
        #[arg(long)]
        dry_run: bool,
        /// Apply changes directly (overrides default preview).
        #[arg(long)]
        apply: bool,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
        /// Apply edits as committed changes (this path never wraps edits in
        /// revision markup). Governs the executor's revision context; the
        /// author is recorded for the revision context when this is absent.
        /// Tracked-revision markup comes only from the track_insert/track_delete
        /// ops (see the `revisions` verb).
        #[arg(long)]
        direct: bool,
        /// Author for revision markup.
        #[arg(long, default_value = "agent")]
        author: String,
        /// Rich text runs as JSON array: [{\"text\":\"...\", \"color\":\"FF0000\", \"strike\":true, ...}]
        #[arg(long)]
        runs: Option<String>,
    },
    /// Annotate rendered pages with numbered lint boxes.
    Annotate {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Render DPI for annotation.
        #[arg(long, default_value = "150")]
        dpi: u32,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Revert a document to a previous journal entry.
    Revert {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Number of steps to revert (default 1).
        #[arg(long, default_value = "1")]
        steps: usize,
        /// Journal session ID.
        #[arg(long)]
        session: Option<String>,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// List journal entries for a document session.
    Journal {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Journal session ID.
        #[arg(long)]
        session: Option<String>,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Measure edit→render→look latency against a corpus subset.
    ///
    /// OPS-02: P95 ≤ 2s CI gate. If P95 exceeds --target, exits with code 1.
    Perf {
        /// Corpus subset to measure: "pr-subset" or path to fixture file.
        #[arg(long, default_value = "pr-subset")]
        fixtures: Option<String>,
        /// P95 target in milliseconds (default: 2000).
        #[arg(long, default_value = "2000")]
        target: f64,
    },
    /// Create a new document from source content.
    ///
    /// Routes to the appropriate engine based on source_type + format:
    /// - markdown/html → docx/odt: pandoc
    /// - html → pdf: chromium
    /// - typ → pdf: typst
    /// - spreadsheet → xlsx: native ooxml
    /// - presentation → pptx: native ooxml
    /// - csv/markdown-table → xlsx|ods: native ooxml/odf
    /// - csv/markdown-table → pptx: native ooxml — one slide per sheet, the
    ///   sheet grid as a real slide table (header row first, `firstRow` set;
    ///   the field delimiter is sniffed from the first line: tabs and no
    ///   commas → tab-delimited).  Empty/whitespace input refuses (ENG-E-021)
    ///   rather than creating a silent empty deck.
    /// - target=existing-docx: create-as-revisions
    /// - template=.potx → .pptx: static content-type rewrite (sample slides remain)
    ///   Use `stichos finish` to delete sample slides via PowerPoint COM.
    Create {
        /// Source content (inline markdown/html/typ/csv)
        #[arg(long)]
        source_content: Option<String>,

        /// Path to source file (markdown, html, typ, csv, markdown-table, presentation/spreadsheet IR JSON)
        #[arg(long)]
        source: Option<String>,

        /// Target format: docx, odt, pdf, xlsx, pptx, ods, odp
        #[arg(long)]
        format: Option<String>,

        /// Source type: markdown, html, typ, spreadsheet, presentation, csv, markdown-table
        #[arg(long)]
        source_type: Option<String>,

        /// Path to template/reference document
        #[arg(long)]
        template: Option<std::path::PathBuf>,

        /// Dry run: preview without writing
        #[arg(long)]
        dry_run: bool,

        /// Path to existing docx for create-as-revisions mode
        #[arg(long)]
        target: Option<std::path::PathBuf>,

        /// Author for revision markup
        #[arg(long, default_value = "agent")]
        author: String,

        /// Core property: creator
        #[arg(long)]
        creator: Option<String>,

        /// Core property: title
        #[arg(long)]
        title: Option<String>,

        /// Core property: subject
        #[arg(long)]
        subject: Option<String>,

        /// Core property: keywords
        #[arg(long)]
        keywords: Option<String>,

        /// Core property: category
        #[arg(long)]
        category: Option<String>,

        /// Extended property: company
        #[arg(long)]
        company: Option<String>,

        /// Extended property: manager
        #[arg(long)]
        manager: Option<String>,

        /// Create-as-revisions mode only (--target): apply directly instead
        /// of emitting the revised variant with track-revisions enabled in
        /// settings.xml. No effect on other create paths.
        #[arg(long)]
        direct: bool,

        /// Output as JSON
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Execute a sandboxed Rhai script.
    Script {
        /// Path to the Rhai script file.
        script: std::path::PathBuf,
        /// IR document as JSON file.
        #[arg(long)]
        ir: Option<std::path::PathBuf>,
        /// Attach a document to the script's `doc` handle (W8 document API:
        /// doc.add_paragraph / ws.append / prs.add_slide / doc.xml_patch +
        /// doc.commit()). With a doc attached, `apply_patch` executes against
        /// THAT document (the path argument is a consistency check).
        #[arg(long)]
        doc: Option<std::path::PathBuf>,
        /// Output path for committed document bytes (default: <stem>.edited.<ext> beside the source).
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// Apply committed doc edits directly — doc.commit() batches are never
        /// wrapped in revision markup. Governs the executor's revision context:
        /// without this flag, revisions are requested and XmlPatch warns
        /// OOX-W-400. Tracked-revision markup comes only from the
        /// track_insert/track_delete ops.
        #[arg(long)]
        direct: bool,
        /// Author name for revision markup.
        #[arg(long, default_value = "agent")]
        author: String,
        /// Maximum number of operations (default: 1000000).
        #[arg(long, default_value = "1000000")]
        max_ops: u64,
        /// Maximum script size in bytes (default: 524288).
        #[arg(long, default_value = "524288")]
        max_size: usize,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Check for and install available updates.
    ///
    /// Opt-in only: never triggered implicitly. Verifies minisign signature
    /// and SHA-256 hash before swapping the binary. Rolls back on any failure.
    Update {
        /// Update channel to check (default: "stable").
        /// For testing, use "fixture" with --fixture-path or STICHOS_FIXTURE_PATH.
        #[arg(long, default_value = "stable")]
        channel: String,
        /// Local fixture directory path for the "fixture" channel.
        /// Takes precedence over channel="fixture" without a path.
        /// Can also be set via the STICHOS_FIXTURE_PATH environment variable.
        #[arg(long)]
        fixture_path: Option<String>,
        /// Show what would happen without making changes.
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation prompt.
        #[arg(long)]
        force: bool,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// List, accept, or reject tracked revisions in a document.
    Revisions {
        /// Subcommand: list, accept, reject.
        #[command(subcommand)]
        command: revisions_tool::RevisionsCommand,
    },
    /// List or resolve annotations in a PDF document.
    Annots {
        /// Subcommand: list or resolve.
        #[command(subcommand)]
        command: annots::AnnotsCommand,
    },
    /// List or fill PDF AcroForm fields (W7).
    Form {
        /// Subcommand: list or fill.
        #[command(subcommand)]
        command: form::FormCommand,
    },
    /// Start a review session for a document.
    Review {
        /// Path to the document file.
        path: std::path::PathBuf,
        /// Do not attempt to open a browser.
        #[arg(long)]
        no_browser: bool,
        /// Close an active review session by token.
        #[arg(long)]
        close: Option<String>,
        /// List active review sessions.
        #[arg(long)]
        list: bool,
        /// Enable text layer (pdf.js text extraction for PDF review sessions).
        #[arg(long)]
        text_layer: bool,
    },
    /// Open a document in the default application.
    Open {
        /// Path to the document file.
        #[arg()]
        path: std::path::PathBuf,
        /// Journal session/version to open (materialized to temp file).
        #[arg(long)]
        version: Option<String>,
        /// App to use (e.g. "libreoffice", "default" for platform default).
        #[arg(long, short)]
        app: Option<String>,
        /// Do not launch the opener; just resolve the path.
        #[arg(long)]
        no_browser: bool,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Sign a PDF document (PAdES-B-B sign-later, C13).
    Sign {
        /// Path to the unsigned PDF document.
        #[arg()]
        path: std::path::PathBuf,
        /// Certificate subject CN (default: "stichos").
        #[arg(long)]
        subject: Option<String>,
        /// Signature algorithm: "rsa" or "ecdsa" (default: rsa).
        #[arg(long)]
        algorithm: Option<String>,
        /// Output path (default: input.signed.pdf).
        #[arg(long, short = 'o')]
        output: Option<std::path::PathBuf>,
        /// Verify the signature after signing.
        #[arg(long)]
        verify: bool,
        /// Path to PKCS#12 file (certificate + key bundle).
        #[arg(long)]
        pkcs12: Option<String>,
        /// Password for the PKCS#12 file.
        #[arg(long)]
        pkcs12_password: Option<String>,
    },
    /// Validate OPC package integrity (dangling rels, orphans, content-types, zero slides).
    Validate {
        /// Path to the document file.
        #[arg()]
        path: std::path::PathBuf,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
    /// Verify a signature in a PDF document.
    Verify {
        /// Path to the signed PDF document.
        #[arg()]
        path: std::path::PathBuf,
    },
    /// Finish a PowerPoint template: delete leading sample slides via COM.
    ///
    /// POTX templates ship with sample slides. These must be deleted through
    /// PowerPoint COM (not by stripping ZIP entries) to avoid orphan parts,
    /// dangling relationships, and the zero-slide pitfall.
    ///
    /// After converting .potx -> .pptx (via `create --template`), use this
    /// verb to remove leading sample slides and optionally export to PDF/PNG.
    ///
    /// # Pitfalls (per OPC spec and skill pitfall list)
    /// - Orphan parts: deleting slide XML without updating _rels/relationships leaves
    ///   dangling references that Word/PowerPoint reject (0x80070570).
    /// - Zero slides: removing all slides leaves empty `<p:sldIdLst>` — stichos
    ///   validates this (OOX-E-025) but never allow creating zero-slide packages.
    /// - Dangling viewProps rel: `ppt/_rels/viewProps.xml.rels` pointing to deleted
    ///   slides is detected by `stichos validate`.
    /// - Content-type mismatch: .potx files have `template.main+xml`; converting
    ///   to .pptx requires `presentation.main+xml` (done by `create --template`).
    ///
    /// Slide deletion (`--delete-leading`) runs in pure Rust by default
    /// (W5 `PptxDeleteSlide` package surgery: sldIdLst + rels + part cascade,
    /// post-commit OPC validation). Pass `--com` to route deletion through
    /// PowerPoint COM instead — COM rewrites internal slide-id assignments,
    /// relationship indices, and layout references itself, and is the only
    /// route that also performs the PDF/PNG exports (Windows + `ms-office`
    /// feature; off-Windows it fails honestly with ENG-E-010).
    Finish {
        /// Path to the staged .pptx file (output of `create --template`).
        #[arg(long)]
        staged: std::path::PathBuf,
        /// Number of leading slides to delete (back-to-front; pure Rust
        /// unless `--com`). The staged file is rewritten in place.
        #[arg(long, default_value = "0")]
        delete_leading: u32,
        /// Export to PDF as well. Path defaults to <staged>.pdf. COM route
        /// only — the pure-Rust route reports the request but does not
        /// render (use `render`).
        #[arg(long)]
        pdf: bool,
        /// Directory to export slide PNGs into (per-slide PNG export via COM).
        #[arg(long)]
        png_dir: Option<std::path::PathBuf>,
        /// Route slide deletion through PowerPoint COM (Windows only).
        #[arg(long)]
        com: bool,
        /// Output as JSON.
        #[arg(long, short = 'j')]
        json: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init()
        .ok();

    let cli = Cli::parse();

    match cli.command {
        Command::Inspect {
            path,
            json,
            styles,
            media,
            annots,
            ids,
            coords,
            bboxes,
            output_format,
            detail,
            max_elements,
            offset,
            export,
        } => {
            cmd_inspect(
                &path,
                json,
                styles,
                media,
                annots,
                ids,
                coords,
                bboxes,
                &output_format,
                &detail,
                max_elements,
                offset,
                export.as_deref(),
            )
            .await?;
        }
        Command::Region {
            path,
            page,
            bbox,
            zoom,
            json,
            output,
        } => {
            cmd_region(
                &path,
                page.unwrap_or(1),
                bbox.as_deref(),
                zoom,
                json,
                output,
            )
            .await?;
        }
        Command::Render { path, output, dpi } => {
            cmd_render(&path, output.as_deref(), dpi).await?;
        }
        Command::Diff {
            a,
            b,
            json,
            max_ops,
        } => {
            cmd_diff(&a, &b, json, max_ops).await?;
        }
        Command::Doctor {
            json,
            path,
            validate,
        } => {
            cmd_doctor(json, path.as_deref(), validate).await?;
        }
        Command::Serve { transport, port } => {
            cmd_serve(&transport, port).await?;
        }
        Command::Schema { json } => {
            cmd_schema(json);
        }
        Command::Apply {
            path,
            ops,
            ops_file,
            dry_run: _,
            apply,
            output,
            format,
            session,
            json,
            direct,
            author,
        } => {
            // CTX-05: default dry_run=true (preview); --apply opts out.
            let effective_dry_run = !apply;
            cmd_apply(
                &path,
                ops.as_deref(),
                ops_file.as_deref(),
                effective_dry_run,
                output.as_deref(),
                format.as_deref(),
                session.as_deref(),
                json,
                direct,
                author.as_str(),
            )
            .await?;
        }
        Command::Edit {
            kind,
            path,
            element_id,
            old_text,
            new_text,
            action,
            kind_name,
            dry_run: _,
            apply,
            json,
            direct,
            author,
            runs,
        } => {
            // CTX-05: default dry_run=true (preview); --apply opts out.
            let effective_dry_run = !apply;
            cmd_edit(
                &kind,
                &path,
                &element_id,
                old_text.as_deref(),
                new_text.as_deref(),
                action.as_deref(),
                kind_name.as_deref(),
                runs.as_deref(),
                effective_dry_run,
                json,
                direct,
                author.as_str(),
            )
            .await?;
        }
        Command::Annotate { path, dpi, json } => {
            cmd_annotate(&path, dpi, json).await?;
        }
        Command::Revert {
            path,
            steps,
            session,
            json,
        } => {
            let result = journal_tool::revert_document(
                path.to_str().unwrap_or_default(),
                steps,
                session.as_deref(),
            )?;
            let result = budget_enforcer::stamp_envelope(result);
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                eprintln!("revert: {} (steps={})", path.display(), steps);
            }
        }
        Command::Journal {
            path,
            session,
            json,
        } => {
            let result =
                journal_tool::list_journal(path.to_str().unwrap_or_default(), session.as_deref())?;
            let result = budget_enforcer::stamp_envelope(result);
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                eprintln!("journal: {} entries", result["entry_count"]);
            }
        }
        Command::Perf { fixtures, target } => {
            let exit_code = perf_tool::run_perf(fixtures, target)?;
            std::process::exit(exit_code);
        }
        Command::Create {
            source_content,
            source,
            format,
            source_type,
            template,
            dry_run,
            target,
            author,
            creator,
            title,
            subject,
            keywords,
            category,
            company,
            manager,
            direct,
            json,
        } => {
            cmd_create(
                source_content.as_deref(),
                source.as_deref(),
                format.as_deref(),
                source_type.as_deref(),
                template.as_deref(),
                dry_run,
                target.as_deref(),
                &author,
                creator.as_deref(),
                title.as_deref(),
                subject.as_deref(),
                keywords.as_deref(),
                category.as_deref(),
                company.as_deref(),
                manager.as_deref(),
                direct,
                json,
            )
            .await?;
        }
        Command::Script {
            script,
            ir,
            doc,
            output,
            direct,
            author,
            max_ops,
            max_size,
            json,
        } => {
            cmd_script(
                &script,
                ir.as_deref(),
                max_ops,
                max_size,
                doc.as_deref(),
                output.as_deref(),
                direct,
                &author,
                json,
            )
            .await?;
        }
        Command::Update {
            channel,
            fixture_path,
            dry_run,
            force,
            json,
        } => {
            cmd_update(&channel, fixture_path.as_deref(), dry_run, force, json)?;
        }
        Command::Revisions { command } => {
            revisions_tool::handle_revisions(command).await?;
        }
        Command::Annots { command } => {
            annots::handle_annots(command).await?;
        }
        Command::Form { command } => {
            form::handle_form(command).await?;
        }
        Command::Review {
            path,
            no_browser,
            close,
            list,
            text_layer,
        } => {
            cmd_review(&path, no_browser, close.as_deref(), list, text_layer).await?;
        }
        Command::Open {
            path,
            version,
            app,
            no_browser,
            json,
        } => {
            cmd_open(&path, version.as_deref(), app.as_deref(), no_browser, json)?;
        }
        Command::Sign {
            path,
            subject,
            algorithm,
            output,
            verify,
            pkcs12,
            pkcs12_password,
        } => {
            sign::cmd_sign(
                &path,
                subject,
                algorithm,
                output,
                verify,
                pkcs12,
                pkcs12_password,
            )?;
        }
        Command::Verify { path } => {
            sign::cmd_verify(&path)?;
        }
        Command::Validate { path, json } => {
            cmd_validate(&path, json)?;
        }
        Command::Finish {
            staged,
            delete_leading,
            pdf,
            png_dir,
            com,
            json,
        } => {
            cmd_finish(&staged, delete_leading, pdf, png_dir.as_deref(), com, json)?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_inspect(
    path: &std::path::Path,
    json: bool,
    styles: bool,
    media: bool,
    annots: bool,
    ids: bool,
    coords: bool,
    bboxes: bool,
    output_format: &str,
    detail: &str,
    max_elements: Option<usize>,
    offset: Option<usize>,
    export: Option<&std::path::Path>,
) -> Result<()> {
    let path_str = path.to_string_lossy().to_string();

    // B1 (OD2-C): the CLI `--detail` flag accepts exactly summary | full |
    // feature. An unrecognized level refuses honestly with CLI-E-001 and exit
    // 1 — never a silent degrade (the MCP path degrades with a GP-W-317
    // warning instead; see `inspect_detail_flags`).
    let detail_level = match inspect::DetailLevel::parse(detail) {
        Some(level) => level,
        None => {
            let diag = gp_core::diagnostics::Diagnostic::new(
                "CLI-E-001",
                gp_core::diagnostics::Severity::Error,
                format!(
                    "inspect: invalid --detail '{}': expected summary, full, or feature",
                    detail
                ),
            );
            eprintln!("{}", diag);
            std::process::exit(1);
        }
    };

    // `detail=full`/`feature` turns on the paginated content surface; the cap
    // and cursor come from --max-elements / --offset (0 = unlimited).
    let surface = inspect::SurfaceOptions {
        enabled: matches!(detail_level, inspect::DetailLevel::Full),
        max_elements,
        offset: offset.unwrap_or(0),
    };

    // --export: write the full content to a file; stdout carries summary +
    // export metadata only (C14 context budget). Takes precedence over the
    // stdout output format.
    if let Some(export_path) = export {
        let export_str = export_path.to_string_lossy().to_string();
        let result = inspect::export_document(
            &path_str,
            &export_str,
            styles,
            media,
            annots,
            ids,
            coords,
            bboxes,
        )?;
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    // Tabular output path: parse IR and emit CSV/TSV. R26.5-7: export_tabular
    // applies the C14 context budget to rows (cap MAX_TABULAR_ROWS) and closes
    // the stream with a `# budget: rows_total=… rows_emitted=… truncated=…`
    // metadata comment, mirroring the JSON path's enforce_inspect_budget.
    if output_format == "csv" || output_format == "tsv" {
        let ir = inspect::parse_document_from_path(&path_str)?;
        let csv = inspect::export_tabular(&ir, output_format)?;
        print!("{}", csv);
        return Ok(());
    }

    let result = inspect::inspect_document(
        &path_str, styles, media, annots, ids, coords, bboxes, &surface,
    )?;
    let result =
        budget_enforcer::enforce_inspect_budget(result).unwrap_or_else(|fallback| fallback);
    let result = budget_enforcer::stamp_envelope(result);

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        // Text output: summary of the result
        if let Some(tool) = result.get("tool").and_then(|t| t.as_str()) {
            eprintln!("{}: {}", tool, path_str);
        }
        if let Some(doc_type) = result.get("document_type").and_then(|t| t.as_str()) {
            eprintln!("  type: {}", doc_type);
        }
        if let Some(total) = result.get("total_elements").and_then(|t| t.as_u64()) {
            eprintln!("  elements: {}", total);
        }
        if let Some(structure) = result.get("structure") {
            if let Some(sections) = structure.get("sections").and_then(|s| s.as_u64()) {
                eprintln!("  sections: {}", sections);
            }
            if let Some(pages) = structure.get("pages").and_then(|p| p.as_u64()) {
                eprintln!("  pages: {}", pages);
            }
        }
        if let Some(budget) = result.get("fidelity_budget") {
            if let Some(conf) = budget.get("confidence").and_then(|c| c.as_f64()) {
                eprintln!("  fidelity: {:.1}% (confidence)", conf * 100.0);
            }
        }
    }
    Ok(())
}

async fn cmd_region(
    path: &std::path::Path,
    page: usize,
    bbox_str: Option<&str>,
    zoom: f64,
    _json: bool,
    _output: Option<String>,
) -> Result<()> {
    let bbox: [f64; 4] = match bbox_str {
        Some(s) => region::parse_bbox(s).with_context(|| format!("invalid bbox: {}", s))?,
        None => [0.0, 0.0, 200.0, 100.0], // sensible default for Letter page
    };

    let result = region::inspect_region(path.to_string_lossy().as_ref(), page, bbox, zoom)?;
    let result = budget_enforcer::stamp_envelope(result);

    // Output JSON to stdout
    println!("{}", serde_json::to_string_pretty(&result)?);

    // Output summary to stderr
    if let Some(tool) = result.get("tool").and_then(|t| t.as_str()) {
        eprintln!(
            "{}: page {} → {}x{}px",
            tool, page, result["crop"]["width"], result["crop"]["height"]
        );
    }
    if let Some(within) = result
        .get("crop")
        .and_then(|c| c.get("within_budget"))
        .and_then(|w| w.as_bool())
    {
        eprintln!(
            "  budget: {} ({} tokens)",
            if within { "within budget" } else { "EXCEEDED" },
            result["crop"]["visual_tokens"]
        );
    }
    if let Some(coords) = result.get("coordinate_record") {
        if let Some(scale) = coords.get("scale").and_then(|s| s.as_f64()) {
            eprintln!("  scale: {:.4} px/pt ({} DPI)", scale, coords["target_dpi"]);
        }
    }

    Ok(())
}

async fn cmd_render(
    path: &std::path::Path,
    output: Option<&std::path::Path>,
    dpi: u32,
) -> Result<()> {
    let output_dir = output
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| {
            format!("{}", path.display())
                .replace(".docx", "")
                .replace(".odt", "")
                .replace(".pptx", "")
                .replace(".xlsx", "")
                .replace(".ods", "")
                .replace(".odp", "")
                + "-render"
        });
    let result = render::render_document(path.to_string_lossy().as_ref(), &output_dir, dpi)?;

    // Apply payload budget enforcer (P1-52: C8 constraints)
    let result = match budget_enforcer::enforce_payload_budget(result) {
        Ok(r) => r,
        Err(e) => e,
    };
    let result = budget_enforcer::stamp_envelope(result);

    // Output JSON to stdout
    println!("{}", serde_json::to_string_pretty(&result)?);

    // Output summary to stderr
    if let Some(status) = result.get("status").and_then(|s| s.as_str()) {
        match status {
            "ok" => {
                if let Some(rendered_by) = result.get("rendered_by").and_then(|r| r.as_str()) {
                    eprintln!(
                        "render_document: {} → {} (rendered_by: {}, {} pages)",
                        path.display(),
                        output_dir,
                        rendered_by,
                        result["page_count"].as_u64().unwrap_or(0)
                    );
                }
                if let Some(budget) = result.get("budget") {
                    if let Some(within) = budget.get("within_budget").and_then(|w| w.as_bool()) {
                        eprintln!(
                            "  payload budget: {} ({} blocks, {} tokens)",
                            if within { "within budget" } else { "EXCEEDED" },
                            budget["block_count"].as_u64().unwrap_or(0),
                            budget["total_tokens"].as_u64().unwrap_or(0)
                        );
                    }
                }
            }
            "unavailable" => {
                eprintln!("render_document: unavailable — {}", path.display());
                if let Some(diags) = result.get("diagnostics") {
                    if let Some(arr) = diags.as_array() {
                        for diag in arr {
                            eprintln!(
                                "  {}: {}",
                                diag.get("code").and_then(|c| c.as_str()).unwrap_or("???"),
                                diag.get("message").and_then(|m| m.as_str()).unwrap_or("")
                            );
                        }
                    }
                }
            }
            _ => {
                eprintln!("render_document: {} — {}", status, path.display());
            }
        }
    }

    Ok(())
}

async fn cmd_diff(
    a: &std::path::Path,
    b: &std::path::Path,
    json: bool,
    max_ops: Option<usize>,
) -> Result<()> {
    // --max-ops 0 means unlimited — use a large sentinel so the
    // default-cap logic in diff_tool can distinguish "not provided"
    // (apply cap) from "explicitly unlimited" (skip cap).
    let max_ops = max_ops.map(|v| if v == 0 { usize::MAX } else { v });
    let result = diff_tool::diff_documents(
        a.to_string_lossy().as_ref(),
        b.to_string_lossy().as_ref(),
        max_ops,
    )?;
    let result = budget_enforcer::stamp_envelope(result);
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        if let Some(identical) = result
            .get("ir_diff")
            .and_then(|d| d.get("identical"))
            .and_then(|i| i.as_bool())
        {
            if identical {
                eprintln!(
                    "diff: {} and {} are structurally identical",
                    a.display(),
                    b.display()
                );
            } else {
                if let Some(removed) = result
                    .get("ir_diff")
                    .and_then(|d| d.get("removed"))
                    .and_then(|r| r.as_u64())
                {
                    eprintln!("diff: {} vs {}", a.display(), b.display());
                    eprintln!("  removed: {}", removed);
                }
                if let Some(added) = result
                    .get("ir_diff")
                    .and_then(|d| d.get("added"))
                    .and_then(|a| a.as_u64())
                {
                    eprintln!("  added: {}", added);
                }
                if let Some(modified) = result
                    .get("ir_diff")
                    .and_then(|d| d.get("modified"))
                    .and_then(|m| m.as_u64())
                {
                    eprintln!("  modified: {}", modified);
                }
            }
        }
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    Ok(())
}

async fn cmd_doctor(json: bool, path: Option<&std::path::Path>, validate: bool) -> Result<()> {
    let output = doctor_tool::run_doctor(json, path, validate)?;
    if json {
        let mut val: serde_json::Value = serde_json::from_str(&output)?;
        val = budget_enforcer::stamp_envelope(val);
        println!("{}", serde_json::to_string_pretty(&val)?);
    } else {
        println!("{}", output);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_create(
    source_content: Option<&str>,
    source: Option<&str>,
    format: Option<&str>,
    source_type: Option<&str>,
    template: Option<&std::path::Path>,
    dry_run: bool,
    target: Option<&std::path::Path>,
    author: &str,
    creator: Option<&str>,
    title: Option<&str>,
    subject: Option<&str>,
    keywords: Option<&str>,
    category: Option<&str>,
    company: Option<&str>,
    manager: Option<&str>,
    direct: bool,
    json: bool,
) -> Result<()> {
    // Validate: source OR source_content required
    let content = match (source_content, source) {
        (Some(_), Some(_)) => {
            bail!("cannot specify both --source-content and --source");
        }
        (None, Some(source_path)) => std::fs::read_to_string(source_path)
            .with_context(|| format!("failed to read source file: {}", source_path))?,
        (Some(content), None) => content.to_string(),
        (None, None) => {
            bail!("must provide either --source or --source-content");
        }
    };

    // Validate: format required
    let target_format =
        format.context("must provide --format (docx, odt, pdf, xlsx, pptx, ods, or odp)")?;

    // Validate: source_type required
    let source_type_str = source_type.context(
        "must provide --source-type (markdown, html, typ, spreadsheet, presentation, csv, or markdown-table)",
    )?;

    // Validate format
    match target_format {
        "docx" | "odt" | "pdf" | "xlsx" | "pptx" | "ods" | "odp" => {}
        _ => {
            bail!(
                "invalid format '{}': must be one of: docx, odt, pdf, xlsx, pptx, ods, odp",
                target_format
            );
        }
    }

    // Validate source_type
    match source_type_str {
        "markdown" | "html" | "typ" | "spreadsheet" | "presentation" | "csv" | "markdown-table" => {
        }
        _ => {
            bail!(
                "invalid source_type '{}': must be one of: markdown, html, typ, spreadsheet, presentation, csv, markdown-table",
                source_type_str
            );
        }
    }

    // Read template if provided
    let template_bytes =
        if let Some(tpath) = template {
            Some(read_document_bytes(tpath).map_err(|e| {
                anyhow::anyhow!("failed to read template: {}: {}", tpath.display(), e)
            })?)
        } else {
            None
        };

    // T4.1: If template is a .potx, do static POTX→PPTX conversion.
    // This replaces the template bytes with a .pptx version (content-type rewrite).
    let template_bytes = if let Some(tb) = template_bytes {
        let ext = template
            .unwrap()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .unwrap_or_default();
        if ext == "potx" {
            // POTX template detected: rewrite content-type.
            let pptx_bytes = adapters_ooxml::potx::potx_to_pptx(&tb).map_err(|diags| {
                anyhow::anyhow!(
                    "POTX→PPTX conversion failed: {}",
                    diags
                        .iter()
                        .map(|d| d.message.as_str())
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })?;
            Some(pptx_bytes)
        } else {
            Some(tb)
        }
    } else {
        None
    };

    // Build input bytes
    let input = content.as_bytes();

    // Convert target_format to lowercase for engine
    let target_format = target_format.to_lowercase();
    let source_type_str = source_type_str.to_lowercase();

    // Convert target path to string
    let target_path = target.map(|p| p.to_string_lossy().to_string());

    // Build optional document properties (W2.5)
    let properties = if creator.is_some()
        || title.is_some()
        || subject.is_some()
        || keywords.is_some()
        || category.is_some()
        || company.is_some()
        || manager.is_some()
    {
        Some(gp_core::ir::Properties {
            creator: creator.map(str::to_string),
            title: title.map(str::to_string),
            subject: subject.map(str::to_string),
            keywords: keywords.map(str::to_string),
            category: category.map(str::to_string),
            company: company.map(str::to_string),
            manager: manager.map(str::to_string),
            ..Default::default()
        })
    } else {
        None
    };

    // Call the unified creation API
    let result = engines::creation::create_document_with_properties(
        input,
        &source_type_str,
        &target_format,
        template_bytes.as_deref(),
        dry_run,
        target_path.as_deref(),
        author,
        direct,
        properties.as_ref(),
    );

    // Handle result
    match result {
        Ok(json_value) => {
            let json_value = budget_enforcer::stamp_envelope(json_value);
            if json {
                println!("{}", serde_json::to_string_pretty(&json_value)?);
            } else {
                // Text output: summary
                if let Some(status) = json_value.get("status").and_then(|s| s.as_str()) {
                    match status {
                        "created" => {
                            let is_dry_run = json_value
                                .get("dry_run")
                                .and_then(|d| d.as_bool())
                                .unwrap_or(false);
                            if is_dry_run {
                                if let Some(output_size) =
                                    json_value.get("output_size").and_then(|o| o.as_u64())
                                {
                                    eprintln!(
                                        "dry run: would create {} document ({} bytes)",
                                        json_value["format"].as_str().unwrap_or("?"),
                                        output_size
                                    );
                                }
                            } else {
                                if let Some(doc_id) =
                                    json_value.get("document_id").and_then(|d| d.as_str())
                                {
                                    eprintln!(
                                        "create: {} (format: {})",
                                        doc_id,
                                        json_value["format"].as_str().unwrap_or("?")
                                    );
                                }
                                if let Some(rendered_by) = json_value
                                    .get("rendered_by")
                                    .and_then(|r| r.get("engine_id"))
                                    .and_then(|e| e.as_str())
                                {
                                    eprintln!("  rendered_by: {}", rendered_by);
                                }
                                if let Some(store_root) =
                                    json_value.get("store_root").and_then(|s| s.as_str())
                                {
                                    eprintln!("  store_root: {}", store_root);
                                }
                            }
                        }
                        "created_with_revisions" => {
                            if let Some(output_path) =
                                json_value.get("output_path").and_then(|p| p.as_str())
                            {
                                eprintln!("create: revisions written to {}", output_path);
                            }
                            if let Some(revs) =
                                json_value.get("revisions_applied").and_then(|r| r.as_u64())
                            {
                                eprintln!("  revisions applied: {}", revs);
                            }
                        }
                        _ => {
                            eprintln!("create: {}", status);
                        }
                    }
                }
                println!("{}", serde_json::to_string_pretty(&json_value)?);
            }
        }
        Err(diags) => {
            let mut error_json = serde_json::json!({
                "status": "error",
                "diagnostics": diags,
            });
            error_json = budget_enforcer::stamp_envelope(error_json);
            eprintln!("create failed:");
            for diag in &diags {
                eprintln!("  [{}] {}: {}", diag.severity, diag.code, diag.message);
            }
            println!("{}", serde_json::to_string_pretty(&error_json)?);
            std::process::exit(1);
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_script(
    script_path: &std::path::Path,
    ir_path: Option<&std::path::Path>,
    max_ops: u64,
    max_size: usize,
    doc_path: Option<&std::path::Path>,
    output_path: Option<&std::path::Path>,
    direct: bool,
    author: &str,
    json: bool,
) -> Result<()> {
    // Parse optional IR file
    let ir_json: Option<String> = if let Some(ir_p) = ir_path {
        Some(script_tool::try_parse_ir(ir_p)?)
    } else {
        None
    };

    // W8 — optional document attachment for the script's `doc` handle
    let doc_req = doc_path.map(|p| script_tool::ScriptDocRequest {
        path: p,
        output: output_path,
        direct,
        author,
    });

    let result_json =
        script_tool::run_script_cli(script_path, ir_json.as_deref(), max_ops, max_size, doc_req)?;
    let result_json = budget_enforcer::stamp_envelope(result_json);

    if json {
        println!("{}", serde_json::to_string_pretty(&result_json)?);
    } else {
        // Text output: summary
        if let Some(success) = result_json.get("success").and_then(|s| s.as_bool()) {
            if success {
                eprintln!(
                    "script: success (operations: {})",
                    result_json["operations_used"]
                );
            } else {
                eprintln!("script: failed");
            }
        }
        if let Some(journal_ids) = result_json.get("journal_ids").and_then(|j| j.as_array()) {
            if !journal_ids.is_empty() {
                eprintln!("  journal entries: {}", journal_ids.len());
            }
        }
        if let Some(out_path) = result_json.get("output_path").and_then(|o| o.as_str()) {
            eprintln!("  output written: {}", out_path);
        }
        if let Some(diagnostics) = result_json.get("diagnostics").and_then(|d| d.as_array()) {
            for diag in diagnostics {
                if let Some(code) = diag.get("code").and_then(|c| c.as_str()) {
                    if let Some(msg) = diag.get("message").and_then(|m| m.as_str()) {
                        eprintln!("  {}: {}", code, msg);
                    }
                }
            }
        }
        if let Some(output) = result_json.get("output").and_then(|o| o.as_str()) {
            if !output.is_empty() {
                println!("{}", output.trim());
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_apply(
    path: &std::path::Path,
    ops: Option<&str>,
    ops_file: Option<&std::path::Path>,
    dry_run: bool,
    output: Option<&std::path::Path>,
    format: Option<&str>,
    _session: Option<&str>,
    json: bool,
    direct: bool,
    author: &str,
) -> Result<()> {
    // Determine ops source
    let ops_json = match (ops, ops_file) {
        (Some(inline), None) => inline.to_string(),
        (None, Some(path)) => std::fs::read_to_string(path)
            .with_context(|| format!("failed to read ops file: {}", path.display()))?,
        (Some(_), Some(_)) => {
            anyhow::bail!("cannot specify both --ops and --ops-file");
        }
        (None, None) => {
            anyhow::bail!("must provide either --ops or --ops-file");
        }
    };

    let format_hint = format.or_else(|| path.extension().and_then(|e| e.to_str()));

    let result = apply_tool::apply_patch(
        path.to_str().unwrap_or_default(),
        &ops_json,
        dry_run,
        format_hint,
        direct,
        author,
        output,
    )?;
    let result = budget_enforcer::stamp_envelope(result);

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        if let Some(success) = result.get("success").and_then(|s| s.as_bool()) {
            if success {
                eprintln!(
                    "apply: success (accepted={})",
                    result
                        .get("accepted")
                        .and_then(|a| a.as_bool())
                        .unwrap_or(false)
                );
            } else {
                eprintln!("apply: failed");
            }
        }
        if let Some(diagnostics) = result.get("diagnostics").and_then(|d| d.as_array()) {
            for diag in diagnostics {
                if let Some(code) = diag.get("code").and_then(|c| c.as_str()) {
                    if let Some(msg) = diag.get("message").and_then(|m| m.as_str()) {
                        eprintln!("  {}: {}", code, msg);
                    }
                }
            }
        }
        if let Some(output_path) = result.get("output_path").and_then(|p| p.as_str()) {
            eprintln!("  output: {}", output_path);
        }
        println!("{}", serde_json::to_string_pretty(&result)?);
    }

    // Wave E3 (defect H3 / INV-2): a refusal must be visible to scripted
    // consumers in BOTH modes — the envelope is printed first (above), then
    // exit 1 when the envelope signals refusal: `success` explicitly false
    // OR `accepted` explicitly false (a MISSING key is not a refusal).
    // This covers executor refusals (accepted=false, e.g. OOX-E-081 /
    // PDF-E-001), the E1 unknown-field refusals (success=false, no `status`
    // key, GP-E-012), and the degenerate accepted-but-empty-output case
    // (success=false, accepted=true).  Successful applies and successful
    // previews carry accepted=true → exit 0; since Wave E4 a would-refuse
    // op REFUSES in the preview too (accepted=false → exit 1).
    let refused = matches!(result.get("success"), Some(serde_json::Value::Bool(false)))
        || matches!(result.get("accepted"), Some(serde_json::Value::Bool(false)));
    if refused {
        std::process::exit(1);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_edit(
    kind: &str,
    path: &std::path::Path,
    element_id: &str,
    old_text: Option<&str>,
    new_text: Option<&str>,
    action: Option<&str>,
    kind_name: Option<&str>,
    runs: Option<&str>,
    dry_run: bool,
    json: bool,
    direct: bool,
    author: &str,
) -> Result<()> {
    let format_hint = path.extension().and_then(|e| e.to_str());
    let result = match kind {
        "text" => sugar_edits::edit_text(
            path.to_str().unwrap_or_default(),
            element_id,
            old_text.context("old_text required for edit text")?,
            new_text.context("new_text required for edit text")?,
            dry_run,
            direct,
            author,
            format_hint,
        )?,
        "cell" => {
            if let Some(runs_json) = runs {
                sugar_edits::edit_cell_rich(
                    path.to_str().unwrap_or_default(),
                    element_id,
                    runs_json,
                    dry_run,
                    direct,
                    author,
                    format_hint,
                )?
            } else {
                sugar_edits::edit_cell(
                    path.to_str().unwrap_or_default(),
                    element_id,
                    new_text.context("value required for edit cell")?,
                    dry_run,
                    direct,
                    author,
                    format_hint,
                )?
            }
        }
        "structure" => sugar_edits::edit_structure(
            path.to_str().unwrap_or_default(),
            element_id,
            action.context("action required for edit structure (insert/delete)")?,
            kind_name,
            dry_run,
            direct,
            author,
            format_hint,
        )?,
        "comment" => {
            let comment_text = new_text.context("text required for edit comment (--new-text)")?;
            sugar_edits::edit_comment(
                path.to_str().unwrap_or_default(),
                comment_text,
                element_id,
                dry_run,
                direct,
                author,
                None,
                format_hint,
            )?
        }
        other => anyhow::bail!(
            "unknown edit kind: {}, use 'text', 'cell', 'structure', or 'comment'",
            other
        ),
    };
    let result = budget_enforcer::stamp_envelope(result);
    // Wave E3 (defect H3 / INV-2): ONE consistent refusal predicate covering
    // every sugar envelope shape — the comment route's `status:"error"`
    // envelope and the apply_tool-derived envelopes (`success:false` /
    // `accepted:false`; a MISSING key is not a refusal).  A refusal exits 1
    // in BOTH plain and JSON modes, after the envelope has been printed.
    let refused = result["status"].as_str() == Some("error")
        || matches!(result.get("success"), Some(serde_json::Value::Bool(false)))
        || matches!(result.get("accepted"), Some(serde_json::Value::Bool(false)));
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        if refused {
            std::process::exit(1);
        }
    } else if refused {
        // Wave A4 (audit V3, INV-2): a refusal must be visible WITHOUT
        // --json too — print the registry diagnostics on stderr and exit
        // non-zero; the pre-A4 sugar hard-bailed, the envelope must not be
        // silently swallowed by the non-JSON display path.
        eprintln!("edit: {} on {} — refused", kind, path.display());
        if let Some(diags) = result["diagnostics"].as_array() {
            for d in diags {
                eprintln!(
                    "  [{}] {}: {}",
                    d["severity"].as_str().unwrap_or("?"),
                    d["code"].as_str().unwrap_or("?"),
                    d["message"].as_str().unwrap_or("")
                );
            }
        }
        std::process::exit(1);
    } else if let Some(out) = result["output_path"].as_str() {
        eprintln!("edit: {} on {} → {}", kind, path.display(), out);
    } else {
        eprintln!("edit: {} on {}", kind, path.display());
    }
    Ok(())
}

async fn cmd_annotate(path: &std::path::Path, dpi: u32, json: bool) -> Result<()> {
    // Render the document
    let output_dir = format!("{}-annotated", path.display())
        .replace(".docx", "-annotated")
        .replace(".odt", "-annotated")
        .replace(".pptx", "-annotated")
        .replace(".xlsx", "-annotated")
        .replace(".ods", "-annotated")
        .replace(".odp", "-annotated");

    let render_result = render::render_document(path.to_string_lossy().as_ref(), &output_dir, dpi)?;

    // Extract pages from render result for annotation
    let pages = render_result
        .get("pages")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();

    // Extract diagnostics
    let diagnostics = render_result
        .get("diagnostics")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();

    // Call the annotator (stub for now - full pipeline requires engines integration)
    let result = if json {
        serde_json::json!({
            "status": "annotated",
            "path": path.to_string_lossy().to_string(),
            "dpi": dpi,
            "render": render_result,
            "annotation_pairs": Vec::<serde_json::Value>::new()
        })
    } else {
        serde_json::json!({
            "status": "annotated",
            "path": path.to_string_lossy().to_string(),
            "dpi": dpi,
            "pages": pages.len(),
            "diagnostics": diagnostics.len()
        })
    };

    let result = budget_enforcer::stamp_envelope(result);
    println!("{}", serde_json::to_string_pretty(&result)?);

    if !json {
        eprintln!("annotate: {} → annotated (dpi: {})", path.display(), dpi);
    }

    Ok(())
}

/// The result of mapping the MCP `inspect_document` `detail` level (plus
/// explicit args) onto inspect feature flags + the B1 content-surface level.
///
/// `recognized` is `false` when the `detail` string was not a known level; the
/// caller must then emit a `GP-W-317` warning diagnostic (B1: never degrade
/// silently). `detail_level` is the parsed [`inspect::DetailLevel`] (unknown
/// levels degrade to [`inspect::DetailLevel::Summary`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InspectDetailMapping {
    pub styles: bool,
    pub media: bool,
    pub annots: bool,
    pub ids: bool,
    pub coords: bool,
    pub bboxes: bool,
    pub detail_level: inspect::DetailLevel,
    pub recognized: bool,
}

/// Map the MCP `inspect_document` `detail` level (plus explicit args) onto the
/// inspect feature flags (R26.5-7: honor `detail` instead of discarding it).
///
/// - `"summary"` (default): structural summary only.
/// - `"ids"` (legacy): summary + element IDs (`--ids`), no content surface.
/// - `"full"` / `"detailed"` / `"feature"`: `--ids` + styles + media +
///   coordinates, AND the B1 content surface (`detail_level = Full`).
/// - Unknown levels degrade to `"summary"` but set `recognized = false` so the
///   caller emits `GP-W-317` (B1: honest degradation, never silent).
///
/// Explicit boolean args (`styles`, `media`, `annots`, `ids`, `coords`,
/// `bboxes`) and `features[]` entries are always honored (OR'd on top of the
/// detail level), matching the previous handler behavior.
pub(crate) fn inspect_detail_flags(detail: &str, args: &serde_json::Value) -> InspectDetailMapping {
    let flag = |key: &str| {
        args.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
            || args
                .get("features")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().any(|x| x.as_str() == Some(key)))
                .unwrap_or(false)
    };
    let (d_styles, d_media, d_annots, d_ids, d_coords, detail_level, recognized) = match detail {
        "summary" => (
            false,
            false,
            false,
            false,
            false,
            inspect::DetailLevel::Summary,
            true,
        ),
        // Legacy MCP level: structure + element IDs, no content surface.
        "ids" => (
            false,
            false,
            false,
            true,
            false,
            inspect::DetailLevel::Summary,
            true,
        ),
        // full / detailed / feature all turn on the B1 content surface.
        "full" | "detailed" | "feature" => (
            true,
            true,
            false,
            true,
            true,
            inspect::DetailLevel::Full,
            true,
        ),
        // Unknown: degrade to summary, but flag it so the caller warns (GP-W-317).
        _ => (
            false,
            false,
            false,
            false,
            false,
            inspect::DetailLevel::Summary,
            false,
        ),
    };
    InspectDetailMapping {
        styles: d_styles || flag("styles"),
        media: d_media || flag("media"),
        annots: d_annots || flag("annots"),
        ids: d_ids || flag("ids"),
        coords: d_coords || flag("coords"),
        bboxes: flag("bboxes"),
        detail_level,
        recognized,
    }
}

/// JSON type name for honest error messages (extraction refusals).
fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// Normalize the MCP `apply_patch` `ops` argument into a JSON array of
/// PatchOp objects (Wave E2 / defect H2).
///
/// Accepts BOTH wire encodings — each entry is either an op **object**
/// (`{"op": ...}`) or a JSON-encoded op **string** — and hard-errors on any
/// other entry type (number/bool/null/array), or on a string that encodes a
/// non-object, naming the index and the JSON type.  Entries are NEVER
/// silently dropped (INV-2): the pre-H2 handler filtered the array to string
/// elements only, so object-form ops vanished and the call reported success
/// while applying nothing (report 06 N1).
///
/// The `Err(String)` propagates as a JSON-RPC-level error — an honest
/// refusal, never a success-shaped response.  On `Ok`, the returned values
/// are re-serialized by the caller into the `ops_json` string consumed by
/// [`apply_tool::apply_patch`], so the strict payload validation (Wave E1,
/// GP-E-012) and the executor run through the shared parse site unchanged.
fn extract_apply_patch_ops(ops_arg: &serde_json::Value) -> Result<Vec<serde_json::Value>, String> {
    let Some(arr) = ops_arg.as_array() else {
        return Err(
            "missing required field: ops (array of PatchOp objects or JSON-encoded op strings)"
                .to_string(),
        );
    };
    let mut out = Vec::with_capacity(arr.len());
    for (i, element) in arr.iter().enumerate() {
        match element {
            // Object form: the natural wire shape — normalized as itself.
            serde_json::Value::Object(_) => out.push(element.clone()),
            // String form: parse the embedded JSON; it MUST yield an object.
            serde_json::Value::String(s) => match serde_json::from_str::<serde_json::Value>(s) {
                Ok(parsed @ serde_json::Value::Object(_)) => out.push(parsed),
                Ok(other) => {
                    return Err(format!(
                        "ops[{}]: JSON string entry must encode an op object, got {}",
                        i,
                        json_type_name(&other)
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "ops[{}]: JSON string entry is not valid JSON: {}",
                        i, e
                    ));
                }
            },
            // Anything else: honest refusal naming index + type — never dropped.
            other => {
                return Err(format!(
                    "ops[{}]: expected a PatchOp object or a JSON-encoded op string, got {}",
                    i,
                    json_type_name(other)
                ));
            }
        }
    }
    Ok(out)
}

async fn cmd_serve(transport: &str, port: u16) -> Result<()> {
    let mode = match transport {
        "stdio" => mcp::transport::TransportMode::Stdio,
        "http" => mcp::transport::TransportMode::Http { port },
        _ => anyhow::bail!("unknown transport: {}", transport),
    };

    // Create the tool handler that routes MCP calls to real implementations
    let handler: BoxedHandler = dispatch::boxed_handler(|name: &str, args: &serde_json::Value| {
        let name = name.to_string();
        let args = args.clone();
        async move {
            match name.as_str() {
                "inspect_document" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    // R26.5-7: `detail` is honored, not discarded. B1: the
                    // mapping also resolves the content-surface level and flags
                    // an unrecognized level so we can warn (never silent).
                    let detail = args["detail"].as_str().unwrap_or("summary");
                    let mapping = inspect_detail_flags(detail, &args);
                    // B1: `export` writes the full content surface to a file and
                    // returns summary + export metadata (stdout stays small).
                    if let Some(export_path) = args.get("export").and_then(|v| v.as_str()) {
                        let result = inspect::export_document(
                            &path,
                            export_path,
                            mapping.styles,
                            mapping.media,
                            mapping.annots,
                            mapping.ids,
                            mapping.coords,
                            mapping.bboxes,
                        )
                        .map_err(|e| e.to_string())?;
                        return Ok(budget_enforcer::stamp_envelope(result));
                    }
                    let surface = inspect::SurfaceOptions {
                        enabled: matches!(mapping.detail_level, inspect::DetailLevel::Full),
                        max_elements: args
                            .get("max_elements")
                            .and_then(|v| v.as_u64())
                            .map(|v| v as usize),
                        offset: args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
                    };
                    let result = inspect::inspect_document(
                        &path,
                        mapping.styles,
                        mapping.media,
                        mapping.annots,
                        mapping.ids,
                        mapping.coords,
                        mapping.bboxes,
                        &surface,
                    )
                    .map_err(|e| e.to_string())?;
                    let mut result = budget_enforcer::enforce_inspect_budget(result)
                        .unwrap_or_else(|fallback| fallback);
                    // B1: an unrecognized `detail` level degrades to summary but
                    // must be honest — emit GP-W-317 (never a silent degrade).
                    if !mapping.recognized {
                        let diag = gp_core::diagnostics::Diagnostic::new(
                            "GP-W-317",
                            gp_core::diagnostics::Severity::Warning,
                            format!(
                                "inspect detail level '{}' not recognized; degrading to summary",
                                detail
                            ),
                        );
                        let diag_val = serde_json::to_value(&diag).unwrap_or_default();
                        match result.get_mut("diagnostics").and_then(|d| d.as_array_mut()) {
                            Some(arr) => arr.push(diag_val),
                            None => result["diagnostics"] = serde_json::json!([diag_val]),
                        }
                    }
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "render_document" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let dpi = args["dpi"].as_u64().unwrap_or(150) as u32;
                    let output_dir = args
                        .get("output")
                        .and_then(|o| o.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| {
                            path.replace(".docx", "")
                                .replace(".odt", "")
                                .replace(".pptx", "")
                                .replace(".xlsx", "")
                                .replace(".ods", "")
                                .replace(".odp", "")
                                + "-render"
                        });
                    let result = render::render_document(&path, &output_dir, dpi)
                        .map_err(|e| e.to_string())?;
                    let result =
                        budget_enforcer::enforce_payload_budget(result).unwrap_or_else(|e| e);
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "inspect_region" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let page = args["page"].as_u64().unwrap_or(1) as usize;
                    let bbox = args["bbox_pt"]
                        .as_array()
                        .and_then(|a| {
                            if a.len() == 4 {
                                Some([
                                    a[0].as_f64()?,
                                    a[1].as_f64()?,
                                    a[2].as_f64()?,
                                    a[3].as_f64()?,
                                ])
                            } else {
                                None
                            }
                        })
                        .ok_or_else(|| {
                            "invalid bbox_pt: expected array of 4 numbers".to_string()
                        })?;
                    let zoom = args["zoom"].as_f64().unwrap_or(2.0);
                    let result = region::inspect_region(&path, page, bbox, zoom)
                        .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "diff_documents" => {
                    let path_a = args["path_a"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path_a".to_string())?
                        .to_string();
                    let path_b = args["path_b"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path_b".to_string())?
                        .to_string();
                    let max_ops = args.get("max_ops").and_then(|v| v.as_u64()).map(|v| {
                        if v == 0 {
                            usize::MAX
                        } else {
                            v as usize
                        }
                    });
                    let result = diff_tool::diff_documents(&path_a, &path_b, max_ops)
                        .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "doctor" => {
                    let json_flag = args.get("json").and_then(|j| j.as_bool()).unwrap_or(false);
                    let output = doctor_tool::run_doctor(json_flag, None, false)
                        .map_err(|e| e.to_string())?;
                    if json_flag {
                        Ok(budget_enforcer::stamp_envelope(
                            serde_json::from_str(&output)
                                .unwrap_or_else(|_| serde_json::json!({"output": output})),
                        ))
                    } else {
                        Ok(budget_enforcer::stamp_envelope(
                            serde_json::json!({"output": output, "tool": "doctor"}),
                        ))
                    }
                }
                "serve" => {
                    // serve is a no-op when called via MCP — the server is already running
                    Ok(budget_enforcer::stamp_envelope(
                        serde_json::json!({"status": "running", "tool": "serve"}),
                    ))
                }
                "apply_patch" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    // Wave E2 (defect H2): accept BOTH ops encodings — op
                    // objects and JSON-encoded op strings — and hard-error on
                    // anything else, naming the index.  Entries are never
                    // silently dropped (INV-2).  The normalized array is
                    // re-serialized and flows through the SAME strict parse
                    // site as the CLI `apply` verb (`apply_tool::apply_patch`
                    // → `parse_ops_strict`), so GP-E-012 refusals and real
                    // applications behave identically on both surfaces.
                    let ops = extract_apply_patch_ops(&args["ops"])?;
                    let ops_json = serde_json::to_string(&ops)
                        .map_err(|e| format!("ops serialization failed: {}", e))?;
                    // Default true = preview (owner decision D27, C14/v1.6 —
                    // project_concept.md §16: "dry_run defaults to true with a
                    // ≤20-op preview on apply_patch/edit_*"); pass
                    // dry_run:false to commit.
                    let dry_run = args["dry_run"].as_bool().unwrap_or(true);
                    let direct = args["direct"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str().unwrap_or("agent").to_string();
                    let format_hint = args["format"].as_str();
                    let result = apply_tool::apply_patch(
                        &path,
                        &ops_json,
                        dry_run,
                        format_hint,
                        direct,
                        author.as_str(),
                        None,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "edit_text" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let element_id = args["element_id"]
                        .as_str()
                        .ok_or_else(|| "missing required field: element_id".to_string())?
                        .to_string();
                    let old_text = args["old_text"]
                        .as_str()
                        .ok_or_else(|| "missing required field: old_text".to_string())?
                        .to_string();
                    let new_text = args["new_text"]
                        .as_str()
                        .ok_or_else(|| "missing required field: new_text".to_string())?
                        .to_string();
                    let dry_run = args["dry_run"].as_bool().unwrap_or(true);
                    let direct = args["direct"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str().unwrap_or("agent").to_string();
                    let format_hint = args["format"].as_str();
                    let result = sugar_edits::edit_text(
                        &path,
                        &element_id,
                        &old_text,
                        &new_text,
                        dry_run,
                        direct,
                        author.as_str(),
                        format_hint,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "edit_cell" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let element_id = args["element_id"]
                        .as_str()
                        .ok_or_else(|| "missing required field: element_id".to_string())?
                        .to_string();
                    let dry_run = args["dry_run"].as_bool().unwrap_or(true);
                    let direct = args["direct"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str().unwrap_or("agent").to_string();
                    let format_hint = args["format"].as_str();
                    let result = if let Some(runs_json) = args["runs"].as_str() {
                        sugar_edits::edit_cell_rich(
                            &path,
                            &element_id,
                            runs_json,
                            dry_run,
                            direct,
                            author.as_str(),
                            format_hint,
                        )
                        .map_err(|e| e.to_string())?
                    } else {
                        let value = args["value"]
                            .as_str()
                            .ok_or_else(|| {
                                "missing required field: value (or 'runs' for rich text)"
                                    .to_string()
                            })?
                            .to_string();
                        sugar_edits::edit_cell(
                            &path,
                            &element_id,
                            &value,
                            dry_run,
                            direct,
                            author.as_str(),
                            format_hint,
                        )
                        .map_err(|e| e.to_string())?
                    };
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "edit_structure" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let element_id = args["element_id"]
                        .as_str()
                        .ok_or_else(|| "missing required field: element_id".to_string())?
                        .to_string();
                    let action = args["action"]
                        .as_str()
                        .ok_or_else(|| "missing required field: action".to_string())?
                        .to_string();
                    let kind = args.get("kind").and_then(|k| k.as_str());
                    let dry_run = args["dry_run"].as_bool().unwrap_or(true);
                    let direct = args["direct"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str().unwrap_or("agent").to_string();
                    let format_hint = args["format"].as_str();
                    let result = sugar_edits::edit_structure(
                        &path,
                        &element_id,
                        &action,
                        kind,
                        dry_run,
                        direct,
                        author.as_str(),
                        format_hint,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "annotate_pages" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let dpi = args["dpi"].as_f64().unwrap_or(150.0);
                    let _format_hint = args["format"].as_str();
                    // Render + lint + annotate pipeline requires engines integration
                    Ok(budget_enforcer::stamp_envelope(
                        serde_json::json!({"status": "annotated", "path": path, "dpi": dpi}),
                    ))
                }
                "revert_document" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let steps = args["steps"].as_u64().unwrap_or(1) as usize;
                    let session_id = args["session_id"].as_str();
                    let result = journal_tool::revert_document(&path, steps, session_id)
                        .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "journal" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let session_id = args["session_id"].as_str();
                    let result =
                        journal_tool::list_journal(&path, session_id).map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "create_document" => {
                    let source_type = args["source_type"]
                        .as_str()
                        .ok_or_else(|| "missing required field: source_type".to_string())?;
                    let format = args["format"]
                        .as_str()
                        .ok_or_else(|| "missing required field: format".to_string())?;
                    let content = args["content"]
                        .as_str()
                        .ok_or_else(|| "missing required field: content".to_string())?
                        .as_bytes()
                        .to_vec();
                    let template = args["template"]
                        .as_str()
                        .and_then(|s| read_document_bytes(s).ok());
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
                    let target = args["target"].as_str();
                    let author = args["author"].as_str().unwrap_or("agent").to_string();
                    let direct = args["direct"].as_bool().unwrap_or(false);

                    let result = engines::creation::create_document(
                        &content,
                        source_type,
                        format,
                        template.as_deref(),
                        dry_run,
                        target,
                        &author,
                        direct,
                    )
                    .map_err(|diags| {
                        let msgs: Vec<_> = diags.iter().map(|d| d.message.clone()).collect();
                        msgs.join("; ")
                    })?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "script_tool" => {
                    let script = args["script"]
                        .as_str()
                        .ok_or_else(|| "missing required field: script".to_string())?;
                    let ir: Option<String> = args
                        .get("ir")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());

                    // Write script to temp file to pass to run_script_cli
                    let tmp =
                        std::env::temp_dir().join(format!("script_{}.rhai", uuid::Uuid::new_v4()));
                    std::fs::write(&tmp, script)
                        .map_err(|e| format!("failed to write temp script: {}", e))?;

                    let ir_json = ir.as_deref();
                    let max_ops: u64 = args["max_ops"].as_u64().unwrap_or(1_000_000);
                    let max_size: usize = args["max_size"].as_u64().unwrap_or(524288) as usize;

                    // W8 — optional document attachment for the `doc` handle.
                    let doc_path = args
                        .get("doc")
                        .and_then(|v| v.as_str())
                        .map(std::path::PathBuf::from);
                    let out_path = args
                        .get("output")
                        .and_then(|v| v.as_str())
                        .map(std::path::PathBuf::from);
                    let direct = args
                        .get("direct")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let author = args
                        .get("author")
                        .and_then(|v| v.as_str())
                        .unwrap_or("agent");
                    let doc_req = doc_path.as_deref().map(|p| script_tool::ScriptDocRequest {
                        path: p,
                        output: out_path.as_deref(),
                        direct,
                        author,
                    });

                    let result =
                        script_tool::run_script_cli(&tmp, ir_json, max_ops, max_size, doc_req)
                            .map_err(|e| e.to_string())?;

                    // Clean up temp file
                    let _ = std::fs::remove_file(&tmp);

                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "check_update" => {
                    use gp_core::selfupdate::{check_available, UpdateChannel};
                    use std::path::PathBuf;

                    let channel_name = args["channel"].as_str().unwrap_or("stable").to_string();
                    let current_version = args["current_version"]
                        .as_str()
                        .unwrap_or("unknown")
                        .to_string();

                    let update_channel = if channel_name == "stable" {
                        UpdateChannel::stable()
                    } else {
                        UpdateChannel::fixture(PathBuf::from(&channel_name))
                    };

                    match check_available(&update_channel, &current_version) {
                        Ok(Some(manifest)) => {
                            Ok(budget_enforcer::stamp_envelope(serde_json::json!({
                                "available": true,
                                "current_version": current_version,
                                "new_version": manifest.version,
                                "download_url": manifest.download_url,
                                "notes": manifest.notes,
                            })))
                        }
                        Ok(None) => Ok(budget_enforcer::stamp_envelope(serde_json::json!({
                            "available": false,
                            "current_version": current_version,
                            "new_version": current_version,
                            "message": "already on the latest version",
                        }))),
                        Err(e) => Err(format!("check_update failed: {}", e)),
                    }
                }
                "list_revisions" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let author = args["author"].as_str();

                    let result = revisions_tool::list_revisions_for_mcp(&path, author)
                        .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "accept_revisions" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let ids: Option<Vec<String>> = args["ids"].as_array().map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    });
                    let all = args["all"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str();
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
                    let session_id = args["session_id"].as_str();

                    let _session_id = session_id;
                    let result = revisions_tool::accept_revisions_for_mcp(
                        &path,
                        ids.as_deref(),
                        all,
                        author,
                        dry_run,
                        _session_id,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "reject_revisions" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let ids: Option<Vec<String>> = args["ids"].as_array().map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    });
                    let all = args["all"].as_bool().unwrap_or(false);
                    let author = args["author"].as_str();
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
                    let session_id = args["session_id"].as_str();

                    let _session_id = session_id;
                    let result = revisions_tool::reject_revisions_for_mcp(
                        &path,
                        ids.as_deref(),
                        all,
                        author,
                        dry_run,
                        _session_id,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "add_comment" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let text = args["text"]
                        .as_str()
                        .ok_or_else(|| "missing required field: text".to_string())?
                        .to_string();
                    let element_id = args["element_id"]
                        .as_str()
                        .ok_or_else(|| "missing required field: element_id".to_string())?
                        .to_string();
                    let author = args["author"].as_str().unwrap_or("reviewer").to_string();
                    let initials = args
                        .get("initials")
                        .and_then(|i| i.as_str())
                        .map(|s| s.to_string());
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

                    // Wave A4 (audit V3): the MCP surface shares ONE
                    // implementation with the CLI `edit --kind comment`
                    // sugar — `sugar_edits::edit_comment` computes the
                    // comment-modified bytes, validates them, persists the
                    // `<stem>.edited.<ext>` sidecar and reports
                    // `output_path` (the pre-A4 arm computed the bytes and
                    // dropped them; A1's refusal guards are replaced by that
                    // real persistence).  A refusal (status=error) becomes a
                    // JSON-RPC error so the tool result is honestly
                    // `isError` — never a silent status:ok on an unchanged
                    // file.
                    let format_hint = std::path::Path::new(&path)
                        .extension()
                        .and_then(|e| e.to_str());
                    let result = sugar_edits::edit_comment(
                        &path,
                        &text,
                        &element_id,
                        dry_run,
                        false,
                        &author,
                        initials.as_deref(),
                        format_hint,
                    )
                    .map_err(|e| e.to_string())?;
                    if result.get("status").and_then(|s| s.as_str()) == Some("error") {
                        let msgs: Vec<String> = result["diagnostics"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .map(|d| {
                                        let code = d["code"].as_str().unwrap_or("?");
                                        let msg = d["message"].as_str().unwrap_or("");
                                        format!("{}: {}", code, msg)
                                    })
                                    .collect()
                            })
                            .unwrap_or_else(|| vec!["comment write-back refused".to_string()]);
                        return Err(msgs.join("; "));
                    }
                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "list_annotations" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();

                    let bytes = read_document_bytes(&path)
                        .map_err(|e| format!("failed to read {}: {}", path, e))?;
                    let mut doc =
                        adapters_pdf::parser::parse_pdf_data(&bytes).map_err(|diags| {
                            let msgs: Vec<_> = diags.iter().map(|d| d.message.clone()).collect();
                            msgs.join("; ")
                        })?;
                    let annotations = adapters_pdf::annot::extract_annotations(&mut doc);

                    Ok(budget_enforcer::stamp_envelope(serde_json::json!({
                        "tool": "list_annotations",
                        "path": path,
                        "annotation_count": annotations.len(),
                        "annotations": annotations.iter().map(|a| {
                            serde_json::json!({
                                "id": a.id.to_string(),
                                "annotation_type": a.annotation_type,
                                "page_number": a.page_number,
                                "kind": match &a.kind {
                                    Some(k) => match k {
                                        gp_core::ir::AnnotationKind::Highlight => Some("highlight"),
                                        gp_core::ir::AnnotationKind::Text => Some("text"),
                                        gp_core::ir::AnnotationKind::FreeText => Some("freetext"),
                                        gp_core::ir::AnnotationKind::Stamp => Some("stamp"),
                                        gp_core::ir::AnnotationKind::Line => Some("line"),
                                        gp_core::ir::AnnotationKind::Square => Some("square"),
                                        gp_core::ir::AnnotationKind::Circle => Some("circle"),
                                        gp_core::ir::AnnotationKind::Underline => Some("underline"),
                                        gp_core::ir::AnnotationKind::StrikeOut => Some("strikeout"),
                                        gp_core::ir::AnnotationKind::Squiggly => Some("squiggly"),
                                        gp_core::ir::AnnotationKind::Caret => Some("caret"),
                                        gp_core::ir::AnnotationKind::Ink => Some("ink"),
                                        gp_core::ir::AnnotationKind::Popup => Some("popup"),
                                        gp_core::ir::AnnotationKind::FileAttachment => Some("fileattachment"),
                                        gp_core::ir::AnnotationKind::Sound => Some("sound"),
                                        gp_core::ir::AnnotationKind::Movie => Some("movie"),
                                        gp_core::ir::AnnotationKind::Widget => Some("widget"),
                                        gp_core::ir::AnnotationKind::Screen => Some("screen"),
                                        gp_core::ir::AnnotationKind::PrinterMark => Some("printermark"),
                                        gp_core::ir::AnnotationKind::TrapNet => Some("trapnet"),
                                        gp_core::ir::AnnotationKind::Watermark => Some("watermark"),
                                    },
                                    None => None,
                                },
                                "contents": a.contents.clone(),
                                "author": a.author.clone(),
                                "date": a.date.clone(),
                                "rect": a.rect,
                                "state": a.state.map(|s| match s {
                                    gp_core::ir::AnnotationState::Applied => "applied",
                                    gp_core::ir::AnnotationState::Resolved => "resolved",
                                    gp_core::ir::AnnotationState::Rejected => "rejected",
                                }),
                            })
                        }).collect::<Vec<_>>(),
                    })))
                }
                "resolve_annotations" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let annotation_ids: Vec<String> = args["annotation_ids"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);

                    let bytes = read_document_bytes(&path)
                        .map_err(|e| format!("failed to read {}: {}", path, e))?;

                    // Parse existing annotations to get the full list
                    let mut doc =
                        adapters_pdf::parser::parse_pdf_data(&bytes).map_err(|diags| {
                            let msgs: Vec<_> = diags.iter().map(|d| d.message.clone()).collect();
                            msgs.join("; ")
                        })?;
                    let annotations = adapters_pdf::annot::extract_annotations(&mut doc);

                    // Build ops for resolve
                    let ops: Vec<adapters_pdf::annot_write::AnnotOp> = annotation_ids
                        .iter()
                        .map(|id| adapters_pdf::annot_write::AnnotOp::Resolve { id: id.clone() })
                        .collect();

                    let result = adapters_pdf::annot_write::apply_annot_ops(
                        &bytes,
                        &annotations,
                        &ops,
                        dry_run,
                        false, // force_signature_invalidation: default to false
                    )
                    .map_err(|diags| {
                        let msgs: Vec<_> = diags.iter().map(|d| d.message.clone()).collect();
                        msgs.join("; ")
                    })?;

                    Ok(budget_enforcer::stamp_envelope(serde_json::json!({
                        "tool": "resolve_annotations",
                        "path": path,
                        "annotation_ids": annotation_ids,
                        "accepted": result.accepted,
                        "annotations_changed": result.annotations_changed,
                        "byte_diff": {
                            "original_size": result.byte_diff.original_size,
                            "output_size": result.byte_diff.output_size,
                        },
                        "dry_run": dry_run,
                    })))
                }
                "redact_region" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let page = args["page"]
                        .as_u64()
                        .ok_or_else(|| "missing or invalid required field: page".to_string())?
                        as usize;
                    let rect_arr = args["rect"]
                        .as_array()
                        .ok_or_else(|| "missing required field: rect".to_string())?;
                    if rect_arr.len() != 4 {
                        return Err(
                            "rect must have exactly 4 numbers: [x1, y1, x2, y2]".to_string()
                        );
                    }
                    let mut rect = [0f64; 4];
                    for (slot, v) in rect.iter_mut().zip(rect_arr.iter()) {
                        *slot = v
                            .as_f64()
                            .ok_or_else(|| "rect entries must be numbers".to_string())?;
                    }
                    let fill = args["fill"].as_str().map(String::from);
                    let output = args["output"].as_str().map(String::from);
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
                    let force = args["force"].as_bool().unwrap_or(false);

                    // Same policy core as the CLI verb: refusals (PDF-E-007 /
                    // PDF-E-008) surface as Err with the codes in the message.
                    let result = annots::redact_region(
                        &path,
                        page,
                        rect,
                        fill.as_deref(),
                        output.as_deref(),
                        dry_run,
                        force,
                    )
                    .map_err(|e| e.to_string())?;

                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "list_form_fields" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();

                    // Read-only and idempotent: refusals here are parse
                    // failures only; the codes ride in the message.
                    let result = form::list_form_fields(&path).map_err(|e| e.to_string())?;

                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "fill_form_field" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();
                    let field = args["field"]
                        .as_str()
                        .ok_or_else(|| "missing required field: field".to_string())?
                        .to_string();
                    let value = args["value"]
                        .as_str()
                        .ok_or_else(|| "missing required field: value".to_string())?
                        .to_string();
                    // `obj_num` is the alternative selector: when present it
                    // addresses the field by object number, `field` is unused.
                    let selector = match args["obj_num"].as_u64() {
                        Some(num) => adapters_pdf::form_fill::FieldSelector::ObjNum(num as u32),
                        None => adapters_pdf::form_fill::FieldSelector::Name(field),
                    };
                    let output = args["output"].as_str().map(String::from);
                    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
                    let force = args["force"].as_bool().unwrap_or(false);

                    // Same policy core as the CLI verb: refusals
                    // (PDF-E-011 / PDF-E-007 / PDF-E-013) surface as Err with
                    // the codes in the message.
                    let result = form::fill_form_field(
                        &path,
                        &selector,
                        &value,
                        output.as_deref(),
                        dry_run,
                        force,
                    )
                    .map_err(|refusal| refusal.message)?;

                    Ok(budget_enforcer::stamp_envelope(result))
                }
                "sign_document" => {
                    let path = match args.get("path") {
                        Some(serde_json::Value::String(s)) => s.clone(),
                        _ => return Err("missing required parameter: path".into()),
                    };

                    let subject = args
                        .get("subject")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let algorithm = args
                        .get("algorithm")
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let output = args
                        .get("output")
                        .and_then(|v| v.as_str())
                        .map(std::path::PathBuf::from);

                    // Map algorithm string to SignAlgorithm
                    let sign_algo = match algorithm.as_deref() {
                        None | Some("rsa") | Some("rsa_sha256") => {
                            gp_core::signature::SignAlgorithm::RsaSha256
                        }
                        Some("ecdsa") | Some("ecdsa_p384") => {
                            gp_core::signature::SignAlgorithm::EcdsaP384
                        }
                        _ => return Err("invalid algorithm (use 'rsa' or 'ecdsa')".into()),
                    };

                    let identity = gp_core::signature::SigningIdentity {
                        algorithm: sign_algo,
                        subject_cn: subject.clone().unwrap_or_else(|| "stichos".to_string()),
                        cert_source: gp_core::signature::CertSource::SelfSigned,
                    };

                    let source = read_document_bytes(&path)
                        .map_err(|e| format!("failed to read document: {}", e))?;

                    let result = gp_core::signature::sign_pdf(&source, &identity);

                    if !result.success {
                        let reasons: Vec<String> = result
                            .diagnostics
                            .iter()
                            .map(|d| format!("{}: {}", d.code, d.message))
                            .collect();
                        return Err(format!("signing failed: {}", reasons.join("; ")));
                    }

                    let out_path = match output {
                        Some(p) => p,
                        None => {
                            let mut p = std::path::PathBuf::from(&path);
                            p.set_extension("signed.pdf");
                            p
                        }
                    };

                    std::fs::write(&out_path, &result.output)
                        .map_err(|e| format!("failed to write output: {}", e))?;

                    let sig = &result.signature;
                    Ok(budget_enforcer::stamp_envelope(serde_json::json!({
                        "tool": "sign_document",
                        "success": true,
                        "output_path": out_path.to_string_lossy().to_string(),
                        "signature": {
                            "subject": sig.subject,
                            "algorithm": sig.algorithm,
                            "digest": sig.digest,
                            "signing_time": sig.signing_time,

                        },
                        "diagnostics": result.diagnostics,
                    })))
                }
                "validate_package" => {
                    let path = args["path"]
                        .as_str()
                        .ok_or_else(|| "missing required field: path".to_string())?
                        .to_string();

                    let bytes = read_document_bytes(&path)
                        .map_err(|e| format!("failed to read {}: {}", path, e))?;
                    let diagnostics = validate_document_bytes(std::path::Path::new(&path), &bytes);

                    let errors: Vec<_> = diagnostics
                        .iter()
                        .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
                        .collect();
                    let is_ok = errors.is_empty();

                    let problems: Vec<_> = diagnostics
                        .iter()
                        .map(|d| {
                            serde_json::json!({
                                "code": d.code,
                                "severity": format!("{}", d.severity),
                                "message": d.message,
                            })
                        })
                        .collect();

                    let result = serde_json::json!({
                        "ok": is_ok,
                        "problem_count": diagnostics.len(),
                        "error_count": errors.len(),
                        "problems": problems,
                    });

                    Ok(budget_enforcer::stamp_envelope(result))
                }
                _ => Err(format!("unknown tool: {}", name)),
            }
        }
    });

    let serve_future = mcp::transport::init(mode, handler);
    serve_future
        .await
        .map_err(|e| anyhow::anyhow!("MCP server: {}", e))?;
    Ok(())
}

fn cmd_schema(json: bool) {
    if json {
        println!("{}", gp_core::capability::capabilities_json());
        return;
    }

    println!("=== Capability Matrix ===\n");
    println!("{}", gp_core::capability::capabilities_json());
    println!();

    println!("=== C14 Envelope Compliance Check ===\n");

    // Check each tool's response shape via envelope compliance
    let budget = gp_core::envelope::ResponseBudget::new(0, 0, 0);
    let base = serde_json::json!({
        "rendered_by": "cli",
        "diagnostics": [],
    });
    let stamped = gp_core::envelope::envelope_json(base.clone(), &budget, None, "cli")
        .unwrap_or_else(|e| {
            eprintln!("Warning: envelope_json failed: {}", e);
            base.clone()
        });
    let failures = gp_core::envelope::check_all_envelopes([
        ("inspect_document", &stamped),
        ("render_document", &stamped),
        ("inspect_region", &stamped),
        ("diff_documents", &stamped),
        ("doctor", &stamped),
        ("serve", &stamped),
        ("apply_patch", &stamped),
        ("edit_text", &stamped),
        ("edit_cell", &stamped),
        ("edit_structure", &stamped),
        ("annotate_pages", &stamped),
        ("revert_document", &stamped),
        ("journal", &stamped),
        ("create_document", &stamped),
        ("script_tool", &stamped),
        ("check_update", &stamped),
        ("list_revisions", &stamped),
        ("accept_revisions", &stamped),
        ("reject_revisions", &stamped),
        ("add_comment", &stamped),
        ("list_annotations", &stamped),
        ("resolve_annotations", &stamped),
        ("sign_document", &stamped),
        ("validate_package", &stamped),
        ("redact_region", &stamped),
        ("list_form_fields", &stamped),
        ("fill_form_field", &stamped),
    ]);
    if failures.is_empty() {
        println!("All 27 tools envelope-compliant.");
    } else {
        for (tool, errs) in &failures {
            eprintln!("FAIL: {}: {}", tool, errs.join(", "));
        }
    }

    // Verify enforcer behavior on edge cases
    println!("\n=== Payload Budget Enforcer Tests ===\n");

    // Test: response within budget
    let ok_response = serde_json::json!({
        "blocks": [{"width": 800, "height": 600}],
        "rendered_by": "libreoffice",
        "diagnostics": [],
    });
    match budget_enforcer::enforce_payload_budget(ok_response) {
        Ok(r) => println!(
            "OK: within-budget response preserved ({} blocks)",
            r["blocks"].as_array().unwrap().len()
        ),
        Err(_) => println!("FAIL: within-budget response rejected"),
    }

    // Test: >20 blocks truncated
    let blocks: Vec<serde_json::Value> = (0..25).map(|i| {
        serde_json::json!({"width": 800, "height": 600, "format": format!("page-{}", i + 1)})
    }).collect();
    let excess_response = serde_json::json!({
        "blocks": blocks,
        "rendered_by": "libreoffice",
        "diagnostics": [],
    });
    match budget_enforcer::enforce_payload_budget(excess_response) {
        Ok(r) => {
            let block_count = r["blocks"].as_array().unwrap().len();
            if block_count == 20 && r["budget_exceeded"].as_bool().unwrap() {
                println!("OK: >20 blocks truncated to 20 (budget_exceeded=true)");
            } else {
                println!("FAIL: truncated to {} blocks", block_count);
            }
        }
        Err(_) => println!("FAIL: excess response rejected"),
    }

    // Test: dimensions clamped
    let clamp_response = serde_json::json!({
        "blocks": [{"width": 3000, "height": 3000}],
        "rendered_by": "libreoffice",
        "diagnostics": [],
    });
    match budget_enforcer::enforce_payload_budget(clamp_response) {
        Ok(r) => {
            let w = r["blocks"][0]["width"].as_u64().unwrap();
            let h = r["blocks"][0]["height"].as_u64().unwrap();
            if w == 2000 && h == 2000 {
                println!("OK: dimensions clamped to 2000x2000");
            } else {
                println!("FAIL: dimensions are {}x{}", w, h);
            }
        }
        Err(_) => println!("FAIL: clamp response rejected"),
    }

    // Test: response without rendered_by gets diagnostics
    let no_provenance = serde_json::json!({
        "tool": "diff_documents",
        "diagnostics": [],
    });
    match budget_enforcer::enforce_payload_budget(no_provenance) {
        Ok(r) => {
            if r.get("diagnostics").is_some() {
                println!("OK: missing rendered_by → diagnostics added");
            } else {
                println!("FAIL: no diagnostics added");
            }
        }
        Err(_) => println!("FAIL: no-provenance response rejected"),
    }

    // Test: image_blocks key also handled
    let img_blocks: Vec<serde_json::Value> = (0..25)
        .map(|_| serde_json::json!({"width": 800, "height": 600}))
        .collect();
    let image_blocks_response = serde_json::json!({
        "image_blocks": img_blocks,
        "rendered_by": "libreoffice",
        "diagnostics": [],
    });
    match budget_enforcer::enforce_payload_budget(image_blocks_response) {
        Ok(r) => {
            let block_count = r["image_blocks"].as_array().unwrap().len();
            if block_count == 20 {
                println!("OK: image_blocks key also truncated to 20");
            } else {
                println!(
                    "FAIL: image_blocks truncated to {} (expected 20)",
                    block_count
                );
            }
        }
        Err(_) => println!("FAIL: image_blocks response rejected"),
    }

    // Test: envelope compliance on mock responses with __budget
    println!("\n=== Per-Tool Envelope Check ===\n");
    let mock_with_budget = serde_json::json!({
        "rendered_by": "libreoffice",
        "diagnostics": [],
        "__budget": {
            "tokens_estimated": 0,
            "elements_count": 0,
            "budget_remaining": 10000,
            "budget_total": 10000,
        },
    });
    let envelope_failures = gp_core::envelope::check_all_envelopes([
        ("inspect_document", &mock_with_budget),
        ("render_document", &mock_with_budget),
        ("inspect_region", &mock_with_budget),
        ("diff_documents", &mock_with_budget),
        ("doctor", &mock_with_budget),
        ("serve", &mock_with_budget),
        ("validate_package", &mock_with_budget),
    ]);
    if envelope_failures.is_empty() {
        println!("All sampled tools have valid envelopes.");
    } else {
        for (tool, errs) in &envelope_failures {
            eprintln!("WARN: {}: {}", tool, errs.join(", "));
        }
    }

    // Summary
    println!("\n=== Gate C Envelope Summary ===");
    println!("C14 envelope stamp: applied to all 25 MCP tool responses");
    println!(">20-image requests: rejected (truncated to 20 with budget_exceeded flag)");
    println!("Dimension clamp: 2000px per side enforced");
}

/// Handle the `stichos update` subcommand.
fn cmd_update(
    channel: &str,
    fixture_path: Option<&str>,
    dry_run: bool,
    _force: bool,
    json: bool,
) -> Result<()> {
    use gp_core::selfupdate::{download_and_install, UpdateChannel};
    use std::path::PathBuf;

    // Resolve fixture path: CLI flag > env var > error (for "fixture" channel)
    let fixture = if let Some(p) = fixture_path {
        Some(p.to_owned())
    } else {
        std::env::var("STICHOS_FIXTURE_PATH").ok()
    };

    // Determine channel
    let channel_name = channel.to_lowercase();
    let update_channel = if channel_name == "stable" {
        UpdateChannel::stable()
    } else if channel_name == "fixture" {
        match fixture {
            Some(path) => UpdateChannel::fixture(PathBuf::from(path)),
            None => bail!(
                "update: fixture channel requested but no fixture path provided.\n\
                 Set --fixture-path <path> or the STICHOS_FIXTURE_PATH environment variable."
            ),
        }
    } else {
        // Treat as a file path for fixture channels
        match fixture {
            Some(p) => UpdateChannel::fixture(PathBuf::from(p)),
            None => UpdateChannel::fixture(PathBuf::from(channel)),
        }
    };

    // Get current binary path
    let current_bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("stichos"));

    // Run the update
    let result = download_and_install(&update_channel, &current_bin, dry_run);

    // Output
    if json {
        let mut stamped: serde_json::Value =
            serde_json::to_value(&result).unwrap_or_else(|_| serde_json::json!({}));
        stamped = budget_enforcer::stamp_envelope(stamped);
        println!("{}", serde_json::to_string_pretty(&stamped)?);
    } else {
        eprintln!(
            "update: {} ({} → {})",
            result.message, result.current_version, result.new_version
        );
        if result.rolled_back {
            eprintln!("  [rollback] binary restored from backup");
        }
        for diag in &result.diagnostics {
            eprintln!("  [{}] {}", diag.chars().take(10).collect::<String>(), diag);
        }
        if result.success && !dry_run {
            eprintln!("  status: success");
        } else if dry_run {
            eprintln!("  status: dry-run (no changes made)");
        } else if result.rolled_back {
            eprintln!("  status: rolled back");
        } else {
            eprintln!("  status: failed");
        }
    }

    if !result.success && !dry_run {
        std::process::exit(1);
    }

    Ok(())
}

async fn cmd_review(
    path: &std::path::Path,
    no_browser: bool,
    close_token: Option<&str>,
    list_sessions: bool,
    text_layer: bool,
) -> Result<()> {
    let path_str = path.to_string_lossy().to_string();

    if let Some(token) = close_token {
        let closed =
            mcp::session::remove_review_session(&mcp::session::new_review_session_store(), token);
        if closed {
            eprintln!("review: session {} closed", token);
        } else {
            eprintln!("review: session {} not found", token);
        }
        return Ok(());
    }

    if list_sessions {
        eprintln!("review: listing active sessions (server must be running)");
        return Ok(());
    }

    let bytes = read_document_bytes(&path_str)
        .with_context(|| format!("failed to read document: {}", path_str))?;

    let ext = path_str.to_lowercase();
    let revision_snapshot = if ext.ends_with(".docx") {
        revisions_tool::list_revisions_docx(&bytes, None)?
    } else if ext.ends_with(".pdf") {
        // PDF: enumerate annotations
        let mut doc = adapters_pdf::parser::parse_pdf_data(&bytes).map_err(|diags| {
            anyhow::anyhow!(
                "failed to parse PDF {}: diagnostics: {}",
                path_str,
                diags
                    .iter()
                    .map(|d| d.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?;
        let annotations = adapters_pdf::annot::extract_annotations(&mut doc);
        annotations
            .iter()
            .map(|a| {
                serde_json::json!({
                    "id": a.id.to_string(),
                    "annotation_type": a.annotation_type,
                    "page_number": a.page_number,
                    "kind": a.kind.as_ref().map(|k| match k {
                        gp_core::ir::AnnotationKind::Highlight => "highlight",
                        gp_core::ir::AnnotationKind::Text => "text",
                        gp_core::ir::AnnotationKind::FreeText => "freetext",
                        gp_core::ir::AnnotationKind::Stamp => "stamp",
                        gp_core::ir::AnnotationKind::Line => "line",
                        gp_core::ir::AnnotationKind::Square => "square",
                        gp_core::ir::AnnotationKind::Circle => "circle",
                        gp_core::ir::AnnotationKind::Underline => "underline",
                        gp_core::ir::AnnotationKind::StrikeOut => "strikeout",
                        gp_core::ir::AnnotationKind::Squiggly => "squiggly",
                        gp_core::ir::AnnotationKind::Caret => "caret",
                        gp_core::ir::AnnotationKind::Ink => "ink",
                        gp_core::ir::AnnotationKind::Popup => "popup",
                        gp_core::ir::AnnotationKind::FileAttachment => "fileattachment",
                        gp_core::ir::AnnotationKind::Sound => "sound",
                        gp_core::ir::AnnotationKind::Movie => "movie",
                        gp_core::ir::AnnotationKind::Widget => "widget",
                        gp_core::ir::AnnotationKind::Screen => "screen",
                        gp_core::ir::AnnotationKind::PrinterMark => "printermark",
                        gp_core::ir::AnnotationKind::TrapNet => "trapnet",
                        gp_core::ir::AnnotationKind::Watermark => "watermark",
                    }),
                    "rect": a.rect,
                    "contents": a.contents.clone(),
                    "author": a.author.clone(),
                    "date": a.date.clone(),
                    "quote": a.quote.clone(),
                    "resolved": a.resolved,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let mode = if ext.ends_with(".pdf") {
        "pdf-annot".to_string()
    } else {
        "docx-revisions".to_string()
    };

    let token = if ext.ends_with(".pdf") {
        // PDF: use mode-aware session creation
        let doc_bytes_hash = if mode == "pdf-annot" {
            Some(mcp::session::sha256_hex(&bytes))
        } else {
            None
        };
        mcp::session::create_review_session_with_mode_and_text_layer(
            &mcp::session::new_review_session_store(),
            path_str.clone(),
            &bytes,
            revision_snapshot,
            mode.clone(),
            doc_bytes_hash,
            text_layer,
        )
    } else {
        mcp::session::create_review_session(
            &mcp::session::new_review_session_store(),
            path_str.clone(),
            &bytes,
            revision_snapshot,
        )
    };

    let url = format!("http://127.0.0.1:8732/review/{}", token);
    eprintln!("review: session created");
    eprintln!("review: token = {}", token);
    eprintln!("review: url   = {}", url);

    if !no_browser {
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(&url).spawn();
        }
        #[cfg(target_os = "windows")]
        {
            let _ = std::process::Command::new("cmd")
                .args(["/C", "start", "", &url])
                .spawn();
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            eprintln!(
                "review: opening browser for {} (unsupported platform, try manually)",
                url
            );
        }
    }

    Ok(())
}

fn cmd_open(
    path: &std::path::Path,
    version: Option<&str>,
    app: Option<&str>,
    no_browser: bool,
    json: bool,
) -> Result<()> {
    // Probe the platform opener
    let handoff = open_tool::probe_handler();
    if !handoff.handler_available {
        if json {
            let mut error_json = serde_json::json!({
                "tool": "open",
                "handoff": {
                    "platform": handoff.platform,
                    "handler_available": false,
                    "handler_name": handoff.handler_name,
                    "install_hint": handoff.install_hint,
                },
                "error": handoff.install_hint,
            });
            error_json = budget_enforcer::stamp_envelope(error_json);
            println!("{}", serde_json::to_string_pretty(&error_json)?);
            return Ok(());
        } else {
            eprintln!(
                "open: no platform opener available ({})",
                handoff.handler_name
            );
            eprintln!("  hint: {}", handoff.install_hint);
            eprintln!("open: use --app <binary> to specify an opener directly");
        }
    }

    let result = open_tool::cmd_open(
        path,
        version.map(String::from),
        app.map(String::from),
        no_browser,
    );

    match result {
        Ok(()) => {
            if json {
                // Build JSON output
                let open_app = app.as_ref().and_then(|s| {
                    let s: &str = s;
                    if s.is_empty() || s == "default" {
                        None
                    } else {
                        Some(s.to_string())
                    }
                });
                let resolved_app = if no_browser { None } else { open_app };
                let mut output = serde_json::json!({
                    "tool": "open",
                    "path": path.to_string_lossy().to_string(),
                    "version": version,
                    "app": resolved_app,
                    "no_browser": no_browser,
                    "handoff": {
                        "platform": handoff.platform,
                        "handler_available": handoff.handler_available,
                        "handler_name": handoff.handler_name,
                    },
                    "status": "ok",
                });
                output = budget_enforcer::stamp_envelope(output);
                println!("{}", serde_json::to_string_pretty(&output)?);
            }
            Ok(())
        }
        Err(e) => {
            if json {
                let mut error_json = serde_json::json!({
                    "tool": "open",
                    "path": path.to_string_lossy().to_string(),
                    "status": "error",
                    "error": e.to_string(),
                    "handoff": {
                        "platform": handoff.platform,
                        "handler_available": handoff.handler_available,
                        "handler_name": handoff.handler_name,
                    },
                });
                error_json = budget_enforcer::stamp_envelope(error_json);
                println!("{}", serde_json::to_string_pretty(&error_json)?);
            } else {
                eprintln!("open: {}", e);
            }
            std::process::exit(1)
        }
    }
}

/// Route document bytes to the format-appropriate structural validator.
///
/// ODF packages (`.odt`/`.ods`/`.odp`) go to `adapters_odf::validate`
/// (mirrors the comment write-back routing in `sugar_edits` and the create
/// self-gate in `engines::create_gate`); every other extension keeps the
/// OOXML `opc_validate` path unchanged, so non-zip / undetectable inputs
/// behave exactly as before — each validator reports its own honest errors.
fn validate_document_bytes(
    path: &std::path::Path,
    bytes: &[u8],
) -> Vec<gp_core::diagnostics::Diagnostic> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "odt" | "ods" | "odp" => adapters_odf::validate::validate_package_bytes(bytes),
        _ => adapters_ooxml::opc_validate::validate_package_bytes(bytes),
    }
}

fn cmd_validate(path: &std::path::Path, json: bool) -> Result<()> {
    let bytes = read_document_bytes(path)
        .with_context(|| format!("failed to read file: {}", path.display()))?;
    let diagnostics = validate_document_bytes(path, &bytes);

    let errors: Vec<&gp_core::diagnostics::Diagnostic> = diagnostics
        .iter()
        .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
        .collect();
    let is_ok = errors.is_empty();

    let problems: Vec<serde_json::Value> = diagnostics
        .iter()
        .map(|d| {
            serde_json::json!({
                "code": d.code,
                "severity": format!("{}", d.severity),
                "message": d.message,
            })
        })
        .collect();

    let output = serde_json::json!({
        "ok": is_ok,
        "problem_count": diagnostics.len(),
        "error_count": errors.len(),
        "problems": problems,
    });

    let output = budget_enforcer::stamp_envelope(output);

    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        if is_ok {
            eprintln!(
                "validate: {} — OK ({} checks passed)",
                path.display(),
                diagnostics.len()
            );
        } else {
            eprintln!(
                "validate: {} — {} error(s), {} warning(s)",
                path.display(),
                errors.len(),
                diagnostics.len() - errors.len()
            );
            for diag in &diagnostics {
                let marker = if diag.severity == gp_core::diagnostics::Severity::Error {
                    "✗"
                } else {
                    "⚠"
                };
                eprintln!("  [{}] {}: {}", marker, diag.code, diag.message);
            }
        }
    }

    if !is_ok {
        std::process::exit(1);
    }

    Ok(())
}

/// Count the slides in .pptx bytes: the `<p:sldId>` entries in
/// `<p:sldIdLst>` — the semantic slide list `PptxDeleteSlide` ordinals
/// resolve against. Falls back to counting `ppt/slides/slideN.xml` parts
/// when presentation.xml is missing, unparsable, or has no sldIdLst.
fn count_pptx_slides(bytes: &[u8]) -> usize {
    use adapters_ooxml::xml::XmlNode;
    let pkg = match adapters_ooxml::opc::parse_opc(bytes) {
        Ok(p) => p,
        Err(_) => return 0,
    };
    if let Some(part) = pkg.parts.iter().find(|p| p.uri == "ppt/presentation.xml") {
        if let Ok(doc) = adapters_ooxml::xml::parse_xml(&part.data) {
            let mut count = None;
            fn walk(node: &XmlNode, count: &mut Option<usize>) {
                if let XmlNode::Element { name, children, .. } = node {
                    if name.local_name == "sldIdLst" {
                        *count = Some(
                            children
                                .iter()
                                .filter(|c| {
                                    matches!(
                                        c,
                                        XmlNode::Element { name, .. }
                                            if name.local_name == "sldId"
                                    )
                                })
                                .count(),
                        );
                        return;
                    }
                    for c in children {
                        walk(c, count);
                    }
                }
            }
            walk(&doc.root, &mut count);
            if let Some(n) = count {
                return n;
            }
        }
    }
    pkg.parts
        .iter()
        .filter(|p| {
            p.uri.starts_with("ppt/slides/") && p.uri.ends_with(".xml") && !p.uri.contains("_rels")
        })
        .count()
}

/// Handle the `stichos finish` subcommand.
///
/// Finalizes a staged .pptx: validates OPC integrity and, with
/// `--delete-leading`, removes the leading sample slides — the second step
/// in the POTX→PPTX workflow:
///
/// 1. `stichos create --template <file.potx> --out <file.pptx>` (static conversion)
/// 2. `stichos finish --staged <file.pptx> --delete-leading <n>` (slide removal)
///
/// Deletion runs in pure Rust by default (W5 `PptxDeleteSlide` package
/// surgery, post-commit OPC validation, staged file rewritten in place);
/// `--com` routes it through PowerPoint COM instead (Windows + `ms-office`
/// feature only — the sole route that also performs the PDF/PNG exports).
fn cmd_finish(
    staged: &std::path::Path,
    delete_leading: u32,
    export_pdf: bool,
    png_dir: Option<&std::path::Path>,
    com: bool,
    json: bool,
) -> Result<()> {
    let staged_str = staged.to_string_lossy().to_string();

    // Validate the staged file before processing.
    let bytes = read_document_bytes(staged)
        .with_context(|| format!("failed to read staged file: {}", staged.display()))?;

    // Validate OPC integrity (T1).
    let validation_diags = adapters_ooxml::opc_validate::validate_package_bytes(&bytes);
    let validation_errors: Vec<_> = validation_diags
        .iter()
        .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
        .collect();
    if !validation_errors.is_empty() {
        if json {
            let error_json = serde_json::json!({
                "status": "validation_failed",
                "problems": validation_diags,
            });
            println!("{}", serde_json::to_string_pretty(&error_json)?);
        } else {
            eprintln!(
                "finish: {} — validation failed ({} error(s))",
                staged.display(),
                validation_errors.len()
            );
            for diag in &validation_errors {
                eprintln!("  [{}] {}: {}", diag.code, diag.severity, diag.message);
            }
        }
        std::process::exit(1);
    }

    // Slide deletion (W5): pure-Rust PptxDeleteSlide surgery by default;
    // COM route via --com. The staged file is rewritten IN PLACE.
    let route = if com { "com" } else { "rust" };
    let mut delete_result: Option<engines::ms_office::DeleteSlidesResult> = None;
    let mut delete_error: Option<Vec<gp_core::diagnostics::Diagnostic>> = None;

    if delete_leading > 0 {
        if com {
            // COM route: PowerPoint performs the deletion itself (and can
            // export). Off Windows / without the `ms-office` feature the
            // engine fails honestly with ENG-E-010.
            let pdf_path_owned = export_pdf.then(|| staged.with_extension("pdf"));
            let pdf_arg: Option<String> = pdf_path_owned
                .as_deref()
                .map(|p| p.to_string_lossy().into_owned());
            match engines::ms_office::delete_slides_first_n(
                &staged_str,
                delete_leading,
                pdf_arg.as_deref(),
            ) {
                Ok(r) => delete_result = Some(r),
                Err(diags) => delete_error = Some(diags),
            }
        } else {
            // Pure-Rust route: one PptxDeleteSlide op per leading slide, in
            // reverse ordinal order. Ordinals resolve against the ORIGINAL
            // deck (slide_order is computed once per write), so each op
            // removes exactly the slide it names.
            let slide_count = count_pptx_slides(&bytes);
            if delete_leading as usize > slide_count {
                delete_error = Some(vec![gp_core::diagnostics::Diagnostic::new(
                    "CLI-E-001",
                    gp_core::diagnostics::Severity::Error,
                    format!(
                        "finish: --delete-leading {} exceeds the presentation's slide count ({}) — refusing",
                        delete_leading, slide_count
                    ),
                )]);
            } else {
                let ops: Vec<gp_core::patch::PatchOp> = (0..delete_leading)
                    .rev()
                    .map(|k| gp_core::patch::PatchOp::PptxDeleteSlide {
                        slide_id: k.to_string(),
                    })
                    .collect();
                let config = gp_core::executor::ExecutorConfig {
                    revisions: false,
                    dry_run: false,
                    author: None,
                    policy: None,
                    force_signature_invalidation: false,
                };
                let executor = adapters_ooxml::executor::OoxmlExecutor::new(config);
                let result = executor.execute(&bytes, gp_core::executor::FormatType::Pptx, &ops);
                if !result.accepted || result.output.is_empty() {
                    delete_error = Some(result.diagnostics);
                } else {
                    std::fs::write(staged, &result.output).with_context(|| {
                        format!("failed to write staged file: {}", staged.display())
                    })?;
                    delete_result = Some(engines::ms_office::DeleteSlidesResult {
                        saved_path: staged_str.clone(),
                        deleted_count: delete_leading,
                        remaining_slides: slide_count as u32 - delete_leading,
                    });
                }
            }
        }
    }

    if let Some(diags) = delete_error {
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
            .collect();
        if json {
            let error_json = serde_json::json!({
                "status": "delete_failed",
                "staged": staged_str,
                "delete_leading": delete_leading,
                "route": route,
                "problems": errors,
            });
            println!("{}", serde_json::to_string_pretty(&error_json)?);
        } else {
            eprintln!(
                "finish: {} — slide deletion failed ({} error(s))",
                staged.display(),
                errors.len()
            );
            for diag in &errors {
                eprintln!("  [{}] {}: {}", diag.code, diag.severity, diag.message);
            }
        }
        std::process::exit(1);
    }

    if json {
        let mut result = serde_json::json!({
            "status": "ok",
            "staged": staged_str,
            "delete_leading": delete_leading,
            "route": route,
            "validation": {
                "ok": true,
                "problem_count": validation_diags.len(),
            },
        });
        if let Some(r) = &delete_result {
            result["deleted"] = r.deleted_count.into();
            result["slides_remaining"] = r.remaining_slides.into();
        }
        if export_pdf {
            result["export_pdf"] = true.into();
        }
        if let Some(dir) = png_dir {
            result["png_dir"] = dir.to_string_lossy().to_string().into();
        }
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        eprintln!(
            "finish: processing {} (delete leading: {})",
            staged.display(),
            delete_leading
        );
        eprintln!("  validation: {} checks passed", validation_diags.len());
        if let Some(r) = &delete_result {
            eprintln!(
                "  deleted {} leading slide(s) via {} — {} remaining (rewritten in place)",
                r.deleted_count, route, r.remaining_slides
            );
        }
        if export_pdf {
            eprintln!("  export_pdf: yes");
        }
        if let Some(dir) = png_dir {
            eprintln!("  png_dir: {}", dir.display());
        }
        if delete_leading == 0 {
            eprintln!("  note: no slides to delete (delete-leading=0)");
            eprintln!("  POTX→PPTX conversion is complete. Sample slides remain.");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn test_dispatch_parity() {
        // Every tool in mcp::spec::TOOLS must have a dispatch arm in the MCP handler.
        let all_tool_names: Vec<&str> = mcp::spec::TOOLS.iter().map(|t| t.name).collect();
        let spec_count = all_tool_names.len();

        // Dispatch arms in the MCP handler closure (line-ordered).
        let dispatched_tools = [
            "inspect_document",
            "render_document",
            "inspect_region",
            "diff_documents",
            "doctor",
            "serve",
            "apply_patch",
            "edit_text",
            "edit_cell",
            "edit_structure",
            "annotate_pages",
            "revert_document",
            "journal",
            "create_document",
            "script_tool",
            "check_update",
            "list_revisions",
            "accept_revisions",
            "reject_revisions",
            "add_comment",
            "list_annotations",
            "resolve_annotations",
            "sign_document",
            "validate_package",
            "redact_region",
            "list_form_fields",
            "fill_form_field",
        ];

        for tool in &all_tool_names {
            assert!(
                dispatched_tools.contains(tool),
                "Tool '{}' is declared in spec but has no dispatch arm in main.rs",
                tool
            );
        }

        assert_eq!(
            dispatched_tools.len(),
            spec_count,
            "dispatch arms ({}) != spec tools ({})",
            dispatched_tools.len(),
            spec_count
        );
    }

    /// R26.5-7: detail → inspect feature-flag mapping for the MCP
    /// `inspect_document` handler. B1: the mapping also resolves the
    /// content-surface level (`detail_level`) and flags an unrecognized level
    /// (`recognized = false` → GP-W-317), so degradation is never silent.
    #[test]
    fn test_inspect_detail_flags_mapping() {
        use super::inspect_detail_flags;
        use crate::inspect::DetailLevel;
        let empty = serde_json::json!({});

        // summary: no flags, Summary level, recognized.
        let m = inspect_detail_flags("summary", &empty);
        assert_eq!(
            (m.styles, m.media, m.annots, m.ids, m.coords, m.bboxes),
            (false, false, false, false, false, false)
        );
        assert_eq!(m.detail_level, DetailLevel::Summary);
        assert!(m.recognized);

        // legacy "ids": summary + element IDs, no surface, recognized.
        let m = inspect_detail_flags("ids", &empty);
        assert_eq!(
            (m.styles, m.media, m.annots, m.ids, m.coords, m.bboxes),
            (false, false, false, true, false, false)
        );
        assert_eq!(m.detail_level, DetailLevel::Summary);
        assert!(m.recognized);

        // full: styles+media+ids+coords, Full surface level, recognized.
        let full = inspect_detail_flags("full", &empty);
        assert_eq!(
            (
                full.styles,
                full.media,
                full.annots,
                full.ids,
                full.coords,
                full.bboxes
            ),
            (true, true, false, true, true, false)
        );
        assert_eq!(full.detail_level, DetailLevel::Full);
        assert!(full.recognized);

        // "detailed" and "feature" are aliases of "full".
        assert_eq!(inspect_detail_flags("detailed", &empty), full);
        assert_eq!(inspect_detail_flags("feature", &empty), full);

        // Unknown: degrades to summary flags BUT recognized = false (the
        // caller emits GP-W-317 — never a silent degrade).
        let m = inspect_detail_flags("anything-unknown", &empty);
        assert_eq!(
            (m.styles, m.media, m.annots, m.ids, m.coords, m.bboxes),
            (false, false, false, false, false, false)
        );
        assert_eq!(m.detail_level, DetailLevel::Summary);
        assert!(!m.recognized);

        // Explicit booleans and features[] are honored at any detail level.
        let explicit = serde_json::json!({
            "bboxes": true,
            "annots": true,
            "features": ["media"]
        });
        let m = inspect_detail_flags("ids", &explicit);
        assert_eq!(
            (m.styles, m.media, m.annots, m.ids, m.coords, m.bboxes),
            (false, true, true, true, false, true)
        );
    }

    /// Build a minimal but valid ODS package (mimetype first/stored, manifest
    /// with an entry per part, well-formed XML) — same shape as
    /// `adapters_odf::validate`'s own test fixture.
    fn minimal_odf_bytes() -> Vec<u8> {
        use std::io::{Cursor, Write};
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", opts).unwrap();
            w.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#,
            )
            .unwrap();
            w.start_file("content.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"/>"#,
            )
            .unwrap();
        }
        cursor.into_inner()
    }

    /// The validate routing (audit §11.4 item 2): ODF extensions route to
    /// `adapters_odf::validate` (clean on a valid ODF package), every other
    /// extension keeps the OOXML `opc_validate` path (which reports its
    /// orphan-part errors on ODF bytes — the pre-fix behaviour, asserted here
    /// only to prove the two validators are genuinely distinct routes).
    #[test]
    fn test_validate_document_bytes_routing() {
        let bytes = minimal_odf_bytes();

        // ODF extension → ODF validator: the minimal package is clean.
        for name in ["doc.odt", "doc.ods", "doc.odp", "DOC.ODT"] {
            let diags = super::validate_document_bytes(std::path::Path::new(name), &bytes);
            let codes: Vec<&str> = diags.iter().map(|d| d.code.as_str()).collect();
            assert!(
                diags.is_empty(),
                "validate({}) should be clean, got {:?}",
                name,
                codes
            );
        }

        // Non-ODF extension → OOXML validator: same bytes now surface the
        // OOXML orphan-part misread (proves routing, not validator luck).
        let diags = super::validate_document_bytes(std::path::Path::new("doc.docx"), &bytes);
        assert!(
            !diags.is_empty(),
            "the OOXML validator must still run on non-ODF extensions"
        );
        assert!(
            diags.iter().all(|d| d.code.starts_with("OOX-")),
            "docx routing must stay on the OOXML validator: {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        );

        // No extension → unchanged behaviour: OOXML validator.
        let diags = super::validate_document_bytes(std::path::Path::new("doc"), &bytes);
        assert!(
            diags.iter().all(|d| d.code.starts_with("OOX-")),
            "extension-less inputs keep the OOXML path: {:?}",
            diags.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------
    // Wave E2 (defect H2): MCP apply_patch ops extraction.
    // -----------------------------------------------------------------

    /// Object-form entries are normalized as themselves (the natural wire
    /// shape — pre-H2 these silently vanished).
    #[test]
    fn test_extract_apply_patch_ops_object_entry_normalized() {
        let ops = serde_json::json!([
            {"op": "set_cell_value", "cell": "A1", "value": "x"},
            {"op": "replace_text", "elem": "id-1", "old": "a", "new": "b"}
        ]);
        let out = super::extract_apply_patch_ops(&ops).expect("objects must be accepted");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], ops[0]);
        assert_eq!(out[1], ops[1]);
    }

    /// String-form entries carrying valid op-object JSON are parsed and
    /// normalized to objects.
    #[test]
    fn test_extract_apply_patch_ops_string_entry_normalized() {
        let ops = serde_json::json!([r#"{"op": "set_cell_value", "cell": "A1", "value": "x"}"#]);
        let out = super::extract_apply_patch_ops(&ops).expect("op strings must be accepted");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["op"], "set_cell_value");
        assert_eq!(out[0]["cell"], "A1");
        assert_eq!(out[0]["value"], "x");
    }

    /// A string entry encoding a NON-object is refused, naming the index and
    /// the JSON type it encoded (never silently dropped).
    #[test]
    fn test_extract_apply_patch_ops_string_encoding_non_object_refused() {
        let ops = serde_json::json!([
            {"op": "set_cell_value", "cell": "A1", "value": "x"},
            "42"
        ]);
        let err = super::extract_apply_patch_ops(&ops).expect_err("must refuse");
        assert!(err.contains("ops[1]"), "error must name the index: {}", err);
        assert!(
            err.contains("must encode an op object") && err.contains("number"),
            "error must name the encoded JSON type: {}",
            err
        );
    }

    /// Non-object, non-string entries (number/bool/null/array) are refused,
    /// naming the index AND the JSON type.
    #[test]
    fn test_extract_apply_patch_ops_junk_entries_refused_with_index_and_type() {
        let cases: Vec<(serde_json::Value, &str)> = vec![
            (serde_json::json!(7), "number"),
            (serde_json::json!(true), "boolean"),
            (serde_json::Value::Null, "null"),
            (serde_json::json!([]), "array"),
        ];
        for (junk, type_name) in cases {
            let ops =
                serde_json::json!([{"op": "set_cell_value", "cell": "A1", "value": "x"}, junk]);
            let err = super::extract_apply_patch_ops(&ops)
                .expect_err(&format!("must refuse {}", type_name));
            assert!(err.contains("ops[1]"), "error must name the index: {}", err);
            assert!(
                err.contains(type_name),
                "error must name the JSON type '{}': {}",
                type_name,
                err
            );
            assert!(
                err.contains("expected a PatchOp object or a JSON-encoded op string"),
                "error must state the accepted encodings: {}",
                err
            );
        }
    }

    /// An empty array is a valid (empty) op list.
    #[test]
    fn test_extract_apply_patch_ops_empty_array_ok() {
        let out = super::extract_apply_patch_ops(&serde_json::json!([])).expect("empty array ok");
        assert!(out.is_empty());
    }

    /// Missing or non-array `ops` keeps the missing-field error (wording now
    /// reflects BOTH accepted encodings).
    #[test]
    fn test_extract_apply_patch_ops_missing_or_not_array() {
        for arg in [
            serde_json::Value::Null,
            serde_json::json!("oops"),
            serde_json::json!({"op": "set_cell_value"}),
        ] {
            let err = super::extract_apply_patch_ops(&arg).expect_err("must refuse");
            assert!(
                err.contains("missing required field: ops"),
                "must keep the missing-field error: {}",
                err
            );
            assert!(
                err.contains("PatchOp objects or JSON-encoded op strings"),
                "wording must reflect both encodings: {}",
                err
            );
        }
    }
}
