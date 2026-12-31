# CHANGELOG

## [0.3.0] — 2026-12-13

Feature minor: the **lib-parity track (W0–W10)** plus **T1-advanced (IR contract)**.
Grounded record: `docs/lib-parity-plan.md` (§4 workstream definitions, §§7–16 session
logs); release gate: `tools/parity_gate.sh` (W10). **No winget manifest bump** (owner
decision 5). The W0 defect-remediation batch — planned to ship as 0.2.3 — was never
tagged and rides in this release.

### Added

- **IR contract (T1-advanced):** IR_VERSION bumped `1.0.0` → `1.1.0` (gp-core): additive
  IR types for T1-advanced (StyleDef, RunPropDef, ParaPropDef, Properties, Hyperlink,
  FieldGrouped, SectionInfo, Sheet.* fields, Spreadsheet.defined_names, Slide.notes,
  SlideElement shape/placeholder/chart fields, Presentation theme/slide_size/master_ids,
  Theme, Chart, ChartSeries, SlideIdRef, etc.). Contract C1 updated accordingly.
  Breaking changes still require a minor bump per C7.
- **Read parity (W1):** pptx theme / charts / slide-size / notes / connectors + group
  nesting surfaced; xlsx per-cell styles; docx footnotes/endnotes + headers/footers;
  comments + reply threads; capability matrix introduced with both-direction guards.
- **Creation parity (W2):** CSV/markdown-table → xlsx, template theme/master carry,
  ODS/ODP creation, metadata flags.
  A3 (2026-12-30): `create --format pptx --source-type csv|markdown-table` maps the
  source to a slide table — one slide per sheet, the sheet grid as a real DrawingML
  table (`a:tbl` in a `p:graphicFrame`, python-pptx `GraphicFrame.table` readable),
  header row first with `firstRow="1"`, the field delimiter sniffed comma vs tab
  from the first line (one sniff shared by the xlsx/ods/pptx routes), ragged rows
  padded, and empty/whitespace input refuses **ENG-E-021** — the csv/tsv→pptx path
  never silently produces a 0-row deck (the pre-A3 create path refused CLI-E-001;
  the report 06 N10/F16 `inspect --output-format csv/tsv` EXPORT finding is
  separate and stays open).
- **Edit parity (W3–W6):** 16 docx + 15 xlsx + 13 pptx surgical PatchOps (tracked-
  revision aware, oracle-verified), formula-eval tranche (XIRR/XNPV/COUNTIF,
  `$`-anchored refs), and the ODF port — 19 op variants across odt/ods/odp with honest
  refusals (ODF-E-020…023) replacing every silent no-op arm.
- **PDF surface completion (W7):** real FlateDecode decompression + reader fixes
  (/Contents arrays, page-tree order, annotation ordinals), `annots redact` + MCP
  `redact_region`, `form list|fill` + MCP `list_form_fields`/`fill_form_field`.
- **Escape hatch + scripting (W8):** `xml_patch` raw-XML PatchOp — set_attr /
  append_child / remove via a strict XPath subset, zero new deps, C10 policy-gated,
  journaled, atomic all-or-nothing, validate post-condition (refusals OOX-E-075…079,
  ODF refuses honestly); Rhai `script --doc` document API — one atomic multi-op
  transaction, sidecar `<stem>.edited.<ext>`, MCP `script_tool` doc/output/direct/author.
- **Verification (W9–W10):** pyoracle python-lib read-back oracle (115 tests incl.
  pikepdf PDF parity); `ooxml_op_coverage` / `odf_op_coverage` acceptance nets proving
  every write op has a corpus sweep, guard probe, or oracle source in both directions;
  `tools/parity_gate.sh` — the W10 release gate (capability-matrix two-way projection,
  capability guards, pyoracle, corpus duplicate-part check).
- **Surface:** 27 MCP tools / 25 CLI verbs / schema_version 1.8.0 (additive-only since
  v1.0.0); decision **D30** (xml_patch escape hatch) added to `project_concept.md` §16.

### Alignment-audit remediation — Waves A–D (2026-12-14…2026-12-20)

The pylib alignment-audit workplan (`docs/alignment-audit-2026-12-13.md` §4) executed
before 0.3.0 was tagged; the audit doc's execution logs §§8–11 are the grounded record
for this subsection:

- **Wave A — defect fixes (A1–A11, the V1–V15 audit classes):** xlsx shared-string write
  path + full cell-type matrix, pptx/odf creation parity (rels/CT/`sldSz` fixes + the deep
  create-gate), comment-add persistence on both surfaces, `set_cell_rich` replace
  semantics, workbook-protection honesty, `docx_split_cell` gridSpan fix, pptx EMU→pt
  reader units, tracked-insert validity + help-text honesty (the default `apply`/`edit`
  path is a committed direct edit — tracked revisions are opt-in), `set_cell_style` merge
  semantics, xlsx id-addressing (OD3-B). The silent-accept defect class is dead: executor
  catch-alls refuse with new codes OOX-E-080…088; engines gain ENG-E-031…034 + ENG-I-001.
- **Wave B — read-surface parity (B1–B5):** `inspect --detail full` content surfaces for
  docx/xlsx/pptx (run props, resolved cell styles, rich SST runs, chart data; row-level
  pagination + `--export`; `inspect_document` schema 1.9.0; GP-W-317 first emission),
  chart read completion, capability-matrix honesty sync.
- **Wave C — feature gaps (C1–C8):** docx paragraph props / sections / vertical merges /
  style delete, core properties ×3 + the create-flag fix, hyperlinks (pptx now routed),
  pptx table + paragraph props, xlsx row/col dims + autofilter preservation + sort
  validation, chart create/read (32 python-pptx-creatable types; the V12 chart-slide
  delete cascade fixed), Track F formula remainders (named ranges + structured refs in
  production, 6-fixture tranche, three arithmetically-wrong fixtures corrected); codes
  OOX-E-089…098 + ENG-W-012.
- **Wave D — hardening + doc-sync (D1–D4):** D1 load-assertion sweep — 72 of 73 write
  wires load-asserted by a pyoracle oracle, enforced by the new
  `ooxml_load_assertion_coverage` net; five legacy pptx span routes' silent no-op fixed
  (OOX-E-081). D2 corpus 171→174 (rich shared-strings xlsx, chart-type pptx,
  multi-master pptx) + the pr.yml nightly deferred-set sync. D3 `e2e-cycle` CI job —
  create→load→edit→load per format on every PR. D4 doc-sync (this entry + `AGENTS.md` +
  `docs/support-matrix.md` + C7/planning-doc claim corrections).
- **C2-ODF — ODF core properties (2026-12-20, audit §9.5 B1 / §10.5 C2):** the odt/ods/odp
  readers parse `meta.xml` (spec shape — terms nested in `<office:meta>`; legacy and flat
  shapes tolerated; missing part → properties `None`) and surface it via
  `inspect --detail full` (`surface.odt/ods/odp.core_properties`); `set_core_props`
  merge-edits — or creates with manifest wiring — `meta.xml` on all three formats
  (`dc:date` refresh mirrors the OOXML editor-save route; `creator` writes `dc:creator`
  only; operands with no ODF equivalent — `category`/`revision`/`last_modified_by` — plus
  empty ops and invalid W3CDTF refuse ODF-E-022). Capability matrix 84 → **87** rows
  (core_properties ReadWrite ×3, both-direction guards); odf_op_coverage +1 route.
- **Post-Wave-D tranche — xlsx autofilter criteria WRITE + B3 read-remainder decisions
  (2026-12-20, audit §10.5 C6 / §9.5 B3; grounded record `docs/alignment-audit-2026-12-13.md`
  §12):** `set_auto_filter` gains the additive `filter_columns` operand
  (`[{col_id, values[]}]` — the openpyxl `add_filter_column` model) and writes NEW
  `<filterColumn>` criteria (ECMA-376 CT_FilterColumn `<filters><filter val/>` layout,
  values escaped); supplying it REPLACES the existing criteria children (sortState/extLst
  survive) while the `None` default keeps the C6 preservation behaviour. Malformed operands
  (duplicate `col_id`, empty `values`, `col_id` outside the range span) refuse up front with
  new code **OOX-E-099**. The xlsx reader now descends into the `<filters>` wrapper so
  criteria round-trip. The two §9.5 B3 read-remainder items are documented-as-deliberate
  (not changed): `cached_value` on `t="s"` keeps the raw SST index (the display chain
  prefers the resolved `value`), and the colour convention stays split (6-char RGB font/fill
  vs 8-char ARGB `tab_color`) — unifying would drift goldens and break consumers. Measured:
  workspace lib **2 972**, adapters-ooxml all-targets **938**, pyoracle **268**, goldens 12/12
  (no re-bless), `parity_gate.sh` 9/9.
- Test trajectory (measured 2026-12-21, post-tranche): workspace lib 2 784 → **2 927**
  (Wave D) → **2 986** (remaining-tasks tranche T1–T11), all-targets 3 314 → **3 532** →
  **3 616**, pyoracle 115 → **248** → **277**, corpus 169 → **174** fixtures;
  capability matrix 78 → **84** → **87** rows (two-way projection green 87↔87);
  `tools/parity_gate.sh` green (normal run 9/9); goldens 12/12.

### Post-Wave-D remaining-tasks tranche — T1–T11 (2026-12-20…21)

The "everything open" tranche after Waves A–D — the audit §11.4 doable items plus all
actionable §9.5/§10.5 deferrals, one subagent at a time, lead-verified between tasks.
Grounded record: `docs/alignment-audit-2026-12-13.md` §14 (per-task record, gate
trajectory, the explicitly NOT-executable list, out-of-scope observations). Two tranche
tasks landed as bullets in the subsection above — T3 ODF core properties ("C2-ODF") and
T7 autofilter criteria WRITE + code OOX-E-099 ("Post-Wave-D tranche"); the capability
matrix went 84 → **87** rows with T3 (core_properties ReadWrite ×3) and the pptx
`hyperlinks` row flipped Write → **ReadWrite** with T10.

- **validate-ODF wiring (T1, audit §11.4 #2):** CLI `validate` and MCP `validate_package`
  route odt/ods/odp through `adapters_odf::validate` (ext-based `validate_document_bytes`
  dispatch) — the D3-discovered bogus OOXML orphan-part errors on ODF are gone; a corrupt
  odt (no mimetype) refuses ODF-E-027; the docx path is unchanged. New
  `crates/cli/tests/validate_odf.rs` (4 tests) + 1 unit test; the e2e odt leg cross-checks
  `stichos validate`.
- **ODF create phantom-cell fix + ods/odp e2e edit legs (T2, audit §11.4 #3):** csv→ods
  create no longer emits `number-columns-repeated="1024"` — the 1024 phantom pseudo-cells
  made inspect emit unusable ids and by-id edits refuse ODF-E-021. The first emitted cell
  id is now the real `cell:0,0`; create→inspect→set_cell_value→reload works end-to-end for
  ods, and the odp `replace_text` leg joined the e2e suite (full create→load→edit→reload
  cycles per format).
- **docx read remainder (T4, audit §9.5 B1):** paragraph-level `w:sectPr` breaks now split
  into per-section IR (the break para closes the section it terminates; single-section docs
  stay byte-identical, no schema bump); `columns.space_between` reads `@w:space` — it was
  always the 1-col/240-twip default because `parse_columns` scanned w:cols' children for a
  nested `w:cols` that never exists (probe: 36.0 = 720 twips/20, was 12.0).
- **docx write remainder (T8, audit §10.5 C1/C4):** `set_list_props`/`set_style_ext` now
  create `w:pPr` at the schema position (FIRST child of `w:p`) with schema-ordered pPr/rPr
  children; `shading_pattern` is validated against the full 38-value ECMA ST_Shd
  enumeration (invalid refuses OOX-E-089, reused — the MS-DOC Ipat names like
  darkHorizontal are NOT valid ST_Shd; whitelist verified against wml.xsd);
  `docx_split_cell` splits vMerge cells (maximal consecutive run by GRID column, origin
  keeps content; unmerged+unspanned still refuses OOX-E-088).
- **pptx read remainder (T5/T6/T10, audit §9.5 B2/B4 + §10.5 C3 read-side):** chart strRef
  titles (cache text + new `title_ref` raw link), multi-level categories, deck-level
  `orphan_charts[]` (unparseable orphan = hard refusal), embedded-workbook parse
  (`ppt/embeddings/*.xlsx` → sheets + referenced cells; unparseable wb = soft OOX-W-201,
  chart never refused); placeholder `type` for typed `<p:ph>` (honest omission for
  typeless — never python-pptx's library defaults); `<a:br>` → `line_break` runs;
  deck-level `masters[]` surface block; run hyperlinks (`<a:hlinkClick>` — external URL
  verbatim, internal jump → package part URI, unresolvable rid honest-null). Additive IR
  only; no schema bump.
- **pptx write remainder (T9, audit §10.5 C5):** `PptxSetParagraphProps` gains
  `bullet_char`/`bullet_none` (schema choice-group semantics; conflict refuses OOX-E-096)
  and `table_row`/`table_col` table-cell paragraph addressing (half-address refuses);
  bare tables without `<p:xfrm>` refuse col_widths/row_heights with OOX-E-095 —
  python-pptx 1.0.2 itself raises InvalidXmlError on the missing required child (the
  "tolerates missing xfrm" premise was disproven; no xfrm fabricated; styleId/firstRow/
  bandRow still work).
- **Chart-type refusal audit (T11, audit §10.5 C7a/b — docs-only, grounded record §13):**
  the accepted-32 / refused-41 `XL_CHART_TYPE` split is parity-consistent in both
  directions against python-pptx 1.0.2 creatability (accepted = 29 creatable ∪ the 3
  documented area3D read-only exceptions; under-delivery ∅; every refusal sole code
  OOX-E-098). No code/test/capability change; the looser read-based admission criterion
  stays open.
- **Doc-sync (the tranche's closing task):** audit §14 record; `docs/contracts/C7.md`
  version drift reconciled (header Version 1.7.0 → **1.9.0** = max per-tool
  `schema_version` per the contract's own Versioning convention; Status/matrix/Frozen
  completed with the post-M6 revisions v1.7.0 W7 / v1.8.0 W8 / v1.9.0 Wave B + the rows
  the matrix had missed); this changelog; `AGENTS.md`; `docs/lib-parity-plan.md` §18;
  `docs/support-matrix.md` gate-verified, not hand-edited (normal `parity_gate.sh` run
  9/9, matrix projection 87↔87).

### Re-verification + honesty/parity waves E–H (2026-12-26…29)

The 2026-12-26/27 re-verification vs python-docx 1.2.0 / openpyxl 3.1.5 / python-pptx 1.0.2
verdict: **blocker-level alignment achieved — zero blockers remain**, but a new cross-cutting
honesty class (H1–H6) was found. Waves E–H closed that class and the remaining read/edit/
creation parity gaps. Grounded record: `docs/reverify-workplan-2026-12-27.md` + the reverify
reports `docs/alignment-audits/04-reverify-docx-2026-12-26.md`,
`05-reverify-xlsx-2026-12-27.md`, `06-reverify-pptx-2026-12-27.md`. Everything below rides in
the untagged 0.3.0 batch (`v0.2.2` is the last published tag; commit/tag/publish is owner-only,
OD5).

- **Wave E — honesty hardening (E1–E4, 2026-12-27):** strict op-payload validation — new
  `gp_core::patch_payload` module with an 81-variant `OP_PAYLOAD_WHITELIST` + drift guard;
  unknown top-level keys refuse **GP-E-012** at the apply + script parse sites (closes H1);
  MCP `apply_patch` accepts both string and object ops encodings, junk hard-errors, nothing is
  silently dropped (schema 1.6.0 → 1.6.1; `dry_run` spec text corrected to "default true" per
  D27 — closes H2 + H6); `apply`/`edit` refusals exit 1 in both plain and JSON modes (closes
  H3); truthful dry-run previews — real `changed_parts`, would-refuse ops refuse in preview,
  `byte_diffs` suppressed on refusals, `script` `operations_used` is the real queued count
  (closes H4 + H5).
- **Wave F — read-surface completions (F1–F4, 2026-12-27):** docx comment author/text via
  `surface.docx.comments[]` under `--detail full` (closes D2); xlsx cell `data_type`/
  `typed_value` (openpyxl-parity serial-bool/datetime mapping) + autofilter-criteria read
  surface; xlsx charts/images Read capability rows + reader surfaces (matrix 87 → **89**) and
  honest-absent `None` rows for pivots/external_links (→ **91**); pptx bullets, table-cell
  hyperlinks, rotation, picture crop, placeholder inherited geometry (`picture_crop`
  Write → ReadWrite).
- **Wave G — edit/creation parity remainders (G1–G6 + G8, 2026-12-28):** xlsx rich-inlineStr
  `set_cell_value` rewrites the whole `<is>`; pptx `replace_text` id resolution (both id
  systems) + **OOX-E-100** non-text-carrier corruption guard (also fixed a latent pptx
  write-loss and a docx carrier hazard); pptx create emits `notesSlide` parts and `--template`
  carries `tableStyles.xml` (ENG-E-034 refusals); xlsx `set_auto_filter` customFilters/top10
  (OOX-E-099 refusals); `docx_add_table{style}` + `docx_set_table_cell{runs}` (**OOX-E-101**
  on empty) + `replace_text` old-value validation (**GP-E-013**) + central span_mut carrier
  guard; docx run-props strike/highlight/vertAlign/smallCaps (4/27 → 9/27; **OOX-E-102**) +
  rich-run rPr ordering fixes; G8 scoped element-delete — generic `PatchOp::Delete`
  reclassified (DeletePart → MacroPartWrite), docx paragraph/table delete lands with
  python-docx read-back, DeletePart + TrackDelete stay policy-denied, new capability row
  `element_delete` (matrix 91 → **92**), the pptx generic-delete route refuses OOX-E-080.
  G5b (2026-12-30): the `docx_add_table{style}` / table-target `assign_style` value
  resolves against `word/styles.xml` at write time — the python-docx NAME form
  (`"Table Grid"`) writes the matching style's styleId, an unknown style refuses
  (**OOX-E-103**); pyoracle 322 → 323.
  A2 (2026-12-30): same-batch pptx slide targeting is sequential — the executor
  re-derives the ordinal→part mapping after each slide-structurally-relevant mutation
  (duplicate/delete/move/add), so `duplicate_slide` + `move` in ONE batch moves the
  intended slide instead of silently mis-targeting via the stale part map (carried
  G12 / reverify N5); residual snapshot paths surface honestly (**OOX-W-401** fallback
  warning; **OOX-E-104** ghost-target and **OOX-E-105** batch-created-slide-target
  refusals, all-or-nothing); `pptx_w5_slide_lifecycle` 31 → 38.
  B1 (2026-12-30): docx run-prop write coverage completed 9/27 → **27/27** — the remaining
  18 python-docx `Font` data props ride `set_run_props`: 16 tri-state boolean switches
  (`caps`/`double_strike`/`shadow`/`outline`/`emboss`/`imprint`/`vanish`/`web_hidden`/
  `complex_script`/`cs_bold`/`cs_italic`/`math`/`no_proof`/`rtl`/`snap_to_grid`/
  `spec_vanish` — `Some(true)` writes the bare element, `Some(false)` writes `w:val="0"`,
  python-docx `_set_bool_prop` parity; the G6 set-only bools keep their documented
  contract) plus `underline` (the python-docx `WD_UNDERLINE` vocabulary) and `color`
  (RRGGBB, uppercased to the `RGBColor` wire form), both pre-validated with
  **OOX-E-102** refusals; every insert lands at the shared CT_RPr order table and the
  ODF executor refuses the unrouted fields (**ODF-E-022**).
  B-smalls (2026-12-31, workplan 2026-12-30): B2 — `docx_set_cell_props` routes every
  tcPr child through the shared `tcpr_set_child` slot router (`CT_TCPR_CHILD_ORDER`),
  so a multi-prop write lands in ECMA CT_TcPrBase order (tcW < shd < tcMar < vAlign)
  instead of append order. B3 — docx footnote READ: the reader parses
  `word/footnotes.xml` (IR `Footnote` gains `note_type`/`reference_id`) and
  `inspect --detail full` carries `surface.docx.footnotes[]` (complete, unpaginated;
  `type` defaults to `"footnote"`; python-docx 1.2.0 has no footnotes API — the
  fixture XML is the oracle). B4 — `docx_add_comment` gains a validated ISO-8601
  `date` field (invalid → **OOX-E-089**; the deterministic 2026-01-01 default is now
  documented) and `revisions accept/reject` stderr names the sidecar ("output written
  to … (input file untouched)"). B7 — `docx_set_para_props` gains set-valued
  `tab_stops` (points ×20 → twips, ECMA ST_TabJc-validated, omitted → `left`,
  **OOX-E-089** refusals) and a literal `'\t'` in run text writes a `<w:tab/>` element
  (python-docx `ParagraphFormat.tab_stops` / `Run.add_tab` parity, round-trip stable).
  B-final (2026-12-31, workplan 2026-12-30): B5 — new `docx_set_table_props` op
  (python-docx `Table.alignment`/`autofit`/`table_direction` parity) writes
  `w:jc`/`w:tblLayout`/`w:bidiVisual` at their ECMA CT_TblPr slots upsert-in-place,
  with the exact python-docx wire forms (CENTER→`w:val="center"`; autofit
  False→`w:type="fixed"`; RTL→the bare `<w:bidiVisual/>`, LTR→`w:val="0"`);
  values outside the WD vocabularies refuse **OOX-E-089**. B6 — new
  `docx_add_nested_table` op (the `_Cell.add_table` surface) appends a real
  `w:tbl` inside the target `w:tc` plus the python-docx trailing paragraph
  (`</w:tbl><w:p/></w:tc>`), the outer grid untouched; ALL table ops now resolve
  whole-tree (`find_table_target_mut` pre-order, reader ids and `table:N` alike)
  so nested tables are editable by ordinal AND reader id; one nesting level is the
  supported class (deeper refuses **OOX-E-106**), and `inspect --ids` now covers
  cell contents (nested tables + in-cell paragraphs discoverable; the committed
  docx goldens carry no tables — counts untouched). B8 — `docx_add_comment` gains
  a `runs` payload mirroring `docx_set_table_cell{runs}` (non-empty replaces
  `text`, one `w:r` per run in ECMA CT_RPr order; empty refuses **OOX-E-101**;
  python-docx exposes `Comment.text` only — the comments-part XML is the
  formatting ground truth).
  **G7 NOT implemented — honest-absent per owner decision OD6** (niche APIs, corruption risk,
  honesty doctrine).
- **Wave H — doc-sync (2026-12-29, docs-only):** support-matrix Test Counts refresh, §14.5
  multi-section retraction, G12 citation fix, superseded-row reader-flags on the 2026-12-13
  audit files, §14.4 #8 GP-W-317 closable note, this entry + `AGENTS.md`.
- Test trajectory (measured 2026-12-29): workspace lib 2 986 → **3 005** (E) → **3 012** (F)
  → **3 051** (G), all-targets **3 736** / 0 / 3; pyoracle 277 → 280 → 295 → **322**;
  cli all-targets 212 → **251**; adapters-ooxml all-targets 957 → **1 011**; adapters-odf
  513 → **514**; gp-core all-targets 754 → **775**; mcp 93 → **94**; capability matrix
  87 → **92** rows (`tools/parity_gate.sh` green 9/9 at Wave G close); goldens 12/12.

## [0.2.2] — 2026-10-18

- Add per-crate `README.md` for all 8 published crates (what it does, install, usage example,
  when to use, limitations, related crates); each crate now ships its own README on crates.io
  instead of the workspace root README.
- Documentation only — no code or API changes.

### Package managers
- winget: `winget install --id OleReinartz.stichos -e` (Windows x64 portable;
  [winget-pkgs#454769](https://github.com/microsoft/winget-pkgs/pull/454769))
- Release: https://github.com/reinartz/stichos/releases/tag/v0.2.2


## [0.2.1] — 2026-10-17

- Version bump: 0.2.0 → 0.2.1
- Generated: 2026-10-17T21:08:11+0200



All notable changes to stichos. The format follows
[keep-a-changelog](https://keepachangelog.com/); the workspace uses one unified version for all
crates and the `stichos` binary. Tool-surface (C7) versioning is additive-only within a minor;
breaking changes require a minor bump per `docs/contracts/C7.md`.

## [0.2.0] — 2026-10-17 (first public release; M4 + M5 + M6, tags `m4`, `m5`, `m6`)

First public release (P7-9 launch): publishes to crates.io, GitHub Release, and package-manager
manifests per `docs/release-playbook.md`. This section covers everything shipped since the
(unpublished) `0.1.0` milestone packaging of M1–M3.

**2026-10-01 completion audit:** measured dirty-tree state recorded in the local-only
remaining-work doc (rev 6) — working tree carried uncommitted proposed Track-H code (60 porcelain
entries); the 2026-09-29 clean-HEAD `76a98cb` figures above remain the baseline.
**Track H (generic Office handling):** proposed
2026-09-29; H0 adoption declined by owner 2026-10-01 — code moved to branch `track-h-proposed`
by Phase U (2026-10-01), closeout H9 not performed; `main` returned to clean state.
**Doc sweep (Track G G3) complete:** `AGENTS.md`, `CODEBASE.md`, `README.md`,
`project_concept.md` headers synced to the Phase U clean-HEAD state (verb/tool counts, Track H
status).

### Added
- **Track D (CI green):** CI gates green — `phase6_gate.sh --ci` 93/93 at `bd29637` (92/93 at 2026-09-29 HEAD: `m6` tag lag, E4), `phase3/4_gate.sh --ci` 26/26, `phase5_gate.sh --ci` 50/52 (2 stale-gate fails, E1). Includes: corpus PDF renames (D3.2), `gen build` PDF integration (D3.3), `gen build` blob bootstrap in CI (D3.4), workflow YAML fixes (D4), gate known-failures tolerance (D5), clippy/fmt fixes across all crates (D1/D2).
- **Creation store handback (C7 v1.2.1):** `create_document` returns `store_root` in response
  (path to content store containing the blob) so CLI/MCP consumers can fetch the document blob
  by ID after creation. null for dry_run. (Track C / C-F.2)
- **Create dry-run (C7 v1.2.1):** `create_document` honours `dry_run` — no content store write,
  returns base64-encoded preview bytes and `"dry_run": true`. CLI `--dry-run` now outputs preview
  to stdout. (Track C / C-F.1)
- **Human loop (M4):** `revisions` verb + `list_revisions`, `accept_revisions`,
  `reject_revisions`, `add_comment` tools (C7 v1.3.0); ODF revision read/write (C11);
  `review` session + raster-over-masters overlay (D22); `open` platform handoff;
  COM worker design + compile-only skeleton (`ms-office` feature flag).
- **COM implementation (M6):** COM-2..6 engine implementation on the Windows host
  (Word/Excel/PPT workers, `CompareDocuments`, logon-agent design); MS-Office COM
  engine compiles cross-platform behind the `ms-office` feature gate with cfg stubs.
  MSI packaging (`engines/src/msi.rs`) + session scheduler (`engines/src/scheduler.rs`).
- **Context budget (M6, C14/D27 — C7 additive v1.6):** summary-first `inspect_document`
  (`detail=summary` default), URL-first images (`output=urls` default; temp files, 1 h TTL +
  startup sweep, `expiresAt`), caps `max_elements=100` / `max_pages=3–5` / `max_ops=20` /
  `max_entries=10`, `dry_run=true` default on `apply_patch`/`edit_*` (CLI `--apply` opts out;
  `--dry-run` kept as deprecated no-op); `__budget` envelope types in `gp-core` (`envelope.rs`,
  `tempfiles.rs`). 10 Wave-C tools bumped to `schema_version` 1.6.0. **Closeout complete:**
  `__budget`+`rendered_by` stamped on 100 % of CLI verb + MCP serve-boundary responses (T-B),
  C7 v1.6 spec-test freeze + C7.md/C14.md frozen (T-A), gate hardened (T-C) — Track A′ complete.
- **Formula evaluation (M6, C15/ADR-0011):** own evaluator for the xlsx subset (12 functions:
  SUM, AVERAGE/AVG, COUNT, MIN, MAX, AND, OR, NOT, IF, CONCATENATE, IFERROR), cached-value
  semantics, GP-F-001..004/010/020 refuse codes, parity lint (LIN-B-010) for stale caches;
  ODS `of:=` formulas translated into the same evaluator.
- **ODS/ODP revisions (M6):** accept/reject lossless on corpus subset (draft-clause format,
  `text:delete` reader).
- **Word-interop verification (M6):** 12 integration tests against Word 16.0 (M365) on the
  Windows host (`cargo test --test word_interop`); divergence-as-golden pattern.
- **Feature-completeness gap-fill (M6 Wave I, owner calls C10–C13):** `inspect`/`diff` accept
  xlsx/pptx/ods/odp; `apply`/`edit` executor wired (no silent no-op); `sign_document` tool
  dispatched; `region` renders real master pixels via `MasterCache` (honest provenance); review
  page route serves real PNGs (no 501); `annotate_pages marked` renamed honestly to
  `marked_mirror` with a diagnostic; `update --fixture-path` / `STICHOS_FIXTURE_PATH`.
- **PDF-native loop (M5):** `annots` verb + `list_annotations`, `resolve_annotations` tools
  (C7 v1.4.0); C12 annotation-review model (Highlight/Text/FreeText/Stamp, page+rect+quote
  anchors, resolve states, GP-A0xx refusals); incremental annotation write-back (append-only,
  journaled, `dry_run`); `review` sessions over PDF (`mode: "pdf-annot"`); opt-in vendored
  pdf.js 3.11.174 text layer (`--text-layer`, D24, ADR-0009) with selection→quote anchoring.
- **Trust (M5):** `sign` verb + `sign_document` tool (C7 v1.5.0); C13 signature-integrity model
  (GP-S001..016); refuse-by-default mutation of signed documents with explicit policy pass;
  PAdES-B-B sign-later over the incremental writer (pure-Rust crypto, D25, ADR-0010);
  PDF/A revalidation wired into mutation QA + `doctor` row (honest-absent preserved).
- **CMS verification (B0.4):** `verify_signature()` — full PKCS#7 SignedData parser,
  signedAttrs digest verification, byte-range coverage check, X.509 cert self-signed
  validation; `stichos verify <path>` CLI verb; `stichos sign --verify` post-write
  verification; ECDSA `ETSI.CAdES.detached` / RSA `adbe.pkcs7.detached` subfilter mapping.
- **OpenSSL CI tests (B0.5):** `openssl cms`-based verification tests (feature-gated
  `openssl-ci`); tamper-detection fuzz fixtures in `adapters-ooxfuzz` (byterange tamper,
  hex content tamper); 19/19 gp-core signature tests green.
- **Sign wire:** `signature_value` + `signature_length` JSON fields replace `byte_range`
  (additive wire change per C7); no schema break.
- **Hygiene (M5):** `SECURITY.md`, `CODE_OF_CONDUCT.md`, SPDX headers, dual-license audit (D26:
  launch stays owner-timed, prep only).

### Changed
- **Create dry-run (C7 v1.2.1):** `dry_run=true` now returns `"dry_run": true` in the response
  and includes base64-encoded preview bytes under `"preview_bytes"`. Previously the field was
  always `"dry_run": false`.

### Fixed
- **Track D clippy/fmt (D1/D2):** `cargo clippy --workspace --all-targets -- -D warnings` now exits 0. Fixed 46 all-targets errors across `adapters-ooxfuzz` (19), `adapters-ooxml` (9+1), `adapters-pdf` (4), `gp-core` (2), `lint` (7), `engines` (3), `stichos` bin (1). `cargo fmt --all --check` clean.
- **Track D corpus (D3.2):** 12 PDF fixtures renamed (`comment-annot-pdf-*` → `pdf-annot-*` etc.) to satisfy schema id↔category rule. Schema `fixture.schema.json` relaxed to allow `source: generated` PDFs. BUDGET +15 keys synced. 6 revision manifests regenerated with correct features.
- **Track D CI blob bootstrap (D3.4):** `gen build` added to phase3/4/5/6 gate `--ci` paths — clean checkout CI shows only 13 known fails (down from 48).
- **Track D workflow YAML (D4):** `phase5-gate.yml` YAML parse error fixed (quoted colon-containing step names). `pr.yml` job-level `hashFiles()` expressions removed (actionlint clean). Toolchain bumps: checkout@v4→@v7, cache@v4→@v6. Docker-profile build context + base image aligned.
- **Track D gate hardening (D5):** Phase3 gate uses `--lib` + known-failures tolerance (13 pre-existing). Phase5 gate uses `--lib` + known-failures tolerance for gp-core date-hardcoded tests + Marvin advisory accepted in deny. PDF-annot fixture names updated. `gen build` bootstrap in all gates.
- **Dead dependency cleanup (B0.6):** Removed unused `pkcs7 = "0.4"` from `gp-core/Cargo.toml`
  (deprecated crate, never imported). Zero new dependencies vs D25/ADR-0010.
- Post-acceptance correction (2026-09-20): `tools/check-deps.sh`
  fails at the `m5` tree on the `mcp -> adapters-pdf` edge (P5-09 text-layer route); repaired by
  dependency inversion in Phase 6 Wave 0 (`gp-core::traits::PdfTextSource`) — `check-deps.sh`
  exits 0 at the `m6` tree. No schema change.
- `adapters-pdf` `parser.rs:498` subtract-overflow panic on LibreOffice-produced PDFs (P6-32):
  `saturating_sub` fix, empty/short-data guards, regression fixtures, fuzz seed.
- Doc-rot sweep (P6-34): stale ms-office / "deferred to Phase 5" / "compile-only skeleton"
  references removed from `CODEBASE.md`, `CHANGELOG.md`, `AGENTS.md`, `support-matrix.md`,
  `engines/Cargo.toml`, `formula/mod.rs`.
- Pre-launch fix sweep (2026-10-17): isolated MCP review-test temp files so parallel runs do not
  collide; phase gates no longer abort on a failed check under `set -e`; stray `page-1.png` render
  artifacts removed; stale status claims refreshed and links to excluded docs dropped (KI-05);
  publish/doctor docs section added.

### Dependencies
- Workspace version bumped 0.1.0 → 0.2.0 for the first public release; workspace-internal
  dependency pins (path + version) bumped in lockstep and `Cargo.lock` regenerated.

## [0.1.0] — 2026-09-16

First packaged release (milestones M1–M3 shipped; tags `m1-closeout`, `m2`, `m3`).

### Added
- **Read (M1):** `inspect`, `region`, `render`, `diff`, `doctor`, `serve`, `schema` CLI verbs and
  MCP tools `inspect_document`, `render_document`, `inspect_region`, `diff_documents`, `doctor`,
  `serve` — structure + coordinates + fidelity budget + rendered pages with provenance (INV-2).
- **Surgical edit (M2):** `apply`, `edit`, `annotate`, `revert`, `journal`, `perf` verbs and
  `apply_patch`, `edit_text`, `edit_cell`, `edit_structure`, `annotate_pages`, `revert_document`,
  `journal`, `perf` tools; byte-surgical OOXML patching (INV-1), undo journal (INV-3), dry-run
  diffs, tracked revisions by default (D7). *(claim corrected 2026-12-20, alignment-audit
  A9: the default path is a committed direct edit; tracked revisions are opt-in via the
  revisions verbs / create-as-revisions — see `docs/alignment-audit-2026-12-13.md` §8.2)*.
- **Creation (M3):** `create` verb + `create_document` tool across four paths — pandoc
  (`md/html → docx/odt`), Chromium (`html → pdf`), Typst (`typ → pdf`), and the native OOXML
  writer (IR → `docx`/`xlsx`/`pptx`, template-preserving); create-as-revisions (`w:ins`/`w:del`).
- **Write-path completion (M3):** ODF surgical writer + patch primitives + census/RelaxNG gate;
  PDF incremental append-only writer with annot/form/metadata mutations (signed inputs refused).
- **Sandbox (M3):** `script` verb + tool — sandboxed Rhai escape hatch (ADR-0005, D17).
- **Distribution (M3):** `update` verb + `check_update` tool with verify-before-swap and rollback
  (ADR-0006); release automation (`tools/version_bump.sh`, `.github/workflows/release.yml` ×6
  targets, winget/Homebrew manifest drafts); OCI profile image (`docker/profile/`).

## 0.0.x — pre-release development (2026-09-07 … 2026-09-16)

Phase 0 fidelity harness + 151-fixture corpus, Phase 1 read ship, Phase 2 surgical edit, Phase 3
creation + ODF/PDF write completion. (The transient `0.1.1`/`0.1.0` bump entries previously
listed here were artifacts of a `tools/version_bump.sh` dry-run test, not releases.)
