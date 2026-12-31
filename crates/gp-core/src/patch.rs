// SPDX-License-Identifier: MIT OR Apache-2.0
//! Patch operations for IR transformation.
//!
//! This module provides the `PatchOp` enum, the `apply_op` engine function,
//! and JSON serialization support for patch operations.
//!
//! ## Supported operations
//!
//! - **Insert** — insert a new element at an anchor point.
//! - **ReplaceText** — replace text content in an element.
//! - **Delete** — remove an element from the IR.
//! - **SetRunProps** — update formatting properties on a run.
//! - **SetCellValue** — update a spreadsheet cell value.
//! - **SetCellRich** — update a spreadsheet cell's rich text runs (T2);
//!   the cell's content is replaced by a single inline rich `<is>` (A5).
//! - **SetCellStyle** — set cell styling (font/fill/border/number_format) in XLSX.
//! - **SetFreezePane** — freeze rows/columns in XLSX sheet views.
//! - **SetRowColDim** — set column width / row height / hidden state /
//!   outline level (grouping) in XLSX; 0-based indices by default (C6).
//! - **SetAutoFilter** — set the auto-filter range in XLSX; re-setting the
//!   range preserves existing filterColumn criteria (C6), and `filter_columns`
//!   writes NEW criteria (C6-closure tranche; refusals OOX-E-099).
//! - **SetConditionalFormat** — add conditional formatting rule in XLSX.
//! - **SetSheetProtection** — set sheet protection flags in XLSX.
//! - **SetPageSetup** — set page setup (orientation, paper size, margins) in XLSX.
//! - **SetCellHyperlink** — add hyperlink to an XLSX cell.
//! - **SetDefinedName** — add named ranges / defined names in XLSX workbook.
//! - **SetDataValidation** — add data validation rules to XLSX cells.
//! - **AddTable / RemoveTable** — manage ListObject tables in XLSX sheets.
//! - **AddSheet / DeleteSheet** — insert / remove worksheets in XLSX (W4).
//! - **RenameSheet / ReorderSheet** — rename / move worksheets in XLSX (W4).
//! - **CopySheet** — duplicate a worksheet (external rels only) in XLSX (W4).
//! - **SetWorkbookProtection** — workbook-level protection in XLSX (W4).
//! - **SetCellComment** — create or replace an XLSX cell comment (W4).
//! - **WriteFormula** — store a formula on a cell without evaluating it (W4).
//! - **MergeCells / UnmergeCells** — manage `<mergeCell>` entries in XLSX (W4).
//! - **InsertRows / DeleteRows / InsertCols / DeleteCols** — shift row/column
//!   structure in XLSX with ref/formula/table shifting (W4).
//! - **SortRange** — sort the rows within a range in XLSX (W4).
//! - **TrackInsert** — tracked (revisions) insert.
//! - **TrackDelete** — tracked (revisions) delete.
//! - **SetStyle** — create or modify a custom style in styles.xml (DOCX).
//! - **AssignStyle** — assign a style to a paragraph or run (DOCX).
//! - **AddHyperlink** — add a hyperlink to a paragraph or run (DOCX) or to a
//!   shape's first text run (PPTX, C3).
//! - **SetShapeProps** — set shape properties (position, size, rotation, fill, line) on PPTX shapes.
//! - **InsertPicture** — insert a picture/image into a PPTX slide.
//! - **SetSlideText** — set text content on a PPTX shape/placeholder.
//! - **SetTableCellText** — set table cell text in a PPTX table.
//! - **SetSlideNotes** — set speaker notes for a PPTX slide.
//! - **PptxAddSlide / PptxDeleteSlide / PptxDuplicateSlide / PptxMoveSlide** —
//!   slide lifecycle (add from layout, delete with cascade, duplicate, move)
//!   in PPTX (W5).
//! - **PptxAddShape / PptxDeleteShape / PptxAddTable / PptxDeleteTable /
//!   PptxAddTableRow / PptxAddTableCol / PptxSetTableCellProps /
//!   PptxAddRunText / PptxSetPictureCrop** — shape/table/text surgery in
//!   PPTX (W5 part 2).
//! - **PptxSetTableProps / PptxSetParagraphProps** — table-property (column
//!   widths, row heights, tableStyleId, firstRow/bandRow) and paragraph-
//!   property (indent level, alignment, line spacing, space before/after,
//!   buChar/buNone bullets; table-cell paragraphs addressable via
//!   `table_row`/`table_col`) parity writes in PPTX (Wave C5, audit
//!   S5/R15/R17/W11-W13; bullets + cell addressing closed by C5-remainder).
//! - **PptxAddChart** — native chart creation in PPTX (column_clustered /
//!   bar_clustered / line / pie; new chart part + graphicFrame + rel + CT
//!   override, Wave C7a, audit 03-python-pptx V11).
//! - **SetCoreProps** — merge-edit the core document properties
//!   (`docProps/core.xml`) in docx/xlsx/pptx (Wave C2); `dcterms:modified`
//!   refreshes on write; invalid operands / missing part refuse `OOX-E-090`.
//!   ODF (odt/ods/odp) merge-edits or creates `meta.xml` (alignment-audit
//!   C2); operands with no ODF equivalent refuse `ODF-E-022`.
//! - **XmlPatch** — raw-XML escape hatch (W8): set an attribute, append a
//!   well-formed fragment, or remove an element in ANY part of an OOXML
//!   package, addressed by a strict XPath subset. Policy-gated (C10),
//!   journal-visible, `validate` post-condition. OOXML-scoped: ODF refuses it
//!   honestly (`ODF-E-020`).
//!
//! ## Diagnostic codes
//!
//! - `GP-E-001` — Invalid patch operation (per C3 contract).

use crate::diagnostics::{Diagnostic, Severity};
use crate::fidelity::FidelityBudget;
use crate::ir::{ElementId, IRDocument, TaggedNode};
use serde::{Deserialize, Serialize};

/// Formatting properties for a text run.
///
/// G6 (D4 — report 04 §4.4): the four Wave-G run-prop groups extend the
/// original four fields (bold/italic/font_name/font_size_pt) toward
/// python-docx's `Font` surface.  Wire semantics follow the pre-existing
/// route discipline: a `true`/`Some(_)` field is SET (element written or
/// upserted), `false`/`None` means "don't touch" — unsetting a property is
/// out of the route's scope (same documented limit as `bold: false`).
///
/// B1 (workplan 2026-12-30): the REMAINING python-docx 1.2.0 `Font` data
/// properties ride the same op, completing the 9/27 → 27/27 coverage.  The
/// authoritative python-docx → ECMA-376 `w:rPr` mapping (python-docx 1.2.0
/// `docx.text.font.Font`; `element`/`part` are structural proxies, not data
/// props):
///
/// | python-docx `Font` prop   | ECMA `w:rPr` child            | `RunProperties` field |
/// |---------------------------|-------------------------------|-----------------------|
/// | `name`                    | `rFonts` (ascii/hAnsi/cs)     | `font_name`           |
/// | `size`                    | `sz` (half-points)            | `font_size_pt`        |
/// | `bold` / `italic`         | `b` / `i`                     | `bold` / `italic`     |
/// | `underline`               | `u` (`ST_Underline` val)      | `underline`           |
/// | `color.rgb`               | `color` (RRGGBB)              | `color`               |
/// | `highlight_color`         | `highlight` (ST_Highlight)    | `highlight`           |
/// | `strike` / `double_strike`| `strike` / `dstrike`          | `strike` / `double_strike` |
/// | `subscript`/`superscript` | `vertAlign` (schema choice)   | `vert_align`          |
/// | `small_caps` / `all_caps` | `smallCaps` / `caps`          | `small_caps` / `caps` |
/// | `shadow` / `outline`      | `shadow` / `outline`          | `shadow` / `outline`  |
/// | `emboss` / `imprint`      | `emboss` / `imprint`          | `emboss` / `imprint`  |
/// | `hidden`                  | `vanish`                      | `vanish`              |
/// | `web_hidden`              | `webHidden`                  | `web_hidden`          |
/// | `complex_script`          | `cs`                          | `complex_script`      |
/// | `cs_bold` / `cs_italic`   | `bCs` / `iCs`                 | `cs_bold` / `cs_italic` |
/// | `math` / `no_proof`       | `oMath` / `noProof`           | `math` / `no_proof`   |
/// | `rtl`                     | `rtl`                         | `rtl`                 |
/// | `snap_to_grid`            | `snapToGrid`                  | `snap_to_grid`        |
/// | `spec_vanish`             | `specVanish`                  | `spec_vanish`         |
///
/// (python-docx 1.2.0's `Font` has no settable `spacing`/`position`/
/// `character_width`/`emphasis_mark`/`w` surface — those live on other
/// proxies; `dir(Font)` minus `element`/`part` is exactly the 27 data props
/// this field set covers.)
///
/// Wire semantics: the G6 groups keep their G6 set-only `bool` contract
/// (`true` writes, `false` untouched — documented, wire-compatible).  The
/// B1 boolean fields are TRI-STATE `Option<bool>` per python-docx's own
/// model: `None` untouched, `Some(true)` writes the bare element
/// (`<w:caps/>`), `Some(false)` writes `<w:caps w:val="0"/>` — exactly what
/// python-docx's `_set_bool_prop` emits for True/False.  `underline` /
/// `color` are value-carrying upserts validated pre-mutation (an unknown
/// `ST_Underline` value or a non-RRGGBB color refuses `OOX-E-102`).
///
/// The G6/B1 fields are NESTED inside the op's `props` object, so the Wave E1
/// top-level whitelist (`OP_PAYLOAD_WHITELIST`, `set_run_props` →
/// `["elem", "props"]`) is unchanged — GP-E-012 is top-level-only by
/// documented scope, and unknown keys inside `props` stay on serde's lenient
/// handling (the pre-existing E1 scope limit).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunProperties {
    pub bold: bool,
    pub italic: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_size_pt: Option<f32>,
    /// G6 — `w:strike` (python-docx `font.strike`).  `true` writes
    /// `<w:strike/>`; `false` leaves the run untouched (set-only semantics,
    /// the `bold`/`italic` pattern).
    #[serde(default, skip_serializing_if = "skip_if_false")]
    pub strike: bool,
    /// G6 — `w:highlight w:val="…"` (python-docx `font.highlight_color`).
    /// The value is an ECMA-376 ST_Highlight name — the python-docx-
    /// compatible subset (see [`ST_HIGHLIGHT_VALUES`]); an unknown value
    /// refuses `OOX-E-102` (validated pre-mutation, never silently
    /// coerced).  `None` leaves the run untouched.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub highlight: Option<String>,
    /// G6 — `w:vertAlign w:val="superscript"|"subscript"` (python-docx
    /// `font.superscript` / `font.subscript`).  Modeled as ONE field (a
    /// CT_RPr schema choice — at most one `w:vertAlign` per run), so the
    /// "both superscript AND subscript" conflict is structurally
    /// unrepresentable; an unknown value refuses `OOX-E-102`.  `None`
    /// leaves the run untouched.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub vert_align: Option<String>,
    /// G6 — `w:smallCaps` (python-docx `font.small_caps`).  `true` writes
    /// `<w:smallCaps/>`; `false` leaves the run untouched (set-only
    /// semantics, the `bold`/`italic` pattern).
    #[serde(default, skip_serializing_if = "skip_if_false")]
    pub small_caps: bool,
    // -- B1 (workplan 2026-12-30): the remaining python-docx Font props --
    // Tri-state boolean contract (python-docx `_set_bool_prop` parity):
    // None untouched · Some(true) bare element · Some(false) val="0".
    /// B1 — `w:u w:val="…"` (python-docx `font.underline`).  The value is
    /// an `ST_Underline` name from [`ST_UNDERLINE_VALUES`] (the
    /// python-docx `WD_UNDERLINE` XML vocabulary — `True`/`False` map to
    /// `"single"`/`"none"` exactly as python-docx emits them); an unknown
    /// value refuses `OOX-E-102`.  `None` leaves the run untouched.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub underline: Option<String>,
    /// B1 — `w:color w:val="…"` (python-docx `font.color.rgb`).  The value
    /// is an RRGGBB hex string (uppercased on write, matching python-docx
    /// `RGBColor`); anything else refuses `OOX-E-102`.  Theme colors
    /// (`w:themeColor`) have no route — the wire is hex-only.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub color: Option<String>,
    /// B1 — `w:caps` (python-docx `font.all_caps`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub caps: Option<bool>,
    /// B1 — `w:dstrike` (python-docx `font.double_strike`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub double_strike: Option<bool>,
    /// B1 — `w:shadow` (python-docx `font.shadow`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub shadow: Option<bool>,
    /// B1 — `w:outline` (python-docx `font.outline`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub outline: Option<bool>,
    /// B1 — `w:emboss` (python-docx `font.emboss`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub emboss: Option<bool>,
    /// B1 — `w:imprint` (python-docx `font.imprint`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub imprint: Option<bool>,
    /// B1 — `w:vanish` (python-docx `font.hidden`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub vanish: Option<bool>,
    /// B1 — `w:webHidden` (python-docx `font.web_hidden`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub web_hidden: Option<bool>,
    /// B1 — `w:cs` (python-docx `font.complex_script`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub complex_script: Option<bool>,
    /// B1 — `w:bCs` (python-docx `font.cs_bold`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cs_bold: Option<bool>,
    /// B1 — `w:iCs` (python-docx `font.cs_italic`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cs_italic: Option<bool>,
    /// B1 — `w:oMath` (python-docx `font.math`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub math: Option<bool>,
    /// B1 — `w:noProof` (python-docx `font.no_proof`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub no_proof: Option<bool>,
    /// B1 — `w:rtl` (python-docx `font.rtl`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub rtl: Option<bool>,
    /// B1 — `w:snapToGrid` (python-docx `font.snap_to_grid`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub snap_to_grid: Option<bool>,
    /// B1 — `w:specVanish` (python-docx `font.spec_vanish`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub spec_vanish: Option<bool>,
}

impl RunProperties {
    /// B1: true when NO field is set (nothing to apply).  The ODF
    /// empty-run-props refusal consumes this — a tri-state `Some(false)`
    /// IS a real mutation (it writes `w:val="0"`), never "unset".
    pub fn is_unset(&self) -> bool {
        !self.bold
            && !self.italic
            && self.font_name.is_none()
            && self.font_size_pt.is_none()
            && !self.strike
            && self.highlight.is_none()
            && self.vert_align.is_none()
            && !self.small_caps
            && self.underline.is_none()
            && self.color.is_none()
            && self.caps.is_none()
            && self.double_strike.is_none()
            && self.shadow.is_none()
            && self.outline.is_none()
            && self.emboss.is_none()
            && self.imprint.is_none()
            && self.vanish.is_none()
            && self.web_hidden.is_none()
            && self.complex_script.is_none()
            && self.cs_bold.is_none()
            && self.cs_italic.is_none()
            && self.math.is_none()
            && self.no_proof.is_none()
            && self.rtl.is_none()
            && self.snap_to_grid.is_none()
            && self.spec_vanish.is_none()
    }
}

/// `serde(skip_serializing_if)` helper for the G6 boolean fields (omit
/// `false` so the wire stays additive-friendly).
fn skip_if_false(value: &bool) -> bool {
    !*value
}

/// G6 — the ECMA-376 ST_Highlight values accepted for
/// [`RunProperties::highlight`]: the python-docx 1.2.0-compatible subset
/// (its `WD_COLOR_INDEX.from_xml` accepts exactly these 16; ECMA also
/// enumerates `"none"`, deliberately EXCLUDED here because python-docx
/// raises `ValueError` reading it back — writing it would produce a
/// document the parity library cannot parse).  Validated pre-mutation;
/// an unknown value refuses `OOX-E-102`.
pub const ST_HIGHLIGHT_VALUES: &[&str] = &[
    "black",
    "blue",
    "cyan",
    "darkBlue",
    "darkCyan",
    "darkGray",
    "darkGreen",
    "darkMagenta",
    "darkRed",
    "darkYellow",
    "green",
    "lightGray",
    "magenta",
    "red",
    "white",
    "yellow",
];

/// G6 — the ECMA-376 ST_VerticalAlignRun values accepted for
/// [`RunProperties::vert_align`] (python-docx `font.superscript` /
/// `font.subscript` wire values).  Validated pre-mutation; an unknown
/// value refuses `OOX-E-102`.
pub const VERT_ALIGN_VALUES: &[&str] = &["superscript", "subscript"];

/// B1 — the `ST_Underline` values accepted for
/// [`RunProperties::underline`]: the python-docx 1.2.0 `WD_UNDERLINE`
/// XML vocabulary (its `from_xml` accepts exactly these 18 wire values;
/// python-docx's own True/False setters emit `"single"`/`"none"`).
/// ECMA also enumerates `wavyDoubleHeavy`, which python-docx raises
/// `ValueError` reading back — deliberately EXCLUDED here (the G6
/// highlight "none" precedent: never write a value the parity library
/// cannot parse).  Validated pre-mutation; an unknown value refuses
/// `OOX-E-102`.
pub const ST_UNDERLINE_VALUES: &[&str] = &[
    "none",
    "single",
    "words",
    "double",
    "dotted",
    "thick",
    "dash",
    "dotDash",
    "dotDotDash",
    "wave",
    "dottedHeavy",
    "dashedHeavy",
    "dashDotHeavy",
    "dashDotDotHeavy",
    "wavyHeavy",
    "dashLong",
    "wavyDouble",
    "dashLongHeavy",
];

/// G6 (D4) + B1 (workplan 2026-12-30): pre-mutation validation of the
/// [`RunProperties`] value fields.  Returns one `OOX-E-102` diagnostic per
/// invalid value (an unknown `highlight` outside [`ST_HIGHLIGHT_VALUES`],
/// an unknown `vert_align` outside [`VERT_ALIGN_VALUES`], an unknown
/// `underline` outside [`ST_UNDERLINE_VALUES`], a `color` that is not an
/// RRGGBB hex triple) — empty when the props are valid.  The docx writer
/// route and the gp-core IR path both call this so a malformed operand
/// refuses everywhere instead of writing a schema-invalid `w:val` or
/// silently dropping the field (INV-2 honesty).
pub fn validate_run_props(props: &RunProperties) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    if let Some(h) = props.highlight.as_deref() {
        if !ST_HIGHLIGHT_VALUES.contains(&h) {
            diags.push(Diagnostic::new(
                "OOX-E-102",
                Severity::Error,
                format!(
                    "set_run_props: unknown highlight color '{}' — expected one of the ECMA ST_Highlight values {:?}",
                    h, ST_HIGHLIGHT_VALUES
                ),
            ));
        }
    }
    if let Some(v) = props.vert_align.as_deref() {
        if !VERT_ALIGN_VALUES.contains(&v) {
            diags.push(Diagnostic::new(
                "OOX-E-102",
                Severity::Error,
                format!(
                    "set_run_props: unknown vertAlign value '{}' — expected one of {:?}",
                    v, VERT_ALIGN_VALUES
                ),
            ));
        }
    }
    if let Some(u) = props.underline.as_deref() {
        if !ST_UNDERLINE_VALUES.contains(&u) {
            diags.push(Diagnostic::new(
                "OOX-E-102",
                Severity::Error,
                format!(
                    "set_run_props: unknown underline value '{}' — expected one of the ECMA ST_Underline values {:?}",
                    u, ST_UNDERLINE_VALUES
                ),
            ));
        }
    }
    if let Some(c) = props.color.as_deref() {
        if !is_rrggbb(c) {
            diags.push(Diagnostic::new(
                "OOX-E-102",
                Severity::Error,
                format!(
                    "set_run_props: invalid color '{}' — expected an RRGGBB hex string",
                    c
                ),
            ));
        }
    }
    diags
}

/// B1: an RRGGBB hex color (exactly 6 ASCII hex digits).  `w:color`'s
/// `w:val` is `ST_HexColorRGB` — 6 hex digits, case-insensitive; the
/// writer uppercases to match python-docx `RGBColor`'s wire form.
fn is_rrggbb(s: &str) -> bool {
    s.len() == 6 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// A rich-text run payload for paragraph/insert operations (W3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct RichRun {
    pub text: String,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub underline: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_size_pt: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub color: Option<String>,
}

/// One custom tab stop of the `docx_set_para_props` `tab_stops` payload
/// (B7, workplan 2026-12-30 — python-docx 1.2.0
/// `ParagraphFormat.tab_stops` parity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabStop {
    /// Stop position in POINTS from the left text margin — the op's `*_pt`
    /// convention (×20 → twips on the wire; `w:tab/@w:pos` is
    /// ST_SignedTwipsMeasure, so negative outdent positions round-trip).
    pub pos_pt: f64,
    /// ECMA-376 ST_TabJc alignment: `clear` | `left` | `center` | `right`
    /// | `decimal` | `bar` | `num`.  `None` (omitted) writes `w:val="left"`
    /// — the python-docx `WD_TAB_ALIGNMENT.LEFT` default when a stop is
    /// added without an explicit alignment.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub alignment: Option<String>,
}

/// One data series of a [`PatchOp::PptxAddChart`] payload (Wave C7a, extended
/// by C7b).
///
/// Wire shape (C7a): `{"name": "Series 1", "values": [1.0, 2.0, 3.0]}`. The
/// series name becomes the chart's `<c:tx>/<c:strRef>` label (an empty name
/// emits an empty `<c:v>` — python-pptx allows unnamed series); each value
/// becomes a `<c:val>/<c:numRef>` data point.
///
/// C7b adds three OPTIONAL, serde-defaulted fields (additive — the C7a wire
/// shape is unchanged for the four original families):
/// * `x_values` — the per-series x-axis values for the scatter/bubble families
///   (`<c:ser>/<c:xVal>/<c:numRef>`). Required (and length-checked against
///   `values`) for `xy_scatter*` / `bubble*`; ignored for category charts.
/// * `bubble_sizes` — the per-point bubble diameters for the bubble family
///   (`<c:ser>/<c:bubbleSize>/<c:numRef>`). Required (and length-checked
///   against `values`) for `bubble*`; ignored otherwise.
/// * `color` — an `RRGGBB` solid fill for the series
///   (`<c:ser>/<c:spPr>/<a:solidFill>/<a:srgbClr>`); `None` leaves the series
///   to the theme's accent palette (python-pptx's default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PptxChartSeries {
    /// Series name (`<c:tx>/<c:strRef>/<c:strCache>/<c:pt>/<c:v>`).
    pub name: String,
    /// Data points (`<c:val>/<c:numRef>/<c:numCache>/<c:pt>/<c:v>` for category
    /// charts, `<c:yVal>` for scatter/bubble); the length MUST equal the op's
    /// `categories` length for category charts, or the series' `x_values` length
    /// for scatter/bubble (mismatch refuses `OOX-E-098`).
    pub values: Vec<f64>,
    /// Per-series x-axis values (scatter/bubble only; `<c:xVal>`). Additive
    /// (C7b); `None` for the C7a category families.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub x_values: Option<Vec<f64>>,
    /// Per-point bubble sizes (bubble family only; `<c:bubbleSize>`). Additive
    /// (C7b); `None` for every family except `bubble*`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bubble_sizes: Option<Vec<f64>>,
    /// Optional `RRGGBB` solid series fill (`<c:spPr>/<a:solidFill>`). Additive
    /// (C7b); `None` defers to the theme accent palette.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub color: Option<String>,
}

/// One `<filterColumn>` criterion of a [`PatchOp::SetAutoFilter`] payload
/// (C6-closure tranche — the criteria-WRITE half of the auto-filter op;
/// extended by Wave G4 with the customFilters/top10 operands).
///
/// A spec carries EXACTLY ONE criterion kind (ECMA-376 CT_FilterColumn is a
/// choice — one criterion per column), expressed by one of:
/// - `values` — the multi-select model: `{"col_id": 0, "values": ["keep",
///   "drop"]}` (the openpyxl `ws.auto_filter.add_filter_column(col_id,
///   blk_list)` shape). Each value becomes one `<filter val="…"/>` child
///   inside a single `<filters>` wrapper under the `<filterColumn
///   colId="…">` element (the ECMA-376 CT_FilterColumn layout openpyxl
///   emits). Values are XML-escaped on write.
/// - `custom_filters` (+ optional `custom_filters_and`) — the custom-filter
///   model: `{"col_id": 1, "custom_filters": [{"operator":
///   "greaterThan", "val": "5"}, {"operator": "lessThan", "val": "25"}],
///   "custom_filters_and": true}` → `<customFilters and="1"><customFilter
///   operator="…" val="…"/>…</customFilters>` (the openpyxl
///   `FilterColumn(customFilters=CustomFilters(...))` layout; openpyxl
///   serialises the `and` flag as the `and="1"/"0"` attribute, omitted when
///   unset). At most TWO conditions (ECMA CT_CustomFilters maxOccurs=2);
///   an omitted per-condition `operator` is written as `"equal"` (the
///   ECMA/openpyxl default).
/// - `top10` — the top/bottom filter: `{"col_id": 2, "top10": {"top":
///   true, "percent": false, "val": 2, "filter_val": 15.5}}` →
///   `<top10 top="1" percent="0" val="2" filterVal="15.5"/>` (the openpyxl
///   `FilterColumn(top10=Top10(...))` layout; `val` is the ECMA-376 CT_Top10
///   `@val` — the top/bottom VALUE, required; `top`/`percent`/`filter_val`
///   are emit-what-is-set — omitted attributes fall back to the ECMA
///   defaults top=true / percent=false).
///
/// Supplying no criterion kind, or more than one, refuses `OOX-E-099`
/// (a `<filterColumn>` with no criterion filters nothing; two kinds cannot
/// coexist — the schema is a choice).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFilterColumnSpec {
    /// 0-based column offset WITHIN the filter range (ECMA-376 `@colId`;
    /// `col_id: 0` is the range's first column). A `col_id` outside the
    /// range's column span refuses `OOX-E-099` when the range is parseable.
    pub col_id: usize,
    /// Multi-select filter values — one `<filter val="…"/>` each. A PRESENT
    /// but EMPTY list refuses `OOX-E-099` (a criterion with no value
    /// filters nothing and only ever signals a malformed operand); `None`
    /// (absent) defers to `custom_filters`/`top10` (G4 — at least one
    /// criterion kind is required overall).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub values: Option<Vec<String>>,
    /// Custom-filter conditions (G4) — one `<customFilter>` each, at most
    /// two (ECMA CT_CustomFilters). `None` when the column carries no
    /// `<customFilters>` operand.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub custom_filters: Option<Vec<AutoFilterCustomFilterSpec>>,
    /// The `<customFilters @and>` flag (G4): `Some(true)` writes `and="1"`
    /// (both conditions must hold), `Some(false)` writes `and="0"` (either);
    /// `None` omits the attribute (the ECMA default, false, applies —
    /// emit-what-is-set, matching openpyxl's serialisation of an unset
    /// `CustomFilters._and`). Meaningless without `custom_filters` (refuses
    /// `OOX-E-099`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub custom_filters_and: Option<bool>,
    /// The `<top10>` operand (G4) — `None` when the column carries no
    /// top/bottom filter.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub top10: Option<AutoFilterTop10Spec>,
}

/// One `<customFilter>` condition of an [`AutoFilterColumnSpec`]
/// `custom_filters` list (G4 — the openpyxl
/// `openpyxl.worksheet.filters.CustomFilter` model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFilterCustomFilterSpec {
    /// The comparison operator (ECMA ST_FilterOperator): `equal` /
    /// `lessThan` / `lessThanOrEqual` / `notEqual` / `greaterThanOrEqual` /
    /// `greaterThan`. `None` is written as `"equal"` (the ECMA/openpyxl
    /// default); any other value refuses `OOX-E-099`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub operator: Option<String>,
    /// The filter value (ECMA CT_CustomFilter `@val`; the openpyxl
    /// `CustomFilter.val`). An EMPTY value refuses `OOX-E-099` (a condition
    /// on nothing is a malformed operand — the same rationale as an empty
    /// `values` list).
    pub val: String,
}

/// The `<top10>` operand of an [`AutoFilterColumnSpec`] (G4 — the openpyxl
/// `openpyxl.worksheet.filters.Top10` model; ECMA-376 CT_Top10).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFilterTop10Spec {
    /// `Some(true)` writes `top="1"` (top-ranked), `Some(false)` writes
    /// `top="0"` (bottom-ranked); `None` omits the attribute (the ECMA
    /// default true applies — emit-what-is-set).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub top: Option<bool>,
    /// `Some(true)` writes `percent="1"` (val is a percentage), `Some(false)`
    /// writes `percent="0"` (val is an item count); `None` omits the
    /// attribute (the ECMA default false applies — emit-what-is-set).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub percent: Option<bool>,
    /// The top/bottom VALUE (ECMA CT_Top10 `@val` — the openpyxl `Top10.val`;
    /// REQUIRED, like the schema). A value ≤ 0 refuses `OOX-E-099` (a
    /// top/bottom-0 filter keeps nothing — the same malformed-operand
    /// rationale as an empty `values` list).
    pub val: f64,
    /// The optional `filterVal` attribute (ECMA CT_Top10 `@filterVal` — the
    /// openpyxl `Top10.filterVal`): the boundary cell value Excel preserves
    /// for the filter. `None` omits the attribute (Excel re-derives it).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub filter_val: Option<f64>,
}

/// A custom style to be defined in styles.xml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetStyle {
    pub style_id: String,
    pub name: String,
    pub style_type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub based_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub bold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub italic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_size_pt: Option<f32>,
}

/// The mutation kind of an [`PatchOp::XmlPatch`] raw-XML escape-hatch op (W8).
///
/// Wire names: `set_attr` / `append_child` / `remove`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XmlPatchAction {
    /// Insert or replace attributes on every matched element (`attrs` operand).
    SetAttr,
    /// Append a well-formed single-root XML fragment as the LAST child of
    /// every matched element (`xml` operand).
    AppendChild,
    /// Remove every matched element from its parent (root-element removal is
    /// refused — tree-corruption guard).
    Remove,
}

impl XmlPatchAction {
    /// The snake_case wire name of this action (for diagnostics and IDs).
    pub fn as_str(&self) -> &'static str {
        match self {
            XmlPatchAction::SetAttr => "set_attr",
            XmlPatchAction::AppendChild => "append_child",
            XmlPatchAction::Remove => "remove",
        }
    }
}

/// A single patch operation that transforms an IR document.
///
/// Each variant identifies the target element (or anchor point) and carries
/// the data needed to perform the transformation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op")]
#[serde(rename_all = "snake_case")]
pub enum PatchOp {
    /// Insert a new element at the given anchor point.
    Insert { anchor: ElementId, kind: String },
    /// Replace the text content of an element.
    ///
    /// Whole-text-replace semantics: the element's ENTIRE text becomes `new`
    /// (this op is NOT a substring replacement — the ODF route has always
    /// been substring-based and keeps its own semantics; the OOXML routes
    /// are whole-text).
    ///
    /// `old` validation (G5/D4 — report 04 §4.4; the pre-G5 routes ignored
    /// `old` entirely, so a typo'd `old` silently destroyed the element's
    /// text): a NON-EMPTY `old` must EQUAL the target element's current
    /// text — the reader-computed text of the resolved target (docx: the
    /// paragraph/run DOM text exactly as the reader computes it; pptx: the
    /// shape's `a:t` text; IR path: `alt_text`, empty when unset).  A
    /// mismatch refuses with `GP-E-013` (the message names the element id,
    /// the expected `old` and the actual current text) and nothing is
    /// written.  An EMPTY `old` is the documented unconditional-set form
    /// (validation skipped) — backward compatible with every caller that
    /// passes `old: ""` (the revision writer's diff-to-ops, the corpus
    /// sweeps, the positional `run:N` route).
    ReplaceText {
        elem: ElementId,
        old: String,
        new: String,
    },
    /// Delete an element from the IR.
    Delete { elem: ElementId },
    /// Update formatting properties on a run element.
    SetRunProps {
        elem: ElementId,
        props: RunProperties,
    },
    /// Update a spreadsheet cell value.
    SetCellValue { cell: ElementId, value: String },
    /// Set a spreadsheet cell's rich text runs (T2 — CellRichText).
    ///
    /// The op REPLACES the cell's existing content with a single inline rich
    /// string: the cell becomes `t="inlineStr"` holding ONE `<is>` with one
    /// `<r>` run per entry of `runs` (the pre-A5 writer appended a second
    /// `<is>` beside the old content — schema-invalid; audit V5).  A cell of
    /// any other content type (numeric / boolean / error / str / shared-string
    /// `t="s"`) is converted to `inlineStr` the same way; a shared-string
    /// cell's SST entry is left orphaned (harmless).
    ///
    /// Run schema → `<rPr>` mapping (see [`super::ir::CellRun`]): `bold` →
    /// `<b/>` (`Some(false)` → `<b val="0"/>`), `strikethrough` →
    /// `<strike/>` / `<strike val="0"/>`, `size` (pt) → `<sz val="…"/>`,
    /// `color` (6-digit RGB) → `<color rgb="00RRGGBB"/>` (openpyxl's ARGB
    /// convention; an 8-digit value passes through).  Italic and font name
    /// are NOT part of the run schema and are never emitted.  Run text is
    /// XML-escaped; `<t>` carries `xml:space="preserve"` when the text has
    /// leading/trailing whitespace.
    ///
    /// Honest refusals (INV-2): a cell carrying a formula (`<f>`) refuses
    /// with `OOX-E-086` (rich content would silently contradict the formula
    /// or corrupt its cached result); an unmatched element id — or an existing
    /// but empty cell, whose content creation is out of scope — refuses with
    /// `OOX-E-081`.
    SetCellRich {
        cell: ElementId,
        runs: Vec<super::ir::CellRun>,
    },
    /// Tracked (revisions) insert — used by collaboration engines.
    TrackInsert {
        anchor: ElementId,
        kind: String,
        author: String,
        timestamp: String,
    },
    /// Tracked (revisions) delete — used by collaboration engines.
    TrackDelete {
        elem: ElementId,
        author: String,
        timestamp: String,
    },
    /// Create or modify a custom style in styles.xml (DOCX).
    SetStyle {
        style_id: String,
        name: String,
        style_type: String,
        based_on: Option<String>,
        bold: Option<bool>,
        italic: Option<bool>,
        font_name: Option<String>,
        font_size_pt: Option<f32>,
    },
    /// Assign a style to a paragraph or run (DOCX).
    ///
    /// On a TABLE target (`table:<n>` or a reader-minted table id) this routes
    /// to the same `<w:tblStyle>` as `docx_add_table{style}` — the G5b table
    /// styleId/w:name resolution + `OOX-E-103` refusal apply there too.
    /// Paragraph/run targets keep the `w:pStyle` span path.
    AssignStyle { elem: ElementId, style_id: String },
    /// Add a hyperlink to a paragraph/run (DOCX) or to the first text run of
    /// a shape (PPTX, C3 — `elem` addresses a shape: cNvPr `@id`/`@name` or an
    /// IR element id; the run is resolved inside the writer).
    AddHyperlink {
        target: String,
        elem: ElementId,
        tooltip: Option<String>,
    },
    /// Set shape properties (position, size, rotation, fill, line) on a PPTX shape.
    SetShapeProps {
        slide_id: String,
        shape_id: String,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
        rotation: Option<f64>,
        fill_color: Option<String>,
        line_color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_width_pt: Option<f64>,
    },
    /// Insert a picture/image into a PPTX slide.
    InsertPicture {
        slide_id: String,
        data: Vec<u8>,
        mime_type: String,
        alt_text: Option<String>,
        x_pt: Option<f64>,
        y_pt: Option<f64>,
        width_pt: Option<f64>,
        height_pt: Option<f64>,
    },
    /// Set text content on a PPTX shape (for placeholders, text boxes).
    SetSlideText {
        slide_id: String,
        shape_id: String,
        text: String,
    },
    /// Set table cell text in a PPTX table.
    SetTableCellText {
        slide_id: String,
        table_row: usize,
        table_col: usize,
        text: String,
        bold: Option<bool>,
        italic: Option<bool>,
    },
    /// Set slide notes (speaker notes) for a PPTX slide.
    SetSlideNotes { slide_id: String, notes: String },
    /// Set cell styling (font/fill/border/alignment/number_format) in XLSX styles.xml.
    SetCellStyle {
        cell_ref: String,
        font_color: Option<String>,
        fill_color: Option<String>,
        bold: Option<bool>,
        italic: Option<bool>,
        number_format: Option<String>,
        border: Option<String>,
    },
    /// Freeze rows/columns in XLSX sheet views.
    SetFreezePane {
        sheet_name: String,
        row: usize,
        col: usize,
    },
    /// Set column width / row height / hidden state / outline level in XLSX.
    ///
    /// ## Index basis — 0-based by default (C6, audit G15)
    ///
    /// `col_index`/`row_index` are **0-based** (`col_index=2` → column C,
    /// `row_index=0` → row 1).  This is the established wire behaviour of
    /// this op (the `<col min>` / `<row r>` attributes are written 1-based
    /// internally), and it DIFFERS from the 1-based `at` of
    /// [`PatchOp::InsertRows`] / [`PatchOp::DeleteRows`] /
    /// [`PatchOp::InsertCols`] / [`PatchOp::DeleteCols`].  The bases are
    /// deliberately NOT silently unified — a reinterpretation would break
    /// existing callers.  To address indices 1-based explicitly (the
    /// InsertRows convention), set `"index_basis": "one"`; the default
    /// (`null`/absent, or `"zero"`) keeps the historical 0-based meaning.
    ///
    /// ## Merge semantics (C6)
    ///
    /// Unsupplied fields leave the target `<col>`/`<row>` attributes
    /// untouched — an existing `<col>` element is patched in place (its
    /// `style`/`width`/span attrs survive), not rebuilt.  `outline_level`
    /// writes the ECMA-376 `@outlineLevel` (0–7) and `collapsed` writes
    /// `@collapsed`, on both the `<col>` and the `<row>` targets.
    ///
    /// ## Refusals (OOX-E-097, INV-2 — never a silent no-op)
    ///
    /// - neither `col_index` nor `row_index` supplied (no target);
    /// - an index outside the sheet grid (col > 16384 / row > 1048576, in
    ///   whichever basis `index_basis` selects);
    /// - `outline_level` > 7 (ECMA-376 `ST_OutlineLevel` range);
    /// - an unknown `index_basis` (only `"zero"` / `"one"`).
    SetRowColDim {
        sheet_name: String,
        /// 0-based by default; 1-based when `index_basis` is `"one"`.
        col_index: Option<usize>,
        width: Option<f64>,
        /// 0-based by default; 1-based when `index_basis` is `"one"`.
        row_index: Option<usize>,
        height: Option<f64>,
        hidden: Option<bool>,
        /// C6 (audit G15): ECMA-376 `@outlineLevel` (0–7), written to the
        /// target `<col>` and/or `<row>`.  Values > 7 refuse OOX-E-097.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        outline_level: Option<u8>,
        /// C6 (audit G15): ECMA-376 `@collapsed`, written alongside
        /// `outline_level` on the target `<col>` and/or `<row>`.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        collapsed: Option<bool>,
        /// C6 (audit G15): index basis for `col_index`/`row_index` —
        /// `"zero"` (default; the established 0-based wire behaviour) or
        /// `"one"` (1-based, matching the InsertRows/DeleteRows `at`
        /// convention).  Any other value refuses OOX-E-097.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        index_basis: Option<String>,
    },
    /// Set the auto-filter range in XLSX.
    ///
    /// C6 (audit G10): when the worksheet already carries an `<autoFilter>`
    /// element, re-setting the range REPOINTS its `@ref` and PRESERVES the
    /// existing `<filterColumn>`/`<sortState>`/`<extLst>` children — the
    /// criteria survive a range change (the pre-C6 route replaced the whole
    /// element and destroyed the criteria).  When no `<autoFilter>` exists
    /// yet, a bare one is inserted at its CT_Worksheet schema position.
    /// `range: null` keeps the historical default `"A1"`.
    ///
    /// Criteria WRITE (C6-closure tranche): `filter_columns` expresses NEW
    /// `<filterColumn>` criteria — one [`AutoFilterColumnSpec`] per column
    /// (`{"col_id": 0, "values": ["keep", "drop"]}` →
    /// `<filterColumn colId="0"><filters><filter val="keep"/><filter
    /// val="drop"/></filters></filterColumn>`, the openpyxl
    /// `add_filter_column` layout).  Wave G4 extends each spec with the
    /// `custom_filters` (+ `custom_filters_and`) and `top10` operands — the
    /// openpyxl `FilterColumn(customFilters=/top10=)` model (see
    /// [`AutoFilterColumnSpec`] for the wire shapes and the ECMA-376
    /// layouts).  When supplied, the list REPLACES the
    /// element's existing `<filterColumn>` children (set semantics — the
    /// C6 preservation behaviour applies only when the field is absent);
    /// `<sortState>`/`<extLst>` children still survive, and an explicit
    /// empty list clears the criteria.  `None` (the wire default) keeps the
    /// historical preserve-only behaviour.
    ///
    /// ## Refusals (OOX-E-099, INV-2 — validated before ANY mutation)
    ///
    /// * a duplicate `col_id` within one op (Excel keeps one criterion set
    ///   per column — a duplicate is ambiguous);
    /// * an empty `values` list on a spec (filters nothing — malformed);
    /// * a `col_id` outside the range's column span (offset past the range's
    ///   last column) when the range is parseable as an A1 ref;
    /// * G4 (customFilters/top10): a spec carrying NO criterion operand
    ///   (`values`/`custom_filters`/`top10`), or MORE THAN ONE (CT_FilterColumn
    ///   is a choice — one criterion kind per column); an empty
    ///   `custom_filters` list; `custom_filters_and` without
    ///   `custom_filters`; a condition with an empty `val` or an operator
    ///   outside the six-value ST_FilterOperator set; more than two
    ///   conditions (CT_CustomFilters maxOccurs=2); a `top10` `val` ≤ 0.
    SetAutoFilter {
        sheet_name: String,
        range: Option<String>,
        /// New `<filterColumn>` criteria (additive, C6-closure tranche).
        /// `None` preserves the existing children; `Some(list)` replaces
        /// them with the list (empty list = clear).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        filter_columns: Option<Vec<AutoFilterColumnSpec>>,
    },
    /// Add conditional formatting rule to XLSX sheet.
    ///
    /// `cf_type` selects the rule kind: `cellIs` / `formula` carry a
    /// `<formula>` child, `top10` uses the `rank`/`bottom` attributes (no
    /// formula), `containsText` uses the `operator`/`text` attributes plus an
    /// optional `<formula>` child, `dataBar` builds its `<cfvo>` children from
    /// `min_type`/`min_value` and `max_type`/`max_value` (defaulting to
    /// `min`/`max`) plus an optional bar `color` (hex RRGGBB, stored as-is),
    /// and `iconSet` builds one `<cfvo>` per icon implied by the leading digit
    /// of `icon_set` (default percent-based cfvos) plus the `<iconSet>` child.
    /// Unknown `cf_type` values are refused with an Error diagnostic.
    SetConditionalFormat {
        sheet_name: String,
        sqref: String,
        cf_type: String,
        formula: Option<String>,
        priority: Option<usize>,
        /// top10: rank threshold (written as the `rank` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        rank: Option<usize>,
        /// top10: mark bottom-ranked cells instead of top-ranked.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        bottom: Option<bool>,
        /// containsText: rule operator (written as the `operator` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        operator: Option<String>,
        /// containsText: literal search text (written as the `text` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        text: Option<String>,
        /// dataBar: bar color, hex RRGGBB stored as-is.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        color: Option<String>,
        /// dataBar/iconSet: first cfvo type (e.g. "min", "percent", "num").
        #[serde(skip_serializing_if = "Option::is_none", default)]
        min_type: Option<String>,
        /// dataBar/iconSet: first cfvo value.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        min_value: Option<String>,
        /// iconSet: middle cfvo type.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        mid_type: Option<String>,
        /// iconSet: middle cfvo value.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        mid_value: Option<String>,
        /// dataBar/iconSet: last cfvo type.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        max_type: Option<String>,
        /// dataBar/iconSet: last cfvo value.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        max_value: Option<String>,
        /// iconSet: icon set name (e.g. "3Arrows", "4RedToBlack", "5Quarters").
        #[serde(skip_serializing_if = "Option::is_none", default)]
        icon_set: Option<String>,
        /// iconSet: reverse the icon order (written as `reverse="1"`).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        reverse: Option<bool>,
    },
    /// Set sheet protection flags in XLSX.
    SetSheetProtection {
        sheet_name: String,
        password: Option<String>,
        protect_sheet: Option<bool>,
        protect_content: Option<bool>,
    },
    /// Set page setup (orientation, paper size, margins) for XLSX sheet.
    SetPageSetup {
        sheet_name: String,
        orientation: Option<String>,
        paper_size: Option<usize>,
        margin_top: Option<f64>,
        margin_bottom: Option<f64>,
        margin_left: Option<f64>,
        margin_right: Option<f64>,
    },
    /// Add hyperlink to an XLSX cell.
    SetCellHyperlink {
        cell_ref: String,
        target_url: String,
        tooltip: Option<String>,
    },
    /// Add a defined name / named range in the workbook.
    SetDefinedName {
        name: String,
        formula: String,
        sheet_id: Option<String>,
    },
    /// Add a data validation rule to an XLSX cell/range.
    ///
    /// `validation_type` is passed through to the `<dataValidation type>`
    /// attribute (whole, decimal, list, date, time, textLength, custom, ...).
    /// The optional prompt/error fields are written as `<dataValidation>`
    /// attributes (promptTitle, prompt, errorTitle, error, showInputMessage,
    /// showErrorMessage, errorStyle) when present.
    SetDataValidation {
        cell_ref: String,
        validation_type: String,
        formula1: Option<String>,
        formula2: Option<String>,
        operator: Option<String>,
        allow_blank: Option<bool>,
        /// Input-message prompt text (written as the `prompt` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        prompt: Option<String>,
        /// Input-message title (written as the `promptTitle` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        prompt_title: Option<String>,
        /// Error-message text (written as the `error` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        error: Option<String>,
        /// Error-message title (written as the `errorTitle` attribute).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        error_title: Option<String>,
        /// Show the input message on cell selection.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        show_input_message: Option<bool>,
        /// Show the error message on invalid input.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        show_error_message: Option<bool>,
        /// Error style: "stop", "warning" or "information".
        #[serde(skip_serializing_if = "Option::is_none", default)]
        error_style: Option<String>,
    },
    /// Add a ListObject table to an XLSX sheet.
    AddTable {
        sheet_name: String,
        range: String,
        table_name: String,
        display_name: Option<String>,
    },
    /// Remove a ListObject table from an XLSX sheet.
    RemoveTable {
        sheet_name: String,
        table_name: String,
    },
    /// Insert a new empty worksheet into the workbook (XLSX, W4).
    ///
    /// `position` is the 0-based index in the workbook `<sheets>` order;
    /// `None` appends at the end. Creates the worksheet part, its content-type
    /// override, the workbook relationship and the `<sheet>` entry.
    AddSheet {
        sheet_name: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
    },
    /// Delete a worksheet from the workbook (XLSX, W4).
    ///
    /// Removes the `<sheet>` entry, the workbook relationship, the worksheet
    /// part and its `.rels` part, and the content-type override. Refuses with
    /// an Error diagnostic when the sheet is the workbook's only sheet.
    DeleteSheet { sheet_name: String },
    /// Rename a worksheet (XLSX, W4).
    ///
    /// Renames the `<sheet name>` attribute only — formula and defined-name
    /// references in other sheets are NOT rewritten (v1 limitation). Errors on
    /// an empty `new_name`, a duplicate existing name, or an unknown sheet.
    RenameSheet {
        sheet_name: String,
        new_name: String,
    },
    /// Move a worksheet to a new 0-based position in `<sheets>` (XLSX, W4).
    ///
    /// Errors when `position` is out of range for the workbook's sheet count.
    ReorderSheet { sheet_name: String, position: usize },
    /// Duplicate a worksheet (XLSX, W4).
    ///
    /// Copies the worksheet part bytes to a fresh part URI, clones only
    /// EXTERNAL relationships (hyperlinks) into the new sheet's rels with
    /// fresh r:ids, and adds the content-type override, the workbook
    /// relationship and a trailing `<sheet>` entry. Refuses with an Error
    /// diagnostic when the source sheet has any internal (non-external)
    /// relationships — v1 does not clone internal sheet parts. Errors on a
    /// duplicate `new_name`.
    CopySheet {
        sheet_name: String,
        new_name: String,
    },
    /// Set workbook-level protection in xl/workbook.xml (XLSX, W4).
    ///
    /// Writes `<workbookProtection .../>` at its schema position with the
    /// spec lock-flag attributes (`lockStructure`/`lockWindows`). A `password`
    /// operand is refused with OOX-E-087 (audit V6): CT_WorkbookProtection has
    /// no plaintext `password` attribute (unlike [`PatchOp::SetSheetProtection`],
    /// whose CT_SheetProtection legacy `password` attribute is spec-legal), and
    /// the spec-conformant hash form (SHA-512 + salt + spin count) is not
    /// implemented.
    SetWorkbookProtection {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        password: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        protect_structure: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        protect_windows: Option<bool>,
    },
    /// Create or replace a cell comment (XLSX, W4).
    ///
    /// Reuses the worksheet's existing comments relationship/part when it has
    /// one, else creates `xl/commentsN.xml` (next free N) with the content-type
    /// override and the worksheet comments relationship. Replacing an existing
    /// `<comment>` with the same `ref` replaces its text (keeping/adding the
    /// author); otherwise the comment is appended. Each sheet gets its own
    /// comments part. Limitation: no VML legacyDrawing is written — the Excel
    /// UI needs it for display, openpyxl and stichos read-back do not.
    SetCellComment {
        sheet_name: String,
        cell_ref: String,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        author: Option<String>,
    },
    /// Store a formula on a cell WITHOUT evaluating it (XLSX, W4).
    ///
    /// The refuse-eval policy is retained: stichos never invents cached
    /// values, so any cached `<v>` and the cell `t` attribute are stripped
    /// (a formula cell with no cached value carries neither). A leading `=` is
    /// removed — OOXML stores formulas without it. If the existing `<f>` was a
    /// shared-formula member/master, its `t`/`si`/`ref` attributes are stripped
    /// so the formula becomes private. Targets the workbook's first sheet
    /// (same convention as SetCellStyle/SetCellHyperlink/SetDataValidation).
    /// Errors when `cell_ref` is not a valid A1-style reference.
    WriteFormula { cell_ref: String, formula: String },
    /// Merge a cell range in XLSX (W4).
    ///
    /// Adds `<mergeCell ref="..."/>` to the worksheet's `<mergeCells>`
    /// container (created at its CT_Worksheet schema position — after
    /// `sheetData` — when absent) and updates `count`. The range is
    /// normalized to min/max corner order. Errors: `OOX-E-051` when the range
    /// is not a valid A1 range or is a single cell (Excel forbids single-cell
    /// merges); `OOX-E-052` when the range overlaps an existing `mergeCell`
    /// (Excel forbids overlapping merges).
    MergeCells { sheet_name: String, range: String },
    /// Unmerge cell ranges in XLSX (W4).
    ///
    /// Removes every `<mergeCell>` whose range INTERSECTS the given range and
    /// updates `count`; the `mergeCells` element is dropped when no merge
    /// remains. Errors: `OOX-E-053` when the range is invalid or intersects no
    /// existing merge — never a silent no-op (INV-2).
    UnmergeCells { sheet_name: String, range: String },
    /// Insert empty rows in XLSX (W4).
    ///
    /// `at` is the 1-based Excel row index; `count` empty rows (carrying no
    /// cells) are inserted there and every existing row >= `at` shifts down by
    /// `count`. See the shift-semantics notes on [`PatchOp::DeleteRows`] for
    /// what else shifts (merge/CF/DV/hyperlink/autoFilter/dimension/table
    /// refs, formula text, col entries). Errors: `OOX-E-054` when `at < 1` or
    /// `count < 1`.
    ///
    /// Index-basis cross-reference (C6, audit G15): the shift ops
    /// ([`PatchOp::InsertRows`] / `DeleteRows` / `InsertCols` / `DeleteCols`)
    /// are **1-based** (`at=1` = the first row/col), while
    /// [`PatchOp::SetRowColDim`] is **0-based by default** (`row_index=0` =
    /// the first row; opt into 1-based with its `index_basis: "one"`).
    InsertRows {
        sheet_name: String,
        at: usize,
        count: usize,
    },
    /// Delete rows in XLSX (W4).
    ///
    /// Deletes rows `at..=at+count-1` (1-based Excel row indices, with their
    /// cells) and shifts rows below up by `count`.
    ///
    /// ## Shift semantics (shared by the four row/col shift ops)
    ///
    /// - `<row r>` / `<c r>`: row numbers (row ops) or column letters (col
    ///   ops) shift; sheetData row order stays strictly ascending; inserted
    ///   rows carry no cells; deleted rows/cells (in the deleted span) are
    ///   removed entirely.
    /// - `<col min= max=>` entries (col ops): entries entirely right/below the
    ///   insert point shift; entries spanning the point expand (insert — the
    ///   far edge grows by `count`); on delete, entries fully inside the
    ///   deleted span are removed and spanning entries shrink to the remainder.
    /// - Formulas in `<f>` text: A1-style refs shift via the ref-shift engine.
    ///   Unqualified refs and refs qualified with the CURRENT sheet's name
    ///   shift; refs qualified with another sheet do NOT; `$`-anchored
    ///   components (`$1`, `$A`) do NOT; ranges shift per endpoint; 3-D refs
    ///   (`Sheet1:Sheet3!A1`) are NOT shifted (v1 limitation); double-quoted
    ///   string literals are never touched; formula text outside refs is
    ///   preserved byte-for-byte.
    /// - `mergeCells` refs: entirely below/right → shift; entirely above/left
    ///   → unchanged; spanning the insert point → the far edge expands by
    ///   `count` (Excel behavior). On delete: fully inside the deleted span →
    ///   the entry is removed; partially overlapping → shrunk to the
    ///   remainder (removed when the remainder is a single cell — a
    ///   single-cell merge is invalid).
    /// - Conditional-formatting and data-validation `sqref` (space-separated
    ///   range tokens): each token shifts/shrinks/gets removed with the same
    ///   rules as mergeCells (a token list that empties removes its
    ///   conditionalFormatting/dataValidation element).
    /// - Hyperlink `ref`: single-cell refs shift (insert/above-left) or are
    ///   shifted-up/removed (delete, per the merge rules).
    /// - `autoFilter ref`: shifts/expands like merge ranges; a fully-deleted
    ///   ref removes the autoFilter element.
    /// - `dimension ref`: row/col-op — an endpoint >= `at` shifts by `count`
    ///   (insert) or shrinks by `count` floored at 1 (delete); the end is
    ///   clamped to >= the start.
    /// - ListObject tables (tableN.xml `ref` + the table's `autoFilter ref`):
    ///   insert → the ref shifts when entirely beyond the point, expands when
    ///   spanning; delete → shrinks when the remainder keeps >= 1 row/col, and
    ///   when the deletion would fully consume the table the WHOLE op is
    ///   refused with `OOX-E-055` (the table part is never corrupted).
    /// - Shared formulas: the master's `ref` range shifts/expands like a merge
    ///   range; slaves shift position normally keeping `t`/`si`. Recalculation
    ///   is out of scope (stichos never recalculates — refuse-eval policy).
    /// - Delete ops: formula refs that pointed INTO the deleted span are left
    ///   textually unchanged (they become stale; Excel would show `#REF!` —
    ///   stichos does not rewrite to `#REF!` because it never evaluates).
    /// - Defined names (workbook-level) are NOT shifted (v1 limitation); so
    ///   are whole-column/row refs (`A:A`, `1:1`), structured table refs
    ///   (`Table1[Col]`), conditional-formatting `<formula>` children and data
    ///   validation formulas, and row `spans` hints.
    ///
    /// Errors: `OOX-E-054` when `at < 1` or `count < 1`; `OOX-E-055` when the
    /// deletion would fully consume a ListObject table.
    DeleteRows {
        sheet_name: String,
        at: usize,
        count: usize,
    },
    /// Insert empty columns in XLSX (W4).
    ///
    /// `at` is the 1-based column index (A=1); same semantics as
    /// [`PatchOp::InsertRows`] on the column axis (column letters support
    /// beyond Z: AA, AB, ...). Errors: `OOX-E-054` when `at < 1` or
    /// `count < 1`.
    InsertCols {
        sheet_name: String,
        at: usize,
        count: usize,
    },
    /// Delete columns in XLSX (W4).
    ///
    /// Deletes columns `at..=at+count-1` (1-based, A=1; cells in those columns
    /// are removed) and shifts columns right of the span left. Same semantics
    /// as [`PatchOp::DeleteRows`] on the column axis. Errors: `OOX-E-054`
    /// when `at < 1` or `count < 1`; `OOX-E-055` when the deletion would
    /// fully consume a ListObject table.
    DeleteCols {
        sheet_name: String,
        at: usize,
        count: usize,
    },
    /// Sort the rows within a range in XLSX (W4).
    ///
    /// `sort_col` is the 1-based offset of the key column WITHIN the range
    /// (default 1 = the range's first column); `descending` defaults to false.
    /// Whole cell records (`t`/`v`/`f`/`is`/style index) move row-wise; rows
    /// and cells outside the range are untouched; missing cells in the range
    /// sort as empty and empties always go last (Excel-style). Key comparison:
    /// numeric when all non-empty key values parse as numbers, otherwise
    /// case-sensitive string compare; ties keep their relative order (stable).
    ///
    /// ## Range validation (C6, audit G14 — OOX-E-056 enforced as promised)
    ///
    /// The range endpoints must be in CANONICAL order: the end cell may not
    /// precede the start cell on either axis.  An INVERTED range (`ZZ1:AA3`,
    /// `A5:A1`) refuses with `OOX-E-056` and mutates nothing — the pre-C6
    /// route silently normalized the endpoints and "sorted" the wrong span.
    /// Single-cell (`A1`) and single-row (`A1:Z1`) ranges are VALID and sort
    /// as a harmless no-op (Excel behaves the same on a 1-cell selection);
    /// only genuinely invalid or inverted ranges refuse.
    ///
    /// Errors: `OOX-E-056` on an invalid or inverted range or a `sort_col`
    /// outside the range width. Limitation (v1): relative formula refs move
    /// with their rows WITHOUT adjustment (Excel adjusts them; stichos does
    /// not — it never evaluates).
    SortRange {
        sheet_name: String,
        range: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        sort_col: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        descending: Option<bool>,
    },
    /// Add a paragraph after an anchor paragraph (DOCX, W3).
    DocxAddParagraph {
        anchor: ElementId,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        style: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        runs: Option<Vec<RichRun>>,
    },
    /// Add a table after an anchor paragraph (DOCX, W3).
    ///
    /// `style` (G5/D3 — report 04 §4.3): an optional table style, written
    /// as `<w:tblStyle w:val="…"/>` — the FIRST child of the created table's
    /// `w:tblPr` (ECMA-376 CT_TblPr child order; the writer's schema-ordered
    /// upsert discipline) — the python-docx `add_table(style=)` /
    /// `table.style=` wire form.  G5b (2026-12-30): the value resolves
    /// against `word/styles.xml` at write time — a `w:styleId` match is used
    /// verbatim, a style `w:name` match (the python-docx NAME form, e.g.
    /// `"Table Grid"`) writes that style's styleId, and anything else refuses
    /// `OOX-E-103` (never a dangling reference — python-docx silently falls
    /// back to "Normal Table" reading one).  `assign_style` on a table target
    /// routes to the same `w:tblStyle` (same resolution).
    DocxAddTable {
        anchor: ElementId,
        rows: usize,
        cols: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<Vec<String>>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        style: Option<String>,
    },
    /// Add a NESTED table inside a table cell (DOCX, B6 — workplan
    /// 2026-12-30: the python-docx 1.2.0 `_Cell.add_table` surface).  Wire
    /// name: `docx_add_nested_table`.
    ///
    /// # Design decision (recorded on the workplan item)
    /// A NEW op rather than a cell anchor on `docx_add_table`:
    /// `docx_add_table`'s anchor is paragraph-shaped
    /// (`resolve_target(…, "para")` + after-anchor insertion), while the
    /// cell-addressing form this op needs (`table` + `row` + `col`) already
    /// exists and is proven on three table ops (`docx_set_table_cell`,
    /// `docx_set_cell_props`, merge/split).  A separate op keeps the
    /// paragraph anchor machinery untouched, keeps the GP-E-012 payload
    /// whitelist one-to-one with the op, and reads as the python-docx
    /// method does (`_Cell.add_table(rows, cols)` — a cell-scoped add, not
    /// a body-level add with an exotic anchor grammar).
    ///
    /// Targeting mirrors `docx_set_table_cell` exactly: `table` is a
    /// `table:N` sugar or an `id-…` inspect id (B6's whole-tree scheme also
    /// resolves NESTED tables — see [`PatchOp::DocxSetTableProps`]);
    /// `row`/`col` address the target's `<w:tc>` by index.  An unresolvable
    /// table refuses OOX-E-081; an out-of-range cell refuses OOX-E-002 (the
    /// `docx_set_table_cell` sibling wording); a target table that is
    /// ITSELF nested refuses **OOX-E-106** — the op's supported class is
    /// ONE nesting level (top-level table → nested table), and the
    /// corruption-risk-checked discipline (the G8 tagged-tree/reader-id
    /// mirroring) is bounded to that depth: the reader's IR recursion and
    /// the writer's whole-tree addressing already cover deeper structures,
    /// but the op refuses rather than betting the grid machinery on them.
    ///
    /// # Wire (python-docx 1.2.0 `_Cell.add_table`, verified live)
    /// The new `w:tbl` (built by the same `build_table` as
    /// `docx_add_table` — its own `w:tblPr`/`w:tblGrid`, 100pt grid columns)
    /// is APPENDED to the target `<w:tc>` after its existing paragraphs,
    /// followed by a trailing EMPTY `<w:p/>` — the exact python-docx
    /// serialization (`</w:tbl><w:p/></w:tc>`) and the Word convention that
    /// a cell must not end on a table.  The OUTER table's grid
    /// (`w:tblGrid`, `w:gridSpan`, `w:vMerge`) is never touched: the op
    /// only appends children inside one `w:tc`.  The reader indexes the
    /// nested table (the IR cell-contents recursion covers `w:tbl` inside
    /// `w:tc`), so the new table surfaces with its own `id-…` inspect id
    /// and `table:N` whole-tree ordinal, and later ops edit it through the
    /// same addressing.
    DocxAddNestedTable {
        table: ElementId,
        row: usize,
        col: usize,
        rows: usize,
        cols: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<Vec<String>>>,
    },
    /// Set a table cell's text (DOCX, W3).
    ///
    /// `runs` (G5/D4 — report 04 §4.6): an optional rich-run payload — the
    /// SAME [`RichRun`] shape `docx_add_paragraph{runs}` uses (no divergent
    /// encoding).  When present and non-empty it REPLACES `content`: the
    /// cell keeps its `w:tcPr` and its paragraph is rebuilt with one `w:r`
    /// per run (run props per the [`RichRun`] → `w:rPr` mapping).  An empty
    /// `runs` list refuses `OOX-E-101` (a no-op payload is never a silent
    /// success); an individual run with empty text is allowed.
    DocxSetTableCell {
        table: ElementId,
        row: usize,
        col: usize,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        runs: Option<Vec<RichRun>>,
    },
    /// Merge a run of cells (DOCX, W3; vertical + rectangular extended in
    /// Wave C4 — audit C18/P3b).
    ///
    /// `row`/`col_start`/`col_end` address the table's `<w:tc>` elements by
    /// INDEX (the addressing form this op has always used).  `row_end`
    /// (optional, inclusive LAST row; `None` or `== row` keeps the original
    /// horizontal-only behaviour) extends the merge into a rectangular
    /// region the way python-docx's `_Cell.merge(other)` does:
    ///
    /// - Horizontal span: the origin cell's `w:tcPr` carries `w:gridSpan`
    ///   (at its ECMA-376 CT_TcPr schema position) and the swallowed
    ///   `<w:tc>` elements are removed.  With `row_end` `None`/`== row` this
    ///   is the unchanged W3 behaviour (swallowed content is dropped, not
    ///   moved — existing merges stay byte-stable).
    /// - Vertical span (`row_end > row`): the origin cell's tcPr carries
    ///   `w:vMerge w:val="restart"`; every lower row's cell at the same
    ///   column index becomes a continuation — `w:vMerge` with NO `w:val`
    ///   (the ECMA-376 default IS continue; this matches python-docx's
    ///   serialisation) — left with a single empty `<w:p/>`.
    /// - Rectangular span (both): the origin gets `w:gridSpan` + `w:vMerge
    ///   restart`; each lower row collapses to one tc per row carrying
    ///   `w:gridSpan` + `w:vMerge` continue.
    /// - Content policy (python-docx `_move_content_to`, replicated for the
    ///   vertical/rect path): the content of every swallowed cell is MOVED
    ///   into the origin cell (row-major order), so merged-away cells never
    ///   keep stale paragraphs that corrupt read-back; a trailing empty
    ///   paragraph is dropped from the destination before each move (the
    ///   python-docx `_remove_trailing_empty_p` rule).
    /// - `w:tcW` widths of horizontally swallowed cells are added into the
    ///   row anchor's `w:tcW` (python-docx `_add_width_of`; only when both
    ///   cells carry a `dxa` width).
    ///
    /// Errors (`OOX-E-094`, honest refusals — the pre-A1 swallowed-Err
    /// vertical path reported accepted=true while writing NOTHING): a
    /// degenerate 1x1 merge (`col_end <= col_start` without `row_end > row`),
    /// `row_end < row`, a row/column outside the table, or a target cell
    /// that already carries `w:gridSpan`/`w:vMerge` (re-merging in tc-INDEX
    /// space cannot recompute the grid safely — python-docx works in grid
    /// space).
    DocxMergeCells {
        table: ElementId,
        row: usize,
        col_start: usize,
        col_end: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        row_end: Option<usize>,
    },
    /// Split a merged cell (DOCX, W3) — horizontally or vertically.
    ///
    /// **Horizontal** (A7, audit V8): when the target carries NO `w:vMerge`,
    /// each call reduces the horizontal merge by ONE grid column
    /// (`gridSpan` - 1; a reduced `w:gridSpan` is kept while the remainder
    /// exceeds 1) and inserts one empty `<w:tc>` after the target — the
    /// `gridSpan` is read from inside the cell's `w:tcPr`, mirroring where
    /// the merge writer puts it.
    ///
    /// **Vertical** (C4/A7, audit §8.5 A7 / §10.5 C4): when the target DOES
    /// carry `w:vMerge` (restart origin OR continuation), the op splits the
    /// WHOLE vertical-merge run containing it — the maximal consecutive block
    /// of vMerge'd cells sharing the target's GRID column (name any cell of
    /// the merge; `row`/`col` address it by tc index as usual).  `w:vMerge` is
    /// removed from every cell of the run: the origin keeps its content and
    /// the continuations stay empty (the C4 merge moved their content up), and
    /// each row's cell becomes independent.  NO structural change — no tc is
    /// removed and no `w:gridSpan` is touched, so a rectangular merge's
    /// horizontal collapse is orthogonal (split it with a second call through
    /// the horizontal path; the two are composable).  Run matching is by GRID
    /// column because tc-index addressing is not grid-stable across rows whose
    /// earlier cells carry a gridSpan.
    ///
    /// A cell that is NEITHER horizontally merged (no `gridSpan`, or
    /// `gridSpan=1`) NOR vertically merged is refused with OOX-E-088 — never a
    /// silent no-op.
    DocxSplitCell {
        table: ElementId,
        row: usize,
        col: usize,
    },
    /// Add a row to a table (DOCX, W3).
    DocxAddRow {
        table: ElementId,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
    },
    /// Add a column to a table (DOCX, W3).
    DocxAddCol {
        table: ElementId,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
    },
    /// Set section properties: margins, orientation, columns, page size (DOCX, W3).
    DocxSetSectionProps {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        section_index: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        orientation: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        page_width_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        page_height_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_top_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_bottom_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_left_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_right_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        columns: Option<usize>,
    },
    /// Insert a page or column break at an anchor (DOCX, W3).
    DocxInsertBreak {
        anchor: ElementId,
        break_type: String,
    },
    /// Set or replace a header/footer variant (DOCX, W3).
    DocxSetHeaderFooter {
        /// "header" or "footer".
        kind: String,
        /// "default", "first", or "even".
        variant: String,
        content: String,
        #[serde(default)]
        remove: bool,
    },
    /// Add a footnote or endnote (DOCX, W3).
    DocxAddNote {
        /// "footnote" or "endnote".
        note_type: String,
        anchor: ElementId,
        content: String,
    },
    /// Reply to a comment (DOCX, W3).
    DocxReplyComment {
        comment: ElementId,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        author: Option<String>,
    },
    /// Resolve/unresolve a comment (DOCX, W3).
    DocxResolveComment {
        comment: ElementId,
        #[serde(default)]
        resolved: bool,
    },
    /// Add a comment anchored to an element (DOCX, Wave A4 — audit V3).
    ///
    /// The comment is appended to `word/comments.xml` (part, relationship and
    /// content-type override created when missing) and anchored in the body
    /// with `commentRangeStart`/`commentRangeEnd` + `commentReference` inside
    /// the target paragraph.  An unresolvable anchor is an honest refusal
    /// (OOX-E-081), never a silent no-op.  DOCX-scoped: the xlsx/pptx writers
    /// refuse it (OOX-E-080) and the ODF executor refuses it (ODF-E-020).
    DocxAddComment {
        anchor: ElementId,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        author: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        initials: Option<String>,
        /// B4 (workplan 2026-12-30): the comment timestamp as an ISO-8601
        /// datetime (`w:date` is ST_DateTime, e.g.
        /// `"2025-06-15T12:30:00Z"`; validated pre-mutation — an invalid
        /// value refuses OOX-E-089, never a silent coercion).  The field is
        /// OPTIONAL: omitted/`None` keeps the deterministic documented
        /// default `"2026-01-01T00:00:00Z"` (the pre-B4 fixed value — output
        /// stays byte-reproducible without a real clock; callers that want
        /// the wall clock pass the date explicitly).  The reply route
        /// (`docx_reply_comment`) keeps its fixed date.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        date: Option<String>,
        /// B8 (workplan 2026-12-30): the comment BODY as rich runs — the
        /// SAME [`RichRun`] shape `docx_set_table_cell{runs}` /
        /// `docx_add_paragraph{runs}` use (no divergent encoding).  When
        /// present and non-empty it REPLACES `text` (the set_table_cell
        /// precedence rule): the comment's paragraph is rebuilt with one
        /// `w:r` per run (run props per the [`RichRun`] → `w:rPr` mapping);
        /// `text` becomes the plain fallback.  An empty `runs` list refuses
        /// `OOX-E-101` (the same class as `docx_set_table_cell` — a no-op
        /// payload is never a silent success); an individual run with empty
        /// text is allowed.  python-docx 1.2.0 exposes the comment's plain
        /// text only (`Comment.text` = the run concatenation), so the
        /// formatting read-back ground truth is the comments-part XML.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        runs: Option<Vec<RichRun>>,
    },
    /// Set list properties on a paragraph (DOCX, W3).
    DocxSetListProps {
        elem: ElementId,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        level: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        list_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        num_id: Option<usize>,
        #[serde(default)]
        restart: bool,
    },
    /// Extended style properties (DOCX, W3).
    DocxSetStyleExt {
        style_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        style_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        based_on: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        bold: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        italic: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        font_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        font_size_pt: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        underline: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        alignment: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        spacing_before_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        spacing_after_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_spacing: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        border_color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        numbering_id: Option<usize>,
    },
    /// Set TABLE-LEVEL properties (DOCX, B5 — workplan 2026-12-30: the
    /// python-docx 1.2.0 `Table` properties surface: `Table.alignment`,
    /// `Table.autofit`, `Table.table_direction`).  Wire name:
    /// `docx_set_table_props`.
    ///
    /// Targeting mirrors the other W3 table ops (`table`: `table:N` sugar or
    /// an `id-…` inspect id resolved through the reader index; B6's
    /// whole-tree scheme makes nested tables addressable too); an unmatched
    /// table refuses OOX-E-081, never a silent no-op.
    ///
    /// Merge semantics (the `docx_set_cell_props` precedent): only the
    /// supplied fields change; absent fields leave their `w:tblPr` child
    /// untouched.  Every emitted child is slotted at its ECMA-376 CT_TblPr
    /// schema position via the shared `tblpr_set_child` router (the G5
    /// `CT_TBLPR_CHILD_ORDER` table) — `bidiVisual` < `tblW` < `jc` <
    /// `tblLayout`, the exact order python-docx's `CT_TblPr` writes
    /// (verified live: `alignment=CENTER, autofit=False, RTL` emits
    /// `bidiVisual, tblW, jc, tblLayout, tblLook`).
    ///
    /// # Field → element mapping (python-docx 1.2.0 wire, verified live)
    /// - `alignment` — `<w:jc w:val>`: `left` | `center` | `right` (the
    ///   `WD_TABLE_ALIGNMENT` XML vocabulary: CENTER→"center", LEFT→"left",
    ///   RIGHT→"right").  An unknown value refuses OOX-E-089 (never a silent
    ///   coercion) — the ST_Jc Strict-only `start`/`end` forms are not part
    ///   of this vocabulary, matching the B7 ST_TabJc precedent.  `None`
    ///   (omitted) leaves any existing `w:jc` untouched (no clear form —
    ///   python-docx clears with `alignment = None`; pass an explicit value
    ///   instead).
    /// - `autofit` — `<w:tblLayout w:type>`: `true` → `"autofit"`,
    ///   `false` → `"fixed"` (the python-docx `Table.autofit` setter's
    ///   exact wire).  Omitted leaves `w:tblLayout` untouched.
    /// - `table_direction` — `<w:bidiVisual>`: `"rtl"` → the BARE element
    ///   (`w:val` defaults to true), `"ltr"` → `<w:bidiVisual w:val="0"/>`
    ///   (python-docx 1.2.0 writes `w:val="0"` for LTR — the B1 tri-state
    ///   bool wire form; `Table.table_direction = WD_TABLE_DIRECTION.RTL`
    ///   emits the bare element).  The python-docx read-back is the
    ///   `bidiVisual.val` bool view (RTL ≡ `true`, LTR ≡ `false`, absent ≡
    ///   `None`).  An unknown value refuses OOX-E-089.  Omitted leaves
    ///   `w:bidiVisual` untouched.
    ///
    /// There is no clear form for any field (see each mapping); an op with
    /// no property fields applies nothing (the `docx_set_cell_props`
    /// permissive precedent, not the pptx `pptx_set_table_props` refusal).
    DocxSetTableProps {
        table: ElementId,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        alignment: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        autofit: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        table_direction: Option<String>,
    },
    /// Set table cell properties: shading, vertical alignment, margins, width (DOCX, W3).
    DocxSetCellProps {
        table: ElementId,
        row: usize,
        col: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shading: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        valign: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_top_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_bottom_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_left_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_right_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
    },
    /// Set paragraph-level direct formatting on a paragraph (DOCX, Wave C1 —
    /// audit finding C10 / ranked 5: the `w:pPr` surgery that python-docx's
    /// `ParagraphFormat` covers).  Wire name: `docx_set_para_props`.
    ///
    /// Targeting mirrors the other W3 docx ops (`elem`: `para:N` sugar or an
    /// `id-…` inspect id resolved through the reader index); an unmatched
    /// paragraph refuses with OOX-E-081, never a silent no-op.
    ///
    /// Merge semantics (the A10 `set_cell_style` precedent): only the supplied
    /// fields change.  `w:pPr` is created as the FIRST child of the paragraph
    /// when absent; existing `w:pPr` children (pStyle, numPr, …) are never
    /// clobbered; emitted children are slotted at their ECMA-376 CT_PPr schema
    /// position (wrong order = schema-invalid).  `w:spacing`/`w:ind`/`w:shd`
    /// patch only the supplied ATTRIBUTES of an existing element (unlisted
    /// attrs preserved); `w:jc` and the presence elements are upserted —
    /// `Some(false)` REMOVES `w:keepNext`/`w:keepLines`/`w:pageBreakBefore`
    /// (python-docx semantics), `None` leaves them untouched.
    ///
    /// Units: every `*_pt` field is POINTS (converted to twips, ×20 — the
    /// `w:ind`/`w:spacing` attributes are twips).  `line_spacing` is a
    /// MULTIPLE when the effective `line_rule` is `auto` (emitted as
    /// `w:line = line_spacing × 240`, Word's 240ths convention) and POINTS
    /// (`×20` twips) when it is `exact`/`atLeast`.  The effective rule is the
    /// supplied `line_rule`, else the existing `w:lineRule` of the paragraph,
    /// else `auto`.
    ///
    /// Enums — invalid values refuse with OOX-E-089, never a silent coercion:
    /// `alignment` ∈ {left, center, right, justify} (`justify` emits
    /// `w:val="both"`, the ECMA-376/python-docx justified value);
    /// `line_rule` ∈ {auto, exact, atLeast}; `shading`/`shading_color` are
    /// 6-digit hex (RRGGBB) or `auto`.  `shading_pattern` is validated
    /// against the COMPLETE ECMA-376 ST_Shd enumeration (the full 38-value
    /// wml.xsd list — `nil`, `clear`, `solid`, the stripe/cross patterns, and
    /// `pct5`…`pct95`), so no valid value is falsely rejected and an invalid
    /// one refuses with OOX-E-089 (validated before any mutation, INV-2).
    /// `first_line_pt` and `hanging_pt` are mutually exclusive — supplying
    /// both in one op refuses (Word's model: a hanging indent IS a negative
    /// first-line indent); both must be ≥ 0 (the sign is carried by WHICH
    /// attribute is written).  `indent_left_pt`/`indent_right_pt` accept
    /// negatives (outdent).
    DocxSetParaProps {
        elem: ElementId,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        alignment: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        indent_left_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        indent_right_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        first_line_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        hanging_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        spacing_before_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        spacing_after_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_spacing: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_rule: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        keep_next: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        keep_lines: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        page_break_before: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shading: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shading_pattern: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shading_color: Option<String>,
        /// B7 (workplan 2026-12-30): custom tab stops — the python-docx 1.2.0
        /// `ParagraphFormat.tab_stops` surface.  Each entry becomes one
        /// `<w:tab w:val="…" w:pos="…"/>` child of a `<w:tabs>` element
        /// (CT_Tabs: tab+), slotted at its ECMA-376 CT_PPr position
        /// (`tabs` sits between `shd` and `suppressAutoHyphens`).
        /// `pos_pt` is POINTS (×20 → twips, the op's `*_pt` convention);
        /// `alignment` is validated against the COMPLETE ECMA ST_TabJc
        /// enumeration pre-mutation — an unknown value refuses OOX-E-089,
        /// never a silent coercion.  SET-VALUED semantics (the runs-payload
        /// precedent): a non-empty `tab_stops` REPLACES the paragraph's
        /// whole `<w:tabs>` element with exactly the supplied stops (there
        /// is no per-stop add/remove op); an empty/absent field leaves any
        /// existing `<w:tabs>` untouched.
        #[serde(skip_serializing_if = "Vec::is_empty", default)]
        tab_stops: Vec<TabStop>,
    },

    // -----------------------------------------------------------------------
    // Wave C4 (audit C7/C12) — section append + style delete.
    // -----------------------------------------------------------------------
    /// Append a section break at the end of the document (DOCX, Wave C4 —
    /// audit C7/P19: python-docx's `Document.add_section(start_type)` had no
    /// counterpart).  Wire name: `docx_add_section`.
    ///
    /// # Semantics (python-docx 1.2.0 `CT_Body.add_section_break` + the
    /// `CT_SectPr.start_type` setter, mirrored exactly)
    /// The body-level sentinel `w:sectPr` (which controls the CURRENT last
    /// section) stays in place and becomes the NEW last section; a clone of
    /// it (root attributes stripped, as python-docx's `CT_SectPr.clone`
    /// does) is placed in a fresh empty `w:p` at `w:pPr/w:sectPr`, inserted
    /// immediately before the sentinel — that paragraph-level sectPr
    /// TERMINATES the outgoing section and carries its geometry and
    /// header/footer references.  The sentinel's own
    /// `w:headerReference`/`w:footerReference` children are REMOVED (the new
    /// section inherits headers/footers from the previous one, exactly as
    /// python-docx does).  After the op `len(doc.sections)` has increased by
    /// exactly one and `sections[-1].start_type` equals the requested value.
    ///
    /// # `start_type`
    /// Optional; maps onto the sentinel's `w:type` child (schema position:
    /// after headerReference/footerReference/footnotePr/endnotePr, before
    /// pgSz — CT_SectPr sequence).  Accepted spellings (case-insensitive)
    /// mirror the `WD_SECTION_START` enum members AND the `w:type` wire
    /// values: `continuous` → `w:val="continuous"`; `next_column`/
    /// `nextcolumn`/`new_column`/`newcolumn` → `w:val="nextColumn"`;
    /// `even_page`/`evenpage` → `w:val="evenPage"`; `odd_page`/`oddpage` →
    /// `w:val="oddPage"`; `new_page`/`nextpage`/`newpage`/absent → the
    /// `w:type` child is REMOVED (Word's default section start IS next-page;
    /// python-docx's setter deletes the element for NEW_PAGE rather than
    /// writing `w:val="nextPage"`).  An existing `w:type` is REPLACED.  An
    /// unrecognised value refuses `OOX-E-092`, never a silent coercion.
    ///
    /// # Honesty (INV-2)
    /// A body without a sentinel `w:sectPr` refuses `OOX-E-092` — there is
    /// no outgoing section to inherit from (python-docx would fabricate an
    /// empty one via `get_or_add_sectPr`; stichos refuses instead, mirroring
    /// the `docx_set_section_props` "w:sectPr missing" refusal).
    ///
    /// Section-props overrides (page size/margins/orientation) are NOT part
    /// of this op — the new section inherits the outgoing section's geometry
    /// (python-docx semantics); follow up with `docx_set_section_props`
    /// (`section_index` = the new last index) to change it.
    DocxAddSection {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        start_type: Option<String>,
    },
    /// Delete a style definition from `word/styles.xml` (DOCX, Wave C4 —
    /// audit C12: python-docx's `_ParagraphStyle.delete()` had no
    /// counterpart).  Wire name: `docx_delete_style`.
    ///
    /// Removes the `w:style` element whose `w:styleId` matches — exactly
    /// what python-docx's `CT_Style.delete()` does
    /// (`getparent().remove(self)`).  References are NOT rewritten:
    /// paragraphs/tables carrying the deleted style keep their
    /// `w:pStyle`/`w:tblStyle` reference and render with the default style
    /// (python-docx's documented behaviour — verified against the installed
    /// lib: a paragraph referencing a deleted style reports the default
    /// style name on read-back).  Built-in styles are NOT protected
    /// (python-docx allows deleting any style, including `Normal`).
    ///
    /// # Honesty (INV-2)
    /// An unknown `style_id`, or a package without a parseable
    /// `word/styles.xml`, refuses `OOX-E-093` — never a silent no-op.
    DocxDeleteStyle { style_id: String },

    // -----------------------------------------------------------------------
    // PPTX edit parity (W5) — slide lifecycle package surgery.
    // -----------------------------------------------------------------------
    /// Add a slide from an existing layout (PPTX, W5).
    ///
    /// `layout_ref` resolution mirrors [`PatchOp::SetSlideText`]'s `slide_id`
    /// multi-form approach, but for slide layouts: a decimal ordinal into the
    /// presentation's layout list (IR `Presentation.layouts` order), a
    /// `slideLayoutN` part name, the full part URI
    /// `ppt/slideLayouts/slideLayoutN.xml`, or an `id-…` IR layout id. The new
    /// slide gets a minimal valid CT_PresentationSlide part (placeholder shapes
    /// cloned verbatim from the layout's spTree), a slide→layout relationship,
    /// a presentation→slide relationship, a trailing (or `position`-inserted)
    /// `<p:sldId>` entry with a fresh id >= 256, and the content-type override.
    /// `position` is the 0-based insert index in `sldIdLst`; `None` appends at
    /// the end (values beyond the list length are clamped to it). Errors with
    /// `OOX-E-057` when `layout_ref` is unresolvable.
    PptxAddSlide {
        layout_ref: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
    },
    /// Delete a slide from the presentation (PPTX, W5).
    ///
    /// Removes the `<p:sldId>` entry, the presentation→slide relationship, the
    /// slide part (+ its `.rels` sibling), and the content-type override;
    /// cascades to the slide's notesSlide part and to media parts left
    /// unreferenced by any remaining part. Refuses with `OOX-E-058` when the
    /// slide is the deck's only slide (zero-slide packages are invalid).
    /// Unresolvable `slide_id` reuses `OOX-E-040` (same resolution forms as
    /// [`PatchOp::SetSlideText`]).
    PptxDeleteSlide { slide_id: String },
    /// Duplicate a slide (PPTX, W5).
    ///
    /// Copies the slide part bytes to the next free `slideN.xml`, clones its
    /// relationships EXCLUDING any notesSlide rel (notes are never duplicated —
    /// v1 limitation, documented), adds the content-type override, a new
    /// presentation→slide relationship and a trailing `<p:sldId>` entry (fresh
    /// id >= 256). Media and layout parts are SHARED with the original (never
    /// copied). Unresolvable `slide_id` reuses `OOX-E-040`.
    PptxDuplicateSlide { slide_id: String },
    /// Move a slide to a new 0-based position in `sldIdLst` (PPTX, W5).
    ///
    /// `position` is the target index in the FINAL list AFTER the slide is
    /// removed; values beyond `len - 1` are refused with `OOX-E-059` (never a
    /// silent clamp). Unresolvable `slide_id` reuses `OOX-E-040`.
    PptxMoveSlide { slide_id: String, position: usize },

    // -----------------------------------------------------------------------
    // PPTX shape/table/text ops (W5 part 2) — slide-level DOM surgery on
    // `ppt/slides/slideN.xml` (spTree shapes, graphicFrame tables, run text,
    // picture crops). Unresolvable `slide_id` reuses `OOX-E-040`, unresolvable
    // `shape_id` reuses `OOX-E-041` (same resolution forms as the R26.5-6c
    // structural ops).
    // -----------------------------------------------------------------------
    /// Add a shape (textbox or autoshape) to a slide (PPTX, W5 part 2).
    ///
    /// `kind` selects the CT_Shape variant: `"textbox"` → `<p:cNvSpPr
    /// txBox="1"/>` with `<a:prstGeom prst="rect">`; `"autoshape"` (alias
    /// `"shape"`) → plain `<p:cNvSpPr/>` with `<a:prstGeom prst="{preset}">`
    /// (`preset` defaults to `"rect"`; any non-empty OOXML preset name string
    /// is accepted verbatim). Unknown kinds are refused with `OOX-E-062`.
    ///
    /// Geometry defaults (EMU) when omitted: autoshapes x=914400, y=914400,
    /// width=914400, height=914400; textboxes x=914400, y=914400,
    /// width=3200400 (3.5in), height=365760 (0.4in) — the python-pptx
    /// `add_textbox` default footprint. The new `p:cNvPr/@id` is
    /// `max(cNvPr/@id)+1` of the slide; the default name is `"TextBox {id}"`
    /// / `"Shape {id}"` (override with `name`).
    ///
    /// Content precedence: `runs` wins over `text`; `text` becomes one plain
    /// run; neither yields one empty paragraph. `fill_color` → `<a:solidFill>`
    /// in spPr after prstGeom and before `<a:ln>` (CT_ShapeProperties
    /// sequence); `line_color` → `<a:ln w>` with an inner solidFill — `w`
    /// defaults to 12700 (1pt) when `line_width_pt` is omitted, and
    /// `line_width_pt` alone (without `line_color`) is a documented no-op.
    PptxAddShape {
        slide_id: String,
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        preset: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        runs: Option<Vec<RichRun>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        x_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        y_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        height_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        fill_color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_width_pt: Option<f64>,
    },
    /// Delete a shape from a slide (PPTX, W5 part 2).
    ///
    /// `shape_id` resolves with the [`PatchOp::SetShapeProps`] semantics
    /// (numeric → `cNvPr/@id` or name; name → `cNvPr/@name`; `id-…` → IR
    /// element id). The node is removed from its spTree parent. When the
    /// removed subtree contains `<p:pic>` blips (recursively — groups may
    /// contain pictures), each blip's `r:embed` rel is queued for removal and
    /// its media part cascades away when no remaining part references it.
    /// Removing the LAST shape of a slide is allowed (a slide may legitimately
    /// have zero shapes). Refusing to remove the spTree itself or
    /// `nvGrpSpPr` (tree-corruption guard) → `OOX-E-063`.
    PptxDeleteShape { slide_id: String, shape_id: String },
    /// Add a table (`<p:graphicFrame>` + `<a:tbl>`) to a slide (PPTX, W5
    /// part 2).
    ///
    /// `rows`/`cols` must each be ≥ 1 (refused otherwise). `data` is a
    /// rows×cols grid: FEWER rows/cols than the table fill what exists; MORE
    /// → `OOX-E-064`. Geometry defaults (EMU) when omitted: x=914400,
    /// y=914400, total width=5486400 (6in) split evenly across the columns,
    /// row height=370205 EMU each (the python-pptx default row height); a
    /// given `width_pt`/`height_pt` replaces the total and is split evenly
    /// across cols/rows (the remainder lands on the last gridCol/tr).
    PptxAddTable {
        slide_id: String,
        rows: usize,
        cols: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<Vec<String>>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        x_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        y_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        height_pt: Option<f64>,
    },
    /// Delete a table from a slide (PPTX, W5 part 2).
    ///
    /// `shape_id` None → the first `<p:graphicFrame>` containing an `<a:tbl>`
    /// on the slide (refused with `OOX-E-042` when there is none); Some → the
    /// resolved shape, which must contain an `<a:tbl>` (refused otherwise,
    /// `OOX-E-066`). The graphicFrame node is removed from its spTree parent.
    PptxDeleteTable {
        slide_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shape_id: Option<String>,
    },
    /// Add a row to a table on a slide (PPTX, W5 part 2).
    ///
    /// `shape_id` None → the first table on the slide; Some → the resolved
    /// shape (must contain an `<a:tbl>`, `OOX-E-066`). `position` is the 0-based
    /// insertion index in the row list (insert-BEFORE semantics): the cloned
    /// source is the row currently at `position`; `None` or an out-of-range
    /// value appends at the end cloning the LAST row. Each cloned `<a:tc>`
    /// keeps its `tcPr` but its txBody resets to one empty paragraph (style
    /// parity, no stale text); `data` then fills the new row's cell texts —
    /// more values than columns → `OOX-E-067`. Grid widths are untouched.
    PptxAddTableRow {
        slide_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shape_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<String>>,
    },
    /// Add a column to a table on a slide (PPTX, W5 part 2).
    ///
    /// `shape_id` resolution mirrors [`PatchOp::PptxAddTableRow`]. Inserts an
    /// `<a:gridCol w>` at `position` (`None` → append at the end; out of
    /// range → refused, `OOX-E-068`) and adds a matching `<a:tc>` — a clone of
    /// an existing tc in that row (txBody reset empty) — at the same index in
    /// EVERY `<a:tr>`, so the gridCol count equals the tc count in every row.
    /// `width_pt` defaults to 96pt (1219200 EMU ≈ 1.33in).
    PptxAddTableCol {
        slide_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shape_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        position: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
    },
    /// Set properties on a table cell (PPTX, W5 part 2).
    ///
    /// Operates on the `<a:tc>` at (row, col) — raw `a:tr`/`a:tc` indices, the
    /// python-pptx `table.cell(r, c)` indexing; out of range → `OOX-E-042`.
    /// `shape_id` None → the first table on the slide; Some → the resolved
    /// shape (must contain an `<a:tbl>`, `OOX-E-066`). `fill_color` →
    /// `<a:solidFill>` child of `<a:tcPr>` (after any `ln*` elements —
    /// CT_TableCellProperties sequence); `valign` → the `anchor` attribute
    /// ("top"/"center"/"bottom" or the OOXML aliases "t"/"ctr"/"b",
    /// case-insensitive; unknown → `OOX-E-069`); `margin_*_pt` → the
    /// `marT`/`marB`/`marL`/`marR` attributes in EMU. `bold`/`italic`/
    /// `font_size_pt`/`color` apply to ALL existing `<a:r>` runs in the cell's
    /// txBody paragraphs (merged into an existing rPr or created; sz is
    /// hundredths-of-pt). A cell with zero runs: the formatting fields are a
    /// documented no-op (fill/margins still apply) — never an error.
    #[allow(clippy::too_many_arguments)]
    PptxSetTableCellProps {
        slide_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shape_id: Option<String>,
        row: usize,
        col: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        fill_color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        bold: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        italic: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        font_size_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        color: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        valign: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_top_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_bottom_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_left_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        margin_right_pt: Option<f64>,
    },
    /// Write rich-text runs into a shape's text body (PPTX, W5 part 2).
    ///
    /// `shape_id` resolves with the [`PatchOp::SetSlideText`] semantics. The
    /// default (`replace` None/false) APPENDS the runs as `<a:r>` elements to
    /// the LAST paragraph of the shape's txBody (one empty paragraph is
    /// created when none exists). `replace: true` removes all existing
    /// paragraphs and writes ONE paragraph containing the runs. Each run:
    /// `<a:rPr lang="en-US">` carrying sz (hundredths-of-pt integer),
    /// `b="1"`/`i="1"` (only when true), `u="sng"` (underline true), then
    /// `<a:solidFill>` (color) BEFORE `<a:latin typeface>` (CT_TextCharacterProperties
    /// sequence). An empty `runs` vector is refused with `OOX-E-070` (no-op
    /// refusal).
    PptxAddRunText {
        slide_id: String,
        shape_id: String,
        runs: Vec<RichRun>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        replace: Option<bool>,
    },
    /// Set source-rectangle cropping on a picture (PPTX, W5 part 2).
    ///
    /// The target must be a `<p:pic>` whose `<p:blipFill>` carries an
    /// `<a:blip>` (refused otherwise, `OOX-E-071`). Inserts or merges
    /// `<a:srcRect l t r b>` as the blipFill child IMMEDIATELY AFTER
    /// `<a:blip>` and BEFORE stretch/fillRect (CT_BlipFillProperties
    /// sequence). Attribute values are DrawingML thousandths-of-percent:
    /// `round(frac * 100000)` (python-pptx `crop_left = 0.1` ↔ `l="10000"`).
    /// Only the provided crops are written (merged with an existing srcRect's
    /// other attrs). A value < 0.0 or > 1.0 → `OOX-E-072` (never clamped
    /// silently); no crop field provided → `OOX-E-073`.
    PptxSetPictureCrop {
        slide_id: String,
        shape_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        crop_left: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        crop_right: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        crop_top: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        crop_bottom: Option<f64>,
    },

    // -----------------------------------------------------------------------
    // Wave C5 (audit S5 / R15 / R17 / W11-W13) — pptx table-property and
    // paragraph-property parity: the structural gaps between the python-pptx
    // write surface and the stichos pptx writer that remained after W5.
    // -----------------------------------------------------------------------
    /// Set properties on a table (PPTX, Wave C5 — audit S5).
    ///
    /// `shape_id` resolution mirrors [`PatchOp::PptxAddTableRow`]: None → the
    /// first table on the slide (refused `OOX-E-042` when there is none);
    /// Some → the resolved shape, which must contain an `<a:tbl>` (refused
    /// otherwise, `OOX-E-066`). MERGE semantics: only the supplied fields
    /// change; an op with NO property fields refuses `OOX-E-095` (a no-field
    /// "set" is ambiguous input, never a silent no-op).
    ///
    /// # Field → element mapping (python-pptx 1.0.2 parity, measured)
    /// - `col_widths_pt` — one width per column in points; the vector length
    ///   MUST equal the table's column count (mismatch → `OOX-E-095`). Each
    ///   `a:tblGrid/a:gridCol/@w` is rewritten in EMU (pt × 12700, rounded),
    ///   and the owning `<p:graphicFrame>`'s `<p:xfrm>/<a:ext>@cx` is updated
    ///   to the sum (the python-pptx `Column.width` setter behaviour —
    ///   `Table.notify_width_changed`). A negative width refuses `OOX-E-095`
    ///   (python-pptx accepts negatives; stichos does not write schema-
    ///   nonsense — documented deviation).
    /// - `row_heights_pt` — one height per row; length MUST equal the row
    ///   count. Each `<a:tr/@h>` is rewritten in EMU and the frame's
    ///   `<a:ext>@cy` updated to the sum (python-pptx `Row.height` /
    ///   `notify_height_changed`). Negatives refuse `OOX-E-095`.
    /// - `table_style_id` — the `<a:tableStyleId>` text inside `<a:tblPr>`
    ///   (created when absent, as tblPr's FIRST child — CT_TableProperties
    ///   sequence `tableStyleId?, extLst?`). Accepts a braced
    ///   `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` GUID or the bare form;
    ///   written braced (the python-pptx template form). Malformed →
    ///   `OOX-E-095`. There is no "clear the style" form in this op.
    /// - `first_row` / `band_row` — the `<a:tblPr/@firstRow>` / `@bandRow`
    ///   booleans, python-pptx `OptionalAttribute` semantics: Some(true)
    ///   writes `"1"`, Some(false) REMOVES the attribute (the default-removal
    ///   behaviour), None leaves it untouched.
    ///
    /// A frame WITHOUT `<p:xfrm>` (a "bare table") refuses `OOX-E-095` when
    /// `col_widths_pt` / `row_heights_pt` is supplied (C5-remainder): the
    /// documented extent-sync contract cannot be honoured, ECMA-376's
    /// CT_GraphicalObjectFrame REQUIRES `p:xfrm` (minOccurs="1"), and
    /// python-pptx raises `InvalidXmlError` on exactly this edge (measured
    /// 1.0.2: `CT_GraphicalObjectFrame.xfrm` is OneAndOnlyOne and its
    /// `get_or_add_xfrm` override never creates one). stichos does not
    /// fabricate geometry — repair the frame first. The non-extent fields
    /// (tableStyleId / firstRow / bandRow) still work on a bare table.
    PptxSetTableProps {
        slide_id: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        shape_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        table_style_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        first_row: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        band_row: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        col_widths_pt: Option<Vec<f64>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        row_heights_pt: Option<Vec<f64>>,
    },
    /// Set properties on a paragraph of a shape's (or a table cell's) text
    /// frame (PPTX, Wave C5 — audit S5 / G9; C5-remainder closes the
    /// bullet-write and table-cell-addressing gaps).
    ///
    /// `shape_id` resolves with the [`PatchOp::PptxAddRunText`] semantics
    /// (required — a paragraph always belongs to a shape). The target is the
    /// `paragraph_index`-th `<a:p>` DIRECT child of the shape's `<p:txBody>`
    /// (python-pptx `text_frame.paragraphs` indexing); out of range →
    /// `OOX-E-096`. MERGE semantics: only the supplied fields change; an op
    /// with NO property fields refuses `OOX-E-096`. An `<a:pPr>` is created
    /// as the paragraph's FIRST child when absent (CT_TextParagraph: `pPr?`
    /// precedes the run content).
    ///
    /// # Table-cell paragraphs (C5-remainder)
    /// A paragraph inside a table cell is addressed by supplying BOTH
    /// `table_row` and `table_col` (the raw `a:tr`/`a:tc` indices — the
    /// python-pptx `table.cell(r, c)` indexing) together with the
    /// graphicFrame's `shape_id`: the target paragraph is then the
    /// `paragraph_index`-th `<a:p>` of the CELL's `<a:txBody>` (python-pptx
    /// `table.cell(r, c).text_frame.paragraphs[i]`). Supplying only ONE of
    /// the two refuses `OOX-E-096`. A graphicFrame target WITHOUT
    /// `table_row`/`table_col` still refuses `OOX-E-096` (the op never
    /// silently reaches into cell txBodies — the refusal now points at the
    /// addressing fields instead of declaring cell paragraphs out of scope).
    /// Cell out of range → `OOX-E-042` (the cell-ops code); the shape target
    /// carries no table → `OOX-E-066`.
    ///
    /// # Field → element mapping (python-pptx 1.0.2 parity, measured)
    /// - `level` — the `<a:pPr/@lvl>` indent level (ST_TextIndentLevelType
    ///   0..8; > 8 refuses `OOX-E-096`). python-pptx default-removal
    ///   semantics: Some(0) REMOVES the attribute, Some(n>0) writes `lvl="n"`.
    /// - `alignment` — the `<a:pPr/@algn>` value. Accepts the python-pptx
    ///   friendly names (left/center/right/justify/distribute/thai_distribute)
    ///   AND the OOXML attribute values (l/ctr/r/just/dist/thaiDist),
    ///   case-insensitive; written as the OOXML value. Unknown → `OOX-E-096`.
    /// - `line_spacing` — a multiple (e.g. 1.5) → `<a:lnSpc>/<a:spcPct
    ///   val>` = round(multiple × 100000); validated 0.0..132.0 inclusive
    ///   (python-pptx `ST_TextSpacingPercentOrPercentString`). Mutually
    ///   exclusive with `line_spacing_pt` (both supplied → `OOX-E-096`).
    /// - `line_spacing_pt` — exact points → `<a:lnSpc>/<a:spcPct>`'s sibling
    ///   `<a:spcPts val>` = round(pt × 100) centipoints; validated
    ///   0.0..1584.0 pt inclusive (python-pptx's measured acceptance bound:
    ///   EMU ≤ 20116800).
    /// - `space_before_pt` / `space_after_pt` — `<a:spcBef>` / `<a:spcAft>`
    ///   children, each `<a:spcPts val>` = round(pt × 100) centipoints, same
    ///   0.0..1584.0 pt bound. A supplied field REPLACES any existing
    ///   lnSpc/spcBef/spcAft wholesale (python-pptx's setter removes the old
    ///   element first — spcPct and spcPts never coexist inside one lnSpc).
    /// - `bullet_char` (C5-remainder) — `<a:buChar char="…"/>`: the value
    ///   MUST be exactly ONE character (empty or multi-char refuses
    ///   `OOX-E-096`; the attribute is XML-escaped). Writing it REPLACES any
    ///   existing bullet-type element (buNone/buAutoNum/buChar/buBlip — the
    ///   EG_TextBullet schema CHOICE carries at most one member); the
    ///   independent buClr/buSz*/buFont* groups are left untouched.
    /// - `bullet_none` (C5-remainder) — Some(true) writes `<a:buNone/>`
    ///   (same replace-a-existing-bullet semantics); Some(false) REMOVES an
    ///   existing `<a:buNone/>` and nothing else (the element-form analogue
    ///   of the firstRow/bandRow default-removal). A payload setting BOTH a
    ///   bullet_char and bullet_none=true refuses `OOX-E-096` (two bullet
    ///   group members — INV-2, validated BEFORE any DOM touch).
    ///
    /// Child order inside `<a:pPr>` follows the CT_TextParagraphProperties
    /// sequence (lnSpc, spcBef, spcAft, buClrTx, buClr, buSzTx, buSzPct,
    /// buSzPts, buFontTx, buFont, buNone, buAutoNum, buChar, buBlip,
    /// tabLst, defRPr, extLst).
    PptxSetParagraphProps {
        slide_id: String,
        shape_id: String,
        paragraph_index: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        level: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        alignment: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        space_before_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        space_after_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_spacing: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        line_spacing_pt: Option<f64>,
        /// C5-remainder: `<a:buChar char="…"/>` — exactly one character
        /// (additive; legacy payloads deserialise with None).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        bullet_char: Option<String>,
        /// C5-remainder: `<a:buNone/>` write (true) / removal (false)
        /// (additive; legacy payloads deserialise with None).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        bullet_none: Option<bool>,
        /// C5-remainder: table-cell paragraph addressing — the raw `a:tr`
        /// index of the cell (with `table_col`; additive).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        table_row: Option<usize>,
        /// C5-remainder: table-cell paragraph addressing — the raw `a:tc`
        /// index of the cell (with `table_row`; additive).
        #[serde(skip_serializing_if = "Option::is_none", default)]
        table_col: Option<usize>,
    },

    // -----------------------------------------------------------------------
    // Wave C7a (audit 03-python-pptx V11/V12) — pptx chart CREATE parity:
    // python-pptx's `shapes.add_chart(...)` surface had no stichos
    // counterpart (B4 only READ chart parts).
    // -----------------------------------------------------------------------
    /// Add a native chart to a slide (PPTX, Wave C7a — audit 03-python-pptx
    /// V11; C7b completes the chart-type matrix). Wire name: `pptx_add_chart`.
    ///
    /// Creates a new chart part (`ppt/charts/chartN.xml`, N the next free
    /// number), wires a `<p:graphicFrame>` carrying `<c:chart r:id>` into the
    /// slide's spTree, and registers both the slide→chart relationship and the
    /// package content-type override
    /// (`application/vnd.openxmlformats-officedocument.drawingml.chart+xml`).
    /// The chart-XML generator emits the minimal schema-valid `<c:chartSpace>`
    /// for every chart type python-pptx 1.0.2 can round-trip (measured against
    /// the library's own `PlotFactory` / `PlotTypeInspector` — see the mapping
    /// table below).
    ///
    /// # Semantics
    /// - `chart_type` — case-insensitive; the snake_case of a python-pptx
    ///   `XL_CHART_TYPE` member. **C7b supported set (32 types)** — every type
    ///   python-pptx can create, PLUS the three `area3DChart` types python-pptx
    ///   can READ (but not create) back:
    ///
    ///   | wire name | plot element | reads back as |
    ///   |---|---|---|
    ///   | `column_clustered` / `column_stacked` / `column_stacked_100` | barChart (col) | COLUMN_* |
    ///   | `bar_clustered` / `bar_stacked` / `bar_stacked_100` | barChart (bar) | BAR_* |
    ///   | `area` / `area_stacked` / `area_stacked_100` | areaChart | AREA* |
    ///   | `line` / `line_markers` | lineChart (standard) | LINE / LINE_MARKERS |
    ///   | `line_stacked` / `line_markers_stacked` | lineChart (stacked) | LINE_STACKED* |
    ///   | `line_stacked_100` / `line_markers_stacked_100` | lineChart (percentStacked) | LINE_STACKED_100* |
    ///   | `pie` / `pie_exploded` | pieChart | PIE / PIE_EXPLODED |
    ///   | `doughnut` / `doughnut_exploded` | doughnutChart | DOUGHNUT* |
    ///   | `radar` / `radar_markers` / `radar_filled` | radarChart | RADAR* |
    ///   | `xy_scatter` / `xy_scatter_lines` / `xy_scatter_lines_no_markers` / `xy_scatter_smooth` / `xy_scatter_smooth_no_markers` | scatterChart | XY_SCATTER* |
    ///   | `bubble` / `bubble_three_d_effect` | bubbleChart | BUBBLE* |
    ///   | `three_d_area` / `three_d_area_stacked` / `three_d_area_stacked_100` | area3DChart | THREE_D_AREA* |
    ///
    ///   **Refused (41 types, `OOX-E-098`)** — every XL_CHART_TYPE member
    ///   python-pptx 1.0.2 can NEITHER create NOR read back (its `PlotFactory`
    ///   raises `ValueError: unsupported plot type` on them, so a create→
    ///   read-back round-trip is impossible): all `surface*` (4), all `stock*`
    ///   (4), `bar_of_pie` / `pie_of_pie` (2), all `three_d_bar*` /
    ///   `three_d_column*` / `three_d_line` / `three_d_pie*` (10), and all
    ///   `cone*` / `cylinder*` / `pyramid*` (21). Refusing is the honest
    ///   behaviour (INV-2): emitting an element python-pptx cannot read would
    ///   silently mislabel the chart. See the report for the full evidence.
    /// - `categories` — the shared category axis labels (pie/doughnut: the slice
    ///   labels). Required NON-EMPTY for the category families; every series'
    ///   `values` length MUST equal it (mismatch → `OOX-E-098`). **Ignored for
    ///   the scatter/bubble families** (their x-axis is the per-series
    ///   `x_values`); leave it empty there. Emitted as `<c:cat>/<c:strRef>` per
    ///   series with a `Sheet1!`-style `c:f` formula (schema-required; the
    ///   `c:strCache`/`c:numCache` carries the data python-pptx reads).
    /// - `series` — one or more [`PptxChartSeries`] (empty → `OOX-E-098`);
    ///   each becomes a `<c:ser>` with `<c:idx>`/`<c:order>` = its position.
    ///   Scatter/bubble series MUST carry `x_values` (length == `values`);
    ///   bubble series MUST also carry `bubble_sizes` (length == `values`)
    ///   (mismatch → `OOX-E-098`).
    /// - `title` — optional chart title; when supplied it renders as the
    ///   `<c:title>/<c:tx>/<c:rich>` element (python-pptx golden shape); when
    ///   absent `<c:autoTitleDeleted val="0"/>` is emitted with no title
    ///   element (the generator's documented default — no fabricated title).
    /// - `x_pt` / `y_pt` / `width_pt` / `height_pt` — frame geometry in POINTS
    ///   (EMU = pt × 12700, rounded), mirroring [`PatchOp::PptxAddTable`]'s
    ///   units. Defaults when omitted: x=72pt (1in), y=72pt (1in),
    ///   width=432pt (6in), height=252pt (3.5in) — a chart that fits the
    ///   default 10×7.5in slide. Negative or zero geometry refuses
    ///   `OOX-E-098`.
    ///
    /// # C7b formatting (all optional, additive)
    /// - `legend` / `legend_position` — emit `<c:legend>` (+ `<c:legendPos>`)
    ///   when `legend` is `Some(true)`; `legend_position` is one of `right` /
    ///   `left` / `top` / `bottom` / `top_right` (default `right` when the
    ///   position is omitted but a legend is requested). No legend element is
    ///   emitted when `legend` is `None`/`false` (the C7a default).
    /// - `category_axis_title` / `value_axis_title` — `<c:title>` on the
    ///   `<c:catAx>` / `<c:valAx>` (axis-bearing families only; ignored for
    ///   pie/doughnut which carry no axes).
    ///
    /// # Deliberately NOT emitted (documented)
    /// No multi-level categories, no `txPr`, no `dLbls` (python-pptx emits
    /// optional data-label defaults; the round-trip reads type + caches alone).
    PptxAddChart {
        slide_id: String,
        chart_type: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        title: Option<String>,
        categories: Vec<String>,
        series: Vec<PptxChartSeries>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        x_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        y_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        width_pt: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        height_pt: Option<f64>,
        /// Emit a `<c:legend>` (C7b). `None`/`false` → no legend element (C7a
        /// default). Additive.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        legend: Option<bool>,
        /// Legend position (C7b): `right` / `left` / `top` / `bottom` /
        /// `top_right`. Default `right` when a legend is requested without a
        /// position. Additive.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        legend_position: Option<String>,
        /// `<c:catAx>/<c:title>` text (C7b); axis-bearing families only.
        /// Additive.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        category_axis_title: Option<String>,
        /// `<c:valAx>/<c:title>` text (C7b); axis-bearing families only.
        /// Additive.
        #[serde(skip_serializing_if = "Option::is_none", default)]
        value_axis_title: Option<String>,
    },

    // -----------------------------------------------------------------------
    // Wave C2 — core document properties (OOXML docProps/core.xml, all three
    // formats; ODF merge-edits or creates meta.xml — alignment-audit C2).
    // -----------------------------------------------------------------------
    /// Merge-edit the core document properties (`docProps/core.xml`) —
    /// Wave C2 (audit V14 / R34 / W22 / C14: no core-props edit op existed in
    /// any format).  Wire name: `set_core_props`.  Routed for docx, xlsx AND
    /// pptx — the OPC core-properties part is the same schema in all three
    /// packages.  ODF (odt/ods/odp) routes to the same op name against
    /// `meta.xml` (merge-edit, or create with manifest wiring when the part
    /// is absent — alignment-audit §9.5 B1 / §10.5 C2); operands with no ODF
    /// equivalent (`category`/`revision`/`last_modified_by`), empty ops, and
    /// invalid W3CDTF refuse `ODF-E-022` there.
    ///
    /// # Semantics
    /// MERGE: only the supplied fields change; every other element of
    /// `docProps/core.xml` is preserved (position, attributes, text).  An
    /// existing element for a supplied term has its text replaced (attributes
    /// like `xsi:type` on `dcterms:*` are kept); a missing element is
    /// inserted at its ECMA-376 `CT_CoreProperties` schema position — the
    /// same order python-docx 1.2.0 itself emits (verified empirically).
    /// Text values are XML-escaped on write.
    ///
    /// `dcterms:modified` is REFRESHED to the current UTC time on every
    /// successful write, the way a real editor (Word/LibreOffice) does on
    /// save — unless `modified` is supplied explicitly, in which case the
    /// supplied value wins and no refresh happens.
    ///
    /// # Honesty (INV-2 / A1 doctrine)
    /// - An op with NO property fields supplied refuses `OOX-E-090` (a
    ///   no-field "set" is ambiguous input, never a silent no-op).
    /// - `created` / `modified` / `last_printed` must be W3CDTF
    ///   (`YYYY-MM-DDTHH:MM:SSZ`, optional fractional seconds and numeric UTC
    ///   offset); an invalid value refuses `OOX-E-090` — never
    ///   schema-invalid markup that python-docx/openpyxl would reject on load.
    /// - A package whose `docProps/core.xml` is missing (or unparseable, or
    ///   whose root is not `coreProperties`) refuses `OOX-E-090` — the
    ///   OOXML route merges into an EXISTING core-properties part; it does
    ///   not fabricate one (the same doctrine as the W8 `XmlPatch`
    ///   part-missing refusal).  The ODF route diverges deliberately: a
    ///   missing `meta.xml` gets one CREATED (with manifest wiring), because
    ///   ODF packages routinely ship without the part.
    ///
    /// # Field → element mapping
    /// `title`→`dc:title`, `creator`→`dc:creator`, `subject`→`dc:subject`,
    /// `description`→`dc:description`, `keywords`→`cp:keywords`,
    /// `category`→`cp:category`, `last_modified_by`→`cp:lastModifiedBy`,
    /// `revision`→`cp:revision`, `created`→`dcterms:created`,
    /// `modified`→`dcterms:modified`, `last_printed`→`cp:lastPrinted`,
    /// `language`→`dc:language`.
    ///
    /// NOTE: python-docx/python-pptx's `core_properties.comments` IS
    /// `dc:description` — reachable here via `description` (the pyoracle
    /// asserts it through the library's own `comments` API).  stichos's IR
    /// `comments` field is an app.xml artifact with no core.xml element.
    /// `company`/`manager`/`version`/`hyperlinks_based_on` are EXTENDED
    /// (app.xml) properties, not core — out of scope for this op.
    SetCoreProps {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        creator: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        subject: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        keywords: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        category: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        last_modified_by: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        revision: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        created: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        modified: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        last_printed: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        language: Option<String>,
    },

    // -----------------------------------------------------------------------
    // W8 escape hatch — raw-XML surgery on any package part (OOXML-scoped).
    // -----------------------------------------------------------------------
    /// Raw-XML escape hatch (W8, "the lxml answer"): mutate the DOM of any
    /// part of an OOXML package through a strict XPath subset.
    ///
    /// # Semantics (per [`XmlPatchAction`])
    /// - `set_attr` — insert or replace each entry of `attrs` on EVERY matched
    ///   element. `attrs` missing/empty → `OOX-E-078`. Attribute names are
    ///   stored verbatim (the parser keeps the whole qualified name, e.g.
    ///   `xml:space`, as the attribute name — no prefix split), and values are
    ///   stored verbatim too: pass pre-escaped XML text for `& < > " '`
    ///   (the DOM serializer writes values as-is, matching the house rule in
    ///   `adapters_ooxml::xml`). An identity set_attr (writing an attribute's
    ///   current value back) is byte-stable.
    /// - `append_child` — parse the `xml` operand with the package DOM parser;
    ///   it must yield EXACTLY ONE element root (parse failure or multiple
    ///   roots → `OOX-E-078`). A clone of that root is appended as the LAST
    ///   child of EVERY matched element. `xml` missing → `OOX-E-078`.
    /// - `remove` — remove EVERY matched element from its parent. Removing the
    ///   document ROOT element is refused (`OOX-E-078`, tree-corruption
    ///   guard). Multiple matches under the same parent are removed in
    ///   descending index order.
    ///
    /// # XPath subset
    /// A strict, hand-rolled subset (there is NO xpath library in this
    /// workspace). Supported: leading `/` or `//`, `*`, `prefix:local` and
    /// bare `local` element steps, positional predicates `[N]` (1-based,
    /// document order) and `[last()]`, attribute predicates `[@attr]`,
    /// `[@attr='value']` / `[@attr="value"]` (exact equality, no escape
    /// processing), conjoined (AND) predicates. ANY other syntax (functions
    /// beyond `last()`, `..`, unions `|`, `!=`, `<`, `>`, `contains()`,
    /// `text()`, axes, ...) is a parse error → `OOX-E-077`. Never silently
    /// mis-evaluated. See the `adapters_ooxml::xml_patch` module docs for the
    /// full grammar and the matching rules.
    ///
    /// # Fields
    /// - `part` — target part URI (one leading `/` is stripped), e.g.
    ///   `word/document.xml`. Missing from the package → `OOX-E-075`.
    /// - `xpath` — the strict-subset path. Malformed/unsupported →
    ///   `OOX-E-077`; zero matches → `OOX-E-076` (a silent no-op is refused,
    ///   INV-2).
    /// - `action` — the mutation kind.
    /// - `xml` / `attrs` — action operands (see above).
    ///
    /// # Honesty notes
    /// - Policy-gated (C10): when an edit policy is attached, the target part
    ///   is evaluated against [`DeniedAction::MacroPartWrite`]; denial →
    ///   `OOX-E-079`. With no policy the executor's default permissive policy
    ///   applies.
    /// - Edits are RAW: they are NOT revision-tracked. When the executor runs
    ///   with `revisions: true`, the result carries an `OOX-W-400` warning
    ///   (warnings never block acceptance).
    /// - v1 limitation: a dirty part is re-serialized from the DOM, which
    ///   normalizes attribute order (BTreeMap order) — the same pre-existing
    ///   `xml.rs` behavior the W5 writers ride along with.
    /// - Ops on the same part apply sequentially to the evolving DOM (the
    ///   batch is all-or-nothing).
    XmlPatch {
        part: String,
        xpath: String,
        action: XmlPatchAction,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        xml: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        attrs: Option<std::collections::BTreeMap<String, String>>,
    },
}

/// Result of applying a patch operation to an IR document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyResult {
    /// Diagnostics produced during the apply.
    pub diagnostics: Vec<Diagnostic>,
    /// Element IDs that were modified or inserted.
    pub changed_element_ids: Vec<ElementId>,
    /// Fidelity budget reflecting what was preserved.
    pub fidelity_budget: FidelityBudget,
}

/// Apply a single patch operation to an IR document.
///
/// Returns `Ok(ApplyResult)` with any diagnostics, changed IDs, and
/// fidelity budget. Unknown operations return a `GP-E-001` diagnostic.
pub fn apply_op(ir: &mut IRDocument, op: &PatchOp) -> Result<ApplyResult, Vec<Diagnostic>> {
    let diagnostics = Vec::new();
    let mut changed: Vec<ElementId> = Vec::new();

    match op {
        PatchOp::Insert { anchor, kind } => {
            let new_id = ElementId::derive(kind.as_str(), &[kind], &());
            let new_node = TaggedNode {
                id: new_id,
                tag: kind.clone(),
                alt_text: None,
                bbox: None,
                children: vec![],
            };
            if let Some(parent) = find_parent_mut(&mut ir.root, anchor) {
                if let Some(pos) = parent.children.iter().position(|c| c.id == *anchor) {
                    parent.children.insert(pos + 1, new_node);
                    changed.push(parent.children[pos + 1].id.clone());
                }
            }
        }
        PatchOp::ReplaceText { elem, old, new } => {
            // G5 (D4): `old` validation — see the variant's doc comment and
            // `replace_text_in_tree`.
            replace_text_in_tree(&mut ir.root, elem, old, new, &mut changed)
                .map_err(|d| vec![d])?;
        }
        PatchOp::Delete { elem } => {
            delete_from_tree(&mut ir.root, elem, &mut changed);
        }
        PatchOp::SetRunProps { elem, props } => {
            // G6 (D4): validate the G6 value fields pre-mutation — an unknown
            // highlight/vertAlign refuses OOX-E-102 instead of writing a
            // schema-invalid w:val (or silently dropping the field).
            let diags = validate_run_props(props);
            if !diags.is_empty() {
                return Err(diags);
            }
            set_run_props_in_tree(&mut ir.root, elem, props, &mut changed);
        }
        PatchOp::SetCellValue { cell, value } => {
            set_cell_value_in_tree(&mut ir.root, cell, value, &mut changed);
        }
        PatchOp::SetCellRich { cell, runs } => {
            set_cell_rich_text_in_tree(&mut ir.root, cell, runs, &mut changed);
        }
        PatchOp::TrackInsert {
            anchor,
            kind,
            author,
            timestamp,
        } => {
            let new_id =
                ElementId::derive(kind.as_str(), &[kind], &format!("track_ins_{}", author));
            let new_node = TaggedNode {
                id: new_id.clone(),
                tag: kind.clone(),
                alt_text: Some(format!(
                    "tracked_insert:author={}:timestamp={}",
                    author, timestamp
                )),
                bbox: None,
                children: vec![],
            };
            if let Some(parent) = find_parent_mut(&mut ir.root, anchor) {
                if let Some(pos) = parent.children.iter().position(|c| c.id == *anchor) {
                    parent.children.insert(pos + 1, new_node);
                    changed.push(parent.children[pos + 1].id.clone());
                }
            }
        }
        PatchOp::TrackDelete {
            elem,
            author,
            timestamp,
        } => {
            if let Some(node) = find_node_mut(&mut ir.root, elem) {
                let current = node.alt_text.clone().unwrap_or_default();
                node.alt_text = Some(
                    format!(
                        "tracked_delete:author={}:timestamp={}:{}",
                        author, timestamp, current
                    )
                    .trim_start_matches(':')
                    .to_string(),
                );
                changed.push(node.id.clone());
            }
        }
        PatchOp::SetStyle {
            style_id,
            name,
            style_type,
            based_on,
            bold,
            italic,
            font_name,
            font_size_pt,
        } => {
            let props = format!(
                "set_style:id={}:name={}:type={}:based_on={:?}:bold={:?}:italic={:?}:font={:?}:size={:?}",
                style_id, name, style_type, based_on, bold, italic, font_name, font_size_pt
            );
            let new_id = ElementId::derive("style", &["set_style", style_id], &props);
            let _ = new_id;
            let styled = "styled".to_string();
            changed.push(ElementId::derive(
                "style",
                &["set_style", style_id],
                &styled,
            ));
        }
        PatchOp::AssignStyle { elem, style_id } => {
            // Actually modify the IR tree: store style assignment in alt_text of target node
            if let Some(node) = find_node_mut(&mut ir.root, elem) {
                let current = node.alt_text.clone().unwrap_or_default();
                node.alt_text = Some(
                    format!(
                        "assign_style:{}{}",
                        style_id,
                        if current.is_empty() { "" } else { &current }
                    )
                    .trim_start_matches(':')
                    .to_string(),
                );
                changed.push(node.id.clone());
            }
        }
        PatchOp::AddHyperlink {
            target,
            elem,
            tooltip,
        } => {
            // Actually modify the IR tree: store hyperlink in alt_text of target node
            if let Some(node) = find_node_mut(&mut ir.root, elem) {
                let current = node.alt_text.clone().unwrap_or_default();
                let tooltip_str = tooltip
                    .as_ref()
                    .map(|t| format!(":tooltip={}", t))
                    .unwrap_or_default();
                node.alt_text = Some(
                    format!(
                        "hyperlink:{}{}{}",
                        target,
                        tooltip_str,
                        if current.is_empty() { "" } else { &current }
                    )
                    .trim_start_matches(':')
                    .to_string(),
                );
                changed.push(node.id.clone());
            }
        }
        PatchOp::SetShapeProps {
            slide_id,
            shape_id,
            x_pt,
            y_pt,
            width_pt,
            height_pt,
            rotation,
            fill_color,
            line_color,
            ..
        } => {
            let mut extra = String::new();
            if let Some(x) = x_pt {
                extra.push_str(&format!(",x={}", x));
            }
            if let Some(y) = y_pt {
                extra.push_str(&format!(",y={}", y));
            }
            if let Some(w) = width_pt {
                extra.push_str(&format!(",w={}", w));
            }
            if let Some(h) = height_pt {
                extra.push_str(&format!(",h={}", h));
            }
            if let Some(r) = rotation {
                extra.push_str(&format!(",rot={}", r));
            }
            if let Some(f) = &fill_color {
                extra.push_str(&format!(",fill={}", f));
            }
            if let Some(l) = &line_color {
                extra.push_str(&format!(",line={}", l));
            }
            let props = format!(
                "set_shape_props:slide={}:shape:{}{}",
                slide_id, shape_id, extra,
            );
            let new_id =
                ElementId::derive("shape_props", &["slide_props", slide_id, shape_id], &props);
            let _ = new_id;
            let modified = "modified".to_string();
            changed.push(ElementId::derive(
                "shape_props",
                &["slide_props", slide_id, shape_id],
                &modified,
            ));
        }
        PatchOp::InsertPicture {
            slide_id,
            data,
            mime_type,
            alt_text,
            ..
        } => {
            let mut meta = format!(
                "insert_picture:slide={}:mime={}:len={}",
                slide_id,
                mime_type,
                data.len()
            );
            if let Some(ref alt) = alt_text {
                meta.push_str(&format!(":alt={}", alt));
            }
            let new_id = ElementId::derive("picture", &["insert_pic", slide_id], &meta);
            let _ = new_id;
            let added = "added".to_string();
            changed.push(ElementId::derive(
                "picture",
                &["insert_pic", slide_id],
                &added,
            ));
        }
        PatchOp::SetSlideText {
            slide_id,
            shape_id,
            text,
        } => {
            let new_id = ElementId::derive("slide_text", &["slide_text", slide_id, shape_id], text);
            let _ = new_id;
            let set_text = "set_text".to_string();
            changed.push(ElementId::derive(
                "slide_text",
                &["slide_text", slide_id, shape_id],
                &set_text,
            ));
        }
        PatchOp::SetTableCellText {
            slide_id,
            table_row,
            table_col,
            text,
            ..
        } => {
            let row_col = format!("{}x{}", table_row, table_col);
            let new_id =
                ElementId::derive("table_cell_text", &["table_cell", slide_id, &row_col], text);
            let _ = new_id;
            let cell_text = "set_cell_text".to_string();
            changed.push(ElementId::derive(
                "table_cell_text",
                &["table_cell", slide_id, &row_col],
                &cell_text,
            ));
        }
        PatchOp::SetSlideNotes { slide_id, notes } => {
            let new_id = ElementId::derive("slide_notes", &["notes", slide_id], notes);
            let _ = new_id;
            let set_notes = "set_notes".to_string();
            changed.push(ElementId::derive(
                "slide_notes",
                &["notes", slide_id],
                &set_notes,
            ));
        }
        // XLSX structural ops — writer handles the actual XML; IR marks them changed.
        PatchOp::SetCellStyle { cell_ref, .. } => {
            changed.push(ElementId::derive(
                "xlsx_style",
                &["set_cell_style", cell_ref],
                &"applied".to_string(),
            ));
        }
        PatchOp::SetFreezePane {
            sheet_name,
            row,
            col,
        } => {
            changed.push(ElementId::derive(
                "xlsx_freeze",
                &["freeze_pane", sheet_name],
                &format!("row:{}:col:{}", row, col),
            ));
        }
        PatchOp::SetRowColDim {
            sheet_name,
            col_index,
            row_index,
            ..
        } => {
            let key = match (col_index, row_index) {
                (Some(c), None) => format!("coldim:col:{}", c),
                (None, Some(r)) => format!("coldim:row:{}", r),
                _ => "coldim:general".to_string(),
            };
            changed.push(ElementId::derive(
                "xlsx_rowcoldim",
                &["set_rowcol_dim", sheet_name],
                &key,
            ));
        }
        PatchOp::SetAutoFilter {
            sheet_name,
            range,
            filter_columns,
        } => {
            // Criteria-aware key: ops WITHOUT filter_columns keep the
            // historical range-only key (additive — no id drift); ops WITH
            // criteria fold a criteria summary in so distinct criteria sets
            // derive distinct ids. The values-kind specs keep the historical
            // C6 key shape (no drift); G4 adds key shapes for the
            // customFilters/top10 kinds (new ids — nothing to drift from).
            let mut key = range.clone().unwrap_or_default();
            if let Some(cols) = filter_columns {
                let summary: Vec<String> = cols
                    .iter()
                    .map(|c| {
                        let crit = match (&c.values, &c.custom_filters, &c.top10) {
                            (Some(vals), None, None) => vals.join("\u{1}"),
                            (None, Some(cfs), None) => {
                                let and = c.custom_filters_and.map(|a| a as u8).unwrap_or(2);
                                let conds: Vec<String> = cfs
                                    .iter()
                                    .map(|f| {
                                        format!(
                                            "{}={}",
                                            f.operator.as_deref().unwrap_or("equal"),
                                            f.val
                                        )
                                    })
                                    .collect();
                                format!("cf{and}:{}", conds.join("\u{1}"))
                            }
                            (None, None, Some(t)) => format!(
                                "t10:{}:{}:{}:{}",
                                t.top.map(|b| b as u8).unwrap_or(2),
                                t.percent.map(|b| b as u8).unwrap_or(2),
                                t.val,
                                t.filter_val
                                    .map(|v| v.to_string())
                                    .unwrap_or_else(|| "-".to_string())
                            ),
                            // Unreachable on the write path: the writers
                            // refuse no/multiple criterion kinds (OOX-E-099).
                            _ => "invalid".to_string(),
                        };
                        format!("{}:{}", c.col_id, crit)
                    })
                    .collect();
                key.push_str(&format!("|fc:{}", summary.join(";")));
            }
            changed.push(ElementId::derive(
                "xlsx_autofilter",
                &["auto_filter", sheet_name],
                &key,
            ));
        }
        PatchOp::SetConditionalFormat {
            sheet_name,
            sqref,
            cf_type,
            ..
        } => {
            changed.push(ElementId::derive(
                "xlsx_cond_fmt",
                &["conditional_format", sheet_name, sqref],
                &cf_type,
            ));
        }
        PatchOp::SetSheetProtection { sheet_name, .. } => {
            changed.push(ElementId::derive(
                "xlsx_protection",
                &["sheet_protection", sheet_name],
                &"applied".to_string(),
            ));
        }
        PatchOp::SetPageSetup {
            sheet_name,
            orientation,
            paper_size,
            ..
        } => {
            let key = format!(
                "ps:orient:{}:psize:{}",
                orientation.as_deref().unwrap_or("default"),
                paper_size.unwrap_or(0)
            );
            changed.push(ElementId::derive(
                "xlsx_pagesetup",
                &["page_setup", sheet_name],
                &key,
            ));
        }
        PatchOp::SetCellHyperlink {
            cell_ref,
            target_url,
            ..
        } => {
            changed.push(ElementId::derive(
                "xlsx_hyperlink",
                &["cell_hyperlink", cell_ref],
                target_url,
            ));
        }
        PatchOp::SetDefinedName { name, formula, .. } => {
            changed.push(ElementId::derive(
                "xlsx_defined_name",
                &["defined_name", name],
                formula,
            ));
        }
        PatchOp::SetDataValidation {
            cell_ref,
            validation_type,
            ..
        } => {
            changed.push(ElementId::derive(
                "xlsx_data_validation",
                &["data_validation", cell_ref],
                &validation_type,
            ));
        }
        PatchOp::AddTable {
            sheet_name,
            table_name,
            ..
        } => {
            changed.push(ElementId::derive(
                "xlsx_add_table",
                &["add_table", sheet_name],
                table_name,
            ));
        }
        PatchOp::RemoveTable {
            sheet_name,
            table_name,
        } => {
            changed.push(ElementId::derive(
                "xlsx_remove_table",
                &["remove_table", sheet_name],
                table_name,
            ));
        }
        // W4 XLSX sheet/comment/formula ops — the writer handles the actual
        // XML; IR marks them changed.
        PatchOp::AddSheet { sheet_name, .. } => {
            changed.push(ElementId::derive(
                "xlsx_add_sheet",
                &["add_sheet"],
                sheet_name,
            ));
        }
        PatchOp::DeleteSheet { sheet_name } => {
            changed.push(ElementId::derive(
                "xlsx_delete_sheet",
                &["delete_sheet"],
                sheet_name,
            ));
        }
        PatchOp::RenameSheet {
            sheet_name,
            new_name,
        } => {
            changed.push(ElementId::derive(
                "xlsx_rename_sheet",
                &["rename_sheet", sheet_name],
                new_name,
            ));
        }
        PatchOp::ReorderSheet {
            sheet_name,
            position,
        } => {
            changed.push(ElementId::derive(
                "xlsx_reorder_sheet",
                &["reorder_sheet", sheet_name],
                &position.to_string(),
            ));
        }
        PatchOp::CopySheet {
            sheet_name,
            new_name,
        } => {
            changed.push(ElementId::derive(
                "xlsx_copy_sheet",
                &["copy_sheet", sheet_name],
                new_name,
            ));
        }
        PatchOp::SetWorkbookProtection { .. } => {
            changed.push(ElementId::derive(
                "xlsx_wb_protection",
                &["workbook_protection"],
                &"applied".to_string(),
            ));
        }
        PatchOp::SetCellComment {
            sheet_name,
            cell_ref,
            ..
        } => {
            changed.push(ElementId::derive(
                "xlsx_cell_comment",
                &["cell_comment", sheet_name, cell_ref],
                &"applied".to_string(),
            ));
        }
        PatchOp::WriteFormula { cell_ref, .. } => {
            changed.push(ElementId::derive(
                "xlsx_formula",
                &["write_formula", cell_ref],
                &"applied".to_string(),
            ));
        }
        PatchOp::MergeCells { sheet_name, range } => {
            changed.push(ElementId::derive(
                "xlsx_merge_cells",
                &["merge_cells", sheet_name],
                range,
            ));
        }
        PatchOp::UnmergeCells { sheet_name, range } => {
            changed.push(ElementId::derive(
                "xlsx_unmerge_cells",
                &["unmerge_cells", sheet_name],
                range,
            ));
        }
        PatchOp::InsertRows {
            sheet_name,
            at,
            count,
        } => {
            changed.push(ElementId::derive(
                "xlsx_insert_rows",
                &["insert_rows", sheet_name],
                &format!("at:{}:count:{}", at, count),
            ));
        }
        PatchOp::DeleteRows {
            sheet_name,
            at,
            count,
        } => {
            changed.push(ElementId::derive(
                "xlsx_delete_rows",
                &["delete_rows", sheet_name],
                &format!("at:{}:count:{}", at, count),
            ));
        }
        PatchOp::InsertCols {
            sheet_name,
            at,
            count,
        } => {
            changed.push(ElementId::derive(
                "xlsx_insert_cols",
                &["insert_cols", sheet_name],
                &format!("at:{}:count:{}", at, count),
            ));
        }
        PatchOp::DeleteCols {
            sheet_name,
            at,
            count,
        } => {
            changed.push(ElementId::derive(
                "xlsx_delete_cols",
                &["delete_cols", sheet_name],
                &format!("at:{}:count:{}", at, count),
            ));
        }
        PatchOp::SortRange {
            sheet_name,
            range,
            sort_col,
            descending,
        } => {
            let key = format!(
                "col:{}:desc:{}",
                sort_col.unwrap_or(1),
                descending.unwrap_or(false)
            );
            changed.push(ElementId::derive(
                "xlsx_sort_range",
                &["sort_range", sheet_name],
                &format!("{}:{}", range, key),
            ));
        }
        PatchOp::DocxAddParagraph { .. }
        | PatchOp::DocxAddTable { .. }
        | PatchOp::DocxSetTableCell { .. }
        | PatchOp::DocxMergeCells { .. }
        | PatchOp::DocxSplitCell { .. }
        | PatchOp::DocxAddRow { .. }
        | PatchOp::DocxAddCol { .. }
        | PatchOp::DocxSetSectionProps { .. }
        | PatchOp::DocxInsertBreak { .. }
        | PatchOp::DocxSetHeaderFooter { .. }
        | PatchOp::DocxAddNote { .. }
        | PatchOp::DocxReplyComment { .. }
        | PatchOp::DocxResolveComment { .. }
        | PatchOp::DocxAddComment { .. }
        | PatchOp::DocxSetListProps { .. }
        | PatchOp::DocxSetStyleExt { .. }
        | PatchOp::DocxSetCellProps { .. }
        | PatchOp::DocxSetParaProps { .. }
        // B5/B6 (workplan 2026-12-30): table-level props + nested tables.
        | PatchOp::DocxSetTableProps { .. }
        | PatchOp::DocxAddNestedTable { .. }
        | PatchOp::DocxAddSection { .. }
        | PatchOp::DocxDeleteStyle { .. } => {
            changed.push(ElementId::derive(
                "docx_direct",
                &["docx_direct"],
                &format!("{op:?}"),
            ));
        }
        // PPTX slide-lifecycle ops (W5) — the package writer performs the
        // actual surgery; IR marks them changed.
        PatchOp::PptxAddSlide {
            layout_ref,
            position,
            ..
        } => {
            changed.push(ElementId::derive(
                "pptx_add_slide",
                &["pptx_add_slide"],
                &format!(
                    "layout:{}:position:{}",
                    layout_ref,
                    position
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "end".to_string())
                ),
            ));
        }
        PatchOp::PptxDeleteSlide { slide_id } => {
            changed.push(ElementId::derive(
                "pptx_delete_slide",
                &["pptx_delete_slide"],
                slide_id,
            ));
        }
        PatchOp::PptxDuplicateSlide { slide_id } => {
            changed.push(ElementId::derive(
                "pptx_duplicate_slide",
                &["pptx_duplicate_slide"],
                slide_id,
            ));
        }
        PatchOp::PptxMoveSlide { slide_id, position } => {
            changed.push(ElementId::derive(
                "pptx_move_slide",
                &["pptx_move_slide", slide_id],
                &position.to_string(),
            ));
        }
        // PPTX shape/table/text ops (W5 part 2) — the package writer performs
        // the slide-DOM surgery; IR marks them changed.
        PatchOp::PptxAddShape { slide_id, kind, .. } => {
            changed.push(ElementId::derive(
                "pptx_add_shape",
                &["pptx_add_shape", kind],
                slide_id,
            ));
        }
        PatchOp::PptxDeleteShape { slide_id, shape_id } => {
            changed.push(ElementId::derive(
                "pptx_delete_shape",
                &["pptx_delete_shape", slide_id],
                shape_id,
            ));
        }
        PatchOp::PptxAddTable {
            slide_id,
            rows,
            cols,
            ..
        } => {
            changed.push(ElementId::derive(
                "pptx_add_table",
                &["pptx_add_table"],
                &format!("{}:{}:{}", slide_id, rows, cols),
            ));
        }
        PatchOp::PptxDeleteTable { slide_id, .. } => {
            changed.push(ElementId::derive(
                "pptx_delete_table",
                &["pptx_delete_table"],
                slide_id,
            ));
        }
        PatchOp::PptxAddTableRow { slide_id, .. } => {
            changed.push(ElementId::derive(
                "pptx_add_table_row",
                &["pptx_add_table_row"],
                slide_id,
            ));
        }
        PatchOp::PptxAddTableCol { slide_id, .. } => {
            changed.push(ElementId::derive(
                "pptx_add_table_col",
                &["pptx_add_table_col"],
                slide_id,
            ));
        }
        PatchOp::PptxSetTableCellProps {
            slide_id, row, col, ..
        } => {
            changed.push(ElementId::derive(
                "pptx_set_table_cell_props",
                &["pptx_set_table_cell_props"],
                &format!("{}:{}:{}", slide_id, row, col),
            ));
        }
        PatchOp::PptxAddRunText {
            slide_id, shape_id, ..
        } => {
            changed.push(ElementId::derive(
                "pptx_add_run_text",
                &["pptx_add_run_text", slide_id],
                shape_id,
            ));
        }
        PatchOp::PptxSetPictureCrop {
            slide_id, shape_id, ..
        } => {
            changed.push(ElementId::derive(
                "pptx_set_picture_crop",
                &["pptx_set_picture_crop", slide_id],
                shape_id,
            ));
        }
        // Wave C5: pptx table/paragraph property parity — the package writer
        // performs the slide-DOM surgery; IR marks them changed.
        PatchOp::PptxSetTableProps { slide_id, .. } => {
            changed.push(ElementId::derive(
                "pptx_set_table_props",
                &["pptx_set_table_props"],
                slide_id,
            ));
        }
        PatchOp::PptxSetParagraphProps {
            slide_id,
            shape_id,
            paragraph_index,
            ..
        } => {
            changed.push(ElementId::derive(
                "pptx_set_paragraph_props",
                &["pptx_set_paragraph_props", slide_id],
                &format!("{}:{}", shape_id, paragraph_index),
            ));
        }
        // Wave C7a: pptx chart creation — the package writer builds the chart
        // part + graphicFrame; IR marks the op changed (part-level marker,
        // like the W5 lifecycle ops above).
        PatchOp::PptxAddChart {
            slide_id,
            chart_type,
            ..
        } => {
            changed.push(ElementId::derive(
                "pptx_add_chart",
                &["pptx_add_chart", slide_id],
                chart_type,
            ));
        }
        // Wave C2: core-props merge edit — the OOXML package writers perform
        // the actual docProps/core.xml surgery; IR marks the op changed
        // (part-level marker, like the XmlPatch arm below).
        PatchOp::SetCoreProps { .. } => {
            changed.push(ElementId::derive(
                "set_core_props",
                &["docProps", "core.xml"],
                op,
            ));
        }
        // W8 escape hatch — the OOXML executor's package pre-pass performs the
        // actual DOM surgery; IR marks the op changed (part-level marker, like
        // the MergeCells family above).
        PatchOp::XmlPatch {
            part,
            xpath,
            action,
            ..
        } => {
            changed.push(ElementId::derive(
                "xml_patch",
                &[part.as_str(), action.as_str()],
                xpath,
            ));
        }
    }

    let fidelity = FidelityBudget::default();
    Ok(ApplyResult {
        diagnostics,
        changed_element_ids: changed,
        fidelity_budget: fidelity,
    })
}

/// Recursively search a tagged tree for the target element and replace its text.
///
/// G5 (D4): `old` validation — a non-empty `old` must equal the element's
/// current text (`alt_text`, empty when unset); a mismatch refuses with
/// `GP-E-013` instead of blindly overwriting the text.  An empty `old` is
/// the unconditional-set form (see the [`PatchOp::ReplaceText`] docs).
fn replace_text_in_tree(
    node: &mut TaggedNode,
    target_id: &ElementId,
    old: &str,
    new_text: &str,
    changed: &mut Vec<ElementId>,
) -> Result<(), Diagnostic> {
    if node.id == *target_id {
        // A.6 (R26.5): set the node's text content, never its tag. The tag is
        // structural (e.g. "run"); alt_text carries the element's text.
        let current = node.alt_text.clone().unwrap_or_default();
        if !old.is_empty() && current != old {
            return Err(replace_text_old_mismatch_diag(
                target_id.as_str(),
                old,
                &current,
            ));
        }
        node.alt_text = Some(new_text.to_string());
        changed.push(node.id.clone());
        Ok(())
    } else {
        for child in &mut node.children {
            replace_text_in_tree(child, target_id, old, new_text, changed)?;
        }
        Ok(())
    }
}

/// G5 (D4 — report 04 §4.4): the `replace_text` `old`-validation refusal
/// (`GP-E-013`).  A non-empty `old` that does not equal the target's current
/// text refuses instead of blindly overwriting the element's text (the
/// pre-G5 routes ignored `old` entirely — a typo'd `old` silently destroyed
/// the element's text).  Emitted from the gp-core IR path AND the docx/pptx
/// writer routes so the rule is consistent across formats (ODF keeps its
/// own pre-existing substring semantics and `ODF-E-021` no-match refusal).
/// The message names the element id, the expected `old` and the actual text.
pub fn replace_text_old_mismatch_diag(elem: &str, expected: &str, actual: &str) -> Diagnostic {
    Diagnostic::new(
        "GP-E-013",
        Severity::Error,
        format!(
            "replace_text: element '{}' current text does not match `old` — expected {:?}, actual {:?}; refusing a blind whole-text replacement (an empty `old` sets unconditionally)",
            elem, expected, actual
        ),
    )
}

/// Recursively search a tagged tree for the target element and delete it.
fn delete_from_tree(parent: &mut TaggedNode, target_id: &ElementId, changed: &mut Vec<ElementId>) {
    let to_remove: Vec<usize> = parent
        .children
        .iter()
        .enumerate()
        .filter_map(|(i, child)| {
            if child.id == *target_id {
                changed.push(child.id.clone());
                Some(i)
            } else {
                None
            }
        })
        .rev()
        .collect();
    for i in to_remove {
        parent.children.remove(i);
    }
    // Recurse into remaining children
    for child in &mut parent.children {
        delete_from_tree(child, target_id, changed);
    }
}

/// Recursively search a tagged tree for a run element and set its properties.
fn set_run_props_in_tree(
    node: &mut TaggedNode,
    target_id: &ElementId,
    props: &RunProperties,
    changed: &mut Vec<ElementId>,
) {
    if node.id == *target_id {
        if props.bold {
            node.alt_text = Some(format!(
                "bold:{}",
                node.alt_text.clone().unwrap_or_default()
            ));
        }
        if props.italic {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    format!("italic:{}", node.alt_text.clone().unwrap_or_default())
                } else {
                    format!("{},italic", a)
                }
            });
        }
        if let Some(ref font) = props.font_name {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    format!("font:{font}")
                } else {
                    format!("{},font:{}", a, font)
                }
            });
        }
        if let Some(pt) = props.font_size_pt {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    format!("size:{pt}")
                } else {
                    format!("{},size:{}", a, pt)
                }
            });
        }
        // G6 (D4): the four Wave-G run-prop groups, annotated in the same
        // pseudo-record style (values already validated by the caller).
        if props.strike {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    "strike".to_string()
                } else {
                    format!("{},strike", a)
                }
            });
        }
        if let Some(ref hl) = props.highlight {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    format!("highlight:{hl}")
                } else {
                    format!("{},highlight:{hl}", a)
                }
            });
        }
        if let Some(ref va) = props.vert_align {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    format!("vertAlign:{va}")
                } else {
                    format!("{},vertAlign:{va}", a)
                }
            });
        }
        if props.small_caps {
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    "smallCaps".to_string()
                } else {
                    format!("{},smallCaps", a)
                }
            });
        }
        // B1 (workplan 2026-12-30): the tri-state/value B1 fields ride the
        // same pseudo-record annotation.  Tri-state bools carry the VALUE
        // (`caps:0` — a `Some(false)` writes `w:val="0"`), value-carrying
        // fields the value itself (`underline:double`, `color:E2483A`).
        if let Some(u) = &props.underline {
            let marker = format!("underline:{u}");
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    marker
                } else {
                    format!("{a},{marker}")
                }
            });
        }
        if let Some(c) = &props.color {
            let marker = format!("color:{c}");
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    marker
                } else {
                    format!("{a},{marker}")
                }
            });
        }
        for (local, value) in [
            ("caps", &props.caps),
            ("dstrike", &props.double_strike),
            ("shadow", &props.shadow),
            ("outline", &props.outline),
            ("emboss", &props.emboss),
            ("imprint", &props.imprint),
            ("vanish", &props.vanish),
            ("webHidden", &props.web_hidden),
            ("cs", &props.complex_script),
            ("bCs", &props.cs_bold),
            ("iCs", &props.cs_italic),
            ("oMath", &props.math),
            ("noProof", &props.no_proof),
            ("rtl", &props.rtl),
            ("snapToGrid", &props.snap_to_grid),
            ("specVanish", &props.spec_vanish),
        ] {
            let Some(v) = value else { continue };
            let marker = format!("{local}:{}", if *v { "1" } else { "0" });
            node.alt_text = node.alt_text.as_ref().map(|a| {
                if a.is_empty() {
                    marker
                } else {
                    format!("{a},{marker}")
                }
            });
        }
        changed.push(node.id.clone());
    } else {
        for child in &mut node.children {
            set_run_props_in_tree(child, target_id, props, changed);
        }
    }
}

/// Recursively search a tagged tree for a cell element and set its value.
fn set_cell_value_in_tree(
    node: &mut TaggedNode,
    cell_id: &ElementId,
    value: &str,
    changed: &mut Vec<ElementId>,
) {
    if node.id == *cell_id {
        // A.6 (R26.5): set the cell's text content, not its structural tag.
        node.alt_text = Some(value.to_string());
        changed.push(node.id.clone());
    } else {
        for child in &mut node.children {
            set_cell_value_in_tree(child, cell_id, value, changed);
        }
    }
}

/// Recursively search a tagged tree for a cell element and set its rich text runs.
fn set_cell_rich_text_in_tree(
    node: &mut TaggedNode,
    cell_id: &ElementId,
    runs: &[crate::ir::CellRun],
    changed: &mut Vec<ElementId>,
) {
    if node.id == *cell_id {
        // Store the concatenated run text as the cell's text content; run-level
        // formatting lives on the runs themselves, not a fabricated counter.
        let joined: String = runs.iter().map(|r| r.text.as_str()).collect();
        node.alt_text = Some(joined);
        changed.push(node.id.clone());
    } else {
        for child in &mut node.children {
            set_cell_rich_text_in_tree(child, cell_id, runs, changed);
        }
    }
}

/// Check if a patch operation is known.
///
/// Returns `Ok(())` for all recognized ops in the `PatchOp` enum.
pub fn validate_op(_op: &PatchOp) -> Result<(), Vec<Diagnostic>> {
    Ok(())
}

/// Serialize a patch operation to JSON.
pub fn op_to_json(op: &PatchOp) -> serde_json::Result<String> {
    serde_json::to_string(op)
}

/// Deserialize a patch operation from JSON bytes.
pub fn op_from_json(data: &[u8]) -> serde_json::Result<PatchOp> {
    serde_json::from_slice(data)
}

/// Find a node in the tagged tree by ID (immutable borrow).
#[expect(dead_code)]
fn find_node<'a>(node: &'a TaggedNode, target_id: &ElementId) -> Option<&'a TaggedNode> {
    if &node.id == target_id {
        Some(node)
    } else {
        for child in &node.children {
            if let Some(found) = find_node(child, target_id) {
                return Some(found);
            }
        }
        None
    }
}

/// Find the parent of a node by target ID (immutable borrow).
#[expect(dead_code)]
fn find_parent<'a>(node: &'a TaggedNode, target_id: &ElementId) -> Option<&'a TaggedNode> {
    for child in &node.children {
        if &child.id == target_id {
            return Some(node);
        }
        if let Some(found) = find_parent(child, target_id) {
            return Some(found);
        }
    }
    None
}

/// Find a node in the tagged tree by ID (mutable borrow).
fn find_node_mut<'a>(
    node: &'a mut TaggedNode,
    target_id: &ElementId,
) -> Option<&'a mut TaggedNode> {
    if &node.id == target_id {
        Some(node)
    } else {
        for child in &mut node.children {
            if let Some(found) = find_node_mut(child, target_id) {
                return Some(found);
            }
        }
        None
    }
}

/// Find the parent of a node by target ID (mutable borrow).
fn find_parent_mut<'a>(
    node: &'a mut TaggedNode,
    target_id: &ElementId,
) -> Option<&'a mut TaggedNode> {
    for child in &mut node.children {
        if &child.id == target_id {
            return Some(node);
        }
    }
    for child in &mut node.children {
        if let Some(found) = find_parent_mut(child, target_id) {
            return Some(found);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_sample_doc() -> IRDocument {
        let para_id = ElementId::content_anchored("paragraph", &["section:0"], "hello");
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");

        IRDocument {
            ir_version: "1.0.0".to_string(),
            root: TaggedNode {
                id: ElementId::content_anchored("document", &["document"], "root"),
                tag: "document".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![TaggedNode {
                    id: para_id.clone(),
                    tag: "paragraph".to_string(),
                    alt_text: None,
                    bbox: None,
                    children: vec![TaggedNode {
                        id: run_id.clone(),
                        tag: "hello".to_string(),
                        alt_text: None,
                        bbox: None,
                        children: Vec::new(),
                    }],
                }],
            },
            resolved_styles: None,
        }
    }

    // ------------------------------------------------------------------
    // JSON round-trip tests
    // ------------------------------------------------------------------

    #[test]
    fn json_roundtrip_insert() {
        let anchor = ElementId::content_anchored("paragraph", &["section:0"], "anchor");
        let op = PatchOp::Insert {
            anchor: anchor.clone(),
            kind: "paragraph".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_replace_text() {
        let elem = ElementId::content_anchored("run", &["section:0"], "elem");
        let op = PatchOp::ReplaceText {
            elem: elem.clone(),
            old: "old".to_string(),
            new: "new".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_delete() {
        let elem = ElementId::content_anchored("paragraph", &["section:0"], "elem");
        let op = PatchOp::Delete { elem: elem.clone() };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_set_run_props() {
        let elem = ElementId::content_anchored("run", &["section:0"], "elem");
        let props = RunProperties {
            bold: true,
            italic: false,
            font_name: Some("Arial".to_string()),
            font_size_pt: Some(14.0),
            strike: true,
            highlight: Some("yellow".to_string()),
            vert_align: Some("superscript".to_string()),
            small_caps: true,
            ..Default::default()
        };
        let op = PatchOp::SetRunProps {
            elem: elem.clone(),
            props: props.clone(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetRunProps {
            elem: back_elem,
            props: back_props,
        } = back
        {
            assert_eq!(elem, back_elem);
            assert_eq!(props, back_props);
        } else {
            panic!("expected SetRunProps");
        }
    }

    #[test]
    fn json_roundtrip_set_cell_value() {
        let cell = ElementId::content_anchored("cell", &["sheet:0", "row:0", "cell:0"], "cell");
        let op = PatchOp::SetCellValue {
            cell: cell.clone(),
            value: "42".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_track_insert() {
        let anchor = ElementId::content_anchored("run", &["section:0"], "anchor");
        let op = PatchOp::TrackInsert {
            anchor: anchor.clone(),
            kind: "paragraph".to_string(),
            author: "alice".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_track_delete() {
        let elem = ElementId::content_anchored("paragraph", &["section:0"], "elem");
        let op = PatchOp::TrackDelete {
            elem: elem.clone(),
            author: "bob".to_string(),
            timestamp: "2025-01-01T00:00:00Z".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_set_shape_props() {
        let op = PatchOp::SetShapeProps {
            slide_id: "slide1".to_string(),
            shape_id: "shape3".to_string(),
            x_pt: Some(100.5),
            y_pt: Some(200.0),
            width_pt: Some(300.0),
            height_pt: Some(150.0),
            rotation: Some(45.0),
            fill_color: Some("#FF0000".to_string()),
            line_color: Some("#000000".to_string()),
            line_width_pt: Some(1.5),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetShapeProps {
            slide_id: bs,
            shape_id: bsh,
            x_pt: bx,
            y_pt: by,
            width_pt: bw,
            height_pt: bh,
            rotation: br,
            fill_color: bf,
            line_color: bl,
            line_width_pt: blw,
        } = back
        {
            assert_eq!(bs, "slide1");
            assert_eq!(bsh, "shape3");
            assert_eq!(bx, Some(100.5));
            assert_eq!(by, Some(200.0));
            assert_eq!(bw, Some(300.0));
            assert_eq!(bh, Some(150.0));
            assert_eq!(br, Some(45.0));
            assert_eq!(bf, Some("#FF0000".to_string()));
            assert_eq!(bl, Some("#000000".to_string()));
            assert_eq!(blw, Some(1.5));
        } else {
            panic!("expected SetShapeProps");
        }
    }

    #[test]
    fn json_roundtrip_insert_picture() {
        let op = PatchOp::InsertPicture {
            slide_id: "slide1".to_string(),
            data: vec![0x89, 0x50, 0x4E, 0x47],
            mime_type: "image/png".to_string(),
            alt_text: Some("A chart image".to_string()),
            x_pt: Some(50.0),
            y_pt: Some(50.0),
            width_pt: Some(400.0),
            height_pt: Some(300.0),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::InsertPicture {
            slide_id: bs,
            data: bd,
            mime_type: bm,
            alt_text: ba,
            x_pt: bx,
            y_pt: by,
            width_pt: bw,
            height_pt: bh,
        } = back
        {
            assert_eq!(bs, "slide1");
            assert_eq!(bd, vec![0x89, 0x50, 0x4E, 0x47]);
            assert_eq!(bm, "image/png");
            assert_eq!(ba, Some("A chart image".to_string()));
            assert_eq!(bx, Some(50.0));
            assert_eq!(by, Some(50.0));
            assert_eq!(bw, Some(400.0));
            assert_eq!(bh, Some(300.0));
        } else {
            panic!("expected InsertPicture");
        }
    }

    #[test]
    fn json_roundtrip_set_slide_text() {
        let op = PatchOp::SetSlideText {
            slide_id: "slide2".to_string(),
            shape_id: "title".to_string(),
            text: "New Title Text".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetSlideText {
            slide_id: bs,
            shape_id: bsh,
            text: bt,
        } = back
        {
            assert_eq!(bs, "slide2");
            assert_eq!(bsh, "title");
            assert_eq!(bt, "New Title Text");
        } else {
            panic!("expected SetSlideText");
        }
    }

    #[test]
    fn json_roundtrip_set_table_cell_text() {
        let op = PatchOp::SetTableCellText {
            slide_id: "slide1".to_string(),
            table_row: 0,
            table_col: 1,
            text: "Cell Value".to_string(),
            bold: Some(true),
            italic: Some(false),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetTableCellText {
            slide_id: bs,
            table_row: br,
            table_col: bc,
            text: bt,
            bold: bb,
            italic: bi,
        } = back
        {
            assert_eq!(bs, "slide1");
            assert_eq!(br, 0);
            assert_eq!(bc, 1);
            assert_eq!(bt, "Cell Value");
            assert_eq!(bb, Some(true));
            assert_eq!(bi, Some(false));
        } else {
            panic!("expected SetTableCellText");
        }
    }

    #[test]
    fn json_roundtrip_set_slide_notes() {
        let op = PatchOp::SetSlideNotes {
            slide_id: "slide3".to_string(),
            notes: "Speaker notes here".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetSlideNotes {
            slide_id: bs,
            notes: bn,
        } = back
        {
            assert_eq!(bs, "slide3");
            assert_eq!(bn, "Speaker notes here");
        } else {
            panic!("expected SetSlideNotes");
        }
    }

    #[test]
    fn json_roundtrip_set_style() {
        let op = PatchOp::SetStyle {
            style_id: "CustomStyle1".to_string(),
            name: "My Custom Style".to_string(),
            style_type: "paragraph".to_string(),
            based_on: Some("Normal".to_string()),
            bold: Some(true),
            italic: Some(false),
            font_name: Some("Calibri".to_string()),
            font_size_pt: Some(12.5),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetStyle {
            style_id: bs,
            name: bn,
            style_type: bst,
            based_on: bbo,
            bold: bb,
            italic: bi,
            font_name: bfn,
            font_size_pt: bfsp,
        } = back
        {
            assert_eq!(bs, "CustomStyle1");
            assert_eq!(bn, "My Custom Style");
            assert_eq!(bst, "paragraph");
            assert_eq!(bbo, Some("Normal".to_string()));
            assert_eq!(bb, Some(true));
            assert_eq!(bi, Some(false));
            assert_eq!(bfn, Some("Calibri".to_string()));
            assert_eq!(bfsp, Some(12.5));
        } else {
            panic!("expected SetStyle");
        }
    }

    #[test]
    fn json_roundtrip_set_style_minimal() {
        let op = PatchOp::SetStyle {
            style_id: "S1".to_string(),
            name: "S1".to_string(),
            style_type: "character".to_string(),
            based_on: None,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_assign_style() {
        let elem = ElementId::content_anchored("paragraph", &["section:0"], "para1");
        let op = PatchOp::AssignStyle {
            elem: elem.clone(),
            style_id: "CustomStyle1".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::AssignStyle {
            elem: be,
            style_id: bs,
        } = back
        {
            assert_eq!(elem, be);
            assert_eq!(bs, "CustomStyle1");
        } else {
            panic!("expected AssignStyle");
        }
    }

    #[test]
    fn json_roundtrip_add_hyperlink() {
        let elem = ElementId::content_anchored("run", &["section:0", "paragraph:0"], "run1");
        let op = PatchOp::AddHyperlink {
            target: "https://example.com".to_string(),
            elem: elem.clone(),
            tooltip: Some("Visit Example".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::AddHyperlink {
            target: bt,
            elem: be,
            tooltip: btt,
        } = back
        {
            assert_eq!(bt, "https://example.com");
            assert_eq!(elem, be);
            assert_eq!(btt, Some("Visit Example".to_string()));
        } else {
            panic!("expected AddHyperlink");
        }
    }

    #[test]
    fn json_roundtrip_add_hyperlink_no_tooltip() {
        let elem = ElementId::content_anchored("paragraph", &["s:0"], "p1");
        let op = PatchOp::AddHyperlink {
            target: "#InternalAnchor".to_string(),
            elem: elem.clone(),
            tooltip: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    // ------------------------------------------------------------------
    // XLSX structural PatchOp roundtrip tests
    // ------------------------------------------------------------------

    #[test]
    fn json_roundtrip_set_cell_style() {
        let op = PatchOp::SetCellStyle {
            cell_ref: "A1".to_string(),
            font_color: Some("#E2483A".to_string()),
            fill_color: Some("#F4F1EA".to_string()),
            bold: Some(true),
            italic: Some(false),
            number_format: Some("0.00".to_string()),
            border: Some("thin".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetCellStyle {
            cell_ref: bcr,
            font_color: bfc,
            fill_color: bflc,
            bold: bb,
            italic: bi,
            number_format: bnf,
            border: bbdr,
        } = back
        {
            assert_eq!(bcr, "A1");
            assert_eq!(bfc, Some("#E2483A".to_string()));
            assert_eq!(bflc, Some("#F4F1EA".to_string()));
            assert_eq!(bb, Some(true));
            assert_eq!(bi, Some(false));
            assert_eq!(bnf, Some("0.00".to_string()));
            assert_eq!(bbdr, Some("thin".to_string()));
        } else {
            panic!("expected SetCellStyle");
        }
    }

    #[test]
    fn json_roundtrip_set_cell_style_minimal() {
        let op = PatchOp::SetCellStyle {
            cell_ref: "B2".to_string(),
            font_color: None,
            fill_color: None,
            bold: None,
            italic: None,
            number_format: None,
            border: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_set_freeze_pane() {
        let op = PatchOp::SetFreezePane {
            sheet_name: "Sheet1".to_string(),
            row: 2,
            col: 1,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetFreezePane {
            sheet_name: bsn,
            row: br,
            col: bc,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(br, 2);
            assert_eq!(bc, 1);
        } else {
            panic!("expected SetFreezePane");
        }
    }

    #[test]
    fn json_roundtrip_set_rowcol_dim_col() {
        let op = PatchOp::SetRowColDim {
            sheet_name: "Sheet1".to_string(),
            col_index: Some(0),
            width: Some(15.0),
            row_index: None,
            height: None,
            hidden: None,
            outline_level: None,
            collapsed: None,
            index_basis: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetRowColDim {
            sheet_name: bsn,
            col_index: bci,
            width: bw,
            row_index: bri,
            height: bh,
            hidden: bhd,
            outline_level: bol,
            collapsed: bco,
            index_basis: bib,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(bci, Some(0));
            assert_eq!(bw, Some(15.0));
            assert_eq!(bri, None);
            assert_eq!(bh, None);
            assert_eq!(bhd, None);
            assert_eq!(bol, None);
            assert_eq!(bco, None);
            assert_eq!(bib, None);
        } else {
            panic!("expected SetRowColDim");
        }
    }

    #[test]
    fn json_roundtrip_set_rowcol_dim_row() {
        let op = PatchOp::SetRowColDim {
            sheet_name: "Sheet1".to_string(),
            col_index: None,
            width: None,
            row_index: Some(0),
            height: Some(30.0),
            hidden: Some(true),
            outline_level: None,
            collapsed: None,
            index_basis: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    /// C6 (audit G15): the new outline_level/collapsed/index_basis fields
    /// round-trip, and an ops-JSON payload that OMITS them (the pre-C6 wire
    /// shape) still deserializes — the fields are additive/serde-defaulted.
    #[test]
    fn json_roundtrip_set_rowcol_dim_c6_fields() {
        let op = PatchOp::SetRowColDim {
            sheet_name: "Sheet1".to_string(),
            col_index: Some(2),
            width: Some(20.0),
            row_index: Some(1),
            height: None,
            hidden: None,
            outline_level: Some(1),
            collapsed: Some(true),
            index_basis: Some("one".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        assert!(json.contains(r#""outline_level":1"#), "{json}");
        assert!(json.contains(r#""collapsed":true"#), "{json}");
        assert!(json.contains(r#""index_basis":"one""#), "{json}");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);

        // Pre-C6 wire shape: no new fields — deserializes with None defaults.
        let legacy =
            br#"{"op":"set_row_col_dim","sheet_name":"Sheet1","col_index":2,"width":20.0}"#;
        let back: PatchOp = op_from_json(legacy).expect("deserialize legacy shape");
        if let PatchOp::SetRowColDim {
            outline_level,
            collapsed,
            index_basis,
            ..
        } = back
        {
            assert_eq!(outline_level, None);
            assert_eq!(collapsed, None);
            assert_eq!(index_basis, None);
        } else {
            panic!("expected SetRowColDim");
        }
    }

    #[test]
    fn json_roundtrip_set_auto_filter() {
        let op = PatchOp::SetAutoFilter {
            sheet_name: "Sheet1".to_string(),
            range: Some("A1:C10".to_string()),
            filter_columns: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetAutoFilter {
            sheet_name: bsn,
            range: br,
            filter_columns: bfc,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(br, Some("A1:C10".to_string()));
            assert_eq!(bfc, None);
        } else {
            panic!("expected SetAutoFilter");
        }
        // Additive-wire check: a legacy two-field payload (no filter_columns
        // key at all) still deserializes — filter_columns defaults to None.
        let legacy: PatchOp =
            op_from_json(br#"{"op":"set_auto_filter","sheet_name":"S","range":"A1"}"#)
                .expect("legacy payload deserializes");
        if let PatchOp::SetAutoFilter { filter_columns, .. } = legacy {
            assert_eq!(filter_columns, None);
        } else {
            panic!("expected SetAutoFilter");
        }
    }

    #[test]
    fn json_roundtrip_set_auto_filter_with_criteria() {
        let op = PatchOp::SetAutoFilter {
            sheet_name: "Sheet1".to_string(),
            range: Some("A1:C10".to_string()),
            filter_columns: Some(vec![
                AutoFilterColumnSpec {
                    col_id: 0,
                    values: Some(vec!["keep".to_string(), "drop".to_string()]),
                    custom_filters: None,
                    custom_filters_and: None,
                    top10: None,
                },
                AutoFilterColumnSpec {
                    col_id: 2,
                    values: Some(vec!["x & y".to_string()]),
                    custom_filters: None,
                    custom_filters_and: None,
                    top10: None,
                },
            ]),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetAutoFilter {
            filter_columns: Some(bfc),
            ..
        } = back
        {
            assert_eq!(bfc.len(), 2);
            assert_eq!(bfc[0].col_id, 0);
            assert_eq!(
                bfc[0].values,
                Some(vec!["keep".to_string(), "drop".to_string()])
            );
            assert_eq!(bfc[1].col_id, 2);
            assert_eq!(bfc[1].values, Some(vec!["x & y".to_string()]));
        } else {
            panic!("expected SetAutoFilter with filter_columns");
        }
        // The wire shape is the openpyxl-style object list.
        assert!(json.contains(r#""filter_columns""#), "{json}");
        assert!(json.contains(r#""col_id":0"#), "{json}");
    }

    /// G4 (Wave G): the customFilters/top10 operands round-trip through the
    /// wire, and a spec may omit `values` entirely (the criterion kind is
    /// whichever operand is supplied — exactly one, enforced by the writer).
    #[test]
    fn json_roundtrip_set_auto_filter_g4_operands() {
        let op = PatchOp::SetAutoFilter {
            sheet_name: "Sheet1".to_string(),
            range: Some("A1:C10".to_string()),
            filter_columns: Some(vec![
                AutoFilterColumnSpec {
                    col_id: 1,
                    values: None,
                    custom_filters: Some(vec![
                        AutoFilterCustomFilterSpec {
                            operator: Some("greaterThan".to_string()),
                            val: "5".to_string(),
                        },
                        AutoFilterCustomFilterSpec {
                            operator: None,
                            val: "25".to_string(),
                        },
                    ]),
                    custom_filters_and: Some(true),
                    top10: None,
                },
                AutoFilterColumnSpec {
                    col_id: 2,
                    values: None,
                    custom_filters: None,
                    custom_filters_and: None,
                    top10: Some(AutoFilterTop10Spec {
                        top: Some(true),
                        percent: Some(false),
                        val: 2.0,
                        filter_val: Some(15.5),
                    }),
                },
            ]),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetAutoFilter {
            filter_columns: Some(bfc),
            ..
        } = back
        {
            assert_eq!(bfc.len(), 2);
            let cf = bfc[0]
                .custom_filters
                .as_ref()
                .expect("custom_filters round-trip");
            assert_eq!(cf.len(), 2);
            assert_eq!(cf[0].operator.as_deref(), Some("greaterThan"));
            assert_eq!(cf[0].val, "5");
            assert_eq!(cf[1].operator, None);
            assert_eq!(cf[1].val, "25");
            assert_eq!(bfc[0].custom_filters_and, Some(true));
            assert_eq!(bfc[0].values, None);
            let t10 = bfc[1].top10.as_ref().expect("top10 round-trip");
            assert_eq!(t10.top, Some(true));
            assert_eq!(t10.percent, Some(false));
            assert_eq!(t10.val, 2.0);
            assert_eq!(t10.filter_val, Some(15.5));
        } else {
            panic!("expected SetAutoFilter with filter_columns");
        }
        // Additive-wire check: a legacy values-only spec (no G4 keys at all)
        // still deserializes — the new fields default to None.
        let legacy: PatchOp = op_from_json(
            br#"{"op":"set_auto_filter","sheet_name":"S","range":"A1","filter_columns":[{"col_id":0,"values":["a"]}]}"#,
        )
        .expect("legacy values-only payload deserializes");
        if let PatchOp::SetAutoFilter {
            filter_columns: Some(cols),
            ..
        } = legacy
        {
            assert_eq!(cols.len(), 1);
            assert_eq!(cols[0].values.as_deref(), Some(&["a".to_string()][..]));
            assert!(cols[0].custom_filters.is_none());
            assert!(cols[0].custom_filters_and.is_none());
            assert!(cols[0].top10.is_none());
        } else {
            panic!("expected SetAutoFilter");
        }
        // A top10-only spec (no `values` key) deserializes — `val` is the
        // one required field (ECMA CT_Top10 @val).
        let t10_only: PatchOp = op_from_json(
            br#"{"op":"set_auto_filter","sheet_name":"S","range":"A1","filter_columns":[{"col_id":0,"top10":{"val":10}}]}"#,
        )
        .expect("top10-only payload deserializes");
        if let PatchOp::SetAutoFilter {
            filter_columns: Some(cols),
            ..
        } = t10_only
        {
            let t = cols[0].top10.as_ref().expect("top10");
            assert_eq!(t.val, 10.0);
            assert_eq!(t.top, None);
            assert_eq!(t.percent, None);
            assert_eq!(t.filter_val, None);
        } else {
            panic!("expected SetAutoFilter");
        }
    }

    #[test]
    fn json_roundtrip_set_conditional_format() {
        let op = PatchOp::SetConditionalFormat {
            sheet_name: "Sheet1".to_string(),
            sqref: "A1:A10".to_string(),
            cf_type: "cellIs".to_string(),
            formula: Some("100".to_string()),
            priority: Some(1),
            rank: None,
            bottom: None,
            operator: None,
            text: None,
            color: None,
            min_type: None,
            min_value: None,
            mid_type: None,
            mid_value: None,
            max_type: None,
            max_value: None,
            icon_set: None,
            reverse: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetConditionalFormat {
            sheet_name: bsn,
            sqref: bsq,
            cf_type: bct,
            formula: bformula,
            priority: bp,
            rank: brank,
            bottom: bbottom,
            operator: bop,
            text: btext,
            color: bcolor,
            min_type: bmin_t,
            min_value: bmin_v,
            mid_type: bmid_t,
            mid_value: bmid_v,
            max_type: bmax_t,
            max_value: bmax_v,
            icon_set: bicons,
            reverse: brev,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(bsq, "A1:A10");
            assert_eq!(bct, "cellIs");
            assert_eq!(bformula, Some("100".to_string()));
            assert_eq!(bp, Some(1));
            assert_eq!(brank, None);
            assert_eq!(bbottom, None);
            assert_eq!(bop, None);
            assert_eq!(btext, None);
            assert_eq!(bcolor, None);
            assert_eq!(bmin_t, None);
            assert_eq!(bmin_v, None);
            assert_eq!(bmid_t, None);
            assert_eq!(bmid_v, None);
            assert_eq!(bmax_t, None);
            assert_eq!(bmax_v, None);
            assert_eq!(bicons, None);
            assert_eq!(brev, None);
        } else {
            panic!("expected SetConditionalFormat");
        }
    }

    #[test]
    fn old_shape_set_conditional_format_deserializes() {
        // W4 additive-schema rule: pre-W4 JSON (no extended fields) must still
        // deserialize, with every new field defaulting to None.
        let json = r#"{"op":"set_conditional_format","sheet_name":"Data","sqref":"A1","cf_type":"cellIs","formula":"100"}"#;
        let op: PatchOp = serde_json::from_str(json).expect("old-shape JSON must deserialize");
        if let PatchOp::SetConditionalFormat {
            sheet_name,
            sqref,
            cf_type,
            formula,
            priority,
            rank,
            bottom,
            operator,
            text,
            color,
            min_type,
            min_value,
            mid_type,
            mid_value,
            max_type,
            max_value,
            icon_set,
            reverse,
        } = op
        {
            assert_eq!(sheet_name, "Data");
            assert_eq!(sqref, "A1");
            assert_eq!(cf_type, "cellIs");
            assert_eq!(formula, Some("100".to_string()));
            assert_eq!(priority, None);
            assert_eq!(rank, None);
            assert_eq!(bottom, None);
            assert_eq!(operator, None);
            assert_eq!(text, None);
            assert_eq!(color, None);
            assert_eq!(min_type, None);
            assert_eq!(min_value, None);
            assert_eq!(mid_type, None);
            assert_eq!(mid_value, None);
            assert_eq!(max_type, None);
            assert_eq!(max_value, None);
            assert_eq!(icon_set, None);
            assert_eq!(reverse, None);
        } else {
            panic!("expected SetConditionalFormat");
        }
    }

    #[test]
    fn json_roundtrip_set_sheet_protection() {
        let op = PatchOp::SetSheetProtection {
            sheet_name: "Sheet1".to_string(),
            password: Some("pass123".to_string()),
            protect_sheet: Some(true),
            protect_content: Some(true),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetSheetProtection {
            sheet_name: bsn,
            password: bp,
            protect_sheet: bps,
            protect_content: bpc,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(bp, Some("pass123".to_string()));
            assert_eq!(bps, Some(true));
            assert_eq!(bpc, Some(true));
        } else {
            panic!("expected SetSheetProtection");
        }
    }

    #[test]
    fn json_roundtrip_set_page_setup() {
        let op = PatchOp::SetPageSetup {
            sheet_name: "Sheet1".to_string(),
            orientation: Some("landscape".to_string()),
            paper_size: Some(9),
            margin_top: Some(1.0),
            margin_bottom: Some(1.0),
            margin_left: Some(0.75),
            margin_right: Some(0.75),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetPageSetup {
            sheet_name: bsn,
            orientation: bo,
            paper_size: bps,
            margin_top: bmt,
            margin_bottom: bmb,
            margin_left: bml,
            margin_right: bmr,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(bo, Some("landscape".to_string()));
            assert_eq!(bps, Some(9));
            assert_eq!(bmt, Some(1.0));
            assert_eq!(bmb, Some(1.0));
            assert_eq!(bml, Some(0.75));
            assert_eq!(bmr, Some(0.75));
        } else {
            panic!("expected SetPageSetup");
        }
    }

    #[test]
    fn json_roundtrip_set_cell_hyperlink() {
        let op = PatchOp::SetCellHyperlink {
            cell_ref: "A1".to_string(),
            target_url: "https://example.com".to_string(),
            tooltip: Some("Go to Example".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetCellHyperlink {
            cell_ref: bcr,
            target_url: btu,
            tooltip: btt,
        } = back
        {
            assert_eq!(bcr, "A1");
            assert_eq!(btu, "https://example.com");
            assert_eq!(btt, Some("Go to Example".to_string()));
        } else {
            panic!("expected SetCellHyperlink");
        }
    }

    #[test]
    fn json_roundtrip_set_defined_name() {
        let op = PatchOp::SetDefinedName {
            name: "TaxRate".to_string(),
            formula: "=Sheet1!$B$10".to_string(),
            sheet_id: Some("1".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetDefinedName {
            name: bn,
            formula: bformula,
            sheet_id: bsi,
        } = back
        {
            assert_eq!(bn, "TaxRate");
            assert_eq!(bformula, "=Sheet1!$B$10");
            assert_eq!(bsi, Some("1".to_string()));
        } else {
            panic!("expected SetDefinedName");
        }
    }

    #[test]
    fn json_roundtrip_set_data_validation() {
        let op = PatchOp::SetDataValidation {
            cell_ref: "A1".to_string(),
            validation_type: "list".to_string(),
            formula1: Some("=Sheet2!$A$1:$A$10".to_string()),
            formula2: None,
            operator: None,
            allow_blank: Some(true),
            prompt: None,
            prompt_title: None,
            error: None,
            error_title: None,
            show_input_message: None,
            show_error_message: None,
            error_style: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetDataValidation {
            cell_ref: bcr,
            validation_type: bvt,
            formula1: bf1,
            formula2: bf2,
            operator: bo,
            allow_blank: bab,
            prompt: bprompt,
            prompt_title: bpt,
            error: berr,
            error_title: bet,
            show_input_message: bsim,
            show_error_message: bsem,
            error_style: bes,
        } = back
        {
            assert_eq!(bcr, "A1");
            assert_eq!(bvt, "list");
            assert_eq!(bf1, Some("=Sheet2!$A$1:$A$10".to_string()));
            assert_eq!(bf2, None);
            assert_eq!(bo, None);
            assert_eq!(bab, Some(true));
            assert_eq!(bprompt, None);
            assert_eq!(bpt, None);
            assert_eq!(berr, None);
            assert_eq!(bet, None);
            assert_eq!(bsim, None);
            assert_eq!(bsem, None);
            assert_eq!(bes, None);
        } else {
            panic!("expected SetDataValidation");
        }
    }

    #[test]
    fn old_shape_set_data_validation_deserializes() {
        // W4 additive-schema rule: pre-W4 JSON (no prompt/error fields) must
        // still deserialize, with every new field defaulting to None.
        let json = r#"{"op":"set_data_validation","cell_ref":"B2","validation_type":"whole"}"#;
        let op: PatchOp = serde_json::from_str(json).expect("old-shape JSON must deserialize");
        if let PatchOp::SetDataValidation {
            cell_ref,
            validation_type,
            formula1,
            formula2,
            operator,
            allow_blank,
            prompt,
            prompt_title,
            error,
            error_title,
            show_input_message,
            show_error_message,
            error_style,
        } = op
        {
            assert_eq!(cell_ref, "B2");
            assert_eq!(validation_type, "whole");
            assert_eq!(formula1, None);
            assert_eq!(formula2, None);
            assert_eq!(operator, None);
            assert_eq!(allow_blank, None);
            assert_eq!(prompt, None);
            assert_eq!(prompt_title, None);
            assert_eq!(error, None);
            assert_eq!(error_title, None);
            assert_eq!(show_input_message, None);
            assert_eq!(show_error_message, None);
            assert_eq!(error_style, None);
        } else {
            panic!("expected SetDataValidation");
        }
    }

    #[test]
    fn json_roundtrip_add_table() {
        let op = PatchOp::AddTable {
            sheet_name: "Sheet1".to_string(),
            range: "A1:C10".to_string(),
            table_name: "Table1".to_string(),
            display_name: Some("Sales Table".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::AddTable {
            sheet_name: bsn,
            range: br,
            table_name: btn,
            display_name: bdn,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(br, "A1:C10");
            assert_eq!(btn, "Table1");
            assert_eq!(bdn, Some("Sales Table".to_string()));
        } else {
            panic!("expected AddTable");
        }
    }

    #[test]
    fn json_roundtrip_remove_table() {
        let op = PatchOp::RemoveTable {
            sheet_name: "Sheet1".to_string(),
            table_name: "Table1".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::RemoveTable {
            sheet_name: bsn,
            table_name: btn,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(btn, "Table1");
        } else {
            panic!("expected RemoveTable");
        }
    }

    // ------------------------------------------------------------------
    // W4 XLSX sheet/comment/formula op roundtrip tests
    // ------------------------------------------------------------------

    #[test]
    fn json_roundtrip_add_sheet() {
        let op = PatchOp::AddSheet {
            sheet_name: "Sheet2".to_string(),
            position: Some(1),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_add_sheet_no_position() {
        let op = PatchOp::AddSheet {
            sheet_name: "Sheet2".to_string(),
            position: None,
        };
        let json = op_to_json(&op).expect("serialize");
        // position is skipped when None (additive-schema rule)
        assert!(
            !json.contains("position"),
            "None position must be skipped: {}",
            json
        );
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_delete_sheet() {
        let op = PatchOp::DeleteSheet {
            sheet_name: "Data".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        assert_eq!(json, r#"{"op":"delete_sheet","sheet_name":"Data"}"#);
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_rename_sheet() {
        let op = PatchOp::RenameSheet {
            sheet_name: "Data".to_string(),
            new_name: "Proof".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::RenameSheet {
            sheet_name,
            new_name,
        } = back
        {
            assert_eq!(sheet_name, "Data");
            assert_eq!(new_name, "Proof");
        } else {
            panic!("expected RenameSheet");
        }
    }

    #[test]
    fn json_roundtrip_reorder_sheet() {
        let op = PatchOp::ReorderSheet {
            sheet_name: "Sheet2".to_string(),
            position: 0,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_copy_sheet() {
        let op = PatchOp::CopySheet {
            sheet_name: "Data".to_string(),
            new_name: "Data copy".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::CopySheet {
            sheet_name,
            new_name,
        } = back
        {
            assert_eq!(sheet_name, "Data");
            assert_eq!(new_name, "Data copy");
        } else {
            panic!("expected CopySheet");
        }
    }

    #[test]
    fn json_roundtrip_set_workbook_protection() {
        let op = PatchOp::SetWorkbookProtection {
            password: Some("secret".to_string()),
            protect_structure: Some(true),
            protect_windows: None,
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetWorkbookProtection {
            password,
            protect_structure,
            protect_windows,
        } = back
        {
            assert_eq!(password, Some("secret".to_string()));
            assert_eq!(protect_structure, Some(true));
            assert_eq!(protect_windows, None);
        } else {
            panic!("expected SetWorkbookProtection");
        }
    }

    #[test]
    fn json_roundtrip_set_cell_comment() {
        let op = PatchOp::SetCellComment {
            sheet_name: "Data".to_string(),
            cell_ref: "A1".to_string(),
            text: "check this".to_string(),
            author: Some("orei".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_write_formula() {
        let op = PatchOp::WriteFormula {
            cell_ref: "C1".to_string(),
            formula: "=SUM(A1:A2)".to_string(),
        };
        let json = op_to_json(&op).expect("serialize");
        assert_eq!(
            json,
            r#"{"op":"write_formula","cell_ref":"C1","formula":"=SUM(A1:A2)"}"#
        );
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    // ------------------------------------------------------------------
    // Apply-on-IR tests
    // ------------------------------------------------------------------

    #[test]
    fn apply_replace_text_in_tree() {
        let mut ir = make_sample_doc();
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        // G5 (D4): the sample IR node carries no text (alt_text None = empty
        // current text), so a non-empty `old` would refuse — this probe pins
        // the documented unconditional-set form (`old: ""`).  The
        // match/mismatch half is pinned by
        // `apply_replace_text_old_validation` below.
        let op = PatchOp::ReplaceText {
            elem: run_id.clone(),
            old: String::new(),
            new: "world".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], run_id);
        // The text lands in alt_text; the structural tag is untouched.
        let hit = &ir.root.children[0].children[0];
        assert_eq!(hit.alt_text.as_deref(), Some("world"));
    }

    /// G5 (D4 — report 04 §4.4): the IR-path `old` validation — a non-empty
    /// `old` that does not equal the node's current text (alt_text) refuses
    /// GP-E-013 and mutates nothing; a matching `old` applies; an empty `old`
    /// sets unconditionally.
    #[test]
    fn apply_replace_text_old_validation() {
        let make_ir = || {
            let mut ir = make_sample_doc();
            ir.root.children[0].children[0].alt_text = Some("hello".to_string());
            ir
        };
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");

        // Mismatch refuses — and mutates nothing.
        let mut ir = make_ir();
        let op = PatchOp::ReplaceText {
            elem: run_id.clone(),
            old: "helo".to_string(), // typo — the D4 destruction class
            new: "world".to_string(),
        };
        let err = apply_op(&mut ir, &op).expect_err("a mismatched old must refuse");
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].code, "GP-E-013");
        assert!(
            err[0].message.contains(run_id.as_str()),
            "{}",
            err[0].message
        );
        assert!(err[0].message.contains("helo"), "{}", err[0].message);
        assert!(err[0].message.contains("hello"), "{}", err[0].message);
        assert_eq!(
            ir.root.children[0].children[0].alt_text.as_deref(),
            Some("hello"),
            "a refused replace must not mutate the element"
        );

        // Matching old applies.
        let mut ir = make_ir();
        let op = PatchOp::ReplaceText {
            elem: run_id.clone(),
            old: "hello".to_string(),
            new: "world".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("a matching old must apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(
            ir.root.children[0].children[0].alt_text.as_deref(),
            Some("world")
        );

        // Empty old = unconditional set (no validation).
        let mut ir = make_ir();
        let op = PatchOp::ReplaceText {
            elem: run_id,
            old: String::new(),
            new: "world".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("an empty old must apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(
            ir.root.children[0].children[0].alt_text.as_deref(),
            Some("world")
        );
    }

    #[test]
    fn apply_replace_text_not_found() {
        let mut ir = make_sample_doc();
        let fake_id = ElementId::content_anchored("run", &["fake"], "nonexistent");
        let op = PatchOp::ReplaceText {
            elem: fake_id,
            old: "x".to_string(),
            new: "y".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert!(result.changed_element_ids.is_empty());
    }

    #[test]
    fn apply_delete_node() {
        let mut ir = make_sample_doc();
        let para_id = ElementId::content_anchored("paragraph", &["section:0"], "hello");
        let op = PatchOp::Delete {
            elem: para_id.clone(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert!(ir.root.children.is_empty());
    }

    #[test]
    fn apply_xml_patch_marks_part_level_change() {
        let mut ir = make_sample_doc();
        let op = PatchOp::XmlPatch {
            part: "word/document.xml".to_string(),
            xpath: "//w:body".to_string(),
            action: XmlPatchAction::SetAttr,
            xml: None,
            attrs: Some(std::collections::BTreeMap::from([(
                "w:guard".to_string(),
                "1".to_string(),
            )])),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        // The IR marks the op with the SAME derived id the OOXML executor's
        // pre-pass reports (part-level marker; the actual DOM surgery lives
        // in adapters_ooxml::xml_patch).
        assert_eq!(result.changed_element_ids.len(), 1);
        let xpath = "//w:body".to_string();
        let expected = ElementId::derive("xml_patch", &["word/document.xml", "set_attr"], &xpath);
        assert_eq!(result.changed_element_ids[0], expected);
        // The IR tree itself is untouched by the escape hatch.
        assert_eq!(ir.root.children.len(), 1);
    }

    #[test]
    fn apply_delete_not_found() {
        let mut ir = make_sample_doc();
        let fake_id = ElementId::content_anchored("paragraph", &["fake"], "nonexistent");
        let op = PatchOp::Delete { elem: fake_id };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert!(result.changed_element_ids.is_empty());
        assert_eq!(ir.root.children.len(), 1);
    }

    #[test]
    fn apply_set_run_props() {
        let mut ir = make_sample_doc();
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let props = RunProperties {
            bold: true,
            italic: true,
            font_name: Some("Serif".to_string()),
            font_size_pt: Some(12.0),
            // G6 (D4): the four Wave-G groups ride the same IR annotation.
            strike: true,
            highlight: Some("yellow".to_string()),
            vert_align: Some("superscript".to_string()),
            small_caps: true,
            ..Default::default()
        };
        let op = PatchOp::SetRunProps {
            elem: run_id.clone(),
            props: props.clone(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], run_id);
        // The pseudo-record annotation carries the G6 fields in write order.
        let node = &ir.root.children[0].children[0];
        let ann = node.alt_text.as_deref().expect("annotated");
        for frag in [
            "bold:",
            "italic",
            "font:Serif",
            "size:12",
            "strike",
            "highlight:yellow",
            "vertAlign:superscript",
            "smallCaps",
        ] {
            assert!(ann.contains(frag), "{ann} must contain {frag:?}");
        }
    }

    #[test]
    fn apply_set_run_props_malformed_value_refused() {
        // G6 (D4): an unknown highlight/vertAlign value refuses OOX-E-102
        // pre-mutation — nothing is written, no silent coercion.
        let mut ir = make_sample_doc();
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let original = ir.root.children[0].children[0].alt_text.clone();
        for props in [
            RunProperties {
                highlight: Some("puce".to_string()),
                ..Default::default()
            },
            RunProperties {
                vert_align: Some("super".to_string()),
                ..Default::default()
            },
        ] {
            let op = PatchOp::SetRunProps {
                elem: run_id.clone(),
                props,
            };
            let diags = apply_op(&mut ir, &op).expect_err("malformed value must refuse");
            assert!(
                diags.iter().all(|d| d.code == "OOX-E-102"),
                "expected OOX-E-102, got {:?}",
                diags
            );
        }
        // The refused ops changed nothing.
        let node = &ir.root.children[0].children[0];
        assert_eq!(
            node.alt_text, original,
            "a refused op must not mutate the node"
        );
    }

    #[test]
    fn apply_set_cell_value() {
        let mut ir = make_sample_doc();
        let cell_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let op = PatchOp::SetCellValue {
            cell: cell_id.clone(),
            value: "cell_value".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(
            ir.root.children[0].children[0].alt_text.as_deref(),
            Some("cell_value")
        );
    }

    #[test]
    fn apply_insert_after_anchor() {
        let mut ir = make_sample_doc();
        let para_id = ElementId::content_anchored("paragraph", &["section:0"], "hello");
        let op = PatchOp::Insert {
            anchor: para_id.clone(),
            kind: "paragraph".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(ir.root.children.len(), 2);
        // Verify the inserted node is after the anchor
        assert_eq!(ir.root.children[0].id, para_id);
    }

    #[test]
    fn apply_set_style() {
        let mut ir = make_sample_doc();
        let op = PatchOp::SetStyle {
            style_id: "MyStyle".to_string(),
            name: "My Style".to_string(),
            style_type: "paragraph".to_string(),
            based_on: Some("Normal".to_string()),
            bold: Some(true),
            italic: None,
            font_name: Some("Arial".to_string()),
            font_size_pt: Some(14.0),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
    }

    #[test]
    fn apply_assign_style() {
        let mut ir = make_sample_doc();
        let para_id = ElementId::content_anchored("paragraph", &["section:0"], "hello");
        let op = PatchOp::AssignStyle {
            elem: para_id.clone(),
            style_id: "MyStyle".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], para_id);
        assert_eq!(
            ir.root.children[0].alt_text.as_deref(),
            Some("assign_style:MyStyle")
        );
    }

    #[test]
    fn apply_add_hyperlink() {
        let mut ir = make_sample_doc();
        let run_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let op = PatchOp::AddHyperlink {
            target: "https://example.com".to_string(),
            elem: run_id.clone(),
            tooltip: Some("Visit".to_string()),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], run_id);
        assert_eq!(
            ir.root.children[0].children[0].alt_text.as_deref(),
            Some("hyperlink:https://example.com:tooltip=Visit")
        );
    }

    // ------------------------------------------------------------------
    // Diagnostic / validate op tests
    // ------------------------------------------------------------------

    #[test]
    fn validate_op_all_known() {
        let anchor = ElementId::content_anchored("run", &["section:0"], "anchor");
        let elem = ElementId::content_anchored("run", &["section:0"], "elem");

        assert!(validate_op(&PatchOp::Insert {
            anchor: anchor.clone(),
            kind: "p".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::ReplaceText {
            elem: elem.clone(),
            old: "x".to_string(),
            new: "y".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::Delete { elem: elem.clone() }).is_ok());
        assert!(validate_op(&PatchOp::SetRunProps {
            elem: elem.clone(),
            props: RunProperties {
                bold: false,
                italic: false,
                font_name: None,
                font_size_pt: None,
                ..Default::default()
            },
        })
        .is_ok());
        assert!(validate_op(&PatchOp::SetCellValue {
            cell: elem.clone(),
            value: "v".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::TrackInsert {
            anchor: anchor.clone(),
            kind: "p".to_string(),
            author: "a".to_string(),
            timestamp: "t".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::TrackDelete {
            elem: elem.clone(),
            author: "a".to_string(),
            timestamp: "t".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::SetStyle {
            style_id: "S1".to_string(),
            name: "S1".to_string(),
            style_type: "paragraph".to_string(),
            based_on: None,
            bold: None,
            italic: None,
            font_name: None,
            font_size_pt: None,
        })
        .is_ok());
        assert!(validate_op(&PatchOp::AssignStyle {
            elem: elem.clone(),
            style_id: "S1".to_string(),
        })
        .is_ok());
        assert!(validate_op(&PatchOp::AddHyperlink {
            target: "https://example.com".to_string(),
            elem: elem.clone(),
            tooltip: None,
        })
        .is_ok());
    }

    #[test]
    fn fidelity_budget_default() {
        let fb = FidelityBudget::default();
        assert!(fb.dropped_features.is_empty());
        assert!(fb.part_warnings.is_empty());
        assert!(fb.unknown_parts.is_empty());
        assert_eq!(fb.confidence, 1.0);
    }

    #[test]
    fn apply_result_serializes() {
        let result = ApplyResult {
            diagnostics: vec![Diagnostic::new(
                "GP-I-001",
                crate::diagnostics::Severity::Info,
                "test",
            )],
            changed_element_ids: vec![ElementId::content_anchored("run", &["test"], "id")],
            fidelity_budget: FidelityBudget::default(),
        };
        let json = serde_json::to_string(&result).expect("serialize");
        let back: ApplyResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(result.diagnostics.len(), back.diagnostics.len());
        assert_eq!(
            result.changed_element_ids.len(),
            back.changed_element_ids.len()
        );
    }

    #[test]
    fn run_properties_serializes() {
        let props = RunProperties {
            bold: true,
            italic: false,
            font_name: Some("Arial".into()),
            font_size_pt: Some(14.0),
            strike: true,
            highlight: Some("yellow".into()),
            vert_align: Some("subscript".into()),
            small_caps: false,
            ..Default::default()
        };
        let json = serde_json::to_string(&props).expect("serialize");
        let back: RunProperties = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(props, back);
        // G6 wire shape: the set G6 fields are present, the unset bool is
        // omitted (skip_serializing_if).
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed["strike"], serde_json::json!(true));
        assert_eq!(parsed["highlight"], serde_json::json!("yellow"));
        assert_eq!(parsed["vert_align"], serde_json::json!("subscript"));
        assert!(parsed.get("small_caps").is_none());

        let props_no_opts = RunProperties {
            bold: false,
            italic: false,
            font_name: None,
            font_size_pt: None,
            ..Default::default()
        };
        let json2 = serde_json::to_string(&props_no_opts).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json2).expect("parse");
        assert!(parsed["font_name"].is_null());
        assert!(parsed["font_size_pt"].is_null());
        // G6: the legacy four-field wire stays valid (all G6 keys optional).
        assert!(parsed.get("strike").is_none());
        assert!(parsed["highlight"].is_null());
        assert!(parsed["vert_align"].is_null());
        assert!(parsed.get("small_caps").is_none());
        let legacy: serde_json::Value = serde_json::json!({
            "bold": true, "italic": false, "font_name": null, "font_size_pt": null
        });
        let from_legacy: RunProperties =
            serde_json::from_value(legacy).expect("legacy wire must deserialize");
        assert_eq!(
            from_legacy,
            RunProperties {
                bold: true,
                ..Default::default()
            },
            "the legacy four-field wire must deserialize with G6 defaults"
        );
    }

    #[test]
    fn validate_run_props_accepts_parity_values_refuses_unknown() {
        // G6: the python-docx-compatible ST_Highlight / ST_VerticalAlignRun
        // values pass; anything else refuses OOX-E-102 (one diag per bad
        // field; "none" is deliberately NOT accepted — python-docx raises
        // ValueError reading it back).
        let ok = RunProperties {
            highlight: Some("darkYellow".into()),
            vert_align: Some("superscript".into()),
            ..Default::default()
        };
        assert!(validate_run_props(&ok).is_empty());
        let bad = RunProperties {
            highlight: Some("puce".into()),
            vert_align: Some("super".into()),
            ..Default::default()
        };
        let diags = validate_run_props(&bad);
        assert_eq!(diags.len(), 2);
        assert!(diags.iter().all(|d| d.code == "OOX-E-102"));
        let none_hl = RunProperties {
            highlight: Some("none".into()),
            ..Default::default()
        };
        assert_eq!(validate_run_props(&none_hl).len(), 1);
    }

    #[test]
    fn validate_run_props_b1_underline_and_color() {
        // B1 (workplan 2026-12-30): every python-docx WD_UNDERLINE wire
        // value passes; an ECMA-only value python-docx cannot read back
        // (wavyDoubleHeavy — the G6 "none" precedent) refuses; a color must
        // be an RRGGBB hex (any case) — anything else refuses OOX-E-102.
        for u in ST_UNDERLINE_VALUES {
            let ok = RunProperties {
                underline: Some((*u).into()),
                ..Default::default()
            };
            assert!(validate_run_props(&ok).is_empty(), "{u} must validate");
        }
        let bad_u = RunProperties {
            underline: Some("wavyDoubleHeavy".into()),
            ..Default::default()
        };
        let diags = validate_run_props(&bad_u);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "OOX-E-102");

        for c in ["e2483a", "E2483A", "000000", "FFFFFF"] {
            let ok = RunProperties {
                color: Some(c.into()),
                ..Default::default()
            };
            assert!(validate_run_props(&ok).is_empty(), "{c} must validate");
        }
        let bad_colors = [
            "#E2483A",  // python-docx RGBColor form, NOT the wire form
            "E248",     // too short
            "E2483AEE", // too long
            "E2H83Z",   // non-hex
            "11223 3",  // space
        ];
        for c in bad_colors {
            let bad = RunProperties {
                color: Some(c.into()),
                ..Default::default()
            };
            let diags = validate_run_props(&bad);
            assert_eq!(diags.len(), 1, "{c} must refuse");
            assert_eq!(diags[0].code, "OOX-E-102");
        }
    }

    #[test]
    fn json_roundtrip_set_run_props_b1() {
        // B1: the tri-state/value fields survive the JSON wire — including
        // the explicit Some(false) (which must NOT collapse into the unset
        // default, or a re-apply would silently flip the semantics).
        let elem = ElementId::content_anchored("run", &["section:0"], "elem");
        let props = RunProperties {
            underline: Some("double".into()),
            color: Some("e2483a".into()),
            caps: Some(true),
            double_strike: Some(false),
            shadow: Some(true),
            vanish: Some(false),
            web_hidden: Some(true),
            cs_bold: Some(true),
            math: Some(false),
            spec_vanish: Some(true),
            ..Default::default()
        };
        let op = PatchOp::SetRunProps {
            elem: elem.clone(),
            props: props.clone(),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        match back {
            PatchOp::SetRunProps {
                props: back_props, ..
            } => {
                assert_eq!(props, back_props);
            }
            _ => panic!("expected SetRunProps"),
        }
        // The wire must NOT skip an explicit Some(false) (skip_if_false
        // stays G6-bool-only); the B1 bool fields serialize as JSON bools.
        assert!(json.contains("\"double_strike\":false"), "{json}");
        assert!(json.contains("\"caps\":true"), "{json}");
    }

    #[test]
    fn run_props_is_unset_b1() {
        // B1: the ODF empty-props helper — a tri-state Some(false) is a real
        // mutation (w:val="0"), never "unset"; default() is unset.
        assert!(RunProperties::default().is_unset());
        assert!(!RunProperties {
            caps: Some(false),
            ..Default::default()
        }
        .is_unset());
        assert!(!RunProperties {
            underline: Some("none".into()),
            ..Default::default()
        }
        .is_unset());
        assert!(!RunProperties {
            bold: true,
            ..Default::default()
        }
        .is_unset());
    }

    #[test]
    fn apply_op_preserves_ir_version() {
        let mut ir = make_sample_doc();
        ir.ir_version = "2.0.0".to_string();
        let result_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let op = PatchOp::ReplaceText {
            elem: result_id,
            // G5 (D4): empty `old` = the unconditional-set form (the sample
            // node carries no text; a non-empty old would refuse GP-E-013).
            old: String::new(),
            new: "world".to_string(),
        };
        let _ = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(ir.ir_version, "2.0.0");
    }

    #[test]
    fn apply_delete_preserves_siblings() {
        let mut ir = make_sample_doc();
        // Add a second sibling to verify it's preserved
        let sibling_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:1", "run:0"], "sibling");
        ir.root.children.push(TaggedNode {
            id: sibling_id.clone(),
            tag: "sibling".to_string(),
            alt_text: None,
            bbox: None,
            children: Vec::new(),
        });
        assert_eq!(ir.root.children.len(), 2);

        let para_id = ElementId::content_anchored("paragraph", &["section:0"], "hello");
        let op = PatchOp::Delete {
            elem: para_id.clone(),
        };
        let _ = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(ir.root.children.len(), 1);
        assert_eq!(ir.root.children[0].id, sibling_id);
    }

    // ------------------------------------------------------------------
    // C5-remainder: PptxSetParagraphProps wire contract — the bullet /
    // table-cell-addressing fields are ADDITIVE (C7 schema doctrine):
    // legacy payloads (without them) still deserialise, and serialising
    // an op with the new fields unset omits them (byte-compatible wire).
    // ------------------------------------------------------------------

    #[test]
    fn pptx_set_paragraph_props_legacy_payload_deserialises() {
        // A pre-C5-remainder payload: only the original C5 fields.
        let json = r#"{
            "op": "pptx_set_paragraph_props",
            "slide_id": "0",
            "shape_id": "2",
            "paragraph_index": 0,
            "level": 2,
            "alignment": "center"
        }"#;
        let op: PatchOp = serde_json::from_str(json).expect("legacy payload");
        match op {
            PatchOp::PptxSetParagraphProps {
                bullet_char,
                bullet_none,
                table_row,
                table_col,
                level,
                alignment,
                ..
            } => {
                assert_eq!(level, Some(2));
                assert_eq!(alignment.as_deref(), Some("center"));
                assert_eq!(bullet_char, None);
                assert_eq!(bullet_none, None);
                assert_eq!(table_row, None);
                assert_eq!(table_col, None);
            }
            other => panic!("expected PptxSetParagraphProps, got {:?}", other),
        }
    }

    #[test]
    fn pptx_set_paragraph_props_new_fields_roundtrip_and_omit() {
        let op = PatchOp::PptxSetParagraphProps {
            slide_id: "0".to_string(),
            shape_id: "3".to_string(),
            paragraph_index: 1,
            level: Some(1),
            alignment: Some("right".to_string()),
            space_before_pt: Some(6.0),
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: Some(12.0),
            bullet_char: Some("\u{2022}".to_string()),
            bullet_none: None,
            table_row: Some(2),
            table_col: Some(1),
        };
        let json = op_to_json(&op).expect("serialize");
        // The new fields serialise when set …
        assert!(json.contains("\"bullet_char\""), "{json}");
        assert!(json.contains("\"table_row\""), "{json}");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);

        // … and are OMITTED when unset (wire byte-compatibility for legacy
        // producers/consumers).
        let legacy = PatchOp::PptxSetParagraphProps {
            slide_id: "0".to_string(),
            shape_id: "3".to_string(),
            paragraph_index: 1,
            level: Some(1),
            alignment: Some("right".to_string()),
            space_before_pt: Some(6.0),
            space_after_pt: None,
            line_spacing: None,
            line_spacing_pt: Some(12.0),
            bullet_char: None,
            bullet_none: None,
            table_row: None,
            table_col: None,
        };
        let json2 = op_to_json(&legacy).expect("serialize legacy");
        assert!(!json2.contains("bullet_char"), "{json2}");
        assert!(!json2.contains("bullet_none"), "{json2}");
        assert!(!json2.contains("table_row"), "{json2}");
        assert!(!json2.contains("table_col"), "{json2}");
    }
}
