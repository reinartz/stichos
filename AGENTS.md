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
| `adapters-odf` | ODF (odt, ods, odp), manifest, XML parsing, revision read/write, W6 ID-addressed patch executor (19 op routes, honest rejection ODF-E-020…023) + comment/style surfacing |
| `adapters-pdf` | PDF parsing (parser, text, form, annot, outline, metadata, qpdf), incremental annot write-back, redaction + form-fill write routes |
| `engines` | Render engine abstraction (libreoffice, pandoc, chromium, typst live; ms-office COM on Windows host via logon-agent model) |
| `lint` | Fidelity linting (budget, ssim, contrast, font, diff, cropper) |
| `stichos-mcp` | MCP protocol (jsonrpc, dispatch, server, session/review incl. text-layer routes, tools, transport, http, spec) |
| `cli` | `stichos` binary — 25 verbs (inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script, update, revisions, annots, form, review, open, sign, verify, validate, finish) |
| `adapters-ooxfuzz` | Fuzzing harness for OOXML adapters (dev-only) |

Engines are spawned subprocesses, never linked; zero hard external deps.

## Development

- `cargo test --workspace --lib --no-fail-fast` — all lib tests (**2 784 pass / 0 fail / 2 ignored**, measured 2026-12-11; use `--no-fail-fast` — without it cargo stops at the first crate and undercounts)
- `cargo test -p stichos-mcp --lib` — MCP protocol tests (93 pass / 0 fails)
- `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` — lint
- `tools/check-deps.sh` — dependency DAG enforcement (exits 0)
- `tools/phase*_gate.sh` — phase gates where available
- `tools/parity_gate.sh` — lib-parity release gate (W10): capability-matrix two-way
  projection (CAPABILITIES ↔ support-matrix.md), capability guards + op-coverage nets,
  pyoracle, corpus duplicate-part scan; exits 0 only when all nine sub-checks are green
- Engines spawned as subprocesses; no hard external dependencies.

## Current status

- Test counts (measured 2026-12-11, post-W9; re-verified identical 2026-12-13 post-W10): workspace lib **2 784 / 0 / 2 ignored** and
  workspace all-targets **3 314 / 0 / 3 ignored** (use `--no-fail-fast` — without it cargo stops
  at the first crate and undercounts), adapters-odf all-targets **471 / 0** (lib 457,
  capability_guard 4, real_corpus_apply 10), adapters-ooxml all-targets **785 / 0** (real_corpus_apply
  **100**, lib 441, xml_patch_w8 **16**, pptx_w5_shape_table_text **42**, pptx_w5_slide_lifecycle **31**, property 23,
  pptx_write 15, xlsx_write 43, xlsx_w4_edit_parity 26,
  xlsx_shift_property 11, docx_read_surfacing 9, lossless_suite 17, docx_write 7,
  capability_guard 4), adapters-pdf all-targets **207 / 0 / 2** (lib 196,
  capability_guard 5, real_corpus_apply 6 — re-measured 2026-12-13; the earlier
  "6 / 5" split did not match the source, which has 5 `#[test]` fns in
  capability_guard.rs and 6 in real_corpus_apply.rs), gp-core **737 / 0** all-targets
  (lib 734 + diag_registry 3), mcp **93 / 0**, cli **158 / 0 / 1 ignored** (package `stichos` is bin-only —
  its suite is invisible to `--lib` runs; includes script_doc_w8 **11**), oxfuzz **226 / 0**, pyoracle **115 / 0** (61 cross-check +
  4 PDF parity (pikepdf, W7) +
  50 write-parity: 7 docx W3 + 14 xlsx W4 + 9 pptx W5 + 12 ODF W6 + 8 W8 — stdlib-only
  plus pikepdf for the PDF tests, skipped when absent; odfpy banned GPLv2),
  goldens `run_goldens.sh --check` **12 / 12** (re-blessed 2026-12-13 for `rendered_by`
  0.3.0 + the W1 theme nodes the committed pptx goldens never carried; lib-parity-plan §16)
  (note: the script prefers `target/release/stichos` — rebuild release or pin `STICHOS_BIN` before
  trusting a run). Earlier "838/1", the 2026-11-27 "2 388 / 2 fail", the 2026-12-05 "2 407", the
  2026-12-07/08 + 2026-12-09-pre-W7 + 2026-12-11-pre-W8 figures, and the 2026-12-11-pre-W9 figures
  (3 313 / 784 / 114) are superseded (see §§27–28 and lib-parity-plan
  §§10–15).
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
   78-row matrix projected from the guarded `CAPABILITIES` constant + current-surface section
   (27 MCP tools / 25 CLI verbs / schema 1.8.0) + refreshed test counts; `docs/remaining-work.md`
   Track F status measured (F1–F4 ✅, F6 ✅ refusal-branch, F5/F7/F8 🟡 partial with exact open
   work), stale "still refused XNPV/XIRR" corrected, formula-test count refreshed (126→232).
   Recorded in plan §15.
   Grounded record:
   `docs/lib-parity-plan.md`
   §§W2–W9 + session logs (§§7–15).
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
