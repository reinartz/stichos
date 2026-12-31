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
/// * `None` — no route/surface exists.  Two honest-absent shapes: the ods/odp
///   rows are deliberate refusals carrying registry codes (ODF-E-020/022),
///   and the xlsx `pivots`/`external_links` rows (F3b, gap X2) are
///   preservation-only features no route ever attempts — nothing to refuse,
///   the parts ride through edits byte-identically.  No docx/pptx row claims
///   None.
///
/// Row notes: pptx `theme` / `slide_size` are READ-only since B5 (audit
/// §3-3 — the previous rationale, that the reader parses but discards these
/// features, was stale: `parse_theme` fills `Presentation.theme_fonts`/`accent_colors` and
/// `<p:sldSz>` fills `width_pt`/`height_pt`, both reaching the IR tree as
/// tagged nodes and the inspect `surface.pptx` output).  pptx `charts` is
/// READWRITE since Wave C7a: B4 populates `Presentation.charts`
/// (type/grouping/bar_dir/series/categories/values/title/legend; C7b adds
/// per-series xVal/bubbleSize for scatter/bubble; the B4 read completion adds
/// strRef title links `title_ref`, multi-level categories, orphan chart parts
/// `Presentation.orphan_charts`, and READ-side parsing of the embedded
/// worksheet workbook — presence + sheet names + the cells the `c:f`
/// references point at) from `ppt/charts/chartN.xml` parts reached through
/// slide relationships; C7a adds the WRITE route and C7b completes it —
/// `PptxAddChart` creates a chart part (the full python-pptx-creatable
/// XL_CHART_TYPE matrix: 32 types) with its graphicFrame + rel + CT override,
/// plus legend/axis-title/series-color formatting.  WRITE stays cache-only:
/// `PptxAddChart` does not create an embedded worksheet workbook (the READ
/// side parses one when the package carries it — docs/alignment-audit §9.5).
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
            // G8 (OD7, workplan 2026-12-27): element-scoped `delete` — the
            // legacy wire retires the D1 blanket C10 refusal.  `PatchOp::Delete`
            // removes the located element (body paragraphs `w:p`, tables `w:tbl`
            // incl. their rows/cells wholesale, runs) from its parent part; the
            // policy gate classifies it MacroPartWrite (element-scoped, like the
            // W5 ops), DeletePart stays denied for package-level part removal
            // (TrackDelete keeps that classification).  Writer route: the
            // span-mutation DeleteNode is resolved parent-side (the pre-G8 arm
            // searched the matched node's own children, so no delete ever
            // applied — the corpus gap-registry writer defect); table ids
            // resolve through the reader's content-anchored index (text +
            // occurrence).  Undele-able targets refuse honestly: unknown ids
            // OOX-E-081, structural targets (w:sectPr/body/document) are
            // unaddressable by any id scheme (OOX-E-081) + the mutation layer
            // refuses the document root.  Deleting the LAST block-level
            // element is ALLOWED (ECMA-376 CT_Body permits an empty block
            // sequence; python-docx reads a zero-paragraph body).  BEYOND
            // parity: python-docx has no native delete either.  Guarded by
            // docx_write_element_delete + the pyoracle read-backs in
            // harness/pyoracle/test_write_parity.py.
            ("element_delete", FeatureState::Write),
            ("sections", FeatureState::Write),
            ("lists", FeatureState::Write),
            ("breaks", FeatureState::Write),
            ("headers_footers", FeatureState::Write),
            ("footnotes_endnotes", FeatureState::Write),
            // A4 (audit V3/§3-2): guarded on BOTH comment write routes —
            // DocxAddComment (add; `docx.comments add write` probe, also the
            // CLI/MCP `edit --kind comment` / `add_comment` side path) and
            // DocxReplyComment (reply).  Before A4 the add journey was dead
            // on both shipped surfaces while the row claimed Write.  B5:
            // ReadWrite.  F1/D2 completed the read surface: the `--detail
            // full` `surface.<fmt>.comments[]` block (cli inspect.rs
            // build_word_surface/surface_comment) emits author + text per
            // comment (+ date/initials when the package carries them), fed
            // by read_comments → Document.comments; the `comment:<id>`
            // feature nodes (docx.rs collect_comment_feature_nodes) carry
            // the author in alt_text.  Guarded by docx_read_comments
            // (feature nodes AND IR author+text), the CLI inspect_surface_b1
            // comments test, and the pyoracle read-surface F1 probe.
            ("comments", FeatureState::ReadWrite),
            ("cell_props", FeatureState::Write),
            ("style_ext", FeatureState::Write),
            // W8: raw-XML escape hatch — PatchOp::XmlPatch (set_attr /
            // append_child / remove via a strict XPath subset), applied in the
            // executor's package pre-pass.  Guarded by docx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
            // C2 (audit V14/C14): core document properties — read via
            // read_doc_core_props → Document.properties, write via
            // PatchOp::SetCoreProps (merge edit of docProps/core.xml;
            // dcterms:modified refresh; invalid operands / missing part refuse
            // OOX-E-090).  Guarded by docx_write_core_properties +
            // docx_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
        ],
    ),
    (
        "xlsx",
        &[
            ("cell_styles", FeatureState::Write),
            ("freeze_panes", FeatureState::ReadWrite),
            // C6 (audit G10): range repoint preserves existing filterColumn
            // criteria; the C6-closure tranche (audit §10.5 C6) added the
            // criteria WRITE — SetAutoFilter's additive `filter_columns`
            // operand writes new <filterColumn> criteria (openpyxl
            // add_filter_column layout; malformed operands refuse OOX-E-099).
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
            // B3 (audit R24): cell comments are read (worksheet comments part
            // via rels → Sheet.comments, surfaced in inspect `surface.xlsx`
            // and as `comment:<ref>` tree nodes) as well as written.
            ("cell_comments", FeatureState::ReadWrite),
            // A5 (audit V5): SetCellRich writes rich runs by replacing the
            // cell's content with a single inline rich `<is>`; formula cells
            // refuse (OOX-E-086).  B3 (audit R11) landed the read surface:
            // SST rich runs AND inline `<is>` runs both flow through to
            // SheetCell::rich, so this is now ReadWrite.  Guarded by
            // xlsx_write_rich_text + xlsx_read_rich_text.
            ("rich_text", FeatureState::ReadWrite),
            ("row_col_shift", FeatureState::Write),
            // C6 (audit G15/C10): row/col dimension writes — width/height/
            // hidden plus the ECMA-376 grouping attrs (outlineLevel 0-7,
            // collapsed) via SetRowColDim; 0-based indices by default
            // (index_basis "one" opts into the 1-based InsertRows convention);
            // an existing <col>/<row> is merged in place (unsupplied attrs
            // survive); invalid operands refuse OOX-E-097.  Distinct from
            // row_col_shift (the W4 insert/delete + ref-shift engine).
            // Guarded by xlsx_write_row_col_dims.
            ("row_col_dims", FeatureState::Write),
            ("sort", FeatureState::Write),
            // A6 (audit V6): flag-only writes (lockStructure/lockWindows — spec
            // CT_WorkbookProtection attributes); a `password` operand refuses
            // OOX-E-087 (no plaintext password attr on CT_WorkbookProtection;
            // hash form unimplemented). Guarded by xlsx_write_workbook_protection.
            ("workbook_protection", FeatureState::Write),
            // W8: raw-XML escape hatch (see the docx row).  Guarded by
            // xlsx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
            // C2 (audit R34): core document properties — read via
            // read_xlsx → Spreadsheet.properties (docProps/core.xml, the
            // openpyxl wb.properties surface; the reader never parsed the part
            // before C2) + inspect `surface.xlsx.core_properties`, write via
            // PatchOp::SetCoreProps (see the docx row).  Guarded by
            // xlsx_write_core_properties + xlsx_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
            // F3a (gap X2): charts read surface — xl/charts/chartN.xml parts
            // reached through worksheet rels → drawing rels → chart part
            // (the pptx B4 parser, reused: the chart ML is
            // format-identical).  The reader surfaces chart type/grouping/
            // bar_dir/title/legend + series/categories/values from the
            // chart part's own caches (openpyxl-authored charts carry NO
            // caches — honest empty series data), the anchoring sheet +
            // approximate anchor cell, and orphan chart parts in
            // Spreadsheet.orphan_charts; inspect emits surface.xlsx.charts /
            // .orphan_charts.  READ-ONLY: no chart write route exists —
            // edits preserve chart parts byte-identically.  Guarded by
            // xlsx_read_charts (capability_guard) + the pyoracle F3a probe.
            ("charts", FeatureState::Read),
            // F3a (gap X2): images read surface — xl/media/* parts reached
            // through worksheet rels → drawing rels → <xdr:pic> anchors.
            // The reader surfaces part URI, content kind (extension), byte
            // size, pixel dimensions where the format carries them (PNG
            // IHDR / JPEG SOF; other formats honestly None), the picture's
            // <xdr:cNvPr> name/descr, and the anchoring sheet + approximate
            // anchor cell; inspect emits surface.xlsx.images.  READ-ONLY: no
            // image write route exists — edits preserve media parts
            // byte-identically.  Guarded by xlsx_read_images
            // (capability_guard) + the pyoracle F3a probe.
            ("images", FeatureState::Read),
            // F3b (gap X2): honest-absent — pivot parts (xl/pivotCache/*,
            // xl/pivotTables/*, the workbook <pivotCaches> registry) are
            // PRESERVATION-ONLY: edits carry them byte-identically through
            // the OPC pipeline (the writer's untouched-parts guarantee), but
            // no read surface parses them and no PatchOp route creates or
            // modifies them.  The row exists so the matrix truthfully claims
            // nothing.  Guarded by
            // xlsx_none_pivot_external_link_preservation (capability_guard):
            // a synthetic workbook carrying a pivotCacheDefinition part reads
            // cleanly with the feature unsurfaced, and a cell edit preserves
            // the part byte-identically.
            ("pivots", FeatureState::None),
            // F3b (gap X2): honest-absent — externalLink parts
            // (xl/externalLinks/*, the workbook <externalReferences> registry)
            // are PRESERVATION-ONLY: edits carry them byte-identically, but
            // no read surface parses them and no PatchOp route reads, creates,
            // or modifies them.  The row exists so the matrix truthfully
            // claims nothing.  Guarded by
            // xlsx_none_pivot_external_link_preservation (capability_guard).
            ("external_links", FeatureState::None),
        ],
    ),
    (
        "pptx",
        &[
            // B2 remainder (multi-master read surface): the inspect
            // `surface.pptx` now also emits a deck-level `masters[]` block
            // (per-master name + part URI + its layouts — the master part's
            // `slideLayout` rels, the source python-pptx `master.slide_layouts`
            // reads; `Master.part_uri`/`Master.layouts` in the IR). Read-side
            // completion of the presentation read surface; no write route
            // exists, so the state stays as-is (no separate row — the block is
            // presentation structure, guarded by the CLI surface tests + the
            // D2/pyoracle multi-master oracles).
            ("shape_tree", FeatureState::ReadWrite),
            // Read side: `kind:"placeholder:{type}"` + `placeholder_idx`
            // (`<p:ph @idx>`) + `placeholder_type` (the raw `<p:ph @type>` —
            // B2 remainder). A TYPELESS `<p:ph>` honestly carries no
            // `placeholder_type` (the inherited type is not package data on
            // the shape — never python-pptx's implicit OBJECT default, the
            // `Chart::legend_pos` precedent); `Layout.placeholders` stays
            // unpopulated (python-pptx `placeholder_format.type` reads the
            // shape's own `<p:ph>`, not the layout chain). F4 (audit §14.5):
            // INHERITED GEOMETRY is resolved for a placeholder that carries
            // no explicit `<a:xfrm>` — the slide→layout→master chain, RAW
            // package attributes only (the same implicit-default refusals as
            // `placeholder_type` above: a bare `<p:ph/>` never matches, a
            // typeless layout placeholder never folds to the master BODY),
            // with the provenance surfaced as `geometry_source:
            // "layout" | "master"` on the shape. An idx-less typed shape
            // matches a layout placeholder by type when the type is
            // idx-less or UNIQUE in the layout (the real default-template
            // title — python-pptx resolves that pair through its idx-0
            // library default, stichos through type uniqueness, never
            // fabricating an idx); an ambiguous shared type honestly stops.
            // Write side: the placeholder write routes below.
            ("placeholders", FeatureState::ReadWrite),
            ("table_cells", FeatureState::ReadWrite),
            // B5 (audit §3-3): was None with a stale rationale (it claimed
            // the reader discards these features) — parse_theme fills
            // Presentation.theme_fonts/
            // accent_colors from ppt/theme/theme1.xml and the IR tree carries
            // theme_font:*/accent_color:* nodes (ir_convert); inspect emits
            // surface.pptx.theme (B2).  Read-only: no theme write route
            // exists.  Guarded by pptx_read_theme.
            ("theme", FeatureState::Read),
            ("notes", FeatureState::ReadWrite),
            // B5 (audit §3-3): same stale-rationale correction — <p:sldSz>
            // parses into Presentation.width_pt/height_pt (EMU→pt, A8 units)
            // and the IR tree carries a slide_size node (ir_convert); inspect
            // emits surface.pptx.slide_size (B2).  Read-only: a slide-size
            // write reaches sldSz only through the raw_xml escape hatch (the
            // raw_xml row below).  Guarded by pptx_read_slide_size.
            ("slide_size", FeatureState::Read),
            // B4 (audit V11): READ chart DATA — the reader populates
            // Presentation.charts (type/grouping/bar_dir/series/categories/
            // values/title/legend/slide_index; C7b adds per-series xVal/bubbleSize
            // for the scatter/bubble families; the B4 read completion adds
            // title_ref strRef title links, multi_level_categories, orphan
            // chart parts in Presentation.orphan_charts, and READ-side parsing
            // of the embedded worksheet workbook — part URI + sheet names +
            // the cells the c:f references point at) from chart parts reached
            // through slide rels; guarded by pptx_read_charts.  (Pre-B4 the
            // row overstated: only frame-level surfacing shipped, not chart
            // data.)  Wave C7a (audit 03-python-pptx V11): WRITE — PptxAddChart
            // creates a chart part with its graphicFrame + rel + CT override,
            // guarded by pptx_write_charts.  Wave C7b: the WRITE surface covers
            // the full python-pptx-creatable XL_CHART_TYPE matrix (32 types
            // across the area/bar/line/pie/doughnut/radar/scatter/bubble/
            // area3D families; the 41 surface/stock/3D-bar/cone/cylinder/
            // pyramid/of-pie types python-pptx cannot create are honestly
            // refused OOX-E-098) plus legend + position, category/value axis
            // titles, and series colors.  WRITE remains cache-only:
            // PptxAddChart does not create an embedded worksheet workbook
            // (docs/alignment-audit-2026-12-13.md §9.5).
            ("charts", FeatureState::ReadWrite),
            // W5 write-route rows: the read surfaces are covered by the
            // shape_tree / table_cells / notes rows above (write-only rows,
            // mirroring the W4 xlsx cell_comments / row_col_shift / sort /
            // workbook_protection rows).  F4 note: shape ROTATION (`<a:xfrm
            // @rot>` ÷ 60 000 → degrees) is now READ too — covered by the
            // shape_tree row (rotation is shape geometry, not a write route;
            // the SetShapeProps `rotation` operand below stays the write
            // side).
            ("slide_ops", FeatureState::Write),
            ("shape_ops", FeatureState::Write),
            ("tables", FeatureState::Write),
            ("rich_text", FeatureState::Write),
            // W5 write route: PptxSetPictureCrop inserts/merges
            // `<a:srcRect l t r b>` (fraction × 100 000).  ReadWrite since
            // Wave F4 (audit §14.5): the reader parses the same element back
            // into SlideElement.crop_left/crop_top/crop_right/crop_bottom
            // (fraction, ÷ 100 000 — a written crop reads back as the
            // written fraction; python-pptx `picture.crop_*` parity), and
            // inspect emits the `crop_*` keys.  Guarded by
            // pptx_write_picture_crop + pptx_read_picture_crop.
            ("picture_crop", FeatureState::ReadWrite),
            // C3 (audit W10/R22/G2): run hyperlink — write via
            // PatchOp::AddHyperlink (a:hlinkClick + external rel on the
            // target shape's first run).  ReadWrite since the §10.5 C3
            // read completion: the pptx reader parses `<a:rPr>
            // <a:hlinkClick r:id>` into PptxRun.hyperlink (gp-core
            // `Hyperlink`, the docx/xlsx shape) — an External rel's target
            // surfaces verbatim (the URL), an internal slide-jump rel's
            // target resolves to its package part URI (the xlsx W7c / docx
            // convention; python-pptx `run.hyperlink.address` parity).
            // F4 (audit §14.5): table-cell runs surface theirs too —
            // PptxTable.cell_paragraphs carries the cell's structured
            // paragraphs (runs + hyperlinks), parallel to the flat `rows`
            // text.  Guarded by pptx_write_hyperlinks +
            // pptx_read_hyperlinks (the read probe covers BOTH the shape
            // text-body and the table-cell routes).
            ("hyperlinks", FeatureState::ReadWrite),
            // W8: raw-XML escape hatch (see the docx row).  Guarded by
            // pptx_write_raw_xml.
            ("raw_xml", FeatureState::Write),
            // C2 (audit W22): core document properties — read via
            // read_doc_core_props → Presentation.core_props + inspect
            // `surface.pptx.core_properties`, write via PatchOp::SetCoreProps
            // (see the docx row).  Guarded by
            // pptx_write_core_properties + pptx_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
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
            // C2 (alignment-audit §9.5 B1): reader parses meta.xml
            // (document-meta) → Document.properties, surfaced via inspect
            // `surface.odt.core_properties`; write route: PatchOp::SetCoreProps
            // merge-edits (or creates) meta.xml — dc:date refresh on
            // modified:None mirrors the OOXML route, operands with no ODF
            // equivalent refuse ODF-E-022.  Guarded by
            // odt_write_core_properties + odt_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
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
            // C2 (alignment-audit §9.5 B1): reader parses meta.xml →
            // Spreadsheet.properties, surfaced via inspect
            // `surface.ods.core_properties`; write route: PatchOp::SetCoreProps
            // merge-edits (or creates) meta.xml.  Guarded by
            // ods_write_core_properties + ods_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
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
            // C2 (alignment-audit §9.5 B1): reader parses meta.xml →
            // Presentation.core_props, surfaced via inspect
            // `surface.odp.core_properties`; write route: PatchOp::SetCoreProps
            // merge-edits (or creates) meta.xml.  Guarded by
            // odp_write_core_properties + odp_read_core_properties.
            ("core_properties", FeatureState::ReadWrite),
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
        // B5 (audit §3-3): theme is surfaced (read-only) — no longer None.
        assert_eq!(capability_state("pptx", "theme"), Some(FeatureState::Read));
        assert_eq!(
            capability_state("pptx", "slide_size"),
            Some(FeatureState::Read)
        );
        assert_eq!(capability_state("nope", "nope"), None);
        assert_eq!(capability_state("docx", "nope"), None);
    }
}
