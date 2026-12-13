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

## Capability matrix (product truth — measured 2026-12-11, W9 doc-sync)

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
are parsed and dropped by the reader; ods `merges` is write-only — the LO-native merge
encoding has no read-side alignment yet; odt `comments` is read-only — the write path is the
`annotate`-verb sugar, not a PatchOp route; pdf `encryption` is surfaced but never acted on —
no decryption exists; `raw_xml` is the W8 escape hatch, OOXML-scoped, ODF refuses ODF-E-020).

| Format | Feature | State |
|--------|---------|-------|
| DOCX | `styles` | ReadWrite |
| DOCX | `hyperlinks` | ReadWrite |
| DOCX | `drawings_media` | ReadWrite |
| DOCX | `complex_fields` | Read |
| DOCX | `images` | ReadWrite |
| DOCX | `paragraphs` | Write |
| DOCX | `tables` | Write |
| DOCX | `sections` | Write |
| DOCX | `lists` | Write |
| DOCX | `breaks` | Write |
| DOCX | `headers_footers` | Write |
| DOCX | `footnotes_endnotes` | Write |
| DOCX | `comments` | Write |
| DOCX | `cell_props` | Write |
| DOCX | `style_ext` | Write |
| DOCX | `raw_xml` | Write |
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
| XLSX | `cell_comments` | Write |
| XLSX | `row_col_shift` | Write |
| XLSX | `sort` | Write |
| XLSX | `workbook_protection` | Write |
| XLSX | `raw_xml` | Write |
| PPTX | `shape_tree` | ReadWrite |
| PPTX | `placeholders` | ReadWrite |
| PPTX | `table_cells` | ReadWrite |
| PPTX | `theme` | None |
| PPTX | `notes` | ReadWrite |
| PPTX | `slide_size` | None |
| PPTX | `charts` | Read |
| PPTX | `slide_ops` | Write |
| PPTX | `shape_ops` | Write |
| PPTX | `tables` | Write |
| PPTX | `rich_text` | Write |
| PPTX | `picture_crop` | Write |
| PPTX | `raw_xml` | Write |
| ODT | `paragraphs` | ReadWrite |
| ODT | `styles` | ReadWrite |
| ODT | `tables` | ReadWrite |
| ODT | `rich_text` | ReadWrite |
| ODT | `comments` | Read |
| ODT | `raw_xml` | None |
| ODS | `sheets` | ReadWrite |
| ODS | `cell_values` | ReadWrite |
| ODS | `merges` | Write |
| ODS | `formulas` | ReadWrite |
| ODS | `cell_comments` | ReadWrite |
| ODS | `row_col_shift` | None |
| ODS | `sort` | None |
| ODS | `conditional_formatting` | None |
| ODS | `data_validation` | None |
| ODS | `raw_xml` | None |
| ODP | `slides` | Read |
| ODP | `shape_ops` | Write |
| ODP | `text` | Write |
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

## Current surface (measured 2026-12-11)

- **27 MCP tools** (`crates/mcp/src/spec.rs` asserts `TOOLS.len() == 27`); highest tool
  `schema_version` **1.8.0** (additive-only since v1.0.0)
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

## Test Counts (measured 2026-12-11, post-W9)

| Suite | Command | Count |
|-------|---------|-------|
| Workspace lib | `cargo test --workspace --lib --no-fail-fast` | 2 784 pass / 0 fail / 2 ignored |
| Workspace all-targets | `cargo test --workspace --all-targets --no-fail-fast` | 3 314 pass / 0 fail / 3 ignored |
| MCP protocol | `cargo test -p stichos-mcp --lib` | 93 pass / 0 fail |
| OOXML fuzz | `cargo test -p adapters-ooxfuzz` | 226 pass / 0 fail |
| Corpus apply (ooxml) | `cargo test -p adapters-ooxml --test real_corpus_apply` | 100 pass / 0 fail |
| Property tests | `cargo test -p adapters-ooxml --test property_tests` | 23 pass / 0 fail |
| Pyoracle | `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` | 115 pass / 0 fail |
| Goldens | `bash goldens/parity/run_goldens.sh --check` | 12 / 12 match |

> Use `--no-fail-fast` — without it cargo stops at the first failing crate and undercounts.
> The authoritative per-crate breakdown lives in `AGENTS.md` (re-measured each track session);
> the 2026-11-27 figures (838/1, 2 388/2) and the 2026-12-05 superseding figures are
> historical and superseded by the table above.

## Phase-4 Surface (historical)

- **20 MCP tools** (measured 2026-09-18: `mcp/spec.rs:824` asserts `TOOLS.len() == 20`): Added `list_revisions`, `accept_revisions`, `reject_revisions`, `add_comment`
- **19 CLI verbs** (measured from `enum Command` in `cli/src/main.rs`): Added `revisions`, `review`, `open`, `schema` (19 total: inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script, update, revisions, review, open)
- **Schema version:** 1.3.0 (additive-only since v1.0.0)
- **Contracts:** C1 (minor additive), C7 (v1.3.0), C11 (frozen at M4)
