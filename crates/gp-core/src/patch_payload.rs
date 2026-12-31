// SPDX-License-Identifier: MIT OR Apache-2.0
//! Strict op-payload validation for [`PatchOp`] JSON batches (Wave E1 — defect H1).
//!
//! # The defect (H1)
//!
//! [`PatchOp`] is an internally-tagged serde enum (`#[serde(tag = "op")]`) with
//! no `deny_unknown_fields` discipline on its variants, so serde SILENTLY
//! IGNORES unknown payload keys: a misspelled key (e.g. `shading_fill`
//! instead of `shading` on `docx_set_cell_props`) makes the op apply
//! PARTIALLY with `accepted=true` and no diagnostic naming the dropped key.
//! Recorded in `docs/alignment-audits/04-reverify-docx-2026-12-26.md` §5.1,
//! `05-reverify-xlsx-2026-12-27.md` §4.2 and `06-reverify-pptx-2026-12-27.md`
//! N3 (probes: `docx_set_cell_props{shading_fill}`,
//! `set_cell_style{numfmt}`, `add_sheet{posn}`, `sort_range{descendingg}`,
//! `set_workbook_protection{lock_structure}`, `pptx_add_shape{widht_pt}`, …).
//!
//! # The fix
//!
//! [`parse_ops_strict`] runs a pre-parse whitelist pass over the raw
//! `serde_json::Value` batch BEFORE serde deserialization: every op object
//! whose `"op"` value names a variant present in [`OP_PAYLOAD_WHITELIST`] is
//! checked key-by-key, and every key outside that variant's allowed set
//! produces a `GP-E-012` diagnostic.  ALL violations across ALL ops are
//! collected and the whole batch is refused atomically
//! ([`OpsError::UnknownFields`]) — nothing is applied (INV-2).  One table,
//! every variant, so the same check can guard the CLI apply/edit routes, the
//! MCP `apply_patch` route and Rhai script payloads alike.
//!
//! Scope: TOP-LEVEL keys only.  Nested payload objects (the run objects
//! inside `set_cell_rich`'s `runs`, `AutoFilterColumnSpec` entries, …) are
//! NOT key-checked — nested-object key validation is out of scope for Wave E
//! and stays on serde's lenient handling there.
//!
//! Elements that are not JSON objects, lack a string `"op"` field, or name a
//! variant ABSENT from the whitelist are NOT key-checked — serde rejects
//! them downstream with its own errors (wrapped as [`OpsError::Malformed`]),
//! keeping malformed-input behaviour equivalent to a plain
//! `serde_json::from_str::<Vec<PatchOp>>`.
//!
//! # Code choice (GP-E-012, not OOX-E-100)
//!
//! The workplan (`docs/reverify-workplan-2026-12-27.md` §4, task E1)
//! suggested "e.g. OOX-E-100" for the new code, but `GP-E-012` is used
//! instead: this validation is FORMAT-NEUTRAL — it guards OOXML AND ODF ops
//! alike (`PatchOp` lives in gp-core and is executed by both adapters) — and
//! it is emitted from gp-core, where the GP- prefix is the established
//! convention (GP-E-002 = "Patch operation failed").  OOX- codes belong to
//! adapters-ooxml emissions.  GP-E-012 is the next free GP-E number
//! (001/002/003/010/011 are taken — verified 2026-12-27).
//!
//! # Drift guard
//!
//! [`OP_PAYLOAD_WHITELIST`] is mechanically checked against the ACTUAL
//! `PatchOp` enum source in the `whitelist_matches_patch_op_enum_source`
//! test below (both directions + a pinned variant count): a variant or field
//! added without a table update fails the test.

use crate::diagnostics::{Diagnostic, Severity};
use crate::patch::PatchOp;

/// The allowed top-level payload keys of every [`PatchOp`] variant, keyed by
/// its snake_case wire name (serde `rename_all = "snake_case"`; the `"op"`
/// tag key is implicit and never listed).
///
/// One entry per variant — 81 at authoring time (2026-12-27), pinned by the
/// drift-guard test.  Fields carrying `#[serde(skip_serializing_if = …,
/// default)]` attributes ARE allowed keys too (optional payload keys).
/// Generated mechanically from the enum definitions; verified both directions
/// against the enum source by `whitelist_matches_patch_op_enum_source`.
pub const OP_PAYLOAD_WHITELIST: &[(&str, &[&str])] = &[
    ("insert", &["anchor", "kind"]),
    ("replace_text", &["elem", "old", "new"]),
    ("delete", &["elem"]),
    ("set_run_props", &["elem", "props"]),
    ("set_cell_value", &["cell", "value"]),
    ("set_cell_rich", &["cell", "runs"]),
    ("track_insert", &["anchor", "kind", "author", "timestamp"]),
    ("track_delete", &["elem", "author", "timestamp"]),
    (
        "set_style",
        &[
            "style_id",
            "name",
            "style_type",
            "based_on",
            "bold",
            "italic",
            "font_name",
            "font_size_pt",
        ],
    ),
    ("assign_style", &["elem", "style_id"]),
    ("add_hyperlink", &["target", "elem", "tooltip"]),
    (
        "set_shape_props",
        &[
            "slide_id",
            "shape_id",
            "x_pt",
            "y_pt",
            "width_pt",
            "height_pt",
            "rotation",
            "fill_color",
            "line_color",
            "line_width_pt",
        ],
    ),
    (
        "insert_picture",
        &[
            "slide_id",
            "data",
            "mime_type",
            "alt_text",
            "x_pt",
            "y_pt",
            "width_pt",
            "height_pt",
        ],
    ),
    ("set_slide_text", &["slide_id", "shape_id", "text"]),
    (
        "set_table_cell_text",
        &[
            "slide_id",
            "table_row",
            "table_col",
            "text",
            "bold",
            "italic",
        ],
    ),
    ("set_slide_notes", &["slide_id", "notes"]),
    (
        "set_cell_style",
        &[
            "cell_ref",
            "font_color",
            "fill_color",
            "bold",
            "italic",
            "number_format",
            "border",
        ],
    ),
    ("set_freeze_pane", &["sheet_name", "row", "col"]),
    (
        "set_row_col_dim",
        &[
            "sheet_name",
            "col_index",
            "width",
            "row_index",
            "height",
            "hidden",
            "outline_level",
            "collapsed",
            "index_basis",
        ],
    ),
    (
        "set_auto_filter",
        &["sheet_name", "range", "filter_columns"],
    ),
    (
        "set_conditional_format",
        &[
            "sheet_name",
            "sqref",
            "cf_type",
            "formula",
            "priority",
            "rank",
            "bottom",
            "operator",
            "text",
            "color",
            "min_type",
            "min_value",
            "mid_type",
            "mid_value",
            "max_type",
            "max_value",
            "icon_set",
            "reverse",
        ],
    ),
    (
        "set_sheet_protection",
        &["sheet_name", "password", "protect_sheet", "protect_content"],
    ),
    (
        "set_page_setup",
        &[
            "sheet_name",
            "orientation",
            "paper_size",
            "margin_top",
            "margin_bottom",
            "margin_left",
            "margin_right",
        ],
    ),
    ("set_cell_hyperlink", &["cell_ref", "target_url", "tooltip"]),
    ("set_defined_name", &["name", "formula", "sheet_id"]),
    (
        "set_data_validation",
        &[
            "cell_ref",
            "validation_type",
            "formula1",
            "formula2",
            "operator",
            "allow_blank",
            "prompt",
            "prompt_title",
            "error",
            "error_title",
            "show_input_message",
            "show_error_message",
            "error_style",
        ],
    ),
    (
        "add_table",
        &["sheet_name", "range", "table_name", "display_name"],
    ),
    ("remove_table", &["sheet_name", "table_name"]),
    ("add_sheet", &["sheet_name", "position"]),
    ("delete_sheet", &["sheet_name"]),
    ("rename_sheet", &["sheet_name", "new_name"]),
    ("reorder_sheet", &["sheet_name", "position"]),
    ("copy_sheet", &["sheet_name", "new_name"]),
    (
        "set_workbook_protection",
        &["password", "protect_structure", "protect_windows"],
    ),
    (
        "set_cell_comment",
        &["sheet_name", "cell_ref", "text", "author"],
    ),
    ("write_formula", &["cell_ref", "formula"]),
    ("merge_cells", &["sheet_name", "range"]),
    ("unmerge_cells", &["sheet_name", "range"]),
    ("insert_rows", &["sheet_name", "at", "count"]),
    ("delete_rows", &["sheet_name", "at", "count"]),
    ("insert_cols", &["sheet_name", "at", "count"]),
    ("delete_cols", &["sheet_name", "at", "count"]),
    (
        "sort_range",
        &["sheet_name", "range", "sort_col", "descending"],
    ),
    (
        "docx_add_paragraph",
        &["anchor", "content", "style", "runs"],
    ),
    (
        "docx_add_table",
        &["anchor", "rows", "cols", "data", "style"],
    ),
    (
        "docx_set_table_cell",
        &["table", "row", "col", "content", "runs"],
    ),
    (
        "docx_merge_cells",
        &["table", "row", "col_start", "col_end", "row_end"],
    ),
    ("docx_split_cell", &["table", "row", "col"]),
    ("docx_add_row", &["table", "data", "position"]),
    ("docx_add_col", &["table", "width_pt", "position"]),
    (
        "docx_set_section_props",
        &[
            "section_index",
            "orientation",
            "page_width_pt",
            "page_height_pt",
            "margin_top_pt",
            "margin_bottom_pt",
            "margin_left_pt",
            "margin_right_pt",
            "columns",
        ],
    ),
    ("docx_insert_break", &["anchor", "break_type"]),
    (
        "docx_set_header_footer",
        &["kind", "variant", "content", "remove"],
    ),
    ("docx_add_note", &["note_type", "anchor", "content"]),
    ("docx_reply_comment", &["comment", "content", "author"]),
    ("docx_resolve_comment", &["comment", "resolved"]),
    (
        "docx_add_comment",
        &["anchor", "text", "author", "initials", "date", "runs"],
    ),
    // B5 (workplan 2026-12-30): table-level props — the python-docx
    // Table.alignment/autofit/table_direction surface.
    (
        "docx_set_table_props",
        &["table", "alignment", "autofit", "table_direction"],
    ),
    // B6 (workplan 2026-12-30): `_Cell.add_table` parity — a nested table
    // inside one table cell.
    (
        "docx_add_nested_table",
        &["table", "row", "col", "rows", "cols", "data"],
    ),
    (
        "docx_set_list_props",
        &["elem", "level", "list_type", "num_id", "restart"],
    ),
    (
        "docx_set_style_ext",
        &[
            "style_id",
            "name",
            "style_type",
            "based_on",
            "bold",
            "italic",
            "font_name",
            "font_size_pt",
            "color",
            "underline",
            "alignment",
            "spacing_before_pt",
            "spacing_after_pt",
            "line_spacing",
            "border_color",
            "numbering_id",
        ],
    ),
    (
        "docx_set_cell_props",
        &[
            "table",
            "row",
            "col",
            "shading",
            "valign",
            "margin_top_pt",
            "margin_bottom_pt",
            "margin_left_pt",
            "margin_right_pt",
            "width_pt",
        ],
    ),
    (
        "docx_set_para_props",
        &[
            "elem",
            "alignment",
            "indent_left_pt",
            "indent_right_pt",
            "first_line_pt",
            "hanging_pt",
            "spacing_before_pt",
            "spacing_after_pt",
            "line_spacing",
            "line_rule",
            "keep_next",
            "keep_lines",
            "page_break_before",
            "shading",
            "shading_pattern",
            "shading_color",
            "tab_stops",
        ],
    ),
    ("docx_add_section", &["start_type"]),
    ("docx_delete_style", &["style_id"]),
    ("pptx_add_slide", &["layout_ref", "position"]),
    ("pptx_delete_slide", &["slide_id"]),
    ("pptx_duplicate_slide", &["slide_id"]),
    ("pptx_move_slide", &["slide_id", "position"]),
    (
        "pptx_add_shape",
        &[
            "slide_id",
            "kind",
            "preset",
            "text",
            "runs",
            "name",
            "x_pt",
            "y_pt",
            "width_pt",
            "height_pt",
            "fill_color",
            "line_color",
            "line_width_pt",
        ],
    ),
    ("pptx_delete_shape", &["slide_id", "shape_id"]),
    (
        "pptx_add_table",
        &[
            "slide_id",
            "rows",
            "cols",
            "data",
            "x_pt",
            "y_pt",
            "width_pt",
            "height_pt",
        ],
    ),
    ("pptx_delete_table", &["slide_id", "shape_id"]),
    (
        "pptx_add_table_row",
        &["slide_id", "shape_id", "position", "data"],
    ),
    (
        "pptx_add_table_col",
        &["slide_id", "shape_id", "position", "width_pt"],
    ),
    (
        "pptx_set_table_cell_props",
        &[
            "slide_id",
            "shape_id",
            "row",
            "col",
            "fill_color",
            "bold",
            "italic",
            "font_size_pt",
            "color",
            "valign",
            "margin_top_pt",
            "margin_bottom_pt",
            "margin_left_pt",
            "margin_right_pt",
        ],
    ),
    (
        "pptx_add_run_text",
        &["slide_id", "shape_id", "runs", "replace"],
    ),
    (
        "pptx_set_picture_crop",
        &[
            "slide_id",
            "shape_id",
            "crop_left",
            "crop_right",
            "crop_top",
            "crop_bottom",
        ],
    ),
    (
        "pptx_set_table_props",
        &[
            "slide_id",
            "shape_id",
            "table_style_id",
            "first_row",
            "band_row",
            "col_widths_pt",
            "row_heights_pt",
        ],
    ),
    (
        "pptx_set_paragraph_props",
        &[
            "slide_id",
            "shape_id",
            "paragraph_index",
            "level",
            "alignment",
            "space_before_pt",
            "space_after_pt",
            "line_spacing",
            "line_spacing_pt",
            "bullet_char",
            "bullet_none",
            "table_row",
            "table_col",
        ],
    ),
    (
        "pptx_add_chart",
        &[
            "slide_id",
            "chart_type",
            "title",
            "categories",
            "series",
            "x_pt",
            "y_pt",
            "width_pt",
            "height_pt",
            "legend",
            "legend_position",
            "category_axis_title",
            "value_axis_title",
        ],
    ),
    (
        "set_core_props",
        &[
            "title",
            "creator",
            "subject",
            "description",
            "keywords",
            "category",
            "last_modified_by",
            "revision",
            "created",
            "modified",
            "last_printed",
            "language",
        ],
    ),
    ("xml_patch", &["part", "xpath", "action", "xml", "attrs"]),
];

/// The failure modes of [`parse_ops_strict`].
#[derive(Debug)]
pub enum OpsError {
    /// One or more ops carried payload keys outside their variant's allowed
    /// set ([`OP_PAYLOAD_WHITELIST`]).  The WHOLE batch is refused — nothing
    /// is applied (atomic, INV-2).  Every diagnostic carries code `GP-E-012`
    /// and names BOTH the unknown key and the op.
    UnknownFields(Vec<Diagnostic>),
    /// The input was not a deserializable `Vec<PatchOp>` — invalid JSON, not
    /// an array, a non-object element, a missing/non-string/unknown `"op"`
    /// tag, or a field type mismatch.  Serde's own errors, unchanged.
    Malformed(serde_json::Error),
}

impl std::fmt::Display for OpsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpsError::UnknownFields(diagnostics) => {
                write!(f, "unknown payload field(s) in op batch:")?;
                for diagnostic in diagnostics {
                    write!(f, " {}", diagnostic.message)?;
                }
                Ok(())
            }
            OpsError::Malformed(error) => write!(f, "malformed ops JSON: {}", error),
        }
    }
}

impl std::error::Error for OpsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            OpsError::UnknownFields(_) => None,
            OpsError::Malformed(error) => Some(error),
        }
    }
}

/// Parse a JSON array of patch ops, REFUSING unknown top-level payload keys.
///
/// See the module docs for the H1 defect this closes and the GP-E-012 code
/// choice.  On success the result is identical to what
/// `serde_json::from_str::<Vec<PatchOp>>(ops_json)` would produce for the
/// same input; on refusal the batch is rejected atomically with one
/// `GP-E-012` diagnostic per unknown key — collected across ALL ops, not just
/// the first.
pub fn parse_ops_strict(ops_json: &str) -> Result<Vec<PatchOp>, OpsError> {
    // Syntax parse first: a non-JSON input must surface serde's error, not a
    // validation error.
    let value: serde_json::Value = serde_json::from_str(ops_json).map_err(OpsError::Malformed)?;

    // Pre-pass: only JSON arrays carry ops; anything else is left to serde's
    // canonical "invalid type" error below.
    if let Some(arr) = value.as_array() {
        let mut violations = Vec::new();
        for element in arr {
            check_op_keys(element, &mut violations);
        }
        if !violations.is_empty() {
            return Err(OpsError::UnknownFields(violations));
        }
    }

    // No violations (or not an array — serde will say so): deserialize with
    // serde exactly as before.  Re-parsing from the raw string keeps the
    // error text (line/column info) identical to a plain `from_str`.
    serde_json::from_str::<Vec<PatchOp>>(ops_json).map_err(OpsError::Malformed)
}

/// Key-check one array element against its variant's whitelist entry.
///
/// Elements that are not JSON objects, lack a string `"op"` field, or name a
/// variant absent from [`OP_PAYLOAD_WHITELIST`] are skipped — serde rejects
/// them downstream (wrapped as [`OpsError::Malformed`]).
fn check_op_keys(element: &serde_json::Value, violations: &mut Vec<Diagnostic>) {
    let Some(obj) = element.as_object() else {
        return;
    };
    let Some(serde_json::Value::String(op_name)) = obj.get("op") else {
        return;
    };
    let Some((_wire, allowed)) = OP_PAYLOAD_WHITELIST
        .iter()
        .find(|(wire, _)| *wire == op_name.as_str())
    else {
        return;
    };
    for (key, _) in obj {
        if key != "op" && !allowed.contains(&key.as_str()) {
            let message = format!("unknown field '{}' in op '{}'", key, op_name);
            violations.push(Diagnostic::new("GP-E-012", Severity::Error, message));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------
    // Drift guard: the whitelist table vs the ACTUAL enum source.
    // -----------------------------------------------------------------

    /// The real `PatchOp` enum source — the drift guard's ground truth.
    const PATCH_SRC: &str = include_str!("patch.rs");

    /// The variant count pinned at authoring time (2026-12-27, mechanically
    /// counted from the enum).  Adding a variant requires BOTH a whitelist
    /// entry (enforced both directions by
    /// `whitelist_matches_patch_op_enum_source`) AND a deliberate bump of
    /// this pin — a "you changed the op surface" signal.
    ///
    /// Bump history: 81 → 83 (Tranche B final, 2026-12-31 —
    /// `docx_set_table_props` + `docx_add_nested_table`, workplan items
    /// B5/B6; `docx_add_comment` gained an optional `runs` field in the
    /// same tranche, item B8 — no new variant).
    const PINNED_VARIANT_COUNT: usize = 83;

    /// Net change of `([{<` minus `)]}>` on one line.
    fn bracket_delta(line: &str) -> i32 {
        let mut depth = 0;
        for ch in line.chars() {
            match ch {
                '(' | '[' | '{' | '<' => depth += 1,
                ')' | ']' | '}' | '>' => depth -= 1,
                _ => {}
            }
        }
        depth
    }

    /// Strip `//` and `///` comment lines, trailing `//` comments, and
    /// `#[...]` attribute lines (single- and multi-line, bracket-tracked),
    /// leaving pure structural code lines.  (The enum body contains no
    /// string literals, so trailing-`//` stripping is safe here.)
    fn strip_comments_and_attrs(src: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut attr_depth = 0;
        for line in src.lines() {
            let trimmed = line.trim_start();
            if attr_depth > 0 {
                attr_depth += bracket_delta(line);
                continue;
            }
            if trimmed.starts_with("#[") {
                let delta = bracket_delta(line);
                if delta > 0 {
                    attr_depth = delta;
                }
                continue;
            }
            if trimmed.starts_with("//") {
                continue;
            }
            let code = match trimmed.find("//") {
                Some(i) => trimmed[..i].trim_end(),
                None => trimmed,
            };
            if !code.is_empty() {
                out.push(code.to_string());
            }
        }
        out.join("\n")
    }

    /// Extract the `pub enum PatchOp { ... }` body (between the outer braces,
    /// brace-matched — the enum body's only braces are the variants').
    fn enum_body(code: &str) -> &str {
        let start = code
            .find("pub enum PatchOp")
            .expect("pub enum PatchOp not found in patch.rs");
        let open = code[start..]
            .find('{')
            .expect("PatchOp enum has no opening brace")
            + start;
        let mut depth = 0;
        for (i, ch) in code[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &code[open + 1..open + i];
                    }
                }
                _ => {}
            }
        }
        panic!("unterminated PatchOp enum body");
    }

    /// One field segment (`name: Type`, optional `pub` prefix) → the field
    /// name.  Empty segments (trailing commas) are skipped.
    fn push_field(fields: &mut Vec<String>, segment: &str, variant: &str) {
        let seg = segment.trim();
        if seg.is_empty() {
            return;
        }
        let seg = seg.strip_prefix("pub ").unwrap_or(seg).trim_start();
        let colon = seg
            .find(':')
            .unwrap_or_else(|| panic!("field without ':' in variant '{}': {:?}", variant, segment));
        fields.push(seg[..colon].trim().to_string());
    }

    /// Parse the enum body into `(variant, fields)` pairs.  Handles inline
    /// variants (`Insert { anchor: ElementId, kind: String },`), multi-line
    /// variants, doc comments and `#[serde(...)]` attributes (stripped by
    /// `strip_comments_and_attrs`), optional `pub` on fields, trailing
    /// commas, and generics containing commas (`Vec<(String, String)>`,
    /// `Option<BTreeMap<String, String>>`) — field lists are split only at
    /// depth-0 commas over `([{<` / `)]}>`.
    fn parse_variants(body: &str) -> Vec<(String, Vec<String>)> {
        let bytes = body.as_bytes();
        let n = bytes.len();
        let mut variants: Vec<(String, Vec<String>)> = Vec::new();
        let mut pos = 0;
        while pos < n {
            if bytes[pos] == b',' || bytes[pos].is_ascii_whitespace() {
                pos += 1;
                continue;
            }
            let name_start = pos;
            while pos < n && (bytes[pos].is_ascii_alphanumeric() || bytes[pos] == b'_') {
                pos += 1;
            }
            let name = body[name_start..pos].to_string();
            assert!(
                !name.is_empty(),
                "empty variant name at byte {}",
                name_start
            );
            while pos < n && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            assert!(
                pos < n && bytes[pos] == b'{',
                "expected '{{' after variant '{}'",
                name
            );
            pos += 1;
            // Scan the field list until the variant's matching '}'.
            let list_start = pos;
            let mut depth = 1;
            while pos < n && depth > 0 {
                match bytes[pos] {
                    b'(' | b'[' | b'{' | b'<' => depth += 1,
                    b')' | b']' | b'}' | b'>' => depth -= 1,
                    _ => {}
                }
                pos += 1;
            }
            assert_eq!(depth, 0, "unterminated field list for variant '{}'", name);
            let list = &body[list_start..pos - 1];
            // Split at depth-0 commas.
            let mut fields: Vec<String> = Vec::new();
            let mut seg_start = 0;
            let mut depth = 0;
            for (i, b) in list.bytes().enumerate() {
                match b {
                    b'(' | b'[' | b'{' | b'<' => depth += 1,
                    b')' | b']' | b'}' | b'>' => depth -= 1,
                    b',' if depth == 0 => {
                        push_field(&mut fields, &list[seg_start..i], &name);
                        seg_start = i + 1;
                    }
                    _ => {}
                }
            }
            push_field(&mut fields, &list[seg_start..], &name);
            variants.push((name, fields));
        }
        variants
    }

    /// The serde `rename_all = "snake_case"` wire name of a variant.  Every
    /// PatchOp variant is simple CamelCase (no consecutive uppercase, no
    /// digits), so the naive split-at-uppercase matches serde exactly.
    fn to_snake_case(name: &str) -> String {
        let mut out = String::with_capacity(name.len() + 4);
        for (i, ch) in name.chars().enumerate() {
            if ch.is_ascii_uppercase() && i > 0 {
                out.push('_');
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
        out
    }

    /// The bidirectional drift guard: the whitelist table and the enum
    /// source must agree EXACTLY — every variant has an entry with exactly
    /// its fields, every entry maps to a real variant with exactly its
    /// fields, the counts match the pin, and every key is snake_case wire
    /// form.  Adding a variant or a field without updating the table fails
    /// this test.
    #[test]
    fn whitelist_matches_patch_op_enum_source() {
        let code = strip_comments_and_attrs(PATCH_SRC);
        let body = enum_body(&code);
        let variants = parse_variants(body);

        // (c) pinned counts — a variant added without touching the table
        // (or without bumping the pin) fails here.
        assert_eq!(
            variants.len(),
            PINNED_VARIANT_COUNT,
            "PatchOp variant count changed: {} variants in patch.rs but \
             PINNED_VARIANT_COUNT is {} — update the pin deliberately",
            variants.len(),
            PINNED_VARIANT_COUNT
        );
        assert_eq!(
            OP_PAYLOAD_WHITELIST.len(),
            PINNED_VARIANT_COUNT,
            "OP_PAYLOAD_WHITELIST entry count drifted from the pin"
        );

        // (a) every enum variant has a whitelist entry whose key set is
        // EXACTLY its field set.
        for (variant, fields) in &variants {
            let wire = to_snake_case(variant);
            let entry = OP_PAYLOAD_WHITELIST
                .iter()
                .find(|(w, _)| *w == wire)
                .unwrap_or_else(|| {
                    panic!(
                        "PatchOp variant `{}` (wire `{}`) has no \
                         OP_PAYLOAD_WHITELIST entry — add one",
                        variant, wire
                    )
                });
            let mut allowed: Vec<&str> = entry.1.to_vec();
            allowed.sort_unstable();
            let mut expected: Vec<&str> = fields.iter().map(String::as_str).collect();
            expected.sort_unstable();
            assert_eq!(
                allowed, expected,
                "field set mismatch for op `{}` — update OP_PAYLOAD_WHITELIST",
                wire
            );
        }

        // (b) every whitelist entry corresponds to a real variant with
        // exactly its fields (no stale or extra entries).
        for (wire, allowed) in OP_PAYLOAD_WHITELIST {
            let variant = variants
                .iter()
                .find(|(v, _)| to_snake_case(v) == *wire)
                .unwrap_or_else(|| {
                    panic!(
                        "OP_PAYLOAD_WHITELIST entry `{}` matches no PatchOp \
                         variant — remove it or fix the wire name",
                        wire
                    )
                });
            let mut a: Vec<&str> = allowed.to_vec();
            a.sort_unstable();
            let mut expected: Vec<&str> = variant.1.iter().map(String::as_str).collect();
            expected.sort_unstable();
            assert_eq!(a, expected, "field set mismatch for op `{}`", wire);
        }

        // Wire keys are snake_case form (structurally enforced by the
        // to_snake_case comparison above; guard against stray casing here).
        for (wire, _) in OP_PAYLOAD_WHITELIST {
            assert!(
                wire.chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()),
                "whitelist key `{}` is not snake_case wire form",
                wire
            );
        }
    }

    // -----------------------------------------------------------------
    // parse_ops_strict — the H1 probes from reports 04/05/06.
    // -----------------------------------------------------------------

    /// The messages of an `UnknownFields` refusal (panics otherwise).
    fn refused_messages(json: &str) -> Vec<String> {
        match parse_ops_strict(json) {
            Err(OpsError::UnknownFields(diagnostics)) => {
                diagnostics.iter().map(|d| d.message.clone()).collect()
            }
            other => panic!("expected an UnknownFields refusal, got {:?}", other),
        }
    }

    #[test]
    fn misspelled_key_refuses_with_named_diagnostic() {
        // Report 04 §5.1 probe (docx): `shading_fill` instead of `shading`.
        let json =
            r#"[{"op":"docx_set_cell_props","table":"t","row":0,"col":0,"shading_fill":"FFFF00"}]"#;
        match parse_ops_strict(json) {
            Err(OpsError::UnknownFields(diagnostics)) => {
                assert_eq!(diagnostics.len(), 1, "one violation: {:?}", diagnostics);
                let d = &diagnostics[0];
                assert_eq!(d.code, "GP-E-012");
                assert_eq!(d.severity, Severity::Error);
                assert!(
                    d.message.contains("shading_fill"),
                    "message names the bad key: {}",
                    d.message
                );
                assert!(
                    d.message.contains("docx_set_cell_props"),
                    "message names the op: {}",
                    d.message
                );
            }
            other => panic!("expected UnknownFields, got {:?}", other),
        }
    }

    #[test]
    fn docx_probe_names_both_unknown_keys() {
        // Report 04 §5.1 probe: `elem` is not a field of
        // `docx_set_cell_props` (it addresses `table`) AND `shading_fill`
        // is a typo of `shading` — both must be named.
        let json = r#"[{"op":"docx_set_cell_props","elem":"id-1","shading_fill":"FFFF00"}]"#;
        let messages = refused_messages(json);
        assert_eq!(messages.len(), 2, "two violations: {:?}", messages);
        assert!(
            messages.iter().any(|m| m.contains("'elem'")),
            "'elem' named: {:?}",
            messages
        );
        assert!(
            messages.iter().any(|m| m.contains("'shading_fill'")),
            "'shading_fill' named: {:?}",
            messages
        );
    }

    #[test]
    fn xlsx_probes_refuse_misspelled_keys() {
        // Report 05 §4.2 probes — each payload carries the variant's real
        // required fields, so the bogus key is the ONLY violation.
        let cases = [
            (
                r#"[{"op":"set_cell_style","cell_ref":"B2","numfmt":"0.00"}]"#,
                "numfmt",
            ),
            (r#"[{"op":"add_sheet","sheet_name":"S","posn":0}]"#, "posn"),
            (
                r#"[{"op":"sort_range","sheet_name":"Sheet1","range":"A1:C10","descendingg":true}]"#,
                "descendingg",
            ),
            (
                r#"[{"op":"set_workbook_protection","lock_structure":true}]"#,
                "lock_structure",
            ),
        ];
        for (json, bad_key) in cases {
            let messages = refused_messages(json);
            assert_eq!(
                messages.len(),
                1,
                "one violation for {}: {:?}",
                bad_key,
                messages
            );
            assert!(
                messages[0].contains(&format!("'{}'", bad_key)),
                "{} named: {:?}",
                bad_key,
                messages
            );
        }
    }

    #[test]
    fn pptx_probe_refuses_misspelled_key() {
        // Report 06 N3 probe: `widht_pt` instead of `width_pt`.
        let json = r#"[{"op":"pptx_add_shape","slide_id":"1","kind":"textbox","widht_pt":10}]"#;
        let messages = refused_messages(json);
        assert_eq!(messages.len(), 1, "one violation: {:?}", messages);
        assert!(
            messages[0].contains("'widht_pt'") && messages[0].contains("pptx_add_shape"),
            "bad key and op named: {:?}",
            messages
        );
    }

    #[test]
    fn valid_ops_pass_and_round_trip() {
        let json = r#"[{"op":"replace_text","elem":"id-000000000000","old":"a","new":"b"}]"#;
        let ops = parse_ops_strict(json).expect("a valid op must pass");
        assert_eq!(ops.len(), 1);
        // Identical to the lenient serde parse of the same input.
        let lenient: Vec<PatchOp> = serde_json::from_str(json).expect("serde parse");
        assert_eq!(ops, lenient);
        assert!(matches!(
            &ops[0],
            PatchOp::ReplaceText { old, new, .. } if old == "a" && new == "b"
        ));
        // An empty batch is valid and empty.
        assert_eq!(
            parse_ops_strict("[]").expect("empty array"),
            Vec::<PatchOp>::new()
        );
    }

    #[test]
    fn nested_payload_keys_are_not_checked() {
        // Wave E scope note: key validation is TOP-LEVEL only.  The run
        // objects inside `set_cell_rich`'s `runs` carry an extra key
        // (`bogus_key`) — the pre-pass must NOT emit GP-E-012 for it
        // (nested-object key validation is out of scope for Wave E; serde's
        // lenient handling applies there).
        let json = r#"[{"op":"set_cell_rich","cell":"id-000000000000","runs":[{"text":"hi","bogus_key":1}]}]"#;
        let ops = parse_ops_strict(json).expect("nested extras must not refuse the batch");
        assert_eq!(ops.len(), 1);
    }

    #[test]
    fn malformed_inputs_stay_serde_errors() {
        // Not an array.
        assert!(matches!(
            parse_ops_strict(r#"{"op":"delete","elem":"id-1"}"#),
            Err(OpsError::Malformed(_))
        ));
        // Non-object element.
        assert!(matches!(
            parse_ops_strict("[1, 2]"),
            Err(OpsError::Malformed(_))
        ));
        // Object without an "op" tag.
        assert!(matches!(
            parse_ops_strict(r#"[{"elem":"id-1"}]"#),
            Err(OpsError::Malformed(_))
        ));
        // Non-string "op" value.
        assert!(matches!(
            parse_ops_strict(r#"[{"op":42}]"#),
            Err(OpsError::Malformed(_))
        ));
        // Unknown variant name — even WITH unknown keys: the pre-pass skips
        // it; serde rejects the variant itself.
        assert!(matches!(
            parse_ops_strict(r#"[{"op":"not_a_real_op","shading_fill":"x"}]"#),
            Err(OpsError::Malformed(_))
        ));
        // Invalid JSON syntax.
        assert!(matches!(
            parse_ops_strict("not json"),
            Err(OpsError::Malformed(_))
        ));
    }

    #[test]
    fn batch_is_atomic() {
        // Two ops; the second carries an unknown key → the WHOLE batch is
        // refused and no ops are returned (the Err variant carries none).
        let json = r#"[{"op":"replace_text","elem":"id-000000000000","old":"a","new":"b"},{"op":"delete","elem":"id-000000000001","bogus":1}]"#;
        match parse_ops_strict(json) {
            Err(OpsError::UnknownFields(diagnostics)) => {
                assert_eq!(
                    diagnostics.len(),
                    1,
                    "only the bogus key violates: {:?}",
                    diagnostics
                );
                assert!(diagnostics[0].message.contains("'bogus'"));
                assert!(diagnostics[0].message.contains("'delete'"));
            }
            other => panic!("expected UnknownFields, got {:?}", other),
        }
    }

    #[test]
    fn all_violations_across_all_ops_are_collected() {
        // Every violation across ALL ops is collected, not just the first.
        let json = r#"[{"op":"delete","elem":"id-1","bogus_a":1},{"op":"insert","anchor":"id-2","kind":"p","bogus_b":2}]"#;
        let messages = refused_messages(json);
        assert_eq!(
            messages.len(),
            2,
            "both violations collected: {:?}",
            messages
        );
        assert!(messages.iter().any(|m| m.contains("'bogus_a'")));
        assert!(messages.iter().any(|m| m.contains("'bogus_b'")));
    }

    #[test]
    fn gp_e_012_resolves_in_registry() {
        let d = Diagnostic::new("GP-E-012", Severity::Error, "unknown field 'x' in op 'y'");
        let entry = d.code_enum().expect("GP-E-012 must be registered");
        assert_eq!(entry.code, "GP-E-012");
        assert_eq!(entry.severity, Severity::Error);
        assert_eq!(entry.category, "validation");
    }
}
