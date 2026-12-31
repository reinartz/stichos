# 06 — Re-verification: python-pptx 1.0.2 ↔ stichos PPTX surface (2026-12-27)

Independent verification auditor. **No repo file modified except this report; nothing committed.**
Date: 2026-12-27. Repo: `/localdata/workspace/stichos` (dirty tree, uncommitted Waves A–D + T1–T11 work).
Binary: `/localdata/workspace/stichos/target/debug/stichos` — freshness independently re-proven
(`cargo build` → "Finished … in 0.24s", a no-op, so the binary matches the tree).
Reference: python-pptx **1.0.2** installed for `python3` 3.15.3
(`/home/orei/.local/lib/python3.15/site-packages/pptx`, `pptx.__version__ == 1.0.2`).
Scratch (all probe artifacts): `/tmp/opencode/reverify/pptx/` — probe scripts
(`introspect.py`, `build_fixtures.py`, `read_probes.py`, `create_probes.py`, `edit_probes.py`,
`chart_create_probes.py`, `mcp_probe.py`), fixtures (`pp-fix2.pptx`, `pp-charts2.pptx`,
`pp-base.pptx`, `pp-br.pptx`, `pp-cell-link.pptx`, `pp-one.pptx`, `pp-ir.json`),
ground truth (`ground_truth.json`, `pp-api2.json`), and per-probe outputs.

Method: API introspection of the installed python-pptx 1.0.2 (73 `XL_CHART_TYPE` members,
`dir()` over 40+ public classes → `pp-api2.json`); every blocker/major/minor finding of the
2026-12-13 audit (`03-python-pptx.md`) re-tested against the fresh binary with live probes;
probe decks built with python-pptx, results read back with python-pptx 1.0.2; unknown-field,
exit-code, and MCP-boundary sweeps; optional gate re-runs. 150+ probe commands total.

---

## 1. Verdict

| Surface | Verdict (2026-12-27) | One-line basis |
|---|---|---|
| **Analysis (read)** | **achieved-with-limits** | All 43 read probes pass: run fonts/colors (incl. schemeClr→accent resolution), paragraph/run structure, `<a:br>`, placeholder idx+type, slide→layout link, table grid/style/flags/cell text, notes text, core props, slide size in pt, theme fonts+accents, masters block, hyperlinks, chart data (type/grouping/series/categories/values/title/legend/scatter xVal + embedded workbook). Limits: placeholder inherited geometry, rotation/crop, bullet read-back, cell-run hyperlinks, image bytes, chart-frame geometry are still not surfaced; group children flattened (no container). |
| **Creation** | **achieved-with-limits** | The 2026 **BLOCKER is dead**: `create --source-type presentation --format pptx` output loads in python-pptx (deep walk), passes `stichos validate` (ok, 0 problems), correct rels namespace, sldSz, master clrMap with scheme-color values, CT-covered parts; template carry walks all 11 layouts + rels. Limits: IR slide `notes` silently dropped at create; `tableStyles.xml` not carried (module doc says it is); canvas-size/decor carry semantics documented. |
| **Editing** | **achieved-with-limits** | All re-tested write ops function with python-pptx read-back (slide add/delete/duplicate/move, chart-slide delete, shapes, rich runs, tables + style GUID + col widths, cell props, paragraph props + bullets + table-cell addressing, crop, notes, geometry+rotation, hyperlink, xml_patch, script); refusals honest with correct codes; zip dedup-clean; chart cascade precise. Limits: MCP `apply_patch` boundary bug (below), generic text edit id hole, unknown-field swallow, exit-code 0, same-batch mis-target footgun. |

The 2026-12-13 audit's verdict ("Read PARTIAL / Creation NOT ACHIEVED / Edit ACHIEVED-WITH-LIMITS")
is **superseded**: every blocker and every major finding was re-tested and is fixed on today's
binary, with the exceptions and new findings listed in §4/§5.

---

## 2. Fixed-defect confirmations (hypotheses from `03-python-pptx.md` → today's evidence)

Probe IDs refer to the scripts in `/tmp/opencode/reverify/pptx/`. Every "PASS" was re-observed
today; details in §7 (probe log).

| # | 2026 finding | Today's status | Evidence (probe → result) |
|---|---|---|---|
| F1 | **G1/V2 BLOCKER**: create output unloadable (wrong rels ns, orphan layout/master/theme, no sldSz, dangling rIds, clrMap ns-URIs), CLI reported success | **FIXED** | `create_probes.py` C1a–C2n: exit 0; blob in `store_root/blobs`; python-pptx deep-walk OK (2 slides, title text, layouts walkable, 4:3 canvas 9144000×6858000); `stichos validate` **ok=true, 0 problems**; `ppt/_rels/presentation.xml.rels` root ns = `package/2006/relationships`; slide1 rels → slideLayout; `sldSz` present; `slideMaster1.xml` carries `<p:clrMap bg1="lt1" … accent1="accent1" …>` (scheme-color NAME values, schema-valid); no dangling rIds. Geometry ×12700 EMU exact (36 pt → 457200 EMU). |
| F2 | G1/C4 template carry cosmetic (3 part bytes, no rels, no extra layouts) | **FIXED** (with one residual, N7) | C3a–C3g: `create --template pp-fix2.pptx` → all 11 `slideLayout*.xml` + all `slideLayouts/_rels/*.rels` + master rels + theme carried byte-identical; python-pptx deep walk resolves 11 layouts; validate ok. (Residual: `ppt/tableStyles.xml` NOT carried — see N7.) |
| F3 | G3/A8 geometry units (inches labelled pt; read→write round-trip shrinks 72×) | **FIXED** | R1e: `slide_size` = 959.976×540 pt for a 13.333×7.5 in deck (EMU÷12700 — exact). R2k/R7b: 0.5 in textbox → `x_pt 36.0`, `bbox_pt [36.0, 468.0, 288.0, 36.0]` (python-pptx ground truth 36/468/288/36 pt). C2e: create emits `x_pt × 12700` EMU. E8a–c: `set_shape_props x_pt 100` → 1 270 000 EMU; size preserved on round-trip; rotation 45.0 read back. |
| F4 | G2/E22 silent-accept catch-all (`add_hyperlink` etc. → accepted=true, nothing changed, zero diagnostics) | **FIXED** | E14 sweep on pptx: `set_freeze_pane`, `set_cell_style`, `set_auto_filter`, `set_cell_hyperlink`, `docx_set_para_props`, `add_sheet` → **accepted=false, sole code `OOX-E-080`** ("not routable to the pptx format — refusing a silent no-op"), **no output file written**; `set_cell_value` → accepted=false with warning code `OOX-W-024` ("SetCellValue not applicable to pptx"); `add_hyperlink` with unknown target → accepted=false `OOX-E-081`. E22's silent skip is dead. |
| F5 | E22 `add_hyperlink` silent skip | **FIXED (routed, C3)** | E11: `add_hyperlink{elem:"LinkBox", target}` → accepted=true, `changed_parts = [ppt/slides/slide1.xml, ppt/slides/_rels/slide1.xml.rels]`; python-pptx reads `run.hyperlink.address == target`; `hlinkClick` at the rPr slot with `r:id`; validate ok. |
| F6 | G4/R20 chart read opaque | **FIXED (B4/T5)** | R5a–R5f on `pp-fix2`: `type barChart`, `grouping clustered`, `bar_dir col`, series West/East with values, categories Q1–Q4, title "Quarterly Sales", legend present pos b, slide_index 2, embedded workbook parsed (`ppt/embeddings/Microsoft_Excel_Sheet1.xlsx`, Sheet1, cells match openpyxl ground truth). R6a–R6d on `pp-charts2`: barChart/pieChart/lineChart/scatterChart typed; scatter series carries `x_values [1,2,3,4]` + values. |
| F7 | G6/W2b chart-bearing slides undeletable | **FIXED (V12)** | E2b: delete chart slide on `pp-fix2` → accepted; `ppt/charts/chart1.xml` + embedding cascaded away, picture slide's media intact, zip clean, validate ok, python-pptx loads (3 slides). E2c on `pp-charts2`: delete the scatter slide → chart4 + its embedding gone; chart1/2/3 + 3 embeddings remain; validate ok (5× W-027 warnings only). |
| F8 | G5 read-surface gaps (R5–R23) | **FIXED to B2/T5/T6/T10 scope** | 43/43 read probes (§7 R-block): fonts, sizes, bold/italic/underline-capable run props, colors incl. schemeClr→`4F81BD` accent resolution, paragraph structure + level, `<a:br>` → `line_break: true` run + flat `\n`, placeholder idx 1 + types ctrTitle/subTitle/title, slide→layout {name, part_uri}, table `col_widths_pt [172.8, 342.0, 342.0]` + `style_id {5C22544A-…}` + first_row/band_row + per-cell grid, notes text, core props (title/creator/revision/subject…), slide size pt, theme fonts + 6 accents, masters block, hyperlink `{rid, target}`. |
| F9 | G7 no chart CREATE | **FIXED (C7a/C7b)** | chart_create_probes: one batch of 8 families → python-pptx reads back BAR_CLUSTERED(+title+legend+series+cats), LINE_MARKERS, PIE, AREA_STACKED_100, DOUGHNUT, RADAR_FILLED, XY_SCATTER_LINES (x/y), BUBBLE (bubble sizes via XML); validate ok. Refusals: `surface`, `stock_hlc`, `cone_clustered` → sole code `OOX-E-098`; length mismatch → OOX-E-098, atomic (no output). §13's 32/41 split re-confirmed by spot checks (full 73-member sweep is §13's record; not re-run). |
| F10 | G8/W12/W13/W16 table write gaps | **PARTIALLY FIXED (C5; cell merge/split still absent)** | E6 (separate batches): `pptx_set_table_props` → col widths `[2194560, 4343400, 4343400]` EMU read back through `columns[i].width`; tableStyleId GUID written (`<a:tableStyleId>{5C22544A-…}</a:tableStyleId>`); `band_row:false` removes `horz_banding`. E6d–f: `pptx_set_paragraph_props{table_row,table_col,paragraph_index}` → cell paragraph level 1 + CENTER + `<a:buChar char="•"/>` at the pPr slot (T9). E7: `pptx_set_table_cell_props` fill/valign/margins/run props all read back. Cell merge/split: still NO op (python-pptx 1.0.2 `_Cell.merge`/`split` exist — re-verified in API dump). |
| F11 | G9/W9 paragraph-level write | **FIXED (C5/T9)** | E6: level 1, alignment CENTER; bullet_char written; (line-spacing not re-probed live — covered by C5 oracles). |
| F12 | G10 theme/slide_size matrix under-claim | **FIXED (B5)** | support-matrix rows `theme: Read`, `slide_size: Read` with corrected rationale (support-matrix.md:125–127); both directions guarded (B5 record §9.2). |
| F13 | G11 op-coverage net hole (3 legacy wires) | **FIXED (B5)** | §9.2 B5: `set_slide_notes`, `set_table_cell_text`, `insert_picture` added to the net (54 routes, two-way green). Not independently re-probed (trust + gate). |
| F14 | G13 CLI exit code 0 on refusals | **STILL OPEN** | E15: executor refusals (bad slide id, move 99, bad layout_ref, crop 1.5, OOX-E-058 last-slide, OOX-E-080/081) → **exit 0 in JSON AND plain mode** (plain prints `apply: failed` + code lines but rc=0). Serde-level errors (unknown op, missing field, wrong type) exit 1. Matches the docx (04) and xlsx (05) re-verification records. |
| F15 | G14 preview default semantics | **PARTIALLY OPEN** | CLI `apply` now defaults to a committed direct edit and the help text says so (A9); MCP `edit_text`/`apply_patch` still default to **dry-run preview** with a success-shaped response (`accepted=true, output_path=null`) — see N8/N2. |
| F16 | G15 CSV/TSV export empty for pptx | **STILL OPEN** (create side landed by A3, 2026-12-30) | `inspect pp-fix2.pptx --output-format csv` → `# budget: rows_total=0 rows_emitted=0 truncated=false` (silent empty; tsv same). **2026-12-30 amendment (workplan A3):** the csv/tsv→pptx CREATE path no longer exists as a gap — `create --format pptx --source-type csv|markdown-table` now maps the source to a slide table (python-pptx `GraphicFrame.table` read-back green). The pre-A3 create path was also never silent: it refused CLI-E-001. THIS row's export finding (the `inspect --output-format csv/tsv` read surface) is unchanged and stays open. |
| F17 | G16/W22 core-props edit | **FIXED (C2)** | `set_core_props` is in the op inventory (serde error list, patch.rs:1748 region) and support-matrix rows ReadWrite ×3; create `--title/--creator` read back by python-pptx (C4a/b: "C4 Title"/"C4 Author"). `set_core_props` not live-probed on pptx (docx/xlsx auditors + C2 oracles cover the shared route). |
| F18 | E15–E21 invalid-op refusals | **CONFIRMED (honest, atomic)** | E15.0–3 + E15.4(last-slide → `OOX-E-058` on a 1-slide deck) + E15.5(unknown op → serde error, full op list — 81 variants counted today): all accepted=false, no output file, correct codes. |
| F19 | E13/G12 same-batch mis-target | **FIXED (A2, 2026-12-30)** (N5) | E17b on `pp-fix2` (4 slides): `duplicate_slide 0` + `move_slide "4"→0` → accepted=true, only W-027 warnings, **no fallback warning diagnostic**; final order = [picture slide (moved), title, table, chart, duplicate] — the move silently resolved "4" to the part-name fallback (slide4.xml), not the duplicate. Same class as the original E13. — A2 closed it: sequential recompute after each same-batch slide mutation + OOX-W-401 / OOX-E-104 / OOX-E-105 honesty net (N5 amendment). |
| F20 | W2b duplicate_slide notes exclusion | **CONFIRMED (documented limit)** | E3b: duplicate of the notes slide has NO notes (`has_notes_slide=False`). |
| F21 | R26/R27 sections/comments absent from python-pptx | **RE-CONFIRMED (parity-neutral)** | API dump: no `sections` on Presentation, no `comments` on Slide. |
| F22 | T5/T6/T9/T10 (tranche pptx items) | **CONFIRMED** | T5: embedded-workbook parse + scatter xVal (R5f/R6b). T6: masters block (multi-master corpus fixture → 2 masters, 11+1 layouts, matching python-pptx `len(slide_masters)`/layout count); placeholder `type`; `<a:br>` line_break (R-block). T9: bullet write + table-cell paragraph addressing (E6). T10: hyperlink read (R2j) — python-pptx run.hyperlink.address readable after a stichos write (E11a) and vice versa (python-pptx-created hyperlink read by stichos). |
| F23 | §14.5 pptx-flagged open items | **CONFIRMED STILL OPEN** (§4.4) | (a) read surface lacks bullet fields — verified: zero bullet keys anywhere in `surface.pptx` even on a deck whose cell paragraphs carry `<a:buChar>`; (b) table-cell hyperlinks not surfaced — python-pptx reads `cell run.hyperlink.address = "https://example.com/cell-link"`, stichos flat cell text is `"m1linked"` (runs joined, no run nodes, no hyperlink); (c) hlinkHover — parity-neutral (see §4.4). |

---

## 3. Optional gate re-runs (today, from `/localdata/workspace/stichos`)

| Command | Result |
|---|---|
| `cargo build` | no-op, 0.24s → binary matches tree |
| `cargo test -p adapters-ooxml --test capability_guard` | **4 passed / 0 failed** |
| `cargo test -p adapters-ooxml --test pptx_write_correctness` | **36 passed / 0 failed** |
| `cargo test -p adapters-ooxml --test pptx_w5_shape_table_text` | **42 passed / 0 failed** |
| `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -k pptx -q` | **89 passed**, 188 deselected (8.2s) |

(Full workspace suite NOT re-run — the lead already measured 2 986 / 0 / 2 ignored.)

---

## 4. New findings (ranked)

### N1 — MAJOR (honesty, format-agnostic): MCP `apply_patch` silently swallows object-typed ops and reports success
The tool spec types `ops` as `StringArray` (spec.rs:234). The MCP handler collects **only string
elements** from the array and silently drops everything else:

`crates/cli/src/main.rs:2049–2058`:
```rust
let ops = args["ops"].as_array()…?
    .iter()
    .filter_map(|v| v.as_str().map(String::from))   // object elements vanish here
    .collect::<Vec<_>>();
```
Live probes (stdio JSON-RPC, `tools/call apply_patch`, `dry_run:false`):
- pptx: `ops=[{"op":"pptx_add_slide","layout_ref":…}]` → **accepted=true, success=true, output file written, changed_parts=[], 40 unchanged parts, only W-027 warnings — and the output has the SAME slide count** (add_slide produced nothing; delete_slide left 2 slides; docx `replace_text` likewise changed nothing).
- The correct-on-the-wire alternative (array of JSON *strings*) is honestly refused at serde ("invalid type: string … expected internally tagged enum PatchOp"), and a bare string is refused ("missing required field: ops (array of JSON strings)") — so **there is no working `ops` encoding**: the only shape that parses without error is the one that silently applies nothing.
- Net effect: an MCP client that passes the natural JSON form gets a success-shaped response, a written (re-serialized, byte-different) file, and **no diagnostic naming the dropped ops**. This is the A1 "silent-accept" class resurrected at the MCP boundary, and the exact `OOX-E-082` class ("registered but emitted nowhere"). Root cause is format-agnostic (verified on pptx AND docx) — other auditors' scopes.

Suggested fix: parse each element as a JSON value → `serde_json::from_value::<PatchOp>`; refuse (or warn per dropped element) when an element is neither a string encoding a PatchOp nor a PatchOp object.

### N2 — MAJOR (pptx interop): the generic text-edit route cannot address ANY inspect-emitted pptx id; its preview masks the failure
- `replace_text` (CLI) and MCP `edit_text` on pptx → **`OOX-E-081` "Element 'id-…' not found in the target part"** for BOTH id systems stichos itself emits: the `--detail full` surface shape id (`id-17e842a65894`, title placeholder) AND the `--ids` tagged-tree id (`id-6adf01eb0412`). Route exists (`pptx_writer.rs:7655–7678` → `find_element_span`) — the id derivation simply differs from inspect's; there is no pptx analogue of the xlsx A11 id-index for this route.
- Cross-check: the same op + same id pattern **works on docx** (accepted=true) — pptx-specific hole.
- The dedicated pptx routes DO resolve inspect ids: `pptx_add_run_text{shape_id:"id-17e842a65894"}` → accepted, text replaced (probe art.txt); `pptx_set_table_props`/`pptx_set_paragraph_props` resolved `id-31f5238307a1` (E6). So the hole is confined to ReplaceText/Insert/Delete span routing.
- The MCP `edit_text` dry-run preview says `GP-I-001 "Dry-run: 1 ops would modify 0 parts (55 in package)"` with accepted=true — it neither applies nor flags the unresolvable id (the "preview undercounts" class, confirmed on pptx).

Workaround that works: `pptx_add_run_text {replace:true}` / `set_slide_text` / `set_table_cell_text` (all verified).

### N3 — MAJOR-carried (honesty): unknown payload fields are silently swallowed on pptx ops
`PatchOp` variants use serde defaults without `deny_unknown_fields`; misspelled/extra keys vanish with **no diagnostic naming them** (the xlsx re-verify's N2 class, unmitigated on pptx):
- `pptx_add_shape` with `widht_pt`/`heigth_pt`/`bogus_extra` → accepted=true, output written; the shape materialized **without width/height** (typo'd geometry silently lost).
- `set_slide_notes` with `notez`/`bogus_extra` → accepted=true, no diagnostic.
- `pptx_add_table` with `rowz`/`bogus_extra` → accepted=true.
- `pptx_add_chart` with `seriez`/`totally_unknown` next to a valid payload → accepted=true (C7b-6/7: no diagnostic mentions the ignored keys).
- Partial mitigation observed elsewhere (`set_core_props` refuses all-unknown payloads per the xlsx audit) did not appear on the probed pptx ops.
Suggested fix (same as 04/05): warn (registry code) or `deny_unknown_fields` per variant.

### N4 — MODERATE-carried: `apply` refusal exit code 0 (both modes)
Executor-level refusals exit 0 in JSON and plain mode (plain mode prints `apply: failed` + code lines); serde-level errors exit 1. Identical to 04/05 records; pipelines can't detect failure. (E15 evidence table in §7.)

### N5 — MODERATE-carried (G12): same-batch ordinal→part-name fallback still silently mis-targets
E17b (§2 F19): `duplicate_slide 0` + `move_slide "4"→0` moved the *picture* slide (part-name fallback) instead of the duplicate; accepted=true with **no** diagnostic about the fallback resolution (the suggested G12 warning was never added). The refusal message in the 2-slide case ("tried sldIdLst ordinal, slideN part name, and IR element id", `OOX-E-040`) shows the resolution order is documented-in-code but not surfaced on success.

**Amendment (2026-12-30, workplan A2) — FIXED.** The executor now re-derives the ordinal→part
mapping after EACH slide-structurally-relevant mutation in the batch (duplicate/delete/move/add
— sequential semantics: a python-pptx-style batch user's later ordinals address the
post-mutation deck); id-… targets keep mapping through the batch-start deck (content
addresses). Chosen semantics: recompute (the workplan's preferred option), not
refuse-when-ambiguous, with an honesty net over the residual snapshot paths: an out-of-range
ordinal that resolves via the slideN part-name fallback against the batch-start part map warns
**OOX-W-401**; a target resolving to a slide part an earlier op deleted refuses **OOX-E-104**
(never a silently discarded ghost edit); a part-level op addressing a slide the batch created
refuses **OOX-E-105** (batch-created slide bytes are queued for commit — chain batches, the
other documented W5 limit). All-or-nothing discipline intact (refusals exit 1, no output).
Live re-probe on a python-pptx 1.0.2-created 3-slide deck: `duplicate_slide 0` +
`move_slide "3"→0` now moves the duplicate (order Intro-copy, Intro, Agenda, Details); the
pre-fix release binary's counterfactual moved *Details* silently — the E17b shape confirmed
then closed. Regression: `pptx_w5_slide_lifecycle.rs` 31 → 38.

### N6 — MINOR (creation): IR slide `notes` are silently dropped at create
The pyoracle PRESENTATION_IR carries `"notes": "created notes"`; the created package has no notesSlide part and slide1's rels contain only the layout relationship. create_pptx.rs:528 documents "no notes parts are emitted at create time" — but the IR field's silent drop has no diagnostic. (No repo doc claims notes carry; python-pptx can create notes.)

### N7 — MINOR (creation/template): `tableStyles.xml` is not carried, contradicting the module doc
`create --template pp-fix2.pptx` output has no `ppt/tableStyles.xml` (probe C3d/C3h: part absent). Root cause: the carry BFS seeds at the slide MASTER (`template_carryover.rs:44–103`); tableStyles is referenced from `ppt/_rels/presentation.xml.rels`, which is rebuilt fresh. The module doc (template_carryover.rs:16–18) claims the closure includes "**table styles** … on the way" — inaccurate for standard files. Loadability unaffected (C3e/f/g pass); cosmetic only (a later-added table renders unstyled — and stichos's own `pptx_add_table` deliberately writes no styleId).

### N8 — MINOR (MCP): `dry_run` handler default contradicts the tool spec
Handler `args["dry_run"].as_bool().unwrap_or(true)` (main.rs:2061, and identically at :2094/:2120 for the edit_* tools) vs spec.rs:249 which documents apply_patch's `dry_run` as "default false". An MCP caller that omits `dry_run` gets a preview while the spec says a commit. (edit_* tools are documented preview-default — that part matches Phase-6 legacy.)

### N9 — MINOR (cosmetic, carried): `script` JSON echoes `operations_used: 1000000`
Confirmed on today's binary: a successful 2-op script run reports `"operations_used": 1000000` (the `--max-ops` limit default, not the count). Same as 04 (#20) and 05 records.

### N10 — MINOR (carried): `inspect --output-format csv/tsv` silently emits 0 rows for pptx
`# budget: rows_total=0 rows_emitted=0` (G15 unchanged).

**2026-12-30 amendment (workplan A3 landed):** A3's stated create-side premise
("CSV/TSV create for pptx silently produces 0 rows") was probed on the fresh
debug binary and did NOT reproduce — `create --format pptx --source-type csv`
refused loudly with `CLI-E-001: unsupported combination` (exit 1) on both the
CLI and MCP surfaces, and the native pptx create path never produced a
0-row deck. A3 therefore landed its PREFERRED route: the mapping.
`create --format pptx --source-type csv|markdown-table` now routes the W2
table import into the native pptx writer — one slide per sheet, the sheet
grid as a real DrawingML table (`a:tbl` inside a `p:graphicFrame`,
python-pptx `GraphicFrame.table` readable: 3-row CSV → rows 3 × cols 2,
header row first with `firstRow="1"`, cell texts verbatim, deck validates
clean), the field delimiter is sniffed comma vs tab from the first line (one
sniff shared by the xlsx/ods/pptx routes — a tab-only source no longer
collapses to one column), and empty/whitespace input refuses `ENG-E-021`
(exit 1, never a silent empty deck). The `spreadsheet` JSON IR stays
xlsx/ods-only. THIS finding — the `inspect --output-format csv/tsv` EXPORT
read surface emitting `rows_total=0` for a deck that carries tables — remains
open, unchanged (the `--export <file>.csv` path already refuses honestly with
CLI-E-001; only the stdout `--output-format csv/tsv` path is silent).

### N11 — MINOR (read): placeholder inherited geometry not surfaced
python-pptx returns layout-inherited effective geometry for slide placeholders (probe: idx 0 → left 685800 EMU = 54 pt); stichos's `surface.pptx` emits no x_pt/y_pt/width_pt/height_pt keys for placeholder shapes (only explicit-xfrm non-placeholder shapes). Same class as the 2026 R9 pic/table/chart-frame gap (chart graphicFrames still emit no geometry).

### N12 — MINOR (read): `rotation` and picture `crop_*` are writable but not readable
`surface.pptx` has no rotation/crop keys anywhere (probe sweep over the export); python-pptx 1.0.2 reads `shape.rotation` and `Picture.crop_left/right/top/bottom`. (`picture_crop` matrix row is Write — matrix-consistent, but read parity vs python-pptx is an under-delivery.)

### N13 — MINOR (ergonomics): scatter/bubble `pptx_add_chart` requires an explicit `"categories": []`
`categories: Vec<String>` is a required serde field (patch.rs:1755) even for the XY/bubble families; omitting it is a serde-level refusal (`missing field 'categories'`). Empty array works. Cosmetic wire wart (python-pptx's XyChartData has no categories concept).

### N14 — Parity-neutral nuance on §14.5's hlinkHover note
The tranche record says hlinkHover is unparsed with "no IR / python-pptx accessor". python-pptx 1.0.2's `ActionSetting` DOES have internal `hlinkHover` support (action.py:36–37, 165–167: `_hover` selects `a:hlinkClick` vs `a:hlinkHover`), but the only public entry is `shape.click_action` (hover=False) — **no public hover accessor**, so the parity-neutral conclusion stands; the parenthetical rationale is slightly stale.

### N15 — New parity-gap scan vs python-pptx 1.0.2 (no stichos equivalent; all minor, none claimed by the matrix)
- **Freeform creation**: `shapes.build_freeform()` + `add_line_segments`/`convert_to_shape` (verified in API dump) — no stichos op; xml_patch could hand-write `custGeom`.
- **Connector creation/wiring**: `shapes.add_connector` + `begin_connect/end_connect` — stichos reads the kind only (R4c re-confirmed: `{"kind": "connector"}`, no name/begin/end), no create/connect route.
- **OLE objects**: `GroupShapes.add_ole_object` exists in 1.0.2 — no stichos route.
- **Movie/video read**: `Movie.media_type`/`poster_frame` — stichos `--media` block is `null` for pptx (image bytes absent, R19 PARTIAL unchanged).
- **Group container**: python-pptx exposes `GroupShape.shapes`; stichos flattens children (R4a/R4b — children with correct geometry, no container node; z-order/group-create has no python-pptx API either → parity-neutral).
- **Layout manipulation / notes-master**: python-pptx `slide_layouts` (master-scoped) + `notes_master` — stichos surfaces masters[].layouts[] name/part_uri only (no layout placeholders — B2's documented deferral; R6 remains a gap, unchanged).
- Nothing here contradicts any matrix row (no row claims these); recorded as future-wave candidates.

---

## 5. Contradictions between repo claims and today's reality

| Claim (source) | Reality (probe) | Severity |
|---|---|---|
| `template_carryover.rs:16–18` module doc: closure carry-over includes "table styles … on the way" | `ppt/tableStyles.xml` NOT carried (C3d/C3h) | Minor (doc inaccuracy; no user-facing doc claims it) |
| MCP spec.rs:249: `apply_patch` `dry_run` "default false" | Handler defaults true (main.rs:2061) → omitting the flag gives a preview | Minor-Moderate (spec/handler mismatch) |
| support-matrix.md:254–265 Test Counts table ("measured 2026-12-20": lib 2 960, all-targets 3 568, pyoracle 251) | AGENTS.md's newer 2026-12-21 figures (2 986 / 3 616 / 277); my pptx-subset re-runs are consistent with the newer figures | Doc drift only (the matrix rows themselves are gate-generated and verified current — 87 rows, projection 87↔87) |
| §14.5 "(no IR / python-pptx accessor)" for hlinkHover | python-pptx 1.0.2 has internal support (action.py) but no public accessor | Nuance only |
| AGENTS.md / support-matrix "27 MCP tools" | Verified live: `tools/list` → 27 (names listed in §7 MCP probe) | Holds |
| support-matrix PPTX rows (15) | All 15 rows re-verified against behavior: shape_tree/placeholders/table_cells/notes/charts/hyperlinks/core_properties read directions live; slide_ops/shape_ops/tables/rich_text/picture_crop/raw_xml write routes live; theme/slide_size Read live | Holds |
| `create --help` route text ("finish to delete sample slides via PowerPoint COM") | `finish --delete-leading` pure-Rust verified 2026-12-13 (E4); not re-probed today (COM path out of scope) | n/a |

No other claim in AGENTS.md / support-matrix / the audit docs' pptx sections was found contradicted by today's probes. The 2026-12-13 audit's §5 G1–G16 list is now: G1, G2, G3, G4, G5, G6, G7, G9, G10, G11, G16 FIXED; G8 partially fixed (tableStyleId/col-widths/para-props landed; cell merge/split still has no op); G12, G13, G14 (MCP half), G15 STILL OPEN.

---

## 6. What was NOT re-tested (recorded for honesty)

- The full 73-member `XL_CHART_TYPE` two-direction sweep (§13's 2026-12-21 record stands; I re-verified 8 accepted families + 3 refused classes + the length-mismatch atomicity).
- `finish`/COM paths, `revert`/`journal`/`perf`/`diff` verbs on pptx (out of parity scope; verified in prior tracks).
- T5 multi-level categories (needs XML surgery to construct; T5's own oracle covers it).
- `set_core_props` on pptx live (shared route verified by C2 oracles + docx/xlsx auditors).
- LibreOffice render round-trips (out of parity scope per the original audit's Scenario 6 note).

---

## 7. Probe log (command → outcome, abridged)

Fixtures: `pp-fix2.pptx` (4 slides, 16:9: title+subtitle ph; body ph with 18pt bold #0070C0 run + level-2 14pt italic + accent1 scheme run; hyperlink textbox at 0.5/6.5 in; 3×3 table, default GUID + col widths 2.4/4.75/4.75 in + firstRow/bandRow; group + connector; notes; picture crop 0.1/0.05; core props title/author/revision=7), `pp-charts2.pptx` (bar + pie / line / XY-scatter slides), `pp-base.pptx` (2 slides), `pp-br.pptx` (a:br), `pp-cell-link.pptx` (table-cell run hyperlink), `pp-one.pptx` (1 slide), `pp-ir.json` (pyoracle PRESENTATION_IR).

| ID | Command (abridged) | Outcome |
|---|---|---|
| INTRO | `introspect.py` → `pp-api2.json` | 73 XL_CHART_TYPE members; sections/comments absent (parity-neutral); `_Cell.merge/split` present; FreeformBuilder/GroupShapes(add_ole_object, build_freeform)/Movie present |
| R1–R8 | `read_probes.py` (`inspect -j --detail full --export`) | 43/43 PASS after probe fixes (R7b detection artifact): core props ×4, slide size pt, masters 1/11, theme fonts+accents, run props ×3, para level, scheme→4F81BD, 3 paragraphs (not space-joined), ph idx+type ×3, layout link exact, hyperlink target, geometry 36/468/288, col widths pt, style GUID, flags, cell grid, group kids flattened w/ geometry, connector kind-only, notes ×2, chart type/grouping/series/cats/title/legend/slide_index/embedded workbook, charts2 4 types + scatter x_values + line grouping, bboxes [36,468,288,36]+[72,360,144,72], validate ok ×3 |
| C1–C5 | `create_probes.py` | 26/28 PASS (2 = the tableStyles finding): create loads deep-walk ✓ 2 slides ✓ title ✓ layouts ≥1 ✓ geometry×12700 ✓ 4:3 ✓ validate ok ✓ rels ns ✓ parts ✓ sldSz ✓ clrMap (master, scheme-color names) ✓ slide layout rel ✓ metadata flags → python-pptx reads "C4 Title"/"C4 Author" ✓ markdown→pptx refuses CLI-E-001 ✓; template: 11 layouts + rels ✓ loads ✓ validate ✓; tableStyles absent (N7); notes absent (N6) |
| E1 | `pptx_add_slide{layout_ref slideLayout2.xml, position 1}` | 3 slides; layout name "Title and Content"; validate ok; zip clean |
| E2/E2b/E2c | `pptx_delete_slide` (title/chart slide/scatter slide) | 3 remain; title gone; chart slide ACCEPTED (V12): chart1+embedding cascaded, media intact, validate ok, zip clean, loads; charts2: chart4 family gone, 3 remain |
| E3/E3b | duplicate + move; dup of notes slide | accepted, 3 slides, zip clean, validate ok; dup has NO notes (limit) |
| E4/E4b | `pptx_add_shape` textbox runs + autoshape ellipse | run 18pt bold Arial #0070C0; fill FFFF00; x=100pt→1270000 EMU; OVAL read back |
| E5 | `pptx_add_run_text{replace}` into "Title 1" | placeholder text replaced, bold 20pt #E2483A |
| E6 | add_table → set_table_props → set_paragraph_props (separate batches) | widths [2194560,4343400,4343400]; GUID `{5C22544A-…}`; banding off; cell para lvl 1 + CENTER + buChar "•" (T9); validate ok |
| E7 | `pptx_set_table_cell_props` r1c1 | fill FFC000, valign MIDDLE, 13pt bold italic #101A2E |
| E8 | `set_shape_props` LinkBox | x=1270000 EMU, rotation 45.0, size preserved, fill 00B050 |
| E9 | `pptx_set_picture_crop` 0.25/0.1 | python-pptx crop_left 0.25 / crop_right 0.1 |
| E10 | `set_slide_notes` | "Edited notes AUDIT-99" read back |
| E11 | `add_hyperlink{elem:"LinkBox"}` | accepted+success; python-pptx address read back; rels + hlinkClick@rPr; validate ok |
| E12 | `xml_patch` set_attr //p:sldSz | slide size 9144000×6858000; loads |
| E13 | `script e13.rhai --doc pp-base.pptx` | success=true; 3 slides; layout "Vertical Title and Text"; `operations_used: 1000000` echo (N9) |
| E14 | 7 xlsx/docx-only ops on pptx | all accepted=false: OOX-E-080 ×6 (freeze/cell_style/auto_filter/cell_hyperlink/docx_set_para_props/add_sheet), OOX-E-081 (hyperlink unknown id), OOX-W-024-class (set_cell_value); no output files; A1 class dead |
| E15 | 6 invalid ops ×2 modes | all accepted=false + no output + codes OOX-E-040/059/057/072/058; **exit 0 both modes** (N4); unknown op → serde exit 1 with the full op list (81 variants counted on today's binary; the docx audit's "89" was its own snapshot's count) |
| E16 | unknown-field sweep ×4 | add_shape/notes/table → accepted + swallowed, no field named (N3); add_chart valid-payload + bogus fields → accepted, swallowed (C7b-6/7); add_chart bogus type → OOX-E-098 honest |
| E17 | dup+move "4"→0 on 4-slide deck | accepted; moved the part-name-fallback slide (picture), not the duplicate; no fallback warning (N5) |
| C7 | `chart_create_probes.py` + c7-batch.json | 8 families created; python-pptx types/series/cats/title/legend/xy/bubble read back; validate ok; surface/stock_hlc/cone refused OOX-E-098; length mismatch refused atomic; bogus fields swallowed; legend_position "b" → silently defaults RIGHT (documented default, pptx_writer.rs:2687–2697), "bottom" → BOTTOM |
| MCP | `mcp_probe.py` + follow-ups | tools/list=27; inspect_document full works; edit_text preview "0 parts" accepted=true + commit OOX-E-081 (N2); apply_patch object-ops swallowed pptx+docx (N1, main.rs:2051); array-of-strings honestly errors; single string errors; validate_package etc. untouched |
| GATES | §3 table | capability_guard 4/0; pptx_write_correctness 36/0; pptx_w5_shape_table_text 42/0; pyoracle pptx 89/0 |
| EXTRA | media/csv/a:br/cell-link/multi-master | media=null; csv rows_total=0 (N10); a:br → line_break:true + flat \n ✓; cell-run hyperlink absent from flat rows (F23b); multi-master → 2 masters 11+1 layouts == python-pptx |

---

## 8. Bottom line

The pptx surface the 2026-12-13 audit called broken is, on today's tree, functionally aligned with
python-pptx 1.0.2 for analysis, creation, and editing — every blocker/major from that audit was
re-tested and verified fixed with live read-backs, and the tranche items (T5/T6/T9/T10) plus the
C5/C7a/C7b surface hold. What separates today's verdict from "achieved" outright is a set of
honesty/interop warts rather than capability gaps: the MCP `apply_patch` op-swallowing boundary
bug (N1, format-agnostic, most severe), the pptx id-addressing hole for generic text edits (N2),
the unknown-field swallow class (N3), the refusal exit code (N4), the same-batch mis-target
footgun (N5), and the small creation/read limits (N6, N7, N11–N13). The capability matrix's 15
pptx rows substantiate against behavior; the only doc inaccuracies found are the
template-carryover module doc's tableStyles claim, the MCP dry_run default spec mismatch, a stale
test-count table in support-matrix.md, and a nuance in §14.5's hlinkHover rationale.
