// SPDX-License-Identifier: MIT OR Apache-2.0
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeatureState {
    Read,
    Write,
    /// Both directions verified: the feature is surfaced by the reader and a
    /// PatchOp route demonstrably changes output bytes.
    ReadWrite,
    None,
}

impl fmt::Display for FeatureState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeatureState::Read => write!(f, "read"),
            FeatureState::Write => write!(f, "write"),
            FeatureState::ReadWrite => write!(f, "read_write"),
            FeatureState::None => write!(f, "none"),
        }
    }
}

impl FeatureState {
    /// True when the state claims a working write route (Write or ReadWrite).
    pub fn claims_write(&self) -> bool {
        matches!(self, FeatureState::Write | FeatureState::ReadWrite)
    }

    /// True when the state claims a working read surface (Read or ReadWrite).
    pub fn claims_read(&self) -> bool {
        matches!(self, FeatureState::Read | FeatureState::ReadWrite)
    }
}

/// Measured capability matrix (R26.5-7 "truth surfaces").
///
/// The docx/xlsx/pptx rows are backed by guard tests in
/// `crates/adapters-ooxml/tests/capability_guard.rs`; the odt/ods/odp rows are
/// backed by `crates/adapters-odf/tests/capability_guard.rs` (the ooxml guard
/// skips the ODF formats — adapters-ooxml must not depend on adapters-odf,
/// dependency DAG); the pdf rows are backed by
/// `crates/adapters-pdf/tests/capability_guard.rs` (same doctrine, PDF-shaped
/// probes: synthetic fixtures for the routes + corpus discovery for the read
/// surfaces).  Semantics:
/// * `Write` — the mapped PatchOp produces byte-different, valid output.
/// * `Read` — the feature reaches the reader output (tagged node/kind in the
///   IR tree, or first-class IR struct population) on the probe file named in
///   the guard table.
/// * `ReadWrite` — both of the above pass.
/// * `None` — no route/surface exists (e.g. theme/slide_size are parsed and
///   dropped by the pptx reader; charts surface only as an opaque
///   drawing/graphic frame, not as chart data).
pub const CAPABILITIES: &[(&str, &[(&str, FeatureState)])] = &[
    (
        "docx",
        &[
            ("styles", FeatureState::ReadWrite),
            ("hyperlinks", FeatureState::ReadWrite),
            ("drawings_media", FeatureState::ReadWrite),
            ("complex_fields", FeatureState::Read),
            ("images", FeatureState::ReadWrite),
            ("paragraphs", FeatureState::Write),
            ("tables", FeatureState::Write),
            ("sections", FeatureState::Write),
            ("lists", FeatureState::Write),
            ("breaks", FeatureState::Write),
            ("headers_footers", FeatureState::Write),
            ("footnotes_endnotes", FeatureState::Write),
            ("comments", FeatureState::Write),
            ("cell_props", FeatureState::Write),
            ("style_ext", FeatureState::Write),
            // W8: raw-XML escape hatch — PatchOp::XmlPatch (set_attr /
            // append_child / remove via a strict XPath subset), applied in the
            // executor's package pre-pass.  Guarded by docx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
        ],
    ),
    (
        "xlsx",
        &[
            ("cell_styles", FeatureState::Write),
            ("freeze_panes", FeatureState::ReadWrite),
            ("autofilter", FeatureState::ReadWrite),
            ("defined_names", FeatureState::ReadWrite),
            ("conditional_formatting", FeatureState::ReadWrite),
            ("data_validation", FeatureState::ReadWrite),
            ("tables", FeatureState::ReadWrite),
            ("protection", FeatureState::ReadWrite),
            ("page_setup", FeatureState::ReadWrite),
            ("hyperlinks", FeatureState::ReadWrite),
            ("number_formats", FeatureState::Write),
            ("sheets", FeatureState::ReadWrite),
            ("merges", FeatureState::ReadWrite),
            ("formulas", FeatureState::ReadWrite),
            ("cell_comments", FeatureState::Write),
            ("row_col_shift", FeatureState::Write),
            ("sort", FeatureState::Write),
            ("workbook_protection", FeatureState::Write),
            // W8: raw-XML escape hatch (see the docx row).  Guarded by
            // xlsx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
        ],
    ),
    (
        "pptx",
        &[
            ("shape_tree", FeatureState::ReadWrite),
            ("placeholders", FeatureState::ReadWrite),
            ("table_cells", FeatureState::ReadWrite),
            ("theme", FeatureState::None),
            ("notes", FeatureState::ReadWrite),
            ("slide_size", FeatureState::None),
            ("charts", FeatureState::Read),
            // W5 write-route rows: the read surfaces are covered by the
            // shape_tree / table_cells / notes rows above (write-only rows,
            // mirroring the W4 xlsx cell_comments / row_col_shift / sort /
            // workbook_protection rows).
            ("slide_ops", FeatureState::Write),
            ("shape_ops", FeatureState::Write),
            ("tables", FeatureState::Write),
            ("rich_text", FeatureState::Write),
            ("picture_crop", FeatureState::Write),
            // W8: raw-XML escape hatch (see the docx row).  Guarded by
            // pptx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
        ],
    ),
    // W6 ODF rows — guarded in `crates/adapters-odf/tests/capability_guard.rs`
    // (see the matrix doc above for why the ooxml guard skips these formats).
    (
        "odt",
        &[
            // Reader surfaces text:p paragraphs/runs (Document.sections);
            // write routes: replace_text / delete / docx_add_paragraph.
            ("paragraphs", FeatureState::ReadWrite),
            // W6.3: styles.xml folds into Document.styles/resolved_styles;
            // write routes: set_style (styles.xml) + assign_style
            // (text:style-name).  odt-only — ods styles refuse ODF-E-022.
            ("styles", FeatureState::ReadWrite),
            // Reader surfaces table:table (SectionItem::Table); write route:
            // docx_set_table_cell (replaces the cell's first text:p).
            ("tables", FeatureState::ReadWrite),
            // Reader surfaces run props (fo:font-weight/font-style/font-name/
            // font-size on text:span); write route: set_run_props (direct
            // formatting wrapped in text:span).
            ("rich_text", FeatureState::ReadWrite),
            // W6.3: office:annotation → Document.comments (+ comment:* feature
            // nodes).  READ only: the odt comment WRITE path is the
            // comment_writer sugar (CLI `annotate` verb), NOT a PatchOp route.
            ("comments", FeatureState::Read),
            // W8: the raw-XML escape hatch is OOXML-scoped; the ODF executor
            // refuses it honestly (ODF-E-020, plan_op catch-all).
            ("raw_xml", FeatureState::None),
        ],
    ),
    (
        "ods",
        &[
            // Reader surfaces table:table worksheets; write routes: add_sheet /
            // delete_sheet / rename_sheet / reorder_sheet / copy_sheet.
            ("sheets", FeatureState::ReadWrite),
            // Reader surfaces cell values (office:value/string-value + cached);
            // write route: set_cell_value (ID-addressed, typed-value aware).
            ("cell_values", FeatureState::ReadWrite),
            // WRITE only: merge_cells/unmerge_cells write the LO-native
            // encoding (number-columns/rows-spanned + covered-table-cell),
            // which the reader does NOT surface as merged_ranges — its
            // parse_covered expects a project-specific `covered-cell` +
            // `formula`-attr convention no corpus file uses (dead code;
            // read-side alignment deferred — W6.5 gap registry).
            ("merges", FeatureState::Write),
            // Reader parses + evaluates of:= formulas (SheetCell.formula /
            // cached_value + parity diagnostics); write route: write_formula
            // (first sheet, strict A1, no cached value fabricated).
            ("formulas", FeatureState::ReadWrite),
            // W6.3: office:annotation → comment:* feature nodes (ods/odp carry
            // no IR comments field); write route: set_cell_comment.
            ("cell_comments", FeatureState::ReadWrite),
            // Deliberate refusals (W6.5 deferred, ODF-E-020 honest rejection):
            // the xlsx-equivalent surfaces have no ODF route yet.
            ("row_col_shift", FeatureState::None),
            ("sort", FeatureState::None),
            ("conditional_formatting", FeatureState::None),
            ("data_validation", FeatureState::None),
            // W8: the raw-XML escape hatch is OOXML-scoped (ODF-E-020).
            ("raw_xml", FeatureState::None),
        ],
    ),
    (
        "odp",
        &[
            // Reader surfaces draw:page slides.  READ only: odp slide lifecycle
            // (add/delete/duplicate/move) is deferred (W6.5 gap registry).
            ("slides", FeatureState::Read),
            // WRITE only, GEOMETRY only: set_shape_props writes
            // svg:x/y/width/height (pt→cm); rotation/fill/line refuse
            // ODF-E-022.  The reader does not populate shape geometry
            // (x_pt/y_pt/... stay None), so no read surface exists.
            ("shape_ops", FeatureState::Write),
            // WRITE only: set_slide_text (plain-text v1 — formatting inside the
            // shape is lost); the reader does not surface shape text.
            ("text", FeatureState::Write),
            // Deliberate refusal (W6.5 deferred, ODF-E-020): no slide lifecycle.
            ("slide_ops", FeatureState::None),
            // W8: the raw-XML escape hatch is OOXML-scoped (ODF-E-020).
            ("raw_xml", FeatureState::None),
        ],
    ),
    // W7 PDF rows — guarded in `crates/adapters-pdf/tests/capability_guard.rs`
    // (same both-directions doctrine as the ODF guard; adapters-pdf owns its
    // own formats and probes them with synthetic fixtures + corpus discovery).
    (
        "pdf",
        &[
            // Reader extracts word-level text with bboxes, including
            // /Contents-array pages and page-tree document order
            // (text.rs).  No write route touches text content directly —
            // redaction surgery is the redaction row below.
            ("text", FeatureState::Read),
            // Reader surfaces /Annots entries (parser + annot readers mint
            // identical ids post-A2) and they reach the inspect IR tree as
            // "annotation" nodes.  READ only: the redact route's /Redaction
            // marker is an orphan object not spliced into /Annots, and
            // annotation state/geometry writes do not exist.
            ("annotations", FeatureState::Read),
            // Reader surfaces the /Outlines tree (titles + dest pages via
            // the exact page-tree map) as "outline" IR nodes; no write route.
            ("outlines", FeatureState::Read),
            // Reader parses AcroForm fields (parse_acroform wired into the
            // document pipeline; /Kids subtrees carry their own objnums) and
            // surfaces them as "form_field" IR nodes; write route:
            // fill_route (in-place /V Replace, stale /AP removed with
            // PDF-W-008, honest refusals PDF-E-011/PDF-E-013).
            ("form_fields", FeatureState::ReadWrite),
            // Write route only: redact_route (content-stream surgery +
            // /Redaction marker annotation, ADR-0013).  The read side of
            // annotations is the row above.
            ("redaction", FeatureState::Write),
            // Deliberate refusal: no decryption exists.  Encrypted documents
            // refuse every write route (fill: PDF-E-011, redact: PDF-E-008);
            // the flag is surfaced (PDF-E-003) but never acted on.
            ("encryption", FeatureState::None),
        ],
    ),
    (
        "cross",
        &[
            ("capability_matrix", FeatureState::Read),
            ("inspect_flags", FeatureState::Read),
            ("csv_export", FeatureState::Read),
        ],
    ),
];

pub fn capabilities_json() -> String {
    let mut map = BTreeMap::new();
    for (format, features) in CAPABILITIES {
        let mut feat_map = BTreeMap::new();
        for (feature, state) in *features {
            feat_map.insert(feature.to_string(), format!("{}", state));
        }
        map.insert(format.to_string(), feat_map);
    }
    let output = serde_json::json!({"capabilities": map});
    serde_json::to_string_pretty(&output).unwrap_or_default()
}

/// Look up the advertised state for a (format, feature) pair.
pub fn capability_state(format: &str, feature: &str) -> Option<FeatureState> {
    CAPABILITIES
        .iter()
        .find(|(f, _)| *f == format)
        .and_then(|(_, features)| {
            features
                .iter()
                .find(|(name, _)| *name == feature)
                .map(|(_, state)| *state)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every advertised state must round-trip through Display/serde with
    /// lowercase names and be classified consistently by claims_read/write.
    #[test]
    fn test_state_names_lowercase_and_classified() {
        for (format, features) in CAPABILITIES {
            for (feature, state) in *features {
                let text = format!("{}", state);
                assert_eq!(
                    text,
                    text.to_lowercase(),
                    "{}.{} state text must be lowercase",
                    format,
                    feature
                );
                match state {
                    FeatureState::Read => {
                        assert!(state.claims_read());
                        assert!(!state.claims_write());
                        assert_eq!(text, "read");
                    }
                    FeatureState::Write => {
                        assert!(state.claims_write());
                        assert!(!state.claims_read());
                        assert_eq!(text, "write");
                    }
                    FeatureState::ReadWrite => {
                        assert!(state.claims_read());
                        assert!(state.claims_write());
                        assert_eq!(text, "read_write");
                    }
                    FeatureState::None => {
                        assert!(!state.claims_read());
                        assert!(!state.claims_write());
                        assert_eq!(text, "none");
                    }
                }
            }
        }
    }

    /// capabilities_json renders every format section and every state name
    /// actually used by the table.
    #[test]
    fn test_capabilities_json_valid() {
        let json = capabilities_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("capabilities_json must be valid JSON");
        let caps = parsed
            .get("capabilities")
            .and_then(|c| c.as_object())
            .expect("capabilities object");
        for (format, features) in CAPABILITIES {
            let section = caps
                .get(*format)
                .and_then(|s| s.as_object())
                .unwrap_or_else(|| panic!("missing section for {}", format));
            for (feature, state) in *features {
                assert_eq!(
                    section.get(*feature).and_then(|v| v.as_str()),
                    Some(format!("{}", state)).as_deref(),
                    "{}.{} misrendered",
                    format,
                    feature
                );
            }
        }
    }

    #[test]
    fn test_capability_state_lookup() {
        assert_eq!(
            capability_state("xlsx", "freeze_panes"),
            Some(FeatureState::ReadWrite)
        );
        assert_eq!(
            capability_state("docx", "styles"),
            Some(FeatureState::ReadWrite)
        );
        assert_eq!(capability_state("pptx", "theme"), Some(FeatureState::None));
        assert_eq!(capability_state("nope", "nope"), None);
        assert_eq!(capability_state("docx", "nope"), None);
    }
}
