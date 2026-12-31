// SPDX-License-Identifier: MIT OR Apache-2.0
//! ODF patch executor — ID-addressed, byte-surgical patching of ODF `content.xml`
//! with **honest rejection** (INV-2): an operation that cannot be faithfully
//! applied is refused with a diagnostic, never silently dropped.
//!
//! # Design (W6.1 + W6.2)
//!
//! The legacy executor routed every `PatchOp` through ad-hoc byte search and
//! returned `vec![]` (a silent no-op) for anything it did not understand, while
//! `execute()` still reported `accepted = true`.  This rewrite replaces that with:
//!
//! 1. **An element index.**  The readers (`odt`/`ods`/`odp`) mint deterministic,
//!    content-anchored `ElementId`s that `stichos inspect` surfaces.  We mirror
//!    each reader's id-issuance exactly — walking `content.xml`'s DOM and
//!    recomputing the same ids — so a user-supplied id resolves to a concrete
//!    `content.xml` byte span.  The reader itself is run to build the membership
//!    set, which distinguishes "unknown id" from "id present in IR but no DOM
//!    match" in diagnostics.
//!
//!    `stichos inspect`, however, surfaces the *tagged* ids minted by
//!    `ir_convert` (`ElementId::derive(kind, path, serialized_struct)`), which
//!    differ from the reader's content-anchored ids.  The index is therefore
//!    **also aliased** with those tagged ids — recomputed from the reader's IR
//!    exactly as `ir_convert` derives them, then pointed at the same located DOM
//!    node — so an id copied straight from `inspect` resolves.  ODS
//!    `table:table-column` pseudo-cells have no DOM node, so they stay
//!    unresolvable (honest `ODF-E-021`, "present in IR but no matching DOM
//!    node").
//!
//! 2. **Honest rejection (INV-2).**  Every op is routed against an applicability
//!    matrix.  Ops the ODF path cannot faithfully apply are refused:
//!    - `ODF-E-020` — op variant not supported for any ODF format.
//!    - `ODF-E-021` — element target id not resolvable in `content.xml`.
//!    - `ODF-E-022` — op operand not applicable to this format/element
//!      (e.g. `set_cell_value` on a non-ODS target, empty `replace_text` needle).
//!    - `ODF-E-023` — batch conflict: two ops target overlapping `content.xml`
//!      regions (the batch is all-or-nothing, so overlaps would corrupt output).
//!
//!    A batch is atomic: if *any* op is rejected, the whole batch is refused and
//!    no output is produced.
//!
//! 3. **Byte-surgical mutation.**  Resolved ops become `SpanMutation`s applied to
//!    `content.xml` via `patch::apply_span_mutations` (right-to-left, span
//!    re-verified), then the package is re-written with `writer::SurgicalWriter`
//!    so every untouched part is streamed through byte-identical.
//!
//! # Applicability matrix
//!
//! | op                   | odt | ods | odp |
//! |----------------------|-----|-----|-----|
//! | `replace_text`       |  ✓  |  ✓  |  ✓  |
//! | `set_cell_value`     |  ✗  |  ✓  |  ✗  |
//! | `delete`             |  ✓  |  ✓  |  ✓  |
//! | `set_run_props`      |  ✓  |  ✗  |  ✗  |
//! | `docx_add_paragraph` |  ✓  |  ✗  |  ✗  |
//! | `docx_set_table_cell`|  ✓  |  ✓  |  ✗  |
//! | `set_style`          |  ✓  |  ✗  |  ✗  |
//! | `assign_style`       |  ✓  |  ✗  |  ✗  |
//! | `set_cell_comment`   |  ✗  |  ✓  |  ✗  |
//! | `write_formula`      |  ✗  |  ✓  |  ✗  |
//! | `merge_cells`        |  ✗  |  ✓  |  ✗  |
//! | `unmerge_cells`      |  ✗  |  ✓  |  ✗  |
//! | `add_sheet`          |  ✗  |  ✓  |  ✗  |
//! | `delete_sheet`       |  ✗  |  ✓  |  ✗  |
//! | `rename_sheet`       |  ✗  |  ✓  |  ✗  |
//! | `reorder_sheet`      |  ✗  |  ✓  |  ✗  |
//! | `copy_sheet`         |  ✗  |  ✓  |  ✗  |
//! | `set_shape_props`    |  ✗  |  ✗  |  ✓  |
//! | `set_slide_text`     |  ✗  |  ✗  |  ✓  |
//! | `set_core_props`     |  ✓  |  ✓  |  ✓  |
//! | *any other*          |  ✗  |  ✗  |  ✗  |
//!
//! ✗ yields `ODF-E-022` (operand not applicable); unsupported variants yield
//! `ODF-E-020`.
//!
//! # Known limitations (documented, not silently ignored)
//!
//! - ODF ids are content-anchored with **static paths**, so two elements with
//!   identical text mint the *same* id (e.g. every ODT table cell is
//!   `cell:0`, every ODT table shares one `table:0` id, every ODP
//!   `draw:text-box` shares one id).  Resolution takes the **first** match in
//!   document order.
//! - ODS `table:table-column` pseudo-cells and ODS `number-rows-repeated`
//!   expansion are **not** indexed (the reader ignores `number-rows-repeated`
//!   for row numbering and mints pseudo-cell ids with no DOM node).
//!   `docx_set_table_cell`/`set_cell_comment` address cells *positionally*
//!   (sheet-local DOM walk in reader row order) and refuse pseudo-cell
//!   coordinates honestly: `ODF-E-021` "present in IR but no matching DOM
//!   node" when a `table:table-column` covers the coordinate, `ODF-E-022`
//!   when it addresses no cell at all.
//! - `replace_text` matches the needle against **raw** serialized bytes within a
//!   single text node (no cross-tag matching, no entity decoding); the replacement
//!   `new` is XML-escaped on write.
//! - `set_cell_value` honours the cell's existing `office:value-type`; a
//!   non-numeric value on a `float`/`currency` cell is refused with `ODF-E-022`
//!   (it would otherwise produce an invalid cell).  `docx_set_table_cell` (ods)
//!   shares the same typed-value machinery.
//! - `set_run_props` emits standard ODF **direct formatting** — `fo:*` attributes
//!   on a wrapping `text:span` — which the ODT reader reads back.  (The earlier
//!   sketch of nesting `style:text-properties` inside `text:span` is *not* valid
//!   ODF for `content.xml`; that form belongs only in `styles.xml` and would be a
//!   silent no-op.)
//! - `docx_add_paragraph` inserts a `text:p` whose `fo:*` run attributes follow
//!   the `set_run_props` convention exactly (`bold`/`italic` are plain `bool`:
//!   `true` emits, `false` omits; `underline`/`font_name`/`font_size_pt`/`color`
//!   are `Option`: `Some` emits).  `color` is normalized through
//!   [`crate::styles::normalize_color`] (emitted as `#RRGGBB`); an unparseable
//!   color is **omitted** (INV-2 honesty — never write a value that does not
//!   round-trip).  When `runs` is present and non-empty the runs win and
//!   `content` is ignored (mirrors the DOCX W3 `build_paragraph` semantics);
//!   empty content with no runs inserts a valid self-closing `<text:p/>`.
//!   Inserted elements carry the literal `text`/`fo` prefixes, so those prefixes
//!   must be declared in the document scope (same guard as `set_run_props`).
//! - `docx_set_table_cell` (odt) replaces the text of the cell's **first direct
//!   `text:p` child** (wiping any rich runs inside it — set-text semantics) or
//!   inserts a `text:p` when the cell has none; `row`/`col` address the
//!   n-th qualifying row / n-th `table:table-cell` child in document order
//!   (no `number-*-repeated` expansion).
//! - `set_style` writes `styles.xml` only (a batch with `set_style` alone leaves
//!   `content.xml` stream-copied byte-identical — W5 doctrine).  The machine
//!   name `style:name` is `style_id` with spaces percent-encoded as `%20`
//!   (only spaces — other special characters pass through verbatim, a documented
//!   v1 limitation); lookup accepts an existing `style:name` in **either** the
//!   encoded or the raw form (fixtures store literal spaces).  `style_type`
//!   maps `paragraph`→`paragraph`, `character`→`text`; anything else is
//!   `ODF-E-022`.  A modify that carries no property at all (all `None`) is
//!   refused; a create with no properties inserts a bare (self-closing)
//!   `style:style`.  Creating a missing `styles.xml` part or manifest entry is
//!   out of scope (`ODF-E-022`).  Under the batch-start-snapshot doctrine two
//!   `set_style` *creates* of the same id in one batch both insert (duplicate
//!   `style:name`) — pin by test, avoid in practice.
//! - `assign_style` sets/replaces `text:style-name` on a paragraph's opening tag
//!   (byte-exact attribute surgery).  Replacing keeps the existing attribute's
//!   qname; inserting resolves *any* prefix the document declares for the text
//!   namespace URI.  The style need **not** exist in `styles.xml` — ODF allows
//!   undeclared style names (an unknown `style-name` falls back to the default).
//! - `set_cell_comment` (ods) inserts an `<office:annotation>` (the exact shape
//!   of [`crate::comment_writer`]'s builder, so `comments::comment_feature_nodes`
//!   reads it back) as the **first child** of the target `table:table-cell` —
//!   a documented v1 simplification (no `office:annotations` container, no
//!   per-sheet comment part).  `office:name` is auto-generated as the first
//!   free `anno{n}`; the author defaults to `"stichos"`; `dc:date` is the
//!   current UTC time.  The builder declares `xmlns:dc`/`xmlns:text` inline on
//!   the annotation's children, so no root namespace declaration is required
//!   (and none is injected).  Sheet names match the reader's convention
//!   (missing `table:name` ⇒ `"Sheet1"`); an unknown or ambiguous name is
//!   `ODF-E-021`.  Cell refs are strict A1 (letters + 1-based row, no `$`,
//!   lowercase allowed); malformed ⇒ `ODF-E-022`.
//!
//! ## W6.4-B additions (sheet lifecycle, merge/unmerge, formula, ODP shapes)
//!
//! - `write_formula` (ods) targets the **first** `table:table` sheet (the op
//!   carries no sheet name — same convention as the XLSX W4 path).  The operand
//!   is translated by [`translate_formula`]: `of:`-prefixed input passes
//!   through verbatim (the project engine does not validate it — a user's
//!   bracketed `of:=SUM([.A1:.A4])` is preserved byte-exact); `=`-prefixed
//!   OOXML input becomes `of:={body}` and is validated against the project
//!   formula engine (refusal check + parse) before writing, so everything
//!   written this way round-trips cleanly through `read_ods`.  **Deviation**:
//!   the engine's tokenizer cannot parse structured references (`[.A1:.B4]`),
//!   so the OOXML→ODF translation emits *bracket-free* references
//!   (`=SUM(A1:B4)` → `of:=SUM(A1:B4)`); LibreOffice evaluates both forms
//!   identically.  Cross-sheet (`!`), structured (`[`/`]`), empty, and
//!   unbalanced-paren formulas refuse `ODF-E-022`.  The literal `of` prefix
//!   must be bound to the formula namespace for LibreOffice to evaluate the
//!   formula (without the binding LO yields `#VALUE!`): when the document does
//!   not declare it, `xmlns:of` is inserted inline on the target cell.  No
//!   cached value is fabricated or stripped and `office:value-type` is left
//!   alone (refuse-eval policy).  Pseudo-row coordinates refuse `ODF-E-021`;
//!   covered placeholders and malformed refs refuse `ODF-E-022`.
//! - `merge_cells` (ods) writes LibreOffice's encoding: `table:number-columns-spanned`
//!   (W > 1) / `table:number-rows-spanned` (H > 1) on the master cell, bare
//!   `<table:covered-table-cell/>` for each covered column of the master's row,
//!   and one `<table:covered-table-cell table:number-columns-repeated="W"/>`
//!   per row below the master (replacing the range's cells at the range's first
//!   column).  Covered cells' *values* are discarded (LO keeps only the
//!   master's value).  Single-cell and reversed ranges refuse `ODF-E-022`
//!   (unlike the XLSX W4 path, a reversed range is a refusal, not a
//!   normalization); overlapping ranges (covered placeholders or spanned
//!   masters in the range) refuse `ODF-E-022`.  **Read-side gap**: the reader
//!   only recognizes `table:covered-cell` (with a `formula` attribute) for
//!   `merged_ranges`, so `read_ods` surfaces no merged ranges after a write and
//!   its `ci` walk does not advance for `covered-table-cell` — post-merge
//!   read-back shows fewer rows/columns than the DOM holds.  DOM/LO fidelity
//!   is the acceptance criterion (verified by LibreOffice round-trip), not
//!   reader round-trip.
//! - `unmerge_cells` (ods) removes one merge per operation (a range hitting
//!   two masters refuses `ODF-E-022`); a range intersecting no merge refuses
//!   `ODF-E-022` (never a silent no-op).  The master's spanned attributes are
//!   dropped; the master row's covered placeholders become one plain
//!   `table:table-cell` each; each row below's repeated placeholder becomes
//!   **W individual** plain cells (documented deviation from a single repeated
//!   cell, so every restored column stays individually addressable).  Covered
//!   values are not restored (lost at merge time).  An inconsistent merge
//!   structure refuses `ODF-E-022`; single-cell ranges are allowed (the range
//!   is a detection window).
//! - **Fully-covered rows** — a `table:table-row` with zero direct
//!   `table:table-cell` children (e.g. every row below a full-width merge
//!   master, reduced to `<table:covered-table-cell/>` placeholders) — are
//!   skipped by BOTH the reader (`ods.rs::parse_row` refuses a cell-less row)
//!   AND the coordinate layer (`ods_sheet_row_slots` via `ods_row_has_cell`),
//!   so they appear in neither the IR nor the row-slot list.  Every A1/slot row
//!   coordinate at or below a skipped row therefore misaddresses by one — a
//!   silent INV-2 violation.  The slot-coordinate ops refuse rather than
//!   misaddress: `merge_cells` refuses a full-width multi-row (H>1) merge that
//!   WOULD fully cover a row (`ODF-E-022` "would fully cover row …"), and
//!   `merge_cells`/`unmerge_cells`/`write_formula`/`set_cell_comment`/
//!   `docx_set_table_cell` all refuse when the target sheet ALREADY contains a
//!   fully-covered row (`ODF-E-022` "contains fully-covered row(s) …").  H=1
//!   merges are never refused for this reason (the master's row keeps its master
//!   cell → still qualifies).  `set_cell_value` is exempt: it is ID-addressed
//!   through the reader-mirroring index (`ods_index_row`), which drops the same
//!   rows consistently, so it cannot misaddress.  This is gap-registry fodder
//!   for SA-5.
//! - `add_sheet` (ods) inserts a minimal worksheet (one `table:table-column`
//!   without `number-columns-repeated` — no pseudo-row — and one row with one
//!   empty cell, so the reader qualifies the sheet and A1 addresses a real
//!   cell); `position` is 0-based, `None`/`== sheet count` appends (mirror of
//!   the XLSX W4 semantics); empty/duplicate names and out-of-range positions
//!   refuse `ODF-E-022`.  `meta.xml` is not updated (v1).
//! - `delete_sheet` (ods) removes the sheet node; the workbook's only sheet
//!   refuses `ODF-E-022`.  `rename_sheet` (ods) rewrites `table:name` only
//!   (exact, case-sensitive match — unlike the XLSX W4 case-insensitive
//!   duplicate check); formula references in other sheets are NOT rewritten
//!   after rename/delete (v1 limitation, mirror of the XLSX W4 semantics).
//! - `reorder_sheet` (ods) is a delete+re-insert pair (ODS sheets are inline
//!   DOM nodes); `position == current` is a no-op success (empty mutation
//!   list); the insert offset is always outside the deleted span, so the batch
//!   never conflicts with itself.  `copy_sheet` (ods) appends a byte-clone
//!   with the opening tag's name rewritten; the clone duplicates the source's
//!   content-anchored cell ids (first-wins resolution degenerates on the
//!   clone — documented, not fixed, v1).
//! - `set_shape_props` (odp) is geometry-only: `svg:x/y/width/height` on the
//!   shape's opening tag, pt→cm at 3-decimal precision with trailing zeros
//!   stripped (72pt → `2.54cm`, 200pt → `7.056cm`).  Rotation/fill/line
//!   properties refuse the whole op `ODF-E-022` (INV-2 — never partially
//!   applied); all-geometry-None and non-finite values refuse `ODF-E-022`.
//!   The `svg` prefix resolves by *scope walk* (the corpus fixtures declare
//!   `xmlns:svg` on `draw:page`, not on the root — `XmlDocument::namespaces`
//!   holds root declarations only).
//! - `set_slide_text` (odp) replaces the shape's text container interior with
//!   one plain-text `<text:p>` (rich formatting lost — v1).  The container
//!   resolves in three tiers: first `office:text` descendant (LO's real
//!   nesting), the shape's direct `text:p` children (reader fixtures — the
//!   shape is the container), or the first `draw:text-box` descendant (the
//!   corpus fixtures' `draw:frame` → `draw:text-box` → `text:p` nesting — an
//!   extension beyond the two named shapes, without which a 2-tier rule would
//!   refuse every corpus file).  Empty text writes a self-closing `<text:p/>`;
//!   a self-closing container is converted to paired form around it.
//! - `set_core_props` (B1/C2) merge-edits `meta.xml` through the
//!   [`crate::core_props`] channel (a third mutation list beside
//!   content/styles — its spans live in meta.xml's byte space): existing
//!   terms are replaced in place (whole-element rewrite; repeated terms
//!   like `meta:keyword` collapse to the one supplied value), missing
//!   terms are appended at canonical ODF position, and a package without
//!   meta.xml gets a fresh one (`OdfMutation::Add` + manifest wiring).
//!   `dc:date` refreshes to the current UTC instant when the `modified`
//!   operand is absent (the OOXML route's editor-save semantics);
//!   `creator` writes `dc:creator` only (`meta:initial-creator` keeps
//!   the original author).  `category`/`revision`/`last_modified_by`
//!   have no ODF equivalent and refuse the whole op `ODF-E-022`, as do
//!   no-operand ops and invalid W3CDTF dates.  Unrelated meta.xml
//!   children (generator, editing-duration, custom metadata) are never
//!   touched; the read side surfaces via `Document.properties` /
//!   `Spreadsheet.properties` / `Presentation.core_props`.
//! - ODP shape ids are kind-degenerate (every shape of a kind shares one id,
//!   first-wins), so `set_shape_props`/`set_slide_text` additionally require
//!   the resolved shape's byte span to lie inside the resolved slide's — a
//!   shape resolving outside the slide refuses `ODF-E-021` (only the first
//!   shape of each kind in the document is addressable).  ODP slide ids are
//!   indexed (reader scheme `slide:{si}`) and aliased with their tagged
//!   counterparts, so ids copied from `inspect` resolve.
//! - Two zero-length inserts at the same offset (e.g. two `docx_add_paragraph`
//!   after one anchor) never trip `ODF-E-023` (strict inequalities): they apply
//!   in mutation-vector order, so the **final document order is the reverse** of
//!   op order (pinned by test).
//! - An annotation insert rewrites the cell's *opening tag* span, so it conflicts
//!   (`ODF-E-023`) with ops that rewrite the same span (`set_cell_value`,
//!   another comment, an empty-cell `docx_set_table_cell`) or delete the cell —
//!   but **not** with a `replace_text` inside the same cell: the annotation
//!   bytes land between the opening tag and the first child, disjoint from the
//!   text-node spans, and both mutations apply cleanly (pinned by test).
//!
//! Revision markup (`text:inserted`/`text:deleted`) lives in `revision_writer.rs`,
//! not here; tracked-change ops (`track_insert`/`track_delete`) are refused by
//! this executor with `ODF-E-020`.

use std::collections::{BTreeMap, HashMap, HashSet};

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::executor::{ExecuteResult, FormatType};
use gp_core::ir::{Document, Presentation, SectionItem, Spreadsheet};
use gp_core::patch::{PatchOp, RichRun};
use gp_core::traits::PatchExecutor;

use crate::comment_writer::annotation_xml;
use crate::core_props::MetaPatch;
use crate::manifest::{parse_odf, OdfPackage, OdfPart};
use crate::odp::read_odp;
use crate::ods::read_ods;
use crate::odt::{read_odt, NS_FO, NS_TABLE, NS_TEXT};
use crate::patch::{ApplyResult as PatchApplyResult, MutationKind, SpanMutation};
use crate::styles::{normalize_color, NS_STYLE};
use crate::writer::{OdfMutation, SurgicalWriter, WriteResult};
use crate::xml::{parse_xml, ByteSpan, TagName, XmlDocument, XmlNode};

// ---------------------------------------------------------------------------
// Index types
// ---------------------------------------------------------------------------

/// The kind of IR element a located target represents.
///
/// Mirrors the element families the readers mint ids for, so an op can be
/// checked for applicability (e.g. `set_cell_value` requires `SheetCell`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    /// ODT `text:p` paragraph.
    Paragraph,
    /// ODT run (a bare text node or a `text:span`/`text:h` element).
    Run,
    /// ODT `table:table`.
    Table,
    /// ODT `table:table-cell`.
    TableCell,
    /// ODT `text:list`.
    List,
    /// ODT `text:list-item`.
    ListItem,
    /// ODS `table:table-row`.
    SheetRow,
    /// ODS `table:table` (worksheet).
    Sheet,
    /// ODS `table:table-cell`.
    SheetCell,
    /// ODP slide (`draw:page`).
    Slide,
    /// ODP drawing shape (`draw:frame`/`rect`/`text`/`text-box`/`image`/...).
    Shape,
}

impl TargetKind {
    /// Kinds whose text surface may be edited by `replace_text`.
    fn text_editable(&self) -> bool {
        matches!(
            self,
            TargetKind::Paragraph
                | TargetKind::Run
                | TargetKind::TableCell
                | TargetKind::SheetCell
                | TargetKind::Shape
        )
    }

    /// Kinds whose node may be removed by `delete`.
    fn deletable(&self) -> bool {
        matches!(
            self,
            TargetKind::Paragraph
                | TargetKind::Run
                | TargetKind::TableCell
                | TargetKind::SheetCell
                | TargetKind::Shape
        )
    }

    /// Kinds that may receive `set_run_props` direct formatting.
    fn run_props_editable(&self) -> bool {
        matches!(self, TargetKind::Paragraph | TargetKind::Run)
    }
}

/// A located DOM target for one IR element id.
#[derive(Debug, Clone)]
struct Located<'a> {
    kind: TargetKind,
    /// The DOM node the id resolves to (element, or bare text node for a run).
    node: &'a XmlNode,
    /// Byte spans (into `content.xml`) of the text nodes forming this target's
    /// searchable text surface.  Empty for non-text targets.
    text_spans: Vec<ByteSpan>,
    /// For [`TargetKind::Run`] targets: the id of the enclosing paragraph the
    /// run was indexed under (op anchors that require a paragraph point the
    /// user at it when they resolve a run instead — the index carries no
    /// parent *span*, so run anchors are refused, not silently retargeted).
    parent_paragraph: Option<String>,
}

/// Per-id list of located targets, in document order.  Resolution takes the
/// first entry (content-anchored ids collide for identical elements).
#[derive(Debug, Default)]
struct Index<'a> {
    by_id: HashMap<String, Vec<Located<'a>>>,
}

impl<'a> Index<'a> {
    fn insert(&mut self, id: String, located: Located<'a>) {
        self.by_id.entry(id).or_default().push(located);
    }

    /// First located target for `id`, if any.
    fn get(&self, id: &str) -> Option<&Located<'a>> {
        self.by_id.get(id).and_then(|v| v.first())
    }
}

/// A planned mutation plus a human label for `ODF-E-023` conflict reporting.
struct PlannedMutation {
    span: ByteSpan,
    kind: MutationKind,
    label: String,
}

impl PlannedMutation {
    fn new(span: ByteSpan, kind: MutationKind, label: String) -> Self {
        Self { span, kind, label }
    }
}

/// The planned output of a batch: mutations against `content.xml` spans and
/// against `styles.xml` spans (only `set_style` writes the latter), plus the
/// merged `meta.xml` core-props patch (only `set_core_props` writes it — its
/// spans live in meta.xml's byte space, applied by `core_props` itself).
struct BatchPlan {
    content: Vec<PlannedMutation>,
    styles: Vec<PlannedMutation>,
    meta: Option<MetaPatch>,
}

/// The successful outcome of `execute_internal`.
struct PatchOutcome {
    output: Vec<u8>,
    changed_parts: Vec<String>,
    unchanged_parts: Vec<String>,
    changed_element_ids: Vec<String>,
}

// ---------------------------------------------------------------------------
// Public executor
// ---------------------------------------------------------------------------

/// An ODF-aware patch executor implementing the `PatchExecutor` trait.
///
/// Detects the ODF type (odt/ods/odp), resolves IR element ids to `content.xml`
/// spans, applies byte-surgical mutations, and refuses — with diagnostics — any
/// op it cannot faithfully apply (INV-2 honest rejection).
#[derive(Debug, PartialEq, Eq)]
pub struct OdfPatchExecutor;

impl Default for OdfPatchExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl OdfPatchExecutor {
    /// Create a new ODF patch executor.
    pub fn new() -> Self {
        Self
    }

    /// Detect the ODF type from the package mimetype.
    ///
    /// Prefers the manifest's root (`/`) media type; falls back to the raw
    /// `mimetype` ZIP part when no manifest is present.
    fn detect_odf_type(package: &OdfPackage) -> Option<&'static str> {
        let mime: Option<&str> = package
            .manifest
            .as_ref()
            .and_then(|m| m.find_part("/"))
            .map(|p| p.media_type.as_str())
            .or_else(|| {
                package
                    .parts
                    .iter()
                    .find(|p| p.path == "mimetype")
                    .and_then(|p| std::str::from_utf8(&p.data).ok())
                    .map(|s| s.trim())
            });
        match mime {
            Some("application/vnd.oasis.opendocument.text") => Some("odt"),
            Some("application/vnd.oasis.opendocument.spreadsheet") => Some("ods"),
            Some("application/vnd.oasis.opendocument.presentation") => Some("odp"),
            _ => None,
        }
    }

    /// Execute a patch on ODF source bytes, returning an `ExecuteResult`.
    pub fn execute(
        &self,
        source_bytes: &[u8],
        format: FormatType,
        ops: &[PatchOp],
    ) -> ExecuteResult {
        let format_name = match format {
            FormatType::Odt => "odt",
            FormatType::Ods => "ods",
            FormatType::Odp => "odp",
            _ => "odf",
        };
        match self.execute_internal(source_bytes, ops) {
            Ok(outcome) => ExecuteResult::success(
                outcome.output,
                outcome.changed_parts,
                outcome.unchanged_parts,
                outcome.changed_element_ids,
                Vec::new(),
                Vec::new(),
                format_name,
            ),
            Err(diags) => ExecuteResult {
                output: Vec::new(),
                accepted: false,
                diagnostics: diags,
                changed_parts: Vec::new(),
                unchanged_parts: Vec::new(),
                changed_element_ids: Vec::new(),
                stale_cached_values: Vec::new(),
                byte_diffs: Vec::new(),
                format: format_name.to_string(),
                journal_id: None,
                ir_diff: None,
                invalidated_signatures: Vec::new(),
                tainted_parts: Vec::new(),
                policy_violations: Vec::new(),
            },
        }
    }

    fn execute_internal(
        &self,
        source_bytes: &[u8],
        ops: &[PatchOp],
    ) -> Result<PatchOutcome, Vec<Diagnostic>> {
        // 1. Parse the ODF package.
        let package = parse_odf(source_bytes).map_err(|mut diags| {
            diags.push(Diagnostic::new(
                "ODF-E-001",
                Severity::Error,
                "Failed to parse ODF package for patching",
            ));
            diags
        })?;

        // 2. Detect the ODF type.
        let odf_type = Self::detect_odf_type(&package).ok_or_else(|| {
            vec![Diagnostic::new(
                "ODF-E-001",
                Severity::Error,
                "Could not detect ODF type from package",
            )]
        })?;

        // 3. Locate content.xml.
        let content_part = package
            .parts
            .iter()
            .find(|p| p.path == "content.xml")
            .ok_or_else(|| {
                vec![Diagnostic::new(
                    "ODF-E-002",
                    Severity::Error,
                    "content.xml not found in ODF package",
                )]
            })?;
        // `content_xml` is byte-identical to `doc.source()` (parse_xml clones the
        // input); we use it directly so planning borrows stay independent of `doc`.
        let content_xml: &[u8] = &content_part.data;
        let all_parts: Vec<String> = package.parts.iter().map(|p| p.path.clone()).collect();

        // 4. Empty op list → zero patch (byte-identical output).
        if ops.is_empty() {
            let writer = SurgicalWriter::new(source_bytes);
            let output = writer.write_zero_patch()?;
            return Ok(PatchOutcome {
                output,
                changed_parts: Vec::new(),
                unchanged_parts: all_parts,
                changed_element_ids: Vec::new(),
            });
        }

        // 5. Parse content.xml.
        let doc = parse_xml(content_xml).map_err(|mut diags| {
            diags.push(Diagnostic::new(
                "ODF-E-002",
                Severity::Error,
                format!("Failed to parse content.xml for {} patching", odf_type),
            ));
            diags
        })?;

        // 6. Locate styles.xml (only `set_style` writes it; absent part is fine —
        //    the op then refuses with an honest `ODF-E-022` at planning time).
        let styles_part = package.parts.iter().find(|p| p.path == "styles.xml");

        // 7. Build the index + IR membership set, then plan every op (atomic:
        //    collect all rejections, refuse the whole batch if any).  The index
        //    borrows `doc`, so planning happens in a scope that ends before the
        //    move into `apply_span_mutations`.  Overlap checks run per part —
        //    content and styles spans live in different byte spaces.
        let BatchPlan {
            content,
            styles,
            meta,
        } = {
            let ir_ids = collect_ir_ids(&package, odf_type);
            let mut index = build_index(odf_type, &doc);
            alias_ir_tagged_ids(&package, odf_type, &doc, &mut index);
            let BatchPlan {
                content,
                styles,
                meta,
            } = plan_all_ops(
                &index,
                content_xml,
                ops,
                odf_type,
                &ir_ids,
                &doc,
                styles_part,
            )?;
            check_overlaps(&content, "content.xml")?;
            check_overlaps(&styles, "styles.xml")?;
            BatchPlan {
                content,
                styles,
                meta,
            }
        };

        // 8. Apply content.xml span mutations (right-to-left, re-verified).  When
        //    the batch writes no content (e.g. a `set_style`-only batch), the
        //    part stays `Unchanged` and streams through byte-identical.
        let mutated_content = if content.is_empty() {
            None
        } else {
            let span_mutations: Vec<SpanMutation> = content
                .into_iter()
                .map(|pm| SpanMutation {
                    span: pm.span,
                    kind: pm.kind,
                })
                .collect();
            let PatchApplyResult { document, .. } =
                crate::patch::apply_span_mutations(doc, span_mutations).map_err(|mut diags| {
                    diags.push(Diagnostic::new(
                        "ODF-E-002",
                        Severity::Error,
                        format!("Span mutation application failed for {}", odf_type),
                    ));
                    diags
                })?;
            Some(document.to_bytes())
        };

        // 9. Apply styles.xml span mutations the same way, against a fresh parse
        //    of the styles part.
        let mutated_styles = if styles.is_empty() {
            None
        } else {
            let styles_bytes = styles_part
                .map(|p| p.data.as_slice())
                .unwrap_or_else(|| b"");
            let styles_doc = parse_xml(styles_bytes).map_err(|mut diags| {
                diags.push(Diagnostic::new(
                    "ODF-E-002",
                    Severity::Error,
                    "Failed to parse styles.xml for patching",
                ));
                diags
            })?;
            let span_mutations: Vec<SpanMutation> = styles
                .into_iter()
                .map(|pm| SpanMutation {
                    span: pm.span,
                    kind: pm.kind,
                })
                .collect();
            let PatchApplyResult { document, .. } =
                crate::patch::apply_span_mutations(styles_doc, span_mutations).map_err(
                    |mut diags| {
                        diags.push(Diagnostic::new(
                            "ODF-E-002",
                            Severity::Error,
                            "Span mutation application failed for styles.xml",
                        ));
                        diags
                    },
                )?;
            Some(document.to_bytes())
        };

        // 9b. Apply the meta.xml core-props patch (B1/C2).  An existing
        //     meta.xml is merge-edited in place (`Replace`); a package
        //     without one gets a fresh part built here (`Add` — the
        //     SurgicalWriter wires the manifest entry).  The patch's own
        //     span mutations apply right-to-left inside `core_props`, so
        //     no overlap check is needed against the content/styles
        //     channels (different byte spaces).
        let mutated_meta = if let Some(patch) = meta {
            let meta_part = package.parts.iter().find(|p| p.path == "meta.xml");
            let (existed, data) = match meta_part {
                Some(p) => (true, crate::core_props::apply_meta_patch(&p.data, &patch)?),
                None => (false, crate::core_props::build_meta_xml(&patch.terms, None)),
            };
            Some((existed, data))
        } else {
            None
        };

        // 10. Surgical write: replace the mutated parts, stream every other part
        //     through byte-identical.
        let mut mutations: BTreeMap<String, OdfMutation> = BTreeMap::new();
        let mut changed_parts: Vec<String> = Vec::new();
        if let Some(data) = mutated_content {
            mutations.insert("content.xml".to_string(), OdfMutation::Replace { data });
            changed_parts.push("content.xml".to_string());
        }
        if let Some(data) = mutated_styles {
            mutations.insert("styles.xml".to_string(), OdfMutation::Replace { data });
            changed_parts.push("styles.xml".to_string());
        }
        if let Some((existed, data)) = mutated_meta {
            let m = if existed {
                OdfMutation::Replace { data }
            } else {
                OdfMutation::Add {
                    path: "meta.xml".to_string(),
                    data,
                }
            };
            mutations.insert("meta.xml".to_string(), m);
            changed_parts.push("meta.xml".to_string());
        }
        for part in &package.parts {
            if !changed_parts.iter().any(|c| c == &part.path) {
                mutations
                    .entry(part.path.clone())
                    .or_insert(OdfMutation::Unchanged);
            }
        }
        let writer = SurgicalWriter::new(source_bytes);
        let WriteResult { bytes, .. } = writer.write(mutations).map_err(|mut diags| {
            diags.push(Diagnostic::new(
                "ODF-E-001",
                Severity::Error,
                format!("Surgical write failed for {}", odf_type),
            ));
            diags
        })?;

        // 11. Outcome: changed element ids in op order; unchanged = all but the
        //     mutated parts.
        let changed_element_ids: Vec<String> = ops.iter().filter_map(op_target_id).collect();
        let unchanged_parts: Vec<String> = all_parts
            .into_iter()
            .filter(|p| !changed_parts.iter().any(|c| c == p))
            .collect();
        Ok(PatchOutcome {
            output: bytes,
            changed_parts,
            unchanged_parts,
            changed_element_ids,
        })
    }
}

// ---------------------------------------------------------------------------
// Index building — dispatch
// ---------------------------------------------------------------------------

/// Build the id → located-target index by mirroring the reader for `odf_type`.
fn build_index<'a>(odf_type: &str, doc: &'a XmlDocument) -> Index<'a> {
    let mut index = Index::default();
    match odf_type {
        "odt" => index_odt(doc, &mut index),
        "ods" => index_ods(doc, &mut index),
        "odp" => index_odp(doc, &mut index),
        _ => {}
    }
    index
}

// ---------------------------------------------------------------------------
// ODT mirrored walk
// ---------------------------------------------------------------------------

/// A run located during the ODT mirror walk: its minted id, text, DOM node, and
/// the text-node spans forming its searchable surface.
struct RunLoc<'a> {
    id: String,
    text: String,
    node: &'a XmlNode,
    text_spans: Vec<ByteSpan>,
}

/// Mirror of `odt.rs::eid` — content-anchored id from kind/path/content.
fn odt_eid(kind: &str, path: &[&str], content: &str) -> String {
    gp_core::ir::ElementId::derive(kind, path, &content.to_string())
        .as_str()
        .to_string()
}

/// Mirror of `odt.rs::find_body_text` — first `office:text` element.
fn odt_find_body_text(node: &XmlNode) -> Option<&XmlNode> {
    if let XmlNode::Element { name, .. } = node {
        if name.local_name == "text" && name.prefix.as_deref() == Some("office") {
            return Some(node);
        }
    }
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let Some(found) = odt_find_body_text(child) {
                return Some(found);
            }
        }
    }
    None
}

/// Concatenate all descendant text (mirror of `odt.rs::element_text`).
fn collect_all_text(node: &XmlNode) -> String {
    let mut out = String::new();
    collect_text_into(node, &mut out);
    out
}

fn collect_text_into(node: &XmlNode, out: &mut String) {
    match node {
        XmlNode::Text { text, .. } => out.push_str(text),
        XmlNode::Element { children, .. } => {
            for c in children {
                collect_text_into(c, out);
            }
        }
        _ => {}
    }
}

/// Collect byte spans of every text node in `node`'s subtree (document order).
fn collect_text_spans(node: &XmlNode) -> Vec<ByteSpan> {
    let mut out = Vec::new();
    collect_text_spans_into(node, &mut out);
    out
}

fn collect_text_spans_into(node: &XmlNode, out: &mut Vec<ByteSpan>) {
    match node {
        XmlNode::Text { span, .. } => out.push(span.clone()),
        XmlNode::Element { children, .. } => {
            for c in children {
                collect_text_spans_into(c, out);
            }
        }
        _ => {}
    }
}

/// Mirror of `odt.rs::parse_span_node`'s text computation.
fn odt_span_text(node: &XmlNode) -> String {
    let mut text = String::new();
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            match child {
                XmlNode::Text { text: t, .. } => text.push_str(t),
                XmlNode::Element { name, .. } if name.local_name == "a" => {
                    text.push_str(&collect_all_text(child))
                }
                XmlNode::Element { name, .. } if name.local_name == "span" => {
                    text.push_str(&odt_span_text(child))
                }
                _ => {}
            }
        }
    }
    text
}

/// Mirror of `odt.rs::parse_hyperlink`'s text computation.
fn odt_hyperlink_text(node: &XmlNode) -> String {
    let mut text = String::new();
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            match child {
                XmlNode::Text { text: t, .. } => text.push_str(t),
                XmlNode::Element { name, .. } if name.local_name == "span" => {
                    text.push_str(&odt_span_text(child))
                }
                XmlNode::Element { children: gc, .. } => {
                    for g in gc {
                        if let XmlNode::Text { text: t, .. } = g {
                            text.push_str(t);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    text
}

/// Mirror of `odt.rs::parse_run_content` for a single node → 0+ located runs.
fn odt_run_content<'a>(node: &'a XmlNode) -> Vec<RunLoc<'a>> {
    match node {
        XmlNode::Element { name, .. } if name.local_name == "span" => {
            odt_span_run(node).into_iter().collect()
        }
        XmlNode::Element { name, .. } if name.local_name == "h" => {
            odt_hyperlink_run(node).into_iter().collect()
        }
        XmlNode::Text { text, span } => {
            let t = text.trim();
            if t.is_empty() {
                Vec::new()
            } else {
                vec![RunLoc {
                    id: odt_eid("run", &["run:0"], t),
                    text: t.to_string(),
                    node,
                    text_spans: vec![span.clone()],
                }]
            }
        }
        XmlNode::Element { name, .. } if name.local_name == "s" => vec![RunLoc {
            id: odt_eid("run", &["soft-page-break"], "page-break"),
            text: String::new(),
            node,
            text_spans: Vec::new(),
        }],
        XmlNode::Element { children, .. } => {
            let mut all = Vec::new();
            for child in children {
                all.extend(odt_run_content(child));
            }
            all
        }
        _ => Vec::new(),
    }
}

/// Mirror of `odt.rs::parse_span_node` → 0/1 located run for a `text:span`.
fn odt_span_run<'a>(node: &'a XmlNode) -> Option<RunLoc<'a>> {
    let text = odt_span_text(node);
    if text.is_empty() {
        return None;
    }
    Some(RunLoc {
        id: odt_eid("run", &["run:0"], &text),
        text,
        node,
        text_spans: collect_text_spans(node),
    })
}

/// Mirror of `odt.rs::parse_hyperlink`'s run → 0/1 located run for a `text:h`.
fn odt_hyperlink_run<'a>(node: &'a XmlNode) -> Option<RunLoc<'a>> {
    let text = odt_hyperlink_text(node);
    if text.is_empty() {
        return None;
    }
    Some(RunLoc {
        id: odt_eid("run", &["run:0"], &text),
        text,
        node,
        text_spans: collect_text_spans(node),
    })
}

/// Located runs of a `text:p` element (mirror of `parse_paragraph`'s run loop).
fn odt_run_locs<'a>(p_node: &'a XmlNode) -> Vec<RunLoc<'a>> {
    let mut runs = Vec::new();
    if let XmlNode::Element { children, .. } = p_node {
        for child in children {
            runs.extend(odt_run_content(child));
        }
    }
    runs
}

/// Index a `text:p` paragraph (id + its runs); returns the paragraph text content.
fn index_paragraph_node<'a>(node: &'a XmlNode, index: &mut Index<'a>) -> String {
    let runs = odt_run_locs(node);
    let text_content: String = runs.iter().map(|r| r.text.as_str()).collect();
    let pid = odt_eid("paragraph", &["para:0"], &text_content);
    index.insert(
        pid.clone(),
        Located {
            kind: TargetKind::Paragraph,
            node,
            text_spans: collect_text_spans(node),
            parent_paragraph: None,
        },
    );
    for r in &runs {
        index.insert(
            r.id.clone(),
            Located {
                kind: TargetKind::Run,
                node: r.node,
                text_spans: r.text_spans.clone(),
                parent_paragraph: Some(pid.clone()),
            },
        );
    }
    text_content
}

/// Index a top-level `text:h` (mirror of `parse_content_element`'s `h` arm).
fn index_hyperlink_node<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    let text = odt_hyperlink_text(node);
    if text.is_empty() {
        return;
    }
    let spans = collect_text_spans(node);
    let pid = odt_eid("paragraph", &["para:hyperlink"], &text);
    index.insert(
        pid.clone(),
        Located {
            kind: TargetKind::Paragraph,
            node,
            text_spans: spans.clone(),
            parent_paragraph: None,
        },
    );
    let rid = odt_eid("run", &["run:0"], &text);
    index.insert(
        rid,
        Located {
            kind: TargetKind::Run,
            node,
            text_spans: spans,
            parent_paragraph: Some(pid.clone()),
        },
    );
}

/// Index a top-level `text:span` (mirror of `parse_content_element`'s `span` arm).
fn index_span_paragraph_node<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    let text = odt_span_text(node);
    if text.is_empty() {
        return;
    }
    let spans = collect_text_spans(node);
    let pid = odt_eid("paragraph", &["para:0"], &text);
    index.insert(
        pid.clone(),
        Located {
            kind: TargetKind::Paragraph,
            node,
            text_spans: spans.clone(),
            parent_paragraph: None,
        },
    );
    let rid = odt_eid("run", &["run:0"], &text);
    index.insert(
        rid,
        Located {
            kind: TargetKind::Run,
            node,
            text_spans: spans,
            parent_paragraph: Some(pid.clone()),
        },
    );
}

/// Index an ODT `table:table` (mirror of `parse_table` + `parse_table_cell`).
/// The table id is minted only when it has ≥1 row with ≥1 cell (reader quirk).
fn index_table_node<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    let mut rows: Vec<&'a XmlNode> = Vec::new();
    odt_collect_rows(node, &mut rows);
    if rows.is_empty() {
        return;
    }
    let tid = odt_eid("table", &["table:0"], "");
    index.insert(
        tid,
        Located {
            kind: TargetKind::Table,
            node,
            text_spans: Vec::new(),
            parent_paragraph: None,
        },
    );
    for row in rows {
        if let XmlNode::Element { children, .. } = row {
            for child in children {
                if let XmlNode::Element { name, .. } = child {
                    if name.local_name == "table-cell" {
                        odt_index_table_cell(child, index);
                    }
                }
            }
        }
    }
}

/// Collect qualifying rows (≥1 direct `table:table-cell` child), recursing
/// through `table-body`/`table-row-set` (mirror of `odt.rs::walk_table_rows`).
fn odt_collect_rows<'a>(node: &'a XmlNode, out: &mut Vec<&'a XmlNode>) {
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "table-row" {
                    let has_cell = if let XmlNode::Element { children: rc, .. } = child {
                        rc.iter().any(|c| {
                            matches!(c, XmlNode::Element { name, .. } if name.local_name == "table-cell")
                        })
                    } else {
                        false
                    };
                    if has_cell {
                        out.push(child);
                    }
                } else if name.local_name == "table-body" || name.local_name == "table-row-set" {
                    odt_collect_rows(child, out);
                }
            }
        }
    }
}

/// Index an ODT `table:table-cell` (degenerate `cell:0` id) + its content.
fn odt_index_table_cell<'a>(cell: &'a XmlNode, index: &mut Index<'a>) {
    let cid = odt_eid("cell", &["cell:0"], "");
    index.insert(
        cid,
        Located {
            kind: TargetKind::TableCell,
            node: cell,
            text_spans: collect_text_spans(cell),
            parent_paragraph: None,
        },
    );
    if let XmlNode::Element { children, .. } = cell {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "p" {
                    index_paragraph_node(child, index);
                } else if name.local_name == "table" {
                    index_table_node(child, index);
                }
            }
        }
    }
}

/// Index an ODT `text:list` (mirror of `parse_list`).
fn index_list_node<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    let has_item = if let XmlNode::Element { children, .. } = node {
        children
            .iter()
            .any(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "list-item"))
    } else {
        false
    };
    if !has_item {
        return;
    }
    let lid = odt_eid("list", &["list:0"], "");
    index.insert(
        lid,
        Located {
            kind: TargetKind::List,
            node,
            text_spans: Vec::new(),
            parent_paragraph: None,
        },
    );
    odt_index_list_items(node, index);
}

/// Index the `text:list-item` children of a list (items only, no list id).
fn odt_index_list_items<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "list-item" {
                    odt_index_list_item(child, index);
                }
            }
        }
    }
}

/// Index an ODT `text:list-item` (mirror of `parse_list_item`): nested-list
/// items first, then the parent item (only when it has ≥1 `text:p` child).
fn odt_index_list_item<'a>(li: &'a XmlNode, index: &mut Index<'a>) {
    let mut sample = String::new();
    let mut has_content = false;
    if let XmlNode::Element { children, .. } = li {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "p" {
                    let tc = index_paragraph_node(child, index);
                    if !has_content {
                        sample = tc;
                        has_content = true;
                    }
                } else if name.local_name == "list" {
                    // Nested list: index its items only (the reader discards the
                    // nested list's own id).
                    odt_index_list_items(child, index);
                }
            }
        }
    }
    if has_content {
        let iid = odt_eid("listitem", &["item:0"], &sample);
        index.insert(
            iid,
            Located {
                kind: TargetKind::ListItem,
                node: li,
                text_spans: collect_text_spans(li),
                parent_paragraph: None,
            },
        );
    }
}

/// Top-level ODT index entry: walk the first `office:text`.
fn index_odt<'a>(doc: &'a XmlDocument, index: &mut Index<'a>) {
    if let Some(XmlNode::Element { children, .. }) = odt_find_body_text(&doc.root) {
        for child in children {
            index_odt_content(child, index);
        }
    }
}

/// Mirror of `odt.rs::parse_content_element` for one node (index + recurse).
fn index_odt_content<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    if let XmlNode::Element { name, .. } = node {
        match name.local_name.as_str() {
            "p" => {
                index_paragraph_node(node, index);
            }
            "table" => index_table_node(node, index),
            "list" => index_list_node(node, index),
            "section" => {
                if let XmlNode::Element { children, .. } = node {
                    for child in children {
                        index_odt_content(child, index);
                    }
                }
            }
            "h" => index_hyperlink_node(node, index),
            "span" => index_span_paragraph_node(node, index),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Shared DOM helpers
// ---------------------------------------------------------------------------

/// First attribute value whose local name matches `local` (any prefix).
fn dom_attr<'b>(node: &'b XmlNode, local: &str) -> Option<&'b str> {
    if let XmlNode::Element { attributes, .. } = node {
        for (k, v) in attributes {
            if k.local_name == local {
                return Some(v.as_str());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// ODS mirrored walk
// ---------------------------------------------------------------------------

/// ODS row id: `from_content_hash("sheet_row", &["row:{ri}"], "")`.
fn ods_row_id(ri: usize) -> String {
    gp_core::ir::ElementId::from_content_hash("sheet_row", &[&format!("row:{ri}")], "")
        .as_str()
        .to_string()
}

fn ods_cell_id(ri: usize, ci: usize) -> String {
    gp_core::ir::ElementId::from_content_hash("sheet_cell", &[&format!("row:{ri}:col:{ci}")], "")
        .as_str()
        .to_string()
}

/// Mirror of `ods.rs::find_spreadsheet_root` — first `office:spreadsheet`.
fn ods_find_root(node: &XmlNode) -> Option<&XmlNode> {
    if let XmlNode::Element { name, .. } = node {
        if name.local_name == "spreadsheet" && name.prefix.as_deref() == Some("office") {
            return Some(node);
        }
    }
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let Some(f) = ods_find_root(c) {
                return Some(f);
            }
        }
    }
    None
}

/// `table:number-columns-repeated` for a cell (local-name match, default 1).
fn ods_columns_repeated(cell: &XmlNode) -> usize {
    dom_attr(cell, "number-columns-repeated")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(1)
}

/// Mirror of `ods.rs::parse_row`: index the row (id `row:{ri}`) and each cell
/// (id `row:{ri}:col:{ci}`), advancing `ci` by `number-columns-repeated` and by
/// 1 for covered/empty cells.  Returns true if the row had ≥1 cell (reader mints
/// no row for an empty row, so `ri` must not advance).
fn ods_index_row<'a>(row: &'a XmlNode, ri: usize, index: &mut Index<'a>) -> bool {
    let mut ci = 0usize;
    let mut cell_count = 0usize;
    if let XmlNode::Element { children, .. } = row {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "table-cell" {
                    let cid = ods_cell_id(ri, ci);
                    index.insert(
                        cid,
                        Located {
                            kind: TargetKind::SheetCell,
                            node: child,
                            text_spans: collect_text_spans(child),
                            parent_paragraph: None,
                        },
                    );
                    cell_count += 1;
                    ci += ods_columns_repeated(child);
                } else if name.local_name == "covered-cell" || name.local_name == "empty-cell" {
                    ci += 1;
                }
            }
        }
    }
    if cell_count == 0 {
        return false;
    }
    let rid = ods_row_id(ri);
    index.insert(
        rid,
        Located {
            kind: TargetKind::SheetRow,
            node: row,
            text_spans: Vec::new(),
            parent_paragraph: None,
        },
    );
    true
}

/// Mirror of `ods.rs::parse_tbody`: rows use a *local* `ri` starting at 0 (which
/// can collide with direct sheet rows — first-wins).  Returns the number of rows
/// indexed so the caller can advance its own `ri`.
fn ods_index_tbody<'a>(node: &'a XmlNode, index: &mut Index<'a>) -> usize {
    let mut ri = 0usize;
    let mut count = 0usize;
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "table-row" {
                    if ods_index_row(child, ri, index) {
                        ri += 1;
                        count += 1;
                    }
                } else if name.local_name == "table-row-set" {
                    let n = ods_index_tbody(child, index);
                    ri += n;
                    count += n;
                }
                // table-covered-cells → merges only, no cells to index.
            }
        }
    }
    count
}

/// ODS index entry: walk every direct `table:table` of the first
/// `office:spreadsheet`.  Sheet ids (reader scheme `sheet:{si}`) are indexed
/// for **qualifying** sheets only — the mirror of the reader's `parse_sheet`
/// acceptance (a sheet enters the IR iff it has ≥1 row; see
/// [`ods_sheet_has_rows`]) — because `si` counts pushed (qualifying) sheets.
/// Row/cell ids mirror the reader's per-sheet `ri`.
fn index_ods<'a>(doc: &'a XmlDocument, index: &mut Index<'a>) {
    if let Some(XmlNode::Element { children, .. }) = ods_find_root(&doc.root) {
        let mut si = 0usize;
        for sheet in children {
            let is_sheet = matches!(sheet, XmlNode::Element { name, .. }
                if name.local_name == "table" && name.prefix.as_deref() == Some("table"));
            if !is_sheet {
                continue;
            }
            if ods_sheet_has_rows(sheet) {
                let sid = gp_core::ir::ElementId::from_content_hash(
                    "sheet",
                    &[&format!("sheet:{si}")],
                    "",
                )
                .as_str()
                .to_string();
                index.insert(
                    sid,
                    Located {
                        kind: TargetKind::Sheet,
                        node: sheet,
                        text_spans: Vec::new(),
                        parent_paragraph: None,
                    },
                );
                si += 1;
            }
            let mut ri = 0usize;
            if let XmlNode::Element { children: sc, .. } = sheet {
                for child in sc {
                    if let XmlNode::Element { name, .. } = child {
                        if name.local_name == "table-row" {
                            if ods_index_row(child, ri, index) {
                                ri += 1;
                            }
                        } else if name.local_name == "table-body" {
                            let n = ods_index_tbody(child, index);
                            ri += n;
                        }
                        // table-column pseudo-cells and covered-cells are not
                        // indexed (documented limitation).
                    }
                }
            }
        }
    }
}

/// One row slot of a sheet in the reader's `rows` vector order: a qualifying
/// `table:table-row` (direct or via `table:table-body`/`table:table-row-set`),
/// or a `table:table-column` pseudo-row position (the reader pushes one
/// pseudo-row — `row:0` with `0..n` value-less cells — per `table:table-column`
/// child whose `number-columns-repeated` parses; those have no DOM node).
enum RowSlot<'a> {
    Real(&'a XmlNode),
    Pseudo { columns: usize },
}

/// Whether a `table:table` yields a `Sheet` in the reader IR — the mirror of
/// `ods.rs::parse_sheet`'s `rows.is_empty()` acceptance: ≥1 row slot, i.e. ≥1
/// qualifying `table:table-row` (≥1 direct `table:table-cell` child; direct
/// rows or via `table:table-body`/`table:table-row-set`) **or** ≥1
/// `table:table-column` with a parseable `number-columns-repeated` (which
/// mints the pseudo-row).
fn ods_sheet_has_rows(sheet: &XmlNode) -> bool {
    !ods_sheet_row_slots(sheet).is_empty()
}

/// A row qualifies for the IR when it has ≥1 direct `table:table-cell` child
/// (mirror of `ods.rs::parse_row`'s `cells.is_empty()` refusal).
fn ods_row_has_cell(row: &XmlNode) -> bool {
    if let XmlNode::Element { children, .. } = row {
        return children.iter().any(
            |c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "table-cell"),
        );
    }
    false
}

/// The sheet's row slots in reader order: the sheet's direct children walked
/// in document order, mirroring `ods.rs::parse_sheet` — qualifying
/// `table:table-row` → [`RowSlot::Real`]; `table:table-body` → its rows
/// appended at the body's position (recursing through `table:table-row-set`,
/// mirroring `parse_tbody`); `table:table-column` with a parseable
/// `number-columns-repeated` → [`RowSlot::Pseudo`].  `table-covered-cells`
/// (merges only) and sheet-level `table-row-set` (ignored by the reader) are
/// skipped.  Indexing into this list is the `row` coordinate of
/// `docx_set_table_cell`/`set_cell_comment` — it matches the reader's `rows`
/// vector order and sidesteps the reader's local-`ri` collision for
/// `table:table-body` rows.
fn ods_sheet_row_slots<'a>(sheet: &'a XmlNode) -> Vec<RowSlot<'a>> {
    let mut out = Vec::new();
    if let XmlNode::Element { children, .. } = sheet {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "table-row" {
                    if ods_row_has_cell(child) {
                        out.push(RowSlot::Real(child));
                    }
                } else if name.local_name == "table-body" {
                    ods_tbody_row_slots(child, &mut out);
                } else if name.local_name == "table-column" {
                    if let Some(n) = dom_attr(child, "number-columns-repeated")
                        .and_then(|s| s.parse::<usize>().ok())
                    {
                        out.push(RowSlot::Pseudo { columns: n });
                    }
                }
            }
        }
    }
    out
}

/// `table:table-body` row slots: direct `table:table-row` + `table:table-row-set`
/// recursion (mirror of `ods.rs::parse_tbody`).
fn ods_tbody_row_slots<'a>(node: &'a XmlNode, out: &mut Vec<RowSlot<'a>>) {
    if let XmlNode::Element { children, .. } = node {
        for child in children {
            if let XmlNode::Element { name, .. } = child {
                if name.local_name == "table-row" {
                    if ods_row_has_cell(child) {
                        out.push(RowSlot::Real(child));
                    }
                } else if name.local_name == "table-row-set" {
                    ods_tbody_row_slots(child, out);
                }
            }
        }
    }
}

/// Rows the reader AND the coordinate layer both drop: `table:table-row`
/// elements with zero direct `table:table-cell` children.  `ods.rs::parse_row`
/// refuses them (`cells.is_empty()`) and [`ods_sheet_row_slots`] skips them
/// (via [`ods_row_has_cell`]), so they appear in neither the reader IR nor the
/// slot list.  The common source is a full-width multi-row merge: every row
/// below the master is reduced to `<table:covered-table-cell/>` placeholders.
/// Because the slot list omits them, every A1/slot row coordinate at or below a
/// dropped row misaddresses by one — a silent INV-2 violation.  The slot-
/// coordinate ops (`merge_cells`/`unmerge_cells`/`write_formula`/
/// `set_cell_comment`/`docx_set_table_cell`) refuse when the target sheet holds
/// any such row rather than misaddress.  (`set_cell_value` is exempt: it is
/// ID-addressed through the reader-mirroring index, which drops the same rows
/// consistently — see `plan_set_cell_value`.)
///
/// Returns the 1-based DOM row numbers (document order over all
/// `table:table-row` elements, mirroring the [`ods_sheet_row_slots`] walk incl.
/// `table:table-body`/`table:table-row-set` recursion; `table:table-column`
/// pseudo-rows are not numbered).
fn ods_fully_covered_rows(sheet: &XmlNode) -> Vec<usize> {
    let mut out = Vec::new();
    let mut dom_row = 0usize;
    if let XmlNode::Element { children, .. } = sheet {
        ods_sheet_covered_rows(children, &mut out, &mut dom_row);
    }
    out
}

/// Sheet-level row walk for [`ods_fully_covered_rows`]: direct `table:table-row`
/// (numbered + qualification-checked) and `table:table-body` (recursed),
/// mirroring [`ods_sheet_row_slots`].  `table:table-column` (pseudo-row),
/// `table:covered-cells` and sheet-level `table:table-row-set` are not numbered
/// rows (the reader ignores the last two here).
fn ods_sheet_covered_rows(children: &[XmlNode], out: &mut Vec<usize>, dom_row: &mut usize) {
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            if name.local_name == "table-row" {
                *dom_row += 1;
                if !ods_row_has_cell(child) {
                    out.push(*dom_row);
                }
            } else if name.local_name == "table-body" {
                if let XmlNode::Element { children: cc, .. } = child {
                    ods_tbody_covered_rows(cc, out, dom_row);
                }
            }
        }
    }
}

/// `table:table-body` / `table:table-row-set` row walk for
/// [`ods_fully_covered_rows`], mirroring [`ods_tbody_row_slots`].
fn ods_tbody_covered_rows(children: &[XmlNode], out: &mut Vec<usize>, dom_row: &mut usize) {
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            if name.local_name == "table-row" {
                *dom_row += 1;
                if !ods_row_has_cell(child) {
                    out.push(*dom_row);
                }
            } else if name.local_name == "table-row-set" {
                if let XmlNode::Element { children: cc, .. } = child {
                    ods_tbody_covered_rows(cc, out, dom_row);
                }
            }
        }
    }
}

/// Whether every direct `table:table-cell` of `row` lies within the 0-based
/// inclusive column span `[c0, c1]` — i.e. a merge over that span would leave the
/// row with zero value cells (a fully-covered row the reader/coordinate layer
/// drop).  Cell widths account for `number-columns-repeated`; covered/empty
/// placeholders advance the column cursor without counting as value cells.  A row
/// with no `table:table-cell` at all is already fully covered (`true`).
fn ods_row_would_be_fully_covered(row: &XmlNode, c0: usize, c1: usize) -> bool {
    let XmlNode::Element { children, .. } = row else {
        return true;
    };
    let mut ci = 0usize;
    let mut saw_cell = false;
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            if name.local_name == "table-cell" {
                saw_cell = true;
                let rep = ods_columns_repeated(child);
                // The cell occupies columns ci..ci+rep-1.  It survives a merge
                // over [c0, c1] only if it lies wholly outside that span.
                if ci < c0 || ci + rep - 1 > c1 {
                    return false;
                }
                ci += rep;
            } else if name.local_name == "covered-table-cell" || name.local_name == "covered-cell" {
                ci += ods_columns_repeated(child);
            } else if name.local_name == "empty-cell" {
                ci += 1;
            }
        }
    }
    saw_cell
}

/// The `ODF-E-022` refusal shared by every slot-coordinate op whose target sheet
/// contains fully-covered row(s) (see [`ods_fully_covered_rows`]).
fn ods_fully_covered_sheet_refusal(
    sheet_name: &str,
    op_name: &str,
    odf_type: &str,
    rows: &[usize],
) -> Diagnostic {
    let list = rows
        .iter()
        .map(|r| r.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    not_applicable(
        op_name,
        odf_type,
        &format!(
            "sheet `{}` contains fully-covered row(s) at DOM row(s) [{}]: the ODS coordinate layer (mirroring the reader) skips them, so A1/slot coordinates at or below them would misaddress — v1 refuses rather than silently misaddress (INV-2)",
            sheet_name, list
        ),
    )
}

/// The result of a positional `(row, col)` cell lookup.
enum CellLookup<'a> {
    /// The coordinate addresses a real `table:table-cell` DOM node.
    Found(&'a XmlNode),
    /// The row coordinate is a `table:table-column` pseudo-row position and
    /// `col` falls within that pseudo-row's `0..columns` — present in the
    /// reader IR, but with no DOM node to patch.
    PseudoRow,
    /// The coordinate addresses nothing (row out of range, col beyond the
    /// row's cells, or swallowed by `number-columns-repeated`).
    NotFound,
}

/// Locate the `(row, col)` cell of a sheet positionally: the `row`-th slot of
/// [`ods_sheet_row_slots`] × the `col`-th column reached by the reader's `ci`
/// walk (advance by `number-columns-repeated` per cell, by 1 per
/// covered/empty cell — mirror of `ods.rs::parse_row`).
fn ods_lookup_cell(sheet: &XmlNode, row: usize, col: usize) -> CellLookup<'_> {
    let slots = ods_sheet_row_slots(sheet);
    match slots.get(row) {
        None => CellLookup::NotFound,
        Some(RowSlot::Pseudo { columns }) => {
            if col < *columns {
                CellLookup::PseudoRow
            } else {
                CellLookup::NotFound
            }
        }
        Some(RowSlot::Real(row_node)) => {
            let XmlNode::Element { children, .. } = row_node else {
                return CellLookup::NotFound;
            };
            let mut ci = 0usize;
            for child in children {
                if let XmlNode::Element { name, .. } = child {
                    if name.local_name == "table-cell" {
                        if ci == col {
                            return CellLookup::Found(child);
                        }
                        ci += ods_columns_repeated(child);
                    } else if name.local_name == "covered-cell" || name.local_name == "empty-cell" {
                        ci += 1;
                    }
                    if ci > col {
                        return CellLookup::NotFound;
                    }
                }
            }
            CellLookup::NotFound
        }
    }
}

/// The honest refusal for a `(row, col)` coordinate that [`ods_lookup_cell`]
/// did not locate: a `table:table-column` pseudo-row position (`ODF-E-021`,
/// "present in IR but no matching DOM node") versus an address-nothing
/// coordinate (`ODF-E-022`, out of range or swallowed by
/// `number-columns-repeated`).
fn ods_cell_addressing_refusal(
    lookup: &CellLookup,
    row: usize,
    col: usize,
    op_name: &str,
    odf_type: &str,
    target: &str,
) -> Diagnostic {
    match lookup {
        CellLookup::PseudoRow => Diagnostic::new(
            "ODF-E-021",
            Severity::Error,
            format!(
                "element target `{}` is not resolvable in {} content.xml: {} (row {}, col {}) is present in IR but no matching DOM node (table:table-column pseudo-cell)",
                target, odf_type, op_name, row, col
            ),
        ),
        _ => not_applicable(
            op_name,
            odf_type,
            &format!(
                "{} (row {}, col {}) addresses no cell in the sheet (out of range or swallowed by number-columns-repeated)",
                target, row, col
            ),
        ),
    }
}

// ---------------------------------------------------------------------------
// ODP mirrored walk
// ---------------------------------------------------------------------------

/// Mirror of `odp.rs::find_pres` — first `office:presentation`.
fn odp_find_pres(node: &XmlNode) -> Option<&XmlNode> {
    if let XmlNode::Element { name, .. } = node {
        if name.local_name == "presentation" && name.prefix.as_deref() == Some("office") {
            return Some(node);
        }
    }
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let Some(f) = odp_find_pres(c) {
                return Some(f);
            }
        }
    }
    None
}

/// Whether `node` is a `draw:page` element.
fn odp_is_page(node: &XmlNode) -> bool {
    matches!(node, XmlNode::Element { name, .. }
        if name.local_name == "page" && name.prefix.as_deref() == Some("draw"))
}

/// Whether `node` is a recognized ODP drawing shape — exactly the set
/// `odp.rs::parse_element` accepts (prefix `draw`, local name in this list).
/// Shared by the mirrored index walk and the tagged-id aliasing pass so the two
/// walks recognize the same nodes in the same order.
fn odp_is_shape(node: &XmlNode) -> bool {
    matches!(node, XmlNode::Element { name, .. }
    if name.prefix.as_deref() == Some("draw")
        && matches!(
            name.local_name.as_str(),
            "frame" | "rect" | "text" | "text-box" | "image" | "circle" | "line" | "connector"
        ))
}

/// ODP shape ids are kind-degenerate: `from_content_hash(local_name, &[], "")`,
/// so every `draw:text-box` on a slide shares one id (first-wins).
fn odp_index_shape<'a>(node: &'a XmlNode, index: &mut Index<'a>) {
    if !odp_is_shape(node) {
        return;
    }
    let XmlNode::Element { name, .. } = node else {
        return;
    };
    let sid = gp_core::ir::ElementId::from_content_hash(&name.local_name, &[], "")
        .as_str()
        .to_string();
    index.insert(
        sid,
        Located {
            kind: TargetKind::Shape,
            node,
            text_spans: collect_text_spans(node),
            parent_paragraph: None,
        },
    );
}

/// ODP index entry: walk direct `draw:page` children of the first
/// `office:presentation`, indexing each page under the reader's slide id
/// (`from_content_hash("slide", &["slide:{si}"], "")` — the mirror of
/// `odp.rs::build_presentation`, which pushes one `Slide` per recognized page,
/// `si` counting pages) and each page's direct recognized shapes.
fn index_odp<'a>(doc: &'a XmlDocument, index: &mut Index<'a>) {
    if let Some(XmlNode::Element { children, .. }) = odp_find_pres(&doc.root) {
        let mut si = 0usize;
        for page in children {
            if !odp_is_page(page) {
                continue;
            }
            let slid =
                gp_core::ir::ElementId::from_content_hash("slide", &[&format!("slide:{si}")], "")
                    .as_str()
                    .to_string();
            index.insert(
                slid,
                Located {
                    kind: TargetKind::Slide,
                    node: page,
                    text_spans: Vec::new(),
                    parent_paragraph: None,
                },
            );
            si += 1;
            if let XmlNode::Element { children: pc, .. } = page {
                for shape in pc {
                    odp_index_shape(shape, index);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tagged-id aliasing — make the ids `stichos inspect` surfaces resolvable
// ---------------------------------------------------------------------------

/// Alias the *tagged* element ids that `stichos inspect` surfaces (minted by
/// `gp_core::ir_convert`) onto the located DOM nodes already indexed under the
/// reader's content-anchored ids, so an id copied straight from `inspect`
/// resolves.  ODS sheets, ODS cells, ODP slides, and ODP shapes are patch
/// targets; ODT/ODS rows are not op targets and are merely added to the
/// membership set (see [`collect_ir_ids`]) for a precise `ODF-E-021` reason.
fn alias_ir_tagged_ids<'a>(
    package: &OdfPackage,
    odf_type: &str,
    doc: &'a XmlDocument,
    index: &mut Index<'a>,
) {
    match odf_type {
        "ods" => alias_ods_ids(package, doc, index),
        "odp" => alias_odp_ids(package, doc, index),
        _ => {}
    }
}

/// Alias ODS *tagged* ids (derived exactly as `gp_core::ir_convert` does, so an
/// id copied straight from `stichos inspect` resolves): sheet ids
/// (`sheet:{si}`) onto the qualifying sheet's DOM node, and cell ids
/// (`cell:{row},{col}`) onto the real cell's DOM node.  A real cell's reader id
/// is `ods_cell_id(row, col)`, which the mirrored index holds; a
/// `table:table-column` pseudo-cell's reader id has an empty path and is
/// absent, so it gets no alias (honest `ODF-E-021`).  The IR sheet ↔ DOM sheet
/// correspondence is positional: the reader pushes one `Sheet` per qualifying
/// `table:table` in document order (`si` counts pushed sheets), so the k-th IR
/// sheet is the k-th qualifying DOM sheet — if the walks ever diverge, the
/// extra element is skipped rather than aliased to a wrong node.
fn alias_ods_ids<'a>(package: &OdfPackage, doc: &'a XmlDocument, index: &mut Index<'a>) {
    let Some(rr) = read_ods(package).ok() else {
        return;
    };
    let Ok(ss) = serde_json::from_slice::<Spreadsheet>(&rr.ir) else {
        return;
    };
    let mut qualifying: Vec<&'a XmlNode> = Vec::new();
    if let Some(XmlNode::Element { children, .. }) = ods_find_root(&doc.root) {
        for child in children {
            let is_sheet = matches!(child, XmlNode::Element { name, .. }
                if name.local_name == "table" && name.prefix.as_deref() == Some("table"));
            if is_sheet && ods_sheet_has_rows(child) {
                qualifying.push(child);
            }
        }
    }
    let mut aliases: Vec<(String, Located<'a>)> = Vec::new();
    for (si, sheet) in ss.sheets.iter().enumerate() {
        if let Some(node) = qualifying.get(si) {
            let tagged = gp_core::ir::ElementId::derive("sheet", &[&format!("sheet:{si}")], sheet)
                .as_str()
                .to_string();
            aliases.push((
                tagged,
                Located {
                    kind: TargetKind::Sheet,
                    node,
                    text_spans: Vec::new(),
                    parent_paragraph: None,
                },
            ));
        }
        for row in &sheet.rows {
            for cell in &row.cells {
                let Some(loc) = index.get(cell.id.as_str()) else {
                    continue;
                };
                let tag = format!("cell:{},{}", cell.row, cell.col);
                let tagged = gp_core::ir::ElementId::derive("sheet_cell", &[&tag], cell)
                    .as_str()
                    .to_string();
                aliases.push((tagged, loc.clone()));
            }
        }
    }
    for (id, loc) in aliases {
        index.insert(id, loc);
    }
}

/// Alias ODP tagged ids to the DOM nodes of the matching slides and shapes:
/// slide ids (`slide:{si}`) onto each `draw:page`, and shape ids
/// (`shape:{kind}`, derived exactly as `ir_convert::build_slide_node` does)
/// onto the DOM node of the matching shape.  The reader mints one `Slide` per
/// recognized `draw:page` child in document order, and [`index_odp`] walks the
/// same children with the same recognition predicate ([`odp_is_shape`]), so the
/// n-th IR slide is the n-th `draw:page` and the n-th IR element of a slide
/// corresponds to the n-th recognized DOM shape of that page.  Both sides are
/// bounded: if the walks ever diverge, the extra element is skipped rather than
/// aliased to a wrong node.
fn alias_odp_ids<'a>(package: &OdfPackage, doc: &'a XmlDocument, index: &mut Index<'a>) {
    let Some(rr) = read_odp(package).ok() else {
        return;
    };
    let Ok(pres) = serde_json::from_slice::<Presentation>(&rr.ir) else {
        return;
    };
    let mut aliases: Vec<(String, Located<'a>)> = Vec::new();
    if let Some(XmlNode::Element { children, .. }) = odp_find_pres(&doc.root) {
        let mut pages = children.iter().filter(|c| odp_is_page(c));
        for (si, slide) in pres.slides.iter().enumerate() {
            let Some(page) = pages.next() else {
                break;
            };
            let tagged_slide =
                gp_core::ir::ElementId::derive("slide", &[&format!("slide:{si}")], slide)
                    .as_str()
                    .to_string();
            aliases.push((
                tagged_slide,
                Located {
                    kind: TargetKind::Slide,
                    node: page,
                    text_spans: Vec::new(),
                    parent_paragraph: None,
                },
            ));
            let XmlNode::Element { children: pc, .. } = page else {
                continue;
            };
            let shapes: Vec<&XmlNode> = pc.iter().filter(|c| odp_is_shape(c)).collect();
            for (j, el) in slide.elements.iter().enumerate() {
                let Some(dom_node) = shapes.get(j).copied() else {
                    continue;
                };
                let tagged = gp_core::ir::ElementId::derive(
                    "shape",
                    &[&format!("shape:{}", el.kind_str())],
                    el,
                )
                .as_str()
                .to_string();
                aliases.push((
                    tagged,
                    Located {
                        kind: TargetKind::Shape,
                        node: dom_node,
                        text_spans: collect_text_spans(dom_node),
                        parent_paragraph: None,
                    },
                ));
            }
        }
    }
    for (id, loc) in aliases {
        index.insert(id, loc);
    }
}

// ---------------------------------------------------------------------------
// IR membership set (for distinguishing "unknown id" from "no DOM match")
// ---------------------------------------------------------------------------

/// Run the reader for `odf_type` and collect every IR element id.  Reader or
/// decode failure degrades to an empty set (resolution then relies on the index
/// alone, reporting "unknown element id").
fn collect_ir_ids(package: &OdfPackage, odf_type: &str) -> HashSet<String> {
    let mut ids = HashSet::new();
    match odf_type {
        "odt" => {
            if let Ok(rr) = read_odt(package) {
                if let Ok(doc) = serde_json::from_slice::<Document>(&rr.ir) {
                    for section in &doc.sections {
                        for item in &section.items {
                            collect_doc_item_ids(item, &mut ids);
                        }
                    }
                }
            }
        }
        "ods" => {
            if let Ok(rr) = read_ods(package) {
                if let Ok(ss) = serde_json::from_slice::<Spreadsheet>(&rr.ir) {
                    for (si, sheet) in ss.sheets.iter().enumerate() {
                        ids.insert(sheet.id.as_str().to_string());
                        ids.insert(
                            gp_core::ir::ElementId::derive(
                                "sheet",
                                &[&format!("sheet:{}", si)],
                                sheet,
                            )
                            .as_str()
                            .to_string(),
                        );
                        for (ri, row) in sheet.rows.iter().enumerate() {
                            ids.insert(row.id.as_str().to_string());
                            ids.insert(
                                gp_core::ir::ElementId::derive(
                                    "sheet_row",
                                    &[&format!("row:{}", ri)],
                                    row,
                                )
                                .as_str()
                                .to_string(),
                            );
                            for cell in &row.cells {
                                ids.insert(cell.id.as_str().to_string());
                                let tag = format!("cell:{},{}", cell.row, cell.col);
                                ids.insert(
                                    gp_core::ir::ElementId::derive("sheet_cell", &[&tag], cell)
                                        .as_str()
                                        .to_string(),
                                );
                            }
                        }
                    }
                }
            }
        }
        "odp" => {
            if let Ok(rr) = read_odp(package) {
                if let Ok(pres) = serde_json::from_slice::<Presentation>(&rr.ir) {
                    for (si, slide) in pres.slides.iter().enumerate() {
                        ids.insert(slide.id.as_str().to_string());
                        ids.insert(
                            gp_core::ir::ElementId::derive(
                                "slide",
                                &[&format!("slide:{}", si)],
                                slide,
                            )
                            .as_str()
                            .to_string(),
                        );
                        for el in &slide.elements {
                            ids.insert(el.id.as_str().to_string());
                            ids.insert(
                                gp_core::ir::ElementId::derive(
                                    "shape",
                                    &[&format!("shape:{}", el.kind_str())],
                                    el,
                                )
                                .as_str()
                                .to_string(),
                            );
                        }
                    }
                }
            }
        }
        _ => {}
    }
    ids
}

fn collect_doc_item_ids(item: &SectionItem, ids: &mut HashSet<String>) {
    match item {
        SectionItem::Paragraph(p) => {
            ids.insert(p.id.as_str().to_string());
            for r in &p.runs {
                ids.insert(r.id.as_str().to_string());
            }
        }
        SectionItem::Table(t) => {
            ids.insert(t.id.as_str().to_string());
            for row in &t.rows {
                for cell in &row.cells {
                    ids.insert(cell.id.as_str().to_string());
                    for c in &cell.contents {
                        collect_doc_item_ids(c, ids);
                    }
                }
            }
        }
        SectionItem::List(l) => {
            ids.insert(l.id.as_str().to_string());
            for it in &l.items {
                ids.insert(it.id.as_str().to_string());
                for c in &it.content {
                    collect_doc_item_ids(c, ids);
                }
            }
        }
        SectionItem::Drawing(d) => {
            ids.insert(d.id.as_str().to_string());
        }
    }
}

// ---------------------------------------------------------------------------
// Planning — routing, resolution, and per-op planners
// ---------------------------------------------------------------------------

/// Resolve an element id to its first located target, or refuse with `ODF-E-021`.
///
/// The index holds both the reader's content-anchored ids and the *tagged* ids
/// that `stichos inspect` surfaces (aliased onto the same located node), so an id
/// copied from `inspect` resolves.  When resolution fails, the reason is made
/// precise against `ir_ids` — the reader's IR membership set, which spans both id
/// schemes: "unknown element id" if the id was never in the IR, versus "id present
/// in IR but no matching DOM node" if it is known but neither the mirrored walk
/// nor the aliasing produced a patch-target DOM node (e.g. an ODS
/// `table:table-column` pseudo-cell, or a non-target row/sheet/slide).
fn resolve<'a>(
    index: &Index<'a>,
    ir_ids: &HashSet<String>,
    id: &str,
    odf_type: &str,
) -> Result<Located<'a>, Vec<Diagnostic>> {
    if let Some(loc) = index.get(id).cloned() {
        return Ok(loc);
    }
    let reason = if !ir_ids.is_empty() && !ir_ids.contains(id) {
        "unknown element id"
    } else {
        "id present in IR but no matching DOM node"
    };
    Err(vec![Diagnostic::new(
        "ODF-E-021",
        Severity::Error,
        format!(
            "element target `{}` is not resolvable in {} content.xml: {}",
            id, odf_type, reason
        ),
    )])
}

/// The snake_case serde name of a `PatchOp` (read back from its serialized tag).
fn op_name(op: &PatchOp) -> String {
    serde_json::to_value(op)
        .ok()
        .and_then(|v| v.get("op").and_then(|o| o.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".to_string())
}

/// The target element id of an op (for `changed_element_ids`), if it has one.
/// `set_style` (no element target — it edits `styles.xml`), `set_cell_comment`
/// and the W6.4-B sheet/formula/merge ops (sheet-name/cell-ref/range
/// addressing, not IR element ids) have none.
fn op_target_id(op: &PatchOp) -> Option<String> {
    match op {
        PatchOp::ReplaceText { elem, .. } => Some(elem.as_str().to_string()),
        PatchOp::Delete { elem } => Some(elem.as_str().to_string()),
        PatchOp::SetRunProps { elem, .. } => Some(elem.as_str().to_string()),
        PatchOp::SetCellValue { cell, .. } => Some(cell.as_str().to_string()),
        PatchOp::DocxAddParagraph { anchor, .. } => Some(anchor.as_str().to_string()),
        PatchOp::DocxSetTableCell { table, .. } => Some(table.as_str().to_string()),
        PatchOp::AssignStyle { elem, .. } => Some(elem.as_str().to_string()),
        PatchOp::SetShapeProps { shape_id, .. } => Some(shape_id.clone()),
        PatchOp::SetSlideText { shape_id, .. } => Some(shape_id.clone()),
        _ => None,
    }
}

/// `ODF-E-020` — op variant not supported for any ODF format.
fn unsupported(name: &str, odf_type: &str) -> Diagnostic {
    Diagnostic::new(
        "ODF-E-020",
        Severity::Error,
        format!(
            "patch op `{}` is not supported for {} (INV-2 honest rejection)",
            name, odf_type
        ),
    )
}

/// `ODF-E-022` — op operand not applicable to this format/element.
fn not_applicable(name: &str, odf_type: &str, reason: &str) -> Diagnostic {
    Diagnostic::new(
        "ODF-E-022",
        Severity::Error,
        format!(
            "patch op `{}` operand not applicable to {}: {}",
            name, odf_type, reason
        ),
    )
}

/// The byte span of any XML node (element, text, comment, cdata, PI).
fn node_span(node: &XmlNode) -> ByteSpan {
    match node {
        XmlNode::Element { span, .. }
        | XmlNode::Text { span, .. }
        | XmlNode::Comment { span, .. }
        | XmlNode::CData { span, .. }
        | XmlNode::ProcessingInstruction { span, .. } => span.clone(),
    }
}

/// Defensive guard: structural roots that must never be deleted (the mirrored
/// walk never indexes them, so this is belt-and-braces + unit-testable).
fn is_structural_root(node: &XmlNode) -> bool {
    if let XmlNode::Element { name, .. } = node {
        name.prefix.as_deref() == Some("office")
            && matches!(
                name.local_name.as_str(),
                "document-content" | "body" | "text" | "spreadsheet" | "presentation"
            )
    } else {
        false
    }
}

/// First occurrence of `needle` in `haystack` (byte slice), else `None`.
fn find_first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Last occurrence of `needle` in `haystack` (byte slice), else `None`.
fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    if needle.len() == 1 {
        return haystack.iter().rposition(|&b| b == needle[0]);
    }
    let mut i = haystack.len() - needle.len() + 1;
    while i > 0 {
        i -= 1;
        if haystack[i..].starts_with(needle) {
            return Some(i);
        }
    }
    None
}

/// Escape text for XML character-data content (`&`, `<`, `>`).
fn escape_content_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Escape text for an XML attribute value (`&`, `<`, `>`, `"`).
fn escape_attr_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Plan every op against the batch-start snapshot.  Atomic: collect all
/// rejections across all ops; if any, refuse the whole batch.  `set_style`
/// mutations are routed to the `styles.xml` list; `set_core_props` operands
/// merge into the `meta.xml` patch (last-write-wins per term, canonical
/// order); everything else targets `content.xml`.
fn plan_all_ops<'a>(
    index: &Index<'a>,
    source: &[u8],
    ops: &[PatchOp],
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc: &XmlDocument,
    styles_part: Option<&OdfPart>,
) -> Result<BatchPlan, Vec<Diagnostic>> {
    let mut content = Vec::new();
    let mut styles = Vec::new();
    let mut meta: Option<MetaPatch> = None;
    let mut errors = Vec::new();
    for op in ops {
        // B1/C2: `set_core_props` never touches content.xml — its operands
        // validate through the core_props channel and merge into one
        // meta.xml patch (sequential last-write-wins per term, matching
        // the OOXML route's sequential DOM application).
        if matches!(op, PatchOp::SetCoreProps { .. }) {
            match crate::core_props::meta_terms_from_op(op) {
                Ok(terms) => meta.get_or_insert_with(MetaPatch::default).merge(terms),
                Err(diags) => errors.extend(diags),
            }
            continue;
        }
        match plan_op(index, source, op, odf_type, ir_ids, doc, styles_part) {
            Ok(ms) => {
                if matches!(op, PatchOp::SetStyle { .. }) {
                    styles.extend(ms);
                } else {
                    content.extend(ms);
                }
            }
            Err(diags) => errors.extend(diags),
        }
    }
    if errors.is_empty() {
        Ok(BatchPlan {
            content,
            styles,
            meta,
        })
    } else {
        Err(errors)
    }
}

/// Route a single op to its planner (or refuse per the applicability matrix).
fn plan_op<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc: &XmlDocument,
    styles_part: Option<&OdfPart>,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let doc_ns = &doc.namespaces;
    match op {
        PatchOp::ReplaceText { .. } => plan_replace_text(index, source, ir_ids, op, odf_type),
        PatchOp::Delete { .. } => plan_delete(index, ir_ids, op, odf_type),
        PatchOp::SetCellValue { .. } => {
            if odf_type == "ods" {
                plan_set_cell_value(index, source, op, odf_type, ir_ids)
            } else {
                Err(vec![not_applicable(
                    "set_cell_value",
                    odf_type,
                    "cell values are only editable in ods",
                )])
            }
        }
        PatchOp::SetRunProps { .. } => {
            if odf_type == "odt" {
                plan_set_run_props(index, source, op, odf_type, ir_ids, doc_ns)
            } else {
                Err(vec![not_applicable(
                    "set_run_props",
                    odf_type,
                    "run formatting is only editable in odt",
                )])
            }
        }
        PatchOp::DocxAddParagraph { .. } => {
            if odf_type == "odt" {
                plan_docx_add_paragraph(index, source, op, odf_type, ir_ids, doc_ns)
            } else {
                Err(vec![not_applicable(
                    "docx_add_paragraph",
                    odf_type,
                    "paragraph insertion is only implemented for odt",
                )])
            }
        }
        PatchOp::DocxSetTableCell { .. } => {
            if matches!(odf_type, "ods" | "odt") {
                plan_docx_set_table_cell(index, source, op, odf_type, ir_ids)
            } else {
                Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    "table cell text is only editable in ods and odt",
                )])
            }
        }
        PatchOp::SetStyle { .. } => {
            if odf_type == "odt" {
                plan_set_style(styles_part, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "set_style",
                    odf_type,
                    "styles.xml editing is only implemented for odt",
                )])
            }
        }
        PatchOp::AssignStyle { .. } => {
            if odf_type == "odt" {
                plan_assign_style(index, source, op, odf_type, ir_ids, doc)
            } else {
                Err(vec![not_applicable(
                    "assign_style",
                    odf_type,
                    "style assignment is only implemented for odt",
                )])
            }
        }
        PatchOp::SetCellComment { .. } => {
            if odf_type == "ods" {
                plan_set_cell_comment(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "set_cell_comment",
                    odf_type,
                    "cell comments are only implemented for ods (the sheet_name/cell_ref addressing is spreadsheet-shaped; odt/odp comments go through the comment_writer sugar path)",
                )])
            }
        }
        PatchOp::WriteFormula { .. } => {
            if odf_type == "ods" {
                plan_write_formula(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "write_formula",
                    odf_type,
                    "formulas are only editable in ods",
                )])
            }
        }
        PatchOp::MergeCells { .. } => {
            if odf_type == "ods" {
                plan_merge_cells(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "merge_cells",
                    odf_type,
                    "cell merging is only implemented for ods",
                )])
            }
        }
        PatchOp::UnmergeCells { .. } => {
            if odf_type == "ods" {
                plan_unmerge_cells(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "unmerge_cells",
                    odf_type,
                    "cell unmerging is only implemented for ods",
                )])
            }
        }
        PatchOp::AddSheet { .. } => {
            if odf_type == "ods" {
                plan_add_sheet(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "add_sheet",
                    odf_type,
                    "worksheet management is only implemented for ods",
                )])
            }
        }
        PatchOp::DeleteSheet { .. } => {
            if odf_type == "ods" {
                plan_delete_sheet(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "delete_sheet",
                    odf_type,
                    "worksheet management is only implemented for ods",
                )])
            }
        }
        PatchOp::RenameSheet { .. } => {
            if odf_type == "ods" {
                plan_rename_sheet(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "rename_sheet",
                    odf_type,
                    "worksheet management is only implemented for ods",
                )])
            }
        }
        PatchOp::ReorderSheet { .. } => {
            if odf_type == "ods" {
                plan_reorder_sheet(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "reorder_sheet",
                    odf_type,
                    "worksheet management is only implemented for ods",
                )])
            }
        }
        PatchOp::CopySheet { .. } => {
            if odf_type == "ods" {
                plan_copy_sheet(source, doc, op, odf_type)
            } else {
                Err(vec![not_applicable(
                    "copy_sheet",
                    odf_type,
                    "worksheet management is only implemented for ods",
                )])
            }
        }
        PatchOp::SetShapeProps { .. } => {
            if odf_type == "odp" {
                plan_set_shape_props(index, source, op, odf_type, ir_ids, doc)
            } else {
                Err(vec![not_applicable(
                    "set_shape_props",
                    odf_type,
                    "shape properties are only implemented for odp (geometry-only v1)",
                )])
            }
        }
        PatchOp::SetSlideText { .. } => {
            if odf_type == "odp" {
                plan_set_slide_text(index, source, op, odf_type, ir_ids, doc)
            } else {
                Err(vec![not_applicable(
                    "set_slide_text",
                    odf_type,
                    "slide text is only implemented for odp (plain-text v1)",
                )])
            }
        }
        _ => Err(vec![unsupported(&op_name(op), odf_type)]),
    }
}

/// `replace_text` — replace every occurrence of `old` within the target's
/// text-node spans.  Refuses empty needles (`ODF-E-022`), non-text targets
/// (`ODF-E-022`), and no-match (`ODF-E-021`).  `old` is matched against the raw
/// serialized bytes within a single text node; `new` is XML-escaped on write.
fn plan_replace_text<'a>(
    index: &Index<'a>,
    source: &[u8],
    ir_ids: &HashSet<String>,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (elem, old, new) = match op {
        PatchOp::ReplaceText { elem, old, new } => (elem, old, new),
        _ => return Ok(Vec::new()),
    };
    let id = elem.as_str();
    let loc = resolve(index, ir_ids, id, odf_type)?;
    if !loc.kind.text_editable() {
        return Err(vec![not_applicable(
            "replace_text",
            odf_type,
            &format!("target kind {:?} has no editable text surface", loc.kind),
        )]);
    }
    if old.is_empty() {
        return Err(vec![not_applicable(
            "replace_text",
            odf_type,
            "empty `old` needle (would match at every offset)",
        )]);
    }
    let old_bytes = old.as_bytes();
    let new_escaped = escape_content_text(new);
    let label = format!("replace_text on {}", id);
    let mut mutations = Vec::new();
    for span in &loc.text_spans {
        let start = span.offset;
        let end = span.end().min(source.len());
        if start >= end {
            continue;
        }
        let region = &source[start..end];
        let mut pos = 0usize;
        while pos < region.len() {
            match find_first(&region[pos..], old_bytes) {
                Some(rel) => {
                    let abs = start + pos + rel;
                    mutations.push(PlannedMutation::new(
                        ByteSpan {
                            offset: abs,
                            length: old_bytes.len(),
                        },
                        MutationKind::ReplaceText(new_escaped.clone()),
                        label.clone(),
                    ));
                    pos += rel + old_bytes.len();
                }
                None => break,
            }
        }
    }
    if mutations.is_empty() {
        return Err(vec![Diagnostic::new(
            "ODF-E-021",
            Severity::Error,
            format!(
                "element target `{}` is not resolvable in {} content.xml: text `{}` not found within target text surface",
                id, odf_type, old
            ),
        )]);
    }
    Ok(mutations)
}

/// `delete` — remove the target node's span.  Refuses non-deletable kinds
/// (`ODF-E-022`) and structural roots (defensive `ODF-E-022`).
fn plan_delete<'a>(
    index: &Index<'a>,
    ir_ids: &HashSet<String>,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let elem = match op {
        PatchOp::Delete { elem } => elem,
        _ => return Ok(Vec::new()),
    };
    let id = elem.as_str();
    let loc = resolve(index, ir_ids, id, odf_type)?;
    if !loc.kind.deletable() {
        return Err(vec![not_applicable(
            "delete",
            odf_type,
            &format!("target kind {:?} cannot be deleted", loc.kind),
        )]);
    }
    if is_structural_root(loc.node) {
        return Err(vec![not_applicable(
            "delete",
            odf_type,
            "refusing to delete a structural root element",
        )]);
    }
    let label = format!("delete on {}", id);
    Ok(vec![PlannedMutation::new(
        node_span(loc.node),
        MutationKind::DeleteNode,
        label,
    )])
}

// ---------------------------------------------------------------------------
// Tag surgery (byte-exact opening-tag rewriting for set_cell_value)
// ---------------------------------------------------------------------------

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b':'
}

/// The namespace prefix of a qualified attribute name (`None` when bare).
fn prefix_of(name: &[u8]) -> Option<&str> {
    name.iter()
        .position(|&b| b == b':')
        .map(|p| std::str::from_utf8(&name[..p]).unwrap_or(""))
}

/// One parsed attribute of an opening tag (raw byte ranges into the tag).
struct ParsedAttr<'a> {
    name: &'a [u8],
    local: &'a str,
    /// Range including the leading whitespace run and the closing quote.
    full_start: usize,
    full_end: usize,
    /// Range of the value bytes (between the quotes).
    value_start: usize,
    value_end: usize,
}

/// A parsed opening tag.
struct ParsedTag<'a> {
    /// One past the tag name (start of the attribute area).
    name_end: usize,
    attrs: Vec<ParsedAttr<'a>>,
    /// Position of the closing `>` (or the `/` of `/>`).
    body_end: usize,
    /// Total length of the opening tag including the closing `>`.
    total_len: usize,
}

/// Parse an opening tag (`<name attr="v" ...>` or `.../>`) from the start of
/// `tag`.  Quote-agnostic (handles `"` and `'`).  Returns `None` on malformed
/// input.  Used to rewrite a cell's opening tag byte-surgically.
fn parse_tag(tag: &[u8]) -> Option<ParsedTag<'_>> {
    if tag.first() != Some(&b'<') {
        return None;
    }
    let mut i = 1usize;
    while i < tag.len() && is_name_byte(tag[i]) {
        i += 1;
    }
    let name_end = i;
    let mut attrs: Vec<ParsedAttr<'_>> = Vec::new();
    loop {
        let ws_start = i;
        while i < tag.len() && is_ws(tag[i]) {
            i += 1;
        }
        if i >= tag.len() {
            return None;
        }
        if tag[i] == b'>' {
            return Some(ParsedTag {
                name_end,
                attrs,
                body_end: i,
                total_len: i + 1,
            });
        }
        if tag[i] == b'/' {
            if i + 1 < tag.len() && tag[i + 1] == b'>' {
                return Some(ParsedTag {
                    name_end,
                    attrs,
                    body_end: i,
                    total_len: i + 2,
                });
            }
            return None;
        }
        // attribute name
        let name_start = i;
        while i < tag.len() && is_name_byte(tag[i]) {
            i += 1;
        }
        if i == name_start {
            return None;
        }
        let name = &tag[name_start..i];
        while i < tag.len() && is_ws(tag[i]) {
            i += 1;
        }
        if i >= tag.len() || tag[i] != b'=' {
            return None;
        }
        i += 1;
        while i < tag.len() && is_ws(tag[i]) {
            i += 1;
        }
        if i >= tag.len() {
            return None;
        }
        let quote = tag[i];
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        i += 1;
        let value_start = i;
        while i < tag.len() && tag[i] != quote {
            i += 1;
        }
        if i >= tag.len() {
            return None;
        }
        let value_end = i;
        i += 1;
        let local = match name.iter().position(|&b| b == b':') {
            Some(p) => std::str::from_utf8(&name[p + 1..]).unwrap_or(""),
            None => std::str::from_utf8(name).unwrap_or(""),
        };
        attrs.push(ParsedAttr {
            name,
            local,
            full_start: ws_start,
            full_end: i,
            value_start,
            value_end,
        });
    }
}

const VALUE_LOCALS: [&str; 5] = [
    "value",
    "string-value",
    "boolean-value",
    "date-value",
    "time-value",
];

/// Rebuild a cell's opening tag, byte-surgically:
/// - `value-type` keeps its qname, value replaced with `vt` (or inserted);
/// - the target value attribute keeps its qname, value replaced with
///   `escape_attr_text(value)` (or inserted under `insert_prefix`);
/// - the *other* four value attributes are removed;
/// - every other attribute (including xmlns declarations) is preserved verbatim.
fn rebuild_cell_tag(
    tag: &[u8],
    parsed: &ParsedTag,
    vt: &str,
    target_local: &str,
    value: &str,
    insert_prefix: &str,
) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(tag.len() + 32);
    out.extend_from_slice(&tag[..parsed.name_end]);
    let mut have_vt = false;
    let mut have_target = false;
    for a in &parsed.attrs {
        if a.local == "value-type" {
            have_vt = true;
            out.extend_from_slice(&tag[a.full_start..a.value_start]);
            out.extend_from_slice(vt.as_bytes());
            out.extend_from_slice(&tag[a.value_end..a.full_end]);
        } else if a.local == target_local {
            have_target = true;
            out.extend_from_slice(&tag[a.full_start..a.value_start]);
            out.extend_from_slice(escape_attr_text(value).as_bytes());
            out.extend_from_slice(&tag[a.value_end..a.full_end]);
        } else if VALUE_LOCALS.contains(&a.local) {
            // drop the stale value attribute
        } else {
            out.extend_from_slice(&tag[a.full_start..a.full_end]);
        }
    }
    if !have_vt {
        out.push(b' ');
        out.extend_from_slice(format!("{}:value-type", insert_prefix).as_bytes());
        out.extend_from_slice(b"=\"");
        out.extend_from_slice(vt.as_bytes());
        out.push(b'"');
    }
    if !have_target {
        out.push(b' ');
        out.extend_from_slice(format!("{}:{}", insert_prefix, target_local).as_bytes());
        out.extend_from_slice(b"=\"");
        out.extend_from_slice(escape_attr_text(value).as_bytes());
        out.push(b'"');
    }
    out.extend_from_slice(&tag[parsed.body_end..parsed.total_len]);
    out
}

/// `ODF-E-023` — refuse a batch whose mutations target overlapping regions of
/// `part` (`content.xml` or `styles.xml` — their spans live in different byte
/// spaces and are checked independently).
fn check_overlaps(mutations: &[PlannedMutation], part: &str) -> Result<(), Vec<Diagnostic>> {
    if mutations.len() < 2 {
        return Ok(());
    }
    let mut sorted: Vec<&PlannedMutation> = mutations.iter().collect();
    sorted.sort_by(|a, b| {
        a.span
            .offset
            .cmp(&b.span.offset)
            .then_with(|| a.span.end().cmp(&b.span.end()))
    });
    for w in sorted.windows(2) {
        let a = w[0];
        let b = w[1];
        if a.span.offset < b.span.end() && b.span.offset < a.span.end() {
            return Err(vec![Diagnostic::new(
                "ODF-E-023",
                Severity::Error,
                format!(
                    "patch batch conflict: `{}` and `{}` target overlapping regions of {}",
                    a.label, b.label, part
                ),
            )]);
        }
    }
    Ok(())
}

/// Whether `prefix` is declared in the document scope with URI `uri`.
fn has_ns(doc_ns: &[crate::xml::Namespace], prefix: &str, uri: &str) -> bool {
    doc_ns.iter().any(|ns| ns.prefix == prefix && ns.uri == uri)
}

// ---------------------------------------------------------------------------
// set_cell_value (ods) and set_run_props (odt) planners
// ---------------------------------------------------------------------------

/// `set_cell_value` — rewrite an ODS cell's typed-value attribute(s) and sync
/// its visible text when the cell's first `text:p` holds exactly one text node.
/// Honours the cell's existing `office:value-type`; infers float/string when
/// absent.  Refuses non-cell targets and unsupported value-types (`ODF-E-022`).
fn plan_set_cell_value<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (cell, value) = match op {
        PatchOp::SetCellValue { cell, value } => (cell, value),
        _ => return Ok(Vec::new()),
    };
    let id = cell.as_str();
    let loc = resolve(index, ir_ids, id, odf_type)?;
    if loc.kind != TargetKind::SheetCell {
        return Err(vec![not_applicable(
            "set_cell_value",
            odf_type,
            &format!("target kind {:?} is not an ods cell", loc.kind),
        )]);
    }
    cell_typed_value_mutations(
        loc.node,
        source,
        value,
        "set_cell_value",
        odf_type,
        &format!("set_cell_value on {}", id),
    )
}

/// The typed-value rewrite shared by `set_cell_value` and (ods)
/// `docx_set_table_cell`: rebuild the cell's opening tag with the right
/// `office:value-type`/value attribute pair and sync the visible text when the
/// cell's first `text:p` holds exactly one text node.  Refuses unsupported
/// value-types and non-numeric values on `float`/`currency` cells (`ODF-E-022`).
fn cell_typed_value_mutations(
    cell: &XmlNode,
    source: &[u8],
    value: &str,
    op_name: &str,
    odf_type: &str,
    label: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let cell_span = node_span(cell);
    let cell_end = cell_span.end().min(source.len());
    if cell_span.offset >= cell_end {
        return Err(vec![not_applicable(
            op_name,
            odf_type,
            "cell node has no source span",
        )]);
    }
    let tag = &source[cell_span.offset..cell_end];
    let parsed = parse_tag(tag).ok_or_else(|| {
        vec![not_applicable(
            op_name,
            odf_type,
            "cannot parse the cell opening tag",
        )]
    })?;

    // Determine value-type + insertion prefix.
    let vt_attr = parsed.attrs.iter().find(|a| a.local == "value-type");
    let (vt, insert_prefix) = match vt_attr {
        Some(a) => {
            let vt_val = std::str::from_utf8(&tag[a.value_start..a.value_end]).unwrap_or("");
            let prefix = prefix_of(a.name).unwrap_or("office");
            (vt_val.to_string(), prefix.to_string())
        }
        None => {
            if value.trim().parse::<f64>().is_ok() {
                ("float".to_string(), "office".to_string())
            } else {
                ("string".to_string(), "office".to_string())
            }
        }
    };
    // Float guard: a numeric cell must receive a numeric value, else the cell
    // becomes invalid (`office:value-type` stays float/currency while the value
    // is non-numeric).  Refuse honestly rather than emit a corrupt cell.
    if matches!(vt.as_str(), "float" | "currency") && value.trim().parse::<f64>().is_err() {
        return Err(vec![not_applicable(
            op_name,
            odf_type,
            &format!("value `{}` is not numeric for a {} cell", value, vt),
        )]);
    }
    let target_local = match vt.as_str() {
        "float" | "currency" => "value",
        "string" => "string-value",
        "boolean" => "boolean-value",
        "date" => "date-value",
        "time" => "time-value",
        other => {
            return Err(vec![not_applicable(
                op_name,
                odf_type,
                &format!("unsupported office:value-type `{}`", other),
            )])
        }
    };

    let new_tag = rebuild_cell_tag(tag, &parsed, &vt, target_local, value, &insert_prefix);
    let mut mutations = vec![PlannedMutation::new(
        ByteSpan {
            offset: cell_span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&new_tag).to_string()),
        label.to_string(),
    )];

    // Sync the visible text when the cell's first text:p has exactly one text node.
    if let XmlNode::Element { children, .. } = cell {
        if let Some(XmlNode::Element { children: pc, .. }) = children
            .iter()
            .find(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == "p"))
        {
            if pc.len() == 1 {
                if let XmlNode::Text { span, .. } = &pc[0] {
                    mutations.push(PlannedMutation::new(
                        span.clone(),
                        MutationKind::ReplaceText(escape_content_text(value)),
                        format!("{} text sync", label),
                    ));
                }
            }
        }
    }
    Ok(mutations)
}

/// `set_run_props` — wrap an ODT paragraph's content (or a run) in a
/// `text:span` carrying standard ODF direct-formatting attributes
/// (`fo:font-weight`/`fo:font-style`/`fo:font-name`/`fo:font-size`), which the
/// ODT reader reads back.  Refuses empty props, non-text targets, missing
/// `text`/`fo` namespace scope, and empty/self-closing paragraph content
/// (`ODF-E-022`).
fn plan_set_run_props<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc_ns: &[crate::xml::Namespace],
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (elem, props) = match op {
        PatchOp::SetRunProps { elem, props } => (elem, props),
        _ => return Ok(Vec::new()),
    };
    let id = elem.as_str();
    let loc = resolve(index, ir_ids, id, odf_type)?;
    if !loc.kind.run_props_editable() {
        return Err(vec![not_applicable(
            "set_run_props",
            odf_type,
            &format!("target kind {:?} cannot receive run formatting", loc.kind),
        )]);
    }
    // G6 (D4) + B1 (workplan 2026-12-30): the Wave-G run-prop groups
    // (strike/highlight/vertAlign/smallCaps) and the B1 tri-state/value
    // fields have NO odt route — the ODF direct-formatting writer only
    // covers bold/italic/font-name/font-size (text:span fo:* attrs).  Refuse
    // honestly when any of them is set (ODF-E-022) instead of silently
    // dropping the fields (the H1 silent-accept class).  A tri-state
    // `Some(false)` IS set (it writes `w:val="0"`), so the check is
    // `is_some()`, not truthiness.
    let mut unrouted_fields: Vec<&str> = Vec::new();
    if props.strike {
        unrouted_fields.push("strike");
    }
    if props.highlight.is_some() {
        unrouted_fields.push("highlight");
    }
    if props.vert_align.is_some() {
        unrouted_fields.push("vert_align");
    }
    if props.small_caps {
        unrouted_fields.push("small_caps");
    }
    if props.underline.is_some() {
        unrouted_fields.push("underline");
    }
    if props.color.is_some() {
        unrouted_fields.push("color");
    }
    if props.caps.is_some() {
        unrouted_fields.push("caps");
    }
    if props.double_strike.is_some() {
        unrouted_fields.push("double_strike");
    }
    if props.shadow.is_some() {
        unrouted_fields.push("shadow");
    }
    if props.outline.is_some() {
        unrouted_fields.push("outline");
    }
    if props.emboss.is_some() {
        unrouted_fields.push("emboss");
    }
    if props.imprint.is_some() {
        unrouted_fields.push("imprint");
    }
    if props.vanish.is_some() {
        unrouted_fields.push("vanish");
    }
    if props.web_hidden.is_some() {
        unrouted_fields.push("web_hidden");
    }
    if props.complex_script.is_some() {
        unrouted_fields.push("complex_script");
    }
    if props.cs_bold.is_some() {
        unrouted_fields.push("cs_bold");
    }
    if props.cs_italic.is_some() {
        unrouted_fields.push("cs_italic");
    }
    if props.math.is_some() {
        unrouted_fields.push("math");
    }
    if props.no_proof.is_some() {
        unrouted_fields.push("no_proof");
    }
    if props.rtl.is_some() {
        unrouted_fields.push("rtl");
    }
    if props.snap_to_grid.is_some() {
        unrouted_fields.push("snap_to_grid");
    }
    if props.spec_vanish.is_some() {
        unrouted_fields.push("spec_vanish");
    }
    if !unrouted_fields.is_empty() {
        return Err(vec![not_applicable(
            "set_run_props",
            odf_type,
            &format!(
                "run-prop field(s) {} have no ODF route (odt direct formatting covers bold/italic/font_name/font_size_pt only)",
                unrouted_fields.join(", ")
            ),
        )]);
    }
    if props.is_unset() {
        return Err(vec![not_applicable(
            "set_run_props",
            odf_type,
            "empty run properties (nothing to apply)",
        )]);
    }
    if !has_ns(doc_ns, "text", NS_TEXT) || !has_ns(doc_ns, "fo", NS_FO) {
        return Err(vec![not_applicable(
            "set_run_props",
            odf_type,
            "required `text`/`fo` namespace prefixes are not declared in content.xml scope",
        )]);
    }

    let mut attrs = String::new();
    if props.bold {
        attrs.push_str(" fo:font-weight=\"bold\"");
    }
    if props.italic {
        attrs.push_str(" fo:font-style=\"italic\"");
    }
    if let Some(font) = &props.font_name {
        attrs.push_str(&format!(" fo:font-name=\"{}\"", escape_attr_text(font)));
    }
    if let Some(pt) = props.font_size_pt {
        attrs.push_str(&format!(" fo:font-size=\"{}pt\"", pt));
    }
    let label = format!("set_run_props on {}", id);
    let ns_span = node_span(loc.node);
    let src_end = ns_span.end().min(source.len());

    match loc.kind {
        TargetKind::Paragraph => {
            let tag = &source[ns_span.offset..src_end];
            let parsed = parse_tag(tag).ok_or_else(|| {
                vec![not_applicable(
                    "set_run_props",
                    odf_type,
                    "cannot parse the paragraph opening tag",
                )]
            })?;
            let open_tag_end = ns_span.offset + parsed.total_len;
            let close_start =
                rfind_bytes(&source[open_tag_end..src_end], b"</").map(|p| open_tag_end + p);
            let close_start = match close_start {
                Some(c) if c > open_tag_end => c,
                _ => {
                    return Err(vec![not_applicable(
                        "set_run_props",
                        odf_type,
                        "paragraph has empty or self-closing content",
                    )])
                }
            };
            let inner = &source[open_tag_end..close_start];
            let mut new = String::with_capacity(inner.len() + attrs.len() + 32);
            new.push_str(&format!("<text:span{}>", attrs));
            new.push_str(&String::from_utf8_lossy(inner));
            new.push_str("</text:span>");
            Ok(vec![PlannedMutation::new(
                ByteSpan {
                    offset: open_tag_end,
                    length: close_start - open_tag_end,
                },
                MutationKind::ReplaceText(new),
                label,
            )])
        }
        TargetKind::Run => {
            let raw = &source[ns_span.offset..src_end];
            let mut new = String::with_capacity(raw.len() + attrs.len() + 32);
            new.push_str(&format!("<text:span{}>", attrs));
            new.push_str(&String::from_utf8_lossy(raw));
            new.push_str("</text:span>");
            Ok(vec![PlannedMutation::new(
                ns_span,
                MutationKind::ReplaceText(new),
                label,
            )])
        }
        _ => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------
// Shared surgery helpers (W6.4 part A ops)
// ---------------------------------------------------------------------------

/// The prefix `doc_ns` declares for `uri` (first match), if any.
fn ns_prefix_for<'a>(doc_ns: &'a [crate::xml::Namespace], uri: &str) -> Option<&'a str> {
    doc_ns
        .iter()
        .find(|ns| ns.uri == uri)
        .map(|ns| ns.prefix.as_str())
}

/// The machine name for `style:name`: `style_id` with spaces percent-encoded
/// as `%20` (a documented v1 limitation — other special characters pass
/// through verbatim; lookup accepts both the encoded and the raw form).
fn percent_encode_name(style_id: &str) -> String {
    style_id.replace(' ', "%20")
}

/// Days-from-civil-epoch → `(year, month, day)` (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Current UTC time as an ISO-8601 `YYYY-MM-DDTHH:MM:SS` string (no chrono
/// dependency in this crate — seconds-since-epoch split via Hinnant's
/// days-from-civil algorithm).
fn utc_now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        y,
        m,
        d,
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Strict A1 cell-reference parse: leading ASCII column letters
/// (case-insensitive) then ≥1 ASCII digit (1-based row).  No `$` anchors, no
/// range separators, no whitespace.  Returns 0-based `(row, col)`; `None` for
/// anything malformed (including row `0`; column/row overflow saturates and
/// then addresses no cell — an honest downstream refusal).
fn parse_a1_ref(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut col: usize = 0usize;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        col = col
            .saturating_mul(26)
            .saturating_add((b[i].to_ascii_lowercase() - b'a') as usize + 1);
        i += 1;
    }
    if i == 0 || i >= b.len() || col == 0 {
        return None;
    }
    let mut row: usize = 0usize;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            return None;
        }
        row = row
            .saturating_mul(10)
            .saturating_add((b[i] - b'0') as usize);
        i += 1;
    }
    if row == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

/// The first direct child element of `node` whose local name is `local`.
fn direct_child<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    if let XmlNode::Element { children, .. } = node {
        children
            .iter()
            .find(|c| matches!(c, XmlNode::Element { name, .. } if name.local_name == local))
    } else {
        None
    }
}

/// All direct child elements of `node` whose local name is `local`, in
/// document order.
fn direct_children_with<'a>(node: &'a XmlNode, local: &str) -> Vec<&'a XmlNode> {
    let mut out = Vec::new();
    if let XmlNode::Element { children, .. } = node {
        for c in children {
            if let XmlNode::Element { name, .. } = c {
                if name.local_name == local {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// First element (depth-first, pre-order) whose local name is `local`.
fn find_first_element_descendant<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == local {
            return Some(node);
        }
        for child in children {
            if let Some(found) = find_first_element_descendant(child, local) {
                return Some(found);
            }
        }
    }
    None
}

/// Byte-surgical attribute set/insert on an opening tag:
/// - an attribute with local name `local` present → its value bytes are
///   replaced (the existing qname is kept verbatim);
/// - absent and `insert_qname` is `Some` → ` {qname}="{escaped value}"` is
///   inserted just before the tag's `>` (or `/` of `/>`);
/// - absent and `insert_qname` is `None` → `None` (the caller refuses honestly
///   — an attribute cannot be inserted without a qualified name).
///
/// `tag` may be the element's full byte span; every output slice is bounded to
/// the parsed opening tag ([`ParsedTag::total_len`]), so the result is always
/// exactly one (rewritten) opening tag.
fn set_tag_attr(
    tag: &[u8],
    parsed: &ParsedTag,
    local: &str,
    insert_qname: Option<&str>,
    value: &str,
) -> Option<Vec<u8>> {
    let escaped = escape_attr_text(value);
    let total = parsed.total_len.min(tag.len());
    if let Some(a) = parsed.attrs.iter().find(|a| a.local == local) {
        let mut out = Vec::with_capacity(total + escaped.len());
        out.extend_from_slice(&tag[..a.value_start]);
        out.extend_from_slice(escaped.as_bytes());
        out.extend_from_slice(&tag[a.value_end..total]);
        return Some(out);
    }
    let qname = insert_qname?;
    let mut out = Vec::with_capacity(total + qname.len() + escaped.len() + 4);
    out.extend_from_slice(&tag[..parsed.body_end]);
    out.push(b' ');
    out.extend_from_slice(qname.as_bytes());
    out.extend_from_slice(b"=\"");
    out.extend_from_slice(escaped.as_bytes());
    out.push(b'"');
    out.extend_from_slice(&tag[parsed.body_end..total]);
    Some(out)
}

/// Sequentially set/insert `{prefix}:{local}` attributes on an opening tag
/// (values pre-escaped by the caller's fragment builder).  Each step re-parses
/// the rewritten tag, so multiple attributes chain safely.
fn apply_tag_attrs(
    tag: &[u8],
    attrs: &[(String, String)],
    prefix: &str,
    op_name: &str,
    odf_type: &str,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mut cur = tag.to_vec();
    for (local, value) in attrs {
        let qname = format!("{}:{}", prefix, local);
        let parsed = parse_tag(&cur).ok_or_else(|| {
            vec![not_applicable(
                op_name,
                odf_type,
                "cannot parse the element opening tag",
            )]
        })?;
        let next = set_tag_attr(&cur, &parsed, local, Some(&qname), value).ok_or_else(|| {
            vec![not_applicable(
                op_name,
                odf_type,
                "cannot rewrite the element opening tag",
            )]
        })?;
        cur = next;
    }
    Ok(cur)
}

/// Render pre-escaped `(local, value)` pairs as an attribute fragment
/// (` fo:…="…"`, one leading space per pair; values written verbatim).
fn fo_attr_string(attrs: &[(String, String)], prefix: &str) -> String {
    let mut s = String::new();
    for (local, value) in attrs {
        s.push_str(&format!(" {}:{}=\"{}\"", prefix, local, value));
    }
    s
}

/// The mutation that makes `child_xml` the **first child** of the element at
/// `node`'s span: it rewrites the element's *opening tag* span — a paired
/// element becomes `tag + child` (the child lands right after the `>`), a
/// self-closing element is converted to paired form around the child.
/// Rewriting the opening-tag span (rather than a zero-length insert after it)
/// is deliberate: it makes the insert conflict (`ODF-E-023`) with ops that
/// rewrite the same span (`set_cell_value`, another annotation, an empty-cell
/// `docx_set_table_cell`) or delete the element, while staying disjoint from
/// `replace_text` spans inside the element (documented deviation).
fn first_child_insert_mutation(
    node: &XmlNode,
    source: &[u8],
    child_xml: &str,
    op_name: &str,
    odf_type: &str,
    label: String,
) -> Result<PlannedMutation, Vec<Diagnostic>> {
    let span = node_span(node);
    let end = span.end().min(source.len());
    if span.offset >= end {
        return Err(vec![not_applicable(
            op_name,
            odf_type,
            "element node has no source span",
        )]);
    }
    let full = &source[span.offset..end];
    let parsed = parse_tag(full).ok_or_else(|| {
        vec![not_applicable(
            op_name,
            odf_type,
            "cannot parse the element opening tag",
        )]
    })?;
    let open = &full[..parsed.total_len];
    let self_closing = parsed.total_len - parsed.body_end == 2;
    let mut out: Vec<u8> = Vec::with_capacity(parsed.total_len + child_xml.len() + 8);
    if self_closing {
        let qname = std::str::from_utf8(&open[1..parsed.name_end]).map_err(|_| {
            vec![not_applicable(
                op_name,
                odf_type,
                "element name is not valid UTF-8",
            )]
        })?;
        out.extend_from_slice(&open[..parsed.body_end]);
        out.push(b'>');
        out.extend_from_slice(child_xml.as_bytes());
        out.extend_from_slice(b"</");
        out.extend_from_slice(qname.as_bytes());
        out.push(b'>');
    } else {
        out.extend_from_slice(open);
        out.extend_from_slice(child_xml.as_bytes());
    }
    Ok(PlannedMutation::new(
        ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&out).into_owned()),
        label,
    ))
}

/// Resolve an op anchor that must be a paragraph (`docx_add_paragraph`,
/// `assign_style`).  A run anchor is refused with `ODF-E-022` naming the
/// enclosing paragraph (the index records it on run entries); any other kind
/// is refused with `ODF-E-022`.
fn resolve_paragraph_anchor<'a>(
    index: &Index<'a>,
    ir_ids: &HashSet<String>,
    id: &str,
    op_name: &str,
    odf_type: &str,
) -> Result<Located<'a>, Vec<Diagnostic>> {
    let loc = resolve(index, ir_ids, id, odf_type)?;
    match loc.kind {
        TargetKind::Paragraph => Ok(loc),
        TargetKind::Run => {
            let parent = loc
                .parent_paragraph
                .as_deref()
                .unwrap_or("(the index did not record it)");
            Err(vec![not_applicable(
                op_name,
                odf_type,
                &format!(
                    "anchor `{}` resolves to a run, not a paragraph — anchor the enclosing paragraph instead (id: `{}`)",
                    id, parent
                ),
            )])
        }
        _ => Err(vec![not_applicable(
            op_name,
            odf_type,
            &format!(
                "anchor `{}` resolves to {:?}, not a paragraph",
                id, loc.kind
            ),
        )]),
    }
}

/// The `fo:*` attribute pairs a [`RichRun`] carries, in output order — the
/// `set_run_props` convention exactly: bare `bold`/`italic` emit when `true`
/// (omit when `false`); `underline` emits `single` when `Some(true)`;
/// `font_name`/`font_size_pt`/`color` emit when `Some`.  `color` is normalized
/// through [`normalize_color`] (`#RRGGBB`); an unparseable color is **omitted**
/// (INV-2 honesty).  Values are pre-escaped.
fn run_fo_attrs(run: &RichRun) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if run.bold {
        out.push(("font-weight".to_string(), "bold".to_string()));
    }
    if run.italic {
        out.push(("font-style".to_string(), "italic".to_string()));
    }
    if run.underline == Some(true) {
        out.push(("text-underline".to_string(), "single".to_string()));
    }
    if let Some(font) = &run.font_name {
        out.push(("font-name".to_string(), escape_attr_text(font)));
    }
    if let Some(pt) = run.font_size_pt {
        out.push(("font-size".to_string(), format!("{}pt", pt)));
    }
    if let Some(color) = &run.color {
        if let Some(hex) = normalize_color(color) {
            out.push(("color".to_string(), format!("#{}", hex)));
        }
    }
    out
}

/// The `fo:*` attribute pairs a [`SetStyle`] op carries, in output order:
/// `Some(true)`→`bold`, `Some(false)`→`normal` (modify semantics — an explicit
/// un-set), `None`→omitted; `font_name`/`font_size_pt` emit when `Some`.
/// Values are pre-escaped.  Empty when the op carries no fo property.
fn set_style_fo_fragment(
    bold: Option<bool>,
    italic: Option<bool>,
    font_name: Option<&str>,
    font_size_pt: Option<f32>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(b) = bold {
        out.push((
            "font-weight".to_string(),
            if b { "bold" } else { "normal" }.to_string(),
        ));
    }
    if let Some(i) = italic {
        out.push((
            "font-style".to_string(),
            if i { "italic" } else { "normal" }.to_string(),
        ));
    }
    if let Some(f) = font_name {
        out.push(("font-name".to_string(), escape_attr_text(f)));
    }
    if let Some(pt) = font_size_pt {
        out.push(("font-size".to_string(), format!("{}pt", pt)));
    }
    out
}

// ---------------------------------------------------------------------------
// docx_add_paragraph (odt)
// ---------------------------------------------------------------------------

/// `docx_add_paragraph` — insert a new `text:p` **after** the anchor paragraph
/// (zero-length `InsertNode` at the anchor's end).  `runs` present and non-empty
/// win over `content` (mirrors the DOCX W3 `build_paragraph` semantics): each
/// run becomes a `text:span` carrying its `fo:*` attributes.  With neither, an
/// empty-content paragraph inserts a valid self-closing `<text:p/>`.  The
/// inserted element carries the literal `text`/`fo` prefixes, so those prefixes
/// must be declared in the document scope (`fo` only when ≥1 fo attribute is
/// emitted).  An empty `style` string is refused; style values are attribute-
/// escaped on write.
fn plan_docx_add_paragraph<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc_ns: &[crate::xml::Namespace],
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (anchor, content, style, runs) = match op {
        PatchOp::DocxAddParagraph {
            anchor,
            content,
            style,
            runs,
        } => (anchor, content, style, runs),
        _ => return Ok(Vec::new()),
    };
    let id = anchor.as_str();
    let loc = resolve_paragraph_anchor(index, ir_ids, id, "docx_add_paragraph", odf_type)?;
    if let Some(s) = style {
        if s.is_empty() {
            return Err(vec![not_applicable(
                "docx_add_paragraph",
                odf_type,
                "empty `style` (omit the field to insert an unstyled paragraph)",
            )]);
        }
    }
    if !has_ns(doc_ns, "text", NS_TEXT) {
        return Err(vec![not_applicable(
            "docx_add_paragraph",
            odf_type,
            "required `text` namespace prefix is not declared in content.xml scope (the inserted paragraph carries the literal `text` prefix)",
        )]);
    }
    // Runs win over content when present and non-empty (DOCX W3 semantics).
    let runs_slice: &[RichRun] = runs.as_deref().filter(|r| !r.is_empty()).unwrap_or(&[]);
    let fo_attrs_per_run: Vec<Vec<(String, String)>> =
        runs_slice.iter().map(run_fo_attrs).collect();
    let fo_needed = fo_attrs_per_run.iter().any(|v| !v.is_empty());
    let fo_prefix = if fo_needed {
        if !has_ns(doc_ns, "fo", NS_FO) {
            return Err(vec![not_applicable(
                "docx_add_paragraph",
                odf_type,
                "required `fo` namespace prefix is not declared in content.xml scope (the inserted runs carry `fo:*` attributes)",
            )]);
        }
        "fo"
    } else {
        ""
    };

    let mut attributes: BTreeMap<TagName, String> = BTreeMap::new();
    if let Some(s) = style {
        attributes.insert(
            TagName {
                prefix: Some("text".to_string()),
                local_name: "style-name".to_string(),
                namespace_uri: None,
            },
            escape_attr_text(s),
        );
    }
    let children: Vec<XmlNode> = if !runs_slice.is_empty() {
        fo_attrs_per_run
            .iter()
            .zip(runs_slice.iter())
            .map(|(attrs, run)| {
                let mut amap: BTreeMap<TagName, String> = BTreeMap::new();
                for (local, value) in attrs {
                    amap.insert(
                        TagName {
                            prefix: Some(fo_prefix.to_string()),
                            local_name: local.clone(),
                            namespace_uri: None,
                        },
                        value.clone(),
                    );
                }
                XmlNode::Element {
                    name: TagName {
                        prefix: Some("text".to_string()),
                        local_name: "span".to_string(),
                        namespace_uri: None,
                    },
                    attributes: amap,
                    namespaces: Vec::new(),
                    children: vec![XmlNode::Text {
                        text: escape_content_text(&run.text),
                        span: ByteSpan {
                            offset: 0,
                            length: 0,
                        },
                    }],
                    span: ByteSpan {
                        offset: 0,
                        length: 0,
                    },
                }
            })
            .collect()
    } else if content.is_empty() {
        Vec::new() // self-closing <text:p/>
    } else {
        vec![XmlNode::Text {
            text: escape_content_text(content),
            span: ByteSpan {
                offset: 0,
                length: 0,
            },
        }]
    };
    let node = XmlNode::Element {
        name: TagName {
            prefix: Some("text".to_string()),
            local_name: "p".to_string(),
            namespace_uri: None,
        },
        attributes,
        namespaces: Vec::new(),
        children,
        span: ByteSpan {
            offset: 0,
            length: 0,
        },
    };
    let anchor_span = node_span(loc.node);
    let anchor_end = anchor_span.end().min(source.len());
    if anchor_span.offset >= anchor_end {
        return Err(vec![not_applicable(
            "docx_add_paragraph",
            odf_type,
            "the anchor paragraph has no source span",
        )]);
    }
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: anchor_end,
            length: 0,
        },
        MutationKind::InsertNode(node),
        format!("docx_add_paragraph after {}", id),
    )])
}

// ---------------------------------------------------------------------------
// docx_set_table_cell (ods + odt)
// ---------------------------------------------------------------------------

/// `docx_set_table_cell` — set a table cell's text.  **ods**: `table` resolves
/// to a [`TargetKind::Sheet`]; `(row, col)` address the cell *positionally*
/// (the sheet-local DOM walk in reader row order — sheet ids collide across
/// sheets, cell ids do too, so id lookup is not an option here).  The cell then
/// goes through the same typed-value machinery as `set_cell_value`.
/// **odt**: `table` resolves to a [`TargetKind::Table`] (degenerate first-wins
/// id, documented); `(row, col)` address the n-th qualifying row / n-th direct
/// `table:table-cell` child, and the cell's first direct `text:p` is rewritten
/// (or a `text:p` inserted when the cell has none).
fn plan_docx_set_table_cell<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (table, row, col, content, runs) = match op {
        PatchOp::DocxSetTableCell {
            table,
            row,
            col,
            content,
            runs,
        } => (table, *row, *col, content, runs),
        _ => return Ok(Vec::new()),
    };
    // G5/D4: the rich-run payload is docx-only — ODF cell writes are
    // plain-text (ods typed values / odt first-text:p rewrite).  Refuse
    // honestly instead of silently dropping the runs.
    if runs.is_some() {
        return Err(vec![not_applicable(
            "docx_set_table_cell",
            odf_type,
            "the `runs` payload is docx-only — ODF cell writes are plain-text; pass `content`",
        )]);
    }
    let id = table.as_str();
    let loc = resolve(index, ir_ids, id, odf_type)?;
    let label = format!("docx_set_table_cell on {} (row {}, col {})", id, row, col);
    match odf_type {
        "ods" => {
            if loc.kind != TargetKind::Sheet {
                return Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    &format!(
                        "target kind {:?} is not a sheet — address the `table:table` worksheet id",
                        loc.kind
                    ),
                )]);
            }
            // Guard: a sheet containing a fully-covered row cannot be addressed
            // by slot coordinates (the reader and ods_sheet_row_slots both drop
            // such rows, shifting every coordinate below them) — refuse before
            // the lookup misaddresses.
            let sheet_name = dom_attr(loc.node, "name").unwrap_or("Sheet1");
            let covered = ods_fully_covered_rows(loc.node);
            if !covered.is_empty() {
                return Err(vec![ods_fully_covered_sheet_refusal(
                    sheet_name,
                    "docx_set_table_cell",
                    odf_type,
                    &covered,
                )]);
            }
            match ods_lookup_cell(loc.node, row, col) {
                CellLookup::Found(cell) => cell_typed_value_mutations(
                    cell,
                    source,
                    content,
                    "docx_set_table_cell",
                    odf_type,
                    &label,
                ),
                lookup => Err(vec![ods_cell_addressing_refusal(
                    &lookup,
                    row,
                    col,
                    "docx_set_table_cell",
                    odf_type,
                    id,
                )]),
            }
        }
        "odt" => {
            if loc.kind != TargetKind::Table {
                return Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    &format!("target kind {:?} is not an odt table", loc.kind),
                )]);
            }
            let mut rows: Vec<&XmlNode> = Vec::new();
            odt_collect_rows(loc.node, &mut rows);
            if row >= rows.len() {
                return Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    &format!(
                        "row {} is out of range (table has {} qualifying rows)",
                        row,
                        rows.len()
                    ),
                )]);
            }
            let cells = direct_children_with(rows[row], "table-cell");
            if col >= cells.len() {
                return Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    &format!(
                        "col {} is out of range (row {} has {} direct table:table-cell children)",
                        col,
                        row,
                        cells.len()
                    ),
                )]);
            }
            odt_set_cell_text(cells[col], source, content, odf_type, &label)
        }
        _ => Err(vec![not_applicable(
            "docx_set_table_cell",
            odf_type,
            "table cell text is only editable in ods and odt",
        )]),
    }
}

/// The odt half of `docx_set_table_cell`: replace the text of the cell's first
/// direct `text:p` child (wiping any rich runs inside it — set-text semantics;
/// a self-closing `<text:p/>` is rewritten as paired), or insert a `text:p` as
/// the cell's first child when it has none.
fn odt_set_cell_text(
    cell: &XmlNode,
    source: &[u8],
    content: &str,
    odf_type: &str,
    label: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let escaped = escape_content_text(content);
    if let Some(p) = direct_child(cell, "p") {
        let span = node_span(p);
        let end = span.end().min(source.len());
        if span.offset >= end {
            return Err(vec![not_applicable(
                "docx_set_table_cell",
                odf_type,
                "the cell's first text:p has no source span",
            )]);
        }
        let full = &source[span.offset..end];
        let parsed = parse_tag(full).ok_or_else(|| {
            vec![not_applicable(
                "docx_set_table_cell",
                odf_type,
                "cannot parse the paragraph opening tag",
            )]
        })?;
        let open = &full[..parsed.total_len];
        let self_closing = parsed.total_len - parsed.body_end == 2;
        if self_closing {
            let qname = std::str::from_utf8(&open[1..parsed.name_end]).map_err(|_| {
                vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    "paragraph name is not valid UTF-8",
                )]
            })?;
            let mut out = Vec::with_capacity(parsed.total_len + escaped.len() + qname.len() + 3);
            out.extend_from_slice(&open[..parsed.body_end]);
            out.push(b'>');
            out.extend_from_slice(escaped.as_bytes());
            out.extend_from_slice(b"</");
            out.extend_from_slice(qname.as_bytes());
            out.push(b'>');
            Ok(vec![PlannedMutation::new(
                ByteSpan {
                    offset: span.offset,
                    length: parsed.total_len,
                },
                MutationKind::ReplaceText(String::from_utf8_lossy(&out).into_owned()),
                format!("{} text", label),
            )])
        } else {
            let open_tag_end = span.offset + parsed.total_len;
            let close_start = rfind_bytes(&source[open_tag_end..end], b"</")
                .map(|p| open_tag_end + p)
                .ok_or_else(|| {
                    vec![not_applicable(
                        "docx_set_table_cell",
                        odf_type,
                        "paragraph has no closing tag within its span",
                    )]
                })?;
            if close_start <= open_tag_end {
                return Err(vec![not_applicable(
                    "docx_set_table_cell",
                    odf_type,
                    "paragraph has empty or self-closing content",
                )]);
            }
            Ok(vec![PlannedMutation::new(
                ByteSpan {
                    offset: open_tag_end,
                    length: close_start - open_tag_end,
                },
                MutationKind::ReplaceText(escaped.clone()),
                format!("{} text", label),
            )])
        }
    } else {
        // No direct text:p: insert one as the cell's first child.
        let child_xml = format!("<text:p>{}</text:p>", escaped);
        Ok(vec![first_child_insert_mutation(
            cell,
            source,
            &child_xml,
            "docx_set_table_cell",
            odf_type,
            label.to_string(),
        )?])
    }
}

// ---------------------------------------------------------------------------
// set_style (odt — styles.xml only)
// ---------------------------------------------------------------------------

/// `set_style` — create or modify a custom style in `styles.xml` (the only part
/// this op writes; a `set_style`-only batch leaves `content.xml` stream-copied
/// byte-identical — W5 doctrine).  `style_type` maps `paragraph`→`paragraph`,
/// `character`→`text`; anything else is `ODF-E-022`.  The machine name
/// `style:name` is `style_id` with spaces percent-encoded (`%20`); lookup
/// accepts an existing `style:name` in **either** the encoded or the raw form
/// (fixtures store literal spaces), first-wins among direct `style:style`
/// children of `office:styles`.  Modify carries only the properties the op
/// sets (`Some`; `None` leaves the stored value untouched) plus
/// `style:parent-style-name`; a modify carrying nothing is refused.  Create
/// adds `style:display-name` only when `name != style_id`, and inserts a bare
/// self-closing `style:style` when no property is carried.  Creating a missing
/// `styles.xml` part (or its manifest entry) is out of scope (`ODF-E-022`).
fn plan_set_style(
    styles_part: Option<&OdfPart>,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (style_id, name, style_type, based_on, bold, italic, font_name, font_size_pt) = match op {
        PatchOp::SetStyle {
            style_id,
            name,
            style_type,
            based_on,
            bold,
            italic,
            font_name,
            font_size_pt,
        } => (
            style_id,
            name,
            style_type,
            based_on,
            bold,
            italic,
            font_name,
            font_size_pt,
        ),
        _ => return Ok(Vec::new()),
    };
    if style_id.is_empty() {
        return Err(vec![not_applicable(
            "set_style",
            odf_type,
            "empty `style_id`",
        )]);
    }
    let family = match style_type.as_str() {
        "paragraph" => "paragraph",
        "character" => "text",
        other => {
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                &format!(
                    "unsupported `style_type` `{}` (expected `paragraph` or `character`)",
                    other
                ),
            )])
        }
    };
    let styles_part = match styles_part {
        Some(p) => p,
        None => {
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                "no styles.xml part in the package (creating the part or its manifest entry is out of scope)",
            )])
        }
    };
    let source: &[u8] = &styles_part.data;
    let doc = parse_xml(source).map_err(|_| {
        vec![Diagnostic::new(
            "ODF-E-002",
            Severity::Error,
            "Failed to parse styles.xml for set_style",
        )]
    })?;
    let doc_ns = &doc.namespaces;
    let styles_node = find_first_element_descendant(&doc.root, "styles").ok_or_else(|| {
        vec![not_applicable(
            "set_style",
            odf_type,
            "no office:styles container in styles.xml",
        )]
    })?;
    let style_prefix = ns_prefix_for(doc_ns, NS_STYLE);
    let encoded_id = percent_encode_name(style_id);
    let fo_frag = set_style_fo_fragment(*bold, *italic, font_name.as_deref(), *font_size_pt);

    // Existing style?  Direct `style:style` children of `office:styles`,
    // `style:name` matched in either the encoded or the raw form (first-wins).
    let existing = direct_children_with(styles_node, "style")
        .into_iter()
        .find(|s| {
            matches!(dom_attr(s, "name"), Some(n) if n == encoded_id.as_str() || n == style_id.as_str())
        });

    if let Some(style_node) = existing {
        let carries_any = bold.is_some()
            || italic.is_some()
            || font_name.is_some()
            || font_size_pt.is_some()
            || based_on.is_some();
        if !carries_any {
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                &format!(
                    "modifying existing style `{}` carries no properties (all fields None)",
                    style_id
                ),
            )]);
        }
        let span = node_span(style_node);
        let end = span.end().min(source.len());
        if span.offset >= end {
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                "the style element has no source span",
            )]);
        }
        let full = &source[span.offset..end];
        let parsed = parse_tag(full).ok_or_else(|| {
            vec![not_applicable(
                "set_style",
                odf_type,
                "cannot parse the style element opening tag",
            )]
        })?;
        let open = &full[..parsed.total_len];
        let open_span = ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        };
        let self_closing = parsed.total_len - parsed.body_end == 2;
        let qname = std::str::from_utf8(&open[1..parsed.name_end]).map_err(|_| {
            vec![not_applicable(
                "set_style",
                odf_type,
                "style element name is not valid UTF-8",
            )]
        })?;
        let tp_prefix = prefix_of(&open[1..parsed.name_end])
            .unwrap_or("style")
            .to_string();

        // parent-style-name surgery on the style opening tag (encoded value —
        // consistent with the create-path naming).
        let mut tag_mut: Option<Vec<u8>> = None;
        if let Some(base) = based_on {
            let insert_qname = style_prefix.map(|p| format!("{}:parent-style-name", p));
            match set_tag_attr(
                open,
                &parsed,
                "parent-style-name",
                insert_qname.as_deref(),
                &percent_encode_name(base),
            ) {
                Some(t) => tag_mut = Some(t),
                None => {
                    return Err(vec![not_applicable(
                        "set_style",
                        odf_type,
                        "cannot insert style:parent-style-name: the `style` namespace prefix is not declared in styles.xml",
                    )])
                }
            }
        }

        let mut mutations: Vec<PlannedMutation> = Vec::new();
        // Folded into a single combined rewrite when the style element is
        // self-closing and a text-properties fragment must be inserted (two
        // mutations on one span would self-conflict).
        let mut combined: Option<Vec<u8>> = None;
        if !fo_frag.is_empty() {
            let fo_prefix = ns_prefix_for(doc_ns, NS_FO).ok_or_else(|| {
                vec![not_applicable(
                    "set_style",
                    odf_type,
                    "the `fo` namespace prefix is not declared in styles.xml (cannot write fo:* text properties)",
                )]
            })?;
            let tp_xml = format!(
                "<{}:text-properties{}/>",
                tp_prefix,
                fo_attr_string(&fo_frag, fo_prefix)
            );
            if let Some(tp) = direct_child(style_node, "text-properties") {
                // Surgery on the existing text-properties opening tag.
                let tp_span = node_span(tp);
                let tp_end = tp_span.end().min(source.len());
                if tp_span.offset >= tp_end {
                    return Err(vec![not_applicable(
                        "set_style",
                        odf_type,
                        "the style:text-properties element has no source span",
                    )]);
                }
                let tp_full = &source[tp_span.offset..tp_end];
                let tp_parsed = parse_tag(tp_full).ok_or_else(|| {
                    vec![not_applicable(
                        "set_style",
                        odf_type,
                        "cannot parse the style:text-properties opening tag",
                    )]
                })?;
                let new_tp = apply_tag_attrs(tp_full, &fo_frag, fo_prefix, "set_style", odf_type)?;
                mutations.push(PlannedMutation::new(
                    ByteSpan {
                        offset: tp_span.offset,
                        length: tp_parsed.total_len,
                    },
                    MutationKind::ReplaceText(String::from_utf8_lossy(&new_tp).into_owned()),
                    format!("set_style modify text-properties of `{}`", style_id),
                ));
            } else if self_closing {
                // Combined: the self-closing style element becomes paired
                // around the new text-properties (carrying the parent-style-name
                // surgery if any).
                let base = tag_mut.clone().unwrap_or_else(|| open.to_vec());
                let base_parsed = parse_tag(&base).ok_or_else(|| {
                    vec![not_applicable(
                        "set_style",
                        odf_type,
                        "cannot parse the rewritten style element opening tag",
                    )]
                })?;
                let mut out = Vec::with_capacity(base.len() + tp_xml.len() + qname.len() + 4);
                out.extend_from_slice(&base[..base_parsed.body_end]);
                out.push(b'>');
                out.extend_from_slice(tp_xml.as_bytes());
                out.extend_from_slice(b"</");
                out.extend_from_slice(qname.as_bytes());
                out.push(b'>');
                combined = Some(out);
            } else {
                // Paired style without text-properties: insert the fragment as
                // the style element's first child (zero-length, right after the
                // opening tag — disjoint from the opening-tag surgery above).
                mutations.push(PlannedMutation::new(
                    ByteSpan {
                        offset: span.offset + parsed.total_len,
                        length: 0,
                    },
                    MutationKind::ReplaceText(tp_xml),
                    format!("set_style add text-properties to `{}`", style_id),
                ));
            }
        }
        // The style opening tag rewrite — folded into the combined rewrite when
        // one was built (self-closing + text-properties insert).
        let tag_replacement = match combined {
            Some(c) => Some(c),
            None => tag_mut.clone(),
        };
        if let Some(t) = tag_replacement {
            mutations.push(PlannedMutation::new(
                open_span,
                MutationKind::ReplaceText(String::from_utf8_lossy(&t).into_owned()),
                format!("set_style modify `{}`", style_id),
            ));
        }
        if mutations.is_empty() {
            // Unreachable behind the carries_any guard — defend honestly.
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                &format!("modifying style `{}` produced no mutation", style_id),
            )]);
        }
        return Ok(mutations);
    }

    // Create: append a new `style:style` as the last child of `office:styles`
    // (a self-closing `office:styles` is converted to paired form around it).
    let style_pfx = style_prefix.ok_or_else(|| {
        vec![not_applicable(
            "set_style",
            odf_type,
            "the `style` namespace prefix is not declared in styles.xml (cannot create a style:style)",
        )]
    })?;
    let mut new_style = format!(
        "<{}:style {}:{}=\"{}\" {}:{}=\"{}\"",
        style_pfx,
        style_pfx,
        "name",
        escape_attr_text(&encoded_id),
        style_pfx,
        "family",
        family
    );
    if !name.is_empty() && name != style_id {
        new_style.push_str(&format!(
            " {}:{}=\"{}\"",
            style_pfx,
            "display-name",
            escape_attr_text(name)
        ));
    }
    if let Some(base) = based_on {
        new_style.push_str(&format!(
            " {}:{}=\"{}\"",
            style_pfx,
            "parent-style-name",
            escape_attr_text(&percent_encode_name(base))
        ));
    }
    if fo_frag.is_empty() {
        // Bare style: self-closing (documented v1 shape).
        new_style.push_str("/>");
    } else {
        let fo_prefix = ns_prefix_for(doc_ns, NS_FO).ok_or_else(|| {
            vec![not_applicable(
                "set_style",
                odf_type,
                "the `fo` namespace prefix is not declared in styles.xml (cannot write fo:* text properties)",
            )]
        })?;
        new_style.push('>');
        new_style.push_str(&format!(
            "<{}:text-properties{}/>",
            style_pfx,
            fo_attr_string(&fo_frag, fo_prefix)
        ));
        new_style.push_str(&format!("</{}:style>", style_pfx));
    }
    let label = format!("set_style create `{}`", style_id);
    let ss_span = node_span(styles_node);
    let ss_end = ss_span.end().min(source.len());
    if ss_span.offset >= ss_end {
        return Err(vec![not_applicable(
            "set_style",
            odf_type,
            "office:styles has no source span",
        )]);
    }
    let ss_full = &source[ss_span.offset..ss_end];
    let ss_parsed = parse_tag(ss_full).ok_or_else(|| {
        vec![not_applicable(
            "set_style",
            odf_type,
            "cannot parse the office:styles opening tag",
        )]
    })?;
    if ss_parsed.total_len - ss_parsed.body_end == 2 {
        let open = &ss_full[..ss_parsed.total_len];
        let qname = std::str::from_utf8(&open[1..ss_parsed.name_end]).map_err(|_| {
            vec![not_applicable(
                "set_style",
                odf_type,
                "office:styles name is not valid UTF-8",
            )]
        })?;
        let mut out = Vec::with_capacity(ss_parsed.total_len + new_style.len() + qname.len() + 4);
        out.extend_from_slice(&open[..ss_parsed.body_end]);
        out.push(b'>');
        out.extend_from_slice(new_style.as_bytes());
        out.extend_from_slice(b"</");
        out.extend_from_slice(qname.as_bytes());
        out.push(b'>');
        Ok(vec![PlannedMutation::new(
            ByteSpan {
                offset: ss_span.offset,
                length: ss_parsed.total_len,
            },
            MutationKind::ReplaceText(String::from_utf8_lossy(&out).into_owned()),
            label,
        )])
    } else {
        let open_tag_end = ss_span.offset + ss_parsed.total_len;
        let close_start = rfind_bytes(&source[open_tag_end..ss_end], b"</")
            .map(|p| open_tag_end + p)
            .ok_or_else(|| {
                vec![not_applicable(
                    "set_style",
                    odf_type,
                    "office:styles has no closing tag within its span",
                )]
            })?;
        if close_start <= open_tag_end {
            return Err(vec![not_applicable(
                "set_style",
                odf_type,
                "office:styles has empty or self-closing content",
            )]);
        }
        Ok(vec![PlannedMutation::new(
            ByteSpan {
                offset: close_start,
                length: 0,
            },
            MutationKind::ReplaceText(new_style),
            label,
        )])
    }
}

// ---------------------------------------------------------------------------
// assign_style (odt)
// ---------------------------------------------------------------------------

/// `assign_style` — set/replace `text:style-name` on a paragraph's opening tag
/// (byte-exact attribute surgery: replacing keeps the existing attribute's
/// qname; inserting resolves *any* prefix the document declares for the text
/// namespace URI).  The style need **not** exist in `styles.xml` — ODF allows
/// undeclared style names (an unknown `style-name` falls back to the default).
/// Run anchors are refused with `ODF-E-022` naming the enclosing paragraph.
fn plan_assign_style<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc: &XmlDocument,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (elem, style_id) = match op {
        PatchOp::AssignStyle { elem, style_id } => (elem, style_id),
        _ => return Ok(Vec::new()),
    };
    let id = elem.as_str();
    if style_id.is_empty() {
        return Err(vec![not_applicable(
            "assign_style",
            odf_type,
            "empty `style_id`",
        )]);
    }
    let loc = resolve_paragraph_anchor(index, ir_ids, id, "assign_style", odf_type)?;
    let span = node_span(loc.node);
    let end = span.end().min(source.len());
    if span.offset >= end {
        return Err(vec![not_applicable(
            "assign_style",
            odf_type,
            "the paragraph node has no source span",
        )]);
    }
    let full = &source[span.offset..end];
    let parsed = parse_tag(full).ok_or_else(|| {
        vec![not_applicable(
            "assign_style",
            odf_type,
            "cannot parse the paragraph opening tag",
        )]
    })?;
    let open = &full[..parsed.total_len];
    let insert_qname = ns_prefix_for(&doc.namespaces, NS_TEXT).map(|p| format!("{}:style-name", p));
    let new_tag = set_tag_attr(open, &parsed, "style-name", insert_qname.as_deref(), style_id)
        .ok_or_else(|| {
            vec![not_applicable(
                "assign_style",
                odf_type,
                "cannot insert text:style-name: no prefix for the text namespace is declared in content.xml scope",
            )]
        })?;
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&new_tag).into_owned()),
        format!("assign_style `{}` on {}", style_id, id),
    )])
}

// ---------------------------------------------------------------------------
// set_cell_comment (ods)
// ---------------------------------------------------------------------------

/// Collect every `office:name` value of an `office:annotation` in the tree
/// (depth-first), for the first-free-`anno{n}` scan.
fn collect_annotation_names(node: &XmlNode, out: &mut HashSet<String>) {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == "annotation" {
            if let Some(n) = dom_attr(node, "name") {
                out.insert(n.to_string());
            }
        }
        for child in children {
            collect_annotation_names(child, out);
        }
    }
}

/// `set_cell_comment` — insert an `<office:annotation>` (the exact shape of
/// [`annotation_xml`]'s builder, so `comments::collect_annotations` reads it
/// back) as the **first child** of the target `table:table-cell`.  A documented
/// v1 simplification: no `office:annotations` container, no per-sheet comment
/// part.  The sheet is resolved by name over the direct `table:table` children
/// of `office:spreadsheet` (effective name = `table:name` or `"Sheet1"`, the
/// reader's convention); 0 or >1 matches is `ODF-E-021`.  Cell refs are strict
/// A1 (malformed ⇒ `ODF-E-022`); coordinates that address no real cell go
/// through [`ods_cell_addressing_refusal`].  `office:name` is the first free
/// `anno{n}`; the author defaults to `"stichos"`; `dc:date` is the current UTC
/// time.  The builder declares `xmlns:dc`/`xmlns:text` inline, so no root
/// namespace declaration is required (and none is injected).
fn plan_set_cell_comment(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, cell_ref, text, author) = match op {
        PatchOp::SetCellComment {
            sheet_name,
            cell_ref,
            text,
            author,
        } => (sheet_name, cell_ref, text, author),
        _ => return Ok(Vec::new()),
    };
    let sheets: Vec<&XmlNode> = find_first_element_descendant(&doc.root, "spreadsheet")
        .map(direct_child_sheet_list)
        .unwrap_or_default();
    let sheet = resolve_sheet_by_name(
        &sheets,
        sheet_name,
        &format!("{}!{}", sheet_name, cell_ref),
        odf_type,
    )?;
    let (row, col) = parse_a1_ref(cell_ref).ok_or_else(|| {
        vec![not_applicable(
            "set_cell_comment",
            odf_type,
            &format!(
                "malformed cell reference `{}` (expected strict A1: column letters + 1-based row, no `$` anchors)",
                cell_ref
            ),
        )]
    })?;
    // Guard: a sheet containing a fully-covered row cannot be addressed by
    // A1/slot coordinates (the reader and ods_sheet_row_slots both drop such
    // rows, shifting every coordinate below them) — refuse before the lookup
    // misaddresses.
    let covered = ods_fully_covered_rows(sheet);
    if !covered.is_empty() {
        return Err(vec![ods_fully_covered_sheet_refusal(
            sheet_name,
            "set_cell_comment",
            odf_type,
            &covered,
        )]);
    }
    let cell = match ods_lookup_cell(sheet, row, col) {
        CellLookup::Found(c) => c,
        lookup => {
            return Err(vec![ods_cell_addressing_refusal(
                &lookup,
                row,
                col,
                "set_cell_comment",
                odf_type,
                &format!("{}!{}", sheet_name, cell_ref),
            )])
        }
    };
    // First free `anno{n}` (scanning every existing annotation name in the
    // document, so the auto-generated name stays unique).
    let mut used: HashSet<String> = HashSet::new();
    collect_annotation_names(&doc.root, &mut used);
    let mut n = 1usize;
    let anno_name = loop {
        let cand = format!("anno{}", n);
        if !used.contains(&cand) {
            break cand;
        }
        n += 1;
    };
    let author_name = author.clone().unwrap_or_else(|| "stichos".to_string());
    let child_xml = annotation_xml(
        Some(&anno_name),
        &escape_attr_text(&author_name),
        &utc_now_iso(),
        &escape_content_text(text),
    );
    let label = format!("set_cell_comment {}!{}", sheet_name, cell_ref);
    Ok(vec![first_child_insert_mutation(
        cell,
        source,
        &child_xml,
        "set_cell_comment",
        odf_type,
        label,
    )?])
}

/// The direct `table:table` children of an `office:spreadsheet` (worksheets),
/// in document order.
fn direct_child_sheet_list(node: &XmlNode) -> Vec<&XmlNode> {
    direct_children_with(node, "table")
}

// ---------------------------------------------------------------------------
// W6.4-B: sheet lifecycle, merge/unmerge, formula, ODP shape/slide-text ops
// ---------------------------------------------------------------------------

/// The literal `of` formula-syntax namespace (the ODF formula grammar prefix).
/// LibreOffice requires it bound in scope for a `table:formula` to evaluate;
/// [`plan_write_formula`] guarantees the binding (root-declared, or inserted
/// inline on the target cell when the document does not declare it).
const NS_OF: &str = "urn:oasis:names:tc:opendocument:xmlns:of:1.2";

/// The worksheets of the first `office:spreadsheet`: direct `table:table`
/// children in document order.
fn ods_spreadsheet_sheets(doc: &XmlDocument) -> Vec<&XmlNode> {
    find_first_element_descendant(&doc.root, "spreadsheet")
        .map(direct_child_sheet_list)
        .unwrap_or_default()
}

/// Resolve a worksheet by `table:name` (missing `table:name` ⇒ `"Sheet1"`,
/// the reader's convention).  Exactly one match wins; 0 matches is `ODF-E-021`
/// "no sheet named ... (available sheets: ...)", >1 is `ODF-E-021` ambiguous.
/// `target` is the address the diagnostic quotes (`Data!A1`, a sheet name,
/// ...).  Shared by `set_cell_comment` and the W6.4-B sheet ops so the
/// diagnostics stay identical across them.
fn resolve_sheet_by_name<'a>(
    sheets: &[&'a XmlNode],
    sheet_name: &str,
    target: &str,
    odf_type: &str,
) -> Result<&'a XmlNode, Vec<Diagnostic>> {
    let matching: Vec<&&XmlNode> = sheets
        .iter()
        .filter(|s| dom_attr(s, "name").unwrap_or("Sheet1") == sheet_name)
        .collect();
    match matching.len() {
        1 => Ok(matching[0]),
        0 => {
            let available = if sheets.is_empty() {
                "none".to_string()
            } else {
                sheets
                    .iter()
                    .map(|s| dom_attr(s, "name").unwrap_or("Sheet1").to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            Err(vec![Diagnostic::new(
                "ODF-E-021",
                Severity::Error,
                format!(
                    "element target `{}` is not resolvable in {} content.xml: no sheet named `{}` (available sheets: {})",
                    target, odf_type, sheet_name, available
                ),
            )])
        }
        _ => Err(vec![Diagnostic::new(
            "ODF-E-021",
            Severity::Error,
            format!(
                "element target `{}` is not resolvable in {} content.xml: sheet name `{}` is ambiguous ({} sheets match — pass a unique name)",
                target,
                odf_type,
                sheet_name,
                matching.len()
            ),
        )]),
    }
}

/// The result of a *covered-aware* `(row, col)` lookup ([`ods_lookup_cell_ex`]):
/// merge/unmerge must locate covered placeholder nodes, not just value cells.
enum MergeCellLookup<'a> {
    /// A real `table:table-cell` DOM node.
    Cell(&'a XmlNode),
    /// A covered placeholder: `table:covered-table-cell` (the ODF-schema /
    /// LibreOffice element) or the reader's `table:covered-cell` local-name
    /// convention.  Addressable for inspection/rewrite, not a value cell.
    Covered(&'a XmlNode),
    /// `table:table-column` pseudo-row position (present in IR, no DOM node).
    PseudoRow,
    /// The coordinate addresses nothing.
    NotFound,
}

/// Covered-aware positional cell lookup: the [`CellLookup`] walk of
/// [`ods_lookup_cell`], except covered placeholders are *located* (as nodes),
/// and covered cells advance `ci` by their `number-columns-repeated` (the
/// LibreOffice row-below encoding puts one `table:covered-table-cell
/// table:number-columns-repeated="W"` in each row below a W-column merge —
/// advancing by 1 would misalign every column after the merge).  `table:empty-cell`
/// still advances `ci` by 1 and resolves to [`MergeCellLookup::NotFound`] (as in
/// [`ods_lookup_cell`]).  The fixture `covered:table-cell` convention (local
/// name `table-cell`) counts as a [`MergeCellLookup::Cell`], consistent with
/// [`ods_lookup_cell`] and the reader (don't chase the fixture).
fn ods_lookup_cell_ex(sheet: &XmlNode, row: usize, col: usize) -> MergeCellLookup<'_> {
    let slots = ods_sheet_row_slots(sheet);
    match slots.get(row) {
        None => MergeCellLookup::NotFound,
        Some(RowSlot::Pseudo { columns }) => {
            if col < *columns {
                MergeCellLookup::PseudoRow
            } else {
                MergeCellLookup::NotFound
            }
        }
        Some(RowSlot::Real(row_node)) => {
            let XmlNode::Element { children, .. } = row_node else {
                return MergeCellLookup::NotFound;
            };
            let mut ci = 0usize;
            for child in children {
                if let XmlNode::Element { name, .. } = child {
                    if name.local_name == "table-cell" {
                        if ci == col {
                            return MergeCellLookup::Cell(child);
                        }
                        ci += ods_columns_repeated(child);
                    } else if name.local_name == "covered-table-cell"
                        || name.local_name == "covered-cell"
                    {
                        if ci == col {
                            return MergeCellLookup::Covered(child);
                        }
                        ci += ods_columns_repeated(child);
                    } else if name.local_name == "empty-cell" {
                        ci += 1;
                    }
                    if ci > col {
                        return MergeCellLookup::NotFound;
                    }
                }
            }
            MergeCellLookup::NotFound
        }
    }
}

/// The first `number-columns-spanned`/`number-rows-spanned` attribute on `node`
/// that is not `1` (an existing-merge indicator): `Some((attr, value))`.  An
/// unparseable value counts as "spanned" (conservative refusal).
fn ods_spanned_attr(node: &XmlNode) -> Option<(&'static str, &str)> {
    for attr in ["number-columns-spanned", "number-rows-spanned"] {
        if let Some(v) = dom_attr(node, attr) {
            let n = v.trim().parse::<usize>().ok();
            if n != Some(1) {
                return Some((attr, v));
            }
        }
    }
    None
}

/// The merge footprint of a cell carrying `number-columns-spanned`/
/// `number-rows-spanned` > 1: `Some((w, h))` — the merge's width and height
/// (a missing attribute counts as 1).  `None` when the cell is not a merge
/// master.
fn ods_merge_master(node: &XmlNode) -> Option<(usize, usize)> {
    let cols = dom_attr(node, "number-columns-spanned")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let rows = dom_attr(node, "number-rows-spanned")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    if cols > 1 || rows > 1 {
        Some((cols, rows))
    } else {
        None
    }
}

/// Parse a strict A1 range `A1:B3` (both endpoints strict A1 via
/// [`parse_a1_ref`], no `$` anchors, no cross-sheet `!`).  Returns
/// `((row0, col0), (row1, col1))` 0-based.  `None` on any malformed side or
/// when the range is reversed on either axis (end before start) — callers
/// refuse with `ODF-E-022`.  Unlike the XLSX W4 path (which normalizes to
/// min/max corner order) a reversed range is a refusal, not a rewrite.
fn parse_a1_range(s: &str) -> Option<((usize, usize), (usize, usize))> {
    let mut parts = s.split(':');
    let start_str = parts.next()?;
    let end_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let start = parse_a1_ref(start_str)?;
    let end = parse_a1_ref(end_str)?;
    if end.0 < start.0 || end.1 < start.1 {
        return None;
    }
    Some((start, end))
}

/// The A1 column letters for a 0-based column index (0 → `A`, 27 → `AB`).
fn a1_col_letters(col: usize) -> String {
    let mut n = col + 1;
    let mut out = Vec::new();
    while n > 0 {
        let (div, rem) = ((n - 1) / 26, (n - 1) % 26);
        out.push((b'A' + rem as u8) as char);
        n = div;
    }
    out.reverse();
    out.into_iter().collect()
}

/// The A1 label of a 0-based coordinate (row 0, col 0 → `A1`).
fn a1_label(row: usize, col: usize) -> String {
    format!("{}{}", a1_col_letters(col), row + 1)
}

/// The effective namespace bindings in scope of `target`: one `(prefix, uri)`
/// pair per prefix, the `uri` being the *innermost* declaration of that prefix
/// along the root→`target` path (correct XML shadowing), in first-declaration
/// order.  [`XmlDocument::namespaces`] holds only the root declarations, so the
/// corpus fixtures (which declare `xmlns:svg` on `draw:page`, or bind the table
/// URI to a second `covered` prefix) need this tree walk.
fn ns_bindings_at(doc: &XmlDocument, target: &XmlNode) -> Vec<(String, String)> {
    let mut scope: Vec<&crate::xml::Namespace> = Vec::new();
    let mut out: Vec<(String, String)> = Vec::new();
    ns_collect_bindings(&doc.root, target, &mut scope, &mut out);
    out
}

/// Walk root→`target` carrying the scope stack (backtracked via `truncate`); on
/// reaching `target`, fold the scope into `out` with innermost-wins per prefix.
fn ns_collect_bindings<'a>(
    node: &'a XmlNode,
    target: &XmlNode,
    scope: &mut Vec<&'a crate::xml::Namespace>,
    out: &mut Vec<(String, String)>,
) -> bool {
    let XmlNode::Element {
        namespaces,
        children,
        ..
    } = node
    else {
        return false;
    };
    let pushed = scope.len();
    scope.extend(namespaces.iter());
    if std::ptr::eq(node, target) {
        for ns in scope.iter() {
            match out.iter_mut().find(|(p, _)| *p == ns.prefix) {
                Some(slot) => slot.1 = ns.uri.clone(), // innermost wins
                None => out.push((ns.prefix.clone(), ns.uri.clone())),
            }
        }
        scope.truncate(pushed);
        return true;
    }
    for child in children {
        if ns_collect_bindings(child, target, scope, out) {
            scope.truncate(pushed);
            return true;
        }
    }
    scope.truncate(pushed);
    false
}

/// The canonical ODF prefix for a namespace URI — the idiomatic qualification
/// prefix.  Used to prefer `table:…` over a secondary prefix bound to the same
/// URI (the corpus fixtures bind the table URI to a `covered` prefix as well).
fn canonical_ns_prefix(uri: &str) -> &'static str {
    match uri {
        NS_TABLE => "table",
        NS_TEXT => "text",
        NS_FO => "fo",
        "urn:oasis:names:tc:opendocument:xmlns:office:1.0" => "office",
        "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" => "draw",
        crate::odp::NS_SVG => "svg",
        NS_OF => "of",
        _ => "",
    }
}

/// The prefix to qualify an attribute in namespace `uri` at `target`: the
/// canonical prefix when bound to `uri` in the target's scope, else the
/// first-declared prefix bound to `uri` (any valid prefix will do).
fn ns_prefix_at_node(doc: &XmlDocument, target: &XmlNode, uri: &str) -> Option<String> {
    let bindings = ns_bindings_at(doc, target);
    let canonical = canonical_ns_prefix(uri);
    if !canonical.is_empty() && bindings.iter().any(|(p, u)| p == canonical && u == uri) {
        return Some(canonical.to_string());
    }
    bindings.into_iter().find(|(_, u)| u == uri).map(|(p, _)| p)
}

/// Whether the literal prefix `prefix` is bound to `uri` in the scope of
/// `target` (the `of` formula-syntax check of `write_formula`).  Innermost-wins:
/// a deeper re-binding of `prefix` to a different URI shadows the outer one.
fn ns_prefix_bound(doc: &XmlDocument, target: &XmlNode, prefix: &str, uri: &str) -> bool {
    ns_bindings_at(doc, target)
        .iter()
        .any(|(p, u)| p == prefix && u == uri)
}

/// Insert a namespace declaration (` xmlns:{prefix}="{uri}"`) just before a
/// tag's `>`/`/>`.  Refuses when the tag already carries *any* attribute with
/// the declaration's local name (byte-exact honesty — never clobber an
/// unrelated attribute such as `loext:of`).
fn insert_ns_decl(tag: &[u8], parsed: &ParsedTag, prefix: &str, uri: &str) -> Option<Vec<u8>> {
    if parsed.attrs.iter().any(|a| a.local == prefix) {
        return None;
    }
    let total = parsed.total_len.min(tag.len());
    let decl = format!("xmlns:{}=\"{}\"", prefix, uri);
    let mut out = Vec::with_capacity(total + decl.len() + 2);
    out.extend_from_slice(&tag[..parsed.body_end]);
    out.push(b' ');
    out.extend_from_slice(decl.as_bytes());
    out.extend_from_slice(&tag[parsed.body_end..total]);
    Some(out)
}

/// Byte-surgical attribute removal from an opening tag: drop every attribute
/// whose local name is in `locals` (the rest preserved verbatim).  Output is
/// bounded to the parsed opening tag.  `None` on malformed input.
fn remove_tag_attrs(tag: &[u8], parsed: &ParsedTag, locals: &[&str]) -> Option<Vec<u8>> {
    let total = parsed.total_len.min(tag.len());
    let mut out: Vec<u8> = Vec::with_capacity(total);
    out.extend_from_slice(&tag[..parsed.name_end]);
    for a in &parsed.attrs {
        if locals.contains(&a.local) {
            continue;
        }
        out.extend_from_slice(&tag[a.full_start..a.full_end]);
    }
    out.extend_from_slice(&tag[parsed.body_end..total]);
    Some(out)
}

/// Convert a point measurement to an ODF length string: 3-decimal centimetres
/// with trailing zeros stripped (72pt → `2.54cm`, 200pt → `7.056cm`).  `None`
/// on non-finite input (the caller refuses with `ODF-E-022`).
fn pt_to_odf_length(pt: f64) -> Option<String> {
    if !pt.is_finite() {
        return None;
    }
    let cm = pt * 2.54 / 72.0;
    let mut s = format!("{:.3}", cm);
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    Some(format!("{}cm", s))
}

/// Translate a [`PatchOp::WriteFormula`] operand into the ODF `table:formula`
/// syntax.  `Err(reason)` ⇒ the caller refuses with `ODF-E-022`.
///
/// - ODF-native (`of:` prefix) → passed through verbatim (trimmed).  The
///   project formula engine does not validate pass-through formulas — a user's
///   `of:=SUM([.A1:.A4])` (bracketed, as LibreOffice writes) is preserved
///   byte-exact; the read path's formula diagnostics stay honest.
/// - OOXML-style (leading `=`) → the body is rewritten as `of:={body}` and
///   validated against the project formula engine (refusal check + parse), so
///   everything written here round-trips cleanly through `read_ods`.  Note the
///   engine cannot parse structured references (`[.A1:.B4]` — its tokenizer
///   refuses `[`/`]`), so the OOXML→ODF translation emits **bracket-free**
///   references (`=SUM(A1:B4)` → `of:=SUM(A1:B4)`); LibreOffice evaluates both
///   forms identically once the `of` prefix is bound.  Cross-sheet (`!`) and
///   structured (`[`/`]`) references are refused.
/// - Anything else (no prefix, empty, unbalanced parens) → `Err(reason)`.
fn translate_formula(input: &str) -> Result<String, String> {
    let t = input.trim();
    if t.is_empty() {
        return Err("empty formula".to_string());
    }
    if let Some(rest) = t.strip_prefix("of:") {
        if rest.trim().is_empty() {
            return Err("formula carries the `of:` syntax prefix but no formula body".to_string());
        }
        return Ok(t.to_string());
    }
    let Some(body) = t.strip_prefix('=') else {
        return Err(format!(
            "formula `{}` is neither ODF-native (`of:`…) nor OOXML-style (leading `=`)",
            input
        ));
    };
    let body = body.trim();
    if body.is_empty() {
        return Err("formula carries `=` but no body".to_string());
    }
    if body.contains('!') || body.contains('[') || body.contains(']') {
        return Err(
            "cross-sheet (`!`) and structured (`[`/`]`) references are not supported (v1 is same-sheet only)".to_string(),
        );
    }
    let mut depth = 0i64;
    for c in body.chars() {
        if c == '(' {
            depth += 1;
        } else if c == ')' {
            depth -= 1;
            if depth < 0 {
                return Err("unbalanced parentheses".to_string());
            }
        }
    }
    if depth != 0 {
        return Err("unbalanced parentheses".to_string());
    }
    // Validate against the project formula engine so the written formula
    // round-trips: refused syntax (external workbooks, array functions, macro
    // references, DDE, deep nesting) and parse errors are rejected here, not
    // discovered on read.
    if let Some(code) = crate::formula::check_refusal(body) {
        return Err(format!(
            "formula refused by the evaluator ({}: {:?})",
            crate::formula::gp_f_code_str(code),
            code
        ));
    }
    crate::formula::parse_formula(body)
        .map_err(|e| format!("formula does not parse: {}", e.message))?;
    Ok(format!("of:={}", body))
}

/// `write_formula` (ods) — store a formula on the **first** sheet's cell at
/// `cell_ref` (strict A1, 1-based; the op carries no sheet name — same
/// first-sheet convention as the XLSX W4 path).  The formula is translated to
/// ODF `table:formula` syntax (see [`translate_formula`]); no cached value is
/// fabricated or stripped and `office:value-type` is left alone (the
/// refuse-eval policy: stichos never invents values).  The literal `of` prefix
/// must be bound to [`NS_OF`] in the cell's scope — when the document does not
/// declare it, the declaration is inserted inline on the cell (LibreOffice
/// requires the binding for the formula to evaluate; without it LO yields
/// `#VALUE!`).  Pseudo-row coordinates refuse `ODF-E-021`; covered placeholders
/// and malformed refs refuse `ODF-E-022`.
fn plan_write_formula(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (cell_ref, formula) = match op {
        PatchOp::WriteFormula { cell_ref, formula } => (cell_ref, formula),
        _ => return Ok(Vec::new()),
    };
    let sheets = ods_spreadsheet_sheets(doc);
    let Some(sheet) = sheets.first() else {
        return Err(vec![not_applicable(
            "write_formula",
            odf_type,
            "the content.xml has no table:table sheet to write the formula to",
        )]);
    };
    let sheet_name = dom_attr(sheet, "name").unwrap_or("Sheet1");
    let target = format!("{}!{}", sheet_name, cell_ref);
    let (row, col) = parse_a1_ref(cell_ref).ok_or_else(|| {
        vec![not_applicable(
            "write_formula",
            odf_type,
            &format!(
                "malformed cell reference `{}` (expected strict A1: column letters + 1-based row, no `$` anchors)",
                cell_ref
            ),
        )]
    })?;
    // Guard: a sheet containing a fully-covered row cannot be addressed by
    // A1/slot coordinates (the reader and ods_sheet_row_slots both drop such
    // rows, shifting every coordinate below them) — refuse before the lookup
    // misaddresses.
    let covered = ods_fully_covered_rows(sheet);
    if !covered.is_empty() {
        return Err(vec![ods_fully_covered_sheet_refusal(
            sheet_name,
            "write_formula",
            odf_type,
            &covered,
        )]);
    }
    let translated = translate_formula(formula).map_err(|reason| {
        vec![not_applicable(
            "write_formula",
            odf_type,
            &format!("formula `{}`: {}", formula, reason),
        )]
    })?;
    let cell = match ods_lookup_cell_ex(sheet, row, col) {
        MergeCellLookup::Cell(c) => c,
        MergeCellLookup::Covered(_) => {
            return Err(vec![not_applicable(
                "write_formula",
                odf_type,
                &format!(
                    "{} addresses a merge placeholder (covered cell), not a value cell",
                    target
                ),
            )]);
        }
        MergeCellLookup::PseudoRow => {
            return Err(vec![Diagnostic::new(
                "ODF-E-021",
                Severity::Error,
                format!(
                    "element target `{}` is not resolvable in {} content.xml: write_formula (row {}, col {}) is present in IR but no matching DOM node (table:table-column pseudo-cell)",
                    target, odf_type, row, col
                ),
            )]);
        }
        MergeCellLookup::NotFound => {
            return Err(vec![not_applicable(
                "write_formula",
                odf_type,
                &format!(
                    "{} addresses no cell in the sheet (out of range or swallowed by number-columns-repeated)",
                    target
                ),
            )]);
        }
    };
    let tpfx = ns_prefix_at_node(doc, cell, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "write_formula",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the cell's scope",
        )]
    })?;
    let span = node_span(cell);
    let end = span.end().min(source.len());
    let full = &source[span.offset..end];
    let parsed = parse_tag(full).ok_or_else(|| {
        vec![not_applicable(
            "write_formula",
            odf_type,
            "cannot parse the cell opening tag",
        )]
    })?;
    let mut new_open = set_tag_attr(
        full,
        &parsed,
        "formula",
        Some(&format!("{}:formula", tpfx)),
        &translated,
    )
    .ok_or_else(|| {
        vec![not_applicable(
            "write_formula",
            odf_type,
            "cannot rewrite the cell opening tag",
        )]
    })?;
    // Guarantee the literal `of` prefix binding (LibreOffice requirement).
    if !ns_prefix_bound(doc, cell, "of", NS_OF) {
        let parsed2 = parse_tag(&new_open).ok_or_else(|| {
            vec![not_applicable(
                "write_formula",
                odf_type,
                "cannot re-parse the cell opening tag",
            )]
        })?;
        new_open = insert_ns_decl(&new_open, &parsed2, "of", NS_OF).ok_or_else(|| {
            vec![not_applicable(
                "write_formula",
                odf_type,
                "cannot insert the `of` formula-namespace declaration (the cell already carries an attribute named `of`)",
            )]
        })?;
    }
    let label = format!("write_formula {}", target);
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&new_open).into_owned()),
        label,
    )])
}

/// `merge_cells` (ods) — merge the A1 range into a single cell using
/// LibreOffice's encoding: the master cell carries `table:number-columns-spanned`
/// (W > 1) and `table:number-rows-spanned` (H > 1); each covered column of the
/// master's row becomes a bare `<table:covered-table-cell/>`; each row below
/// the master gets one `<table:covered-table-cell
/// table:number-columns-repeated="W"/>` replacing the range's cells at the
/// range's first column.  Every coordinate of the range must be a real,
/// unmerged cell (covered placeholders and spanned masters refuse — overlapping
/// merges are forbidden, mirroring the XLSX W4 `OOX-E-052` semantics);
/// single-cell and reversed ranges refuse `ODF-E-022` (mirroring `OOX-E-051`);
/// pseudo-row coordinates refuse `ODF-E-021`.  Covered cells' *values* are
/// discarded (LibreOffice keeps only the master's value).
fn plan_merge_cells(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, range) = match op {
        PatchOp::MergeCells { sheet_name, range } => (sheet_name, range),
        _ => return Ok(Vec::new()),
    };
    let sheets = ods_spreadsheet_sheets(doc);
    let sheet = resolve_sheet_by_name(
        &sheets,
        sheet_name,
        &format!("{}!{}", sheet_name, range),
        odf_type,
    )?;
    let (start, end) = parse_a1_range(range).ok_or_else(|| {
        vec![not_applicable(
            "merge_cells",
            odf_type,
            &format!(
                "malformed cell range `{}` (expected strict `start:end` A1 refs, no `$` anchors, end not before start)",
                range
            ),
        )]
    })?;
    if start == end {
        return Err(vec![not_applicable(
            "merge_cells",
            odf_type,
            &format!(
                "single-cell range `{}` (Excel/ODF forbid single-cell merges — mirror of the XLSX W4 OOX-E-051 semantics)",
                range
            ),
        )]);
    }
    // Guard (a): a sheet that already contains a fully-covered row cannot be
    // addressed by A1/slot coordinates (the reader and ods_sheet_row_slots both
    // drop such rows) — refuse before any lookup misaddresses.
    let covered = ods_fully_covered_rows(sheet);
    if !covered.is_empty() {
        return Err(vec![ods_fully_covered_sheet_refusal(
            sheet_name,
            "merge_cells",
            odf_type,
            &covered,
        )]);
    }
    let (r0, c0) = start;
    let (r1, c1) = end;
    let w = c1 - c0 + 1;
    let h = r1 - r0 + 1;
    let tpfx = ns_prefix_at_node(doc, sheet, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "merge_cells",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the sheet's scope",
        )]
    })?;
    // Full-coordinate scan: every cell of the range must be a real, unmerged
    // cell before any byte is touched (atomic refusal).
    let mut cells: Vec<Vec<&XmlNode>> = Vec::with_capacity(h);
    for r in r0..=r1 {
        let mut row_cells: Vec<&XmlNode> = Vec::with_capacity(w);
        for c in c0..=c1 {
            let label = a1_label(r, c);
            match ods_lookup_cell_ex(sheet, r, c) {
                MergeCellLookup::Cell(node) => {
                    if let Some((attr, value)) = ods_spanned_attr(node) {
                        return Err(vec![not_applicable(
                            "merge_cells",
                            odf_type,
                            &format!(
                                "range `{}` overlaps an existing merge ({}=\"{}\" on {})",
                                range, attr, value, label
                            ),
                        )]);
                    }
                    row_cells.push(node);
                }
                MergeCellLookup::Covered(_) => {
                    return Err(vec![not_applicable(
                        "merge_cells",
                        odf_type,
                        &format!(
                            "range `{}` overlaps an existing merge (covered placeholder at {})",
                            range, label
                        ),
                    )]);
                }
                MergeCellLookup::PseudoRow => {
                    return Err(vec![Diagnostic::new(
                        "ODF-E-021",
                        Severity::Error,
                        format!(
                            "element target `{}!{}` is not resolvable in {} content.xml: merge_cells (row {}, col {}) is present in IR but no matching DOM node (table:table-column pseudo-cell)",
                            sheet_name, label, odf_type, r, c
                        ),
                    )]);
                }
                MergeCellLookup::NotFound => {
                    return Err(vec![not_applicable(
                        "merge_cells",
                        odf_type,
                        &format!(
                            "range `{}` addresses no cell at {} (out of range or swallowed by number-columns-repeated)",
                            range, label
                        ),
                    )]);
                }
            }
        }
        cells.push(row_cells);
    }
    // Guard (b): a full-width multi-row merge would reduce every row below the
    // master to covered placeholders → those rows become fully-covered (dropped
    // by the reader and the coordinate layer), shifting every A1 coordinate below
    // them.  Refuse rather than silently misaddress.  H=1 merges never create such
    // a row (the master's row keeps its master cell → still qualifies).
    if h > 1 {
        let slots = ods_sheet_row_slots(sheet);
        for r in (r0 + 1)..=r1 {
            // The scan above proved every range cell is a real cell, so slot r is
            // a qualifying row node here.
            let Some(RowSlot::Real(row_node)) = slots.get(r) else {
                continue;
            };
            if ods_row_would_be_fully_covered(row_node, c0, c1) {
                return Err(vec![not_applicable(
                    "merge_cells",
                    odf_type,
                    &format!(
                        "merge {}x{} at `{}` would fully cover row {} — full-width multi-row merges are refused because the ODS reader/coordinate layer skips fully-covered rows (A1 coordinates below them would misaddress); narrow the merge or use H=1",
                        w,
                        h,
                        range,
                        a1_label(r, 0)
                    ),
                )]);
            }
        }
    }
    let mut mutations: Vec<PlannedMutation> = Vec::new();
    // (a) master opening tag: the spanned attributes (only the > 1 axes).
    let master = cells[0][0];
    let mut master_attrs: Vec<(String, String)> = Vec::new();
    if w > 1 {
        master_attrs.push(("number-columns-spanned".to_string(), w.to_string()));
    }
    if h > 1 {
        master_attrs.push(("number-rows-spanned".to_string(), h.to_string()));
    }
    let mspan = node_span(master);
    let m_end = mspan.end().min(source.len());
    let m_full = &source[mspan.offset..m_end];
    let m_parsed = parse_tag(m_full).ok_or_else(|| {
        vec![not_applicable(
            "merge_cells",
            odf_type,
            "cannot parse the master cell opening tag",
        )]
    })?;
    let m_open = apply_tag_attrs(m_full, &master_attrs, &tpfx, "merge_cells", odf_type)?;
    mutations.push(PlannedMutation::new(
        ByteSpan {
            offset: mspan.offset,
            length: m_parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&m_open).into_owned()),
        format!("merge_cells {}!{} master spanned attrs", sheet_name, range),
    ));
    // (b) master row: each covered column becomes a bare covered placeholder.
    for c in (c0 + 1)..=c1 {
        let node = cells[0][c - c0];
        mutations.push(PlannedMutation::new(
            node_span(node),
            MutationKind::ReplaceText(format!("<{}:covered-table-cell/>", tpfx)),
            format!(
                "merge_cells {}!{} covered placeholder {}",
                sheet_name,
                range,
                a1_label(r0, c)
            ),
        ));
    }
    // (c) rows below: one covered placeholder with number-columns-repeated=W
    //     replaces the range's cells at the range's first column.
    let covered_below = if w > 1 {
        format!(
            "<{}:covered-table-cell {}:number-columns-repeated=\"{}\"/>",
            tpfx, tpfx, w
        )
    } else {
        format!("<{}:covered-table-cell/>", tpfx)
    };
    for r in (r0 + 1)..=r1 {
        let first = node_span(cells[r - r0][0]);
        let last = node_span(cells[r - r0][w - 1]);
        let start_off = first.offset.min(last.offset);
        let end_off = first.end().max(last.end());
        mutations.push(PlannedMutation::new(
            ByteSpan {
                offset: start_off,
                length: end_off - start_off,
            },
            MutationKind::ReplaceText(covered_below.clone()),
            format!(
                "merge_cells {}!{} row {} covered placeholder",
                sheet_name,
                range,
                r + 1
            ),
        ));
    }
    Ok(mutations)
}

/// `unmerge_cells` (ods) — remove the merge whose master falls inside the
/// given range, restoring the covered cells to plain `table:table-cell` nodes
/// (the inverse of [`plan_merge_cells`]: the master row's covered placeholders
/// become one plain cell per column, and each row below's
/// `number-columns-repeated` placeholder becomes **W individual** plain cells —
/// a documented deviation from a single repeated cell, so every column of the
/// restored row stays individually addressable).  Covered cells' *values* are
/// not restored (they were discarded at merge time).  A range intersecting no
/// merge refuses `ODF-E-022` (never a silent no-op, mirroring the XLSX W4
/// `OOX-E-053` semantics); more than one master in the range refuses
/// `ODF-E-022` (v1 unmerges one merge per operation); an inconsistent merge
/// structure (a master claiming more cells than the sheet holds) refuses
/// `ODF-E-022`.  Single-cell ranges are allowed (the range is a detection
/// window).
fn plan_unmerge_cells(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, range) = match op {
        PatchOp::UnmergeCells { sheet_name, range } => (sheet_name, range),
        _ => return Ok(Vec::new()),
    };
    let sheets = ods_spreadsheet_sheets(doc);
    let sheet = resolve_sheet_by_name(
        &sheets,
        sheet_name,
        &format!("{}!{}", sheet_name, range),
        odf_type,
    )?;
    let (start, end) = parse_a1_range(range).ok_or_else(|| {
        vec![not_applicable(
            "unmerge_cells",
            odf_type,
            &format!(
                "malformed cell range `{}` (expected strict `start:end` A1 refs, no `$` anchors, end not before start)",
                range
            ),
        )]
    })?;
    let (r0, c0) = start;
    let (r1, c1) = end;
    // Guard: a sheet containing a fully-covered row cannot be addressed by
    // A1/slot coordinates (the reader and ods_sheet_row_slots both drop such
    // rows, shifting every coordinate below them) — refuse before the
    // master-detection scan misaddresses.  (A full-width merge that created such
    // a row is itself refused at merge time; this catches files that already
    // carry one, e.g. an LO-produced full-width merge.)
    let covered = ods_fully_covered_rows(sheet);
    if !covered.is_empty() {
        return Err(vec![ods_fully_covered_sheet_refusal(
            sheet_name,
            "unmerge_cells",
            odf_type,
            &covered,
        )]);
    }
    // Detection scan: find merge masters (spanned > 1) in the range.
    let mut masters: Vec<(&XmlNode, usize, usize, usize, usize)> = Vec::new();
    for r in r0..=r1 {
        for c in c0..=c1 {
            if let MergeCellLookup::Cell(node) = ods_lookup_cell_ex(sheet, r, c) {
                if let Some((w, h)) = ods_merge_master(node) {
                    if !masters.iter().any(|(n, ..)| std::ptr::eq(*n, node)) {
                        masters.push((node, r, c, w, h));
                    }
                }
            }
        }
    }
    if masters.is_empty() {
        return Err(vec![not_applicable(
            "unmerge_cells",
            odf_type,
            &format!(
                "range `{}` intersects no existing merge (no merge master with number-columns/rows-spanned > 1 in range — never a silent no-op, mirror of the XLSX W4 OOX-E-053 semantics)",
                range
            ),
        )]);
    }
    if masters.len() > 1 {
        return Err(vec![not_applicable(
            "unmerge_cells",
            odf_type,
            &format!(
                "range `{}` intersects {} existing merges — v1 unmerges one merge per operation (pass a range around a single master)",
                range,
                masters.len()
            ),
        )]);
    }
    let (master, rm, cm, w, h) = masters.remove(0);
    let tpfx = ns_prefix_at_node(doc, sheet, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "unmerge_cells",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the sheet's scope",
        )]
    })?;
    let mut mutations: Vec<PlannedMutation> = Vec::new();
    // (a) master: drop the spanned attributes.
    let mspan = node_span(master);
    let m_end = mspan.end().min(source.len());
    let m_full = &source[mspan.offset..m_end];
    let m_parsed = parse_tag(m_full).ok_or_else(|| {
        vec![not_applicable(
            "unmerge_cells",
            odf_type,
            "cannot parse the master cell opening tag",
        )]
    })?;
    let m_open = remove_tag_attrs(
        m_full,
        &m_parsed,
        &["number-columns-spanned", "number-rows-spanned"],
    )
    .ok_or_else(|| {
        vec![not_applicable(
            "unmerge_cells",
            odf_type,
            "cannot rewrite the master cell opening tag",
        )]
    })?;
    mutations.push(PlannedMutation::new(
        ByteSpan {
            offset: mspan.offset,
            length: m_parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&m_open).into_owned()),
        format!(
            "unmerge_cells {}!{} master spanned attrs",
            sheet_name, range
        ),
    ));
    // (b) master row: covered placeholders → plain cells.
    for c in (cm + 1)..(cm + w) {
        let label = a1_label(rm, c);
        match ods_lookup_cell_ex(sheet, rm, c) {
            MergeCellLookup::Covered(node) => {
                mutations.push(PlannedMutation::new(
                    node_span(node),
                    MutationKind::ReplaceText(format!("<{}:table-cell/>", tpfx)),
                    format!("unmerge_cells {}!{} restore {}", sheet_name, range, label),
                ));
            }
            MergeCellLookup::Cell(_) => {
                return Err(vec![not_applicable(
                    "unmerge_cells",
                    odf_type,
                    &format!(
                        "merge structure inconsistent: expected a covered placeholder at {}, found a table:table-cell",
                        label
                    ),
                )]);
            }
            MergeCellLookup::PseudoRow => {
                return Err(vec![Diagnostic::new(
                    "ODF-E-021",
                    Severity::Error,
                    format!(
                        "element target `{}!{}` is not resolvable in {} content.xml: unmerge_cells (row {}, col {}) is present in IR but no matching DOM node (table:table-column pseudo-cell)",
                        sheet_name, label, odf_type, rm, c
                    ),
                )]);
            }
            MergeCellLookup::NotFound => {
                return Err(vec![not_applicable(
                    "unmerge_cells",
                    odf_type,
                    &format!(
                        "merge structure inconsistent: {} addresses no cell (the master's number-columns-spanned exceeds the row's cells)",
                        label
                    ),
                )]);
            }
        }
    }
    // (c) rows below: the repeated placeholder → W individual plain cells.
    let restored_row: String = vec![format!("<{}:table-cell/>", tpfx); w].join("");
    for r in (rm + 1)..(rm + h) {
        let label = a1_label(r, cm);
        match ods_lookup_cell_ex(sheet, r, cm) {
            MergeCellLookup::Covered(node) => {
                mutations.push(PlannedMutation::new(
                    node_span(node),
                    MutationKind::ReplaceText(restored_row.clone()),
                    format!(
                        "unmerge_cells {}!{} restore row {}",
                        sheet_name,
                        range,
                        r + 1
                    ),
                ));
            }
            MergeCellLookup::Cell(_) => {
                return Err(vec![not_applicable(
                    "unmerge_cells",
                    odf_type,
                    &format!(
                        "merge structure inconsistent: expected a covered placeholder at {}, found a table:table-cell",
                        label
                    ),
                )]);
            }
            MergeCellLookup::PseudoRow => {
                return Err(vec![Diagnostic::new(
                    "ODF-E-021",
                    Severity::Error,
                    format!(
                        "element target `{}!{}` is not resolvable in {} content.xml: unmerge_cells (row {}, col {}) is present in IR but no matching DOM node (table:table-column pseudo-cell)",
                        sheet_name, label, odf_type, r, cm
                    ),
                )]);
            }
            MergeCellLookup::NotFound => {
                return Err(vec![not_applicable(
                    "unmerge_cells",
                    odf_type,
                    &format!(
                        "merge structure inconsistent: {} addresses no cell (the master's number-rows-spanned exceeds the sheet's rows)",
                        label
                    ),
                )]);
            }
        }
    }
    Ok(mutations)
}

/// The minimal worksheet [`PatchOp::AddSheet`] inserts: one
/// `table:table-column` (no `number-columns-repeated` — no pseudo-row, so the
/// reader qualifies the sheet) and one row with one empty cell (A1 addresses a
/// real, empty cell).
fn ods_minimal_sheet_xml(tpfx: &str, name: &str) -> String {
    format!(
        "<{p}:table {p}:name=\"{n}\"><{p}:table-column/><{p}:table-row><{p}:table-cell/></{p}:table-row></{p}:table>",
        p = tpfx,
        n = escape_attr_text(name)
    )
}

/// The offset just before the spreadsheet root's closing tag (the append
/// position for [`PatchOp::AddSheet`]/[`PatchOp::CopySheet`]).  A self-closing
/// root refuses honestly.
fn ods_root_append_offset(
    root: &XmlNode,
    source: &[u8],
    op_name: &str,
    odf_type: &str,
) -> Result<usize, Vec<Diagnostic>> {
    let rspan = node_span(root);
    let r_end = rspan.end().min(source.len());
    let region = &source[rspan.offset..r_end];
    let close = rfind_bytes(region, b"</").ok_or_else(|| {
        vec![not_applicable(
            op_name,
            odf_type,
            "cannot locate the office:spreadsheet closing tag (self-closing root?)",
        )]
    })?;
    Ok(rspan.offset + close)
}

/// `add_sheet` (ods) — insert a minimal worksheet.  `position` is the 0-based
/// index among the document's `table:table` sheets; `None` appends at the end
/// (a position equal to the sheet count also appends — mirror of the XLSX W4
/// semantics).  Empty/duplicate names and out-of-range positions refuse
/// `ODF-E-022`.  `meta.xml` is not updated (v1: a sheet is valid without a
/// meta entry; the reader qualifies it from `content.xml` alone).
fn plan_add_sheet(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, position) = match op {
        PatchOp::AddSheet {
            sheet_name,
            position,
        } => (sheet_name, *position),
        _ => return Ok(Vec::new()),
    };
    if sheet_name.trim().is_empty() {
        return Err(vec![not_applicable(
            "add_sheet",
            odf_type,
            "sheet name must not be empty",
        )]);
    }
    let Some(root) = ods_find_root(&doc.root) else {
        return Err(vec![not_applicable(
            "add_sheet",
            odf_type,
            "the content.xml has no office:spreadsheet element",
        )]);
    };
    let sheets = direct_child_sheet_list(root);
    if let Some(p) = position {
        if p > sheets.len() {
            return Err(vec![not_applicable(
                "add_sheet",
                odf_type,
                &format!(
                    "position {} out of range (the workbook has {} sheet(s) — 0-based index, {} appends)",
                    p,
                    sheets.len(),
                    sheets.len()
                ),
            )]);
        }
    }
    if sheets
        .iter()
        .any(|s| dom_attr(s, "name").unwrap_or("Sheet1") == sheet_name.as_str())
    {
        return Err(vec![not_applicable(
            "add_sheet",
            odf_type,
            &format!("sheet name `{}` already exists", sheet_name),
        )]);
    }
    let tpfx = ns_prefix_at_node(doc, root, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "add_sheet",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the document scope",
        )]
    })?;
    let sheet_xml = ods_minimal_sheet_xml(&tpfx, sheet_name);
    let insert_offset = match position {
        Some(p) if p < sheets.len() => node_span(sheets[p]).offset,
        _ => ods_root_append_offset(root, source, "add_sheet", odf_type)?,
    };
    let label = format!("add_sheet `{}`", sheet_name);
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: insert_offset,
            length: 0,
        },
        MutationKind::ReplaceText(sheet_xml),
        label,
    )])
}

/// `delete_sheet` (ods) — remove the worksheet node.  Refuses the workbook's
/// only sheet (`ODF-E-022`, mirror of the XLSX W4 OOX-E-045 semantics) and
/// unknown/ambiguous names (`ODF-E-021`).  References to the deleted sheet in
/// other sheets' formulas are NOT rewritten (v1 limitation, mirror of the XLSX
/// W4 semantics).
fn plan_delete_sheet(
    _source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let sheet_name = match op {
        PatchOp::DeleteSheet { sheet_name } => sheet_name,
        _ => return Ok(Vec::new()),
    };
    let Some(root) = ods_find_root(&doc.root) else {
        return Err(vec![not_applicable(
            "delete_sheet",
            odf_type,
            "the content.xml has no office:spreadsheet element",
        )]);
    };
    let sheets = direct_child_sheet_list(root);
    let sheet = resolve_sheet_by_name(&sheets, sheet_name, sheet_name, odf_type)?;
    if sheets.len() <= 1 {
        return Err(vec![not_applicable(
            "delete_sheet",
            odf_type,
            &format!(
                "`{}` is the workbook's only sheet — refusing to delete (a workbook must keep ≥1 sheet)",
                sheet_name
            ),
        )]);
    }
    let label = format!("delete_sheet `{}`", sheet_name);
    Ok(vec![PlannedMutation::new(
        node_span(sheet),
        MutationKind::DeleteNode,
        label,
    )])
}

/// `rename_sheet` (ods) — rewrite the sheet's `table:name` attribute only;
/// formula/defined-name references in other sheets are NOT rewritten (v1
/// limitation, mirror of the XLSX W4 semantics).  Empty `new_name` or a
/// duplicate name refuses `ODF-E-022`; an unknown/ambiguous sheet refuses
/// `ODF-E-021`.  Unlike the XLSX W4 path (case-insensitive duplicate check)
/// the match is exact — ODF sheet names are case-sensitive.
fn plan_rename_sheet(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, new_name) = match op {
        PatchOp::RenameSheet {
            sheet_name,
            new_name,
        } => (sheet_name, new_name),
        _ => return Ok(Vec::new()),
    };
    if new_name.trim().is_empty() {
        return Err(vec![not_applicable(
            "rename_sheet",
            odf_type,
            "new sheet name must not be empty",
        )]);
    }
    let Some(root) = ods_find_root(&doc.root) else {
        return Err(vec![not_applicable(
            "rename_sheet",
            odf_type,
            "the content.xml has no office:spreadsheet element",
        )]);
    };
    let sheets = direct_child_sheet_list(root);
    let sheet = resolve_sheet_by_name(&sheets, sheet_name, sheet_name, odf_type)?;
    if sheets.iter().any(|s| {
        !std::ptr::eq(*s, sheet) && dom_attr(s, "name").unwrap_or("Sheet1") == new_name.as_str()
    }) {
        return Err(vec![not_applicable(
            "rename_sheet",
            odf_type,
            &format!("sheet name `{}` already exists", new_name),
        )]);
    }
    let tpfx = ns_prefix_at_node(doc, sheet, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "rename_sheet",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the sheet's scope",
        )]
    })?;
    let span = node_span(sheet);
    let end = span.end().min(source.len());
    let full = &source[span.offset..end];
    let parsed = parse_tag(full).ok_or_else(|| {
        vec![not_applicable(
            "rename_sheet",
            odf_type,
            "cannot parse the sheet opening tag",
        )]
    })?;
    let new_open = set_tag_attr(
        full,
        &parsed,
        "name",
        Some(&format!("{}:name", tpfx)),
        new_name,
    )
    .ok_or_else(|| {
        vec![not_applicable(
            "rename_sheet",
            odf_type,
            "cannot rewrite the sheet opening tag",
        )]
    })?;
    let label = format!("rename_sheet `{}` → `{}`", sheet_name, new_name);
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&new_open).into_owned()),
        label,
    )])
}

/// `reorder_sheet` (ods) — move the worksheet to a new 0-based position by
/// deleting its node span and re-inserting the raw bytes at the target offset
/// (a stretch beyond the XLSX W4 op wording: ODS sheets are inline DOM nodes,
/// so a move is two mutations).  `position >= sheet count` refuses
/// `ODF-E-022`; `position == current` is a no-op success (empty mutation
/// list).  The insert offset is always outside the deleted span (strict
/// `ODF-E-023` inequalities), so the batch never conflicts with itself; other
/// ops on the moved sheet conflict with the delete span (`ODF-E-023`).
fn plan_reorder_sheet(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, position) = match op {
        PatchOp::ReorderSheet {
            sheet_name,
            position,
        } => (sheet_name, *position),
        _ => return Ok(Vec::new()),
    };
    let Some(root) = ods_find_root(&doc.root) else {
        return Err(vec![not_applicable(
            "reorder_sheet",
            odf_type,
            "the content.xml has no office:spreadsheet element",
        )]);
    };
    let sheets = direct_child_sheet_list(root);
    let n = sheets.len();
    if position >= n {
        return Err(vec![not_applicable(
            "reorder_sheet",
            odf_type,
            &format!(
                "position {} out of range (the workbook has {} sheet(s) — 0-based index)",
                position, n
            ),
        )]);
    }
    let sheet = resolve_sheet_by_name(&sheets, sheet_name, sheet_name, odf_type)?;
    let k = sheets
        .iter()
        .position(|s| std::ptr::eq(*s, sheet))
        .ok_or_else(|| {
            vec![not_applicable(
                "reorder_sheet",
                odf_type,
                "internal: the resolved sheet is not in the sheet list",
            )]
        })?;
    if position == k {
        return Ok(Vec::new());
    }
    let span = node_span(sheet);
    let end = span.end().min(source.len());
    let raw = source[span.offset..end].to_vec();
    // The insert offset is always outside [span.offset, end): before the
    // target-predecessor sheet (position < k), before sheets[position+1] or
    // after the last sheet (position > k) — so the delete and the insert never
    // overlap and the offsets stay valid under right-to-left application.
    let insert_offset = if position < k {
        node_span(sheets[position]).offset
    } else if position == n - 1 {
        node_span(sheets[n - 1]).end()
    } else {
        node_span(sheets[position + 1]).offset
    };
    Ok(vec![
        PlannedMutation::new(
            span,
            MutationKind::DeleteNode,
            format!("reorder_sheet delete `{}`", sheet_name),
        ),
        PlannedMutation::new(
            ByteSpan {
                offset: insert_offset,
                length: 0,
            },
            MutationKind::ReplaceText(String::from_utf8_lossy(&raw).into_owned()),
            format!("reorder_sheet insert `{}` at {}", sheet_name, position),
        ),
    ])
}

/// `copy_sheet` (ods) — append a clone of the worksheet with a fresh
/// `table:name`: the source's bytes with only the opening tag's name attribute
/// rewritten.  An empty or duplicate `new_name` refuses `ODF-E-022` (the
/// duplicate check includes the source's own name); an unknown/ambiguous source
/// refuses `ODF-E-021`.  `meta.xml` is not updated (v1).  Known limitation:
/// the clone duplicates the source's content-anchored cell ids (ODS ids are
/// content-anchored and positional), so id resolution is first-wins on the
/// clone — documented, not fixed (v1).
fn plan_copy_sheet(
    source: &[u8],
    doc: &XmlDocument,
    op: &PatchOp,
    odf_type: &str,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (sheet_name, new_name) = match op {
        PatchOp::CopySheet {
            sheet_name,
            new_name,
        } => (sheet_name, new_name),
        _ => return Ok(Vec::new()),
    };
    if new_name.trim().is_empty() {
        return Err(vec![not_applicable(
            "copy_sheet",
            odf_type,
            "new sheet name must not be empty",
        )]);
    }
    let Some(root) = ods_find_root(&doc.root) else {
        return Err(vec![not_applicable(
            "copy_sheet",
            odf_type,
            "the content.xml has no office:spreadsheet element",
        )]);
    };
    let sheets = direct_child_sheet_list(root);
    let sheet = resolve_sheet_by_name(&sheets, sheet_name, sheet_name, odf_type)?;
    if sheets
        .iter()
        .any(|s| dom_attr(s, "name").unwrap_or("Sheet1") == new_name.as_str())
    {
        return Err(vec![not_applicable(
            "copy_sheet",
            odf_type,
            &format!("sheet name `{}` already exists", new_name),
        )]);
    }
    let tpfx = ns_prefix_at_node(doc, sheet, NS_TABLE).ok_or_else(|| {
        vec![not_applicable(
            "copy_sheet",
            odf_type,
            "the `table` namespace prefix (table URI) is not declared in the sheet's scope",
        )]
    })?;
    let span = node_span(sheet);
    let end = span.end().min(source.len());
    let raw = &source[span.offset..end];
    let parsed = parse_tag(raw).ok_or_else(|| {
        vec![not_applicable(
            "copy_sheet",
            odf_type,
            "cannot parse the sheet opening tag",
        )]
    })?;
    let new_open = set_tag_attr(
        raw,
        &parsed,
        "name",
        Some(&format!("{}:name", tpfx)),
        new_name,
    )
    .ok_or_else(|| {
        vec![not_applicable(
            "copy_sheet",
            odf_type,
            "cannot rewrite the sheet opening tag",
        )]
    })?;
    // `new_open` is bounded to the opening tag; append the rest of the sheet
    // (children + closing tag) verbatim.
    let mut clone = new_open;
    clone.extend_from_slice(&raw[parsed.total_len.min(raw.len())..]);
    let insert_offset = ods_root_append_offset(root, source, "copy_sheet", odf_type)?;
    let label = format!("copy_sheet `{}` → `{}`", sheet_name, new_name);
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: insert_offset,
            length: 0,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&clone).into_owned()),
        label,
    )])
}

/// First element (depth-first, pre-order) whose qualified name is
/// `{prefix}:{local}`.
fn find_first_element_descendant_prefixed<'a>(
    node: &'a XmlNode,
    prefix: &str,
    local: &str,
) -> Option<&'a XmlNode> {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == local && name.prefix.as_deref() == Some(prefix) {
            return Some(node);
        }
        for child in children {
            if let Some(found) = find_first_element_descendant_prefixed(child, prefix, local) {
                return Some(found);
            }
        }
    }
    None
}

/// Whether `node` is an element with the given namespace prefix.
fn is_prefixed_node(node: &XmlNode, prefix: &str) -> bool {
    matches!(node, XmlNode::Element { name, .. } if name.prefix.as_deref() == Some(prefix))
}

/// Resolve the (slide, shape) pair for the ODP ops (`set_shape_props`,
/// `set_slide_text`).  The slide id must resolve to a [`TargetKind::Slide`] and
/// the shape id to a [`TargetKind::Shape`]; the shape's byte span must lie
/// inside the slide's — ODP shape ids are kind-degenerate (every shape of a
/// kind shares one id, first-wins), so resolution can land on a shape of a
/// *different* slide; the containment check refuses that honestly instead of
/// patching the wrong shape.
fn resolve_odp_slide_shape<'a>(
    index: &Index<'a>,
    ir_ids: &HashSet<String>,
    slide_id: &str,
    shape_id: &str,
    op_name: &str,
    odf_type: &str,
) -> Result<(&'a XmlNode, &'a XmlNode), Vec<Diagnostic>> {
    let slide = resolve(index, ir_ids, slide_id, odf_type)?;
    if slide.kind != TargetKind::Slide {
        return Err(vec![not_applicable(
            op_name,
            odf_type,
            &format!(
                "slide target `{}` resolves to {:?}, not a slide",
                slide_id, slide.kind
            ),
        )]);
    }
    let shape = resolve(index, ir_ids, shape_id, odf_type)?;
    if shape.kind != TargetKind::Shape {
        return Err(vec![not_applicable(
            op_name,
            odf_type,
            &format!(
                "shape target `{}` resolves to {:?}, not a shape",
                shape_id, shape.kind
            ),
        )]);
    }
    let page_span = node_span(slide.node);
    let shape_span = node_span(shape.node);
    if shape_span.offset < page_span.offset || shape_span.end() > page_span.end() {
        return Err(vec![Diagnostic::new(
            "ODF-E-021",
            Severity::Error,
            format!(
                "element target `{}` is not resolvable in {} content.xml: shape `{}` resolves (first-wins — ODP shape ids are kind-degenerate, every shape of a kind shares one id) to a shape outside slide `{}`; only the first shape of each kind in the document is addressable",
                shape_id, odf_type, shape_id, slide_id
            ),
        )]);
    }
    Ok((slide.node, shape.node))
}

/// `set_shape_props` (odp) — geometry-only v1: writes `svg:x`, `svg:y`,
/// `svg:width`, `svg:height` (centimetres, 3-decimal precision with trailing
/// zeros stripped: 72pt → `2.54cm`, 200pt → `7.056cm`) on the shape's opening
/// tag.  Rotation, fill, and line properties are refused `ODF-E-022` (the whole
/// op — INV-2: never partially applied).  All-geometry-None and non-finite
/// point values refuse `ODF-E-022`.  The `svg` prefix must be declared in the
/// shape's scope (the corpus fixtures declare `xmlns:svg` on `draw:page`, not
/// on the root — the scope walk finds it).
fn plan_set_shape_props<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc: &XmlDocument,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (
        slide_id,
        shape_id,
        x_pt,
        y_pt,
        width_pt,
        height_pt,
        rotation,
        fill_color,
        line_color,
        line_width_pt,
    ) = match op {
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
            line_width_pt,
        } => (
            slide_id,
            shape_id,
            x_pt,
            y_pt,
            width_pt,
            height_pt,
            rotation,
            fill_color,
            line_color,
            line_width_pt,
        ),
        _ => return Ok(Vec::new()),
    };
    let (_slide, shape) = resolve_odp_slide_shape(
        index,
        ir_ids,
        slide_id,
        shape_id,
        "set_shape_props",
        odf_type,
    )?;
    if rotation.is_some() || fill_color.is_some() || line_color.is_some() || line_width_pt.is_some()
    {
        return Err(vec![not_applicable(
            "set_shape_props",
            odf_type,
            "rotation/fill/line properties are not supported for ODP v1 (geometry-only); the whole op is refused (INV-2 — never partially applied)",
        )]);
    }
    let mut geom: Vec<(&str, f64)> = Vec::new();
    if let Some(v) = x_pt {
        geom.push(("x", *v));
    }
    if let Some(v) = y_pt {
        geom.push(("y", *v));
    }
    if let Some(v) = width_pt {
        geom.push(("width", *v));
    }
    if let Some(v) = height_pt {
        geom.push(("height", *v));
    }
    if geom.is_empty() {
        return Err(vec![not_applicable(
            "set_shape_props",
            odf_type,
            "nothing to apply (all geometry fields None)",
        )]);
    }
    let mut attrs: Vec<(String, String)> = Vec::new();
    for (local, pt) in &geom {
        let value = pt_to_odf_length(*pt).ok_or_else(|| {
            vec![not_applicable(
                "set_shape_props",
                odf_type,
                &format!("non-finite point value `{}` on svg:{}", pt, local),
            )]
        })?;
        attrs.push((local.to_string(), value));
    }
    let svfx = ns_prefix_at_node(doc, shape, crate::odp::NS_SVG).ok_or_else(|| {
        vec![not_applicable(
            "set_shape_props",
            odf_type,
            "the `svg` namespace prefix (svg-compatible URI) is not declared in the shape's scope",
        )]
    })?;
    let span = node_span(shape);
    let end = span.end().min(source.len());
    let full = &source[span.offset..end];
    let parsed = parse_tag(full).ok_or_else(|| {
        vec![not_applicable(
            "set_shape_props",
            odf_type,
            "cannot parse the shape opening tag",
        )]
    })?;
    let new_open = apply_tag_attrs(full, &attrs, &svfx, "set_shape_props", odf_type)?;
    let label = format!("set_shape_props geometry on {}", shape_id);
    Ok(vec![PlannedMutation::new(
        ByteSpan {
            offset: span.offset,
            length: parsed.total_len,
        },
        MutationKind::ReplaceText(String::from_utf8_lossy(&new_open).into_owned()),
        label,
    )])
}

/// `set_slide_text` (odp) — replace the shape's text content with a single
/// plain-text `<text:p>` (v1: rich formatting is lost — documented).  The text
/// container resolves in three tiers: (1) the shape's first `office:text`
/// descendant (LibreOffice's real nesting: `draw:frame` → `draw:text-box` →
/// `svg:svg` → `office:text` → `text:p`s); (2) the shape's direct `text:p`
/// children (the reader-fixture nesting — the shape itself is the container);
/// (3) the shape's first `draw:text-box` descendant (the corpus fixtures'
/// nesting: `draw:frame` → `draw:text-box` → `text:p` — an extension beyond
/// the two named shapes, because every corpus ODP fixture nests text that way;
/// without it a 2-tier rule would refuse every corpus file).  The container's
/// interior is replaced with one `<text:p>` (empty text writes a self-closing
/// `<text:p/>`; a self-closing container is converted to paired form around
/// it).  Refuses `ODF-E-022` when the shape has no text container or the
/// `text` prefix is not declared.
fn plan_set_slide_text<'a>(
    index: &Index<'a>,
    source: &[u8],
    op: &PatchOp,
    odf_type: &str,
    ir_ids: &HashSet<String>,
    doc: &XmlDocument,
) -> Result<Vec<PlannedMutation>, Vec<Diagnostic>> {
    let (slide_id, shape_id, text) = match op {
        PatchOp::SetSlideText {
            slide_id,
            shape_id,
            text,
        } => (slide_id, shape_id, text),
        _ => return Ok(Vec::new()),
    };
    let (_slide, shape) = resolve_odp_slide_shape(
        index,
        ir_ids,
        slide_id,
        shape_id,
        "set_slide_text",
        odf_type,
    )?;
    // Tier 1: first office:text descendant.  Tier 2: direct text:p children →
    // the shape itself.  Tier 3: first draw:text-box descendant.
    let container = find_first_element_descendant_prefixed(shape, "office", "text")
        .or_else(|| {
            let has_direct_p = direct_children_with(shape, "p")
                .iter()
                .any(|c| is_prefixed_node(c, "text"));
            if has_direct_p {
                Some(shape)
            } else {
                None
            }
        })
        .or_else(|| find_first_element_descendant_prefixed(shape, "draw", "text-box"));
    let Some(container) = container else {
        return Err(vec![not_applicable(
            "set_slide_text",
            odf_type,
            &format!(
                "shape `{}` has no text container (no office:text descendant, no direct text:p children, no draw:text-box descendant) — set_slide_text v1 supports text shapes",
                shape_id
            ),
        )]);
    };
    let tpfx = ns_prefix_at_node(doc, shape, NS_TEXT).ok_or_else(|| {
        vec![not_applicable(
            "set_slide_text",
            odf_type,
            "the `text` namespace prefix (text URI) is not declared in the shape's scope",
        )]
    })?;
    let p_xml = if text.is_empty() {
        format!("<{}:p/>", tpfx)
    } else {
        format!("<{}:p>{}</{}:p>", tpfx, escape_content_text(text), tpfx)
    };
    let label = format!("set_slide_text on {}", shape_id);
    let cspan = node_span(container);
    let c_end = cspan.end().min(source.len());
    let c_full = &source[cspan.offset..c_end];
    let c_parsed = parse_tag(c_full).ok_or_else(|| {
        vec![not_applicable(
            "set_slide_text",
            odf_type,
            "cannot parse the text container opening tag",
        )]
    })?;
    let self_closing = c_parsed.total_len - c_parsed.body_end == 2;
    let mutation = if self_closing {
        // Convert the self-closing container to paired form around the new text:p.
        first_child_insert_mutation(container, source, &p_xml, "set_slide_text", odf_type, label)?
    } else {
        // Replace the container's interior.
        let open_end = cspan.offset + c_parsed.total_len;
        let close_start = rfind_bytes(&source[open_end..c_end], b"</").map(|p| open_end + p);
        let Some(close_start) = close_start else {
            return Err(vec![not_applicable(
                "set_slide_text",
                odf_type,
                "the text container has no closing tag (malformed?)",
            )]);
        };
        PlannedMutation::new(
            ByteSpan {
                offset: open_end,
                length: close_start - open_end,
            },
            MutationKind::ReplaceText(p_xml),
            label,
        )
    };
    Ok(vec![mutation])
}

// ---------------------------------------------------------------------------
// Trait implementation
// ---------------------------------------------------------------------------

impl PatchExecutor for OdfPatchExecutor {
    type Error = Vec<Diagnostic>;

    fn apply(&self, patch: &[u8]) -> Result<Vec<u8>, Self::Error> {
        let ops: Vec<PatchOp> = serde_json::from_slice(patch).map_err(|e| {
            vec![Diagnostic::new(
                "GP-E-002",
                Severity::Error,
                format!("Invalid patch JSON: {}", e),
            )]
        })?;
        // apply() alone cannot produce output bytes without source data.
        // It just validates and echoes the ops as JSON for round-trip testing.
        serde_json::to_vec(&ops).map_err(|e| {
            vec![Diagnostic::new(
                "GP-E-002",
                Severity::Error,
                format!("Patch serialization error: {}", e),
            )]
        })
    }

    fn apply_op(&self, op: &PatchOp) -> Result<gp_core::patch::ApplyResult, Vec<Diagnostic>> {
        let mut ir = gp_core::ir::IRDocument {
            ir_version: gp_core::ir::IR_VERSION.to_string(),
            root: gp_core::ir::TaggedNode {
                id: gp_core::ir::ElementId::content_anchored("root", &["root"], "empty"),
                tag: "document".to_string(),
                alt_text: None,
                bbox: None,
                children: vec![],
            },
            resolved_styles: None,
        };
        gp_core::patch::apply_op(&mut ir, op)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use gp_core::ir::ElementId;
    use gp_core::patch::{RichRun, RunProperties};

    use crate::comments::collect_annotations;
    use crate::styles::parse_styles;

    use super::*;

    type FileOpts = zip::write::FileOptions<'static, ()>;

    const MIME_ODT: &str = "application/vnd.oasis.opendocument.text";
    const MIME_ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
    const MIME_ODP: &str = "application/vnd.oasis.opendocument.presentation";

    fn eid(s: &str) -> ElementId {
        ElementId::from_str(s)
    }

    /// Build a minimal ODF package: mimetype first (Stored), content.xml, manifest.
    fn build_odf(mime: &str, content_xml: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let stored: FileOpts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflate: FileOpts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(mime.as_bytes()).unwrap();
            w.start_file("content.xml", deflate).unwrap();
            w.write_all(content_xml.as_bytes()).unwrap();
            w.start_file("META-INF/manifest.xml", deflate).unwrap();
            let manifest = format!(
                "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"{}\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/><manifest:default manifest:full-path=\"\" manifest:media-type=\"text/xml\"/></manifest:manifest>",
                mime
            );
            w.write_all(manifest.as_bytes()).unwrap();
            w.finish().unwrap();
        }
        buf
    }

    fn create_minimal_odt() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:body><office:text><text:p>Hello World</text:p><text:p>Duplicate</text:p><text:p>Duplicate</text:p><text:p>Keep <text:span>Span</text:span> Tail</text:p><table:table><table:table-row><table:table-cell><text:p>CellOne</text:p></table:table-cell><table:table-cell><text:p>CellTwo</text:p></table:table-cell></table:table-row></table:table><text:list><text:list-item><text:p>ItemOne</text:p></text:list-item><text:list-item><text:p>ItemTwo</text:p></text:list-item></text:list></office:text></office:body></office:document-content>"#;
        build_odf(MIME_ODT, content)
    }

    /// Same as `create_minimal_odt` but the `fo` prefix is NOT declared (for the
    /// `set_run_props` namespace-guard test).
    fn create_minimal_odt_no_fo() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:text><text:p>Hello World</text:p></office:text></office:body></office:document-content>"#;
        build_odf(MIME_ODT, content)
    }

    fn create_minimal_ods() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell office:value-type="string" office:string-value="Hello"><text:p>Hello</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="42"><text:p>42</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell><text:p>123</text:p></table:table-cell><table:table-cell><text:p>abc</text:p></table:table-cell><table:table-cell office:value-type="boolean" office:boolean-value="true"><text:p>TRUE</text:p></table:table-cell><table:table-cell office:value-type="percentage" office:value="50"><text:p>50%</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// One cell repeated across 3 columns, then a second cell (column index 3).
    fn create_minimal_ods_repeated() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell table:number-columns-repeated="3" office:value-type="string" office:string-value="A"><text:p>A</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="B"><text:p>B</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    fn create_minimal_odp() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:presentation><draw:page draw:name="page1"><draw:text-box><text:p>Shape Text</text:p></draw:text-box></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    /// The `content.xml` part of an ODF package, decoded (for substring asserts).
    fn content_of(bytes: &[u8]) -> String {
        let pkg = parse_odf(bytes).expect("output should parse as an ODF package");
        let part = pkg
            .parts
            .iter()
            .find(|p| p.path == "content.xml")
            .expect("content.xml should be present");
        String::from_utf8_lossy(&part.data).to_string()
    }

    /// The decoded bytes of one part of an ODF package.
    fn part_bytes(bytes: &[u8], path: &str) -> Vec<u8> {
        let pkg = parse_odf(bytes).expect("output should parse as an ODF package");
        pkg.parts
            .iter()
            .find(|p| p.path == path)
            .map(|p| p.data.clone())
            .unwrap_or_default()
    }

    fn exec(bytes: &[u8], fmt: FormatType, ops: &[PatchOp]) -> ExecuteResult {
        OdfPatchExecutor::new().execute(bytes, fmt, ops)
    }

    fn has_code(res: &ExecuteResult, code: &str) -> bool {
        res.diagnostics.iter().any(|d| d.code == code)
    }

    fn run_props(bold: bool, italic: bool) -> RunProperties {
        RunProperties {
            bold,
            italic,
            font_name: None,
            font_size_pt: None,
            ..Default::default()
        }
    }

    fn get_corpus(name: &str) -> Option<Vec<u8>> {
        let path = format!("{}/../../corpus/blobs/{}", env!("CARGO_MANIFEST_DIR"), name);
        std::fs::read(&path).ok()
    }

    /// First id in `bytes` whose located target has kind `kind` (for corpus smokes).
    fn first_id_of_kind(bytes: &[u8], odf_type: &str, kind: TargetKind) -> Option<String> {
        let pkg = parse_odf(bytes).ok()?;
        let part = pkg.parts.iter().find(|p| p.path == "content.xml")?;
        let doc = parse_xml(&part.data).ok()?;
        let index = build_index(odf_type, &doc);
        index
            .by_id
            .iter()
            .find(|(_, locs)| locs.iter().any(|l| l.kind == kind))
            .map(|(id, _)| id.clone())
    }

    // ------------------------------------------------------------------
    // Construction + type detection
    // ------------------------------------------------------------------

    #[test]
    #[allow(clippy::default_constructed_unit_structs)]
    fn test_new_and_default() {
        assert_eq!(OdfPatchExecutor::new(), OdfPatchExecutor::default());
    }

    #[test]
    fn test_detect_odf_type_direct() {
        let pkg = parse_odf(&create_minimal_odt()).unwrap();
        assert_eq!(OdfPatchExecutor::detect_odf_type(&pkg), Some("odt"));
        let pkg = parse_odf(&create_minimal_ods()).unwrap();
        assert_eq!(OdfPatchExecutor::detect_odf_type(&pkg), Some("ods"));
        let pkg = parse_odf(&create_minimal_odp()).unwrap();
        assert_eq!(OdfPatchExecutor::detect_odf_type(&pkg), Some("odp"));
    }

    #[test]
    fn test_detect_type_format_field() {
        assert_eq!(
            exec(&create_minimal_odt(), FormatType::Odt, &[]).format,
            "odt"
        );
        assert_eq!(
            exec(&create_minimal_ods(), FormatType::Ods, &[]).format,
            "ods"
        );
        assert_eq!(
            exec(&create_minimal_odp(), FormatType::Odp, &[]).format,
            "odp"
        );
    }

    // ------------------------------------------------------------------
    // Zero patch (empty op list) — keeps revision_writer's direct path green
    // ------------------------------------------------------------------

    #[test]
    fn test_execute_empty_ops_zero_patch() {
        let src = create_minimal_odt();
        let res = exec(&src, FormatType::Odt, &[]);
        assert!(res.accepted);
        assert!(res.diagnostics.is_empty());
        assert_eq!(res.output, src, "zero patch must be byte-identical");
        assert!(res.changed_parts.is_empty());
        assert!(res.changed_element_ids.is_empty());
        assert_eq!(res.unchanged_parts.len(), 3);
        assert!(res.unchanged_parts.contains(&"content.xml".to_string()));
        assert!(res.unchanged_parts.contains(&"mimetype".to_string()));
    }

    // ------------------------------------------------------------------
    // replace_text
    // ------------------------------------------------------------------

    #[test]
    fn test_replace_text_paragraph() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Hello".into(),
            new: "Hi".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("Hi World"), "{}", out);
        assert!(!out.contains("Hello World"));
        assert_eq!(res.changed_element_ids, vec![pid]);
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        assert!(res.unchanged_parts.contains(&"mimetype".to_string()));
        assert!(!res.unchanged_parts.contains(&"content.xml".to_string()));
    }

    #[test]
    fn test_replace_text_run() {
        let src = create_minimal_odt();
        let rid = odt_eid("run", &["run:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&rid),
            old: "World".into(),
            new: "Earth".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("Hello Earth"));
    }

    #[test]
    fn test_replace_text_first_wins_duplicate_ids() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Duplicate");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Duplicate".into(),
            new: "REPLACED".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert_eq!(
            out.matches("REPLACED").count(),
            1,
            "only the first match is replaced: {}",
            out
        );
        assert_eq!(
            out.matches("Duplicate").count(),
            1,
            "second remains: {}",
            out
        );
    }

    #[test]
    fn test_replace_text_span_scoped() {
        let src = create_minimal_odt();
        // "Keep <text:span>Span</text:span> Tail" — the span run id is for "Span".
        let rid = odt_eid("run", &["run:0"], "Span");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&rid),
            old: "Span".into(),
            new: "XX".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains(">XX<"), "{}", out);
        assert!(
            !out.contains(">Span<"),
            "only the span node changed: {}",
            out
        );
        assert!(out.contains("Keep") && out.contains("Tail"));
    }

    #[test]
    fn test_replace_text_escapes_new() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "World".into(),
            new: "R&D".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("R&amp;D"), "new must be XML-escaped: {}", out);
    }

    #[test]
    fn test_replace_text_empty_old_rejected() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "".into(),
            new: "X".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(res.output.is_empty());
    }

    #[test]
    fn test_replace_text_not_found() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Goodbye".into(),
            new: "X".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_replace_text_unknown_id() {
        let src = create_minimal_odt();
        let ops = vec![PatchOp::ReplaceText {
            elem: eid("id-ffffffffffff"),
            old: "x".into(),
            new: "y".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_replace_text_non_text_target() {
        let src = create_minimal_odt();
        let tid = odt_eid("table", &["table:0"], "");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&tid),
            old: "x".into(),
            new: "y".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    // ------------------------------------------------------------------
    // delete
    // ------------------------------------------------------------------

    #[test]
    fn test_delete_paragraph() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::Delete { elem: eid(&pid) }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(!out.contains("Hello World"), "paragraph removed: {}", out);
        assert_eq!(res.changed_element_ids, vec![pid]);
    }

    #[test]
    fn test_delete_non_deletable() {
        let src = create_minimal_odt();
        let tid = odt_eid("table", &["table:0"], "");
        let ops = vec![PatchOp::Delete { elem: eid(&tid) }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_delete_ods_cell() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 0);
        let ops = vec![PatchOp::Delete { elem: eid(&cid) }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(!content_of(&res.output).contains("Hello"));
    }

    #[test]
    fn test_delete_odp_shape() {
        let src = create_minimal_odp();
        let sid = ElementId::from_content_hash("text-box", &[], "")
            .as_str()
            .to_string();
        let ops = vec![PatchOp::Delete { elem: eid(&sid) }];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(!content_of(&res.output).contains("Shape Text"));
    }

    #[test]
    fn test_is_structural_root() {
        let doc = parse_xml(
            b"<office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"><office:body><office:text><text:p>x</text:p></office:text></office:body></office:document-content>",
        )
        .unwrap();
        assert!(is_structural_root(&doc.root), "root is structural");
        let doc2 = parse_xml(
            b"<text:p xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\">x</text:p>",
        )
        .unwrap();
        assert!(!is_structural_root(&doc2.root), "text:p is not structural");
    }

    // ------------------------------------------------------------------
    // set_cell_value (ods)
    // ------------------------------------------------------------------

    #[test]
    fn test_set_cell_value_string() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 0);
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "World".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("office:string-value=\"World\""), "{}", out);
        assert!(
            out.contains("<text:p>World</text:p>"),
            "text synced: {}",
            out
        );
        assert_eq!(res.changed_element_ids, vec![cid]);
    }

    #[test]
    fn test_set_cell_value_float() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 1);
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "99".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("office:value=\"99\""), "{}", out);
        assert!(out.contains("office:value-type=\"float\""));
    }

    #[test]
    fn test_set_cell_value_infer_float() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(1, 0); // no value-type, text "123"
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "3.14".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(
            out.contains("office:value-type=\"float\""),
            "infers float: {}",
            out
        );
        assert!(out.contains("office:value=\"3.14\""));
    }

    #[test]
    fn test_set_cell_value_infer_string() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(1, 1); // no value-type, text "abc"
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "xyz".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("office:value-type=\"string\""));
        assert!(out.contains("office:string-value=\"xyz\""));
    }

    #[test]
    fn test_set_cell_value_boolean() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(1, 2);
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "false".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("office:boolean-value=\"false\""));
        assert!(out.contains("office:value-type=\"boolean\""));
    }

    #[test]
    fn test_set_cell_value_unsupported_value_type() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(1, 3); // value-type="percentage"
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "60".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_set_cell_value_rejected_on_odt() {
        let src = create_minimal_odt();
        let ops = vec![PatchOp::SetCellValue {
            cell: eid("id-anything"),
            value: "x".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_set_cell_value_non_cell_target() {
        let src = create_minimal_ods();
        let rid = ods_row_id(0);
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&rid),
            value: "x".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_ods_repeated_columns_numbering() {
        let src = create_minimal_ods_repeated();
        // First cell repeats across 3 columns, so "B" lands at column index 3.
        let c3 = ods_cell_id(0, 3);
        let res = exec(
            &src,
            FormatType::Ods,
            &[PatchOp::SetCellValue {
                cell: eid(&c3),
                value: "B2".into(),
            }],
        );
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("office:string-value=\"B2\""));
        // column index 1 was swallowed by the repeat → not indexed.
        let c1 = ods_cell_id(0, 1);
        let res2 = exec(
            &src,
            FormatType::Ods,
            &[PatchOp::SetCellValue {
                cell: eid(&c1),
                value: "x".into(),
            }],
        );
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-021"));
    }

    // ------------------------------------------------------------------
    // replace_text on odp shapes
    // ------------------------------------------------------------------

    #[test]
    fn test_replace_text_odp_shape() {
        let src = create_minimal_odp();
        let sid = ElementId::from_content_hash("text-box", &[], "")
            .as_str()
            .to_string();
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&sid),
            old: "Shape".into(),
            new: "Box".into(),
        }];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("Box Text"));
    }

    // ------------------------------------------------------------------
    // set_run_props (odt)
    // ------------------------------------------------------------------

    #[test]
    fn test_set_run_props_bold_size() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let props = RunProperties {
            bold: true,
            italic: false,
            font_name: None,
            font_size_pt: Some(12.0),
            ..Default::default()
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: eid(&pid),
            props,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("fo:font-weight=\"bold\""), "{}", out);
        assert!(out.contains("fo:font-size=\"12pt\""), "{}", out);
        assert!(out.contains("<text:span"), "wraps in text:span");
    }

    #[test]
    fn test_set_run_props_italic_font() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let props = RunProperties {
            bold: false,
            italic: true,
            font_name: Some("Arial".into()),
            font_size_pt: None,
            ..Default::default()
        };
        let ops = vec![PatchOp::SetRunProps {
            elem: eid(&pid),
            props,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(out.contains("fo:font-style=\"italic\""));
        assert!(out.contains("fo:font-name=\"Arial\""));
    }

    #[test]
    fn test_set_run_props_on_run() {
        let src = create_minimal_odt();
        let rid = odt_eid("run", &["run:0"], "Hello World");
        let ops = vec![PatchOp::SetRunProps {
            elem: eid(&rid),
            props: run_props(true, false),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let out = content_of(&res.output);
        assert!(
            out.contains("<text:span fo:font-weight=\"bold\">Hello World</text:span>"),
            "{}",
            out
        );
    }

    #[test]
    fn test_set_run_props_empty_rejected() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::SetRunProps {
            elem: eid(&pid),
            props: run_props(false, false),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_set_run_props_g6_fields_refused_odt() {
        // G6 (D4): the Wave-G run-prop groups (strike/highlight/vert_align/
        // small_caps) have NO odt route — setting any of them refuses
        // ODF-E-022 honestly instead of silently dropping the fields (the H1
        // silent-accept class).  A supported field alongside an unsupported
        // one still refuses (no partial application).
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        for (label, props) in [
            (
                "strike",
                RunProperties {
                    strike: true,
                    ..Default::default()
                },
            ),
            (
                "highlight",
                RunProperties {
                    highlight: Some("yellow".into()),
                    ..Default::default()
                },
            ),
            (
                "vert_align",
                RunProperties {
                    vert_align: Some("superscript".into()),
                    ..Default::default()
                },
            ),
            (
                "small_caps",
                RunProperties {
                    small_caps: true,
                    ..Default::default()
                },
            ),
            (
                "bold+strike (mixed)",
                RunProperties {
                    bold: true,
                    strike: true,
                    ..Default::default()
                },
            ),
        ] {
            let ops = vec![PatchOp::SetRunProps {
                elem: eid(&pid),
                props,
            }];
            let res = exec(&src, FormatType::Odt, &ops);
            assert!(
                !res.accepted,
                "{label} must refuse, got {:?}",
                res.diagnostics
            );
            assert!(
                has_code(&res, "ODF-E-022"),
                "{label} must refuse ODF-E-022, got {:?}",
                res.diagnostics
            );
            let msg = res
                .diagnostics
                .iter()
                .find(|d| d.code == "ODF-E-022")
                .map(|d| d.message.clone())
                .unwrap_or_default();
            assert!(
                msg.contains("no ODF route"),
                "{label}: unexpected message: {msg}"
            );
        }
    }

    #[test]
    fn test_set_run_props_b1_fields_refused_odt() {
        // B1 (workplan 2026-12-30): the tri-state/value run-prop fields have
        // NO odt route either — setting any of them (including a tri-state
        // Some(false), which IS a real `w:val="0"` mutation) refuses
        // ODF-E-022 honestly instead of silently dropping the fields.
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        for (label, props) in [
            (
                "underline",
                RunProperties {
                    underline: Some("double".into()),
                    ..Default::default()
                },
            ),
            (
                "color",
                RunProperties {
                    color: Some("E2483A".into()),
                    ..Default::default()
                },
            ),
            (
                "caps (tri-state true)",
                RunProperties {
                    caps: Some(true),
                    ..Default::default()
                },
            ),
            (
                "caps (tri-state false)",
                RunProperties {
                    caps: Some(false),
                    ..Default::default()
                },
            ),
            (
                "vanish (tri-state false)",
                RunProperties {
                    vanish: Some(false),
                    ..Default::default()
                },
            ),
            (
                "bold+caps (mixed)",
                RunProperties {
                    bold: true,
                    caps: Some(true),
                    ..Default::default()
                },
            ),
        ] {
            let ops = vec![PatchOp::SetRunProps {
                elem: eid(&pid),
                props,
            }];
            let res = exec(&src, FormatType::Odt, &ops);
            assert!(
                !res.accepted,
                "{label} must refuse, got {:?}",
                res.diagnostics
            );
            assert!(
                has_code(&res, "ODF-E-022"),
                "{label} must refuse ODF-E-022, got {:?}",
                res.diagnostics
            );
        }
    }

    #[test]
    fn test_set_run_props_missing_fo_ns() {
        let src = create_minimal_odt_no_fo();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::SetRunProps {
            elem: eid(&pid),
            props: run_props(true, false),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_set_run_props_rejected_on_ods() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::SetRunProps {
            elem: eid("id-anything"),
            props: run_props(true, false),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    // ------------------------------------------------------------------
    // Unsupported op variants — INV-2 honest rejection (ODF-E-020)
    // ------------------------------------------------------------------

    #[test]
    fn test_unsupported_ops_rejected() {
        let src = create_minimal_odt();
        let cases: Vec<(PatchOp, &str)> = vec![
            (
                PatchOp::Insert {
                    anchor: eid("id-x"),
                    kind: "paragraph".into(),
                },
                "insert",
            ),
            (
                PatchOp::PptxAddSlide {
                    layout_ref: "blank".into(),
                    position: None,
                },
                "pptx_add_slide",
            ),
            // Wave C7a — chart creation is PPTX-scoped; ODF refuses it
            // (ODF-E-020).
            (
                PatchOp::PptxAddChart {
                    slide_id: "0".into(),
                    chart_type: "column_clustered".into(),
                    title: None,
                    categories: vec!["A".into()],
                    series: vec![gp_core::patch::PptxChartSeries {
                        name: "S".into(),
                        values: vec![1.0],
                        x_values: None,
                        bubble_sizes: None,
                        color: None,
                    }],
                    x_pt: None,
                    y_pt: None,
                    width_pt: None,
                    height_pt: None,
                    legend: None,
                    legend_position: None,
                    category_axis_title: None,
                    value_axis_title: None,
                },
                "pptx_add_chart",
            ),
            (
                PatchOp::TrackInsert {
                    anchor: eid("id-x"),
                    kind: "paragraph".into(),
                    author: "a".into(),
                    timestamp: "t".into(),
                },
                "track_insert",
            ),
            (
                PatchOp::TrackDelete {
                    elem: eid("id-x"),
                    author: "a".into(),
                    timestamp: "t".into(),
                },
                "track_delete",
            ),
            // W8 escape hatch — OOXML-scoped; ODF refuses it (ODF-E-020).
            (
                PatchOp::XmlPatch {
                    part: "content.xml".into(),
                    xpath: "//text:p".into(),
                    action: gp_core::patch::XmlPatchAction::SetAttr,
                    xml: None,
                    attrs: None,
                },
                "xml_patch",
            ),
            // Wave A4 (audit V3) — comment-add is DOCX-scoped; ODF refuses it
            // (ODF-E-020).  The odt comment journey is the CLI/MCP
            // comment_writer side path, not a PatchOp route.
            (
                PatchOp::DocxAddComment {
                    anchor: eid("id-x"),
                    text: "note".into(),
                    author: None,
                    initials: None,
                    date: None,
                    runs: None,
                },
                "docx_add_comment",
            ),
            // B5/B6 (workplan 2026-12-30) — table-level props and nested
            // tables are DOCX-scoped; ODF refuses the variants (ODF-E-020).
            (
                PatchOp::DocxSetTableProps {
                    table: eid("id-x"),
                    alignment: None,
                    autofit: None,
                    table_direction: None,
                },
                "docx_set_table_props",
            ),
            (
                PatchOp::DocxAddNestedTable {
                    table: eid("id-x"),
                    row: 0,
                    col: 0,
                    rows: 2,
                    cols: 2,
                    data: None,
                },
                "docx_add_nested_table",
            ),
        ];
        for (op, name) in cases {
            let res = exec(&src, FormatType::Odt, &[op]);
            assert!(!res.accepted, "{} must be rejected", name);
            assert!(has_code(&res, "ODF-E-020"), "{} must yield ODF-E-020", name);
            assert!(
                res.diagnostics.iter().any(|d| d.message.contains(name)),
                "{} message must name the op: {:?}",
                name,
                res.diagnostics
            );
        }
    }

    // ------------------------------------------------------------------
    // Batch semantics: atomic all-or-nothing + overlap conflict
    // ------------------------------------------------------------------

    #[test]
    fn test_batch_atomic_all_or_nothing() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![
            PatchOp::ReplaceText {
                elem: eid(&pid),
                old: "Hello".into(),
                new: "Hi".into(),
            },
            PatchOp::ReplaceText {
                elem: eid("id-ffffffffffff"),
                old: "x".into(),
                new: "y".into(),
            },
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted, "any failure rejects the whole batch");
        assert!(has_code(&res, "ODF-E-021"));
        assert!(res.output.is_empty(), "no output on rejection");
        assert!(res.changed_element_ids.is_empty());
    }

    #[test]
    fn test_batch_conflict_overlapping_delete() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![
            PatchOp::Delete { elem: eid(&pid) },
            PatchOp::Delete { elem: eid(&pid) },
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
    }

    #[test]
    fn test_batch_conflict_overlapping_replace() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![
            PatchOp::ReplaceText {
                elem: eid(&pid),
                old: "Hello".into(),
                new: "A".into(),
            },
            PatchOp::ReplaceText {
                elem: eid(&pid),
                old: "Hello World".into(),
                new: "B".into(),
            },
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
    }

    // ------------------------------------------------------------------
    // Untouched parts stream through byte-identical
    // ------------------------------------------------------------------

    #[test]
    fn test_other_parts_unchanged() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Hello".into(),
            new: "Hi".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted);
        assert_eq!(
            part_bytes(&res.output, "mimetype"),
            part_bytes(&src, "mimetype")
        );
        assert_eq!(
            part_bytes(&res.output, "META-INF/manifest.xml"),
            part_bytes(&src, "META-INF/manifest.xml")
        );
    }

    // ------------------------------------------------------------------
    // PatchExecutor trait surface
    // ------------------------------------------------------------------

    #[test]
    fn test_apply_trait_roundtrip() {
        let ex = OdfPatchExecutor::new();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Hello".into(),
            new: "Hi".into(),
        }];
        let patch = serde_json::to_vec(&ops).unwrap();
        let out = ex.apply(&patch).expect("valid patch JSON should apply");
        let parsed: Vec<PatchOp> = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed.len(), 1);
        let bad = ex.apply(b"not json");
        assert!(bad.is_err());
        assert!(bad.unwrap_err().iter().any(|d| d.code == "GP-E-002"));
    }

    #[test]
    fn test_apply_op_trait_does_not_panic() {
        let ex = OdfPatchExecutor::new();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let op = PatchOp::ReplaceText {
            elem: eid(&pid),
            old: "Hello".into(),
            new: "Hi".into(),
        };
        // Applied against an empty IR document — must not panic.
        let _ = ex.apply_op(&op);
    }

    // ------------------------------------------------------------------
    // Corpus smokes (skip gracefully if a fixture is absent)
    // ------------------------------------------------------------------

    #[test]
    fn test_corpus_zero_patch() {
        for (name, fmt) in [
            ("cjk-text-odt-001.odt", FormatType::Odt),
            ("cjk-text-ods-001.ods", FormatType::Ods),
            ("cjk-text-odp-001.odp", FormatType::Odp),
        ] {
            let Some(src) = get_corpus(name) else {
                continue;
            };
            let res = exec(&src, fmt, &[]);
            assert!(
                res.accepted,
                "{} zero-patch must be accepted: {:?}",
                name, res.diagnostics
            );
            assert_eq!(
                res.output, src,
                "{} zero-patch must be byte-identical",
                name
            );
        }
    }

    #[test]
    fn test_corpus_delete_smoke() {
        let Some(src) = get_corpus("cjk-text-odt-001.odt") else {
            return;
        };
        let Some(pid) = first_id_of_kind(&src, "odt", TargetKind::Paragraph) else {
            return;
        };
        let ops = vec![PatchOp::Delete { elem: eid(&pid) }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(
            res.accepted,
            "corpus delete must be accepted: {:?}",
            res.diagnostics
        );
        assert!(!res.output.is_empty());
        assert!(
            parse_odf(&res.output).is_ok(),
            "output must be a valid package"
        );
    }

    /// Mirror fidelity: every top-level paragraph id (and every non-empty run
    /// id) the ODT reader mints must resolve in the executor's mirrored index.
    /// This is the regression guard for W6.2's id-addressing contract — the ids
    /// `stichos inspect` surfaces are exactly the ids the executor can target.
    #[test]
    fn test_mirror_matches_reader_odt() {
        let Some(src) = get_corpus("cjk-text-odt-001.odt") else {
            return;
        };
        let pkg = parse_odf(&src).expect("corpus odt parses");
        let rr = read_odt(&pkg).expect("reader parses corpus odt");
        let doc: Document = serde_json::from_slice(&rr.ir).expect("IR deserializes");

        let part = pkg
            .parts
            .iter()
            .find(|p| p.path == "content.xml")
            .expect("content.xml present");
        let xdoc = parse_xml(&part.data).expect("content.xml parses");
        let index = build_index("odt", &xdoc);

        let mut paragraphs = 0usize;
        let mut runs = 0usize;
        for section in &doc.sections {
            for item in &section.items {
                if let SectionItem::Paragraph(p) = item {
                    assert!(
                        index.get(p.id.as_str()).is_some(),
                        "reader paragraph id {} must resolve in mirror index",
                        p.id.as_str()
                    );
                    paragraphs += 1;
                    for r in &p.runs {
                        if r.text.trim().is_empty() {
                            continue; // degenerate placeholder runs are not indexed
                        }
                        assert!(
                            index.get(r.id.as_str()).is_some(),
                            "reader run id {} (text {:?}) must resolve in mirror index",
                            r.id.as_str(),
                            r.text
                        );
                        runs += 1;
                    }
                }
            }
        }
        assert!(
            paragraphs > 0,
            "corpus odt should have top-level paragraphs"
        );
        assert!(runs > 0, "corpus odt should have non-empty runs");
    }

    // ------------------------------------------------------------------
    // Tagged-id aliasing — the ids `stichos inspect` surfaces must resolve
    // ------------------------------------------------------------------

    /// An ODS whose sheet leads with a `table:table-column` (repeated ×2), so the
    /// reader mints a value-less pseudo-row ahead of the one real row.
    fn create_minimal_ods_with_column() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Sheet1"><table:table-column table:number-columns-repeated="2"/><table:table-row><table:table-cell office:value-type="string" office:string-value="A"><text:p>A</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="B"><text:p>B</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// The `ir_convert`-minted *tagged* id of the **real** ODS cell at
    /// `(row, col)` — exactly the id `stichos inspect` surfaces.  Pseudo-cells
    /// (empty-path reader id) sharing the same `(row, col)` are skipped.
    fn ods_cell_tagged_id(src: &[u8], row: usize, col: usize) -> Option<String> {
        let pkg = parse_odf(src).ok()?;
        let rr = read_ods(&pkg).ok()?;
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).ok()?;
        for sheet in &ss.sheets {
            for r in &sheet.rows {
                for cell in &r.cells {
                    if cell.row == row
                        && cell.col == col
                        && cell.id.as_str() == ods_cell_id(cell.row, cell.col)
                    {
                        let tag = format!("cell:{},{}", cell.row, cell.col);
                        return Some(
                            ElementId::derive("sheet_cell", &[&tag], cell)
                                .as_str()
                                .to_string(),
                        );
                    }
                }
            }
        }
        None
    }

    /// The tagged id of the first `table:table-column` **pseudo**-cell (value-less,
    /// empty-path reader id) — an element with no DOM node to patch.
    fn ods_pseudo_cell_tagged_id(src: &[u8]) -> Option<String> {
        let pkg = parse_odf(src).ok()?;
        let rr = read_ods(&pkg).ok()?;
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).ok()?;
        for sheet in &ss.sheets {
            for r in &sheet.rows {
                for cell in &r.cells {
                    if cell.id.as_str() != ods_cell_id(cell.row, cell.col) {
                        let tag = format!("cell:{},{}", cell.row, cell.col);
                        return Some(
                            ElementId::derive("sheet_cell", &[&tag], cell)
                                .as_str()
                                .to_string(),
                        );
                    }
                }
            }
        }
        None
    }

    /// The `ir_convert`-minted tagged ids of every ODP shape, in document order —
    /// exactly the ids `stichos inspect` surfaces for shapes.
    fn odp_shape_tagged_ids(src: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let Some(pkg) = parse_odf(src).ok() else {
            return out;
        };
        let Some(rr) = read_odp(&pkg).ok() else {
            return out;
        };
        let Ok(pres) = serde_json::from_slice::<Presentation>(&rr.ir) else {
            return out;
        };
        for slide in &pres.slides {
            for el in &slide.elements {
                out.push(
                    ElementId::derive("shape", &[&format!("shape:{}", el.kind_str())], el)
                        .as_str()
                        .to_string(),
                );
            }
        }
        out
    }

    /// W6.2: a `set_cell_value` addressed by the *tagged* id `stichos inspect`
    /// surfaces (not the reader's content-anchored id) must resolve and apply.
    #[test]
    fn test_ods_tagged_cell_alias_set_cell_value() {
        let src = create_minimal_ods();
        let tagged = ods_cell_tagged_id(&src, 0, 0).expect("cell (0,0) tagged id");
        let reader = ods_cell_id(0, 0);
        assert_ne!(
            tagged, reader,
            "tagged id must differ from reader id (aliasing is required)"
        );
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&tagged),
            value: "World".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(
            res.accepted,
            "tagged id must resolve: {:?}",
            res.diagnostics
        );
        let out = content_of(&res.output);
        assert!(out.contains("office:string-value=\"World\""), "{}", out);
        assert!(
            out.contains("<text:p>World</text:p>"),
            "text synced: {}",
            out
        );
        assert_eq!(res.changed_element_ids, vec![tagged]);
        // The reader id must still resolve too (back-compat).
        let ops2 = vec![PatchOp::SetCellValue {
            cell: eid(&reader),
            value: "Again".into(),
        }];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
    }

    /// End-to-end regression for the reported smoke: on the corpus spreadsheet
    /// (whose sheet leads with a `table:table-column`), `set_cell_value` on the
    /// first *real* cell's inspect id must be accepted and write the float value.
    #[test]
    fn test_e2e_formulas_cached_ods_tagged_cell() {
        let Some(src) = get_corpus("formulas-cached-ods-001.ods") else {
            eprintln!("corpus formulas-cached-ods-001.ods unavailable; skipping");
            return;
        };
        let tagged = ods_cell_tagged_id(&src, 0, 0).expect("first real cell (0,0) tagged id");
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&tagged),
            value: "7".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(
            res.accepted,
            "inspect id must resolve on the corpus ods: {:?}",
            res.diagnostics
        );
        let out = content_of(&res.output);
        assert!(
            out.contains("office:value=\"7\""),
            "float value written: {}",
            out
        );
        assert!(
            out.contains("<text:p>7</text:p>"),
            "visible text synced: {}",
            out
        );
        assert_eq!(res.changed_element_ids, vec![tagged]);
        assert!(
            parse_odf(&res.output).is_ok(),
            "output must be a valid package"
        );
    }

    /// W6.2 (odp): a `replace_text` addressed by the tagged shape id `stichos
    /// inspect` surfaces must resolve (the reader's shape id is kind-degenerate).
    #[test]
    fn test_odp_tagged_shape_alias_replace_text() {
        let src = create_minimal_odp();
        let mut tagged = odp_shape_tagged_ids(&src);
        assert_eq!(tagged.len(), 1, "one shape expected");
        let tagged = tagged.remove(0);
        let reader = ElementId::from_content_hash("text-box", &[], "")
            .as_str()
            .to_string();
        assert_ne!(tagged, reader, "tagged shape id must differ from reader id");
        let ops = vec![PatchOp::ReplaceText {
            elem: eid(&tagged),
            old: "Shape".into(),
            new: "Box".into(),
        }];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(
            res.accepted,
            "tagged shape id must resolve: {:?}",
            res.diagnostics
        );
        assert!(content_of(&res.output).contains("Box Text"));
    }

    /// The float guard: a non-numeric value on a `float` cell is refused with
    /// `ODF-E-022` (it would corrupt the cell); a numeric value still applies.
    #[test]
    fn test_set_cell_value_float_guard() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 1); // float cell (value 42)
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "not-a-number".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("not numeric")),
            "reason must explain the numeric requirement: {:?}",
            res.diagnostics
        );
        // A numeric value on the same float cell is still accepted.
        let ops2 = vec![PatchOp::SetCellValue {
            cell: eid(&cid),
            value: "99".into(),
        }];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        assert!(content_of(&res2.output).contains("office:value=\"99\""));
    }

    /// A `table:table-column` pseudo-cell has no DOM node, so its inspect id must
    /// be honestly refused (`ODF-E-021`, "no matching DOM node") — never a silent
    /// no-op — while the real cell at the same `(row, col)` still resolves.
    #[test]
    fn test_ods_pseudo_cell_honest_rejection() {
        let src = create_minimal_ods_with_column();
        let pseudo = ods_pseudo_cell_tagged_id(&src).expect("pseudo-cell tagged id");
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&pseudo),
            value: "X".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted, "pseudo-cell has no DOM node; must refuse");
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("no matching DOM node")),
            "reason must be the precise no-DOM-match one: {:?}",
            res.diagnostics
        );
        // The real cell shares tag `cell:0,0` but mints a distinct tagged id.
        let real = ods_cell_tagged_id(&src, 0, 0).expect("real cell (0,0) tagged id");
        assert_ne!(pseudo, real, "pseudo and real tagged ids must differ");
        let ops2 = vec![PatchOp::SetCellValue {
            cell: eid(&real),
            value: "Z".into(),
        }];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        assert!(content_of(&res2.output).contains("office:string-value=\"Z\""));
    }

    // ------------------------------------------------------------------
    // csv-created ods (the CREATE path) — the ods e2e edit leg's shape
    // ------------------------------------------------------------------

    /// A `Spreadsheet` IR mirroring the csv `name,qty\napple,3\nbanana,5`
    /// (the e2e ods leg's source): string header row + two data rows with
    /// float second columns.
    fn csv_like_spreadsheet() -> Spreadsheet {
        use gp_core::ir::{Sheet, SheetCell, SheetRow};
        let cell = |row: usize, col: usize, value: &str| SheetCell {
            id: ElementId::from_str("id-000000000000"),
            row,
            col,
            value: Some(value.to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        let row = |cells: Vec<SheetCell>| SheetRow {
            id: ElementId::from_str("id-000000000000"),
            cells,
            height: None,
            hidden: None,
        };
        let mut sheet = Sheet {
            name: "Sheet1".to_string(),
            ..Default::default()
        };
        sheet
            .rows
            .push(row(vec![cell(0, 0, "name"), cell(0, 1, "qty")]));
        sheet
            .rows
            .push(row(vec![cell(1, 0, "apple"), cell(1, 1, "3")]));
        sheet
            .rows
            .push(row(vec![cell(2, 0, "banana"), cell(2, 1, "5")]));
        let mut ss = Spreadsheet::default();
        ss.sheets.push(sheet);
        ss
    }

    /// An ODS built by the real CREATE path (`adapters_odf::create`) from
    /// [`csv_like_spreadsheet`] — byte-identical in shape to what
    /// `stichos create --source-type csv --format ods` emits.
    fn created_csv_like_ods() -> Vec<u8> {
        crate::create::create_minimal_ods(&csv_like_spreadsheet()).expect("create ods")
    }

    /// The tagged id of the FIRST cell in reader-IR order — exactly what
    /// `stichos inspect` surfaces first for an ods, and the id a naive
    /// script copies (the e2e leg's failure mode before the create fix:
    /// the create path emitted `number-columns-repeated="1024"`, the reader
    /// mirrored a value-less pseudo-row, and this first id was a pseudo-cell
    /// with no DOM node — an honest `ODF-E-021` refusal).
    fn first_ods_cell_tagged_id(src: &[u8]) -> Option<String> {
        let pkg = parse_odf(src).ok()?;
        let rr = read_ods(&pkg).ok()?;
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).ok()?;
        for sheet in &ss.sheets {
            for r in &sheet.rows {
                if let Some(cell) = r.cells.first() {
                    let tag = format!("cell:{},{}", cell.row, cell.col);
                    return Some(
                        ElementId::derive("sheet_cell", &[&tag], cell)
                            .as_str()
                            .to_string(),
                    );
                }
            }
        }
        None
    }

    /// The csv-created ods must carry bare `table:table-column` declarations
    /// (no `number-columns-repeated`), so the reader mints NO pseudo-row:
    /// every IR cell carries a real content-anchored id, and the first cell
    /// id `inspect` surfaces is the real (0,0) cell.
    #[test]
    fn test_created_ods_has_no_pseudo_row() {
        let src = created_csv_like_ods();
        let content = content_of(&src);
        assert!(
            !content.contains("number-columns-repeated"),
            "create path must not emit a repeated column declaration: {}",
            content
        );
        let pkg = parse_odf(&src).expect("created ods parses");
        let rr = read_ods(&pkg).expect("reader parses created ods");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("IR deserializes");
        assert_eq!(ss.sheets.len(), 1);
        assert_eq!(
            ss.sheets[0].rows.len(),
            3,
            "no pseudo-row ahead of the data"
        );
        for sheet in &ss.sheets {
            for r in &sheet.rows {
                for cell in &r.cells {
                    assert_eq!(
                        cell.id.as_str(),
                        ods_cell_id(cell.row, cell.col),
                        "every created-ods cell must carry a real (non-pseudo) id"
                    );
                }
            }
        }
    }

    /// The e2e leg's core regression: `set_cell_value` addressed by the
    /// FIRST inspect-emitted cell id of a csv-created ods must resolve and
    /// apply (accepted=true, value written + text synced, neighbour cell
    /// untouched) — before the create fix this id was a pseudo-cell and the
    /// op was honestly refused with `ODF-E-021`.
    #[test]
    fn test_created_ods_first_inspect_cell_id_set_cell_value() {
        let src = created_csv_like_ods();
        let first = first_ods_cell_tagged_id(&src).expect("first cell tagged id");
        let ops = vec![PatchOp::SetCellValue {
            cell: eid(&first),
            value: "E2E-EDITED".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(
            res.accepted,
            "first inspect-emitted cell id must resolve: {:?}",
            res.diagnostics
        );
        let out = content_of(&res.output);
        assert!(
            out.contains("office:string-value=\"E2E-EDITED\""),
            "value written: {}",
            out
        );
        assert!(
            out.contains("<text:p>E2E-EDITED</text:p>"),
            "visible text synced: {}",
            out
        );
        assert!(out.contains("<text:p>qty</text:p>"), "neighbour untouched");
        assert!(
            out.contains("<text:p>apple</text:p>"),
            "row below untouched"
        );
        assert_eq!(res.changed_element_ids, vec![first]);
        assert!(
            parse_odf(&res.output).is_ok(),
            "output must be a valid package"
        );
    }

    /// Native A1 addressing keeps working on a csv-created ods: with no
    /// pseudo-row, `A1` is the REAL first cell (before the create fix it
    /// addressed the pseudo-row and was honestly refused `ODF-E-021`).
    #[test]
    fn test_created_ods_native_a1_still_works() {
        let src = created_csv_like_ods();
        let ops = vec![PatchOp::SetCellComment {
            sheet_name: "Sheet1".to_string(),
            cell_ref: "A1".to_string(),
            text: "A1 note".to_string(),
            author: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(
            res.accepted,
            "A1 must address the real first cell: {:?}",
            res.diagnostics
        );
        let out = content_of(&res.output);
        assert!(
            out.contains("office:annotation") && out.contains(">A1 note</text:p>"),
            "comment written: {}",
            out
        );
        // A positional op agrees: row 0 / col 0 is the real "name" cell.
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops2 = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 0,
            content: "renamed".to_string(),
            runs: None,
        }];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        assert!(content_of(&res2.output).contains("renamed"));
    }

    /// A genuinely bogus id on a csv-created ods keeps the honest refusal:
    /// `ODF-E-021` (unknown element id), never a silent no-op.
    #[test]
    fn test_created_ods_bogus_id_refused() {
        let src = created_csv_like_ods();
        let ops = vec![PatchOp::SetCellValue {
            cell: eid("id-0000000000ff"),
            value: "X".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    // ------------------------------------------------------------------
    // W6.4 part A fixtures — docx_add_paragraph / docx_set_table_cell /
    // set_style / assign_style / set_cell_comment
    // ------------------------------------------------------------------

    /// Build a package with an additional `styles.xml` part (op 3 tests).
    fn build_odf_with_styles(mime: &str, content_xml: &str, styles_xml: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
            let stored: FileOpts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflate: FileOpts = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(mime.as_bytes()).unwrap();
            w.start_file("content.xml", deflate).unwrap();
            w.write_all(content_xml.as_bytes()).unwrap();
            w.start_file("styles.xml", deflate).unwrap();
            w.write_all(styles_xml.as_bytes()).unwrap();
            w.start_file("META-INF/manifest.xml", deflate).unwrap();
            let manifest = format!(
                "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"{}\"/><manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/><manifest:file-entry manifest:full-path=\"styles.xml\" manifest:media-type=\"text/xml\"/><manifest:default manifest:full-path=\"\" manifest:media-type=\"text/xml\"/></manifest:manifest>",
                mime
            );
            w.write_all(manifest.as_bytes()).unwrap();
            w.finish().unwrap();
        }
        buf
    }

    /// The `styles.xml` part of an ODF package, decoded.
    fn styles_of(bytes: &[u8]) -> String {
        String::from_utf8_lossy(&part_bytes(bytes, "styles.xml")).to_string()
    }

    /// Minimal ODT content for the styles fixtures.
    const ODT_CONTENT_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text><text:p>Hello World</text:p></office:text></office:body></office:document-content>"#;

    /// `styles.xml` with the `style`/`fo` prefixes declared, a default style,
    /// two named styles (literal spaces in `style:name`, like the corpus
    /// fixtures) and one bare self-closing style.
    const STYLES_XML_STANDARD: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:default-style style:family="paragraph"><style:text-properties fo:font-size="12pt"/></style:default-style><style:style style:name="GP Body" style:family="paragraph"><style:text-properties fo:font-size="12pt"/></style:style><style:style style:name="GP Head" style:family="paragraph" style:parent-style-name="GP Body"><style:text-properties fo:font-weight="bold" fo:font-size="16pt"/></style:style><style:style style:name="Bare" style:family="paragraph"/></office:styles></office:document-styles>"#;

    /// `styles.xml` **without** the `fo` prefix (namespace-guard test).
    const STYLES_XML_NO_FO: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"><office:styles><style:style style:name="Bare" style:family="paragraph"><style:text-properties/></style:style></office:styles></office:document-styles>"#;

    /// `styles.xml` without an `office:styles` container.
    const STYLES_XML_NO_CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:automatic-styles><style:page-layout style:name="pm1"><style:page-layout-properties/></style:page-layout></office:automatic-styles></office:document-styles>"#;

    /// ODT with a table whose row has: a plain-text cell, a rich-run cell, a
    /// self-closing `text:p` cell, and an empty paired cell (op 2 odt path).
    fn create_odt_table_edge() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:body><office:text><table:table><table:table-row><table:table-cell><text:p>CellOne</text:p></table:table-cell><table:table-cell><text:p>Keep <text:span>Span</text:span> Tail</text:p></table:table-cell><table:table-cell><text:p/></table:table-cell><table:table-cell></table:table-cell></table:table-row></table:table></office:text></office:body></office:document-content>"#;
        build_odf(MIME_ODT, content)
    }

    /// ODT that does **not** declare the `text` prefix (op 1/op 4 ns guards).
    /// The paragraph is unqualified — the mirrored index matches on local
    /// name, so the anchor still resolves.
    fn create_minimal_odt_no_text() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:text><p>Hello World</p></office:text></office:body></office:document-content>"#;
        build_odf(MIME_ODT, content)
    }

    /// ODT whose first paragraph already carries a `text:style-name`
    /// (op 4 replace path).
    fn create_minimal_odt_styled_para() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:body><office:text><text:p text:style-name="Old">Hello World</text:p></office:text></office:body></office:document-content>"#;
        build_odf(MIME_ODT, content)
    }

    /// Two sheets sharing the name "S" (op 5 ambiguity refusal).
    fn create_ods_ambiguous_sheets() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="S"><table:table-row><table:table-cell office:value-type="string" office:string-value="A"><text:p>A</text:p></table:table-cell></table:table-row></table:table><table:table table:name="S"><table:table-row><table:table-cell office:value-type="string" office:string-value="B"><text:p>B</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// A sheet without `table:name` (reader effective name: "Sheet1").
    fn create_ods_unnamed_sheet() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table><table:table-row><table:table-cell office:value-type="string" office:string-value="X"><text:p>X</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// One row with a self-closing cell, an empty paired cell, and a string
    /// cell (op 2/op 5 edge shapes).
    fn create_ods_edge_cells() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell/><table:table-cell></table:table-cell><table:table-cell office:value-type="string" office:string-value="C"><text:p>C</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// A cell that already carries an `office:annotation office:name="anno1"`
    /// (op 5 auto-naming must pick `anno2`).
    fn create_ods_existing_annotation() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:spreadsheet><table:table table:name="Sheet1"><table:table-row><table:table-cell office:value-type="string" office:string-value="A"><text:p>A</text:p><office:annotation office:name="anno1"><dc:creator>bot</dc:creator><dc:date>2026-01-01T00:00:00</dc:date><text:p>old</text:p></office:annotation></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// A rich run with the full fo attribute set (op 1).
    fn full_run(text: &str) -> RichRun {
        RichRun {
            text: text.to_string(),
            bold: true,
            italic: false,
            underline: Some(true),
            font_name: Some("Inter".to_string()),
            font_size_pt: Some(14.0),
            color: Some("red".to_string()),
        }
    }

    fn plain_run(text: &str) -> RichRun {
        RichRun {
            text: text.to_string(),
            bold: false,
            italic: false,
            underline: None,
            font_name: None,
            font_size_pt: None,
            color: None,
        }
    }

    // ------------------------------------------------------------------
    // docx_add_paragraph (odt)
    // ------------------------------------------------------------------

    #[test]
    fn test_docx_add_paragraph_content() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "New Paragraph".into(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(
            c.contains("<text:p>Hello World</text:p><text:p>New Paragraph</text:p>"),
            "the new paragraph must land right after the anchor: {}",
            c
        );
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        assert_eq!(res.changed_element_ids, vec![pid]);
    }

    #[test]
    fn test_docx_add_paragraph_style() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "Styled New".into(),
            style: Some("Heading".into()),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output)
            .contains("<text:p text:style-name=\"Heading\">Styled New</text:p>"));
    }

    #[test]
    fn test_docx_add_paragraph_runs() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "IGNORED".into(),
            style: None,
            runs: Some(vec![full_run("Bold"), plain_run("Plain")]),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // `red` normalizes to #FF0000; attributes serialize in BTreeMap order.
        assert!(
            c.contains("<text:span fo:color=\"#FF0000\" fo:font-name=\"Inter\" fo:font-size=\"14pt\" fo:font-weight=\"bold\" fo:text-underline=\"single\">Bold</text:span><text:span>Plain</text:span>"),
            "run spans missing: {}",
            c
        );
        assert!(!c.contains("IGNORED"), "runs must win over content");
    }

    #[test]
    fn test_docx_add_paragraph_unparseable_color_omitted() {
        // An unparseable color is omitted (INV-2 honesty); with no other fo
        // attribute the `fo` prefix is not needed — the no-fo fixture passes.
        let src = create_minimal_odt_no_fo();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: String::new(),
            style: None,
            runs: Some(vec![RichRun {
                text: "X".into(),
                bold: false,
                italic: false,
                underline: None,
                font_name: None,
                font_size_pt: None,
                color: Some("not-a-color".into()),
            }]),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("<text:span>X</text:span>"));
    }

    #[test]
    fn test_docx_add_paragraph_empty_content_self_closing() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: String::new(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("<text:p/>"));
        // An empty run list behaves like no runs at all.
        let ops2 = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: String::new(),
            style: None,
            runs: Some(vec![]),
        }];
        let res2 = exec(&src, FormatType::Odt, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
    }

    #[test]
    fn test_docx_add_paragraph_empty_style_rejected() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "X".into(),
            style: Some(String::new()),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_docx_add_paragraph_two_inserts_reverse_order() {
        // Two zero-length inserts at one offset never trip ODF-E-023 and apply
        // in mutation-vector order — the final document order is the REVERSE
        // of op order (documented limitation, pinned here).
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![
            PatchOp::DocxAddParagraph {
                anchor: eid(&pid),
                content: "First".into(),
                style: None,
                runs: None,
            },
            PatchOp::DocxAddParagraph {
                anchor: eid(&pid),
                content: "Second".into(),
                style: None,
                runs: None,
            },
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("<text:p>Second</text:p><text:p>First</text:p>"));
    }

    #[test]
    fn test_docx_add_paragraph_run_anchor_rejected() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let rid = odt_eid("run", &["run:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&rid),
            content: "X".into(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| { d.message.contains("resolves to a run") && d.message.contains(&pid) }),
            "must name the enclosing paragraph: {:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_docx_add_paragraph_non_paragraph_anchor_rejected() {
        let src = create_minimal_odt();
        let tid = odt_eid("table", &["table:0"], "");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&tid),
            content: "X".into(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_docx_add_paragraph_unknown_id() {
        let src = create_minimal_odt();
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid("no-such-element"),
            content: "X".into(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_docx_add_paragraph_missing_text_ns() {
        let src = create_minimal_odt_no_text();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "X".into(),
            style: None,
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| d
                .message
                .contains("`text` namespace prefix is not declared")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_docx_add_paragraph_missing_fo_ns() {
        let src = create_minimal_odt_no_fo();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: String::new(),
            style: None,
            runs: Some(vec![RichRun {
                text: "B".into(),
                bold: true,
                italic: false,
                underline: None,
                font_name: None,
                font_size_pt: None,
                color: None,
            }]),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("`fo` namespace prefix is not declared")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_docx_add_paragraph_rejected_on_ods_odp() {
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let op = || PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: "X".into(),
            style: None,
            runs: None,
        };
        let res_ods = exec(&create_minimal_ods(), FormatType::Ods, &[op()]);
        assert!(!res_ods.accepted);
        assert!(has_code(&res_ods, "ODF-E-022"));
        let res_odp = exec(&create_minimal_odp(), FormatType::Odp, &[op()]);
        assert!(!res_odp.accepted);
        assert!(has_code(&res_odp, "ODF-E-022"));
    }

    #[test]
    fn test_docx_add_paragraph_readback() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxAddParagraph {
            anchor: eid(&pid),
            content: String::new(),
            style: None,
            runs: Some(vec![full_run("BoldRun")]),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_odt(&pkg).expect("reader parses output");
        let doc: Document = serde_json::from_slice(&rr.ir).expect("IR deserializes");
        let found = doc.sections.iter().any(|s| {
            s.items.iter().any(|item| {
                matches!(item, SectionItem::Paragraph(p)
                    if p.runs.iter().any(|r| r.text == "BoldRun" && r.bold == Some(true)
                        && r.font_size_pt == Some(14.0)
                        && r.font_name.as_deref() == Some("Inter")))
            })
        });
        assert!(
            found,
            "the inserted paragraph + bold run must read back from the IR"
        );
    }

    // ------------------------------------------------------------------
    // docx_set_table_cell (ods + odt)
    // ------------------------------------------------------------------

    #[test]
    fn test_docx_set_table_cell_ods_string() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 0,
            content: "New".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("office:string-value=\"New\""));
        assert!(c.contains("<text:p>New</text:p>"), "text must sync: {}", c);
        // Read back through the ODS reader.
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("reader parses output");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("IR deserializes");
        assert_eq!(ss.sheets[0].rows[0].cells[0].value.as_deref(), Some("New"));
    }

    #[test]
    fn test_docx_set_table_cell_ods_float() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        // (0,1) is a float cell — the typed value must be honoured.
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 1,
            content: "7".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("office:value-type=\"float\""));
        assert!(c.contains("office:value=\"7\""));
    }

    #[test]
    fn test_docx_set_table_cell_ods_float_guard() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 1,
            content: "not-a-number".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(res.output.is_empty());
    }

    #[test]
    fn test_docx_set_table_cell_ods_infers_value_type() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        // (1,0) carries no value-type; a numeric value infers float.
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 1,
            col: 0,
            content: "42".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("office:value-type=\"float\""));
        assert!(c.contains("office:value=\"42\""));
    }

    #[test]
    fn test_docx_set_table_cell_ods_repeated_column_swallowed() {
        // (0,1) is swallowed by the repeated cell at (0,0)×3 — honest refusal.
        let src = create_minimal_ods_repeated();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 1,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| { d.message.contains("swallowed by number-columns-repeated") }),
            "{:?}",
            res.diagnostics
        );
        // (0,0) and (0,3) address real cells.
        let ops2 = vec![
            PatchOp::DocxSetTableCell {
                table: eid(&sid),
                row: 0,
                col: 0,
                content: "A2".into(),
                runs: None,
            },
            PatchOp::DocxSetTableCell {
                table: eid(&sid),
                row: 0,
                col: 3,
                content: "B2".into(),
                runs: None,
            },
        ];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        let c = content_of(&res2.output);
        assert!(c.contains("office:string-value=\"A2\""));
        assert!(c.contains("office:string-value=\"B2\""));
    }

    #[test]
    fn test_docx_set_table_cell_ods_pseudo_row_refusal() {
        // The `table:table-column` pseudo-row occupies reader row slot 0:
        // (0,0)/(0,1) are present in IR but have no DOM node → ODF-E-021.
        let src = create_minimal_ods_with_column();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        for col in [0usize, 1] {
            let ops = vec![PatchOp::DocxSetTableCell {
                table: eid(&sid),
                row: 0,
                col,
                content: "X".into(),
                runs: None,
            }];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "col {} must refuse", col);
            assert!(has_code(&res, "ODF-E-021"));
            assert!(
                res.diagnostics.iter().any(|d| {
                    d.message.contains("no matching DOM node")
                        && d.message.contains("table:table-column pseudo-cell")
                }),
                "{:?}",
                res.diagnostics
            );
        }
        // The real row sits at reader row slot 1.
        let ops2 = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 1,
            col: 0,
            content: "Z".into(),
            runs: None,
        }];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        assert!(content_of(&res2.output).contains("office:string-value=\"Z\""));
        // A col beyond the pseudo-row's width addresses nothing → ODF-E-022.
        let ops3 = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 5,
            content: "X".into(),
            runs: None,
        }];
        let res3 = exec(&src, FormatType::Ods, &ops3);
        assert!(!res3.accepted);
        assert!(has_code(&res3, "ODF-E-022"));
    }

    #[test]
    fn test_docx_set_table_cell_ods_out_of_range() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 9,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_docx_set_table_cell_ods_non_sheet_target() {
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 0);
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&cid),
            row: 0,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("is not a sheet")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_docx_set_table_cell_ods_self_closing_cell() {
        // (0,0) is `<table:table-cell/>`: the typed-value rewrite applies,
        // stays self-closing, and there is no text to sync.
        let src = create_ods_edge_cells();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(
            c.contains(
                "<table:table-cell office:value-type=\"string\" office:string-value=\"X\"/>"
            ),
            "{}",
            c
        );
        assert!(!c.contains("<text:p>X</text:p>"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_replace_first_p() {
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 0,
            content: "New".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("<text:p>New</text:p>"));
        assert!(!content_of(&res.output).contains("CellOne"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_wipes_rich_runs() {
        // (0,1) holds rich runs — set-text semantics wipe them.
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 1,
            content: "Plain".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>Plain</text:p>"));
        assert!(!c.contains("<text:span>"), "rich runs must be wiped: {}", c);
        assert!(!c.contains("Keep"));
        assert!(!c.contains("Tail"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_self_closing_p() {
        // (0,2) holds `<text:p/>` — rewritten as paired around the content.
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 2,
            content: "Mid".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("<text:p>Mid</text:p>"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_empty_cell_inserts_p() {
        // (0,3) is an empty paired cell — a `text:p` becomes its first child.
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 3,
            content: "Fresh".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(
            content_of(&res.output)
                .contains("<table:table-cell><text:p>Fresh</text:p></table:table-cell>"),
            "{}",
            content_of(&res.output)
        );
    }

    #[test]
    fn test_docx_set_table_cell_odt_out_of_range() {
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops_row = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 5,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops_row);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let ops_col = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 9,
            content: "X".into(),
            runs: None,
        }];
        let res2 = exec(&src, FormatType::Odt, &ops_col);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_non_table_target() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&pid),
            row: 0,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("is not an odt table")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_docx_set_table_cell_rejected_on_odp() {
        let src = create_minimal_odp();
        let sid = first_id_of_kind(&src, "odp", TargetKind::Shape).expect("shape id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&sid),
            row: 0,
            col: 0,
            content: "X".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_docx_set_table_cell_odt_readback() {
        let src = create_odt_table_edge();
        let tid = first_id_of_kind(&src, "odt", TargetKind::Table).expect("table id");
        let ops = vec![PatchOp::DocxSetTableCell {
            table: eid(&tid),
            row: 0,
            col: 0,
            content: "ReadBack".into(),
            runs: None,
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_odt(&pkg).expect("reader parses output");
        let doc: Document = serde_json::from_slice(&rr.ir).expect("IR deserializes");
        let found = doc.sections.iter().any(|s| {
            s.items.iter().any(|item| {
                matches!(item, SectionItem::Table(t)
                if t.rows.iter().any(|r| r.cells.iter().any(|c| {
                    c.contents.iter().any(|ci| matches!(ci, SectionItem::Paragraph(p)
                        if p.runs.iter().any(|run| run.text.trim() == "ReadBack")))
                })))
            })
        });
        assert!(found, "the cell text must read back through the ODT reader");
    }

    // ------------------------------------------------------------------
    // set_style (odt — styles.xml only)
    // ------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn set_style_op(
        style_id: &str,
        name: &str,
        style_type: &str,
        based_on: Option<&str>,
        bold: Option<bool>,
        italic: Option<bool>,
        font_name: Option<&str>,
        font_size_pt: Option<f32>,
    ) -> PatchOp {
        PatchOp::SetStyle {
            style_id: style_id.to_string(),
            name: name.to_string(),
            style_type: style_type.to_string(),
            based_on: based_on.map(|s| s.to_string()),
            bold,
            italic,
            font_name: font_name.map(|s| s.to_string()),
            font_size_pt,
        }
    }

    #[test]
    fn test_set_style_create_paragraph() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let content_before = content_of(&src);
        let ops = vec![set_style_op(
            "My Style",
            "My Style Display",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            Some(14.0),
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(
            s.contains("<style:style style:name=\"My%20Style\" style:family=\"paragraph\" style:display-name=\"My Style Display\">"),
            "{}",
            s
        );
        assert!(
            s.contains("<style:text-properties fo:font-weight=\"bold\" fo:font-size=\"14pt\"/>")
        );
        // The new style lands as the last child of office:styles.
        assert!(s.contains("</style:style></office:styles>"));
        // content.xml is untouched (styles-only batch — W5 doctrine).
        assert_eq!(content_of(&res.output), content_before);
        assert_eq!(res.changed_parts, vec!["styles.xml".to_string()]);
        assert!(res.unchanged_parts.contains(&"content.xml".to_string()));
        assert!(
            res.changed_element_ids.is_empty(),
            "set_style has no element target"
        );
    }

    #[test]
    fn test_set_style_create_character_family() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "CharStyle",
            "CharStyle",
            "character",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(s.contains("style:name=\"CharStyle\" style:family=\"text\""));
        // name == style_id → no display-name attribute.
        assert!(!s.contains("display-name"));
        // Read back through the styles reader.
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        let st = map.get("CharStyle").expect("created style reads back");
        assert_eq!(st.family, "text");
        assert!(st.bold);
    }

    #[test]
    fn test_set_style_create_bare_no_props() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "Bare2",
            "Bare2",
            "paragraph",
            None,
            None,
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(
            s.contains("<style:style style:name=\"Bare2\" style:family=\"paragraph\"/>"),
            "a property-less create must be a bare self-closing style: {}",
            s
        );
    }

    #[test]
    fn test_set_style_create_based_on_encoded() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "Child Style",
            "Child Style",
            "paragraph",
            Some("GP Body"),
            None,
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(
            s.contains("style:parent-style-name=\"GP%20Body\""),
            "based_on must be percent-encoded like style:name: {}",
            s
        );
    }

    #[test]
    fn test_set_style_modify_existing() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        // "GP Body" (literal space) matches the raw-form lookup.
        let ops = vec![set_style_op(
            "GP Body",
            "GP Body",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(
            s.contains("<style:text-properties fo:font-size=\"12pt\" fo:font-weight=\"bold\"/>"),
            "surgery must add fo:font-weight and keep the rest: {}",
            s
        );
        // Only the text-properties changed — no duplicate style element.
        assert_eq!(s.matches("style:name=\"GP Body\"").count(), 1);
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        let st = map.get("GP Body").expect("GP Body reads back");
        assert!(st.bold);
        assert_eq!(st.font_size_pt, Some(12.0));
    }

    #[test]
    fn test_set_style_modify_raw_space_lookup() {
        // "GP Head" carries a literal space; the op's style_id matches the raw
        // form and must MODIFY (not create a duplicate).
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "GP Head",
            "GP Head",
            "paragraph",
            None,
            None,
            Some(true),
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(s.contains("fo:font-style=\"italic\""));
        assert!(s.contains("fo:font-weight=\"bold\""), "bold must survive");
        assert_eq!(s.matches("GP%20Head").count(), 0, "no encoded duplicate");
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        let st = map.get("GP Head").expect("GP Head reads back");
        assert!(st.italic);
        assert!(st.bold);
    }

    #[test]
    fn test_set_style_modify_unbold_is_normal() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        // "GP Head" is bold; Some(false) must carry fo:font-weight="normal".
        let ops = vec![set_style_op(
            "GP Head",
            "GP Head",
            "paragraph",
            None,
            Some(false),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(s.contains("fo:font-weight=\"normal\""));
        assert!(!s.contains("fo:font-weight=\"bold\""));
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        assert!(!map.get("GP Head").expect("GP Head reads back").bold);
    }

    #[test]
    fn test_set_style_modify_self_closing_combined() {
        // "Bare" is `<style:style .../>` — a modify carrying a property must
        // fold into ONE combined rewrite (pairing the element around a new
        // text-properties); two mutations on one span would self-conflict.
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "Bare",
            "Bare",
            "paragraph",
            Some("GP Body"),
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(
            s.contains("<style:style style:name=\"Bare\" style:family=\"paragraph\" style:parent-style-name=\"GP%20Body\"><style:text-properties fo:font-weight=\"bold\"/></style:style>"),
            "combined rewrite missing: {}",
            s
        );
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        let st = map.get("Bare").expect("Bare reads back");
        assert!(st.bold);
    }

    #[test]
    fn test_set_style_modify_based_on_only() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "GP Body",
            "GP Body",
            "paragraph",
            Some("GP Head"),
            None,
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert!(s.contains("style:parent-style-name=\"GP%20Head\""));
        // The text-properties must be untouched.
        assert!(s.contains("<style:text-properties fo:font-size=\"12pt\"/>"));
    }

    #[test]
    fn test_set_style_modify_no_props_rejected() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "GP Body",
            "GP Body",
            "paragraph",
            None,
            None,
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("carries no properties")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_style_bad_type_and_empty_id() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![set_style_op(
            "X",
            "X",
            "table",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("unsupported `style_type`")),
            "{:?}",
            res.diagnostics
        );
        let ops2 = vec![set_style_op(
            "",
            "",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res2 = exec(&src, FormatType::Odt, &ops2);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_set_style_no_styles_part() {
        // The minimal ODT has no styles.xml — creating the part is out of scope.
        let src = create_minimal_odt();
        let ops = vec![set_style_op(
            "X",
            "X",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("no styles.xml part")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_style_no_container() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_NO_CONTAINER);
        let ops = vec![set_style_op(
            "X",
            "X",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("no office:styles container")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_style_missing_fo_ns() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_NO_FO);
        // A create carrying a property needs the fo prefix…
        let ops = vec![set_style_op(
            "New",
            "New",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("`fo` namespace prefix is not declared")),
            "{:?}",
            res.diagnostics
        );
        // …but a property-less create needs no fo at all.
        let ops2 = vec![set_style_op(
            "New",
            "New",
            "paragraph",
            None,
            None,
            None,
            None,
            None,
        )];
        let res2 = exec(&src, FormatType::Odt, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
    }

    #[test]
    fn test_set_style_rejected_on_ods() {
        let src = create_minimal_ods();
        let ops = vec![set_style_op(
            "X",
            "X",
            "paragraph",
            None,
            Some(true),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_set_style_two_creates_same_id_both_insert() {
        // Batch-start-snapshot doctrine: both creates see the same snapshot
        // (style absent) and both insert — a duplicate `style:name`.  This is
        // the documented limitation; pin it so the behaviour is deliberate.
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let ops = vec![
            set_style_op(
                "Dup",
                "Dup",
                "paragraph",
                None,
                Some(true),
                None,
                None,
                None,
            ),
            set_style_op(
                "Dup",
                "Dup",
                "paragraph",
                None,
                None,
                Some(true),
                None,
                None,
            ),
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let s = styles_of(&res.output);
        assert_eq!(s.matches("style:name=\"Dup\"").count(), 2);
    }

    #[test]
    fn test_set_style_corpus_modify() {
        let Some(src) = get_corpus("custom-styles-odt-001.odt") else {
            return;
        };
        // The corpus stores literal-space names ("GP Head"); modify via the
        // raw form and read the italic back.
        let ops = vec![set_style_op(
            "GP Head",
            "GP Head",
            "paragraph",
            None,
            None,
            Some(true),
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert_eq!(res.changed_parts, vec!["styles.xml".to_string()]);
        let map = parse_styles(&part_bytes(&res.output, "styles.xml"));
        let st = map.get("GP Head").expect("GP Head reads back");
        assert!(st.italic);
        assert!(st.bold, "bold must survive the surgery");
    }

    // ------------------------------------------------------------------
    // assign_style (odt — content.xml opening-tag surgery)
    // ------------------------------------------------------------------

    #[test]
    fn test_assign_style_insert_into_plain_paragraph() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&pid),
            style_id: "MyStyle".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output)
            .contains("<text:p text:style-name=\"MyStyle\">Hello World</text:p>"));
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        // Read back through the ODT reader.
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_odt(&pkg).expect("reader parses output");
        let doc: Document = serde_json::from_slice(&rr.ir).expect("IR deserializes");
        let styled = doc.sections.iter().any(|s| {
            s.items.iter().any(|item| {
                matches!(item, SectionItem::Paragraph(p)
                    if p.style_name.as_deref() == Some("MyStyle"))
            })
        });
        assert!(styled, "the assigned style must read back from the IR");
    }

    #[test]
    fn test_assign_style_replaces_existing() {
        let src = create_minimal_odt_styled_para();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&pid),
            style_id: "New".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("text:style-name=\"New\""));
        assert!(
            !c.contains("Old"),
            "the old value must be replaced, not kept: {}",
            c
        );
    }

    #[test]
    fn test_assign_style_empty_style_id() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&pid),
            style_id: String::new(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("empty `style_id`")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_assign_style_run_anchor_rejected() {
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let rid = odt_eid("run", &["run:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&rid),
            style_id: "X".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| { d.message.contains("resolves to a run") && d.message.contains(&pid) }),
            "must name the enclosing paragraph: {:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_assign_style_non_paragraph_rejected() {
        let src = create_minimal_odt();
        let tid = odt_eid("table", &["table:0"], "");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&tid),
            style_id: "X".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("not a paragraph")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_assign_style_missing_text_ns() {
        let src = create_minimal_odt_no_text();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&pid),
            style_id: "X".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("text:style-name")
                    && d.message.contains("no prefix for the text namespace")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_assign_style_rejected_on_ods() {
        let src = create_minimal_ods();
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&sid),
            style_id: "X".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_assign_style_undeclared_style_id_accepted() {
        // The planner does not validate style ids against styles.xml — an
        // undeclared id is written verbatim (documented behaviour).
        let src = create_minimal_odt();
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![PatchOp::AssignStyle {
            elem: eid(&pid),
            style_id: "NotDefinedAnywhere".into(),
        }];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("text:style-name=\"NotDefinedAnywhere\""));
    }

    // ------------------------------------------------------------------
    // set_cell_comment (ods — annotation as the cell's first child)
    // ------------------------------------------------------------------

    fn comment_op(sheet: &str, a1: &str, text: &str, author: Option<&str>) -> PatchOp {
        PatchOp::SetCellComment {
            sheet_name: sheet.to_string(),
            cell_ref: a1.to_string(),
            text: text.to_string(),
            author: author.map(|s| s.to_string()),
        }
    }

    #[test]
    fn test_set_cell_comment_basic() {
        let src = create_minimal_ods();
        let ops = vec![comment_op("Sheet1", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // The annotation is the cell's FIRST child — right after the opening
        // tag, before the cell's own `text:p`.
        assert!(
            c.contains("office:string-value=\"Hello\">\n<office:annotation office:name=\"anno1\">"),
            "annotation must be the first child: {}",
            c
        );
        assert!(c.contains(
            "<dc:creator xmlns:dc=\"http://purl.org/dc/elements/1.1/\">stichos</dc:creator>"
        ));
        assert!(c.contains("</office:annotation><text:p>Hello</text:p>"));
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        // Round-trip through the annotation reader.
        let pkg = parse_odf(&res.output).expect("output parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].name.as_deref(), Some("anno1"));
        assert_eq!(anns[0].author, "stichos");
        assert_eq!(anns[0].text, "Note");
        let date = anns[0].date.as_deref().expect("date present");
        assert!(date.len() == 19 && date.contains('T'), "iso date: {}", date);
    }

    #[test]
    fn test_set_cell_comment_custom_author_escaped() {
        let src = create_minimal_ods();
        let ops = vec![comment_op("Sheet1", "A1", "Note", Some("Alice <3"))];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        // Byte level: the author is attribute-escaped, so the output is valid
        // XML…
        assert!(content_of(&res.output).contains(">Alice &lt;3</dc:creator>"));
        // …while the adapter's parser keeps raw text bytes end-to-end (spans
        // are byte-based; the odt/ods readers behave the same way), so the
        // annotation reader surfaces the escaped form.
        let pkg = parse_odf(&res.output).expect("output parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns[0].author, "Alice &lt;3");
    }

    #[test]
    fn test_set_cell_comment_text_escaped() {
        let src = create_minimal_ods();
        let ops = vec![comment_op("Sheet1", "A1", "a <b> & \"c\"", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        // Byte level: content-escaped (& < >) — quotes need no escaping in
        // text content.
        assert!(content_of(&res.output).contains("a &lt;b&gt; &amp; \"c\""));
        let pkg = parse_odf(&res.output).expect("output parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns[0].text, "a &lt;b&gt; &amp; \"c\"");
    }

    #[test]
    fn test_set_cell_comment_unknown_sheet() {
        let src = create_minimal_ods();
        let ops = vec![comment_op("Nope", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no sheet named `Nope`")
                    && d.message.contains("available sheets: Sheet1")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_cell_comment_ambiguous_sheet() {
        let src = create_ods_ambiguous_sheets();
        let ops = vec![comment_op("S", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("is ambiguous (2 sheets match")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_cell_comment_unnamed_sheet_effective_name() {
        // A sheet without `table:name` is addressed by the reader's effective
        // name "Sheet1".
        let src = create_ods_unnamed_sheet();
        let ops = vec![comment_op("Sheet1", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let ops2 = vec![comment_op("Whatever", "A1", "Note", None)];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-021"));
    }

    #[test]
    fn test_set_cell_comment_malformed_refs() {
        let src = create_minimal_ods();
        for bad in ["1A", "A$1", "A0", "", "A1x"] {
            let ops = vec![comment_op("Sheet1", bad, "Note", None)];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "ref {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"), "ref {:?}", bad);
            assert!(
                res.diagnostics
                    .iter()
                    .any(|d| { d.message.contains("malformed cell reference") }),
                "ref {:?}: {:?}",
                bad,
                res.diagnostics
            );
        }
    }

    #[test]
    fn test_set_cell_comment_pseudo_row_and_out_of_range() {
        let src = create_minimal_ods_with_column();
        // A1 lands on the `table:table-column` pseudo-row: present in IR, no
        // DOM node → ODF-E-021.
        let ops = vec![comment_op("Sheet1", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no matching DOM node")
                    && d.message.contains("table:table-column pseudo-cell")
            }),
            "{:?}",
            res.diagnostics
        );
        // C1 is beyond the pseudo-row's width → ODF-E-022.
        let ops2 = vec![comment_op("Sheet1", "C1", "Note", None)];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
        assert!(
            res2.diagnostics
                .iter()
                .any(|d| d.message.contains("addresses no cell")),
            "{:?}",
            res2.diagnostics
        );
        // A2 is the first real cell → works.
        let ops3 = vec![comment_op("Sheet1", "A2", "Note", None)];
        let res3 = exec(&src, FormatType::Ods, &ops3);
        assert!(res3.accepted, "{:?}", res3.diagnostics);
        assert!(content_of(&res3.output).contains("office:name=\"anno1\""));
    }

    #[test]
    fn test_set_cell_comment_self_closing_cell() {
        // (0,0) is `<table:table-cell/>` — converted to paired form around the
        // annotation.
        let src = create_ods_edge_cells();
        let ops = vec![comment_op("Sheet1", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(
            c.contains("<table:table-cell>\n<office:annotation office:name=\"anno1\">"),
            "{}",
            c
        );
        assert!(c.contains("</office:annotation></table:table-cell>"));
    }

    #[test]
    fn test_set_cell_comment_auto_names_skip_existing() {
        // The cell already carries `anno1` — the first-free scan must pick
        // `anno2`.
        let src = create_ods_existing_annotation();
        let ops = vec![comment_op("Sheet1", "A1", "Note", None)];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("office:name=\"anno2\""));
        let pkg = parse_odf(&res.output).expect("output parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 2);
        assert!(anns.iter().any(|a| a.name.as_deref() == Some("anno1")));
        assert!(anns.iter().any(|a| a.name.as_deref() == Some("anno2")));
    }

    #[test]
    fn test_set_cell_comment_rejected_on_odt_odp() {
        let ops = || vec![comment_op("Sheet1", "A1", "Note", None)];
        let res_odt = exec(&create_minimal_odt(), FormatType::Odt, &ops());
        assert!(!res_odt.accepted);
        assert!(has_code(&res_odt, "ODF-E-022"));
        assert!(
            res_odt.diagnostics.iter().any(|d| {
                d.message
                    .contains("cell comments are only implemented for ods")
            }),
            "{:?}",
            res_odt.diagnostics
        );
        let res_odp = exec(&create_minimal_odp(), FormatType::Odp, &ops());
        assert!(!res_odp.accepted);
        assert!(has_code(&res_odp, "ODF-E-022"));
    }

    #[test]
    fn test_set_cell_comment_conflicts_with_set_cell_value() {
        // Both ops rewrite the same opening-tag span → ODF-E-023, atomic.
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 0);
        let ops = vec![
            PatchOp::SetCellValue {
                cell: eid(&cid),
                value: "Z".into(),
            },
            comment_op("Sheet1", "A1", "Note", None),
        ];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
        assert!(res.output.is_empty());
    }

    #[test]
    fn test_set_cell_comment_two_comments_one_cell_conflict() {
        let src = create_minimal_ods();
        let ops = vec![
            comment_op("Sheet1", "A1", "First", None),
            comment_op("Sheet1", "A1", "Second", None),
        ];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
    }

    #[test]
    fn test_set_cell_comment_with_replace_text_both_applied() {
        // The documented deviation: the comment rewrites the cell's opening
        // tag span, which stays disjoint from `replace_text` spans INSIDE the
        // cell — both land.
        let src = create_minimal_ods();
        let cid = ods_cell_id(0, 0);
        let ops = vec![
            PatchOp::ReplaceText {
                elem: eid(&cid),
                old: "Hello".into(),
                new: "Replaced".into(),
            },
            comment_op("Sheet1", "A1", "Note", None),
        ];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>Replaced</text:p>"), "{}", c);
        assert!(c.contains("office:name=\"anno1\""));
        assert!(c.contains(">Note</text:p>"));
    }

    #[test]
    fn test_set_cell_comment_corpus() {
        let Some(src) = get_corpus("comments-annotations-ods-001.ods") else {
            return;
        };
        // Baseline: the corpus sheet carries anno1..anno3.
        let pkg0 = parse_odf(&src).expect("corpus parses");
        let before = collect_annotations(&pkg0);
        assert_eq!(before.len(), 3, "corpus baseline changed");
        // The sheet "Commented" carries a table-column pseudo-row at slot 0,
        // so A1 is a pseudo-cell; A2 is the first real cell.
        let ops = vec![comment_op("Commented", "A2", "Fresh note", Some("carol"))];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("office:name=\"anno4\""));
        let pkg = parse_odf(&res.output).expect("output parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), before.len() + 1);
        assert!(anns.iter().any(|a| {
            a.name.as_deref() == Some("anno4") && a.author == "carol" && a.text == "Fresh note"
        }));
    }

    // ------------------------------------------------------------------
    // cross-part batches (content.xml + styles.xml)
    // ------------------------------------------------------------------

    #[test]
    fn test_batch_set_style_with_content_op() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        let ops = vec![
            set_style_op(
                "Batch Style",
                "Batch Style",
                "paragraph",
                None,
                Some(true),
                None,
                None,
                None,
            ),
            PatchOp::AssignStyle {
                elem: eid(&pid),
                style_id: "Batch Style".into(),
            },
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert_eq!(
            res.changed_parts,
            vec!["content.xml".to_string(), "styles.xml".to_string()]
        );
        let c = content_of(&res.output);
        assert!(c.contains("<text:p text:style-name=\"Batch Style\">Hello World</text:p>"));
        let s = styles_of(&res.output);
        assert!(s.contains("style:name=\"Batch%20Style\""));
        // mimetype/manifest untouched.
        assert!(res.unchanged_parts.contains(&"mimetype".to_string()));
    }

    #[test]
    fn test_batch_atomic_refusal_across_parts() {
        let src = build_odf_with_styles(MIME_ODT, ODT_CONTENT_STYLES, STYLES_XML_STANDARD);
        let pid = odt_eid("paragraph", &["para:0"], "Hello World");
        // A good content op + a bad styles op → the WHOLE batch refuses
        // (atomic), no output bytes.
        let ops = vec![
            PatchOp::DocxAddParagraph {
                anchor: eid(&pid),
                content: "Good".into(),
                style: None,
                runs: None,
            },
            set_style_op("Bad", "Bad", "table", None, Some(true), None, None, None),
        ];
        let res = exec(&src, FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(res.output.is_empty());
        // The reverse order refuses identically.
        let ops2 = vec![
            set_style_op("Bad", "Bad", "table", None, Some(true), None, None, None),
            PatchOp::DocxAddParagraph {
                anchor: eid(&pid),
                content: "Good".into(),
                style: None,
                runs: None,
            },
        ];
        let res2 = exec(&src, FormatType::Odt, &ops2);
        assert!(!res2.accepted);
        assert!(res2.output.is_empty());
    }

    // ------------------------------------------------------------------
    // W6.4-B: write_formula (ods)
    // ------------------------------------------------------------------

    /// A 2-row × 3-col sheet: A/B columns carry float values, C column holds
    /// empty cells (formula targets that keep `office:value-type` absent).
    fn create_ods_numeric() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="2"><text:p>2</text:p></table:table-cell><table:table-cell/></table:table-row><table:table-row><table:table-cell office:value-type="float" office:value="3"><text:p>3</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="4"><text:p>4</text:p></table:table-cell><table:table-cell/></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// The numeric sheet with the `of` formula namespace declared on the root
    /// (the inline-declaration guard must NOT fire).
    fn create_ods_of_declared() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:of="urn:oasis:names:tc:opendocument:xmlns:of:1.2"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="2"><text:p>2</text:p></table:table-cell><table:table-cell/></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    fn write_formula_op(cell_ref: &str, formula: &str) -> PatchOp {
        PatchOp::WriteFormula {
            cell_ref: cell_ref.to_string(),
            formula: formula.to_string(),
        }
    }

    #[test]
    fn test_write_formula_ooxml_style() {
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("C1", "=A1+B1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // The OOXML body becomes an `of:=` formula, bracket-free.
        assert!(c.contains("table:formula=\"of:=A1+B1\""), "{}", c);
        // No cached value is fabricated: the cell keeps no office:value and no
        // value-type appears.
        let cell_tag = c.split("<table:table-cell").nth(3).expect("C1 cell tag");
        let cell_open = &cell_tag[..cell_tag.find('>').unwrap() + 1];
        assert!(
            !cell_open.contains("office:value") && !cell_open.contains("value-type"),
            "no cached value fabricated: {}",
            cell_open
        );
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
    }

    #[test]
    fn test_write_formula_inline_of_namespace() {
        // The fixture root does not declare `of`; LibreOffice requires the
        // binding, so the declaration is inserted inline on the target cell.
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("C1", "=A1+B1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(
            c.contains("xmlns:of=\"urn:oasis:names:tc:opendocument:xmlns:of:1.2\""),
            "inline of declaration: {}",
            c
        );
        // Exactly one declaration (on the cell), not on the root.
        assert_eq!(c.matches("xmlns:of=").count(), 1, "{}", c);
    }

    #[test]
    fn test_write_formula_root_of_namespace_no_inline() {
        let src = create_ods_of_declared();
        let ops = vec![write_formula_op("C1", "=A1+B1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // The root declaration is found by the scope walk — no inline insert.
        assert_eq!(c.matches("xmlns:of=").count(), 1, "{}", c);
        assert!(c.contains("table:formula=\"of:=A1+B1\""), "{}", c);
    }

    #[test]
    fn test_write_formula_of_passthrough() {
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("C1", "of:=SUM(A1:A2)")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:formula=\"of:=SUM(A1:A2)\""), "{}", c);
    }

    #[test]
    fn test_write_formula_bracket_passthrough() {
        // An ODF-native bracketed formula (LibreOffice's own encoding) passes
        // through verbatim — the engine does not validate pass-through.
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("C1", "of:=SUM([.A1:.A2])")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:formula=\"of:=SUM([.A1:.A2])\""), "{}", c);
    }

    #[test]
    fn test_write_formula_read_back_self_consistent() {
        // The written formula round-trips: `read_ods` surfaces it and the
        // evaluator does NOT refuse it (it computes 3.0 — GP-F-031 "no cache,
        // computed=3" proves evaluation ran).
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("C1", "=A1+B1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        let cell = &ss.sheets[0].rows[0].cells[2];
        assert_eq!(cell.formula.as_deref(), Some("of:=A1+B1"));
        assert_eq!(cell.cached_value, None, "no cached value fabricated");
        assert!(
            !rr.diagnostics
                .iter()
                .any(|d| d.message.contains("formula refused")),
            "{:?}",
            rr.diagnostics
        );
        assert!(
            !rr.diagnostics.iter().any(|d| d.code == "GP-F-050"),
            "no parse error: {:?}",
            rr.diagnostics
        );
        assert!(
            rr.diagnostics
                .iter()
                .any(|d| d.code == "GP-F-031" && d.message.contains("computed=3")),
            "evaluation ran: {:?}",
            rr.diagnostics
        );
    }

    #[test]
    fn test_write_formula_pseudo_row() {
        // A1 lands on the `table:table-column` pseudo-row: present in IR, no
        // DOM node → ODF-E-021.
        let src = create_minimal_ods_with_column();
        let ops = vec![write_formula_op("A1", "=1+1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no matching DOM node")
                    && d.message.contains("table:table-column pseudo-cell")
            }),
            "{:?}",
            res.diagnostics
        );
        // A2 is the first real cell → works.
        let ops2 = vec![write_formula_op("A2", "=1+1")];
        let res2 = exec(&src, FormatType::Ods, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
    }

    #[test]
    fn test_write_formula_bad_refs() {
        let src = create_ods_numeric();
        for bad in ["1A", "A$1", "A0", "", "A1x", "A1:B2"] {
            let ops = vec![write_formula_op(bad, "=1+1")];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "ref {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"), "ref {:?}", bad);
        }
    }

    #[test]
    fn test_write_formula_bad_formulas() {
        let src = create_ods_numeric();
        // No prefix, empty, bare `of:`, unbalanced, cross-sheet, structured.
        for bad in [
            "SUM(A1:A2)",
            "",
            "of:",
            "=SUM(A1:A2",
            "=A1)",
            "=Sheet2!A1",
            "=SUM([.A1:.A2])",
            "=A1[B]",
        ] {
            let ops = vec![write_formula_op("C1", bad)];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "formula {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"), "formula {:?}", bad);
        }
    }

    #[test]
    fn test_write_formula_out_of_range() {
        let src = create_ods_numeric();
        let ops = vec![write_formula_op("Z99", "=1+1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("addresses no cell")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_write_formula_rejected_on_odt_odp() {
        let ops = vec![write_formula_op("A1", "=1+1")];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_odp(), FormatType::Odp, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_write_formula_corpus() {
        let Some(src) = get_corpus("formulas-cached-ods-001.ods") else {
            return;
        };
        // Sheet "Calc" leads with a pseudo-row (table-column ×2), so cell refs
        // follow the reader's convention (first real row is A2, like the
        // set_cell_comment corpus test): B5 is the empty cell of the last real
        // row.  The formula uses reader-notation refs so stichos's own
        // read-back evaluates it cleanly (A2:A5 = the four values).
        let ops = vec![write_formula_op("B5", "=SUM(A2:A5)")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:formula=\"of:=SUM(A2:A5)\""), "{}", c);
        // The fixture root does not declare `of` → inline declaration lands on
        // the target cell.
        assert!(c.contains("xmlns:of=\"urn:oasis:names:tc:opendocument:xmlns:of:1.2\""));
        parse_xml(c.as_bytes()).expect("output content.xml parses");
        // Read-back self-consistency: the formula we wrote surfaces and is NOT
        // refused.  (The fixture's own bracket formulas `SUM([.A1:.A4])` etc.
        // are legitimately refused by the reader — GP-F-001 — so we scope the
        // check to our formula.)
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        assert!(
            !rr.diagnostics.iter().any(|d| {
                d.message.contains("formula refused") && d.message.contains("SUM(A2:A5)")
            }),
            "written formula must not be refused: {:?}",
            rr.diagnostics
        );
    }

    // ------------------------------------------------------------------
    // W6.4-B: merge_cells / unmerge_cells (ods)
    // ------------------------------------------------------------------

    /// A clean 3×3 string grid, sheet "Data" (no merges).
    fn create_ods_grid() -> Vec<u8> {
        let mut rows = String::new();
        for r in 1..=3 {
            rows.push_str("<table:table-row>");
            for c in ['A', 'B', 'C'] {
                rows.push_str(&format!(
                    "<table:table-cell office:value-type=\"string\" office:string-value=\"{}{}\"><text:p>{}{}</text:p></table:table-cell>",
                    c, r, c, r
                ));
            }
            rows.push_str("</table:table-row>");
        }
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data">{rows}</table:table></office:spreadsheet></office:document-content>"#
        );
        build_odf(MIME_ODS, &content)
    }

    /// A 3×3 sheet with an existing LibreOffice-style 2×2 merge at A1:B2:
    /// master carries both spanned attrs, the master row has a bare covered
    /// placeholder, and the row below has one `number-columns-repeated="2"`
    /// placeholder.
    fn create_ods_merged() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell table:number-columns-spanned="2" table:number-rows-spanned="2" office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell><table:covered-table-cell/><table:table-cell office:value-type="string" office:string-value="C1"><text:p>C1</text:p></table:table-cell></table:table-row><table:table-row><table:covered-table-cell table:number-columns-repeated="2"/><table:table-cell office:value-type="string" office:string-value="C2"><text:p>C2</text:p></table:table-cell></table:table-row><table:table-row><table:table-cell office:value-type="string" office:string-value="A3"><text:p>A3</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="B3"><text:p>B3</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="C3"><text:p>C3</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// A 1-row × 4-col sheet with two separate H=1 merges (A1:B1 and C1:D1).
    /// H=1 keeps every row carrying a master `table:table-cell`, so the sheet has
    /// NO fully-covered row (a 2×2 variant would fully cover row 2 and trip the
    /// fully-covered guard before the two-masters check) — this isolates the
    /// "more than one master in the unmerge range" refusal.
    fn create_ods_two_merges() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell table:number-columns-spanned="2" office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell><table:covered-table-cell/><table:table-cell table:number-columns-spanned="2" office:value-type="string" office:string-value="C1"><text:p>C1</text:p></table:table-cell><table:covered-table-cell/></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// A master claiming `number-columns-spanned="3"` over a row that holds
    /// only two cells (an inconsistent merge structure).
    fn create_ods_inconsistent_merge() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell table:number-columns-spanned="3" office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell><table:table-cell office:value-type="string" office:string-value="B1"><text:p>B1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    fn merge_op(sheet: &str, range: &str) -> PatchOp {
        PatchOp::MergeCells {
            sheet_name: sheet.to_string(),
            range: range.to_string(),
        }
    }

    fn unmerge_op(sheet: &str, range: &str) -> PatchOp {
        PatchOp::UnmergeCells {
            sheet_name: sheet.to_string(),
            range: range.to_string(),
        }
    }

    #[test]
    fn test_merge_cells_2x2() {
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // Master: both spanned attrs (W=2, H=2), inserted on the opening tag.
        assert!(
            c.contains("office:string-value=\"A1\" table:number-columns-spanned=\"2\" table:number-rows-spanned=\"2\""),
            "{}",
            c
        );
        // Master row: the covered column is a bare placeholder.
        assert!(c.contains("<table:covered-table-cell/>"), "{}", c);
        // Row below: one placeholder with number-columns-repeated=2.
        assert!(
            c.contains("<table:covered-table-cell table:number-columns-repeated=\"2\"/>"),
            "{}",
            c
        );
        // Untouched cells survive.
        assert!(c.contains("office:string-value=\"C1\""), "{}", c);
        assert!(c.contains("office:string-value=\"C2\""), "{}", c);
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_merge_cells_3x1() {
        // W=3, H=1: only the columns attr; two bare placeholders; no rows below.
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:C1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:number-columns-spanned=\"3\""), "{}", c);
        assert!(
            !c.contains("number-rows-spanned"),
            "no rows attr for H=1: {}",
            c
        );
        assert_eq!(c.matches("<table:covered-table-cell/>").count(), 2, "{}", c);
        assert!(
            !c.contains("number-columns-repeated"),
            "no rows below: {}",
            c
        );
    }

    #[test]
    fn test_merge_cells_1x3() {
        // W=1, H=3: only the rows attr; no placeholders in the master row;
        // each row below gets a BARE placeholder (no repeated attr for W=1).
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:A3")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:number-rows-spanned=\"3\""), "{}", c);
        assert!(
            !c.contains("number-columns-spanned"),
            "no columns attr for W=1: {}",
            c
        );
        assert_eq!(c.matches("<table:covered-table-cell/>").count(), 2, "{}", c);
        assert!(
            !c.contains("number-columns-repeated"),
            "W=1 placeholders carry no repeated attr: {}",
            c
        );
    }

    #[test]
    fn test_merge_cells_single_cell_refusal() {
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:A1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("single-cell range")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_bad_ranges() {
        let src = create_ods_grid();
        for bad in ["A1", "B3:A1", "A1:B2:C3", "A1:B", ":A1", "A$1:B2"] {
            let ops = vec![merge_op("Data", bad)];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "range {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"), "range {:?}", bad);
        }
    }

    #[test]
    fn test_merge_cells_overlap_covered() {
        // The fixture's A1:B2 merge: B1 is a covered placeholder.
        let src = create_ods_merged();
        let ops = vec![merge_op("Data", "B1:C2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("overlaps an existing merge")
                    && d.message.contains("covered placeholder")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_overlap_master() {
        // A1 carries spanned attrs — merging over it refuses.
        let src = create_ods_merged();
        let ops = vec![merge_op("Data", "A1:A3")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("overlaps an existing merge")
                    && d.message.contains("spanned")
                    && d.message.contains("on A1")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_clean_after_existing() {
        // A3:B3 (row 3) is clean — merging there works on the merged fixture.
        let src = create_ods_merged();
        let ops = vec![merge_op("Data", "A3:B3")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("table:number-columns-spanned=\"2\""), "{}", c);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_merge_cells_pseudo_row() {
        let src = create_minimal_ods_with_column();
        let ops = vec![merge_op("Sheet1", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no matching DOM node")
                    && d.message.contains("table:table-column pseudo-cell")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_out_of_range() {
        // The 2×2 sheet has no C column / row 3.
        let src = create_minimal_ods();
        let ops = vec![merge_op("Sheet1", "A1:C3")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("addresses no cell")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_unknown_sheet() {
        let src = create_ods_grid();
        let ops = vec![merge_op("Nope", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no sheet named `Nope`")
                    && d.message.contains("available sheets: Data")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_rejected_on_odt_odp() {
        let ops = vec![merge_op("S", "A1:B2")];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_odp(), FormatType::Odp, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_merge_cells_conflicts_with_set_cell_value() {
        // Both ops rewrite the master cell's opening tag → ODF-E-023.
        let src = create_ods_grid();
        let cell_id = ods_cell_id(0, 0);
        let ops = vec![
            merge_op("Data", "A1:B2"),
            PatchOp::SetCellValue {
                cell: eid(&cell_id),
                value: "X".into(),
            },
        ];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
    }

    #[test]
    fn test_merge_cells_read_back_documents_gap() {
        // Documented read-side gap: the reader does not recognize
        // `covered-table-cell` (it only counts `covered-cell`/`empty-cell`
        // toward the column index), so after a 2×2 merge of the 3×3 grid the
        // covered cells vanish from the read-back and the survivors shift left.
        // Row 1 keeps A1 + C1 (2 cells), row 2 keeps only C2 (1 cell, now at
        // column 0), row 3 is untouched (3 cells).  DOM/LO fidelity is the
        // acceptance criterion, not reader round-trip.
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.rows.len(), 3, "no row vanished: {:?}", sheet.rows);
        assert_eq!(sheet.rows[0].cells.len(), 2);
        assert_eq!(sheet.rows[0].cells[0].value.as_deref(), Some("A1"));
        assert_eq!(sheet.rows[1].cells.len(), 1);
        assert_eq!(sheet.rows[1].cells[0].value.as_deref(), Some("C2"));
        assert_eq!(sheet.rows[2].cells.len(), 3);
    }

    #[test]
    fn test_merge_cells_corpus() {
        let Some(src) = get_corpus("merged-cells-ods-001.ods") else {
            return;
        };
        // Sheet "MergedGrid" leads with a pseudo-row (table-column ×3), so the
        // first real row is A2; B2/C2 (row slot 2, cols 1-2) are clean cells.
        let ops = vec![merge_op("MergedGrid", "B2:C2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<table:covered-table-cell/>"), "{}", c);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_unmerge_cells_2x2() {
        let src = create_ods_merged();
        let ops = vec![unmerge_op("Data", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // The master's spanned attrs are gone.
        assert!(!c.contains("spanned"), "{}", c);
        // No covered placeholders remain.
        assert!(!c.contains("covered"), "{}", c);
        // The master keeps its value; the restored cells are plain.
        assert!(c.contains("office:string-value=\"A1\""), "{}", c);
        // Structure restored: 3 cells per row, read-back sees 2 rows × 3 cells.
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        let sheet = &ss.sheets[0];
        assert_eq!(sheet.rows.len(), 3);
        assert_eq!(sheet.rows[0].cells.len(), 3);
        assert_eq!(sheet.rows[1].cells.len(), 3);
        assert_eq!(sheet.rows[1].cells[0].col, 0);
    }

    #[test]
    fn test_unmerge_cells_no_merge() {
        let src = create_ods_grid();
        let ops = vec![unmerge_op("Data", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("intersects no existing merge")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_unmerge_cells_two_masters() {
        let src = create_ods_two_merges();
        let ops = vec![unmerge_op("Data", "A1:D1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("intersects 2 existing merges")
                    && d.message.contains("one merge per operation")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_unmerge_cells_single_cell_range() {
        // A single-cell range (`A1:A1`) is a valid detection window: A1 is the
        // master.  (A bare `A1` without a colon is malformed — see below.)
        let src = create_ods_merged();
        let ops = vec![unmerge_op("Data", "A1:A1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(!c.contains("spanned"), "{}", c);
        assert!(!c.contains("covered"), "{}", c);
    }

    #[test]
    fn test_unmerge_cells_bad_range() {
        let src = create_ods_merged();
        // Unmerge ranges follow the same strict `start:end` grammar as merge
        // (a single cell must be written `A1:A1`).
        for bad in ["A1", "B3:A1", "A1:B2:C3", "A$1:B2"] {
            let ops = vec![unmerge_op("Data", bad)];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "range {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"), "range {:?}", bad);
        }
    }

    #[test]
    fn test_unmerge_cells_inconsistent_structure() {
        // The master claims columns-spanned=3 but the row holds one more cell
        // than the placeholder structure allows → honest refusal.
        let src = create_ods_inconsistent_merge();
        let ops = vec![unmerge_op("Data", "A1:C1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("merge structure inconsistent")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_unmerge_cells_rejected_on_odt_odp() {
        let ops = vec![unmerge_op("S", "A1:B2")];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_odp(), FormatType::Odp, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_merge_then_unmerge_two_batches() {
        // Same-batch merge+unmerge cannot work (batch-start snapshot: the
        // unmerge plan sees the pre-merge DOM).  Two sequential batches restore
        // the structure (covered values are lost — documented).
        let src = create_ods_grid();
        let res1 = exec(&src, FormatType::Ods, &[merge_op("Data", "A1:B2")]);
        assert!(res1.accepted, "{:?}", res1.diagnostics);
        let res2 = exec(
            &res1.output,
            FormatType::Ods,
            &[unmerge_op("Data", "A1:B2")],
        );
        assert!(res2.accepted, "{:?}", res2.diagnostics);
        let c = content_of(&res2.output);
        assert!(!c.contains("spanned"), "{}", c);
        assert!(!c.contains("covered"), "{}", c);
        // The master's value survives; the restored cells are plain.
        assert!(c.contains("office:string-value=\"A1\""), "{}", c);
    }

    #[test]
    fn test_unmerge_cells_corpus_fixture_quirk() {
        let Some(src) = get_corpus("merged-cells-ods-001.ods") else {
            return;
        };
        // The corpus fixture encodes covered cells as `covered:table-cell`
        // (local name `table-cell`) — not the ODF-schema `covered-table-cell`.
        // Consistent with `ods_lookup_cell`, the executor treats them as real
        // cells (don't chase the fixture), so unmerging the fixture's A1:A2
        // merge refuses honestly with "merge structure inconsistent".
        let ops = vec![unmerge_op("MergedGrid", "A2:A3")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(
            !res.accepted,
            "fixture quirk must refuse: {:?}",
            res.diagnostics
        );
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("merge structure inconsistent")),
            "{:?}",
            res.diagnostics
        );
    }

    // ------------------------------------------------------------------
    // W6.4-B defect fix: fully-covered rows are skipped by BOTH the reader and
    // the coordinate layer (ods_sheet_row_slots), so slot/A1 coordinates at or
    // below them misaddress.  The slot-coordinate ops refuse rather than
    // silently misaddress (INV-2).
    // ------------------------------------------------------------------

    /// A 1-column sheet (one cell per row), rows A1–A3.  A full-width merge here
    /// is W=1; an H>1 full-width merge would fully cover the row below it.
    fn create_ods_one_col() -> Vec<u8> {
        let mut rows = String::new();
        for r in 1..=3 {
            rows.push_str(&format!(
                "<table:table-row><table:table-cell office:value-type=\"string\" office:string-value=\"A{}\"><text:p>A{}</text:p></table:table-cell></table:table-row>",
                r, r
            ));
        }
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data">{rows}</table:table></office:spreadsheet></office:document-content>"#
        );
        build_odf(MIME_ODS, &content)
    }

    /// A 2-col sheet carrying a 2×2 merge (A1:B2) whose second row is FULLY
    /// covered: row 2 holds only `<table:covered-table-cell
    /// number-columns-repeated="2"/>` (zero `table:table-cell` children) — exactly
    /// the structure an LO full-width merge leaves behind.  The reader and
    /// `ods_sheet_row_slots` both drop row 2, so slot coordinates misaddress.
    fn create_ods_fully_covered_row() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="Data"><table:table-row><table:table-cell table:number-columns-spanned="2" table:number-rows-spanned="2" office:value-type="string" office:string-value="A1"><text:p>A1</text:p></table:table-cell><table:covered-table-cell/></table:table-row><table:table-row><table:covered-table-cell table:number-columns-repeated="2"/></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    #[test]
    fn test_merge_cells_full_width_multi_row_refused() {
        // (i) Full-width H>1 merge on a 1-column sheet: the row below the master
        // would be reduced to a covered placeholder → a fully-covered row the
        // reader/coordinate layer skip.  Refuse rather than misaddress.
        let src = create_ods_one_col();
        let ops = vec![merge_op("Data", "A1:A2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted, "{:?}", res.diagnostics);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("would fully cover row A2")
                    && d.message
                        .contains("full-width multi-row merges are refused")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_merge_cells_h1_full_width_accepted() {
        // (ii) An H=1 merge never creates a fully-covered row (the master's row
        // keeps its master cell → still qualifies), so it is ACCEPTED even when it
        // spans the full width.  (A literal 1-column H=1 merge is a single cell,
        // refused separately as single-cell; full-width H=1 acceptance is shown on
        // the 3-column grid.)
        let src = create_ods_grid();
        let ops = vec![merge_op("Data", "A1:C1")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // Master A1 carries the full-width spanned attr; a covered placeholder
        // follows, and the master's own value cell survives.
        assert!(
            c.contains("number-columns-spanned=\"3\""),
            "master spanned attrs: {}",
            c
        );
        assert!(c.contains("office:string-value=\"A1\""), "{}", c);
        assert!(c.contains("<table:covered-table-cell/>"), "{}", c);
        // No fully-covered row was introduced: the sheet still reads back with
        // all three rows (a dropped row would read back as 2).
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        assert_eq!(ss.sheets[0].rows.len(), 3);
    }

    #[test]
    fn test_merge_unmerge_roundtrip_partial_width() {
        // (iii) A partial-width merge (column C survives) followed by unmerge
        // round-trips: both accepted, merge structure restored.
        let src = create_ods_grid();
        let merge = exec(&src, FormatType::Ods, &[merge_op("Data", "A1:B2")]);
        assert!(merge.accepted, "{:?}", merge.diagnostics);
        let merged = content_of(&merge.output);
        assert!(
            merged.contains("number-columns-spanned=\"2\""),
            "{}",
            merged
        );
        assert!(merged.contains("number-rows-spanned=\"2\""), "{}", merged);
        let un = exec(
            &merge.output,
            FormatType::Ods,
            &[unmerge_op("Data", "A1:B2")],
        );
        assert!(un.accepted, "{:?}", un.diagnostics);
        let out = content_of(&un.output);
        // The merge structure is fully removed and the grid restored: no spanned
        // attrs, no covered placeholders, and a full 3×3 of plain
        // table:table-cell.  The covered cells come back EMPTY — their values
        // were discarded at merge time (a documented lossy round-trip); the
        // master's own value survives.
        assert!(!out.contains("number-columns-spanned"), "{}", out);
        assert!(!out.contains("number-rows-spanned"), "{}", out);
        assert!(!out.contains("covered-table-cell"), "{}", out);
        assert_eq!(out.matches("<table:table-cell").count(), 9, "{}", out);
        assert!(out.contains("office:string-value=\"A1\""), "{}", out);
    }

    #[test]
    fn test_unmerge_cells_fully_covered_row_refused() {
        // (iv) Unmerge on a sheet containing a fully-covered row refuses (the
        // coordinate layer skips that row, so addressing misaddresses).
        let src = create_ods_fully_covered_row();
        let ops = vec![unmerge_op("Data", "A1:B2")];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted, "{:?}", res.diagnostics);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("fully-covered row") && d.message.contains("would misaddress")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_slot_ops_fully_covered_row_refused() {
        // (v) write_formula / set_cell_comment / docx_set_table_cell all refuse on
        // a sheet containing a fully-covered row (silent misaddress forbidden).
        let src = create_ods_fully_covered_row();
        let res = exec(&src, FormatType::Ods, &[write_formula_op("A1", "=1+1")]);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("fully-covered row")),
            "{:?}",
            res.diagnostics
        );
        let res = exec(
            &src,
            FormatType::Ods,
            &[comment_op("Data", "A1", "Note", None)],
        );
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("fully-covered row")),
            "{:?}",
            res.diagnostics
        );
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let res = exec(
            &src,
            FormatType::Ods,
            &[PatchOp::DocxSetTableCell {
                table: eid(&sid),
                row: 0,
                col: 0,
                content: "Z".into(),
                runs: None,
            }],
        );
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("fully-covered row")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_slot_ops_normal_sheet_no_over_refusal() {
        // (vi) The same ops still work on a normal sheet (no over-refusal).
        let src = create_ods_grid();
        let res = exec(
            &src,
            FormatType::Ods,
            &[write_formula_op("C3", "=A1+A2+A3")],
        );
        assert!(res.accepted, "{:?}", res.diagnostics);
        let res = exec(
            &src,
            FormatType::Ods,
            &[comment_op("Data", "A1", "Note", None)],
        );
        assert!(res.accepted, "{:?}", res.diagnostics);
        let sid = first_id_of_kind(&src, "ods", TargetKind::Sheet).expect("sheet id");
        let res = exec(
            &src,
            FormatType::Ods,
            &[PatchOp::DocxSetTableCell {
                table: eid(&sid),
                row: 0,
                col: 0,
                content: "Z".into(),
                runs: None,
            }],
        );
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(content_of(&res.output).contains("office:string-value=\"Z\""));
    }

    // ------------------------------------------------------------------
    // W6.4-B: sheet lifecycle (ods)
    // ------------------------------------------------------------------

    /// Two sheets, "S1" and "S2", each one row with one cell.
    fn create_ods_two_sheets() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string" office:string-value="One"><text:p>One</text:p></table:table-cell></table:table-row></table:table><table:table table:name="S2"><table:table-row><table:table-cell office:value-type="string" office:string-value="Two"><text:p>Two</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// Three sheets, "S1", "S2", "S3".
    fn create_ods_three_sheets() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string" office:string-value="One"><text:p>One</text:p></table:table-cell></table:table-row></table:table><table:table table:name="S2"><table:table-row><table:table-cell office:value-type="string" office:string-value="Two"><text:p>Two</text:p></table:table-cell></table:table-row></table:table><table:table table:name="S3"><table:table-row><table:table-cell office:value-type="string" office:string-value="Three"><text:p>Three</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:document-content>"#;
        build_odf(MIME_ODS, content)
    }

    /// The sheet names in document order (byte-level, for order assertions).
    fn ods_sheet_names(content: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = content;
        while let Some(i) = rest.find("<table:table ") {
            let tag = &rest[i..];
            let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
            if let Some(n) = tag.find("table:name=\"") {
                let after = &tag[n + "table:name=\"".len()..];
                if let Some(e) = after.find('"') {
                    out.push(after[..e].to_string());
                }
            }
            rest = &rest[i + "<table:table ".len()..];
        }
        out
    }

    #[test]
    fn test_add_sheet_append() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "New".into(),
            position: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["Sheet1", "New"]);
        // Minimal sheet shape: one column (no repeat → no pseudo-row), one row,
        // one empty cell.
        assert!(
            c.contains("<table:table table:name=\"New\"><table:table-column/><table:table-row><table:table-cell/></table:table-row></table:table>"),
            "{}",
            c
        );
        assert_eq!(res.changed_parts, vec!["content.xml".to_string()]);
        // The new sheet qualifies in the reader IR (A1 addresses a real cell).
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        assert_eq!(ss.sheets.len(), 2);
        assert_eq!(ss.sheets[1].rows.len(), 1);
        assert_eq!(ss.sheets[1].rows[0].cells.len(), 1);
    }

    #[test]
    fn test_add_sheet_position_insert() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "First".into(),
            position: Some(0),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["First", "Sheet1"]);
    }

    #[test]
    fn test_add_sheet_position_count_appends() {
        // position == sheet count appends (mirror of the XLSX W4 semantics).
        let src = create_minimal_ods();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "Last".into(),
            position: Some(1),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["Sheet1", "Last"]);
    }

    #[test]
    fn test_add_sheet_position_out_of_range() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "X".into(),
            position: Some(2),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("position 2 out of range")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_add_sheet_duplicate_name() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "Sheet1".into(),
            position: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("already exists")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_add_sheet_duplicate_effective_name() {
        // A sheet without `table:name` has the reader's effective name "Sheet1".
        let src = create_ods_unnamed_sheet();
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "Sheet1".into(),
            position: None,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_add_sheet_empty_name() {
        let src = create_minimal_ods();
        for bad in ["", "   "] {
            let ops = vec![PatchOp::AddSheet {
                sheet_name: bad.into(),
                position: None,
            }];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "name {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"));
        }
    }

    #[test]
    fn test_add_sheet_rejected_on_odt_odp() {
        let ops = vec![PatchOp::AddSheet {
            sheet_name: "X".into(),
            position: None,
        }];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_odp(), FormatType::Odp, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_delete_sheet() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::DeleteSheet {
            sheet_name: "S2".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["S1"]);
        assert!(!c.contains("Two"), "{}", c);
    }

    #[test]
    fn test_delete_sheet_only_sheet() {
        let src = create_minimal_ods();
        let ops = vec![PatchOp::DeleteSheet {
            sheet_name: "Sheet1".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("only sheet")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_delete_sheet_unknown() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::DeleteSheet {
            sheet_name: "Nope".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("no sheet named `Nope`")
                    && d.message.contains("available sheets: S1, S2")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_delete_sheet_rejected_on_odt_odp() {
        let ops = vec![PatchOp::DeleteSheet {
            sheet_name: "S".into(),
        }];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_rename_sheet() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "S1".into(),
            new_name: "Data".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["Data", "S2"]);
        assert!(!c.contains("S1"), "{}", c);
    }

    #[test]
    fn test_rename_sheet_unnamed_sheet() {
        // The unnamed sheet is addressed by its effective name; the rename
        // inserts the missing `table:name`.
        let src = create_ods_unnamed_sheet();
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "Sheet1".into(),
            new_name: "Data".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<table:table table:name=\"Data\">"), "{}", c);
    }

    #[test]
    fn test_rename_sheet_case_sensitive() {
        // Unlike the XLSX W4 path (case-insensitive), ODF names are exact.
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "S1".into(),
            new_name: "s1".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["s1", "S2"]);
    }

    #[test]
    fn test_rename_sheet_empty_new_name() {
        let src = create_ods_two_sheets();
        for bad in ["", "  "] {
            let ops = vec![PatchOp::RenameSheet {
                sheet_name: "S1".into(),
                new_name: bad.into(),
            }];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "new_name {:?} must refuse", bad);
            assert!(has_code(&res, "ODF-E-022"));
        }
    }

    #[test]
    fn test_rename_sheet_duplicate() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "S1".into(),
            new_name: "S2".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("already exists")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_rename_sheet_unknown() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "Nope".into(),
            new_name: "X".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_rename_sheet_rejected_on_odt_odp() {
        let ops = vec![PatchOp::RenameSheet {
            sheet_name: "S".into(),
            new_name: "X".into(),
        }];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_reorder_sheet() {
        let src = create_ods_three_sheets();
        // Move S1 (index 0) to position 2 → S2, S3, S1.
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "S1".into(),
            position: 2,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["S2", "S3", "S1"]);
    }

    #[test]
    fn test_reorder_sheet_move_back() {
        let src = create_ods_three_sheets();
        // Move S3 (index 2) to position 0 → S3, S1, S2.
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "S3".into(),
            position: 0,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["S3", "S1", "S2"]);
    }

    #[test]
    fn test_reorder_sheet_noop() {
        // position == current → no-op success, byte-identical output.
        let src = create_ods_three_sheets();
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "S2".into(),
            position: 1,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        assert!(res.changed_parts.is_empty());
        assert_eq!(res.output, src, "no-op must be byte-identical");
    }

    #[test]
    fn test_reorder_sheet_out_of_range() {
        let src = create_ods_three_sheets();
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "S1".into(),
            position: 3,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("position 3 out of range")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_reorder_sheet_unknown() {
        let src = create_ods_three_sheets();
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "Nope".into(),
            position: 0,
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_reorder_sheet_conflicts_with_cell_op() {
        // The delete span covers the whole sheet — a cell op inside it conflicts.
        let src = create_ods_three_sheets();
        let cell_id = ods_cell_id(0, 0);
        let ops = vec![
            PatchOp::ReorderSheet {
                sheet_name: "S1".into(),
                position: 2,
            },
            PatchOp::SetCellValue {
                cell: eid(&cell_id),
                value: "X".into(),
            },
        ];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-023"));
    }

    #[test]
    fn test_reorder_sheet_rejected_on_odt_odp() {
        let ops = vec![PatchOp::ReorderSheet {
            sheet_name: "S".into(),
            position: 0,
        }];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_copy_sheet() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::CopySheet {
            sheet_name: "S1".into(),
            new_name: "S1copy".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert_eq!(ods_sheet_names(&c), vec!["S1", "S2", "S1copy"]);
        // The clone carries the source's content.
        assert!(c.contains("office:string-value=\"One\""), "{}", c);
        assert_eq!(c.matches("office:string-value=\"One\"").count(), 2, "{}", c);
    }

    #[test]
    fn test_copy_sheet_read_back() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::CopySheet {
            sheet_name: "S1".into(),
            new_name: "S1copy".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let pkg = parse_odf(&res.output).expect("output parses");
        let rr = read_ods(&pkg).expect("read_ods ok");
        let ss: Spreadsheet = serde_json::from_slice(&rr.ir).expect("spreadsheet");
        assert_eq!(ss.sheets.len(), 3);
    }

    #[test]
    fn test_copy_sheet_duplicate_name() {
        let src = create_ods_two_sheets();
        // Duplicate of an existing name...
        for dup in ["S1", "S2"] {
            let ops = vec![PatchOp::CopySheet {
                sheet_name: "S1".into(),
                new_name: dup.into(),
            }];
            let res = exec(&src, FormatType::Ods, &ops);
            assert!(!res.accepted, "dup {:?} must refuse", dup);
            assert!(has_code(&res, "ODF-E-022"));
            assert!(
                res.diagnostics
                    .iter()
                    .any(|d| d.message.contains("already exists")),
                "{:?}",
                res.diagnostics
            );
        }
    }

    #[test]
    fn test_copy_sheet_empty_name() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::CopySheet {
            sheet_name: "S1".into(),
            new_name: "".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    #[test]
    fn test_copy_sheet_unknown() {
        let src = create_ods_two_sheets();
        let ops = vec![PatchOp::CopySheet {
            sheet_name: "Nope".into(),
            new_name: "X".into(),
        }];
        let res = exec(&src, FormatType::Ods, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
    }

    #[test]
    fn test_copy_sheet_rejected_on_odt_odp() {
        let ops = vec![PatchOp::CopySheet {
            sheet_name: "S".into(),
            new_name: "X".into(),
        }];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
    }

    // ------------------------------------------------------------------
    // W6.4-B: ODP set_shape_props / set_slide_text
    // ------------------------------------------------------------------

    /// The reader's slide id for slide index `si` (mirror scheme).
    fn ods_slide_id(si: usize) -> String {
        ElementId::from_content_hash("slide", &[&format!("slide:{si}")], "")
            .as_str()
            .to_string()
    }

    /// The reader's (kind-degenerate) shape id for a drawing local name.
    fn odp_shape_reader_id(local: &str) -> String {
        ElementId::from_content_hash(local, &[], "")
            .as_str()
            .to_string()
    }

    /// The tagged slide id `stichos inspect` surfaces.
    fn odp_slide_tagged_id(src: &[u8], si: usize) -> Option<String> {
        let pkg = parse_odf(src).ok()?;
        let rr = read_odp(&pkg).ok()?;
        let pres: Presentation = serde_json::from_slice(&rr.ir).ok()?;
        let slide = pres.slides.get(si)?;
        Some(
            ElementId::derive("slide", &[&format!("slide:{si}")], slide)
                .as_str()
                .to_string(),
        )
    }

    /// Two pages, each with one `draw:text-box` shape (both shapes share the
    /// degenerate reader id — the containment test needs two pages).  The
    /// `svg` prefix is declared on each page (as LibreOffice does), so the
    /// positive containment case can write geometry.
    fn create_odp_two_pages() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:presentation><draw:page draw:name="page1" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:text-box><text:p>First</text:p></draw:text-box></draw:page><draw:page draw:name="page2" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:text-box><text:p>Second</text:p></draw:text-box></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    /// LibreOffice-style nesting: `draw:frame` → `draw:text-box` → `svg:svg` →
    /// `office:text` → `text:p`, with `xmlns:svg` declared on the page (not the
    /// root — the scope walk must find it).
    fn create_odp_lo_nesting() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:presentation><draw:page draw:name="page1" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:frame draw:name="Title1"><draw:text-box><svg:svg><office:text><text:p>Old Title</text:p></office:text></svg:svg></draw:text-box></draw:frame></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    /// The corpus fixtures' nesting: `draw:frame` → `draw:text-box` →
    /// `text:p` (no `office:text`) — the tier-3 container.
    fn create_odp_frame_textbox() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:presentation><draw:page draw:name="page1"><draw:frame draw:name="F1"><draw:text-box><text:p>Frame Text</text:p><text:p>More</text:p></draw:text-box></draw:frame></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    /// A page whose shape declares no `svg` prefix anywhere (the svg-prefix
    /// guard test).
    fn create_odp_no_svg() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"><office:presentation><draw:page draw:name="page1"><draw:frame draw:name="F1"><draw:text-box><text:p>x</text:p></draw:text-box></draw:frame></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    /// A frame with no text container at all.
    fn create_odp_no_container() -> Vec<u8> {
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"><office:presentation><draw:page draw:name="page1"><draw:frame draw:name="F1"><draw:image/></draw:frame></draw:page></office:presentation></office:document-content>"#;
        build_odf(MIME_ODP, content)
    }

    fn shape_props_op(
        slide_id: &str,
        shape_id: &str,
        x: Option<f64>,
        y: Option<f64>,
        w: Option<f64>,
        h: Option<f64>,
    ) -> PatchOp {
        PatchOp::SetShapeProps {
            slide_id: slide_id.into(),
            shape_id: shape_id.into(),
            x_pt: x,
            y_pt: y,
            width_pt: w,
            height_pt: h,
            rotation: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        }
    }

    fn slide_text_op(slide_id: &str, shape_id: &str, text: &str) -> PatchOp {
        PatchOp::SetSlideText {
            slide_id: slide_id.into(),
            shape_id: shape_id.into(),
            text: text.into(),
        }
    }

    #[test]
    fn test_set_shape_props_geometry() {
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(
            &slide,
            &shape,
            Some(72.0),
            Some(200.0),
            Some(100.0),
            Some(50.0),
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        // pt → cm at 3-decimal precision, trailing zeros stripped.
        assert!(c.contains("svg:x=\"2.54cm\""), "{}", c);
        assert!(c.contains("svg:y=\"7.056cm\""), "{}", c);
        assert!(c.contains("svg:width=\"3.528cm\""), "{}", c);
        assert!(c.contains("svg:height=\"1.764cm\""), "{}", c);
        assert_eq!(res.changed_element_ids, vec![shape]);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_set_shape_props_partial_geometry() {
        // Only x and width set → only those two attributes are written.
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(
            &slide,
            &shape,
            Some(72.0),
            None,
            Some(100.0),
            None,
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("svg:x=\"2.54cm\""), "{}", c);
        assert!(c.contains("svg:width=\"3.528cm\""), "{}", c);
        assert!(!c.contains("svg:y="), "{}", c);
        assert!(!c.contains("svg:height="), "{}", c);
    }

    #[test]
    fn test_set_shape_props_rotation_refused() {
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let mut op = shape_props_op(&slide, &shape, Some(72.0), None, None, None);
        if let PatchOp::SetShapeProps { rotation, .. } = &mut op {
            *rotation = Some(45.0);
        }
        let res = exec(&src, FormatType::Odp, &[op]);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("rotation/fill/line")
                    && d.message.contains("never partially applied")
            }),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_shape_props_fill_line_refused() {
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        for field in ["fill", "line_color", "line_width"] {
            let mut op = shape_props_op(&slide, &shape, None, None, None, None);
            match field {
                "fill" => {
                    if let PatchOp::SetShapeProps { fill_color, .. } = &mut op {
                        *fill_color = Some("#FF0000".into());
                    }
                }
                "line_color" => {
                    if let PatchOp::SetShapeProps { line_color, .. } = &mut op {
                        *line_color = Some("#00FF00".into());
                    }
                }
                _ => {
                    if let PatchOp::SetShapeProps { line_width_pt, .. } = &mut op {
                        *line_width_pt = Some(2.0);
                    }
                }
            }
            let res = exec(&src, FormatType::Odp, &[op]);
            assert!(!res.accepted, "{} must refuse", field);
            assert!(has_code(&res, "ODF-E-022"), "{}", field);
        }
    }

    #[test]
    fn test_set_shape_props_all_none() {
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(&slide, &shape, None, None, None, None)];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("nothing to apply")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_shape_props_non_finite() {
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(
            &slide,
            &shape,
            Some(f64::NAN),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("non-finite")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_shape_props_unknown_targets() {
        let src = create_odp_lo_nesting();
        let shape = odp_shape_reader_id("frame");
        // Unknown slide.
        let ops = vec![shape_props_op("nope", &shape, Some(1.0), None, None, None)];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        // Unknown shape.
        let ops2 = vec![shape_props_op(
            &ods_slide_id(0),
            "nope",
            Some(1.0),
            None,
            None,
            None,
        )];
        let res2 = exec(&src, FormatType::Odp, &ops2);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-021"));
    }

    #[test]
    fn test_set_shape_props_wrong_kind() {
        // The slide target must resolve to a slide; a shape id refuses.
        let src = create_odp_lo_nesting();
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(&shape, &shape, Some(1.0), None, None, None)];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("not a slide")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_shape_props_containment() {
        // The degenerate shape id resolves first-wins to page 1's shape;
        // addressing it under page 2 refuses with the degeneracy explanation.
        let src = create_odp_two_pages();
        let shape = odp_shape_reader_id("text-box");
        let ops = vec![shape_props_op(
            &ods_slide_id(1),
            &shape,
            Some(1.0),
            None,
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics.iter().any(|d| {
                d.message.contains("kind-degenerate") && d.message.contains("outside slide")
            }),
            "{:?}",
            res.diagnostics
        );
        // The same shape under page 1 works.
        let ops2 = vec![shape_props_op(
            &ods_slide_id(0),
            &shape,
            Some(1.0),
            None,
            None,
            None,
        )];
        let res2 = exec(&src, FormatType::Odp, &ops2);
        assert!(res2.accepted, "{:?}", res2.diagnostics);
    }

    #[test]
    fn test_set_shape_props_no_svg_prefix() {
        let src = create_odp_no_svg();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![shape_props_op(&slide, &shape, Some(1.0), None, None, None)];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics.iter().any(|d| d.message.contains("svg")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_shape_props_rejected_on_odt_ods() {
        let ops = vec![shape_props_op("s", "e", Some(1.0), None, None, None)];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_ods(), FormatType::Ods, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_set_shape_props_corpus() {
        let Some(src) = get_corpus("cjk-text-odp-001.odp") else {
            return;
        };
        // The corpus fixture declares xmlns:svg on draw:page (not the root) —
        // the scope walk must find it.
        let ids = odp_shape_tagged_ids(&src);
        assert!(!ids.is_empty(), "corpus odp has shapes");
        let ops = vec![shape_props_op(
            &ods_slide_id(0),
            &ids[0],
            Some(72.0),
            Some(100.0),
            None,
            None,
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("svg:x=\"2.54cm\""), "{}", c);
        assert!(c.contains("svg:y=\"3.528cm\""), "{}", c);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_set_slide_text_lo_nesting() {
        // Tier 1: the office:text descendant (LO's real nesting).
        let src = create_odp_lo_nesting();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![slide_text_op(&slide, &shape, "New Title")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>New Title</text:p>"), "{}", c);
        assert!(!c.contains("Old Title"), "{}", c);
        assert_eq!(res.changed_element_ids, vec![shape]);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_set_slide_text_direct_p() {
        // Tier 2: the shape's direct text:p children (reader fixture nesting —
        // create_minimal_odp's shape is the text-box itself).
        let src = create_minimal_odp();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("text-box");
        let ops = vec![slide_text_op(&slide, &shape, "Replaced")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>Replaced</text:p>"), "{}", c);
        assert!(!c.contains("Shape Text"), "{}", c);
    }

    #[test]
    fn test_set_slide_text_textbox_tier3() {
        // Tier 3: the first draw:text-box descendant (corpus nesting).
        let src = create_odp_frame_textbox();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![slide_text_op(&slide, &shape, "Box Text")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>Box Text</text:p>"), "{}", c);
        assert!(!c.contains("Frame Text"), "{}", c);
        assert!(!c.contains("More"), "{}", c);
    }

    #[test]
    fn test_set_slide_text_empty() {
        // Empty text writes a self-closing <text:p/>.
        let src = create_minimal_odp();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("text-box");
        let ops = vec![slide_text_op(&slide, &shape, "")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p/>"), "{}", c);
        assert!(!c.contains("Shape Text"), "{}", c);
    }

    #[test]
    fn test_set_slide_text_escaped() {
        let src = create_minimal_odp();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("text-box");
        let ops = vec![slide_text_op(&slide, &shape, "a <b> & c")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>a &lt;b&gt; &amp; c</text:p>"), "{}", c);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_set_slide_text_self_closing_container() {
        // A self-closing office:text container converts to paired form around
        // the new text:p.
        let content = r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:presentation><draw:page draw:name="page1"><draw:frame draw:name="F1"><office:text/></draw:frame></draw:page></office:presentation></office:document-content>"#;
        let src = build_odf(MIME_ODP, content);
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![slide_text_op(&slide, &shape, "Filled")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(
            c.contains("<office:text><text:p>Filled</text:p></office:text>"),
            "{}",
            c
        );
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_set_slide_text_no_container() {
        let src = create_odp_no_container();
        let slide = ods_slide_id(0);
        let shape = odp_shape_reader_id("frame");
        let ops = vec![slide_text_op(&slide, &shape, "x")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("no text container")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_slide_text_containment() {
        let src = create_odp_two_pages();
        let shape = odp_shape_reader_id("text-box");
        let ops = vec![slide_text_op(&ods_slide_id(1), &shape, "x")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("outside slide")),
            "{:?}",
            res.diagnostics
        );
    }

    #[test]
    fn test_set_slide_text_rejected_on_odt_ods() {
        let ops = vec![slide_text_op("s", "e", "x")];
        let res = exec(&create_minimal_odt(), FormatType::Odt, &ops);
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-022"));
        let res2 = exec(&create_minimal_ods(), FormatType::Ods, &ops);
        assert!(!res2.accepted);
        assert!(has_code(&res2, "ODF-E-022"));
    }

    #[test]
    fn test_set_slide_text_corpus() {
        let Some(src) = get_corpus("cjk-text-odp-001.odp") else {
            return;
        };
        // The corpus shapes are draw:frame → draw:text-box → text:p (tier 3).
        // ODP shape ids are kind-degenerate: the reader fills every SlideElement
        // field with `None`, so both draw:frame shapes carry an identical struct
        // and their tagged ids collide — resolution is first-wins to Title1.
        let ids = odp_shape_tagged_ids(&src);
        assert_eq!(ids.len(), 2, "corpus odp has 2 shapes");
        assert_eq!(ids[0], ids[1], "frame shape ids are kind-degenerate");
        // Address the (collided) id → first-wins lands on Title1.
        let ops = vec![slide_text_op(&ods_slide_id(0), &ids[0], "Replaced title")];
        let res = exec(&src, FormatType::Odp, &ops);
        assert!(res.accepted, "{:?}", res.diagnostics);
        let c = content_of(&res.output);
        assert!(c.contains("<text:p>Replaced title</text:p>"), "{}", c);
        // Title1's original text is replaced; Body1 (床前明月光…) is untouched —
        // proof the write went first-wins to Title1, not Body1.
        assert!(!c.contains("静夜思"), "title text replaced: {}", c);
        assert!(c.contains("床前明月光"), "body untouched: {}", c);
        parse_xml(c.as_bytes()).expect("output parses");
    }

    #[test]
    fn test_odp_slide_tagged_id_resolves() {
        // The tagged slide id `stichos inspect` surfaces resolves via the alias
        // pass (same node as the reader's slide id).
        let src = create_odp_two_pages();
        let tagged = odp_slide_tagged_id(&src, 1).expect("tagged slide id");
        let ops = vec![slide_text_op(
            &tagged,
            &odp_shape_reader_id("text-box"),
            "x",
        )];
        let res = exec(&src, FormatType::Odp, &ops);
        // The shape resolves first-wins to page 1's shape → containment refuses
        // (page 2), proving the tagged slide id resolved to page 2.
        assert!(!res.accepted);
        assert!(has_code(&res, "ODF-E-021"));
        assert!(
            res.diagnostics
                .iter()
                .any(|d| d.message.contains("outside slide")),
            "{:?}",
            res.diagnostics
        );
    }
}
