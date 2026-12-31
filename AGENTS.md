# stichos

Stichos is a document fidelity tool: inspect, render, diff, and surgically edit Office and PDF
documents.  Feature-complete since version 0.2.0; version 0.3.0 bumped in-tree (W10,
2026-12-13 — tag/publish pending owner action; last published release 0.2.2); first public release
2026-10-17.  The Rust workspace lives in
`crates/`; `harness/`, `corpus/`, `docker/`, `baseline/`, `.github/` hold the Python fidelity
harness and supporting material.

## Source of truth

- `project_concept.md` — decisions D1–D29, architecture, verification log.  Claims there are
  marked measured/verified; do not add unverified claims.  If a decision changes, update the
  decision log (16) too.
- `brand.md` — identity rules; `assets/` holds the mark, wordmarks, lockups, generated rasters.
- Name is **always lowercase** `stichos`.  Never `Stichos`, never bold the wordmark (use ink vs
  paper).
- Voice: "proof", "render", "fidelity budget", "renderer provenance"; CLI verbs
  `inspect render diff apply doctor` (25 verbs incl. `verify`, `validate`, `finish`):
  `inspect region render diff doctor serve schema apply edit annotate revert journal perf create
  script update revisions annots form review open sign verify validate finish`.

## Asset pipeline (run from `assets/`)

- `python3 wordmark.py` regenerates `wordmark*.svg` and `lockup*.svg` (needs PIL + fontconfig;
  picks Inter via fc-match). `*-outline.svg` files are generated: re-run the inkscape text-to-path
  loop in `wordmark.py`'s docstring after editing any wordmark/lockup SVG.
- `bash build-icons.sh` regenerates everything under `dist/icons/` (needs ImageMagick `magick`).
  Never hand-edit `dist/icons/`. `out/` is design-review scratch output — regenerable, not committed.
- `.icns` needs `iconutil` on macOS; not available on this Linux box.

## Brand rules agents break

- Exactly **one** vermilion (`#E2483A`) element per composition; vermilion on ink/paper only;
  never fill/gradient it.
- Never reintroduce Office blue or LibreOffice green.
- Palette: ink `#101A2E`, paper `#FBF7EE`, slate `#93A0B8`, surface `#F4F1EA`.
- Three icon tiers are measured, not decorative: Full ≥64px, Tight 16–48px, Glyph ≥20px
  (outline only).  Don't merge tiers or "simplify".
- Lockups must embed the Full-tier mark (Tight reads as a checkbox at lockup sizes).

## Workspace

9 Rust crates in the workspace (`crates/`):

| Crate | Purpose |
|-------|---------|
| `gp-core` | Core types, IR, diagnostics, traits, content-addressed store, PDF annotation model (C12), signature integrity (C13), context-budget envelope (C14), formula evaluator (C15), `ir_convert`, Rhai `script` document API (W8) |
| `adapters-ooxml` | OOXML (docx, xlsx, pptx), OPC, XML parsing, revision read/write (C11), `xml_patch` raw-XML escape hatch (W8) |
| `adapters-odf` | ODF (odt, ods, odp), manifest, XML parsing, revision read/write, W6 ID-addressed patch executor (20 op routes — 19 W6 + `set_core_props`; honest rejection ODF-E-020…023) + comment/style surfacing + meta.xml core-props read/write |
| `adapters-pdf` | PDF parsing (parser, text, form, annot, outline, metadata, qpdf), incremental annot write-back, redaction + form-fill write routes |
| `engines` | Render engine abstraction (libreoffice, pandoc, chromium, typst live; ms-office COM on Windows host via logon-agent model) |
| `lint` | Fidelity linting (budget, ssim, contrast, font, diff, cropper) |
| `stichos-mcp` | MCP protocol (jsonrpc, dispatch, server, session/review incl. text-layer routes, tools, transport, http, spec) |
| `cli` | `stichos` binary — 25 verbs (inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script, update, revisions, annots, form, review, open, sign, verify, validate, finish) |
| `adapters-ooxfuzz` | Fuzzing harness for OOXML adapters (dev-only) |

Engines are spawned subprocesses, never linked; zero hard external deps.

## Development

- `cargo test --workspace --lib --no-fail-fast` — all lib tests (**3 061 pass / 0 fail / 2 ignored**, re-measured 2026-12-30 after A3; use `--no-fail-fast` — without it cargo stops at the first crate and undercounts)
- `cargo test -p stichos-mcp --lib` — MCP protocol tests (94 pass / 0 fails)
- `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` — lint
- `tools/check-deps.sh` — dependency DAG enforcement (exits 0)
- `tools/phase*_gate.sh` — phase gates where available
- `tools/parity_gate.sh` — lib-parity release gate (W10): capability-matrix two-way
  projection (CAPABILITIES ↔ support-matrix.md), capability guards + op-coverage nets,
  pyoracle, corpus duplicate-part scan; exits 0 only when all nine sub-checks are green
- Engines spawned as subprocesses; no hard external dependencies.

## Current status

- Test counts (measured 2026-12-29, post re-verification Waves E–H; re-measured
  2026-12-30 after G5b, A2, A3, and B1; re-measured 2026-12-31 after the B-smalls
  B2/B3/B4/B7 and again the same day after B5/B6/B8; workspace-lib
  trajectory 2 784 → 2 857 (A) → 2 864 (B) → 2 926 (C) → 2 927 (D) → 2 986 (tranche) →
  3 005 (E) → 3 012 (F) → 3 051 (G) → 3 061 (A3) → 3 071 (B1) → 3 076 (B-smalls) →
  3 087 (B-final)):
  workspace lib **3 087 / 0 / 2 ignored** and workspace all-targets **3 790 / 0 / 3 ignored**
  (3 793 / 0 / 4 when the doctest section is included — the per-crate sums in this
  bullet exclude doctests; all-targets +3 and pyoracle +1 measured 2026-12-30, the
  G5b table-style name-form resolution below; all-targets +7 the same day for A2
  — same-batch sequential slide targeting, OOX-E-104/E-105/OOX-W-401 —
  pptx_w5_slide_lifecycle 31 → 38; all-targets +13 and pyoracle +4 the same day for
  A3 — csv/markdown-table → pptx slide-table mapping, engines creation/table_import +9,
  adapters-ooxml create_pptx +1, CLI create_e2e +3, pyoracle test_wave_a3.py +4;
  all-targets +10 and pyoracle +9 the same day for B1 — the docx run-prop coverage
  completion 9/27→27/27 (gp-core +3, adapters-ooxml +6, adapters-odf +1,
  pyoracle test_wave_b1.py +9); lib +1 / all-targets +8 / pyoracle +5 the same day
  for the B-smalls — B2 tcPr byte-order, B3 footnotes, B4 comment date,
  B7 tab-stops/run-tab, see the B-smalls bullet below); +12 / pyoracle +8 the same
  day for B5/B6/B8 — table props, nested tables, rich comments (adapters-ooxml
  docx_writer +11, cli ids-surface +1, pyoracle test_wave_b_final.py +6 +
  test_write_parity.py +2, see the B-final bullet below)
  (use `--no-fail-fast` — without it cargo stops at the first crate and undercounts),
  adapters-odf all-targets **515 / 0** (lib 499 — +1 the B1 ODF-E-022 refusal test;
  capability_guard 4, real_corpus_apply 12),
  adapters-ooxml all-targets **1 046 / 0** (lib 630 — +11 the B5/B6/B8
  docx_writer unit tests (4 set_table_props + 4 nested-table/whole-tree-addressing
  + 3 comment-runs) — after +1 the B2
  `test_set_cell_props_tcpr_schema_order_byte_level` +4 the B7 tab-stop/run-tab tests —
  after the +6 B1 run-prop completion
  (4 span_mut tri-state/order/upsert tests + 2 docx_writer wire/refusal tests) — +1 the A3
  `test_pptx_table_with_ir_cell_data`; real_corpus_apply **109** — incl. the D1
  `ooxml_load_assertion_coverage` net; sub-suite counts measured 2026-12-29
  (slide_lifecycle re-measured 38 at A2, 2026-12-30; docx_read_surfacing 10 → **11** and
  capability_guard 6 → **7** at the B-smalls, 2026-12-31):
  xlsx_write_correctness **61**, pptx_write_correctness 44, xml_patch_w8 **16**,
  pptx_w5_shape_table_text **43**, pptx_w5_slide_lifecycle **38**, property 23,
  xlsx_w4_edit_parity 26, xlsx_shift_property 11, lossless_suite 17, docx_read_surfacing 11,
  docx_write_correctness 10 (7 + 3 G5b, 2026-12-30), capability_guard 7),
  adapters-pdf all-targets **207 / 0 / 2** (lib 196, capability_guard 5, real_corpus_apply 6
  — unchanged since 2026-12-13; the earlier "6 / 5" split did not match the source, which has
  5 `#[test]` fns in capability_guard.rs and 6 in real_corpus_apply.rs), gp-core
  **778 / 0** all-targets (lib 775 + diag_registry 3; +3 the B1
  validate/roundtrip/is_unset tests, 2026-12-30; the package name is `stichos-core` —
  `-p gp-core` does not match), mcp **94 / 0**, cli **257 / 0 / 1 ignored** (package
  `stichos` is bin-only — its suite is invisible to `--lib` runs; includes script_doc_w8
  **11** + validate_odf **4** + the inspect_surface guards b1/b2/b3/b4 14/9/10/4 +
  pptx_remainder 6; +2 at the B-smalls, 2026-12-31 — the B3 footnotes-surface unittest
  + the B4 revisions-message e2e; +1 the same day for B6 — the ids-surface
  `test_collect_ids_cell_contents`; sub-suite counts as of 2026-12-21), oxfuzz **226 / 0**,
  pyoracle **349 / 0** (115 at W9 → 142 Wave A →
  161 Wave B → 231 Wave C → 248 Wave D → 277 tranche → 280 (E) → 295 (F) → 322 (G)
  → 323 (G5b, 12-30) → 327 (A3, 12-30: test_wave_a3.py — csv/tsv→pptx
  slide-table python-pptx read-backs, one-slide-per-sheet, TSV sniff,
  empty-input ENG-E-021 refusal) → 336 (B1, 12-30: test_wave_b1.py — the 18
  remaining docx run-prop read-backs incl. both tri-state directions, the
  all-27 combined-op CT_RPr schema-order oracle, OOX-E-102 refusals)
  → 341 (B-smalls, 12-31: test_wave_b_smalls.py — B2 tcPr order + B3 footnote
  surface + B4 comment date + B7 tab-stops/run-tab read-backs and refusals)
  → 349 (B-final, 12-31: test_wave_b_final.py — B5 table-props read-backs/refusals,
  B6 nested-table read-back + both-form round-trip edits + refusals, B8 comment
  runs read-back + empty-runs refusal; test_write_parity.py +2 the load-asserted
  docx_set_table_props/docx_add_nested_table oracles);
  per-file breakdown as of 2026-12-31: write_parity 159 +
  cross_check 61 + create_load 16 + read-surface oracles 49 (b2 7 / b3 8 / b4 9 /
  d2 3 / pptx-remainder 5 / f1 2 / f2 4 / f3a 4 / f4 5 / g4 2) + wave oracles 44
  (g5 8 / g6 12 / a3 4 / b1 9 / b_smalls 5 / b_final 6) + docx-sections 7 +
  e2e_cycle 6 + pdf_parity 4 + payload_strict 3 — stdlib-only plus
  pikepdf for the PDF tests, skipped when absent; odfpy banned GPLv2), goldens
  `run_goldens.sh --check` **12 / 12** (re-blessed 2026-12-13 for `rendered_by` 0.3.0 + the
  W1 theme nodes the committed pptx goldens never carried; lib-parity-plan §16; 5 xlsx
  goldens re-blessed IDs-only in Wave B B3 — resolved styles join the hash input, audit
  §9.4.3; `--check` green 2026-12-21, no re-bless since)
  (note: the script prefers `target/release/stichos` — rebuild release or pin `STICHOS_BIN` before
  trusting a run). Earlier "838/1", the 2026-11-27 "2 388 / 2 fail", the 2026-12-05 "2 407", the
  2026-12-07/08 + 2026-12-09-pre-W7 + 2026-12-11-pre-W8 figures, the 2026-12-11-pre-W9 figures
  (3 313 / 784 / 114), the 2026-12-11-post-W9 / 2026-12-13-post-W10 figures
  (2 784 / 3 314 / 115), the 2026-12-20 Wave-D figures (2 927 / 3 532 / 4 ignored /
  248 / 84 rows), and the 2026-12-21 tranche figures (2 986 lib / 3 616 all-targets /
  277 pyoracle / 212 cli / 87-row matrix) are superseded (see §§27–28, lib-parity-plan
  §§10–18, the alignment-audit doc §§8–14, and `docs/reverify-workplan-2026-12-27.md` §4
  Wave E–G execution records).
- **lib-parity track status:** W1 complete 2026-12-01; **W2 (creation parity) and W3 (DOCX
  structural edit parity) complete 2026-12-05**; **W4 (XLSX edit parity) complete 2026-12-07**;
  **W5 (PPTX edit parity) complete 2026-12-08**; **W6 (ODF honesty + parity) and W7 (PDF
  surface completion) complete 2026-12-09**; **W8 (escape hatch + scripting parity) complete
  2026-12-11**; **W9 (oracle & verification expansion) complete 2026-12-11**; **W10
  (verification & release gate) complete 2026-12-13** — `tools/parity_gate.sh` green 9/9,
  version 0.3.0 bumped in-tree (tag/publish pending owner action). W2: CSV/markdown-table→xlsx, template
  theme/master carry, create-as-revisions `_rels/.rels` fix, ODS/ODP creation, metadata flags.
  W3: 16 `Docx*` ops (paragraphs/tables/sections/breaks/headers-footers/notes/comments/lists/
  style-ext/cell-props) with stable target resolution, oracle read-back in
  `harness/pyoracle/test_write_parity.py`, capability rows + `capability_guard` probes, and
  LibreOffice render. W4: 15 xlsx ops (sheet add/delete/rename/reorder/copy, merge/unmerge,
  insert/delete rows+cols with formula/merge/CF/DV/table ref-shift, set_cell_comment,
  sort_range, set_workbook_protection, write_formula) + six-kind CF rules + full DV matrix +
  formula-eval tranche (XIRR/XNPV/COUNTIF; `$`-anchored range-end parse fix); capability rows
  sheets/merges/formulas read_write + cell_comments/row_col_shift/sort/workbook_protection
  write; 15 corpus sweeps + 37 gap-registry entries; proptest shift invariants; openpyxl
  read-back oracle. W5: 13 `pptx_*` ops (slide add/delete/duplicate/move with rel+part+CT
  cleanup and notes/media cascades, textbox/autoshape add, shape delete with media cascade,
  table add/delete/row/col, table cell props, rich-run text, picture crop) + pure-Rust
  `finish --delete-leading` (COM demoted to opt-in `--com`); capability rows slide_ops/
  shape_ops/tables/rich_text/picture_crop write; 13 corpus sweeps + 164 gap-registry entries;
  python-pptx read-back oracle; codes OOX-E-057…074. Known limits (same-batch snapshot
  targeting, duplicate_slide notes, xml.rs attribute-order normalization) recorded in the plan
  §W5 status block. W6: silent ODF `vec![]` no-op arms replaced by honest rejection (codes
  ODF-E-020…023, registry + diag_gate); ID-addressed byte-surgical patching for odt/ods/odp
  (mirrored reader-id index + `ir_convert` tagged-id aliases, atomic batches); comment/style
  surfacing (comments.rs/styles.rs); 19 op variants routed — odt (replace_text/delete/
  set_run_props/docx_add_paragraph/docx_set_table_cell/set_style/assign_style), ods (…/
  set_cell_value/set_cell_comment/merge_cells/unmerge_cells/write_formula + sheet
  add/delete/rename/reorder/copy), odp (replace_text/delete/set_shape_props geometry-only/
  set_slide_text); LO-native merge encoding proven via xlsx round-trip; capability rows
  odt/ods/odp + both-direction guards (adapters-odf capability_guard/real_corpus_apply, 69-blob
  read sweep); 12 stdlib-only pyoracle ODF tests. Known limits (ODS merge read-side dead code,
  full-width multi-row merge refusal, fully-covered-row slot-op refusal, lossy unmerge, no
  fabricated formula cache, pseudo-row A1 offset) recorded in plan §12. **W7**: real FlateDecode
  decompression + PDF reader fixes (/Contents arrays, page-tree order, string subtypes,
  annotation occurrence ordinals); `annots redact` + MCP `redact_region` (in-place redaction
  write path, PDF-E-007/008/W-006 gates); `form list|fill` + MCP `list_form_fields`/
  `fill_form_field` (in-place /V fill, /AP drop + PDF-W-008, PDF-E-011/E-013/W-009/W-010
  gates); inspect annotation/form_field/outline/diagnostic nodes; pdf capability rows +
  adapters-pdf guards; incremental-writer defect fixes; 4 pikepdf pyoracle PDF tests. Known
  limits (orphan /Redaction marker, no appearance regeneration, signed-pdf-002 detection
  gap, inline /Fields not addressable, no journaling on redact/fill) recorded in plan §13.
  **W8**: `xml_patch` escape hatch — additive `PatchOp::XmlPatch` (set_attr/append_child/
  remove) with a strict hand-rolled XPath subset (zero new deps; unsupported syntax refuses
  OOX-E-077, never silently mis-evaluated), atomic all-or-nothing OOXML executor pre-pass,
  C10 policy gate (MacroPartWrite → OOX-E-079), journal + post-commit validate gates,
  zero-match refusal OOX-E-076 (INV-2, never a silent no-op), revisions-on warning
  OOX-W-400; ODF refuses honestly (ODF-E-020, two test layers); capability rows `raw_xml`
  (docx/xlsx/pptx Write; odt/ods/odp explicit None) + executor-route guard probes; Rhai
  `script --doc` document handle (`doc.add_paragraph`/`doc.append`/`doc.add_slide`/
  `doc.xml_patch`/`doc.pending`/`doc.commit` — one atomic multi-op transaction, sidecar
  `<stem>.edited.<ext>`, MCP `script_tool` doc/output/direct/author, schema_version 1.8.0),
  `apply_patch` now really executes against the attached doc (legacy stub byte-identical
  without `--doc`), refusals RHI-E-007/008; 16 xml_patch_w8 + 11 script_doc_w8 CLI tests +
  29 module unit tests + 24 gp-core unit tests + 3 corpus sweeps + 8 pyoracle oracles; codes
  OOX-E-075…079, OOX-W-400, RHI-E-007/008. Known limits (OOXML-only hatch, first-sheet-only
  append, string-only attribute values, synthetic script journal ids, mixed apply_patch+commit
   sidecar semantics, strict XPath subset) recorded in plan §14.
   **W9**: oracle & verification expansion — audit found 46/47 new write ops already had a
   pyoracle read-back; the single gap (`pptx_delete_table`) closed with a python-pptx
   read-back test (by-id + default-first-table routes, slide/textbox survival asserted;
   pyoracle 114→115). New `ooxml_op_coverage` enforcement net (adapters-ooxml
   `real_corpus_apply.rs`, mirrors `odf_op_coverage`) mechanically proves every W3–W8 route
   (47 `OP_ROUTES` + 8 legacy wires) has an acceptance source — corpus sweep, capability-guard
   probe, or pyoracle — in BOTH directions (unknown pyoracle op names fail too; every listed
   variant must exist in `patch.rs`); real_corpus_apply 99→100. W3 docx ops stay outside the
   corpus sweeps per the W4 registry decision — now machine-enforced, not comment-only.
   Doc-sync: `docs/support-matrix.md` retracted feature-parity table replaced by the generated
   78-row matrix (78 at W9; 84 after Waves B–C; 87 after the remaining-tasks tranche T3 — measured 2026-12-21, see the
   alignment-audit + tranche bullets below) projected from the guarded `CAPABILITIES` constant + current-surface section
   (27 MCP tools / 25 CLI verbs / schema 1.8.0 at W9, 1.9.0 since Wave B) + refreshed test counts; `docs/remaining-work.md`
   Track F status measured (F1–F4 ✅, F6 ✅ refusal-branch, F5/F7/F8 🟡 partial with exact open
   work), stale "still refused XNPV/XIRR" corrected, formula-test count refreshed (126→232).
   Recorded in plan §15.
   Grounded record:
   `docs/lib-parity-plan.md`
   §§W2–W9 + session logs (§§7–18). Alignment-audit remediation record:
   `docs/alignment-audit-2026-12-13.md` §§8–14 + lib-parity-plan §§17–18.
- **Alignment-audit track status:** Waves A–D **COMPLETE 2026-12-20** — the pylib
  alignment-audit remediation (`docs/alignment-audit-2026-12-13.md` §§8–11 is the grounded
  record; §17 of the lib-parity plan is the pointer). Wave A (2026-12-14): 11 defect fixes
  (A1–A11, the V1–V15 audit classes — xlsx shared-string write path, unloadable pptx
  create, dead comment-add, the silent-accept class killed via executor honesty gates +
  codes OOX-E-080…088 / ENG-E-031…034, xlsx id-addressing, tracked-insert validity +
  help-text honesty). Wave B (2026-12-19): read-surface parity B1–B5 — docx/xlsx/pptx
  content surfaces with pagination + `--export` (`inspect_document` schema 1.9.0; GP-W-317
  first emission), chart read, matrix honesty sync. Wave C (2026-12-20): feature gaps
  C1–C8 — para props, core props ×3, hyperlinks, docx sections/vertical-merges/style
  delete, pptx table/para props, xlsx minors, chart create/read (32 python-pptx-creatable
  types; codes OOX-E-089…098 / ENG-W-012), Track F formula remainders. Wave D (2026-12-20):
  hardening — D1 load-assertion sweep (**72 of 73 write wires load-asserted**, new
  `ooxml_load_assertion_coverage` net; five legacy pptx span routes' silent no-op fixed →
  OOX-E-081), D2 corpus 171→**174** fixtures + pr.yml nightly-set sync, D3 `e2e-cycle`
  CI job (create→load→edit→load per format), D4 doc-sync (this file + support-matrix +
  CHANGELOG + C7/plan-doc corrections). Capability matrix **84 rows** (78 at W9;
  two-way projection measured green 2026-12-20); pyoracle 115→**248**; workspace lib
  2 784→**2 927**. Still open: the §10.5 deferrals (recorded there), the D3-discovered
  `validate`-not-wired-for-ODF defect (CLI `validate` reports bogus OOXML orphan-part
  errors on ODF; A3's `adapters-odf/src/validate.rs` exists unrouted), and D3 runner-green
  pending the owner push. Nothing committed (repo convention).
- **Remaining-tasks tranche status:** T1–T11 **COMPLETE 2026-12-21** (T11 docs-only) —
  the "everything open" tranche after Wave D: the §11.4 doable items + all actionable
  §9.5/§10.5 deferrals, one subagent at a time, lead-verified between tasks. Landed:
  validate-ODF wiring (T1 — closes the D3-discovered defect above; corrupt odt →
  ODF-E-027), ods/odp e2e edit legs + the create phantom-cell fix (T2), ODF core
  properties read+write (T3 — matrix 84→**87**; no new codes, refusals reuse ODF-E-022),
  docx read remainder sections + space_between (T4), pptx chart-read remainder +
  masters + placeholder type + `<a:br>` (T5/T6), xlsx autofilter criteria WRITE + new
  code **OOX-E-099** + the two §9.5 B3 keep-as-deliberate decisions (T7 — audit §12),
  docx write remainder pPr-position/ST_Shd-whitelist/vMerge-split (T8), pptx write
  bullets + table-cell paragraphs + bare-table frame-ext honesty (T9), pptx hyperlink
  READ — capability `hyperlinks` Write→**ReadWrite** (T10), chart-type refusal audit,
  parity-consistent both directions vs python-pptx 1.0.2 (T11 — audit §13). Gate
  trajectory: workspace lib 2 927 → **2 986**, pyoracle 248 → **277**, `parity_gate.sh`
  9/9 normal run (projection 87↔87), goldens 12/12; one transient workspace-lib flake
  during T9 verification, non-reproducing (audit §14.3). Explicitly NOT executed
  (owner-only / policy / frozen contracts): audit §14.4. Out-of-scope observations
  flagged for future waves: audit §14.5. **Grounded record:
  `docs/alignment-audit-2026-12-13.md` §14** (+ lib-parity-plan §18 pointer). This
  bullet supersedes the alignment-audit bullet's "Still open" list except D3
  runner-green + the 0.3.0 tag/publish (owner-only) and the §14.4 not-executable
  items. Nothing committed (repo convention).
- **Re-verification + waves E–H status:** re-verification 2026-12-26/27 vs
  python-docx 1.2.0 / openpyxl 3.1.5 / python-pptx 1.0.2 — **zero blockers remain**, but a
  new systemic honesty class (H1–H6) was found and is now closed. Waves E/F/G/H executed
  2026-12-27…29: E1–E4 honesty hardening (GP-E-012 strict op-payload validation, MCP
  `apply_patch` dual ops encoding + schema 1.6.1, refusal exit codes, truthful dry-run
  previews), F1–F4 read-surface completions (docx comment author/text, xlsx cell
  data_type/typed_value + autofilter criteria + charts/images Read, pptx bullets /
  cell hyperlinks / rotation / crop / placeholder geometry), G1–G6+G8 edit/creation parity
  remainders (codes GP-E-013 / OOX-E-100 / OOX-E-101 / OOX-E-102 / OOX-E-103 — the
  last added by the G5b table-style name-form resolution + honest refusal, 2026-12-30;
  G7 honest-absent per
  owner decision OD6; scoped element-delete lands — capability row `element_delete`,
  matrix 87→**92**), H doc-sync (2026-12-29, docs-only). Gate trajectory: workspace lib
  2 986 → **3 051**, pyoracle 277 → **322**, `parity_gate.sh` 9/9 at Wave G close,
  goldens 12/12. **Grounded record: `docs/reverify-workplan-2026-12-27.md` + the reverify
  reports `docs/alignment-audits/04-reverify-docx-2026-12-26.md`,
  `05-reverify-xlsx-2026-12-27.md`, `06-reverify-pptx-2026-12-27.md`.** Nothing committed
  (repo convention).
- **Post-wave verification round (2026-12-29/30):** gate suite re-run green and
  independently re-measured (lib 3 051 / 0 / 2; all-targets 3 739 / 0 / 3 non-doctest,
  3 742 / 0 / 4 with doctests; pyoracle 323 / 0 with pikepdf present; parity_gate 9/9 at
  matrix 92↔92; goldens 12/12; fmt/clippy/check-deps clean) — plus 27 live functional
  probes vs python-docx 1.2.0 / openpyxl 3.1.5 / python-pptx 1.0.2: 26 WORKS /
  REFUSED-AS-CLAIMED (H1–H3 honesty class verified live), 1 defect found → fixed same day
  (**G5b** 2026-12-30: `docx_add_table`/table-`assign_style` style NAME form resolved to the
  real styleId, unknown styles refuse OOX-E-103; +3 rust tests, +1 pyoracle). Remaining-gap
  workplan: **`docs/alignment-workplan-2026-12-30.md`**. All-targets re-measured after the
  same-day A2 landing (workplan §3): **3 746 / 0 / 3** non-doctest, **3 749 / 0 / 4** with
  doctests; gates re-run green (parity_gate 9/9, goldens 12/12). Nothing committed (repo convention).
- **Tranche A — A3 (2026-12-30):** csv/markdown-table → pptx create mapping landed (the
  workplan's PREFERRED route — the wiring was surgical, so no dedicated refusal code was
  needed; empirical correction: the pre-A3 create path refused CLI-E-001 loudly, never a
  silent 0-row deck, and the report 06 N10/F16 silent-empty finding is the `inspect
  --output-format csv/tsv` EXPORT surface, still open). `create --format pptx
  --source-type csv|markdown-table` → one slide per sheet with the sheet grid as a real
  DrawingML table (python-pptx `GraphicFrame.table`: 3-row CSV → 3×2, header first,
  `first_row=True`, texts verbatim, deck validates clean); delimiter sniffed comma vs tab
  from the first line (shared with the xlsx/ods routes); empty input refuses **ENG-E-021**.
  No capability-row change (create source/target combos are not matrix rows) — parity_gate
  re-run 9/9 at matrix 92↔92. Re-measured: lib 3 061 / 0 / 2; all-targets 3 759 / 0 / 3
  non-doctest (3 762 / 0 / 4 with doctests); pyoracle 327 / 0; cli all-targets 254 / 0 / 1;
  adapters-ooxml all-targets 1 022 / 0; goldens 12/12 (pinned to the fresh DEBUG binary —
  the release binary is stale); fmt/clippy/check-deps clean. Nothing committed (repo convention).
- **Tranche B smalls — B2/B3/B4/B7 (2026-12-31):** the docx-remainder smalls from
  `docs/alignment-workplan-2026-12-30.md` landed in one session, each item
  test-first + probed live against python-docx 1.2.0. **B2** — tcPr child-order:
  `docx_set_cell_props` routes every tcPr child through the shared `tcpr_set_child`
  slot router (`CT_TCP_R_CHILD_ORDER` renamed `CT_TCPR_CHILD_ORDER`, the G5/B1
  convention), replacing the append-only `upsert_child` path; verified against the
  ECMA transitional wml.xsd that `textDirection, tcFitText` rank BEFORE `vAlign`
  (the §14.5-confirmed memory listing was wrong — the repo table was kept); emitted
  tcW < shd < tcMar < vAlign; out-of-scope observation recorded, NOT fixed:
  `create.rs` `build_table_xml` writes `w:tblCellMar` inside `w:tcPr`. **B3** —
  docx footnote READ: the reader parses `word/footnotes.xml` (`read_footnotes`,
  OOX-R113); IR `Footnote` gains `note_type`/`reference_id`; the part attaches to
  the first body section's existing `Section.footnotes`; `inspect --detail full`
  carries `surface.docx.footnotes[]` complete and unpaginated (`type` defaults to
  `"footnote"`, machinery rows included); python-docx 1.2.0 has NO footnotes API —
  the fixture XML is the oracle; no schema bump (F1 precedent). **B4** —
  `docx_add_comment` gains a validated ISO-8601 `date` field (W3CDTF check;
  invalid → OOX-E-089; deterministic 2026-01-01 default documented; reply route
  keeps its fixed date; MCP `add_comment` untouched, schema 1.3.0) and
  `revisions accept/reject` stderr reworded to name the sidecar
  ("output written to … (input file untouched)"); pre-existing defect recorded,
  NOT fixed: `revisions accept --all` under the default policy exits 0 with
  "0 revision(s) accepted" + an EMPTY 0-byte sidecar (GP-E-002 denial; no
  `--allow-all` flag). **B7** — `docx_set_para_props` gains set-valued
  `tab_stops` (`TabStop` on `gp_core::patch` + payload whitelist; points ×20 →
  twips; complete ECMA ST_TabJc {clear,left,center,right,decimal,bar,num}, omitted
  → "left"; unknown → OOX-E-089; ECMA CT_PPr slot via `ppr_set_child`) and a
  literal `'\t'` in run text writes `<w:tab/>` via the shared `run_text_nodes`
  helper (reader already maps it back — round-trip stable; python-docx
  `ParagraphFormat.tab_stops` / `Run.add_tab` parity). New tests: adapters-ooxml
  lib +5 (B2 byte-order, 4 B7), capability_guard +1 (B4 date),
  docx_read_surfacing +1 (B3), cli +2 (B3 surface unittest, B4 revisions e2e);
  pyoracle test_wave_b_smalls.py +5. Live probes green for all four
  (`/tmp/opencode/b-small/probe_b{2,3,4,7}.py`). Gates re-run green: fmt/clippy/
  check-deps clean, parity_gate 9/9 at matrix 92↔92, goldens 12/12 (DEBUG binary);
  measured lib 3 076 / 0 / 2, all-targets 3 781 / 0 / 4 with doctests
  (3 778 / 0 / 3 non-doctest), pyoracle 341 / 0, adapters-ooxml all-targets
  1 035 / 0, cli 256 / 0 / 1 (one transient failure in the first all-targets run,
  not captured, non-reproducing on immediate re-run). Nothing committed (repo
  convention).
- **Tranche B final — B5/B6/B8 (2026-12-31):** the FINAL Tranche B items from
  `docs/alignment-workplan-2026-12-30.md` (the python-docx Table-properties op,
  `_Cell.add_table` parity, and rich comment content) landed in one session,
  each item test-first + probed live against python-docx 1.2.0.
  **B5** — new op `docx_set_table_props{table, alignment?, autofit?,
  table_direction?}` writes `w:jc`/`w:tblLayout`/`w:bidiVisual` at their ECMA
  CT_TblPr slots via a shared `tblpr_set_child` router, upsert-in-place, with the
  exact python-docx 1.2.0 wire forms (verified live: CENTER→`w:val="center"`,
  LEFT→"left", RIGHT→"right"; autofit False→`w:type="fixed"`, True→"autofit";
  RTL→the BARE `<w:bidiVisual/>`, LTR→`w:val="0"`; python-docx
  `Table.table_direction` is a BOOL view over `bidiVisual.val`); vocabulary
  limited to the WD spellings {left,center,right}/{ltr,rtl} (the B7 ST_TabJc
  precedent — Strict-only start/end excluded), anything else refuses **OOX-E-089**,
  unknown table refuses OOX-E-081; merge semantics like `docx_set_cell_props`;
  rides the existing DOCX `tables` Write row (no matrix change).
  **B6** — new op `docx_add_nested_table{table,row,col,rows,cols,data?}` (the
  `_Cell.add_table` surface; cell-addressing form keeps `docx_add_table`'s
  paragraph-anchor machinery untouched; GP-E-012 whitelist 1:1) appends a real
  `w:tbl` inside the target `w:tc` after its paragraphs + the bare trailing
  paragraph (the python-docx serialization `</w:tbl><w:p/></w:tc>`, verified
  live), outer grid untouched. The whole-tree addressing this required landed for
  ALL table ops: `find_table_target_mut` (+`marked_table_path`/`table_text_path`/
  `navigate_table_path_mut`) replaces the top-level-only body search — marker
  pass first globally, then pre-order text/occ (`w:tbl` counted BEFORE the tables
  nested inside it, the same order `walk_ir_items` and the reader enumerate; flat
  documents enumerate identically, and no corpus fixture carries a nested table —
  goldens cannot drift); returns (node, depth) so depth-scoped refusals are
  honest: ONE nesting level is the supported class, nested-in-nested refuses
  **OOX-E-106** (new code, diag-registered), out-of-range cell refuses OOX-E-002,
  unknown table OOX-E-081. Reader/discoverability completion in the same landing:
  the CLI tagged tree (`section_item_to_tagged`) now recurses `cell.contents`, so
  `inspect --ids` lists nested tables AND in-cell paragraphs (kind/path additive;
  every consumer filters by kind; the three committed docx golden fixtures carry
  no tables — `element_kinds` counts untouched, goldens re-run 12/12) — the two
  id schemes finally agree with the writer's IrIndex. ODF refuses both new
  variants honestly (patch-executor catch-all, ODF-E-020 class; no code change);
  `PINNED_VARIANT_COUNT` 81→83; both ops joined the W9 `OP_ROUTES` net.
  **B8** — `docx_add_comment` gains `runs: Option<Vec<RichRun>>` mirroring
  `docx_set_table_cell{runs}`: non-empty REPLACES `text` (the documented
  precedence rule), empty refuses **OOX-E-101**, one `w:r` per run in ECMA CT_RPr
  order; MCP `add_comment` untouched, no schema bump; other writers pass
  `runs: None`. New tests: adapters-ooxml lib +11 (4 B5, 4 B6/addressing,
  3 B8), capability_guard probes folded into the docx_write_tables/comments
  probe fns (7/0), cli +1 (`test_collect_ids_cell_contents`);
  pyoracle test_wave_b_final.py +6 + test_write_parity.py +2 (load-asserted).
  Live probes green for all three (`/tmp/opencode/b-final/probe_b{5,6,8}.py`).
  Gates re-run green: fmt clean, clippy clean, parity_gate 9/9 at matrix 92↔92,
  goldens 12/12 (DEBUG binary); measured lib 3 087 / 0 / 2, all-targets
  3 790 / 0 / 3 non-doctest (3 793 / 0 / 4 with doctests), pyoracle 349 / 0,
  adapters-ooxml all-targets 1 046 / 0, cli 257 / 0 / 1. Release binary rebuilt
  2026-12-31 after B-final; release-pinned re-runs green — pyoracle 349 / 0 with the
  release STICHOS_BIN and goldens 12/12 (release, script's preferred binary). Nothing committed (repo
  convention).
- **T1-advanced track status:** §26.5 remediation items 1–7 landed and lead-verified 2026-11-29
  (commits `0035e44`…`e4a8f4c`): all writes byte-visible (openpyxl/python-docx/python-pptx probes),
  readers surface comments/revisions/drawings+media/hyperlinks/Sheet.*, capability matrix measured
  with both-direction guards, corpus net can fail (sweeps + bidirectional gap registry).
  **G-G (track exit) MET 2026-11-29**: the 37-commit batch landed on `main` via PR #19
  (rebase) plus follow-ups #20–#23, `parity.yml` ran green on a runner (46251927240;
  confirmation 46290640106), and the final independent re-verification (audit subagent +
  lead runtime probes, plan §28) found and fixed two real defects (cli fidelity-budget
  formula; golden bless leak). Grounded record: `docs/t1-advanced-plan.md` §§26–28.
- Version 0.3.0 bumped in-tree 2026-12-13 (W10; tag/publish pending owner action per
  `docs/release-playbook.md` — `v0.2.2` is the last published tag); repo public (flipped 2026-10-17).
