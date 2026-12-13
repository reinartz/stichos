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
//! - **SetCellRich** — update a spreadsheet cell's rich text runs (T2).
//! - **SetCellStyle** — set cell styling (font/fill/border/number_format) in XLSX.
//! - **SetFreezePane** — freeze rows/columns in XLSX sheet views.
//! - **SetRowColDim** — set column width / row height / hidden state in XLSX.
//! - **SetAutoFilter** — set/remove auto-filter on a range in XLSX.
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
//! - **AddHyperlink** — add a hyperlink to a paragraph or run (DOCX).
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
//! - **XmlPatch** — raw-XML escape hatch (W8): set an attribute, append a
//!   well-formed fragment, or remove an element in ANY part of an OOXML
//!   package, addressed by a strict XPath subset. Policy-gated (C10),
//!   journal-visible, `validate` post-condition. OOXML-scoped: ODF refuses it
//!   honestly (`ODF-E-020`).
//!
//! ## Diagnostic codes
//!
//! - `GP-E-001` — Invalid patch operation (per C3 contract).

use crate::diagnostics::Diagnostic;
use crate::fidelity::FidelityBudget;
use crate::ir::{ElementId, IRDocument, TaggedNode};
use serde::{Deserialize, Serialize};

/// Formatting properties for a text run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunProperties {
    pub bold: bool,
    pub italic: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub font_size_pt: Option<f32>,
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
    AssignStyle { elem: ElementId, style_id: String },
    /// Add a hyperlink to a paragraph or run (DOCX).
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
    /// Set column width / row height / hidden state in XLSX.
    SetRowColDim {
        sheet_name: String,
        col_index: Option<usize>,
        width: Option<f64>,
        row_index: Option<usize>,
        height: Option<f64>,
        hidden: Option<bool>,
    },
    /// Set or remove auto-filter on a range in XLSX.
    SetAutoFilter {
        sheet_name: String,
        range: Option<String>,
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
    /// Writes `<workbookProtection .../>` at its schema position. The password
    /// follows the same convention as [`PatchOp::SetSheetProtection`].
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
    /// Errors: `OOX-E-056` on an invalid range or a `sort_col` outside the
    /// range width. Limitation (v1): relative formula refs move with their
    /// rows WITHOUT adjustment (Excel adjusts them; stichos does not — it
    /// never evaluates).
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
    DocxAddTable {
        anchor: ElementId,
        rows: usize,
        cols: usize,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        data: Option<Vec<Vec<String>>>,
    },
    /// Set a table cell's text (DOCX, W3).
    DocxSetTableCell {
        table: ElementId,
        row: usize,
        col: usize,
        content: String,
    },
    /// Merge a horizontal run of cells (DOCX, W3).
    DocxMergeCells {
        table: ElementId,
        row: usize,
        col_start: usize,
        col_end: usize,
    },
    /// Split a merged cell (DOCX, W3).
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
        PatchOp::ReplaceText { elem, old: _, new } => {
            replace_text_in_tree(&mut ir.root, elem, new, &mut changed);
        }
        PatchOp::Delete { elem } => {
            delete_from_tree(&mut ir.root, elem, &mut changed);
        }
        PatchOp::SetRunProps { elem, props } => {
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
        PatchOp::SetAutoFilter { sheet_name, range } => {
            changed.push(ElementId::derive(
                "xlsx_autofilter",
                &["auto_filter", sheet_name],
                &range.clone().unwrap_or_default(),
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
        | PatchOp::DocxSetListProps { .. }
        | PatchOp::DocxSetStyleExt { .. }
        | PatchOp::DocxSetCellProps { .. } => {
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
fn replace_text_in_tree(
    node: &mut TaggedNode,
    target_id: &ElementId,
    new_text: &str,
    changed: &mut Vec<ElementId>,
) {
    if node.id == *target_id {
        // A.6 (R26.5): set the node's text content, never its tag. The tag is
        // structural (e.g. "run"); alt_text carries the element's text.
        node.alt_text = Some(new_text.to_string());
        changed.push(node.id.clone());
    } else {
        for child in &mut node.children {
            replace_text_in_tree(child, target_id, new_text, changed);
        }
    }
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
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(bci, Some(0));
            assert_eq!(bw, Some(15.0));
            assert_eq!(bri, None);
            assert_eq!(bh, None);
            assert_eq!(bhd, None);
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
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        assert_eq!(op, back);
    }

    #[test]
    fn json_roundtrip_set_auto_filter() {
        let op = PatchOp::SetAutoFilter {
            sheet_name: "Sheet1".to_string(),
            range: Some("A1:C10".to_string()),
        };
        let json = op_to_json(&op).expect("serialize");
        let back: PatchOp = op_from_json(json.as_bytes()).expect("deserialize");
        if let PatchOp::SetAutoFilter {
            sheet_name: bsn,
            range: br,
        } = back
        {
            assert_eq!(bsn, "Sheet1");
            assert_eq!(br, Some("A1:C10".to_string()));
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
        let op = PatchOp::ReplaceText {
            elem: run_id.clone(),
            old: "hello".to_string(),
            new: "world".to_string(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], run_id);
        // The text lands in alt_text; the structural tag is untouched.
        let hit = &ir.root.children[0].children[0];
        assert_eq!(hit.alt_text.as_deref(), Some("world"));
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
        };
        let op = PatchOp::SetRunProps {
            elem: run_id.clone(),
            props: props.clone(),
        };
        let result = apply_op(&mut ir, &op).expect("apply");
        assert_eq!(result.changed_element_ids.len(), 1);
        assert_eq!(result.changed_element_ids[0], run_id);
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
        };
        let json = serde_json::to_string(&props).expect("serialize");
        let back: RunProperties = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(props, back);

        let props_no_opts = RunProperties {
            bold: false,
            italic: false,
            font_name: None,
            font_size_pt: None,
        };
        let json2 = serde_json::to_string(&props_no_opts).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&json2).expect("parse");
        assert!(parsed["font_name"].is_null());
        assert!(parsed["font_size_pt"].is_null());
    }

    #[test]
    fn apply_op_preserves_ir_version() {
        let mut ir = make_sample_doc();
        ir.ir_version = "2.0.0".to_string();
        let result_id =
            ElementId::content_anchored("run", &["section:0", "paragraph:0", "run:0"], "hello");
        let op = PatchOp::ReplaceText {
            elem: result_id,
            old: "hello".to_string(),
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
}
