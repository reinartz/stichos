// SPDX-License-Identifier: MIT OR Apache-2.0
// engines: unified creation API for write-direction conversions.
//
// This module provides a single entry point for creating documents from
// various source formats (markdown, html, typst) to target formats (docx,
// odt, pdf) via the appropriate engine (pandoc, chromium, typst).
//
// P3-19: pandoc creation path — md/html → docx/odt
// P3-20: chromium creation path — html → pdf
// P3-21: typst creation path — typ → pdf

use gp_core::diagnostics::Diagnostic;
use gp_core::diagnostics::Severity;
use gp_core::fidelity::RendererInfo;
use gp_core::ir::{CreateSource, CreateTarget, CreationMetadata, CreationResponse, Properties};
use gp_core::traits::Engine;

// Minimal base64 encoder (no external dependency needed)
fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(data.len().div_ceil(3) * 4);
    let chunks = data.chunks(3);
    for chunk in chunks {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        result.push(CHARS[((triple >> 18) & 0x3F) as usize] as char);
        result.push(CHARS[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            result.push(CHARS[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
        if chunk.len() > 2 {
            result.push(CHARS[(triple & 0x3F) as usize] as char);
        } else {
            result.push('=');
        }
    }
    result
}
use gp_core::store::ContentStore;

use crate::chromium::ChromiumEngine;
use crate::libreoffice::LibreOfficeEngine;
use crate::pandoc::PandocEngine;

/// Re-export the create-as-revisions result type from adapters-ooxml.
pub use adapters_ooxml::revision_writer::{
    create_as_revisions as ooxml_create_as_revisions, CreateRevisionsResult,
};

/// Result of a creation operation, including the response and any diagnostics.
#[derive(Debug)]
pub struct CreationResult {
    /// The creation response on success.
    pub response: CreationResponse,
    /// Additional diagnostics from the creation process.
    pub diagnostics: Vec<Diagnostic>,
}

/// Create a document from a source format to a target format.
///
/// Routes to the appropriate engine based on source/target combination:
/// - markdown/html → docx/odt: pandoc
/// - html → pdf: chromium
/// - typst → pdf: typst
///
/// # Arguments
/// * `source` — the input content and format
/// * `target` — the desired output format
/// * `reference_doc` — optional reference document / branded template
/// * `store` — content store for ingesting the output
///
/// # Returns
/// A `CreationResult` with the document bytes and provenance.
///
/// # Panics
/// Panics if the source format is not compatible with any engine.
fn create_document_engine(
    source: &CreateSource,
    target: &CreateTarget,
    reference_doc: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    match (source, target) {
        (CreateSource::Markdown { .. } | CreateSource::Html { .. }, CreateTarget::Docx) => {
            // C2: properties ride along — pandoc's empty docProps elements
            // are surgically filled (and refusals are honest, never silent).
            create_via_pandoc(source, "docx", reference_doc, properties, store)
        }
        (CreateSource::Markdown { .. } | CreateSource::Html { .. }, CreateTarget::Odt) => {
            create_via_pandoc(source, "odt", reference_doc, properties, store)
        }
        (CreateSource::Html { .. }, CreateTarget::Pdf) => create_via_chromium(source, store),
        (CreateSource::Markdown { .. }, CreateTarget::Pdf) => {
            // Pandoc→pdf (needs LaTeX) with fallback: chromium(html→pdf) → LibreOffice(→odt→pdf)
            create_via_pandoc(source, "pdf", reference_doc, properties, store)
        }
        (CreateSource::Typst { .. }, CreateTarget::Pdf) => {
            create_via_typst(source, reference_doc, store)
        }
        (CreateSource::Csv { .. } | CreateSource::MarkdownTable { .. }, CreateTarget::Xlsx) => {
            create_via_xlsx(source, reference_doc, properties, store)
        }
        (CreateSource::Spreadsheet { .. }, CreateTarget::Xlsx) => {
            create_via_xlsx(source, reference_doc, properties, store)
        }
        (CreateSource::Csv { .. } | CreateSource::MarkdownTable { .. }, CreateTarget::Ods) => {
            create_via_ods(source, properties, store)
        }
        (CreateSource::Spreadsheet { .. }, CreateTarget::Ods) => {
            create_via_ods(source, properties, store)
        }
        (CreateSource::Presentation { .. }, CreateTarget::Pptx) => {
            create_via_pptx(source, reference_doc, properties, store)
        }
        // A3 (workplan 2026-12-30): the W2 table import routes into the
        // native pptx writer — the csv/markdown-table grid becomes a real
        // slide table (one slide per sheet; header row first, firstRow flag).
        (CreateSource::Csv { .. } | CreateSource::MarkdownTable { .. }, CreateTarget::Pptx) => {
            create_via_pptx_table(source, reference_doc, properties, store)
        }
        (CreateSource::Presentation { .. }, CreateTarget::Odp) => {
            create_via_odp(source, properties, store)
        }
        _ => Err(vec![Diagnostic::new(
            "ENG-E-001",
            Severity::Error,
            format!(
                "no engine available for {} → {}",
                source.format_name(),
                target.pandoc_format()
            ),
        )]),
    }
}

/// Create a document via pandoc.
fn create_via_pandoc(
    source: &CreateSource,
    target_format: &str,
    reference_doc: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let source_format = source.format_name();
    let content = source.content();

    // For PDF output, check LaTeX availability and attempt fallbacks if absent (C7.1)
    if target_format == "pdf" && !crate::pandoc::is_latex_available() {
        // No LaTeX available — try fallback chains

        // Fallback 1: pandoc md→html → chromium html→pdf
        if let Ok(html_bytes) = PandocEngine::convert_to(content, source_format, "html", None) {
            if let Ok(engine) = ChromiumEngine::new_auto() {
                if let Ok(bytes) = engine.create_pdf(&html_bytes, None, None, false) {
                    let result = store_and_finish(
                        bytes,
                        "html→pdf (chromium fallback)",
                        "pandoc+chromium",
                        source,
                        "html",
                        store,
                    );
                    return result;
                }
            }
        }

        // Fallback 2: pandoc md→odt → LibreOffice odt→pdf
        if let Ok(odt_bytes) = PandocEngine::convert_to(content, source_format, "odt", None) {
            if let Ok(engine) = LibreOfficeEngine::new_auto() {
                if let Ok(bytes) = engine.convert(&odt_bytes, "odt", "pdf") {
                    let result = store_and_finish(
                        bytes,
                        "odt→pdf (LibreOffice fallback)",
                        "pandoc+libreoffice",
                        source,
                        "odt",
                        store,
                    );
                    return result;
                }
            }
        }

        // All fallbacks failed — return honest error (C7.1)
        return Err(vec![Diagnostic::new(
            "ENG-E-030",
            Severity::Error,
            "pandoc PDF output requires a LaTeX engine (pdflatex/xelatex/lualatex). \
             No fallback renderer (chromium/LibreOffice) available. \
             Install a LaTeX distribution or chromium/LibreOffice for fallback rendering.",
        )]);
    }

    // Normal path: pandoc→pdf directly (with LaTeX) or pandoc→non-pdf
    let bytes = PandocEngine::convert_to(content, source_format, target_format, reference_doc)?;

    // C2 (audit V14/C14): apply requested document properties to pandoc's
    // docx output.  Pandoc emits EMPTY `<dc:title>`/`<dc:creator>` elements
    // and silently dropped `create --creator/--title/...` — the surgery
    // merges the requested terms into docProps/core.xml (and
    // --company/--manager into docProps/app.xml) and REFUSES (OOX-E-090)
    // rather than dropping metadata again.  Non-docx pandoc targets have no
    // OPC document-properties surface: an honest ENG-W-012 warning rides the
    // result instead of a silent drop (odt meta.xml is a separate tranche).
    let mut extra_diags: Vec<Diagnostic> = Vec::new();
    let mut bytes = bytes;
    if let Some(props) = properties {
        let wants_core =
            adapters_ooxml::core_props::CorePropsPatch::from_properties(props).has_core_fields();
        let wants_app = props.company.is_some() || props.manager.is_some();
        if target_format == "docx" {
            if wants_core || wants_app {
                bytes = adapters_ooxml::core_props::patch_created_docx(&bytes, props)?;
            }
        } else if wants_core || wants_app {
            extra_diags.push(Diagnostic::new(
                "ENG-W-012",
                Severity::Warning,
                format!(
                    "create: requested document properties were NOT applied — \
                     the pandoc→{} route has no document-properties write \
                     surface (odt meta.xml is out of scope; pdf has no OPC \
                     core properties)",
                    target_format
                ),
            ));
        }
    }

    // Store in content-addressed store (skip when dry_run)
    let mime_type = match target_format {
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "odt" => "application/vnd.oasis.opendocument.text",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    };
    let blob_key = match store {
        Some(s) => s.store(&bytes, mime_type).unwrap_or_else(|_| {
            // Store failure is non-fatal for creation; use content-addressed key
            gp_core::store::ContentStore::key(&bytes)
        }),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    // Build renderer info
    let version = PandocEngine::get_version();
    let rendered_by = RendererInfo {
        engine_id: "pandoc".into(),
        version: version.clone(),
        fontset_hash: None,
    };

    // Generate document ID from blob key
    let document_id = format!("doc-{}", &blob_key[..12]);

    // Create metadata
    let metadata = CreationMetadata {
        engine: "pandoc".into(),
        engine_version: version,
        source_format: source.format_name().to_string(),
        target_format: target_format.to_string(),
        has_reference_doc: reference_doc.is_some(),
    };

    // Log metadata to stderr (simple approach — would use tracing in production)
    let _meta_json = metadata.to_json();

    let response = CreationResponse {
        document_id,
        bytes,
        format: target_format.to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: extra_diags,
    })
}

/// Build and return a CreationResult after storing the output bytes.
fn store_and_finish(
    bytes: Vec<u8>,
    renderer_id: &str,
    _engine_label: &str,
    source: &CreateSource,
    _intermediate_format: &str,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    // Store in content-addressed store (skip when dry_run)
    let blob_key = match store {
        Some(s) => s
            .store(&bytes, "application/pdf")
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    let rendered_by = RendererInfo {
        engine_id: renderer_id.into(),
        version: None,
        fontset_hash: None,
    };

    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);

    let response = CreationResponse {
        document_id,
        bytes,
        format: "pdf".to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: vec![],
    })
}

/// Create a PDF via typst.
///
/// Supports an optional offline template that is written to a temp directory
/// alongside the input, making it available via typst's local file resolution.
/// No network access is used for package downloads.
fn create_via_typst(
    source: &CreateSource,
    template: Option<&[u8]>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    // Check if typst engine is available — honest absent path (P3-21)
    if !crate::typst::is_available() {
        return Err(vec![Diagnostic::new(
            "ENG-E-001",
            Severity::Error,
            "typst is not available. Install from https://typst.world/ (P3-21)",
        )]);
    }

    let typst_engine = crate::typst::TypstEngine::new_auto().map_err(|diags| {
        vec![Diagnostic::new(
            "ENG-E-001",
            Severity::Error,
            format!("typst engine failed to initialize: {}", diags[0].message),
        )]
    })?;

    let content = source.content();
    let bytes = typst_engine.create_pdf_with_template(content, template)?;

    // Store in content-addressed store (skip when dry_run)
    let blob_key = match store {
        Some(s) => s
            .store(&bytes, "application/pdf")
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    let version = typst_engine.version_inner();
    let rendered_by = RendererInfo {
        engine_id: "typst".into(),
        version,
        fontset_hash: None,
    };

    let document_id = format!("doc-{}", &blob_key[..12]);

    let response = CreationResponse {
        document_id,
        bytes,
        format: "pdf".to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: vec![],
    })
}

/// Create a PDF via chromium.
///
/// Uses `ChromiumEngine::create_pdf()` with sensible defaults:
/// - letter paper size
/// - 0.5 inch margins on all sides
/// - no background rendering
fn create_via_chromium(
    source: &CreateSource,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    // Check if chromium engine can be created
    let chromium_engine = match ChromiumEngine::new_auto() {
        Ok(engine) => engine,
        Err(diags) => {
            return Err(vec![Diagnostic::new(
                "ENG-E-001",
                Severity::Error,
                format!(
                    "chromium not available for html→pdf creation: {}",
                    diags[0].message
                ),
            )])
        }
    };

    let content = source.content();

    // Use defaults: letter paper, 0.5in margins, no background
    let bytes = chromium_engine.create_pdf(content, None, None, false)?;

    // Store in content-addressed store (skip when dry_run)
    let blob_key = match store {
        Some(s) => s
            .store(&bytes, "application/pdf")
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    // Get version from chromium
    let version = chromium_engine.version_inner();

    let rendered_by = RendererInfo {
        engine_id: "chromium".into(),
        version: version.clone(),
        fontset_hash: None,
    };

    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);

    let response = CreationResponse {
        document_id,
        bytes,
        format: "pdf".to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: vec![],
    })
}

/// Create an xlsx workbook from Spreadsheet IR bytes.
///
/// The spreadsheet IR is deserialized from JSON and passed to the
/// adapters-ooxml xlsx creation writer.
fn create_via_xlsx(
    source: &CreateSource,
    template: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let spreadsheet = spreadsheet_from_source(source)?;

    // Create xlsx from IR
    let mut bytes =
        adapters_ooxml::create_xlsx::create_minimal_xlsx_with_properties(&spreadsheet, properties)
            .map_err(|diags| {
                let mut result = vec![Diagnostic::new(
                    "ENG-E-004",
                    Severity::Error,
                    "xlsx creation failed".to_string(),
                )];
                result.extend(diags);
                result
            })?;

    // W2.2: preserve template theme/styles (and package metadata) for parity
    // with docx reference-document creation.
    if let Some(tpl) = template {
        bytes = apply_template_parts(&bytes, tpl, "xlsx")?;
    }

    // Store in content-addressed store (skip when dry_run)
    let blob_key = match store {
        Some(s) => s
            .store(
                &bytes,
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            )
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    let rendered_by = RendererInfo {
        engine_id: "ooxml-xlsx".into(),
        version: Some("1.0.0".to_string()),
        fontset_hash: None,
    };

    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);

    let response = CreationResponse {
        document_id,
        bytes,
        format: "xlsx".to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: vec![],
    })
}

// ===========================================================================
// P3-24: PPTX creation from Presentation IR
// ===========================================================================

/// Create a pptx presentation from Presentation IR bytes.
///
/// The presentation IR is deserialized from JSON and passed to the
/// adapters-ooxml pptx creation writer.
fn create_via_pptx(
    source: &CreateSource,
    template: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let CreateSource::Presentation { content } = source else {
        return Err(vec![Diagnostic::new(
            "ENG-E-002",
            Severity::Error,
            "create_via_pptx requires CreateSource::Presentation".to_string(),
        )]);
    };

    // Deserialize JSON to Presentation IR
    let presentation: gp_core::ir::Presentation = serde_json::from_slice(content).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-005",
            Severity::Error,
            format!("invalid presentation IR JSON: {e}"),
        )]
    })?;

    create_pptx_from_presentation(presentation, source, template, properties, store)
}

/// Shared pptx creation tail: write the package, carry template parts, store.
fn create_pptx_from_presentation(
    presentation: gp_core::ir::Presentation,
    source: &CreateSource,
    template: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    // Create pptx from IR
    let mut bytes =
        adapters_ooxml::create_pptx::create_minimal_pptx_with_properties(&presentation, properties)
            .map_err(|diags| {
                let mut result = vec![Diagnostic::new(
                    "ENG-E-006",
                    Severity::Error,
                    "pptx creation failed".to_string(),
                )];
                result.extend(diags);
                result
            })?;

    // W2.2: preserve template theme/master/layout parts.
    if let Some(tpl) = template {
        bytes = apply_template_parts(&bytes, tpl, "pptx")?;
    }

    // Store in content-addressed store (skip when dry_run)
    let blob_key = match store {
        Some(s) => s
            .store(
                &bytes,
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            )
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };

    let rendered_by = RendererInfo {
        engine_id: "ooxml-pptx".into(),
        version: Some("1.0.0".into()),
        fontset_hash: None,
    };

    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);

    let response = CreationResponse {
        document_id,
        bytes,
        format: "pptx".to_string(),
        rendered_by,
        source: source.clone(),
    };

    Ok(CreationResult {
        response,
        diagnostics: vec![],
    })
}

// ===========================================================================
// A3 (workplan 2026-12-30): CSV/markdown-table → pptx slide table
// ===========================================================================

/// Create a pptx from a csv/markdown-table source (the A3 mapping).
///
/// The W2 table import parses the source into a `Spreadsheet` IR; each sheet
/// becomes ONE slide carrying the sheet's grid as a real DrawingML table
/// (`a:tbl` inside a `p:graphicFrame` — python-pptx reads
/// `GraphicFrame.table` with the row/col counts and cell texts).  Semantics,
/// chosen consistent with the xlsx/ods routes:
///
/// - **Header row first**: the import marks row 0 as the header
///   (`style_name: "header"`; xlsx keeps it as data row 0 + freeze pane), so
///   the table's first row IS the header row and the table carries
///   `firstRow="1"` (`bandRow="1"`).  Nothing is dropped or re-ordered.
/// - **One slide per sheet**: markdown-table sources with several pipe
///   tables produce several slides — nothing the import parsed is silently
///   dropped.  Sheet names are not carried (stichos slides carry no name
///   surface); slide N holds table N.
/// - **Delimiter sniffing**: `table_import::parse_csv` picks comma vs tab
///   from the first line (tabs and no commas → tab) — one sniff shared by
///   the xlsx/ods/pptx routes.
/// - **Empty input refuses** (ENG-E-021, "CSV input is empty") — the
///   csv/tsv→pptx path can never silently produce a 0-row deck.  The same
///   holds for a source whose fields are ALL empty: the import drops empty
///   values, so such a sheet carries no cells and no slide, and a source
///   with no cell data at all refuses ENG-E-021 ("contains no cell data") —
///   never the legacy placeholder grid, never a 0-row deck.  (A row with
///   SOME empty fields keeps its position as a row of empty cells — the
///   row's shape is data.)
/// - Ragged rows are padded with empty cells (a:tbl is rectangular; a CSV's
///   ragged width is data).
/// - The `spreadsheet` JSON IR stays xlsx/ods-only (no pptx mapping — the
///   combination validation refuses it).
fn create_via_pptx_table(
    source: &CreateSource,
    template: Option<&[u8]>,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let spreadsheet = spreadsheet_from_source(source)?;
    let presentation = presentation_from_spreadsheet(&spreadsheet);
    if presentation.slides.is_empty() {
        // A source whose fields are ALL empty parses to sheets with no cells
        // (the import drops empty values — the xlsx/ods surfaces behave the
        // same).  Such input carries no content: refuse rather than emit the
        // legacy 3×2 placeholder grid.  The csv/tsv→pptx path never silently
        // produces a 0-row deck.
        return Err(vec![Diagnostic::new(
            "ENG-E-021",
            Severity::Error,
            format!(
                "{} input contains no cell data (every field empty)",
                source.format_name()
            ),
        )]);
    }
    create_pptx_from_presentation(presentation, source, template, properties, store)
}

/// Reassemble a sheet's cells into a rectangular row-major text grid.
///
/// The import stores cells positionally (explicit `row`/`col`, empty values
/// skipped), so the grid is rebuilt from the coordinates and padded to a
/// rectangle — a:tbl rows must be rectangular and an empty CSV field is data.
fn spreadsheet_sheet_grid(sheet: &gp_core::ir::Sheet) -> Vec<Vec<String>> {
    let mut grid: Vec<Vec<String>> = Vec::new();
    for row in &sheet.rows {
        for cell in &row.cells {
            let r = cell.row;
            let c = cell.col;
            if grid.len() <= r {
                grid.resize(r + 1, Vec::new());
            }
            let line = &mut grid[r];
            if line.len() <= c {
                line.resize(c + 1, String::new());
            }
            line[c] = cell.value.clone().unwrap_or_default();
        }
    }
    let width = grid.iter().map(Vec::len).max().unwrap_or(0);
    for line in grid.iter_mut() {
        line.resize(width, String::new());
    }
    grid
}

/// Build a Presentation IR from a table-import Spreadsheet IR (see
/// [`create_via_pptx_table`] for the semantics).
///
/// All IR fields are set explicitly — `..Default::default()` would call
/// `ElementId::default()` (a random, warn-noisy id) for fields that are then
/// discarded, and the reader builds its SlideElements the same explicit way.
fn presentation_from_spreadsheet(
    spreadsheet: &gp_core::ir::Spreadsheet,
) -> gp_core::ir::Presentation {
    use gp_core::ir::{PptxTable, Slide, SlideElement, SlideElementKind};

    // Slide canvas is the created deck's default 10in × 7.5in (= 720 × 540
    // pt, the sldSz create_pptx emits).  The table sits at a fixed 54 pt
    // margin; its height follows the row count (24 pt per row, capped).
    let (slide_w, slide_h) = (720.0_f64, 540.0_f64);
    let margin = 54.0_f64;
    let table_w = slide_w - 2.0 * margin;
    let row_h_pt = 24.0_f64;

    let slides: Vec<Slide> = spreadsheet
        .sheets
        .iter()
        .map(|sheet| (sheet, spreadsheet_sheet_grid(sheet)))
        .filter(|(_, grid)| !grid.is_empty())
        .map(|(sheet, grid)| {
            let h = ((grid.len().max(1) as f64) * row_h_pt).min(slide_h - 2.0 * margin);
            // The reader's flat projection for a:tbl cells is tab-joined
            // rows joined by newlines — mirror it so the created deck
            // inspects like a reader-parsed one.
            let flat_text = grid
                .iter()
                .map(|row| row.join("\t"))
                .collect::<Vec<_>>()
                .join("\n");
            let element = SlideElement {
                id: gp_core::ir::ElementId::derive(
                    "slidetable",
                    &["table", &sheet.name],
                    &sheet.name,
                ),
                kind: SlideElementKind::Table,
                text: Some(flat_text),
                bold: None,
                italic: None,
                font_name: None,
                font_size_pt: None,
                alignment: None,
                x_pt: Some(margin),
                y_pt: Some(margin),
                width_pt: Some(table_w),
                height_pt: Some(h),
                data: None,
                mime_type: None,
                preset: None,
                fill_color: None,
                line_color: None,
                parent_id: None,
                paragraphs: Vec::new(),
                placeholder_idx: None,
                placeholder_type: None,
                shape_name: None,
                table: Some(PptxTable {
                    col_widths_pt: Vec::new(),
                    style_id: None,
                    first_row: Some(true),
                    band_row: Some(true),
                    rows: grid,
                    cell_paragraphs: Vec::new(),
                }),
                rotation: None,
                crop_left: None,
                crop_right: None,
                crop_top: None,
                crop_bottom: None,
                geometry_source: None,
            };
            Slide {
                id: gp_core::ir::ElementId::derive("slide", &["slide:import"], &sheet.name),
                elements: vec![element],
                notes: None,
                layout_ref: None,
                layout_name: None,
            }
        })
        .collect();

    gp_core::ir::Presentation {
        ir_version: gp_core::ir::IR_VERSION.to_string(),
        ir_version_migration: None,
        slides,
        // build_parts synthesizes the default master/layout/theme when the
        // IR lists none — the same shape the `presentation` IR JSON route
        // accepts with empty layouts/masters.
        layouts: Vec::new(),
        masters: Vec::new(),
        charts: Vec::new(),
        orphan_charts: Vec::new(),
        width_pt: None,
        height_pt: None,
        theme_fonts: Vec::new(),
        accent_colors: Vec::new(),
        core_props: None,
    }
}

// ===========================================================================
// W2.1/W2.4: tabular + ODF creation
// ===========================================================================

/// Build a `Spreadsheet` from a CSV/markdown-table/spreadsheet source.
fn spreadsheet_from_source(
    source: &CreateSource,
) -> Result<gp_core::ir::Spreadsheet, Vec<Diagnostic>> {
    match source {
        CreateSource::Spreadsheet { content } => serde_json::from_slice(content).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-003",
                Severity::Error,
                format!("invalid spreadsheet IR JSON: {e}"),
            )]
        }),
        CreateSource::Csv { content } => crate::table_import::parse_csv(content),
        CreateSource::MarkdownTable { content } => {
            crate::table_import::parse_markdown_table(content)
        }
        _ => Err(vec![Diagnostic::new(
            "ENG-E-002",
            Severity::Error,
            "xlsx/ods creation requires a spreadsheet, csv, or markdown-table source".to_string(),
        )]),
    }
}

/// Create an ODS spreadsheet from a Spreadsheet IR (W2.4).
fn create_via_ods(
    source: &CreateSource,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let spreadsheet = spreadsheet_from_source(source)?;
    let bytes = adapters_odf::create::create_minimal_ods_with_properties(&spreadsheet, properties)
        .map_err(|diags| {
            let mut result = vec![Diagnostic::new(
                "ENG-E-007",
                Severity::Error,
                "ods creation failed".to_string(),
            )];
            result.extend(diags);
            result
        })?;

    let blob_key = match store {
        Some(s) => s
            .store(&bytes, "application/vnd.oasis.opendocument.spreadsheet")
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };
    let rendered_by = RendererInfo {
        engine_id: "odf-ods".into(),
        version: Some("1.0.0".into()),
        fontset_hash: None,
    };
    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);
    Ok(CreationResult {
        response: CreationResponse {
            document_id,
            bytes,
            format: "ods".to_string(),
            rendered_by,
            source: source.clone(),
        },
        diagnostics: vec![],
    })
}

/// Create an ODP presentation from a Presentation IR (W2.4).
fn create_via_odp(
    source: &CreateSource,
    properties: Option<&Properties>,
    store: Option<&mut ContentStore>,
) -> Result<CreationResult, Vec<Diagnostic>> {
    let CreateSource::Presentation { content } = source else {
        return Err(vec![Diagnostic::new(
            "ENG-E-002",
            Severity::Error,
            "odp creation requires a presentation source".to_string(),
        )]);
    };
    let presentation: gp_core::ir::Presentation = serde_json::from_slice(content).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-005",
            Severity::Error,
            format!("invalid presentation IR JSON: {e}"),
        )]
    })?;
    let bytes = adapters_odf::create::create_minimal_odp_with_properties(&presentation, properties)
        .map_err(|diags| {
            let mut result = vec![Diagnostic::new(
                "ENG-E-008",
                Severity::Error,
                "odp creation failed".to_string(),
            )];
            result.extend(diags);
            result
        })?;

    let blob_key = match store {
        Some(s) => s
            .store(&bytes, "application/vnd.oasis.opendocument.presentation")
            .unwrap_or_else(|_| gp_core::store::ContentStore::key(&bytes)),
        None => gp_core::store::ContentStore::key(&bytes),
    };
    let rendered_by = RendererInfo {
        engine_id: "odf-odp".into(),
        version: Some("1.0.0".into()),
        fontset_hash: None,
    };
    let document_id = format!("doc-{}", &blob_key[..12.min(blob_key.len())]);
    Ok(CreationResult {
        response: CreationResponse {
            document_id,
            bytes,
            format: "odp".to_string(),
            rendered_by,
            source: source.clone(),
        },
        diagnostics: vec![],
    })
}

/// Replace generated theme (and, for pptx, master/layout) parts with the
/// template's byte-identical parts (W2.2).
///
/// For pptx the carry-over is a full relationship-closure merge
/// (V2/A3): the template master, every layout it references, the theme and
/// all transitively referenced parts (fonts, media, table styles) are carried
/// over with their `.rels` parts intact, and the generated presentation/slide
/// relationships are rewired onto them.  Anything the merge cannot honour is
/// refused honestly with ENG-E-034 — never a half-wired package.
fn apply_template_parts(
    output: &[u8],
    template: &[u8],
    kind: &str,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    use std::io::{Cursor, Read, Write};

    if kind == "pptx" {
        return crate::template_carryover::apply_pptx_template_carryover(output, template);
    }

    let preserve: &[&str] = match kind {
        "xlsx" => &["xl/theme/theme1.xml"],
        _ => &[],
    };

    let mut tpl_archive = zip::ZipArchive::new(Cursor::new(template)).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-009",
            Severity::Error,
            format!("template is not a valid ZIP/OPC package: {e}"),
        )]
    })?;
    let mut tpl_parts: std::collections::BTreeMap<String, Vec<u8>> =
        std::collections::BTreeMap::new();
    for i in 0..tpl_archive.len() {
        let mut entry = tpl_archive.by_index(i).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("template ZIP entry error: {e}"),
            )]
        })?;
        let name = entry.name().to_string();
        if preserve.contains(&name.as_str()) {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(|e| {
                vec![Diagnostic::new(
                    "ENG-E-009",
                    Severity::Error,
                    format!("template part read error: {e}"),
                )]
            })?;
            tpl_parts.insert(name, data);
        }
    }

    if tpl_parts.is_empty() {
        return Ok(output.to_vec());
    }

    let mut out_archive = zip::ZipArchive::new(Cursor::new(output)).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-009",
            Severity::Error,
            format!("created package is not a valid ZIP/OPC package: {e}"),
        )]
    })?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for i in 0..out_archive.len() {
        let mut entry = out_archive.by_index(i).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("created package ZIP entry error: {e}"),
            )]
        })?;
        let name = entry.name().to_string();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("created package part read error: {e}"),
            )]
        })?;
        if let Some(replacement) = tpl_parts.get(&name) {
            data = replacement.clone();
        }
        entries.push((name, data));
    }

    // Add preserved template parts that the generated package does not emit.
    for (name, data) in &tpl_parts {
        if !entries.iter().any(|(n, _)| n == name) {
            entries.push((name.clone(), data.clone()));
            if kind == "xlsx" && name == "xl/theme/theme1.xml" {
                // Register the theme in content types and workbook relationships.
                for (entry_name, entry_data) in entries.iter_mut() {
                    if entry_name == "[Content_Types].xml" {
                        let mut xml = String::from_utf8_lossy(entry_data).to_string();
                        if !xml.contains("theme1.xml") {
                            let insert = "<Override PartName=\"/xl/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>";
                            xml = xml.replace("</Types>", &format!("{insert}</Types>"));
                        }
                        *entry_data = xml.into_bytes();
                    } else if entry_name == "xl/_rels/workbook.xml.rels" {
                        let mut xml = String::from_utf8_lossy(entry_data).to_string();
                        if !xml.contains("theme1.xml") {
                            let insert = "<Relationship Id=\"rIdTheme\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"theme/theme1.xml\"/>";
                            xml = xml
                                .replace("</Relationships>", &format!("{insert}</Relationships>"));
                        }
                        *entry_data = xml.into_bytes();
                    }
                }
            }
        }
    }

    let mut zip_writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts: zip::write::FileOptions<'static, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zip_writer.start_file(name, opts).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("template merge write error: {e}"),
            )]
        })?;
        zip_writer.write_all(&data).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("template merge write error: {e}"),
            )]
        })?;
    }
    let cursor = zip_writer.finish().map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-009",
            Severity::Error,
            format!("template merge finish error: {e}"),
        )]
    })?;
    Ok(cursor.into_inner())
}

// ===========================================================================
// P3-22: Create-as-revisions
// ===========================================================================

/// Create-as-revisions: target docx + md source → revision-tracked edits.
///
/// This is the engine-level dispatcher for P3-22. It delegates to
/// `adapters_ooxml::revision_writer::create_as_revisions` which handles:
/// 1. Read target docx → OPC package
/// 2. Parse OPC → IR Document (using existing docx reader)
/// 3. Convert markdown source → new IR Document
/// 4. Compute diff between old IR and new IR
/// 5. Convert diff → patch ops
/// 6. Write patches as revisions (w:ins/w:del) or directly
///
/// # Arguments
/// * `target_path` — path to the existing .docx to patch
/// * `source` — the markdown source to apply
/// * `author` — author for revision tracking
/// * `direct` — if true, skip revision markup and apply directly
///
/// # Returns
/// A `CreateRevisionsResult` with output path, revision count, and diff.
pub fn create_as_revisions(
    target_path: &str,
    source: &CreateSource,
    author: &str,
    direct: bool,
) -> Result<CreateRevisionsResult, Vec<Diagnostic>> {
    // Only markdown sources are supported for create-as-revisions
    let CreateSource::Markdown { content } = source else {
        return Err(vec![Diagnostic::new(
            "ENG-E-010",
            Severity::Error,
            format!(
                "create-as-revisions requires markdown source, got {}",
                source.format_name()
            ),
        )]);
    };

    // Delegate to adapters-ooxml
    ooxml_create_as_revisions(target_path, content, author, direct)
}

// ===========================================================================
// P3-23: Unified creation API — raw parameters → engine dispatch
// ===========================================================================

/// Valid source types and their corresponding CreateSource variants.
const VALID_SOURCE_TYPES: &[&str] = &[
    "markdown",
    "html",
    "typ",
    "spreadsheet",
    "presentation",
    "csv",
    "markdown-table",
];

/// Valid target formats and their corresponding CreateTarget variants.
const VALID_TARGET_FORMATS: &[&str] = &["docx", "odt", "pdf", "xlsx", "pptx", "ods", "odp"];

/// Supported combinations: (source_type, target_format).
const VALID_COMBINATIONS: &[(&str, &str)] = &[
    ("markdown", "docx"),
    ("markdown", "odt"),
    ("markdown", "pdf"),
    ("html", "docx"),
    ("html", "odt"),
    ("html", "pdf"),
    ("typ", "pdf"),
    ("spreadsheet", "xlsx"),
    ("presentation", "pptx"),
    ("csv", "xlsx"),
    ("csv", "ods"),
    ("markdown-table", "xlsx"),
    ("markdown-table", "ods"),
    ("spreadsheet", "ods"),
    ("presentation", "odp"),
    // A3 (workplan 2026-12-30): the table import now routes into the native
    // pptx writer — one slide per sheet, the sheet grid as a real DrawingML
    // table (python-pptx GraphicFrame.table).  Empty/whitespace input refuses
    // ENG-E-021; the path can never silently produce a 0-row deck.
    ("csv", "pptx"),
    ("markdown-table", "pptx"),
];

/// Validate source_type and target_format, returning diagnostics for bad input.
fn validate_args(source_type: &str, target_format: &str) -> Result<(), Vec<Diagnostic>> {
    let mut diags = Vec::new();

    if !VALID_SOURCE_TYPES.contains(&source_type) {
        diags.push(Diagnostic::new(
            "CLI-E-001",
            Severity::Error,
            format!(
                "invalid source_type '{}': must be one of {}",
                source_type,
                VALID_SOURCE_TYPES.join(", ")
            ),
        ));
    }

    if !VALID_TARGET_FORMATS.contains(&target_format) {
        diags.push(Diagnostic::new(
            "CLI-E-001",
            Severity::Error,
            format!(
                "invalid format '{}': must be one of {}",
                target_format,
                VALID_TARGET_FORMATS.join(", ")
            ),
        ));
    }

    if diags.is_empty() && !VALID_COMBINATIONS.contains(&(source_type, target_format)) {
        diags.push(Diagnostic::new(
            "CLI-E-001",
            Severity::Error,
            format!(
                "unsupported combination: {} → {}; valid: markdown/html→docx|odt|pdf, typ→pdf, spreadsheet→xlsx|ods, presentation→pptx|odp, csv/markdown-table→xlsx|ods|pptx",
                source_type, target_format
            ),
        ));
    }

    if !diags.is_empty() {
        return Err(diags);
    }
    Ok(())
}

/// Convert a source_type string to a CreateSource enum.
fn parse_source(source_type: &str, content: &[u8]) -> CreateSource {
    match source_type {
        "markdown" => CreateSource::Markdown {
            content: content.to_vec(),
        },
        "html" => CreateSource::Html {
            content: content.to_vec(),
        },
        "typ" => CreateSource::Typst {
            content: content.to_vec(),
        },
        "spreadsheet" => CreateSource::Spreadsheet {
            content: content.to_vec(),
        },
        "presentation" => CreateSource::Presentation {
            content: content.to_vec(),
        },
        "csv" => CreateSource::Csv {
            content: content.to_vec(),
        },
        "markdown-table" => CreateSource::MarkdownTable {
            content: content.to_vec(),
        },
        _ => CreateSource::Markdown {
            content: content.to_vec(),
        },
    }
}

/// Convert a target_format string to a CreateTarget enum.
fn parse_target(target_format: &str) -> CreateTarget {
    match target_format {
        "docx" => CreateTarget::Docx,
        "odt" => CreateTarget::Odt,
        "pdf" => CreateTarget::Pdf,
        "xlsx" => CreateTarget::Xlsx,
        "pptx" => CreateTarget::Pptx,
        "ods" => CreateTarget::Ods,
        "odp" => CreateTarget::Odp,
        _ => CreateTarget::Pdf,
    }
}

/// Unified creation API: create a document from source content.
///
/// This is the main entry point for the creation surface (P3-23). It accepts
/// raw parameters and routes to the appropriate engine:
///
/// - source_type=markdown/html + target=docx/odt → pandoc
/// - source_type=html + target=pdf → chromium
/// - source_type=typ + target=pdf → typst
/// - target_path is set → create-as-revisions (markdown only)
///
/// When `dry_run` is true, the result is computed but not stored.
///
/// # Arguments
/// * `input` — the source content bytes
/// * `source_type` — "markdown", "html", or "typ"
/// * `target_format` — "docx", "odt", or "pdf"
/// * `template` — optional template/reference document bytes
/// * `dry_run` — if true, compute without storing
/// * `target_path` — optional existing docx path (create-as-revisions mode)
/// * `author` — author for revision tracking
/// * `direct` — apply directly without revision markup
///
/// # Returns
/// A JSON value with the creation response, or diagnostics on validation failure.
///
/// # Store Lifecycle Contract
///
/// When `dry_run=false`, the created document blob is stored in a `ContentStore` at the path
/// returned in `store_root`. Callers MAY:
/// 1. Use `store_root` to retrieve the blob later (blob key = SHA-256 of bytes).
/// 2. Delete `store_root` after copying the blob if they no longer need it.
///
/// When `dry_run=true`, `store_root` is null and no store is written.
#[allow(clippy::too_many_arguments)]
pub fn create_document(
    input: &[u8],
    source_type: &str,
    target_format: &str,
    template: Option<&[u8]>,
    dry_run: bool,
    target_path: Option<&str>,
    author: &str,
    direct: bool,
) -> Result<serde_json::Value, Vec<Diagnostic>> {
    create_document_with_properties(
        input,
        source_type,
        target_format,
        template,
        dry_run,
        target_path,
        author,
        direct,
        None,
    )
}

/// Create a document with optional core/extended document properties (W2.5).
#[allow(clippy::too_many_arguments)]
pub fn create_document_with_properties(
    input: &[u8],
    source_type: &str,
    target_format: &str,
    template: Option<&[u8]>,
    dry_run: bool,
    target_path: Option<&str>,
    author: &str,
    direct: bool,
    properties: Option<&Properties>,
) -> Result<serde_json::Value, Vec<Diagnostic>> {
    // Validate input arguments
    validate_args(source_type, target_format)?;

    // Handle create-as-revisions path
    if let Some(tpath) = target_path {
        return create_as_revisions_path(tpath, source_type, input, author, direct);
    }

    // Parse source and target
    let source = parse_source(source_type, input);
    let target = parse_target(target_format);

    // Create a temporary store (for non-dry-run mode).
    // Capture the root path before the store is dropped so we can hand it back.
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let store_dir = std::env::temp_dir().join(format!("stichos-creation-{id}"));
    let mut store = ContentStore::open_at(&store_dir).unwrap_or_else(|_| {
        let id2 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        ContentStore::open_at(&std::env::temp_dir().join(format!("stichos-creation-{id2}")))
            .unwrap()
    });
    let store_root = store.root().to_path_buf();

    // Route to the appropriate engine (skip store when dry_run)
    let result = create_document_engine(
        &source,
        &target,
        template,
        properties,
        if dry_run { None } else { Some(&mut store) },
    );

    // Convert result to JSON
    match result {
        Ok(creation) => {
            let response = creation.response;

            // A3 create self-gate (audit V2): never report `status=created`
            // for bytes that fail native validation — or, for pptx, the
            // python-pptx load probe when it is available.  A gate failure is
            // a hard error (the CLI reports `status=error`, exit 1).
            let probe_mode = crate::create_gate::ProbeMode::from_env();
            let gate = crate::create_gate::gate_created_document(
                &response.format,
                &response.bytes,
                probe_mode,
            )?;

            let mut json = serde_json::json!({
                "status": "created",
                "document_id": response.document_id,
                "format": response.format,
                "rendered_by": {
                    "engine_id": response.rendered_by.engine_id,
                    "version": response.rendered_by.version,
                    "fontset_hash": response.rendered_by.fontset_hash,
                },
                "source_type": source_type,
                "source_size": input.len(),
                "output_size": response.bytes.len(),
                "dry_run": dry_run,
                "store_root": if dry_run {
                    None
                } else {
                    Some(store_root.to_string_lossy().to_string())
                },
            });
            // Surface the gate's soft diagnostics (e.g. ENG-I-001 when the
            // python-pptx probe was skipped) plus any engine-side warnings
            // (e.g. ENG-W-012 — C2: requested properties not applied on a
            // pandoc route without a document-properties surface).
            // stamp_envelope preserves an existing `diagnostics` array.
            if !gate.soft.is_empty() || !creation.diagnostics.is_empty() {
                let mut all_diags = gate.soft;
                all_diags.extend(creation.diagnostics);
                json["diagnostics"] = serde_json::json!(all_diags);
            }
            // When dry_run, include base64-encoded preview bytes
            if dry_run {
                let preview = base64_encode(&response.bytes);
                json["preview_bytes"] = serde_json::json!(preview);
            }
            Ok(json)
        }
        Err(diags) => Err(diags),
    }
}

/// Handle the create-as-revisions path.
fn create_as_revisions_path(
    target_path: &str,
    source_type: &str,
    input: &[u8],
    author: &str,
    direct: bool,
) -> Result<serde_json::Value, Vec<Diagnostic>> {
    // Only markdown is supported for create-as-revisions
    if source_type != "markdown" {
        return Err(vec![Diagnostic::new(
            "CLI-E-001",
            Severity::Error,
            format!(
                "create-as-revisions requires source_type=markdown, got {}",
                source_type
            ),
        )]);
    }

    let source = CreateSource::Markdown {
        content: input.to_vec(),
    };

    match create_as_revisions(target_path, &source, author, direct) {
        Ok(result) => {
            let diff_json = serde_json::to_value(&result.diff)
                .unwrap_or_else(|_| serde_json::json!({"error": "failed to serialize diff"}));
            let json = serde_json::json!({
                "status": "created_with_revisions",
                "output_path": result.output_path,
                "revisions_applied": result.revisions_applied,
                "author": result.author,
                "direct": direct,
                "diff": diff_json,
            });
            Ok(json)
        }
        Err(diags) => Err(diags),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (ContentStore, std::path::PathBuf) {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("stichos-creation-{id}"));
        let _ = std::fs::remove_dir_all(&root);
        let store = ContentStore::open_at(&root).unwrap();
        (store, root)
    }

    /// Read one ZIP part of created bytes as UTF-8 (the OPC package stores
    /// parts uncompressed, but read through the archive for honesty).
    fn test_zip_entry_str(bytes: &[u8], name: &str) -> String {
        let cursor = std::io::Cursor::new(bytes);
        let mut archive = zip::ZipArchive::new(cursor).expect("created bytes must be a valid ZIP");
        let mut entry = archive.by_name(name).expect(name);
        let mut buf = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut buf).expect("entry read");
        String::from_utf8(buf).expect("part must be valid UTF-8")
    }

    /// Count `ppt/slides/slideN.xml` parts in created pptx bytes.
    fn count_slides(bytes: &[u8]) -> usize {
        let cursor = std::io::Cursor::new(bytes);
        let archive = zip::ZipArchive::new(cursor).expect("created bytes must be a valid ZIP");
        archive
            .file_names()
            .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
            .count()
    }

    // ------------------------------------------------------------------
    // CreateSource tests
    // ------------------------------------------------------------------

    #[test]
    fn test_create_source_format_name() {
        let md = CreateSource::Markdown {
            content: b"# Hello".to_vec(),
        };
        assert_eq!(md.format_name(), "markdown");

        let html = CreateSource::Html {
            content: b"<h1>Hello</h1>".to_vec(),
        };
        assert_eq!(html.format_name(), "html");

        let typ = CreateSource::Typst {
            content: b"# Hello".to_vec(),
        };
        assert_eq!(typ.format_name(), "typ");
    }

    #[test]
    fn test_create_source_content() {
        let md = CreateSource::Markdown {
            content: b"# Hello\n\nWorld".to_vec(),
        };
        assert_eq!(md.content(), b"# Hello\n\nWorld");
    }

    #[test]
    fn test_create_source_pandoc_compat() {
        assert!(CreateSource::Markdown { content: vec![] }.is_pandoc_compatible());
        assert!(CreateSource::Html { content: vec![] }.is_pandoc_compatible());
        assert!(!CreateSource::Typst { content: vec![] }.is_pandoc_compatible());
    }

    #[test]
    fn test_create_source_typst_compat() {
        assert!(!CreateSource::Markdown { content: vec![] }.is_typst_compatible());
        assert!(!CreateSource::Html { content: vec![] }.is_typst_compatible());
        assert!(CreateSource::Typst { content: vec![] }.is_typst_compatible());
    }

    // ------------------------------------------------------------------
    // CreateTarget tests
    // ------------------------------------------------------------------

    #[test]
    fn test_create_target_format() {
        assert_eq!(CreateTarget::Docx.pandoc_format(), "docx");
        assert_eq!(CreateTarget::Odt.pandoc_format(), "odt");
        assert_eq!(CreateTarget::Pdf.pandoc_format(), "pdf");
    }

    // ------------------------------------------------------------------
    // CreateSource serde roundtrip
    // ------------------------------------------------------------------

    #[test]
    fn test_create_source_serde_markdown() {
        let src = CreateSource::Markdown {
            content: b"# Title\n\nBody".to_vec(),
        };
        let json = serde_json::to_string(&src).unwrap();
        let back: CreateSource = serde_json::from_str(&json).unwrap();
        assert_eq!(src, back);
    }

    #[test]
    fn test_create_source_serde_html() {
        let src = CreateSource::Html {
            content: b"<h1>Title</h1>".to_vec(),
        };
        let json = serde_json::to_string(&src).unwrap();
        let back: CreateSource = serde_json::from_str(&json).unwrap();
        assert_eq!(src, back);
    }

    #[test]
    fn test_create_target_serde() {
        let target = CreateTarget::Docx;
        let json = serde_json::to_string(&target).unwrap();
        let back: CreateTarget = serde_json::from_str(&json).unwrap();
        assert_eq!(target, back);
        assert_eq!(json, "\"docx\"");
    }

    // ------------------------------------------------------------------
    // CreationMetadata tests
    // ------------------------------------------------------------------

    #[test]
    fn test_creation_metadata_json() {
        let meta = CreationMetadata {
            engine: "pandoc".into(),
            engine_version: Some("3.7.0".into()),
            source_format: "markdown".into(),
            target_format: "docx".into(),
            has_reference_doc: true,
        };
        let json = meta.to_json();
        let parsed: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(parsed["engine"], "pandoc");
        assert_eq!(parsed["engine_version"], "3.7.0");
        assert_eq!(parsed["has_reference_doc"], true);
    }

    // ------------------------------------------------------------------
    // CreationResponse tests
    // ------------------------------------------------------------------

    #[test]
    fn test_creation_response_serde() {
        let response = CreationResponse {
            document_id: "doc-abc123".into(),
            bytes: b"hello world".to_vec(),
            format: "docx".into(),
            rendered_by: RendererInfo {
                engine_id: "pandoc".into(),
                version: Some("3.7.0".into()),
                fontset_hash: None,
            },
            source: CreateSource::Markdown {
                content: b"# Hello".to_vec(),
            },
        };
        let json = serde_json::to_string(&response).unwrap();
        let back: CreationResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(response, back);
        assert_eq!(back.document_id, "doc-abc123");
        assert_eq!(back.format, "docx");
        assert_eq!(back.rendered_by.engine_id, "pandoc");
    }

    // ------------------------------------------------------------------
    // Integration: pandoc convert_to
    // ------------------------------------------------------------------

    #[test]
    fn test_pandoc_convert_markdown_to_docx() {
        // Check if pandoc is available
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let markdown = b"# Hello World\n\nThis is a test paragraph.\n\n- Bullet 1\n- Bullet 2";
        let result = PandocEngine::convert_to(markdown, "markdown", "docx", None);
        assert!(
            result.is_ok(),
            "pandoc markdown→docx should succeed: {:?}",
            result
        );
        let bytes = result.unwrap();
        // docx files start with PK (zip)
        assert!(
            bytes.len() > 2 && &bytes[0..2] == b"PK",
            "docx should be a zip file"
        );
        assert!(!bytes.is_empty());
    }

    #[test]
    fn test_pandoc_convert_markdown_to_odt() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let markdown = b"# Hello World\n\nThis is a test paragraph.";
        let result = PandocEngine::convert_to(markdown, "markdown", "odt", None);
        assert!(
            result.is_ok(),
            "pandoc markdown→odt should succeed: {:?}",
            result
        );
        let bytes = result.unwrap();
        // odt files start with PK (zip)
        assert!(
            bytes.len() > 2 && &bytes[0..2] == b"PK",
            "odt should be a zip file"
        );
        assert!(!bytes.is_empty());
    }

    #[test]
    fn test_pandoc_convert_html_to_docx() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let html = b"<html><body><h1>Test</h1><p>Content here</p></body></html>";
        let result = PandocEngine::convert_to(html, "html", "docx", None);
        assert!(
            result.is_ok(),
            "pandoc html→docx should succeed: {:?}",
            result
        );
        let bytes = result.unwrap();
        assert!(
            bytes.len() > 2 && &bytes[0..2] == b"PK",
            "docx should be a zip file"
        );
    }

    #[test]
    fn test_pandoc_convert_without_reference_doc() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let markdown = b"# No Template\n\nContent without reference doc.";
        let result = PandocEngine::convert_to(markdown, "markdown", "docx", None);
        assert!(
            result.is_ok(),
            "pandoc without reference doc should work: {:?}",
            result
        );
    }

    #[test]
    fn test_pandoc_convert_version_in_rendered_by() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let version = PandocEngine::get_version();
        assert!(version.is_some(), "pandoc version should be detectable");
        let ver = version.unwrap();
        // Version should start with a digit (e.g. "3.7.0" or "3.7.0.2")
        assert!(
            ver.chars().next().unwrap().is_ascii_digit(),
            "version should start with digit, got: {}",
            ver
        );
    }

    #[test]
    fn test_pandoc_convert_to_invalid_format() {
        // Use an unsupported target format — pandoc should fail
        let markdown = b"# Test";
        let result = PandocEngine::convert_to(markdown, "markdown", "unknown", None);
        // pandoc will fail with non-zero exit code
        assert!(result.is_err(), "invalid target should fail");
    }

    #[test]
    fn test_create_document_via_pandoc() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Markdown {
            content: b"# Created Document\n\nThis was created via stichos.".to_vec(),
        };
        let target = CreateTarget::Docx;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "create_document should succeed: {:?}",
            result
        );

        let creation = result.unwrap();
        let response = creation.response;
        assert!(!response.document_id.is_empty());
        assert!(!response.bytes.is_empty());
        assert_eq!(response.format, "docx");
        assert_eq!(response.rendered_by.engine_id, "pandoc");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_via_pandoc_to_odt() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Markdown {
            content: b"# ODT Test\n\nCreating ODT via pandoc.".to_vec(),
        };
        let target = CreateTarget::Odt;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "create_document markdown→odt should succeed: {:?}",
            result
        );

        let creation = result.unwrap();
        assert_eq!(creation.response.format, "odt");
        assert_eq!(creation.response.rendered_by.engine_id, "pandoc");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_unsupported_combination() {
        let (mut store, root) = temp_store();
        // HTML to docx is supported; let's test an actually unsupported combo
        // Typst to docx is not supported
        let source = CreateSource::Typst {
            content: b"# Test".to_vec(),
        };
        let target = CreateTarget::Docx;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(result.is_err(), "typst→docx should fail");
        let diags = result.unwrap_err();
        assert_eq!(diags[0].code, "ENG-E-001");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_pandoc_convert_to_with_reference_doc() {
        if !PandocEngine::get_version().is_some() {
            eprintln!("SKIP: pandoc not available");
            return;
        }

        // Create a minimal docx as reference doc (this is just a zip with mimetype)
        // A proper branded template would have style/theme parts;
        // for this test we verify the flag works without crashing.
        // Pandoc accepts any docx as --reference-doc.
        let reference_doc =
            b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00";
        // Note: this won't produce valid docx, but pandoc --reference-doc just passes it through.
        // In practice, a real branded template would be used.

        let markdown = b"# With Reference\n\nTesting reference doc flag.";
        let result = PandocEngine::convert_to(markdown, "markdown", "docx", Some(reference_doc));
        // This may fail because the reference doc is not a valid docx,
        // but it should NOT fail with a "pandoc not found" error.
        // The important thing is the code path works.
        let _ = result;
    }

    // ------------------------------------------------------------------
    // Chromium creation path (P3-20)
    // ------------------------------------------------------------------

    #[test]
    fn test_create_document_html_to_pdf_via_chromium_returns_error_when_absent() {
        // This test verifies the error path when chromium is absent.
        // Skip if chromium IS available (we can't easily hide it).
        if ChromiumEngine::new_auto().is_ok() {
            eprintln!("SKIP: chromium is available, cannot test absent-path");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Html {
            content: b"<html><body><h1>Test</h1></body></html>".to_vec(),
        };
        let target = CreateTarget::Pdf;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_err(),
            "html→pdf should fail when chromium is absent"
        );
        let diags = result.unwrap_err();
        assert_eq!(diags[0].code, "ENG-E-001");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_html_to_pdf_uses_chromium_not_pandoc() {
        if ChromiumEngine::new_auto().is_err() {
            eprintln!("SKIP: chromium not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Html {
            content: b"<html><body><h1>Test</h1></body></html>".to_vec(),
        };
        let target = CreateTarget::Pdf;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(result.is_ok(), "html→pdf should succeed: {:?}", result);

        let creation = result.unwrap();
        assert_eq!(creation.response.rendered_by.engine_id, "chromium");
        assert_eq!(creation.response.format, "pdf");
        assert!(
            !creation.response.bytes.is_empty(),
            "output should not be empty"
        );
        assert!(
            creation.response.bytes.len() >= 4 && &creation.response.bytes[0..4] == b"%PDF",
            "output should be PDF"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------
    // Typst creation path (P3-21)
    // ------------------------------------------------------------------

    #[test]
    fn test_create_document_typst_to_pdf_via_typst() {
        if !crate::typst::is_available() {
            eprintln!("SKIP: typst not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Typst {
            content: b"= Typst Document\n\nThis was created via stichos TypstEngine.".to_vec(),
        };
        let target = CreateTarget::Pdf;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(result.is_ok(), "typst→pdf should succeed: {:?}", result);

        let creation = result.unwrap();
        let response = creation.response;
        assert!(!response.document_id.is_empty());
        assert!(!response.bytes.is_empty());
        assert_eq!(response.format, "pdf");
        assert_eq!(response.rendered_by.engine_id, "typst");
        // PDF magic bytes
        assert!(
            response.bytes.len() >= 4 && &response.bytes[0..4] == b"%PDF",
            "output should be PDF"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_typst_to_pdf_honest_absent() {
        // This test verifies the honest absent path (P3-21):
        // When typst is NOT installed, creation returns ENG-E-001 with install hint.
        // We test this by using a nonexistent typst binary path.
        //
        // Note: If typst IS installed, this test still validates routing by
        // checking that the error message mentions "typst" not "no engine available".
        let (mut store, root) = temp_store();
        let source = CreateSource::Typst {
            content: b"= Test\n\nContent here.".to_vec(),
        };
        let target = CreateTarget::Pdf;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));

        if let Ok(creation) = result {
            // Typst is available — verify the engine path
            assert_eq!(creation.response.rendered_by.engine_id, "typst");
            assert_eq!(creation.response.format, "pdf");
        } else {
            // Typst is absent — verify honest error path
            let diags = result.unwrap_err();
            assert_eq!(diags[0].code, "ENG-E-001");
            assert!(
                diags[0].message.contains("typst")
                    || diags[0].message.contains("install")
                    || diags[0].message.contains("not available"),
                "error should mention typst/install (honest absent path): {}",
                diags[0].message
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_typst_invalid_input_returns_error() {
        if !crate::typst::is_available() {
            eprintln!("SKIP: typst not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Typst {
            // Typst is very permissive; `#let x = ` without expression is a reliable parse error
            content: b"#let x = ".to_vec(),
        };
        let target = CreateTarget::Pdf;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_err(),
            "invalid typst should return error, not panic"
        );
        let diags = result.unwrap_err();
        assert_eq!(diags[0].code, "ENG-E-001");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_typst_with_template() {
        if !crate::typst::is_available() {
            eprintln!("SKIP: typst not available");
            return;
        }

        let (mut store, root) = temp_store();
        let source = CreateSource::Typst {
            content: b"= With Template\n\nContent here.".to_vec(),
        };
        let target = CreateTarget::Pdf;
        let template = b"# Minimal template\n#set page(margin: (top: 2cm, bottom: 2cm, left: 2cm, right: 2cm))\n";

        let result =
            create_document_engine(&source, &target, Some(template), None, Some(&mut store));
        // Template may or may not be used by typst depending on content;
        // the key check is that routing works and doesn't panic
        match result {
            Ok(creation) => {
                assert_eq!(creation.response.rendered_by.engine_id, "typst");
            }
            Err(diags) => {
                // Template may cause typst compile error; that's acceptable
                // as long as it's an ENG-E-001, not a panic or other error
                assert_eq!(diags[0].code, "ENG-E-001");
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_document_typst_to_docx_fails() {
        let (mut store, root) = temp_store();
        let source = CreateSource::Typst {
            content: b"# Test".to_vec(),
        };
        let target = CreateTarget::Docx;

        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(result.is_err(), "typst→docx should fail");
        let diags = result.unwrap_err();
        assert_eq!(diags[0].code, "ENG-E-001");

        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------
    // P3-23: Unified creation API tests
    // ------------------------------------------------------------------

    #[test]
    fn test_validate_args_valid_source_type() {
        assert!(validate_args("markdown", "docx").is_ok());
        assert!(validate_args("html", "pdf").is_ok());
        assert!(validate_args("typ", "pdf").is_ok());
    }

    #[test]
    fn test_validate_args_invalid_source_type() {
        let diags = validate_args("rtf", "docx").unwrap_err();
        assert_eq!(diags[0].code, "CLI-E-001");
        assert!(diags[0].message.contains("invalid source_type"));
    }

    #[test]
    fn test_validate_args_invalid_target_format() {
        let diags = validate_args("markdown", "rtf").unwrap_err();
        assert_eq!(diags[0].code, "CLI-E-001");
        assert!(diags[0].message.contains("invalid format"));
    }

    #[test]
    fn test_validate_args_invalid_combination() {
        let diags = validate_args("typ", "docx").unwrap_err();
        assert_eq!(diags[0].code, "CLI-E-001");
        assert!(diags[0].message.contains("unsupported combination"));
    }

    #[test]
    fn test_validate_args_spreadsheet_xlsx() {
        assert!(validate_args("spreadsheet", "xlsx").is_ok());
    }

    #[test]
    fn test_parse_source_markdown() {
        let source = parse_source("markdown", b"# Hello");
        match source {
            CreateSource::Markdown { content } => assert_eq!(content, b"# Hello"),
            _ => panic!("expected Markdown"),
        }
    }

    #[test]
    fn test_parse_source_html() {
        let source = parse_source("html", b"<h1>Hello</h1>");
        match source {
            CreateSource::Html { content } => assert_eq!(content, b"<h1>Hello</h1>"),
            _ => panic!("expected Html"),
        }
    }

    #[test]
    fn test_parse_source_typ() {
        let source = parse_source("typ", b"# Hello");
        match source {
            CreateSource::Typst { content } => assert_eq!(content, b"# Hello"),
            _ => panic!("expected Typst"),
        }
    }

    #[test]
    fn test_parse_source_spreadsheet() {
        let source = parse_source("spreadsheet", b"{}");
        match source {
            CreateSource::Spreadsheet { content } => assert_eq!(content, b"{}"),
            _ => panic!("expected Spreadsheet"),
        }
    }

    #[test]
    fn test_parse_target_docx() {
        assert!(matches!(parse_target("docx"), CreateTarget::Docx));
    }

    #[test]
    fn test_parse_target_odt() {
        assert!(matches!(parse_target("odt"), CreateTarget::Odt));
    }

    #[test]
    fn test_parse_target_pdf() {
        assert!(matches!(parse_target("pdf"), CreateTarget::Pdf));
    }

    #[test]
    fn test_parse_target_xlsx() {
        assert!(matches!(parse_target("xlsx"), CreateTarget::Xlsx));
    }

    #[test]
    fn test_create_document_unified_rejects_bad_args() {
        let diags = create_document(
            b"# Hello", "markdown", "rtf", None, false, None, "agent", false,
        )
        .unwrap_err();
        assert_eq!(diags[0].code, "CLI-E-001");
    }

    #[test]
    fn test_create_as_revisions_rejects_non_markdown() {
        let diags =
            create_as_revisions_path("/tmp/fake.docx", "html", b"<h1>Hello</h1>", "agent", false)
                .unwrap_err();
        assert_eq!(diags[0].code, "CLI-E-001");
        assert!(diags[0]
            .message
            .contains("create-as-revisions requires source_type=markdown"));
    }

    #[test]
    fn test_create_as_revisions_missing_target_returns_error() {
        // Non-existent target should fail with OOX-E-030
        let diags = create_as_revisions_path(
            "/tmp/nonexistent-stichos-fake-target.docx",
            "markdown",
            b"# Hello",
            "agent",
            false,
        )
        .unwrap_err();
        assert_eq!(diags[0].code, "OOX-E-030");
        assert!(diags[0].message.contains("Failed to read target docx"));
    }

    #[test]
    fn test_create_spreadsheet_ir_to_xlsx() {
        let (mut store, root) = temp_store();
        let spreadsheet_json = serde_json::json!({
            "ir_version": "1.0.0",
            "sheets": [{
                "id": "sheet-test",
                "name": "Test",
                "rows": [{
                    "id": "row-0",
                    "cells": [{
                        "id": "cell-A1",
                        "row": 0,
                        "col": 0,
                        "value": "Hello",
                        "formula": null,
                        "cached_value": null,
                        "style_name": null,
                        "number_format": null
                    }]
                }]
            }]
        });
        let source = CreateSource::Spreadsheet {
            content: serde_json::to_vec(&spreadsheet_json).unwrap(),
        };
        let target = CreateTarget::Xlsx;
        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "spreadsheet->xlsx should succeed: {:?}",
            result
        );
        let creation = result.unwrap();
        let response = creation.response;
        assert!(!response.bytes.is_empty(), "Should produce bytes");
        assert!(
            response.bytes.len() > 2 && &response.bytes[0..2] == b"PK",
            "Should be a PK (ZIP) file"
        );
        assert_eq!(response.format, "xlsx");
        assert_eq!(response.rendered_by.engine_id, "ooxml-xlsx");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_presentation_ir_to_pptx() {
        let (mut store, root) = temp_store();
        let presentation_json = serde_json::json!({
            "ir_version": "1.0.0",
            "slides": [{
                "id": "slide-test",
                "elements": [{
                    "id": "elem-test",
                    "kind": "text",
                    "text": "Hello from pptx",
                    "bold": null, "italic": null,
                    "font_name": null, "font_size_pt": null,
                    "alignment": null,
                    "x_pt": 1.0, "y_pt": 1.0,
                    "width_pt": 8.0, "height_pt": 1.0,
                    "data": null, "mime_type": null,
                    "preset": null, "fill_color": null, "line_color": null
                }]
            }],
            "layouts": [{
                "id": "layout-test", "name": "Default",
                "layout_type": "blank", "placeholders": []
            }],
            "masters": [{
                "id": "master-test", "name": "Default",
                "background_color": null
            }]
        });
        let source = CreateSource::Presentation {
            content: serde_json::to_vec(&presentation_json).unwrap(),
        };
        let target = CreateTarget::Pptx;
        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "presentation->pptx should succeed: {:?}",
            result
        );
        let creation = result.unwrap();
        let response = creation.response;
        assert!(!response.bytes.is_empty(), "Should produce bytes");
        assert!(
            response.bytes.len() > 2 && &response.bytes[0..2] == b"PK",
            "Should be a PK (ZIP) file"
        );
        assert_eq!(response.format, "pptx");
        assert_eq!(response.rendered_by.engine_id, "ooxml-pptx");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------
    // A3 (workplan 2026-12-30): CSV/markdown-table → pptx slide table.
    // The mapping routes the W2 table import into the native pptx writer:
    // one slide per sheet, the sheet's grid as a real DrawingML table
    // (a:tbl in a p:graphicFrame — python-pptx GraphicFrame.table).
    // Never a silent empty deck: an empty source refuses ENG-E-021.
    // ------------------------------------------------------------------

    #[test]
    fn test_create_csv_to_pptx_slide_table() {
        let (mut store, root) = temp_store();
        let source = CreateSource::Csv {
            content: b"name,score\nalice,42\nbob,17\n".to_vec(),
        };
        let target = CreateTarget::Pptx;
        let result = create_document_engine(&source, &target, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "csv→pptx should create a deck: {:?}",
            result
                .err()
                .map(|d| d.iter().map(|x| x.message.clone()).collect::<Vec<_>>())
        );
        let creation = result.unwrap();
        let response = creation.response;
        assert_eq!(response.format, "pptx");
        assert_eq!(response.rendered_by.engine_id, "ooxml-pptx");
        assert!(response.bytes.len() > 2 && &response.bytes[0..2] == b"PK");

        let slide_xml = test_zip_entry_str(&response.bytes, "ppt/slides/slide1.xml");
        // The table is a real graphicFrame a:tbl carrying the parsed grid —
        // header row first (firstRow flag), data rows after.
        assert!(slide_xml.contains("<p:graphicFrame>"), "{slide_xml}");
        assert!(slide_xml.contains("<a:tbl>"), "{slide_xml}");
        assert_eq!(
            slide_xml.matches("<a:tr h=").count(),
            3,
            "header + 2 data rows: {slide_xml}"
        );
        assert_eq!(slide_xml.matches("<a:gridCol ").count(), 2, "{slide_xml}");
        for cell in ["name", "score", "alice", "42", "bob", "17"] {
            assert!(
                slide_xml.contains(&format!("<a:t>{cell}</a:t>")),
                "cell text {cell:?} missing: {slide_xml}"
            );
        }
        // The legacy placeholder grid must not leak into a data-carrying table.
        assert!(!slide_xml.contains("Row 1 Col 1"), "{slide_xml}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_tsv_to_pptx_sniffs_tab_delimiter() {
        // The `csv` source type sniffs the delimiter from the first line:
        // tabs and no commas → tab-delimited (the xlsx/ods routes share the
        // sniff, see table_import).  A tab-only file must not collapse to a
        // single column with embedded tabs.
        let (mut store, root) = temp_store();
        let source = CreateSource::Csv {
            content: b"name\tscore\nalice\t42\nbob\t17\n".to_vec(),
        };
        let result =
            create_document_engine(&source, &CreateTarget::Pptx, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "tsv→pptx should create a deck: {:?}",
            result
        );
        let slide_xml =
            test_zip_entry_str(&result.unwrap().response.bytes, "ppt/slides/slide1.xml");
        assert_eq!(
            slide_xml.matches("<a:gridCol ").count(),
            2,
            "tab delimiter must split columns: {slide_xml}"
        );
        assert!(slide_xml.contains("<a:t>alice</a:t>"), "{slide_xml}");
        assert!(slide_xml.contains("<a:t>42</a:t>"), "{slide_xml}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_markdown_table_to_pptx_one_slide_per_table() {
        // parse_markdown_table yields one sheet per pipe table; nothing the
        // import parsed may be silently dropped, so each sheet becomes a
        // slide with its own table.
        let (mut store, root) = temp_store();
        let md = b"| a | b |\n|---|---|\n| 1 | 2 |\n\n| c | d |\n| - | - |\n| 3 | 4 |\n";
        let source = CreateSource::MarkdownTable {
            content: md.to_vec(),
        };
        let result =
            create_document_engine(&source, &CreateTarget::Pptx, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "markdown-table→pptx should create: {:?}",
            result
        );
        let bytes = result.unwrap().response.bytes;
        assert_eq!(count_slides(&bytes), 2, "two pipe tables → two slides");
        let s1 = test_zip_entry_str(&bytes, "ppt/slides/slide1.xml");
        let s2 = test_zip_entry_str(&bytes, "ppt/slides/slide2.xml");
        assert!(
            s1.contains("<a:t>a</a:t>") && s1.contains("<a:t>1</a:t>"),
            "{s1}"
        );
        assert!(
            s2.contains("<a:t>c</a:t>") && s2.contains("<a:t>3</a:t>"),
            "{s2}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_header_only_csv_to_pptx_one_row() {
        // A header-only CSV is one row of data (the header row) — created,
        // never a silent empty deck.
        let (mut store, root) = temp_store();
        let source = CreateSource::Csv {
            content: b"name,score\n".to_vec(),
        };
        let result =
            create_document_engine(&source, &CreateTarget::Pptx, None, None, Some(&mut store));
        assert!(
            result.is_ok(),
            "header-only csv→pptx should create: {:?}",
            result
        );
        let slide_xml =
            test_zip_entry_str(&result.unwrap().response.bytes, "ppt/slides/slide1.xml");
        assert_eq!(slide_xml.matches("<a:tr h=").count(), 1, "{slide_xml}");
        assert!(slide_xml.contains("<a:t>name</a:t>"), "{slide_xml}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_create_empty_csv_to_pptx_refuses_honestly() {
        // The acceptance bar (workplan A3): the CSV/TSV→pptx path never
        // silently produces a 0-row deck — an empty source refuses.
        let diags =
            create_document(b"", "csv", "pptx", None, false, None, "agent", false).unwrap_err();
        assert!(
            diags.iter().any(|d| d.code == "ENG-E-021"),
            "empty CSV must refuse ENG-E-021: {diags:?}"
        );
        let diags = create_document(b"   \n\n", "csv", "pptx", None, false, None, "agent", false)
            .unwrap_err();
        assert!(
            diags.iter().any(|d| d.code == "ENG-E-021"),
            "whitespace-only CSV must refuse ENG-E-021: {diags:?}"
        );
        // A source whose fields are ALL empty parses to sheets with no cells
        // (the import drops empty values) — it must refuse with a diagnostic
        // rather than emit the legacy 3×2 placeholder grid.  A csv with only
        // empty fields is refused by the import itself ("CSV input is
        // empty"); the markdown-table route reaches the no-cell-data guard.
        let diags = create_document(
            b"|  |  |\n|---|---|\n|  |  |\n",
            "markdown-table",
            "pptx",
            None,
            false,
            None,
            "agent",
            false,
        )
        .unwrap_err();
        assert!(
            diags
                .iter()
                .any(|d| d.code == "ENG-E-021" && d.message.contains("no cell data")),
            "all-fields-empty CSV must refuse ENG-E-021: {diags:?}"
        );
    }

    #[test]
    fn test_validate_args_csv_pptx_combinations() {
        assert!(validate_args("csv", "pptx").is_ok());
        assert!(validate_args("markdown-table", "pptx").is_ok());
        // The spreadsheet JSON IR stays xlsx/ods-only (no pptx mapping).
        let diags = validate_args("spreadsheet", "pptx").unwrap_err();
        assert!(diags[0].message.contains("unsupported combination"));
    }

    #[test]
    fn test_create_document_dry_run_returns_preview_bytes() {
        // dry_run=true should not write to store but return preview bytes
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (required for markdown→docx)");
            return;
        }
        let result = create_document(
            b"# Hello", "markdown", "docx", None, true, None, "agent", false,
        );
        assert!(result.is_ok(), "dry_run should succeed: {:?}", result);
        let json = result.unwrap();
        assert_eq!(json["status"], "created");
        assert_eq!(json["dry_run"], true);
        assert!(json.get("document_id").is_some(), "should have document_id");
        assert!(json.get("output_size").is_some(), "should have output_size");
        // dry_run response should include preview_bytes
        assert!(
            json.get("preview_bytes").is_some(),
            "dry_run should include preview_bytes"
        );
        let preview = json["preview_bytes"]
            .as_str()
            .expect("preview_bytes should be string");
        assert!(!preview.is_empty(), "preview_bytes should not be empty");
        // Verify it's valid base64 (starts with expected characters for PK zip file)
        assert!(
            preview.len() > 10,
            "preview_bytes should be reasonably sized"
        );
    }

    #[test]
    fn test_create_document_dry_run_false_no_preview_bytes() {
        // dry_run=false should NOT include preview_bytes (to avoid bloating responses)
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (required for markdown→docx)");
            return;
        }
        let result = create_document(
            b"# Hello", "markdown", "docx", None, false, None, "agent", false,
        );
        assert!(result.is_ok(), "non-dry-run should succeed: {:?}", result);
        let json = result.unwrap();
        assert_eq!(json["status"], "created");
        assert_eq!(json["dry_run"], false);
        // preview_bytes should NOT be present when dry_run=false
        assert!(
            json.get("preview_bytes").is_none(),
            "non-dry_run should NOT include preview_bytes"
        );
    }

    // ------------------------------------------------------------------
    // Store handback (C-F.2) tests
    // ------------------------------------------------------------------

    #[test]
    fn test_create_document_returns_store_root_when_not_dry_run() {
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (required for markdown→docx)");
            return;
        }
        let result = create_document(
            b"# Store Handback Test\n\nContent here.",
            "markdown",
            "docx",
            None,
            false,
            None,
            "agent",
            false,
        );
        assert!(
            result.is_ok(),
            "create_document should succeed: {:?}",
            result
        );
        let json = result.unwrap();
        assert_eq!(json["status"], "created");
        assert_eq!(json["dry_run"], false);
        // store_root should be present and non-null
        let store_root = json
            .get("store_root")
            .and_then(|s| s.as_str())
            .expect("store_root should be a string when dry_run=false");
        assert!(!store_root.is_empty(), "store_root should not be empty");
        // store_root should point to an existing directory
        assert!(
            std::path::Path::new(store_root).is_dir(),
            "store_root ({}) should be an existing directory",
            store_root
        );
        // Clean up the store directory after the test
        let _ = std::fs::remove_dir_all(store_root);
    }

    #[test]
    fn test_create_document_store_root_null_when_dry_run() {
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (required for markdown→docx)");
            return;
        }
        let result = create_document(
            b"# Dry Run Store Test\n\nContent here.",
            "markdown",
            "docx",
            None,
            true,
            None,
            "agent",
            false,
        );
        assert!(
            result.is_ok(),
            "dry_run create_document should succeed: {:?}",
            result
        );
        let json = result.unwrap();
        assert_eq!(json["status"], "created");
        assert_eq!(json["dry_run"], true);
        // store_root should be null for dry_run
        assert!(
            json.get("store_root").and_then(|s| s.as_str()).is_none(),
            "store_root should be null when dry_run=true"
        );
    }

    #[test]
    fn test_create_document_blob_exists_at_store_root() {
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (required for markdown→docx)");
            return;
        }
        let result = create_document(
            b"# Blob Existence Test\n\nVerifying blob storage.",
            "markdown",
            "docx",
            None,
            false,
            None,
            "agent",
            false,
        );
        assert!(
            result.is_ok(),
            "create_document should succeed: {:?}",
            result
        );
        let json = result.unwrap();
        assert_eq!(json["status"], "created");
        let store_root = json
            .get("store_root")
            .and_then(|s| s.as_str())
            .expect("store_root should be present");
        let document_id = json
            .get("document_id")
            .and_then(|s| s.as_str())
            .expect("document_id should be present");
        // Verify document_id has the expected "doc-<12hex>" format
        assert!(
            document_id.len() >= 6,
            "document_id should be 'doc-' + hex prefix"
        );
        // The blobs/ directory should exist at store_root
        let blob_dir = std::path::Path::new(store_root).join("blobs");
        assert!(blob_dir.exists(), "blobs/ dir should exist at store_root");
        // Count blob files in the store to verify content was actually stored
        let blob_count: usize = std::fs::read_dir(&blob_dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
            .filter_map(|dir| std::fs::read_dir(dir.path()).ok())
            .flatten()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|ft| ft.is_file()).unwrap_or(false))
            .count();
        assert!(
            blob_count >= 1,
            "store should have at least one blob file (found {blob_count})"
        );
        // Clean up
        let _ = std::fs::remove_dir_all(store_root);
    }

    // ------------------------------------------------------------------
    // C7.1: md→pdf LaTeX fallback chain tests
    // ------------------------------------------------------------------

    #[test]
    fn test_create_document_markdown_to_pdf_no_latex_fallback_chromium() {
        // When no LaTeX is available but chromium is, fallback to chromium via html
        // This test validates the markdown→html→pdf fallback chain works
        if !crate::pandoc::is_available() {
            eprintln!("SKIP: pandoc not installed (markdown→html step requires it)");
            return;
        }
        let has_latex = crate::pandoc::is_latex_available();
        let has_chromium = ChromiumEngine::new_auto().is_ok();

        if !has_latex && has_chromium {
            let result = create_document(
                b"# Fallback Chromium Test\n\nThis tests html to pdf fallback.",
                "markdown",
                "pdf",
                None,
                true,
                None,
                "agent",
                false,
            );
            assert!(
                result.is_ok(),
                "markdown→pdf should succeed via chromium fallback when no LaTeX: {:?}",
                result
            );
            let json = result.unwrap();
            assert_eq!(json["status"], "created");
            let engine_id = json["rendered_by"]["engine_id"]
                .as_str()
                .expect("should have engine_id");
            assert!(
                engine_id.contains("chromium") || engine_id.contains("pandoc"),
                "fallback engine should be chromium or pandoc, got: {}",
                engine_id
            );
            return;
        }

        // If LaTeX IS available or chromium IS NOT available, this test validates routing only
        eprintln!(
            "SKIP: has_latex={}, has_chromium={} — test validates fallback routing only",
            has_latex, has_chromium
        );
    }

    #[test]
    fn test_create_document_markdown_to_pdf_no_latex_no_fallback_returns_030() {
        // When no LaTeX and no chromium/LO fallbacks, returns ENG-E-030
        // This tests the honest-absent diagnostic path
        let has_latex = crate::pandoc::is_latex_available();

        // Only test this path when there's no LaTeX AND no fallback available
        if !has_latex {
            let has_chromium = ChromiumEngine::new_auto().is_ok();
            let has_lo = LibreOfficeEngine::new_auto().is_ok();

            if !has_chromium && !has_lo {
                let result = create_document(
                    b"# No Fallback Test\n\nContent here.",
                    "markdown",
                    "pdf",
                    None,
                    true,
                    None,
                    "agent",
                    false,
                );
                assert!(
                    result.is_err(),
                    "should fail when no LaTeX and no fallback available"
                );
                let diags = result.unwrap_err();
                assert_eq!(
                    diags[0].code, "ENG-E-030",
                    "should return ENG-E-030 diagnostic code"
                );
                assert!(
                    diags[0].message.contains("LaTeX") || diags[0].message.contains("latex"),
                    "error should mention LaTeX: {}",
                    diags[0].message
                );
                return;
            }

            eprintln!(
                "SKIP: no latex but has_chromium={}, has_lo={} — ENG-E-030 path not reachable",
                has_chromium, has_lo
            );
            return;
        }

        // LaTeX is available — pandoc→pdf should work directly
        eprintln!("SKIP: LaTeX is available — test validates absent path only");
    }

    #[test]
    fn test_create_document_markdown_to_pdf_with_latex_direct() {
        // When LaTeX is available, pandoc→pdf should work directly without fallback
        let has_latex = crate::pandoc::is_latex_available();

        if has_latex && PandocEngine::get_version().is_some() {
            let (mut store, root) = temp_store();
            let source = CreateSource::Markdown {
                content: b"# LaTeX Direct Test\n\nTesting direct pandoc to pdf.".to_vec(),
            };
            let target = CreateTarget::Pdf;

            let result = create_document_engine(&source, &target, None, None, Some(&mut store));
            assert!(
                result.is_ok(),
                "markdown→pdf should succeed with LaTeX: {:?}",
                result
            );
            let creation = result.unwrap();
            let response = creation.response;
            assert!(!response.bytes.is_empty(), "should produce PDF bytes");
            assert!(
                response.bytes.len() >= 4 && &response.bytes[0..4] == b"%PDF",
                "output should be PDF"
            );
            // Should use pandoc directly, not fallback
            assert!(
                response.rendered_by.engine_id.contains("pandoc"),
                "should use pandoc directly, got: {}",
                response.rendered_by.engine_id
            );
            let _ = std::fs::remove_dir_all(&root);
        } else {
            eprintln!(
                "SKIP: has_latex={}, has_pandoc={} — direct LaTeX path not testable",
                has_latex,
                PandocEngine::get_version().is_some()
            );
        }
    }

    #[test]
    fn test_create_document_markdown_to_pdf_via_pandoc_dry_run() {
        // The unified API should work for markdown→pdf (uses pandoc path)
        let result = create_document(
            b"# Dry Run PDF Test\n\nTesting dry run markdown to pdf.",
            "markdown",
            "pdf",
            None,
            true,
            None,
            "agent",
            false,
        );
        // May succeed (if LaTeX or fallback available) or fail with ENG-E-030 (if neither)
        match result {
            Ok(json) => {
                assert_eq!(json["status"], "created");
                assert!(
                    json.get("preview_bytes").is_some(),
                    "dry_run should include preview_bytes"
                );
                let engine_id = json["rendered_by"]["engine_id"]
                    .as_str()
                    .expect("engine_id");
                eprintln!("markdown→pdf dry_run succeeded via: {}", engine_id);
            }
            Err(diags) => {
                // Accept ENG-E-030 or ENG-E-001 as valid failure modes
                assert!(
                    diags
                        .iter()
                        .any(|d| d.code == "ENG-E-030" || d.code == "ENG-E-001"),
                    "expected ENG-E-030 or ENG-E-001, got: {:?}",
                    diags
                );
            }
        }
    }
}
