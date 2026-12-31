# stichos — Support Matrix

> **Note:** This document tracks engine support, distro compatibility, deprecation notices,
> and the evolving tool surface. It is a living reference — update it when tools/engines
> are added or retired.

## Engines (N/N-1 support)

| Engine | Supported versions | Notes |
|--------|-------------------|-------|
| LibreOffice | 24.2+ (current 26.2.6) | Headless mode; 26.2 confirmed on this host |
| Pandoc | 2.0+ (current 3.7.0) | Text extraction + creation; 3.7 confirmed |
| Chromium | Any (headless) | `--headless=new --print-to-pdf`; version probed |
| Typst | — | Not installed on this host; honest-absent path shipped |

## Distro Grid

| Distribution | Rust 1.85+ | LibreOffice | Pandoc | Chromium |
|-------------|-----------|-------------|--------|----------|
| Ubuntu 22.04 | ✓ | ✓ (PPA) | ✓ (APT) | ✓ (APT) |
| Ubuntu 24.04 | ✓ | ✓ (APT) | ✓ (APT) | ✓ (APT) |
| Fedora 39+ | ✓ | ✓ (DNF) | ✓ (DNF) | ✓ (DNF) |
| Debian 12+ | ✓ | ✓ (APT) | ✓ (APT) | ✓ (APT) |
| Alpine 3.19+ | ✓ | ✓ (APKG) | limited | limited |

## Deprecation Notices

- **M1 tool surface (v1.0.0):** Frozen. No removals planned; additive changes only.
- **Typst engine:** Marked as honest-absent (not installed); future implementation may depend on D15.
- **MS-Office COM engine:** Implementation (COM-2..6) landed on the Windows host in Phase 6;
  `ms-office` feature flag gates the crate for non-Windows compile. The COM worker runs
  interactively on Windows (D10 logon-agent model) with LibreOffice as the honest-absent
  fallback on other platforms (D9).
- **pdf.js:** Vendored 3.11.174 under `assets/vendor/pdfjs/` (text layer only, opt-in per session,
  D24); raster overlay remains the default medium.

## Capability matrix (product truth — 92 rows, measured 2026-12-29; G8 (OD7) added the docx `element_delete` Write row — the element-scoped `delete` op retiring the D1 blanket C10 refusal — since the F3a/F3b sync of 2026-12-27)

Generated from `gp_core::capability::CAPABILITIES` (`crates/gp-core/src/capability.rs`) — a
projection of the guarded constant, **never hand-edited**.  Every claimed direction is
enforced in both directions by the three capability guards
(`crates/adapters-ooxml/tests/capability_guard.rs`,
`crates/adapters-odf/tests/capability_guard.rs`,
`crates/adapters-pdf/tests/capability_guard.rs`), and per-op acceptance coverage by
`ooxml_op_coverage` (adapters-ooxml `real_corpus_apply.rs`) + `odf_op_coverage`
(adapters-odf `real_corpus_apply.rs`).  If this table ever drifts from the constant, the
guards fail first; regenerate the table from `CAPABILITIES` to resync.

Legend: `ReadWrite` = read + write both guarded · `Read` = read-only · `Write` =
write-only · `None` = honest-absent (no route/surface; refusals carry registry codes).
Per-row rationale lives in the `capability.rs` comments (notable: pptx `theme`/`slide_size`
are read-only — B5 corrected their stale rationale that the reader discards these features:
the reader surfaces theme fonts/accent colors and sldSz values as IR nodes and in
`surface.pptx`; pptx `charts` is ReadWrite since C7a and completed by C7b — B4 reads chart
DATA (C7b adds per-series xVal/bubbleSize for the scatter/bubble families; the B4 read
completion adds strRef title links, multi-level categories, orphan chart parts, and
READ-side parsing of the embedded worksheet workbook — presence + sheet names + the cells
the `c:f` references point at) and `pptx_add_chart` creates cache-only charts (no embedded
workbook on the write side) across the full
python-pptx-creatable XL_CHART_TYPE matrix (32 types: area/bar/line/pie/doughnut/radar/
scatter/bubble/area3D; the 41 surface/stock/3D/cone/cylinder/pyramid/of-pie types python-pptx
cannot create refuse OOX-E-098) with legend/axis-title/series-color formatting, with slide/shape
deletes cascading the chart part and its private workbook; pptx `picture_crop` is ReadWrite
since Wave F4 (audit §14.5) — the reader parses `<a:srcRect l t r b>` back into
`SlideElement.crop_*` (fractions, ÷ 100 000; a written crop reads back as the written
fraction) and inspect emits the keys; the same wave reads shape rotation, bullet fields,
table-cell hyperlinks (`PptxTable.cell_paragraphs`), and placeholder inherited geometry
(`geometry_source` provenance); xlsx `pivots`/
`external_links` are honest-absent None rows (F3b/gap X2) — the pivotCache/
externalLink parts ride through edits byte-identically (preservation-only);
no read surface parses them and no write route touches them; docx `comments` is
ReadWrite since A4/B5 — add + reply write routes, plus the F1/D2 read
completion: the `--detail full` `surface.docx.comments[]` block carries
author + text per comment (+ `date`/`initials` when the package carries them),
on top of the `comment:<id>` feature-node reads with author; docx
`element_delete` is the G8 (OD7) element-scoped `delete` op — body
paragraphs/tables/runs delete parent-side (DeletePart stays denied for
package-level part removal; TrackDelete keeps that classification), beyond
parity since python-docx has no native delete either; ods `merges` is write-only — the LO-native
merge encoding has no read-side alignment yet; odt `comments` is read-only via
PatchOp routes — the comment-add journey is the CLI/MCP `edit --kind comment` /
`add_comment` side path (Wave A4: it persists a `<stem>.edited.odt` sidecar
with an `office:annotation` in `content.xml`), not a PatchOp route; pdf `encryption` is surfaced but never acted on —
no decryption exists; `raw_xml` is the W8 escape hatch, OOXML-scoped, ODF refuses ODF-E-020;
`core_properties` is ReadWrite for all six formats since C2 (+ C2-ODF) — the OOXML readers parse
`docProps/core.xml` (`Spreadsheet.properties`/`Document.properties`/`Presentation.core_props`;
inspect `surface.<fmt>.core_properties`) and `set_core_props` merge-edits the part
(`dcterms:modified` refreshes on write; no-fields / invalid-W3CDTF / missing-part refuse
OOX-E-090).  The ODF readers parse `meta.xml` (terms nested in `<office:meta>`; missing part
→ properties None) and `set_core_props` merge-edits — or creates with manifest wiring —
`meta.xml` (`dc:date` refresh mirrors the OOXML route; operands with no ODF equivalent —
`category`/`revision`/`last_modified_by` — plus empty ops and invalid W3CDTF refuse
ODF-E-022).

| Format | Feature | State |
|--------|---------|-------|
| DOCX | `styles` | ReadWrite |
| DOCX | `hyperlinks` | ReadWrite |
| DOCX | `drawings_media` | ReadWrite |
| DOCX | `complex_fields` | Read |
| DOCX | `images` | ReadWrite |
| DOCX | `paragraphs` | Write |
| DOCX | `tables` | Write |
| DOCX | `element_delete` | Write |
| DOCX | `sections` | Write |
| DOCX | `lists` | Write |
| DOCX | `breaks` | Write |
| DOCX | `headers_footers` | Write |
| DOCX | `footnotes_endnotes` | Write |
| DOCX | `comments` | ReadWrite |
| DOCX | `cell_props` | Write |
| DOCX | `style_ext` | Write |
| DOCX | `raw_xml` | Write |
| DOCX | `core_properties` | ReadWrite |
| XLSX | `cell_styles` | Write |
| XLSX | `freeze_panes` | ReadWrite |
| XLSX | `autofilter` | ReadWrite |
| XLSX | `defined_names` | ReadWrite |
| XLSX | `conditional_formatting` | ReadWrite |
| XLSX | `data_validation` | ReadWrite |
| XLSX | `tables` | ReadWrite |
| XLSX | `protection` | ReadWrite |
| XLSX | `page_setup` | ReadWrite |
| XLSX | `hyperlinks` | ReadWrite |
| XLSX | `number_formats` | Write |
| XLSX | `sheets` | ReadWrite |
| XLSX | `merges` | ReadWrite |
| XLSX | `formulas` | ReadWrite |
| XLSX | `cell_comments` | ReadWrite |
| XLSX | `rich_text` | ReadWrite |
| XLSX | `row_col_shift` | Write |
| XLSX | `row_col_dims` | Write |
| XLSX | `sort` | Write |
| XLSX | `workbook_protection` | Write |
| XLSX | `raw_xml` | Write |
| XLSX | `core_properties` | ReadWrite |
| XLSX | `charts` | Read |
| XLSX | `images` | Read |
| XLSX | `pivots` | None |
| XLSX | `external_links` | None |
| PPTX | `shape_tree` | ReadWrite |
| PPTX | `placeholders` | ReadWrite |
| PPTX | `table_cells` | ReadWrite |
| PPTX | `theme` | Read |
| PPTX | `notes` | ReadWrite |
| PPTX | `slide_size` | Read |
| PPTX | `charts` | ReadWrite |
| PPTX | `slide_ops` | Write |
| PPTX | `shape_ops` | Write |
| PPTX | `tables` | Write |
| PPTX | `rich_text` | Write |
| PPTX | `picture_crop` | ReadWrite |
| PPTX | `hyperlinks` | ReadWrite |
| PPTX | `raw_xml` | Write |
| PPTX | `core_properties` | ReadWrite |
| ODT | `paragraphs` | ReadWrite |
| ODT | `styles` | ReadWrite |
| ODT | `tables` | ReadWrite |
| ODT | `rich_text` | ReadWrite |
| ODT | `comments` | Read |
| ODT | `core_properties` | ReadWrite |
| ODT | `raw_xml` | None |
| ODS | `sheets` | ReadWrite |
| ODS | `cell_values` | ReadWrite |
| ODS | `merges` | Write |
| ODS | `formulas` | ReadWrite |
| ODS | `cell_comments` | ReadWrite |
| ODS | `core_properties` | ReadWrite |
| ODS | `row_col_shift` | None |
| ODS | `sort` | None |
| ODS | `conditional_formatting` | None |
| ODS | `data_validation` | None |
| ODS | `raw_xml` | None |
| ODP | `slides` | Read |
| ODP | `shape_ops` | Write |
| ODP | `text` | Write |
| ODP | `core_properties` | ReadWrite |
| ODP | `slide_ops` | None |
| ODP | `raw_xml` | None |
| PDF | `text` | Read |
| PDF | `annotations` | Read |
| PDF | `outlines` | Read |
| PDF | `form_fields` | ReadWrite |
| PDF | `redaction` | Write |
| PDF | `encryption` | None |
| CROSS | `capability_matrix` | Read |
| CROSS | `inspect_flags` | Read |
| CROSS | `csv_export` | Read |

## Current surface (re-measured 2026-12-20 — 27 tools / 25 verbs / schema 1.9.0 all verified unchanged)

- **XLSX cell addressing (A11 / OD3-B, resolved 2026-12-13): both schemes accepted.**
  Cell-addressed xlsx write ops resolve the incoming address with **native ref FIRST,
  then id-index resolution**: the canonical A1 sugar (`"A1"`) matches the cell's `r`
  attribute directly, and an inspect-emitted content-hash id (`id-…`) resolves through a
  mirrored reader-id index (built by running the workbook through the regular reader +
  `ir_convert` — the W6 ODF `build_index`/`alias_ir_tagged_ids` precedent, with the
  xlsx-correct id derivation). A genuinely unknown id refuses honestly (`OOX-E-081`);
  cross-sheet `"Sheet1!A1"` sugar is out of scope. Routes that resolve ids:
  `set_cell_value`, `set_cell_rich`, `set_cell_style`, `set_cell_comment`,
  `write_formula`, `set_cell_hyperlink`, `set_data_validation` (single-cell), and
  `merge_cells`/`unmerge_cells`/`sort_range` for SINGLE-CELL ranges only — multi-cell
  ranges stay ref-only. The op-schema is unchanged (additive-only): the ElementId
  string just resolves more ways.
- **27 MCP tools** (`crates/mcp/src/spec.rs` asserts `TOOLS.len() == 27`); highest tool
  `schema_version` **1.9.0** (`inspect_document`, B1/OD2-C content surface; additive-only
  since v1.0.0)
- **25 CLI verbs** (`enum Command` in `crates/cli/src/main.rs`): inspect, region, render,
  diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script,
  update, revisions, annots, form, review, open, sign, validate, verify, finish
- Version **0.3.0** (bumped in-tree 2026-12-13; tag/publish pending owner action per
  `docs/release-playbook.md`); the lib-parity track (W1–W10) has landed — the release
  gate is `tools/parity_gate.sh` (W10, `docs/lib-parity-plan.md` §4; green 9/9 on
  2026-12-13)

## Phase-5 Surface (historical)

- **23 MCP tools** (measured 2026-09-23: `mcp/spec.rs` asserts `TOOLS.len() == 23`): Added
  `list_annotations`, `resolve_annotations`, `sign_document`
- **21 CLI verbs** (measured from `enum Command` in `cli/src/main.rs`): Added `annots`, `sign`
  (21 total: inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert,
  journal, perf, create, script, update, revisions, annots, review, open, sign)
- **Schema version:** 1.5.0 (additive-only since v1.0.0)
- **Contracts:** C1 (minor additive), C7 (v1.5.0), C12 (frozen at M5), C13 (frozen at M5);
  C14 draft (freezes at M6 as C7 v1.6)

## Phase-6 Surface (shipped 2026-09-23)

- **23 MCP tools:** 10 tools updated to `schema_version: "1.6.0"` (additive defaults):
  `inspect_document`, `render_document`, `inspect_region`, `diff_documents`, `apply_patch`,
  `edit_text`, `edit_cell`, `edit_structure`, `annotate_pages`, `journal`
- **Default changes (CTO-01..06):**
  - `inspect_document`: `detail="summary"` (was full detail)
  - `render_document`: `output="urls"` (was base64 inline)
  - `inspect_region`: `output="urls"` (was base64 inline)
  - `diff_documents`: `max_ops=20` (was unlimited)
  - `apply_patch`: `dry_run=true` (was false — applied immediately)
  - `edit_*`: `dry_run=true` (was false — applied immediately)
  - `annotate_pages`: `output="urls"`, `max_pages=5`
  - `journal`: `max_entries=10`
- **C14 envelope:** Every response carries `__budget` (tokens_est, elements_count, image_count),
  `diagnostics`, and `rendered_by`
- **Legacy opt-outs:** `inspect --detail=all`, `render --output=base64`, `diff --max-ops=0`,
  mutation without `--apply` restores legacy behavior
- **Contracts:** C7 frozen at v1.6.0; C14 frozen at v1.0.0

## Phase-7 Intake (post-M6)

- **24 MCP tools** (Track-H adopted: added `validate_package`): 12 tools at `schema_version: "1.6.0"` (additive defaults), 11 tools at `schema_version: "1.0.0"` (read-only), 1 tool at `schema_version: "1.7.0"` (`validate_package`)
- xlsx/pptx create (content-driven from IR)
- Full formula coverage (C15 extension)
- Lint encode/ssim refresh
- PAdES-T/LTV progression
- PDF redaction
- Real CMS signing (PKCS#7/CMS)
- pdfium raster rung

## Phase-8 Surface (Wave 6 — Surfacing & contracts, 2026-11-22)

- **24 MCP tools** (measured: `mcp/spec.rs` asserts `TOOLS.len() == 24`)
- **CLI:** 24 verbs; `stichos schema --json` now emits capability matrix as structured JSON
  (nested object keyed by format, not raw tuple array)
- **MCP `inspect_document`** parses `detail` and `features` params; `detail="feature"` enables
  all feature blocks (styles, media, annots, ids, coords, bboxes) via the same budget-enveloped
  pipeline as the CLI `inspect` command
- **Feature parity**: the hand-copied table that lived here was **retracted 2026-11-27**
  (re-verified in `docs/t1-advanced-plan.md` §26: the 7 PPTX `read` rows were false, the
  `csv_export none` row was false in the other direction, and `--styles/--media/--annots`
  returned no feature blocks). The product truth is the guard-enforced
  **Capability matrix (product truth)** section above — generated from `CAPABILITIES`,
  with both-direction guards and per-op coverage nets in place since W1.2/W4/W6.

## Test Counts (measured 2026-12-29, post Wave G; Pyoracle + all-targets re-measured 2026-12-30 after G5b, A2, A3, and B1; re-measured 2026-12-31 after the B-smalls and again after B5/B6/B8)

| Suite | Command | Count |
|-------|---------|-------|
| Workspace lib | `cargo test --workspace --lib --no-fail-fast` | 3 087 pass / 0 fail / 2 ignored |
| Workspace all-targets | `cargo test --workspace --all-targets --no-fail-fast` | 3 793 pass / 0 fail / 4 ignored (non-doctest binaries: 3 790 / 0 / 3) |
| MCP protocol | `cargo test -p stichos-mcp --lib` | 94 pass / 0 fail |
| OOXML fuzz | `cargo test -p adapters-ooxfuzz` | 226 pass / 0 fail |
| Corpus apply (ooxml) | `cargo test -p adapters-ooxml --test real_corpus_apply` | 109 pass / 0 fail |
| Property tests | `cargo test -p adapters-ooxml --test property_tests` | 23 pass / 0 fail |
| Pyoracle | `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` | 349 pass / 0 fail |
| Goldens | `bash goldens/parity/run_goldens.sh --check` | 12 / 12 match |

> Use `--no-fail-fast` — without it cargo stops at the first failing crate and undercounts.
> The authoritative per-crate breakdown lives in `AGENTS.md` (re-measured each track session);
> the 2026-11-27 figures (838/1, 2 388/2), the 2026-12-05 figures, the 2026-12-11-post-W9 /
> 2026-12-13-post-W10 figures (2 784 / 3 314 / 115), the 2026-12-20 C2-ODF figures
> (2 960 / 3 568 / 251), the 2026-12-21 tranche figures (2 986 / 277), and the Wave E/F
> figures (3 005 / 280 and 3 012 / 295) are historical and superseded by the table
> above — trajectory: workspace lib 2 784 → 2 857 (Wave A) → 2 864 (B) → 2 926 (C) → 2 927 (D)
> → 2 960 (C2-ODF: odt/ods/odp meta.xml read + `set_core_props` route, +29 lib tests)
> → 2 986 (T1–T11 tranche, 12-21) → 3 005 (Wave E, 12-27) → 3 012 (Wave F, 12-27)
> → 3 051 (Wave G, 12-28) → 3 061 (A3, 12-30: +10 rust tests — engines
> creation/table_import +9, adapters-ooxml create_pptx +1; all-targets 3 746 → 3 759 with
> the +3 CLI create_e2e) → 3 071 (B1, 12-30: +10 rust tests — gp-core +3,
> adapters-ooxml +6, adapters-odf +1; all-targets 3 759 → 3 769) → 3 076 (B-smalls,
> 12-31: +5 rust lib tests — adapters-ooxml +1 B2 byte-order, +4 B7 tab/ run-tab;
> all-targets 3 769 → 3 778 non-doctest with +6 adapters-ooxml [B4 capability_guard,
> B3 docx_read_surfacing] and +2 CLI [B4 e2e, B3 surface test]) → 3 087 (B-final,
> 12-31: +12 rust tests — adapters-ooxml docx_writer +11 [B5 table props, B6
> nested tables + whole-tree addressing, B8 comment runs], cli +1 [B6 ids-surface
> cell-contents unittest]; all-targets 3 778 → 3 790 non-doctest); pyoracle
> 115 → 142 → 161 → 231 → 248 → 251 (C2-ODF: +3 stdlib-ElementTree meta.xml oracles)
> → 277 (T1–T11) → 280 (E) → 295 (F) → 322 (G) → 323 (G5b, 12-30) → 327 (A3, 12-30:
> test_wave_a3.py csv/tsv→pptx slide-table read-backs) → 336 (B1, 12-30: test_wave_b1.py
> docx run-prop read-backs) → 341 (B-smalls, 12-31: test_wave_b_smalls.py
> B2 tcPr order / B3 footnote surface / B4 comment date / B7 tab-stops + run-tab)
> → 349 (B-final, 12-31: test_wave_b_final.py +6 — B5/B6/B8 read-backs + refusals —
> and test_write_parity.py +2 the load-asserted docx_set_table_props /
> docx_add_nested_table oracles);
> grounded record: `docs/reverify-workplan-2026-12-27.md` Wave E/F/G execution records +
> `docs/alignment-audits/04…06` reverify reports + `docs/alignment-workplan-2026-12-30.md` A3/B1/B5/B6/B8.

## Phase-4 Surface (historical)

- **20 MCP tools** (measured 2026-09-18: `mcp/spec.rs:824` asserts `TOOLS.len() == 20`): Added `list_revisions`, `accept_revisions`, `reject_revisions`, `add_comment`
- **19 CLI verbs** (measured from `enum Command` in `cli/src/main.rs`): Added `revisions`, `review`, `open`, `schema` (19 total: inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script, update, revisions, review, open)
- **Schema version:** 1.3.0 (additive-only since v1.0.0)
- **Contracts:** C1 (minor additive), C7 (v1.3.0), C11 (frozen at M4)
