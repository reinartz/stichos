# lib-parity-plan — stichos vs python-docx / python-pptx / openpyxl

Status: **IN PROGRESS** (W1 completed 2026-12-01; W2–W3 completed 2026-12-05; W4 completed 2026-12-07;
W5 completed 2026-12-08; W6–W7 completed 2026-12-09; W8 completed 2026-12-11). Grounded in a live capability audit of the shipped
`stichos 0.2.2` binary (24 verbs, 24 MCP tools, `capability.rs` matrix, runtime probes over
`corpus/blobs`) and the APIs of python-docx 1.2.0, python-pptx 1.0.2, openpyxl 3.1.5.

Companion records: `docs/t1-advanced-plan.md` §§26–28 (ground truth for what is proven),
`crates/gp-core/src/capability.rs` (advertised matrix), `harness/pyoracle/` (python cross-check).

---

## 1. Purpose and stance

The three python libraries are the de-facto benchmark for programmatic Office analysis,
creation and editing. This plan:

1. states where stichos already matches or exceeds them (render/diff/journal/revisions/
   context-budget — the libs have none of these);
2. lists every lib capability stichos lacks or only stubs;
3. defines workstreams W0–W10 to close the gaps, each with acceptance criteria in the
   project's existing verification idiom (byte-visible probes, capability-matrix rows +
   guard tests, pyoracle write-oracle, corpus sweeps, gap registry).

Guardrails (do not violate):

- **INV-2 honesty**: never advertise a capability without a guard test; unimplemented ops
  must fail or be registry-listed gaps — never silently accepted (the ODF `vec![]` no-op
  anti-pattern in `adapters-odf/src/patch_executor.rs:307-336` is explicitly banned).
- Additive-only schema changes; new `PatchOp` variants are additive (`gp-core/src/patch.rs`).
- Engines stay subprocesses; no new hard external deps (D2/D4/D8).
- The python libs are **dev-only oracles** (like pyoracle today), never runtime deps.

Non-goals: VBA authoring, pivot-table authoring, XFA, ODF encryption, Word-comparable
rendering fidelity (D28/D29 unchanged).

---

## 2. Where stichos already leads

| Capability | libs | stichos |
|---|---|---|
| Render + visual layout QA (budget, lint boxes, region zoom) | none | `render/region/annotate`, engine ladder |
| Structural + visual diff, byte-level part diff | none | `diff` |
| Version journal, revert | none | `journal`, `revert` |
| Tracked-revision **accept/reject** (write) | read-mostly | `revisions accept/reject` OOXML+ODF |
| Create-as-revisions into an existing doc | none | `create --target` |
| PDF annotation read/resolve, PAdES sign | none | `annots`, `sign` |
| Token-budgeted, ID-addressed inspection for LLMs | none | C14 envelope, element IDs |
| Template-cloned creation (theme/masters carried) | manual copy trick | `create --template`, `.potx` rewrite |

---

## 3. Gap matrix (lib feature → stichos status)

Legend: ✅ parity · 🟡 partial · ❌ missing · 🐛 broken at runtime (2026-11-29 audit).

### 3.1 Cross-cutting

| Lib capability | stichos |
|---|---|
| lxml escape hatch (`el.append(any_xml)`, `add_previous`) | ✅ W8 `xml_patch` op (`set_attr`/`append_child`/`remove`, strict XPath subset, atomic + policy-gated + journaled + validated; OOXML docx/xlsx/pptx — ODF refuses ODF-E-020) + Rhai script `doc.xml_patch(...)` binding |
| Content-addressed round-trip safety | ✅ (libs lose nothing only because they keep the tree; stichos journals + byte diffs) |
| Reading style **names** per element | docx ✅ (resolved styles); xlsx ❌ (`style_name`/`number_format` never populated by reader); pptx ❌ |

### 3.2 python-docx

| Lib capability | stichos |
|---|---|
| Read paragraphs/runs/tables/sections, text | ✅ |
| Read run/paragraph formatting (font, size, bold, color), resolved style chain | ✅ `--styles` |
| Read styles dictionary (all paragraph/character/table styles) | 🟡 resolved styles emitted; full styles part not a queryable IR node set |
| Read comments + threaded/replied comments | ✅ replies/threads now modelled (W1.6) |
| Read footnotes/endnotes | ✅ (W1.5) |
| Read headers/footers content | ✅ (W1.5) |
| Read document properties | ✅ core+app |
| Read fields (fldSimple/fldChar) | ✅ |
| Read charts, SmartArt as data | ❌ (drawing/media census only) |
| Add paragraph / run / table / picture (new content, not replace) | ✅ `docx_add_paragraph` + rich `runs`, `docx_add_table`, `insert_picture` (W3) |
| Table cell text/props, merge/split, add row/col, widths, header row, alignment | ✅ `docx_set_table_cell`, `docx_set_cell_props`, `docx_merge_cells`/`split_cell`, `docx_add_row`/`col` (W3) |
| Sections: margins, size, orientation, columns; page break | ✅ `docx_set_section_props`, `docx_insert_break` page/column (W3) |
| Headers/footers edit (incl. first/even-page, different-first) | ✅ `docx_set_header_footer` variants default/first/even (W3) |
| Hyperlink edit | ✅ |
| Comment add ✅; reply/resolve | ✅ reply/resolve write (W1.6/W3) |
| Footnote/endnote add, style/num-format | ✅ add footnote/endnote with id allocation + existing-part preservation (W3) |
| Style create/modify (SetStyle) / assign | ✅ font/bold/italic/size/color/underline/alignment/spacing/borders/numbering via `docx_set_style_ext` (W3) |
| List/numbering edit (bullet, level, restart) | ✅ `docx_set_list_props` + numbering part creation (W3) |
| Breaks (page/column/line), tabs | 🟡 page + column breaks (W3); line/tab not yet |
| Document protection, content controls (SDS) | ❌ |
| `delete` op on any docx element | 🐛 fails on every corpus docx (edit-policy denies parts; registry attributes OOX-E-002) |

### 3.3 openpyxl

| Lib capability | stichos |
|---|---|
| Read sheets/cells/formulas/cached values/merges | ✅ |
| Read per-cell number format, font, fill, border (openpyxl `cell.font` etc.) | ✅ style table parsed and surfaced per cell (W1.1) |
| Read cell comments (text + author) | docx ✅ (W1.6); xlsx ❌ — reader never parsed `xl/commentsN.xml` (the W1.6 fixture coverage was docx-side; xlsx comment WRITE landed in W4 `set_cell_comment`, read still missing) |
| Read merged ranges / `ws.merged_cells` | ✅ |
| Read tables (ListObjects), autofilter state, CF rules, DV rules, defined names, freeze, protection, page setup | ✅ all surfaced as tagged nodes |
| Read charts / images on sheets | ❌ |
| Read pivot tables / VBA | ❌ (out of scope) |
| Create from rows of values (`ws.append`) | ✅ CSV and markdown-table sources → xlsx with inferred types/formats (W2.1) |
| Create sheet ops: add/delete/rename/reorder/copy, workbook props | ✅ sheet ops `add_sheet`/`delete_sheet`/`rename_sheet`/`reorder_sheet`/`copy_sheet` (W4; copy refuses sheets with internal rels); workbook metadata on create (`--creator/--title/...`, W2.5) |
| Merge/unmerge cells | ✅ `merge_cells`/`unmerge_cells` (W4) |
| Insert/delete rows & columns (with shift) | ✅ `insert_rows`/`delete_rows`/`insert_cols`/`delete_cols` with ref-shift of formulas (`$`-anchors and other-sheet refs preserved), merges, CF/DV sqrefs, tables, hyperlinks, autofilter, dimension (W4; proptest shift invariants in `xlsx_shift_property.rs`) |
| Number formats, cell styles (font/fill/border/align) write | ✅ |
| Formulas write + evaluate (~70 fns) | ✅/🟡 `write_formula` stores `<f>` without evaluating (refuse-eval retained, W4); eval: XIRR/XNPV/COUNTIF added (W4 tranche), `%` + `$`-anchored/ranges evaluate; 3-D refs parse but refuse at eval (C15 §2.7) |
| Charts create (bar/line/pie/scatter) | ❌ |
| Images on sheets | ❌ |
| CF: full rule kinds (formula, dataBar, iconSet, top10, containsText…) | ✅ all six kinds cellIs/formula/top10/containsText/dataBar/iconSet with cfvo/icon fields (W4; `formula` serializes as OOXML `type="expression"`) |
| Data validation write | ✅ full matrix whole/decimal/list/date/time/textLength/custom + prompt/error fields, probed via openpyxl (W4) |
| Hyperlinks, defined names, tables add/remove | ✅ |
| Sheet/workbook protection write | ✅ sheet (`set_sheet_protection`, incl. legacy `password=` — spec-legal on CT_SheetProtection) + workbook (`set_workbook_protection`, W4; flag-only — a password operand refuses OOX-E-087 since A6/audit V6, hash form unimplemented) |
| Sort ranges | ✅ `sort_range` (W4) |

### 3.4 python-pptx

| Lib capability | stichos |
|---|---|
| Read slides, shapes by id/name, text, tables, images | ✅ |
| Read placeholders (idx + type) | ✅ |
| Read **theme** (major/minor fonts, accent palette) | ✅ now parsed and surfaced (W1.2) |
| Read slide size | ✅ now parsed (W1.2) |
| Read speaker notes | ✅ now surfaced as `notes` node (W1.4) |
| Read chart **data** (categories, series values) | ✅ now parsed (W1.3) |
| Read groups / connectors | ✅ group nesting preserved; Connector kind added (W1.4) |
| Bounding boxes via `--bboxes` | ✅ now returns positions/sizes from xfrm (W1.4) |
| Create from IR (blank master) | ✅ |
| `.potx` → `.pptx` | ✅ (static); `finish` sample-slide delete is pure-Rust by default (W5, `PptxDeleteSlide` machinery + post-commit validation); COM remains the opt-in `--com` path (Windows) |
| Add slide from existing layout | ✅ `pptx_add_slide{layout_ref,position?}` (W5) — layout_ref: part URI / `slideLayouts/…` / ordinal / IR id; clones the layout's placeholder shapes; sldId ≥ 256 |
| Delete slide **with rel/part cleanup** | ✅ `pptx_delete_slide{slide_id}` (W5) — drops sldIdLst entry + presentation rel + slide part + its rels + CT override; cascades notesSlide part and unreferenced media; refuses the deck's only slide (OOX-E-058); `validate` proves zero orphans |
| Duplicate slide, move/reorder slide | ✅ `pptx_duplicate_slide{slide_id}` (notes not copied — v1 limit) / `pptx_move_slide{slide_id,position}` (W5; identity moves stay byte-identical) |
| Add textbox / arbitrary autoshape | ✅ `pptx_add_shape{slide_id,kind,text?/runs?,...}` (W5) — `txBox="1"` textbox or `prstGeom` autoshape preset; fill/line; fresh unique cNvPr id |
| Add/remove table, add row/col, cell props beyond text | ✅ `pptx_add_table` / `pptx_delete_table` / `pptx_add_table_row` / `pptx_add_table_col` / `pptx_set_table_cell_props` (W5; fill/valign/margins/run formatting) |
| Picture add ✅; crop ✅ (W5); fill-mode ❌ | 🟡 `pptx_set_picture_crop{crop_left/right/top/bottom}` (0..1 → `<a:srcRect>` thousandths-of-percent); fill-mode manipulation still missing |
| Shape delete ✅ / copy ❌ | 🟡 `pptx_delete_shape{slide_id,shape_id}` (W5; cascades blip rels + orphan media); shape copy still missing |
| Transitions / animations | ❌ |
| Set run-level fonts in shape text (rich text) | ✅ `pptx_add_run_text{slide_id,shape_id,runs,replace?}` (W5) — per-run font/size/bold/italic/underline/color (`RichRun` payload) |
| Workbook/slide metadata on create | ✅ `--creator/--title/--subject/...` on xlsx/pptx (W2.5) |

### 3.5 ODF (bonus: libs don't cover; stichos claims coverage)

- 21 of 28 patch ops are silent `vec![]` no-ops → **violates INV-2 today**.
- Element IDs ignored by every ODF patch arm (positional heuristics).
- `office:annotation` never read (8-annotation fixture reports `comments: 0`).
- `validate` false-fails ODT/PDF. `replace_text` with empty `old` **panics**.

### 3.6 Runtime defects found in the audit (fix before feature work)

1. 🐛 `sign`→`verify` round-trip invalid (malformed DER, ByteRange `[n,0]`); lib test tautological.
2. 🐛 `docx delete` denied by edit policy on all corpus files.
3. 🐛 PDF annot reader misses all 9 corpus fixtures (indirect `/Annots`, string `/Subtype`).
4. 🐛 `render` on PDF input errors (no already-PDF short-circuit).
5. 🐛 ODF empty-string panic (`patch_executor.rs:86,104`).
6. 🐛 `validate` on ODT/PDF emits false errors instead of refusing.

---

## 4. Workplan

Sequencing: W0 first (trust), then read-parity (W1) because every write op needs addressable
targets, then creation (W2), then the three edit tracks (W3–W5) in parallel-able order,
ODF honesty (W6), PDF surface (W7), escape hatch + scripting (W8), oracle/docs (W9–W10).
Estimates in "units" (1 unit ≈ 1 focused day); ordering respects `tools/check-deps.sh` DAG.

### W0 — Defect remediation (trust floor) — 5u
| # | Deliverable | Accept |
|---|---|---|
| W0.1 | Fix CMS signer: correct DER cert/key encode + ByteRange `[offset,len]` write; add real `assert!(verify.valid)` round-trip test (CLI sign→verify in `tests/`) | `sign`+`verify` green on corpus + LibreOffice render |
| W0.2 | Fix docx `Delete`: route through element-scoped part policy, not `DeletePart` (edit-policy layer, `crates/gp-core` policy + `adapters-ooxml` executor) | `edit --action delete` works on ≥40 corpus docx byte-visibly; gap-registry entry retired |
| W0.3 | PDF annot reader: resolve indirect `/Annots`, accept string-or-name `/Subtype` (`adapters-pdf/src/annot.rs:69,98,380`) | `annots list` > 0 on all 9 fixtures; pyoracle-free fixture asserts |
| W0.4 | `render`: short-circuit when input is PDF (rasterize directly) | render .pdf exits 0 |
| W0.5 | ODF: guard empty `old`/`value` (return `ODF-E-xxx`, not panic); `validate` refuses non-OOXML with honest code | regression tests per defect |

### W1 — Read parity (surface what is already parsed) — 8u

**Status: COMPLETE** (2026-12-01). All 7 subtasks implemented, tested, verified.

| # | Deliverable | Accept | Status |
|---|---|---|---|
| W1.1 | xlsx per-cell style surface | pyoracle compares cell formats vs openpyxl | ✅ **COMPLETE** |
| W1.2 | pptx theme + slide_size IR nodes | capability `theme`,`slide_size`: none→read | ✅ **COMPLETE** |
| W1.3 | pptx chart data parse: categories/series from `c:chart` part → `chart:<name>` node w/ `chart_data` | corpus + synthetic deck; capability charts→read | ✅ **COMPLETE** |
| W1.4 | pptx bboxes; notes; groups; connectors | `--bboxes` non-empty | ✅ **COMPLETE** |
| W1.5 | docx footnotes/endnotes + headers/footers | `--annots`/structure shows them | ✅ **COMPLETE** |
| W1.6 | xlsx cell comments; docx comment replies/threads | fixture asserts | ✅ **COMPLETE** |
| W1.7 | pptx `--media` children parity | guard | ✅ **COMPLETE** |

**IR changes implemented this session:**
- `crates/gp-core/src/ir.rs`: `SlideElementKind::Connector` variant; `ThemeFont` struct; `Presentation.width_pt`/`height_pt`/`theme_fonts`/`accent_colors`/`charts` fields; `Slide.notes` field; `SlideElement.parent_id` field; Default derives on Presentation/Slide/Slide/SlideElement/SlideElementKind/Layout
- `crates/gp-core/src/ir_convert.rs`: (partially updated — theme/notes/chart surfacing added)
- `crates/cli/src/inspect.rs`: `collect_drawings()` matches `shape:image` tags
- `crates/gp-core/src/capability.rs`: pptx `theme`→`Read`, `slide_size`→`Read`
- `crates/adapters-odf/src/odp.rs`: Constructor updates for new Presentation/Slide/SlideElement fields

**Implemented in this session (2026-12-01):**
1. `crates/adapters-ooxml/src/pptx.rs`: Added `parse_theme()`, `parse_chart_part()`, `parse_xfrm_from_children()`, `parse_connector_element()`, `parse_sld_sz()` integration; modified `parse_sp_element()` to extract xfrm; modified `parse_group_sp()` for parent_id nesting; modified `parse_single_slide()` to properly extract notes from `cSld`→`spTree` structure; added `NS_CHART` constant and chart parsing helpers
2. `crates/gp-core/src/ir_convert.rs`: Added surfacing for `slide_size`, `theme_font`, `accent_color`, `chart`, `chart_series`, `notes` nodes in `build_presentation_node`/`build_slide_node`
3. Test fixtures: `build_theme_xml()`, `build_presentation_with_sld_sz()`, `build_slide_with_xfrm()`, `build_connector_xml()`, `build_group_xml()`, `build_notes_slide_xml()`
4. Unit tests: `test_parse_theme`, `test_parse_slide_size`, `test_parse_xfrm`, `test_parse_connector`, `test_parse_group_nesting`, `test_parse_notes_text`, `test_parse_chart`, `test_parse_chart_with_str_categories`, `test_parse_chart_empty`
5. Test file constructor fixes: `..Default::default()` on all Presentation/Slide/SlideElement in `ir_convert.rs`, `wave_i_fuzz.rs`, `create_pptx.rs`, `census.rs`

**Verification:**
- `cargo test --workspace --no-fail-fast`: **0 failed** (unchanged from baseline)
- `cargo fmt --check`: clean
- `cargo clippy --all-targets -- -D warnings`: clean
- Total test count across all crates: 2,700+ tests pass

### W2 — Creation parity — 6u

**Status: COMPLETE** (2026-12-05). Verified via CLI `create`, openpyxl read-back,
zip-part SHA comparison, and LibreOffice render:
- CSV/markdown-table → xlsx with inferred header bold + numeric types/formats (W2.1)
- xlsx/pptx `--template` carries theme/master/layout byte-identically (W2.2)
- create-as-revisions `_rels/.rels` now carries officeDocument/core/app/thumbnail (W2.3)
- `--format ods|odp` creation packs valid ODF and renders in LO (W2.4)
- `--creator/--title/--subject/--keywords/--category/--company/--manager` land in
  `docProps/core.xml`/`app.xml` (W2.5)

| # | Deliverable | Accept |
|---|---|---|
| W2.1 | `create --source-type csv|markdown-table` → xlsx (header row, types, number formats inferred) | openpyxl reads values/types |
| W2.2 | Template-targeted creation for xlsx/pptx parity with docx (`--template` carries theme/masters/styles for all three) | byte-probe: theme part preserved |
| W2.3 | Fix create-as-revisions empty `_rels/.rels` defect (docs/creation-measurement.md:74-86) | LibreOffice renders the output |
| W2.4 | ODS/ODP creation via existing Spreadsheet/Presentation IR → ODF writer | `--format ods|odp` accepted, opens in LO |
| W2.5 | Workbook/slide metadata (props) on create | core.xml asserts |

### W3 — DOCX edit parity — 10u

**Status: IMPLEMENTED + VERIFIED** (2026-12-05). Actual op names:
`docx_add_paragraph{anchor,content,style,runs}`, `docx_add_table`,
`docx_set_table_cell`, `docx_merge_cells`/`docx_split_cell`, `docx_add_row`/`docx_add_col`,
`docx_set_section_props`, `docx_insert_break{break_type:"page"|"column"}`,
`docx_set_header_footer`, `docx_add_note{note_type:"footnote"|"endnote"}`,
`docx_reply_comment`/`docx_resolve_comment`, `docx_set_list_props`, `docx_set_style_ext`,
`docx_set_cell_props`. Parity evidence: `harness/pyoracle/test_write_parity.py` (7 oracle
tests, python-docx + direct XML read-back), matrix rows/probes in
`gp-core/src/capability.rs` + `adapters-ooxml/tests/capability_guard.rs`, and LibreOffice
render of every probe. Known limits: `split_cell` restores one cell per call;
commentsExtended uses numeric ids (valid OOXML, not 8-hex Word paraIds);
`docx_add_paragraph` treats `runs` as the complete rich payload when present.

Ops: `docx_add_paragraph{anchor,content,style,runs}`, `docx_add_table`,
`docx_set_table_cell`, `docx_merge_cells`/`split`, `docx_add_row`/`col` (+width),
`docx_set_section_props` (margins/orientation/columns/page-size), `insert_page_break`/
`column_break`, `docx_set_header_footer` (first/even variants),
`docx_add_footnote`/`endnote`, `docx_reply_comment`/`resolve_comment`,
`docx_set_list_props` (level, bullet/number, restart), `docx_set_style` extended props
(spacing, borders, numbering link), `docx_set_cell_props` (shading, valign, margins).
Also: rich-text runs payload for `Insert`/`docx_add_paragraph` (parity with
python-docx `add_run` font control).
Accept: each op has (a) byte-visible corpus probe, (b) openpyxl-style python-docx oracle
read-back test in new `harness/pyoracle/test_write_parity.py`, (c) capability-matrix row +
`capability_guard` entry, (d) gap-registry entry where a corpus file can't exercise it.
Estimate: 10u.

### W4 — XLSX edit parity — 8u

**Status: IMPLEMENTED + VERIFIED** (2026-12-07). Actual op names:
`add_sheet{name,position?}`, `delete_sheet{name}`, `rename_sheet{name,new_name}`,
`reorder_sheet{name,position}`, `copy_sheet{name,new_name}`,
`merge_cells{sheet_name,range}`, `unmerge_cells{sheet_name,range}`,
`insert_rows`/`delete_rows`/`insert_cols`/`delete_cols{sheet_name,at,count}`,
`set_cell_comment{sheet_name,cell_ref,text,author?}`,
`sort_range{sheet_name,range,sort_col?,descending?}`,
`set_workbook_protection{password?,protect_structure?,protect_windows?}`,
`write_formula{cell_ref,formula}` (stores `<f>`, strips cached `<v>` — refuse-eval retained).
`set_conditional_format` extended to all six rule kinds (cellIs/formula/top10/containsText/
dataBar/iconSet + cfvo/iconSet/rank/bottom/operator/text/color fields; `formula` serializes as
OOXML `type="expression"`); `set_data_validation` extended with prompt/error fields over the
full type matrix. Formula-eval tranche (owner decision 3): XIRR/XNPV/COUNTIF added to the C15
engine (Excel criteria semantics incl. `>`/`<`/`<>`/wildcards/case-insensitive text);
`$`-anchored range-END parse defect fixed (`$A$1:$A$10`, the corpus CF formula, now parses +
evaluates); 3-D refs parse but refuse at eval (pinned, C15 §2.7).
Parity evidence: `harness/pyoracle/test_write_parity.py` **14 openpyxl read-back tests**
(82 total); capability rows `sheets`/`merges`/`formulas` (read_write) + `cell_comments`/
`row_col_shift`/`sort`/`workbook_protection` (write) in `gp-core/src/capability.rs` with
`capability_guard` probes (matrix-driven guards 4/4); **15 corpus sweeps + 37 gap-registry
entries** in `real_corpus_apply.rs` (83/83); proptest shift invariants
(`xlsx_shift_property.rs`, 11 properties); writer unit tests (`xlsx_write_correctness.rs` 43,
`xlsx_w4_edit_parity.rs` 26); LibreOffice PDF render of a W4-patched corpus workbook;
`stichos validate` ok on the patched output.
Known limits (recorded honestly): `copy_sheet` refuses sheets carrying internal rels
(comments/tables/drawings — OOX-E-047; v1 clones external rels only); `rename_sheet` and
`delete_sheet` do not rewrite cross-sheet formula refs; shift ops do not shift defined names,
do not rewrite deleted-span formula refs to #REF! (stichos never evaluates), and do not
adjust relative refs inside sorted rows; 3-D refs and in-place CF-rule evaluation remain
refused; xlsx comment READ is still missing (write-only capability row); workbookProtection
password was a raw XML attribute — **superseded by Wave A task A6 (2026-12-14, audit V6):
that output was unloadable in openpyxl (CT_WorkbookProtection has no plaintext `password`
attr), and the route now refuses a password operand with OOX-E-087; flag-only writes verified
via `wb.security` (see §10)**; comments carry no VML legacyDrawing (Excel UI display only);
sheet ops within one batch validate against the batch-start snapshot (chain batches for
add→edit→delete).

Ops: `add_sheet`/`delete_sheet`/`rename_sheet`/`reorder_sheet`/`copy_sheet`,
`merge_cells`/`unmerge_cells`, `insert_rows`/`delete_rows`/`insert_cols`/`delete_cols`
(with ref-shift of formulas, merges, CF ranges, tables, DV), `set_cell_comment`,
`sort_range`, `set_workbook_protection`, CF rule kinds (dataBar, iconSet, top10,
containsText, formula), DV write matrix, `write_formula` op (store formula + refuse-eval
policy retained).
Formula-eval tranche (deferred C+D): `$`-anchored + ranges, `%` operator, XIRR/XNPV,
COUNTIF-in-CF → registry-tracked, 4u optional sub-item.
Accept: same four-part bar as W3; openpyxl load_workbook read-back for every op;
row/col-shift property test (proptest) that no range/merge/CF is orphaned.
Estimate: 8u (+4u optional).

### W5 — PPTX edit parity — 10u

**Status: IMPLEMENTED + VERIFIED** (2026-12-08). Actual op names (all carry the `pptx_`
prefix): `pptx_add_slide{layout_ref,position?}` (layout_ref = full part URI,
`slideLayouts/…` relative form, layout ordinal, or `id-…` IR id),
`pptx_delete_slide{slide_id}` (pure-Rust: sldIdLst entry + presentation rel + slide part +
its rels + CT override; cascades notesSlide part and unreferenced media; refuses the deck's
only slide, OOX-E-058), `pptx_duplicate_slide{slide_id}` (copies the source part bytes to
the next free `slideN.xml`, clones rels EXCLUDING notesSlide — notes are never duplicated, v1
limitation; media/layout parts shared), `pptx_move_slide{slide_id,position}` (final-list
position; out-of-range refused OOX-E-059, never clamped; identity moves stay byte-identical),
`pptx_add_shape{slide_id,kind,text?/runs?,name?,preset?,x_pt?/y_pt?/width_pt?/height_pt?,
fill_color?,line_color?,line_width_pt?}` (textbox `txBox="1"` / autoshape preset geometry),
`pptx_delete_shape {slide_id,shape_id}` (cascades blip rels + orphan media), `pptx_add_table{slide_id,rows,
cols,data?,x_pt?/y_pt?/width_pt?/height_pt?}`, `pptx_delete_table{slide_id,shape_id?}`, `pptx_add_table_row
{slide_id,shape_id?,position?,data?}`, `pptx_add_table_col{slide_id,shape_id?,position?,
width_pt?}`, `pptx_set_table_cell_props{slide_id,shape_id?,row,col,fill_color?,bold?,
italic?,font_size_pt?,color?,valign?,margin_*_pt?}`, `pptx_add_run_text{slide_id,shape_id,
runs,replace?}` (per-run font/size/bold/italic/underline/color), `pptx_set_picture_crop
{slide_id,shape_id,crop_left?/right?/top?/bottom?}` (DrawingML thousandths-of-percent
`<a:srcRect>`). Diagnostics OOX-E-057…074 registered; resolution reuses OOX-E-040/041/042.
`finish --delete-leading` now runs pure-Rust by default (same PptxDeleteSlide machinery +
post-commit OPC validation); `--com` remains the opt-in Windows path.
Parity evidence: `harness/pyoracle/test_write_parity.py` **8 python-pptx read-back tests**
(90 total); capability rows `slide_ops`/`shape_ops`/`tables`/`rich_text`/`picture_crop`
(Write) in `gp-core/src/capability.rs` with `capability_guard` probes (matrix-driven guards
4/4); **13 corpus sweeps + 164 gap-registry entries** in `real_corpus_apply.rs` (96/96);
writer unit tests (`pptx_w5_slide_lifecycle.rs` 31, `pptx_w5_shape_table_text.rs` 42);
CLI smokes (add_slide→add_shape+add_run_text→add_table+cell-props chain; set_picture_crop→
delete_shape media cascade; `finish --delete-leading 1` on a 2-slide deck) with
`stichos validate` ok on every output.
Known limits (recorded honestly): within one batch, slide targets resolved against the
batch-start snapshot (chain batches) — that limit held until 2026-12-30 (carried G12 /
pptx reverify N5: same-batch `duplicate_slide` + `move` by ordinal silently mis-targeted —
the ordinal resolved to the slideN part-name fallback on the pre-batch deck, no diagnostic).
**A2 (2026-12-30)** replaced it with sequential semantics: the executor re-derives the
ordinal→part mapping after EACH slide-structurally-relevant mutation in the batch
(`effective_slide_order` reads back the batch-shared presentation DOM + queued rels/parts),
so later ops address the post-mutation deck; id-… targets keep mapping through the
batch-start deck (content addresses). Honesty net: the residual snapshot path (an
out-of-range ordinal resolving via the slideN part-name fallback against the batch-start
part map) warns **OOX-W-401**; a target resolving to a slide part an earlier op in the
batch deleted refuses **OOX-E-104** (never a silently discarded ghost edit); a part-level
op addressing a slide the batch created refuses **OOX-E-105** (batch-created slide bytes
are queued for commit) — `pptx_w5_slide_lifecycle` 31 → 38. `duplicate_slide` still copies
the ORIGINAL package bytes — chain batches for add→edit→duplicate; dirty-part re-serialization normalizes attribute order (shared
`xml.rs` BTreeMap serializer) and drops the post-declaration newline — pre-existing across
all three writers, rides along on real changes (identity moves now stay byte-identical);
`add_run_text` on a table shape appends into the first cell's txBody; notes duplication is
out (v1).

Ops: `add_slide{layout_ref}`, `delete_slide` (**pure-Rust, rel+part cleanup per the
duplicate-part lesson: drop `sldIdLst` entry, presentation rel, slide part, its rels,
CT override; validate with `validate` zero-dup check**), `duplicate_slide`,
`move_slide`, `add_shape` (textbox + autoshape preset geometry), `delete_shape`,
`add_table`/`delete_table`/`add_table_row`/`col`, `set_table_cell_props`,
`add_run_text{slide,shape,runs}` (rich text: per-run font/size/bold/color),
`set_picture_crop` (nice-to-have).
`finish` fallback: pure-Rust leading-sample-slide delete (same machinery as
`delete_slide`) so the verb works without COM; COM remains opt-in high-fidelity path.
Accept: byte-visible + python-pptx oracle; `validate` proves zero duplicate parts /
zero orphans after every delete; capability rows for new write routes.
Estimate: 10u.

### W6 — ODF honesty + parity — 7u — **COMPLETE 2026-12-09 (§12)**
| # | Deliverable |
|---|---|
| W6.1 | Replace the 21 silent `vec![]` arms with `unimplemented` diagnostics + registry (INV-2 compliance) — 1u — **DONE: honest rejection via registered ODF-E-020/021/022/023 (gp-core registry + diag_gate); every refusal carries a precise reason and produces no output file** |
| W6.2 | ID-addressed ODF patching (real element resolution, retire positional heuristics) — 3u — **DONE: mirrored index (reader content-anchored ids + `ir_convert` tagged-id aliases so ids copied from `inspect` resolve), byte-surgical spans, atomic all-or-nothing batches, SurgicalWriter byte-identity for untouched parts** |
| W6.3 | Read `office:annotation` (comments) for odt/ods/odp; `--styles` surface for ODF — 2u — **DONE: `comments.rs` (annotation feature nodes, all 3 formats) + `styles.rs` (shared styles.xml parse → `StyleResolution`); odt populates `resolved_styles`, ods/odp `--styles` wired at the CLI layer (deviation, §12)** |
| W6.4 | **IN SCOPE (full port):** port applicable W3–W5 op families to ODF (`text:p`/table ops, draw-frame props, styles); each gated by the same four-part bar — effort refined at W6 planning review (est. +8u) — **DONE: 19 PatchOp variants routed (24 format×op combinations: odt 7 / ods 13 / odp 4), LO-fidelity proven (merge xlsx-round-trip `<mergeCell>`, formula evaluation → 6, pt→cm exact); deferred families honestly refused + gap-registered (§12)** |
| W6.5 | *(added at planning review)* Acceptance harness — **DONE: odt/ods/odp capability rows (guarded both directions), `adapters-odf/tests/capability_guard.rs` (4 tests / 19 routes) + `real_corpus_apply.rs` (9 tests, 69-blob read sweep, write sweeps 24/24 + 21/21 + 18/22, 12-entry limitation registry), 12 stdlib-only pyoracle ODF tests (102 total)** |

### W7 — PDF surface completion — 3u — **COMPLETE 2026-12-09 (§13)**
- Wire existing `redact.rs` to a verb/tool (`annotate --redact` or `apply --ops redact*`) + policy gate. — **DONE: `stichos annots redact` + MCP `redact_region` (deviation: `apply` refuses PDFs — GP-I-005 / `PdfPatchExecutor` stub — so the annots route, not `apply --ops`); policy gates: encrypted → PDF-E-008, signed → PDF-E-007 unless `--force` (GP-S-002 transparency), surgery that removed nothing → honest PDF-W-006; write path rebuilt (Replace-only in-place, `/Length`-correct raw write-back, real `/P` reference) on top of prerequisites (real FlateDecode decompression, `/Contents` arrays, page-tree order, annotation occurrence ordinals)**
- Form fill via `set_form_field_value` exposed as a CLI verb (today annot-write internals only). — **DONE: `stichos form list|fill` + MCP `list_form_fields`/`fill_form_field`; the detached-object stub replaced by a real in-place `/V` Replace route (stale `/AP` dropped + PDF-W-008); refusals: encrypted PDF-E-011, `/Sig`/`/Btn`/multi-select/readonly PDF-E-013 (readonly overridable with `--force` → PDF-W-009), signed PDF-E-007; AcroForm read wired into `to_pdf_document` (was `form_fields: vec![]`) with `/Kids` recursion, indirect `/Fields`, and inline-entry obj_num-0 sentinel + PDF-W-010**
- Inspect tree: annotations, form fields, outlines as nodes (currently side-channel only). — **DONE: per-page `annotation` nodes + root-level `form_field`/`outline`/`diagnostic` nodes (no empty shells; coordinate manifest filtered to `tag=="text"`); `pdf` capability rows (text/annotations/outlines Read, form_fields ReadWrite, redaction Write, encryption None) + `adapters-pdf/tests/capability_guard.rs` (6 tests) + corpus-sweep form half + pyoracle `test_pdf_parity.py` (4 tests, pikepdf)**

### W8 — Escape hatch + scripting parity (the lxml answer) — 6u — **COMPLETE 2026-12-11 (§14)**
- New PatchOp `xml_patch{ part, xpath, action: set_attr|append_child|remove, xml?, attrs? }`
  evaluated against the part DOM, **policy-gated** (C10) + journal-visible + `validate`
  post-condition (gives lib-level generality without a raw-write free-for-all). 3u
  — **DONE: additive `PatchOp::XmlPatch` + strict hand-rolled XPath subset (no new deps —
  child/descendant steps, prefixed/bare/`*` names, `[N]`/`[last()]`/`[@attr]`/`[@attr='v']`
  predicates; anything else is a parse error, never silently mis-evaluated) applied as an
  ATOMIC all-or-nothing executor pre-pass (`adapters-ooxml/src/xml_patch.rs`) for
  docx/xlsx/pptx; refusals OOX-E-075…079 (zero-match = OOX-E-076 — INV-2, never a silent
  no-op), C10 policy gate on the target part (MacroPartWrite classification → OOX-E-079),
  revisions-on warning OOX-W-400 (raw edits are not revision-tracked); apply-path
  journaling (`Journal::commit`, smoke-verified `journal_id`) + post-commit schema/OPC
  validation gates acceptance; ODF refuses the op honestly (ODF-E-020 catch-all — pinned
  by a table-driven case + limitation-registry test); capability rows `raw_xml`
  (docx/xlsx/pptx Write; odt/ods/odp explicit None) guarded via executor-route probes;
  16 integration tests (`xml_patch_w8.rs`) + 29 module unit tests + 3 corpus sweeps +
  3 pyoracle oracles (python-docx/python-pptx/openpyxl read-back)**
- Rhai `script` API expansion mirroring lib ergonomics: `doc.add_paragraph(...)`,
  `ws.append([...])`, `prs.add_slide(layout)` built on the new ops — multi-op transactions
  in one call. 3u
  — **DONE: `stichos script --doc <path>` (+ MCP `script_tool` `doc`/`output`/`direct`/
  `author` params) attaches a `doc` handle backed by a host-injected `DocumentApplier`
  trait (gp-core never touches the filesystem; the CLI routes through the same format
  executors as `apply`). Ergonomics (deviation §14: one format-gated `doc` handle, not a
  `doc.`/`ws.`/`prs.` triple): `doc.add_paragraph(anchor, text[, style])` (positional
  `para:N` anchors), `doc.append([v1, v2, ...])` (openpyxl `ws.append` — first sheet,
  typed cells via a queued XmlPatch append_child), `doc.add_slide(layout[, position])`,
  `doc.xml_patch(part, xpath, action[, xml|attrs])` (the escape hatch, all three actions,
  operands validated before queueing), `doc.pending()`, `doc.commit()` — commit applies
  ALL queued ops as ONE atomic batch (the multi-op transaction) and writes the sidecar
  `<stem>.edited.<ext>` (or `--output`); format-gated refusals RHI-E-007, refused batches
  RHI-E-008 with the executor's codes; `apply_patch(path, ops)` now EXECUTES against the
  attached document (path argument = consistency check; the legacy store-scoped stub is
  retained ONLY without `--doc`, existing tests unmodified). 25 gp-core unit tests +
  11 CLI integration tests (`script_doc_w8.rs`, incl. an end-to-end ODF refusal on a
  corpus ODT) + 5 pyoracle oracles (4 script-doc-API + 1 script-route xml_patch)**

### W9 — Oracle & verification expansion — 5u — **COMPLETE 2026-12-11 (§15)**
- `harness/pyoracle/test_write_parity.py`: for every new write op, stichos writes →
  python lib reads and asserts (dev-only oracle). — **DONE: audit measured 46/47 new
  write ops already covered (W3 docx 16/16, W4 xlsx 15/15 + CF/DV, W5 pptx 12/13, W6 ODF
  all routes, W7 PDF 4 pikepdf tests, W8 xml_patch ×3 + script ×5); the single gap
  `pptx_delete_table` closed with a python-pptx read-back test (by-id + default-first-table
  routes, slide/textbox survival asserted); pyoracle 114 → 115**
- Bidirectional gap-registry extension for new ops; corpus sweeps per W3–W5. —
  **DONE (audit + enforcement net): all three registries verified bidirectional and
  current (ooxml: legacy + W4 ×37 + W5 ×164 entries + xml_patch sweeps — 100/100 green;
  odf: gap registry + 13-entry limitation registry cross-checked vs `CAPABILITIES` +
  `odf_op_coverage`; pdf: limitation registry + read/redact/form sweep halves). The W3
  docx ops remain outside the corpus sweeps per the documented W4 registry decision —
  that exclusion was comment-only, so the new `ooxml_op_coverage` test
  (adapters-ooxml `real_corpus_apply.rs`, mirrors `odf_op_coverage`) now mechanically
  enforces that all 47 W3–W8 routes have an acceptance source (sweep / guard probe /
  pyoracle) in BOTH directions (unknown pyoracle op names fail; every listed variant must
  exist in `patch.rs`); real_corpus_apply 99 → 100**
- Fix stale docs: `docs/support-matrix.md` retracted table, remaining-work formula counts. —
  **DONE: the retracted 26-row feature-parity table replaced by the generated 78-row
  matrix projected from the guarded `CAPABILITIES` constant (regenerate-never-hand-edit
  rule stated) + current-surface section (27 MCP tools / 25 CLI verbs / schema 1.8.0) +
  refreshed test counts; `docs/remaining-work.md`: Track F status measured (F1–F4 ✅,
  F6 ✅ refusal-branch GP-F-022, F5/F7/F8 🟡 partial with the exact open work), F1 row's
  stale "still refused XNPV/XIRR" corrected (W4 implemented them + COUNTIF), "126 formula
  tests" annotated (module now measures 232), P7-3 header + Rev 8 updated**

### W10 — Verification & release gate — 3u — **COMPLETE 2026-12-13 (§16)**
- New `tools/parity_gate.sh` (capability matrix complete, guards green, pyoracle green,
  duplicate-part check). — **DONE: 4 checks / 9 sub-checks, green on first run and
  re-run post-bump: (1) capability-matrix two-way projection `CAPABILITIES` ↔
  support-matrix.md (78↔78; drift fails loudly both directions); (2) the three capability
  guards (ooxml 4 / odf 4 / pdf 5 tests) + both op-coverage nets (`ooxml_op_coverage`,
  `odf_op_coverage`); (3) pyoracle 115/115 against the built binary (`STICHOS_BIN`
  override honoured); (4) duplicate-part scan — 157 corpus zip blobs, 0 duplicate ZIP
  entries (the 12 PDFs are out of scope — not ZIP)**
- Update `project_concept.md` decision log (new D-entry for the escape hatch, D-number TBD)
  +   verification log; CHANGELOG; version bump 0.3.0 (feature minor line). — **DONE: D30
  (xml_patch escape hatch) added to `project_concept.md` §16 + a W10 gate row in §17
  verification log + header refresh; CHANGELOG `[0.3.0] — 2026-12-13` section written
  (T1-advanced IR contract + lib-parity W1–W10; the stale `[Unreleased]` T1-advanced
  section folded in; records that the planned 0.2.3 W0 release was never tagged and rides
  in 0.3.0); workspace version 0.2.2 → 0.3.0 via `tools/version_bump.sh` + the 22 internal
  path-dependency `version = "0.2.0"` requirements + `cargo update -w` (Cargo.lock);
  goldens re-blessed — the bump changed `rendered_by`, and the committed pptx goldens were
  additionally stale (never blessed since 2026-11-29, so they lacked the W1 theme nodes;
  §16) — 12/12 `--check` after bless. Tag/publish NOT cut: release-playbook steps 4–6 need
  a clean tree + owner (all W2–W10 work is uncommitted on `main`); no winget trigger
  (owner decision 5)**

**Total: ≈61u core + 4u formula tranche (IN scope) + ≈8u ODF full-port (W6.4, IN scope;
refine at W6 planning review). Owner-ordered sequence (2026-11-30): W0 → **release 0.2.3**
→ W1 → W9-seed → **W3 (docx) → W4 (xlsx) → W5 (pptx), strictly sequential** → W2 → W6 →
W7 → W8 → W10 → **release 0.3.0** (no winget version trigger).
**Progress: W1–W10 complete (W10 2026-12-13, §16) — the owner-ordered sequence is done.
Version 0.3.0 is bumped in-tree; the release tag/publish (release-playbook steps 4–6) is
the remaining owner action. No winget trigger (owner decision 5).
Alignment-audit remediation (Waves A–D) complete 2026-12-20 — §17; grounded record:
`docs/alignment-audit-2026-12-13.md` §§8–11.**

---

## 5. Risk register

| Risk | Mitigation |
|---|---|
| Silent-success ops (ODF anti-pattern) reappear | **MITIGATED 2026-12-09 (W6.1, §12):** all silent arms replaced by honest ODF-E-020…023 rejection (registry + diag_gate); `capability_guard` in adapters-ooxml AND the new adapters-odf guard enforce every claimed direction in both directions |
| Slide/sheet deletion corrupts packages (duplicate parts) | mandatory `validate` post-condition inside the executor, not just tests |
| Row/col insert leaves orphaned refs (formulas/CF/merges/tables) | proptest shift-invariants + openpyxl load gate |
| Context-budget (C14) blown by richer inspect output | new nodes behind existing `--features` flags; budget envelope assertions in tool tests |
| Scope creep toward "full Office" (pivot, VBA, XFA) | §1 non-goals; registry-listed honest-absent |
| Capability matrix drift vs docs | **PARTIAL → W9 doc-sync DONE 2026-12-11 (§15):** support-matrix table regenerated from the guarded `CAPABILITIES` constant (projection, never hand-edited); both-direction capability guards + `ooxml_op_coverage`/`odf_op_coverage` nets enforce matrix↔product agreement; W10 `parity_gate.sh` DONE 2026-12-13 (§16) — the two-way projection is gate check 1 and fails loudly on any drift |

## 6. Owner decisions (RESOLVED 2026-11-29)

1. **Track order:** W3 docx first, then W4 xlsx, then W5 pptx.
2. **`xml_patch` escape hatch: accepted**, policy-gated (C10) + journaled + `validate`
   post-condition (W8 proceeds as specced).
3. **Formula-eval tranche: in scope** for 0.3.0 (XIRR/XNPV, `%`, `$`-anchored/3D refs;
   COUNTIF-in-CF included).
4. **ODF: full parity port** — W6.4 ports applicable W3–W5 op families, each behind the
   four-part acceptance bar. **DONE 2026-12-09 (§12):** 19 op variants routed across
   odt/ods/odp; deferred families honestly refused (ODF-E-020/022) + gap-registered.
5. **Releases:** W0 ships as **0.2.3 immediately**; W1–W10 ship as **0.3.0**.
   **Do not trigger another winget version** (no winget manifest bump/pr in either release).

---

## 7. Session log (2026-11-30)

### W1 completion session

**Scope:** Complete W1 (read parity) by implementing the 4 remaining partial/missing subtasks.

**Execution:** Two parallel subagent sessions:

**Subagent A (W1.2 + W1.4):**
- Implemented `parse_theme()` — parses `ppt/theme/theme1.xml`, extracts `a:minorFont`/`a:majorFont`/accent1-accent6
- Implemented `parse_xfrm_from_children()` — extracts `<a:off>`/`<a:ext>` EMU→pt conversion
- Added `SlideElementKind::Connector` to IR enum
- Modified `parse_sp_element()` to extract xfrm and populate x_pt/y_pt/width_pt/height_pt
- Modified `parse_group_sp()` to preserve nesting with `parent_id` on children
- Added `parse_connector_element()` for `<p:cxnSp>` elements
- Modified `parse_single_slide()` to populate `Slide.notes` instead of discarding
- Modified `build_presentation_node()` to surface theme:font, theme:accent, slide_size nodes
- Modified `build_slide_node()` to surface notes node
- Updated capability matrix: pptx `theme`→Read, `slide_size`→Read
- Added tests: `test_parse_theme`, `test_parse_slide_size`, `test_parse_xfrm`, `test_parse_group_nesting`, `test_parse_connector`, `test_parse_notes_text`

**Subagent B (W1.3 + W1.7):**
- Implemented `parse_chart_part()` — iterates `ppt/charts/chartN.xml`, extracts series name/categories/values
- Added `NS_CHART` namespace constant; helper functions: `is_chart_elem`, `get_chart_text`, `parse_num_lit`, `parse_str_lit`
- Wired chart parsing into `read_pptx()` via Presentation.charts
- Modified `build_presentation_node()` to surface chart:{i} nodes with chart_series:{j} children
- Modified `collect_drawings()` in inspect.rs to match `shape:image` tags
- Added tests: `test_parse_chart`, `test_parse_chart_with_str_categories`, `test_parse_chart_empty`

**Verification:**
- `cargo test --workspace --no-fail-fast`: **0 failed, 2 ignored** (unchanged from baseline)
- `cargo fmt --check`: clean
- `cargo clippy --all-targets -- -D warnings`: clean
- Total test count across all crates: 2,700+ tests pass

**Files modified by this session (10 files):**
- `crates/gp-core/src/ir.rs`: +123 lines — Connector kind, theme/chart IR fields, Visit impls
- `crates/adapters-ooxml/src/pptx.rs`: +340 lines — parse_theme, parse_chart_part, parse_xfrm_from_children, parse_connector_element, group nesting, notes surfacing, tests
- `crates/gp-core/src/ir_convert.rs`: +30 lines — chart/theme/notes surfacing in build_presentation_node/build_slide_node
- `crates/cli/src/inspect.rs`: +5/-1 — collect_drawings matches shape:image
- `crates/gp-core/src/capability.rs`: pptx theme→Read, slide_size→Read
- `crates/adapters-odf/src/odp.rs`: +1 — charts field init
- `crates/adapters-ooxml/src/census.rs`: +3 — charts field init
- `crates/adapters-ooxml/src/create_pptx.rs`: +11 — charts field init
- `crates/adapters-ooxfuzz/src/wave_i_fuzz.rs`: +8 — charts field init
- `docs/lib-parity-plan.md`: created — full plan with W1 completion status

### What was NOT completed in this session

Nothing from W1 remains incomplete. All 7 subtasks (W1.1–W1.7) are now fully implemented, tested, and verified.

The following W1-completing deliverables from the plan were already done in prior sessions and are noted for completeness:
- W1.1: xlsx per-cell style surface (done previously)
- W1.5: docx footnotes/endnotes + headers/footers (done previously)
- W1.6: xlsx comments + docx comment replies/threads (done previously)

### Remaining work (post-W1)

- W0: defect remediation (trust floor) — 5u
- W2: creation parity — 6u — **COMPLETE 2026-12-05**
- W3: DOCX edit parity — 10u — **COMPLETE 2026-12-05**
- W4: XLSX edit parity — 8u — **COMPLETE 2026-12-07** (formula-eval tranche included)
- W5: PPTX edit parity — 10u — **COMPLETE 2026-12-08**
- W6: ODF honesty + parity — 7u (+8u full port) — **COMPLETE 2026-12-09 (§12)**
- W7: PDF surface completion — 3u — **COMPLETE 2026-12-09 (§13)**
- W8: Escape hatch + scripting — 6u — **COMPLETE 2026-12-11 (§14)**
- W9: Oracle & verification — 5u — **COMPLETE 2026-12-11 (§15)**
- W10: Verification & release gate — 3u — **COMPLETE 2026-12-13 (§16)**
- Formula-eval tranche: +4u optional

## 8. Session log (2026-12-01)

### W1 completion — second pass

**Context:** The clause 4 table marked W1.2, W1.3, W1.4 as PARTIAL. IR types and capability matrix were already in place from prior sessions, but the parsing implementations were missing from `pptx.rs`.

**Execution:** Two parallel subagent sessions delegating the remaining work:

**Subagent A (W1.2 + W1.4):**
- Implemented `parse_theme()` — parses `ppt/theme/theme1.xml`, extracts font scheme (major/minor Latin) and accent colors
- Implemented `parse_sld_sz()` integration in `parse_presentation()` — extracts `<p:sldSz cx="..." cy="..."/>` and converts EMU→points
- Implemented `parse_xfrm_from_children()` — extracts `<a:off>`/`<a:ext>` with EMU→pt conversion
- Modified `parse_sp_element()` to extract xfrm and populate `x_pt/y_pt/width_pt/height_pt`
- Modified `parse_group_sp()` to extract `grpSpId` from `nvGrpSpPr/xfrm/grpSpId` and pass as `parent_id` to children
- Added `parse_connector_element()` for `<p:cxnSp>` elements
- Fixed `parse_single_slide()` notes parsing: corrected structure from direct `spTree` under root to `cSld`→`spTree` (ECMA-376 notesSlide structure)
- Added `#[allow(dead_code)]` to pre-existing helper functions `find_notes_body_sp` and `parse_notes_elements`
- Added tests: `test_parse_theme`, `test_parse_slide_size`, `test_parse_xfrm`, `test_parse_group_nesting`, `test_parse_connector`, `test_parse_notes_text`

**Subagent B (W1.3 + ir_convert + test fixes):**
- Implemented `parse_chart_part()` — iterates `ppt/charts/chartN.xml`, extracts series name/categories/values from `<c:ser>`/`<c:xVal>`/`<c:yVal>`
- Added `NS_CHART` namespace constant; helper functions: `is_chart_elem`, `get_chart_text`, `parse_num_lit`, `parse_str_lit`
- Wired chart parsing into `read_pptx()` via `Presentation.charts`
- Updated `build_presentation_node()` to surface `slide_size`, `theme_font`, `accent_color`, `chart`, `chart_series` nodes
- Updated `build_slide_node()` to surface `notes` node
- Fixed test constructors with `..Default::default()` in `ir_convert.rs`, `wave_i_fuzz.rs`, `create_pptx.rs`, `census.rs`
- Fixed capability_guard tests: updated `pptx_read_notes()` to check `Slide.notes` instead of `Slide.elements[].text`
- Fixed `pptx_write_correctness::reader_sees_written_text_notes_and_picture` to check `Slide.notes` instead of `Slide.elements[].text`

**Verification:**
- `cargo test --workspace --no-fail-fast`: **0 failed** (unchanged from baseline)
- `cargo fmt --check`: clean
- `cargo clippy --all-targets -- -D warnings`: clean
- Total test count across all crates: 2,700+ tests pass

**Files modified by this session (13 files):**
- `crates/adapters-ooxml/src/pptx.rs`: +420 lines — parse_theme, parse_chart_part, parse_xfrm_from_children, parse_connector_element, sldSz extraction, group nesting, notes parsing fix, test fixtures, unit tests
- `crates/gp-core/src/ir_convert.rs`: +30 lines — slide_size/theme/chart/notes surfacing in build_presentation_node/build_slide_node
- `crates/adapters-ooxml/tests/capability_guard.rs`: pptx_read_notes updated to check Slide.notes
- `crates/adapters-ooxml/tests/pptx_write_correctness.rs`: reader_sees_written_text_notes_and_picture updated to check Slide.notes
- `crates/gp-core/src/ir.rs`: +123 lines (prior session) — Connector kind, theme/chart IR fields, Visit impls
- `crates/gp-core/src/capability.rs`: pptx theme→Read, slide_size→Read (prior session)
- `crates/adapters-odf/src/odp.rs`: +1 — charts field init (prior session)
- `crates/adapters-ooxml/src/census.rs`: +3 — charts field init (prior session)
- `crates/adapters-ooxml/src/create_pptx.rs`: +11 — charts field init (prior session)
- `crates/adapters-ooxfuzz/src/wave_i_fuzz.rs`: +8 — charts field init (prior session)
- `docs/lib-parity-plan.md`: updated clause 4 table to mark W1 complete

**What was NOT completed in this session:**
None — all W1 subtasks are complete. The session log at the end of this file documents the original partial state from the 2026-11-30 session (which claimed completion but didn't match clause 4). The clause 4 table is now updated to reflect the actual state.

## 9. Session log (2026-12-05) — W2 + W3 completion

**W2 — creation parity (verified):**
- CSV and markdown-table sources import into the `Spreadsheet` IR (type inference, header
  bold, number formats) and create xlsx that openpyxl reads back with correct values/types.
- `--template` carries xlsx theme + pptx masters/layouts byte-identically (zip-part SHA
  comparison) and both outputs render in LibreOffice.
- `create --target` / create-as-revisions now emits a correct `_rels/.rels`
  (officeDocument/core/app/thumbnail); LibreOffice converts the result to PDF.
- `create --format ods|odp` packs a valid ODF package (mimetype stored first, manifest,
  content/styles/meta/settings) and renders in LibreOffice.
- `--creator/--title/--subject/--keywords/--category/--company/--manager` land in
  `docProps/core.xml`/`app.xml`.
- Engine DAG: `engines → adapters-odf` edge added to `tools/check-deps.sh` (exits 0).

**W3 — DOCX structural edit parity (verified):**
- Added `RichRun` + 16 `PatchOp::Docx*` variants in `gp-core/src/patch.rs`, routed through
  `DocxPatchWriter` as direct DOM operations.
- Fixed editor defects found during verification: text duplication in `element_text`,
  target drift after an earlier op changed text (temporary stable target markers), malformed
  new header/footer parts (missing namespaces), comments/footnotes overwriting existing parts
  instead of loading them, footnote/endnote id allocation scanning the wrong element, and
  `split_cell` not restoring a cell.
- Evidence: `harness/pyoracle/test_write_parity.py` **7/7** passing (python-docx + direct
  XML read-back); capability matrix rows for paragraphs/tables/sections/lists/breaks/
  headers_footers/footnotes_endnotes/comments/cell_props/style_ext with
  `capability_guard` **4/4**; LibreOffice PDF render of every probe.
- Known limits (recorded honestly): `split_cell` restores one cell per call;
  `commentsExtended` uses numeric ids (valid OOXML, not 8-hex Word paraIds); when `runs`
  is present, `docx_add_paragraph` uses it as the complete rich payload.

**Verification commands run:**
- `cargo test --workspace --lib --no-fail-fast` → 2 407 pass / 0 fail / 2 ignored
- `cargo test --workspace --all-targets --no-fail-fast` → 2 711 pass / 0 fail / 3 ignored
- `python3 -m pytest harness/pyoracle -q` → 68 passed
- `cargo fmt --check` clean; `cargo clippy --all-targets -- -D warnings` clean
- `bash tools/check-deps.sh` → exit 0

## 10. Session log (2026-12-07) — W4 completion

**Execution model:** lead session + four sequential subagent sessions (one running at a time,
per owner instruction). Every subagent claim was independently re-verified by the lead
(full test suites, fmt, clippy, pytest, goldens, check-deps re-run after each hand-off).

**Subagent 1 — W4 core ops:** 8 new `PatchOp` variants (`add_sheet`, `delete_sheet`,
`rename_sheet`, `reorder_sheet`, `copy_sheet`, `set_workbook_protection`, `set_cell_comment`,
`write_formula`) + additive field extensions to `set_conditional_format` (six rule kinds) and
`set_data_validation` (prompt/error fields, full type matrix); package-level sheet surgery
reusing the AddTable/RemoveTable rels/CT machinery; diagnostic codes OOX-E-045…050
registered. Found and fixed two real writer defects: `op_write_formula` indexed the root's
children instead of the row's (new cells landed inside `sheetViews`), and `edit_content_types`
re-added a CT override for a part added+removed in one batch. 29 unit tests.

**Lead fix-up:** the additive CF/DV fields broke exhaustive `PatchOp` struct literals in
`capability_guard.rs` + `real_corpus_apply.rs`; repaired (6 literals) and re-verified green.

**Subagent 2 — shift engine:** 7 more variants (`merge_cells`, `unmerge_cells`,
`insert_rows`, `delete_rows`, `insert_cols`, `delete_cols`, `sort_range`); new
`xlsx_refshift.rs` pure ref-shift engine (string-literal-safe scanner; `$`-anchored components
and other-sheet refs preserved; spanning-range expand/shrink/remove rules; table refs shifted
with fully-consumed deletes refused); 26 edit-parity tests + 11 proptest shift invariants
(`xlsx_shift_property.rs`: OPC-valid, ascending unique row/cell refs, parseable
merge/CF/DV/hyperlink/autofilter/table refs, no overlapping merges, anchors + cross-sheet
refs byte-identical). Codes OOX-E-051…056.

**Subagent 3 — acceptance harness:** found and fixed four more real defects by probing against
openpyxl 3.1.5: CF `formula` kind now serializes as OOXML `type="expression"` (openpyxl
crashed on `"formula"`); dataBar cfvo/`<color rgb>` and iconSet cfvo nesting corrected;
comments now written inside `<commentList>` (bare `<comment>` parts crash openpyxl's reader;
existing bare parts migrate on write). 7 capability rows (sheets/merges/formulas read_write;
cell_comments/row_col_shift/sort/workbook_protection write — `cell_comments` honestly
Write-only because the xlsx reader parses no `xl/commentsN.xml`); 10 guard probes; 14
openpyxl read-back pyoracle tests; 15 corpus sweeps with 37 empirically-reconciled
gap-registry entries (delete_sheet × 18 single-sheet files, unmerge_cells × 18 merge-less
files, copy_sheet × comments-annotations-xlsx-001 internal rels).

**Subagent 4 — formula-eval tranche:** XIRR (Newton–Raphson, bounded, honest #NUM!-style
error), XNPV (serial-date convention shared with DATEDIF), COUNTIF (numeric/operator/
case-insensitive-text/wildcard criteria) added to the C15 engine + `supported_functions()`;
found and fixed a real parser defect — `$`-anchored range-END (`$A$1:$A$10`, exactly the
corpus CF formula in conditional-formatting-xlsx-002) failed to parse; 3-D-ref refusal
pinned (GP-F-022 error, no panic); C15 contract doc updated additively (§2.6 function table,
§2.7 tracked limits, revision row). 22 tests.

**Lead end-to-end verification (all measured on the final tree):**
- `cargo test --workspace --lib --no-fail-fast` → **2 456 pass / 0 fail / 2 ignored**
- `cargo test --workspace --all-targets --no-fail-fast` → **2 841 pass / 0 fail / 3 ignored**
- per crate (all-targets): adapters-ooxml **650/0** (real_corpus_apply 83, lib 412,
  property 23, pptx_write 15, xlsx_write 43, xlsx_w4_edit_parity 26, xlsx_shift_property 11,
  docx_read_surfacing 9, lossless_suite 17, docx_write 7, capability_guard 4); gp-core
  **713/0** (lib 710 + diag_registry 3); cli **144/0/1**; mcp **93/0**; oxfuzz **226/0**
- `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` → **82 passed**
- `cargo fmt --check` clean; `cargo clippy --all-targets -- -D warnings` clean;
  `bash tools/check-deps.sh` exit 0; goldens **12/12**
- CLI smoke: 7-op W4 chain on `merged-cells-xlsx-001.xlsx` (unmerge + insert_rows + comment +
  write_formula + merge + sort + workbook protection) → accepted, openpyxl reads back merges/
  comment/`=SUM(A1:A2)` (cached value None — refuse-eval) /protection flags; sheet lifecycle
  add→rename→copy→delete→reorder across batches → accepted, final sheet order correct;
  `copy_sheet` on the comment-carrying sheet honestly refused (OOX-E-047); LibreOffice
  converted the patched workbook to PDF; `stichos validate` ok (0 problems).

**What was NOT completed (honest list):**
- **xlsx comment READ** — the §3.3 row claimed W1.6 surfaced cell comments; the fixture
  coverage was docx-side only (verified: no `xl/commentsN.xml` parsing in the xlsx reader).
  Row corrected; W4 added the write side only. Read parity for xlsx comments remains open.
- `copy_sheet` does not clone internal sheet rels (comments/tables/drawings) — refuses with
  OOX-E-047 instead; cloning is future work.
- Cross-sheet formula-ref rewriting on `rename_sheet`/`delete_sheet`; defined-name shifting on
  row/col ops; #REF! conversion for refs deleted spans; relative-ref adjustment inside sorted
  rows — all documented limits, not implemented.
- 3-D reference evaluation and in-place CF-rule evaluation remain refused (C15 §2.7);
  COUNTIF-in-CF evaluates only when passed through the formula engine as a formula string.
- workbookProtection password — **note understated severity; corrected by Wave A task A6
  (2026-12-14, audit V6).** Original W4 limit read "raw attribute only; openpyxl cannot
  read it back". The true pre-fix severity was worse: CT_WorkbookProtection has NO
  plaintext `password` attribute (the legacy raw-password attribute exists only on
  CT_SheetProtection), so the emitted `password=` made openpyxl `load_workbook`
  HARD-CRASH on the output — the WHOLE workbook became unreadable — while stichos
  reported accepted=true. Fix (A6): a `password` operand now refuses honestly with
  **OOX-E-087** (workbook password hashing — the SHA-512/salt/spin-count form — is not
  implemented; refusing avoids both non-spec XML and protection implying an unstored
  password, INV-2); flag-only protection (lockStructure/lockWindows, spec attrs) applies
  as before and is verified loadable via openpyxl `wb.security` (pyoracle + corpus sweep).
  Sheet protection is UNCHANGED — its `password=` attribute is spec-legal on
  CT_SheetProtection; a pyoracle load assertion now covers it too. Remaining limit:
  workbook-password hashing itself (refusal, not silent corruption).
- no VML legacyDrawing for comments (Excel UI display only).
- `docs/support-matrix.md` sync, CHANGELOG, `project_concept.md` decision-log entry, version
  bump — W9/W10 scope, deliberately not touched here.
- W5–W10 not started; owner-ordered sequence resumes at **W5 (PPTX edit parity)**.
- Note: the 2026-12-05 test-count figures in AGENTS.md predate this tree's uncommitted W2/W3
  state and the W4 additions; AGENTS.md was re-measured 2026-12-07.

---

## 11. Session log (2026-12-08) — W5 completion (PPTX edit parity)

**Execution model:** lead session + three sequential subagent sessions (one running at a
time, per owner instruction), each part lead-verified on the final tree before the next began.
Part 1 = slide lifecycle + `finish` fallback; part 2 = shape/table/text ops; part 3 = the
acceptance harness (capability rows, guard probes, python-pptx oracle, corpus sweeps + gap
registry) + Definition-of-Done pass. The 13 W5 ops and their writer implementation landed in
parts 1–2; this log records all three parts plus the lead's independent re-verification.

**Part 1 — slide lifecycle (subagent A):** four `PatchOp` variants (`pptx_add_slide`,
`pptx_delete_slide`, `pptx_duplicate_slide`, `pptx_move_slide`) + `resolve_layout`
(part-URI / `slideLayouts/…` / ordinal / IR-id forms), sldId floor ≥ 256, placeholder-clone
slide builder, notes/media delete cascades (package **and** batch-queued parts; shared media
kept alive via a rels scan), a batch-shared `pres_docs` DOM, and write() steps 5b/5d/5e
(rels removes, part removals incl. batch-created rels siblings, CT removes). `route_ops` +
dispatch + IR-id wiring; `check_policy` classifies the new ops as `MacroPartWrite` (not
`DeletePart`, keeping `finish` alive under the default policy). CLI `finish --delete-leading`
now runs pure-Rust (reverse-ordinal deletes via the OOXML executor, in-place rewrite,
post-commit validation); `--com` stays the opt-in Windows route (honest ENG-E-010 off-Windows);
CLI-E-001 when the count exceeds the deck; delete-all fails honestly via OOX-E-058. Fixed two
real writer defects: batch `set_slide_notes`/`insert_picture` followed by delete left dangling
orphans (cascade now scans `ctx.rels_add`), and `resolve_slide`'s `slides/`-prefix branch mapped
to a never-existing part. Also repaired a pre-existing tree defect (`DocxSetCellProps` missing
its `row`/`col` fields — docx_writer, capability_guard, and pyoracle all expected them). Four
exhaustive matches updated (xlsx_writer, docx_writer, odf patch_executor/revision_writer).
`tests/pptx_w5_slide_lifecycle.rs`: 31 tests (corpus integration, lexicographic layout
ordinals, 300-slide deck, media cascade). Codes OOX-E-057…061.

**Part 2 — shape/table/text ops (subagent B):** nine `PatchOp` variants (`pptx_add_shape`,
`pptx_delete_shape`, `pptx_add_table`, `pptx_delete_table`, `pptx_add_table_row`,
`pptx_add_table_col`, `pptx_set_table_cell_props`, `pptx_add_run_text`, `pptx_set_picture_crop`)
reusing the part-1 PkgCtx machinery (media cascade, rels/CT removes). Fixed a real bug found
mid-session: `<a:t>` double-nesting in four write paths; added the OOX-E-063 group-props guard
to `delete_shape` (refuses removing the spTree/`nvGrpSpPr`). `tests/pptx_w5_shape_table_text.rs`:
42 tests. Codes OOX-E-062…074. (One subagent-reported "goldens 8/12" was a stale-binary artifact,
not real drift — see the golden note below.)

**Part 3 — acceptance harness (subagent C):** capability rows, guard probes, python-pptx
oracle tests, corpus sweeps + gap registry, and the Definition-of-Done verification pass.

**Part 3 deliverables:**
- 5 capability rows (`slide_ops`, `shape_ops`, `tables`, `rich_text`, `picture_crop` —
  Write) in `gp-core/src/capability.rs`.
- 5 `capability_guard` write probes (`pptx_write_slide_ops` / `_shape_ops` / `_tables` /
  `_rich_text` / `_picture_crop`), matrix-driven guards 4/4.
- 8 python-pptx read-back tests in `harness/pyoracle/test_write_parity.py` (90 total):
  add_slide-from-layout, full lifecycle chain (add → set-text + duplicate + move → delete),
  textbox geometry (pt→EMU), rich-run properties, three-batch table ops, picture crop,
  delete_shape media cascade, delete_slide notes cascade (zipfile-level).
- 13 corpus sweeps + **164 empirically-reconciled gap-registry entries** in
  `real_corpus_apply.rs` (96/96): add_slide/duplicate_slide/add_shape/delete_shape/
  add_table/add_run_text apply corpus-wide (26/26, 0 gaps); delete_slide/move_slide × 23
  single-slide files (OOX-E-058 refusal / identity-move byte-identity); the four table ops
  × 24 table-less files (OOX-E-040); set_picture_crop × 22 picture-less files.

**Writer defect found and fixed (minimal):** `op_pptx_move_slide` marked
`ppt/presentation.xml` dirty unconditionally, so an identity move re-serialized the part —
dropping the post-declaration newline and normalizing attribute order — producing a spurious
byte diff for a no-op. The fix skips the dirty mark when `position == current index`,
restoring the zero-patch doctrine (net-zero DOM → byte-identical package). With the fix,
single-slide moves fail the sweeps' strong check honestly ("no content part changed") and
are registered as gaps; the 31 lifecycle tests stay green.

**Pre-existing serializer observation (NOT fixed, reported):** the shared `xml.rs` DOM
stores attributes in a `BTreeMap` and does not preserve the whitespace between the XML
declaration and the root element, so EVERY dirty-part re-serialization (all three writers)
normalizes attribute order and drops that newline. Benign for real changes (output stays
valid OPC and reads back), but it means a no-op batch that touches any part is not
byte-preserving. W1.2's golden drift (§ below) is reader-side; this is write-side and
recorded here as future fidelity work.

**Golden re-bless (pre-existing drift, verified additions-only):** 4 pptx goldens
(shape_tree/theme/notes/charts) had drifted 8/12 — the uncommitted W1.2 reader surfacing
(`accent_color:*`, `theme_font:*`, `slide_size` element kinds, +11 `total_elements` each)
postdates the last bless (e1ea56c). Diffs verified additions-only (no removals, no semantic
changes, nothing from W5 harness/writer work), re-blessed via `run_goldens.sh` (regenerate
mode), checked: only the 4 drifted files changed, no absolute paths committed, **12/12** with
both the fresh debug and release binaries. **Process note:** `run_goldens.sh` prefers
`target/release/stichos` when present — the stale pre-W1.2 release binary on this machine
masked the drift from the lead's mid-track checks (which measured 12/12 after parts 1–2 while
a fresh debug build measured 8/12). Lesson: pin `STICHOS_BIN` to a freshly built binary (or
rebuild release first) before trusting a golden run.

**Lead end-to-end verification (all measured on the final tree):**
- `cargo test --workspace --lib --no-fail-fast` → **2 456 pass / 0 fail / 2 ignored**
- `cargo test --workspace --all-targets --no-fail-fast` → **2 927 pass / 0 fail / 3 ignored**
- per package (all-targets): adapters-ooxml **736/0** (real_corpus_apply 96,
  pptx_w5_shape_table_text 42, pptx_w5_slide_lifecycle 31, capability_guard 4, …); gp-core
  **713/0**; cli **144/0/1**; adapters-odf **229/0**; oxfuzz **226/0**; mcp **93/0**
- `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` → **90 passed**
- `cargo fmt --check` clean; `cargo clippy --all-targets -- -D warnings` clean;
  `bash tools/check-deps.sh` exit 0; goldens **12/12**
- CLI smokes (release binary, corpus copies): add_slide(layout "0") → add_shape(name
  "SmokeBox")+add_run_text (same batch, name resolution) → add_table+set_table_cell_props →
  python-pptx reads back 2 slides, runs (bold/18pt/E2483A/Inter), 2×2 table, cell fill
  SOLID 101A2E anchor MIDDLE, original slide intact; set_picture_crop(0.25) → delete_shape →
  pic gone, media cascaded to zero parts, no dangling rels, CT clean; `finish --delete-leading
  1` on the 2-slide protected-readonly deck → leading slide deleted pure-Rust, slide2 remains,
  CT override dropped; `stichos validate` OK (2 checks) on all three outputs.

**Lead independent re-verification (all figures above re-measured by the lead on the final
tree — every number matched):** full workspace lib + all-targets suites, per-crate suites,
pyoracle, goldens (debug AND rebuilt release binaries), fmt, clippy `-D warnings`,
check-deps. Lead's own CLI smokes, beyond subagent C's: add+duplicate+move chain on
`merged-cells-pptx-001.pptx` (sldIdLst order verified byte-level: ids 256/257/258, move
reorders correctly) with `validate` OK; delete → part/rels/CT gone, python-pptx count correct;
error paths all honest with correct exit codes — bad layout_ref OOX-E-057, delete-last-slide
OOX-E-058, move out-of-range OOX-E-059, finish over-count CLI-E-001, finish `--com` on Linux
ENG-E-010, delete-last via finish OOX-E-058 (file left intact on every failure);
`pptx_set_picture_crop` twice in one batch merges into `<a:srcRect l="10000" r="5000"
t="20000"/>` and python-pptx reads back crop 0.1/0.2/0.05 exactly; `pptx_delete_shape` on a
picture cascades `ppt/media/image1.png` + blip rel to zero with `validate` OK;
LibreOffice converted both the lifecycle-patched and the shape/table-patched decks to PDF
without error (external fidelity check).

**Spec deviations (reported honestly):**
- The guard probe's cancel-out leg cannot use a byte-diff assertion: add_shape +
  delete_shape in ONE batch yields a BYTE-IDENTICAL package (the writer's zero-patch
  property — net-zero DOM re-serializes faithfully). The probe instead asserts via the direct
  writer (no errors, OPC-valid, added shape absent, original survives) and then runs a real
  guard_write delete against the added output.
- The lifecycle oracle test's spec text said "count back to 2"; honest arithmetic on the
  2-slide base is 2 + 1 added + 1 duplicated − 1 deleted = **3**. The test asserts 3 slides
  in the correct order plus the deleted slide's absence.

**What was NOT completed (honest list):**
- Attribute-order / post-declaration-whitespace preservation in the shared DOM serializer
  (write-side fidelity, above) — future work.
- `duplicate_slide` does not copy notesSlide parts (v1 limitation, documented in patch.rs).
- Same-batch add→edit chains: slide targets and duplicate sources resolve against the
  batch-start snapshot (chain batches; matches the W4 sheet-op doctrine). A slide added in
  batch N cannot be targeted by an op in batch N — cross-batch chaining verified working.
- W5 op names carry the `pptx_` prefix in op JSON (older pptx ops do not) — recorded in the
  sweep/registry op names.
- Still missing after W5 (out of the W5 op list, tracked in §3.4): picture fill-mode
  manipulation (stretch/tile/fillRect), shape copy, transitions/animations.
- `docs/support-matrix.md` sync, CHANGELOG, `project_concept.md` decision-log entry, version
  bump — W9/W10 scope, deliberately not touched here. AGENTS.md test counts WERE re-measured
  by the lead 2026-12-08 (W5 landed).
- W6 completed 2026-12-09 (§12); W7–W10 not started — owner-ordered sequence resumes at
  **W7 (PDF surface completion)**.

---

## 12. Session log (2026-12-09) — W6 completion (ODF honesty + parity)

**Execution model:** lead session + five sequential subagent sessions (one running at a
time, per owner instruction), each part lead-verified on the final tree before the next
began. SA-1 = W6.1+W6.2 (honest rejection + core ops); SA-2 = W6.3 (comment/style
surfacing); SA-3 = W6.4-a (odt+ods content ops); SA-4 = W6.4-b (ods table surgery + odp
ops); SA-5 = W6.5 (acceptance harness). SA-3's first launch returned EMPTY (infrastructure
failure — zero artifacts landed; verified via file inspection + test counts) and was
relaunched successfully. SA-4 required one lead-directed fixup session (defect below).

**SA-1 (W6.1+W6.2) — honest rejection + ID-addressed patching:** the legacy executor's
silent `vec![]` no-op arms are gone; every op routes through an applicability matrix with
four registered diagnostics — ODF-E-020 (op variant unsupported for ODF), ODF-E-021
(target id unresolvable / pseudo-cell with no DOM node), ODF-E-022 (operand not
applicable), ODF-E-023 (batch overlap) — registered in the gp-core diagnostics registry +
diag_gate. Resolution mirrors each reader's id issuance exactly (content-anchored reader
ids) AND aliases the `ir_convert` tagged ids `inspect` surfaces, so ids copied from
`stichos inspect` resolve; ODS `table:table-column` pseudo-cells honestly refuse (no DOM
node). Batches are atomic (all-or-nothing, batch-start snapshot); mutations are
byte-surgical spans applied right-to-left over original content.xml, written via
SurgicalWriter (untouched parts stream through byte-identical). Core ops: replace_text
(odt/ods/odp), set_cell_value (ods, typed-value honoring + float guard), delete
(odt/ods/odp), set_run_props (odt, direct fo:* formatting on text:span). SA-1+SA-2
together: workspace lib 2456 → 2514.

**SA-2 (W6.3) — comment/style surfacing:** new `comments.rs` (annotation feature nodes for
all three formats — `office:annotation` walked across content.xml, dc: lenient,
unique-name tagging with occurrence suffixes) and `styles.rs` (shared styles.xml parse +
folding into `StyleResolution`); odt populates `Document.resolved_styles`; ods/odp
`--styles` wired at the CLI layer (no IR field added — deviation, recorded below).
`inspect --annots` now counts ODF comments (odt 4 / ods 3 / odp 3 on the corpus fixtures).

**SA-3 (W6.4-a) — odt+ods content ops (73 tests):** docx_add_paragraph (odt — text:p
insert after the anchor span, style → text:style-name, runs → text:span fo:* direct
formatting), docx_set_table_cell (ods typed-value + odt first-text:p replace), set_style
(odt — styles.xml create/modify with %20-encoded machine names + display-name rule,
multi-part write; content.xml stream-copied byte-identical for style-only batches — W5
zero-patch doctrine), assign_style (odt — byte-exact text:style-name surgery),
set_cell_comment (ods — office:annotation inside the target cell sharing comment_writer's
exact XML shape, so the W6.3 reader reads back what was written; round-trip proven 3→4
comments). SA-3 found and fixed a real bug in its own modify path
(`<…text-properties>` emitted without the colon — corrupted output for self-closing-style
modifies; the combined-rewrite test caught it).

**SA-4 (W6.4-b) — ods table surgery + odp ops (91 tests + 6 fixup):** merge_cells /
unmerge_cells (ods) write LibreOffice's native encoding — captured empirically by the lead
(LO xlsx→ods conversion of a merged file): master cell `table:number-columns-spanned` /
`table:number-rows-spanned` + `<table:covered-table-cell/>` placeholders (bare in the
master's row, `number-columns-repeated`-carrying in rows below). LO fidelity proven
end-to-end: patched ods → LO → xlsx round-trip yields the `<mergeCell>` back.
write_formula (ods — first sheet, strict A1, ODF-native `of:` passthrough or OOXML-style
`=…` validated against the project formula engine then stored as `of:=…` with bare A1
args; LO evaluates the written formula — proven: `of:=SUM(A1:A3)` → `<v>6</v>`; no cached
value fabricated). Sheet lifecycle: add_sheet / delete_sheet / rename_sheet / reorder_sheet
/ copy_sheet (content.xml surgery; meta.xml not updated — v1; cross-sheet references not
rewritten — mirrors xlsx W4). odp: set_shape_props (geometry only — svg:x/y/width/height,
pt→cm exact at 3 decimals; rotation/fill/line refuse ODF-E-022) + set_slide_text
(plain-text v1; slide ids indexed; both text-container shapes — nested office:text and
direct text:p — handled).

**Defect found by lead verification and fixed (SA-4 fixup session):** `ods_row_has_cell`
requires ≥1 direct `table:table-cell` child (mirroring the reader's row qualification), so
a row whose cells were ALL replaced by covered placeholders — exactly what a FULL-WIDTH
multi-row merge produces — drops out of the slot list, shifting every row coordinate below
it. Consequence: merge→unmerge on such files refused with a misleading "structure
inconsistent" error, and any slot-coordinate op on a file containing fully-covered rows
would SILENTLY misaddress (an INV-2 violation in spirit). Fix (option B — keep the
reader-mirror invariant, never misaddress): `ods_fully_covered_rows` detection + ODF-E-022
refusals at six sites (merge would-create guard + existing-sheet guards on merge/unmerge/
write_formula/set_cell_comment/docx_set_table_cell); set_cell_value exempt (ID-addressed —
index and reader skip consistently, verified). Full-width H=1 merges still accept (the
master's row keeps its cell). Round-trip proven on long-tables-ods-001.ods: partial-width
merge A2:B3 → unmerge → 600/600 cells restored, zero spanned/covered artifacts.

**SA-5 (W6.5) — acceptance harness:** capability rows for odt (paragraphs/styles/tables/
rich_text ReadWrite, comments Read — the odt comment WRITE path is comment_writer sugar,
not a PatchOp), ods (sheets/cell_values/formulas/cell_comments ReadWrite, merges Write —
the reader does NOT surface the LO-native written encoding, recorded honestly), odp
(slides Read, shape_ops/text Write — geometry-only/plain-text v1, no read surface). New
`adapters-odf/tests/capability_guard.rs` (4 tests — a probe for every claimed direction,
19 routes) + `adapters-odf/tests/real_corpus_apply.rs` (9 tests — read half: all 69 corpus
blobs parse, 24 odt / 21 ods / 22 odp; write half: odt docx_add_paragraph 24/24, ods
add_sheet 21/21, odp set_slide_text 18/22 with the 4 image-first-shape files
gap-registered as executor-refusal:ODF-E-022; limitation registry: 12 entries — 9
cross-checked against the capability matrix, 3 behavioural: lossy unmerge, full-width
merge refusal, fully-covered-row slot-op refusal; op-coverage test: all 19 routes covered
by sweep / guard probe / pyoracle). The ooxml capability_guard skips odt/ods/odp via
`is_skipped_format` (dependency-DAG reason documented; its 4 invariant tests stay green).
pyoracle: 12 stdlib-only ODF tests (zipfile + ElementTree; odfpy BANNED — GPLv2 per
harness/requirements-dev.txt), 102 total.

**Lead end-to-end verification (all measured on the final tree):**
- `cargo test --workspace --lib --no-fail-fast` → **2 684 pass / 0 fail / 2 ignored**
- `cargo test --workspace --all-targets --no-fail-fast` → **3 168 pass / 0 fail / 3 ignored**
- per package: adapters-odf **470/0** all-targets (lib 457 + capability_guard 4 +
  real_corpus_apply 9); adapters-ooxml **736/0**; stichos-core **713/0**; cli **144/0/1**;
  mcp **93/0**; oxfuzz **226/0**
- `python3 -m pytest harness/pyoracle -q` → **102 passed** (90 baseline + 12 ODF)
- goldens `run_goldens.sh --check` (STICHOS_BIN pinned to a fresh debug binary) → **12/12**
- `cargo fmt --check` clean; `cargo clippy --workspace --all-targets -- -D warnings` exit 0;
  `bash tools/check-deps.sh` exit 0
- CLI end-to-end battery (corpus copies, `apply --direct --apply`): odt replace_text +
  docx_add_paragraph in one batch (both changes present); odt set_style + assign_style in
  one batch (changed_parts = content.xml + styles.xml); ods partial-width merge + unmerge
  round-trip (600/600 cells); ods set_cell_comment (annotation count 3→4 through
  `inspect --annots`); ods write_formula (LO evaluates → 6); odp set_slide_text +
  set_shape_props (10pt → 0.353cm exact); refusal paths all honest with correct codes and
  NO output file (bad anchor ODF-E-021, run-anchor ODF-E-022, pseudo-row A1 ODF-E-021,
  full-width multi-row merge ODF-E-022, odp rotation ODF-E-022, delete-only-sheet
  ODF-E-022, needle-not-found ODF-E-021). LibreOffice converted every patched output
  (odt/ods/odp) to PDF without error.

**Empirical grounding (lead probes, recorded for future sessions):**
- LO merge encoding captured from a merged xlsx → LO → ods: master
  `table:number-columns-spanned="2" table:number-rows-spanned="3"` + bare
  `<table:covered-table-cell/>` in the master's row + `<table:covered-table-cell
  table:number-columns-repeated="2"/>` in rows below. The corpus merged-cells-ods fixtures
  use the same spanned-attribute convention but a non-standard `<covered:table-cell/>`
  local name — do NOT chase the fixtures.
- The reader's `parse_covered` (ods.rs) expects a project-specific `covered-cell` +
  `formula`-attr convention NO corpus file uses (dead code) — written LO-native merges are
  NOT surfaced as `merged_ranges` (capability row ods.merges = Write only; gap-registered).
- `of:=SUM(A1:A3)` (bare A1 args, no brackets) IS evaluated by LO (→ 6) — the passthrough
  translator is LO-compatible; the project formula engine parses the same body.
- pt→cm conversion (×2.54/72, 3 decimals) verified exact.

**What was NOT completed (honest list):**
- Deferred op families (honestly refused ODF-E-020/022 + gap-registered): row/col
  insert-delete (needs the ref-shift engine port), odp slide lifecycle, sort_range,
  conditional formatting, data validation, freeze panes, autofilter, page setup, defined
  names, protection, row/col dimensions, cell styles, cell hyperlink, hyperlinks,
  insert_picture, set_cell_rich, generic insert/track_insert/track_delete on the ODF patch
  path.
- ODS merge READ-side alignment (parse_covered dead code vs the LO-native written
  encoding) — the write side is LO-faithful; the read side is deferred.
- Full-width multi-row merges refuse (fully-covered rows break the coordinate layer);
  unmerge does not restore covered values (lossy, mirrors xlsx).
- write_formula fabricates no cached value; cross-sheet formula references are not rewritten
  on rename/delete (v1, mirrors xlsx W4); meta.xml is not updated by sheet-lifecycle ops.
- set_style/assign_style are odt-only; odt comments are Read-only on the matrix (the write
  path is comment_writer sugar, not a PatchOp); odp shape_ops/text are Write-only (no read
  surface); odp rotation/fill/line refuse.
- 4 odp corpus files (image-textwrap-odp-001/002, scanned-ocr-odp-001/002): the
  kind-degenerate shape id addresses the first shape (an image frame) → set_slide_text
  refuses ODF-E-022; gap-registered.
- Pre-existing reader observations recorded, NOT fixed: entity-bearing comment text
  surfaces escaped (no unescaping anywhere — spans are byte-based); the ODP reader emits
  ElementId::new() random-ID WARNINGs during apply; formulas-cached-ods-001's bracket
  formulas are dropped by LO on ODS→XLSX (also true of the unmodified corpus file); the ods
  reader's ci-advancement counts "covered-cell"/"empty-cell" local names (LO's
  "covered-table-cell" is not counted); number-rows-repeated is not expanded (reader +
  index consistent); ODS pseudo-row A1 offset (A1 refuses on sheets with table-column
  repeats — the first REAL row is A2 there).
- Spec deviations (recorded): ods/odp `--styles` via CLI wiring instead of an IR field
  (SA-2); set_style machine name = style_id percent-encoded with display-name = name (SA-3);
  write_formula bare-args passthrough instead of bracket translation (SA-4, LO-proven);
  full-width H=1 acceptance demonstrated on a 3-column grid (a literal 1-column H=1 merge
  is a single cell, refused separately).
- `docs/support-matrix.md` sync, CHANGELOG, `project_concept.md` decision-log entry, version
  bump — W9/W10 scope, deliberately not touched here. AGENTS.md test counts WERE re-measured
  by the lead 2026-12-09 (W6 landed).
- W7–W10 not started; owner-ordered sequence resumes at **W7 (PDF surface completion)**.

## 13. Session log (2026-12-09) — W7 completion (PDF surface completion)

**Execution model:** lead session + three sequential subagent sessions (one running at a
time, per owner instruction), each part lead-verified on the final tree before the next
began, plus one lead-directed fix-up session during SA-3 verification (three defects,
below). SA-1 = read-side prerequisites; SA-2 = redaction wiring; SA-3 = forms + inspect
nodes + capability rows + oracles. Nothing committed during the session (tree carries the
uncommitted W2–W6 work); docs limited to this plan + the impacted AGENTS.md lines.

**SA-1 (prerequisites) — the corpus PDFs were unreadable:** `try_decompress` was a no-op,
so every FlateDecode corpus stream yielded nothing (inspect showed 2 elements per PDF).
Real FlateDecode via `flate2` (ADR-0013 pre-approved; single `/Filter` only, images and
`/DecodeParms` chains skipped honestly, 64 MiB cap, raw fallback on error). `PdfPage`
gained `obj_num` (page-tree attribution); the annotation readers learned indirect
`/Annots`, string `/Subtype` (`/Highlight` parenthesised — the corpus shape), and page-tree
attribution; the outline page map stopped matching pages by MediaBox dimensions (fragile)
and keys off real object numbers. Workspace lib 2684 → 2696.

**SA-2 (W7.1 redaction + read-side):** `text.rs` now walks the page tree in order and
resolves `/Contents` as Ref-or-Array (the fixtures keep the real content in the SECOND
stream — extraction found nothing before); same-type/same-page annotations got occurrence
ordinals (highlight-002 reads 2, was 1) and both readers mint identical ids. The redaction
write path was rebuilt: the old arm pushed Replace AND Delete for the same content object
(Delete won in the xref → freed object → dangling page `/Contents` → invalid output), with
an empty stream dict (no `/Length`, stale `/Filter`) and a bogus `/P`. New: Replace-only
in-place, decompressed surgery written back raw with correct `/Length`, real page object
number in `/P`, minimal valid `/Redaction` dict, per-stream honest PDF-W-006 when surgery
removed nothing (encrypted → PDF-E-008, signed → PDF-E-007 unless `--force` → GP-S-002);
PDF-W-007 registered but never emitted (the writer is atomic — unreachable by design).
Dead `redact.rs` API + its debug `eprintln!` deleted. Wired as `stichos annots redact` +
MCP `redact_region` (tools 24 → 25); default output `<stem>.redacted.pdf`, never in-place,
no journal_id (the resolve verb's uuid journal_id is not a real journal commit — not copied;
reported). E2E verification also forced four shared incremental-writer defect fixes:
`>>stream` glued without EOL, chunk-relative `startxref`, concatenated array rendering with
decimal-less Reals (`[0720612792]`), and 19-byte xref entries. Corpus sweep
`real_corpus_apply.rs`: 12-blob read counts vs pikepdf ground truth + redact half (10
unsigned blobs: accepted, append-only, lopdf-parseable, page text gone, `/Redaction`
present) + signed half (001 refuses/force-proceeds; **002's undetected-signature defect
asserted against the real blob**, not trusted) + 6-entry limitation registry. Workspace lib
2707 / all-targets 3195.

**SA-3 (W7.2 forms + W7.3 inspect nodes):** `parse_acroform` wired into `to_pdf_document`
(`form_fields` was `vec![]`); `PdfFormField` gained `obj_num`; `/Kids` recursion with
visited-set + depth cap; indirect `/Fields` and `/Kids` resolution. The stub
`set_form_field_value` (detached `Add` of a `/V`-only object — could not fill anything)
was replaced by a real route (`form_fill.rs`): in-place `/V` Replace at the field's own
object number, stale `/AP` dropped + PDF-W-008 always recorded on real writes, refusals
encrypted → PDF-E-011, `/Sig`/`/Btn`/multi-select/readonly → PDF-E-013 (readonly
overridable with `--force` → PDF-W-009 transparency), signed → PDF-E-007 + GP-S-002.
(PDF-E-009/010 were already registered for qpdf-check — the form codes took the next free
slots; deviation, recorded below.) Wired as `stichos form list|fill` (verbs 24 → 25) +
MCP `list_form_fields`/`fill_form_field` (tools 25 → 27; `list_form_fields` idempotent
true — read-only). Inspect tree: per-page `annotation` nodes + root-level `form_field`,
`outline`, `diagnostic` nodes (form diagnostics — XFA PDF-W-004 included — can no longer
vanish; no empty shells; coordinate manifest filtered to `tag=="text"` so annotations can't
masquerade as text bboxes). `pdf` capability rows: text/annotations/outlines Read,
form_fields ReadWrite, redaction Write, encryption None — guarded by the new
`adapters-pdf/tests/capability_guard.rs` (ODF-guard doctrine; 6 tests) + sweep form half +
limitation registry. pyoracle `test_pdf_parity.py` (4 tests, pikepdf): fill read-back
(`/V` in place, `/AP` gone, input hash stable), redact read-back, annotation-count
cross-check over all 12 blobs (damaged-001 asserted AS MEASURED: stichos 1 via GP-A-004
orphan pickup vs pikepdf 0). Workspace lib 2728 / all-targets 3226 / pyoracle 106.

**Lead verification + fix-up session (three defects found, fixed, re-verified):**
1. **Readonly read from `/Ff` instead of `/F`** — the fill route checked `/Ff` bit 0;
   readonly is `/F` bit 1 (Table 228), and the unit fixture had baked in `/Ff 1`. A
   correctly flagged readonly field was silently FILLED (CLI smoke proved it: `/F 1` →
   accepted). Fixed in both the fill route and `parse_single_field`'s
   `PdfFormFieldFlags` (which also fed `form list`'s readonly column — reported False for
   a readonly field); fixtures switched to `/F`; regression test added (`/Ff 1` alone is
   NOT readonly).
2. **Inline `/Fields` entries silently dropped** — signed-pdf-001/002 embed the field dict
   directly in `/Fields` (no reference); `ref_obj_num()` → None → `continue`. The read
   surface reported 0 fields for documents that carry one. Fixed: inline dicts surface
   with the obj_num 0 sentinel + new **PDF-W-010** (registered + emitted); the fill route
   refuses unaddressable inline fields (Plain, exit 1); sweep + capability guard accept the
   sentinel; limitation-registry entry rewritten to the post-fix truth.
3. **String-typed `/Type (/Sig)` unrecognized** — signature fields carrying `/Type` as a
   string (and no `/FT`) parsed as "unknown" and passed the `/FT`-only sig refusal. Fixed:
   `type_name_of`-based `/Type` Sig detection in `parse_single_field` (→ "signature") and
   in the fill-route refusal (PDF-E-013; force does NOT unlock signature fields); tests
   added.

**Final verification (measured 2026-12-09, post-fix-up):** workspace lib **2 731 / 0 / 2
ignored**, all-targets **3 229 / 0 / 3**; adapters-pdf all-targets **207 / 0 / 2** (lib
196, capability_guard 6, real_corpus_apply 5); stichos-core 710 lib + 3 diag_registry; cli
147 / 0 / 1; mcp 93 / 0; odf 470 / 0; ooxml 736 / 0; oxfuzz 226 / 0; pyoracle **106 / 0**;
goldens **12 / 12** against a freshly built release binary; `cargo fmt --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `tools/check-deps.sh` clean. CLI
smokes: redact e2e verified with pikepdf (append-only prefix invariant, surgical removal
`BT /F1 12 Tf 72 740 Td   ET`, `/Redaction` object with real `/P` reference, replaced
stream `<</Length 28>>` without `/Filter`, 20-byte xref entries) + LibreOffice render;
signed redact refusal exit 1 (PDF-E-007, no output file); form fill e2e (`/V` in place,
`/AP` gone, input hash stable); readonly refusal PDF-E-013 + force → PDF-W-009; inline
field refusal exit 1; `form list` readonly column True for `/F 1`; MCP `tools/list` = 27
incl. `redact_region`/`list_form_fields`/`fill_form_field`; inspect kinds probed:
`{page, pdf, text, annotation}` on the corpus annot blobs, `{form_field, diagnostic}` on
signed-pdf-001 (the inline sentinel surfaces PDF-W-010 as a node), `outline` verified on
synthetic fixtures (no corpus blob carries /Outlines).

**What was NOT completed (honest list):**
- `annots resolve` still computes mutations but never persists output (pre-existing;
  reported, not fixed — W8+); its MCP `journal_id` is a fresh uuid, not a real journal
  commit (pre-existing pattern; redact/fill deliberately do NOT fabricate one).
- signed-pdf-002 signature DETECTION defect: the blob writes `/Subtype
  (/Adbe.pkcs7.detached)` capitalised, `/Adobe.PPKLite`, `/SigFlags 3`, parenthesised
  `/Type (/Sig)`; `detect_signatures` scans lowercase spellings only → treated as unsigned
  (redaction/fill proceed on it under the current gate). Asserted in the sweep so closing
  it forces a registry shrink. C13 territory — reported, not fixed.
- The `/Redaction` marker is an orphan object (not spliced into the page's `/Annots` —
  pre-existing `AnnotOp::Add` gap); readers surface it via GP-A-004 orphan pickup.
- No appearance-stream regeneration on form fill (PDF-W-008 by design); XFA forms fill at
  the AcroForm level only (PDF-W-004 propagates).
- `/Btn` (checkbox/radio/pushbutton) and multi-select `/Ch` refuse PDF-E-013; single-value
  `/Ch` + `/Tx` are the supported v1. Hierarchical `/Parent` name inheritance not
  implemented (kids carry their own `/T`); mutation generation always 0.
- Multi-select bit-21 position NOT independently verified against a reference
  implementation — the `/V`-is-Array signal is the unambiguous one; over-refusal is visible
  (PDF-E-013), and under-refusal is caught by the array signal in the common case.
- Inline `/Fields` entries are surfaced (obj_num 0 + PDF-W-010) but NOT addressable for
  fill (no route rewrites array-embedded dicts).
- Encrypted refusals are synthetic-only (no encrypted corpus blob); no corpus blob exposes
  an ADDRESSABLE AcroForm field (limitation registry; sweep fails loudly if that changes).
- Non-Flate filters / `/DecodeParms` chains: surgery operates on decompressed bytes;
  undecodable streams stay raw → honest PDF-W-006. Image-only pages: no text operators →
  PDF-W-006 + marker; pixels are not redacted.
- Inline (non-reference) `/Kids` entries in the page TREE are skipped by the pre-existing
  walker (same sentinel class as the form-inline fix; no corpus fixture; reported, not
  fixed). Nested `/Pages` trees ARE traversed (recursive).
- Redact/fill routes do no journaling and report no journal_id; dry-run reports
  `output_size == original_size` (nothing written).
- Non-form parse diagnostics still do not surface in inspect (only form diagnostics become
  `diagnostic` nodes, per SA-3 scope).
- PDF-W-007 registered but never emitted (atomic writer — unreachable by design).
- Spec deviations recorded: diagnostic renumbering (PDF-E-009/010 taken by qpdf-check →
  form refusals use PDF-E-011/E-013/W-008/W-009/W-010); redaction exposed as `annots
  redact` rather than `annotate --redact` or `apply --ops redact*` (`apply` refuses PDFs —
  GP-I-005, `PdfPatchExecutor` is a stub); `list_form_fields` MCP idempotent true.
- `docs/support-matrix.md` sync, CHANGELOG, `project_concept.md` decision-log entry,
  version bump — W9/W10 scope, deliberately not touched here. AGENTS.md impacted lines
  WERE re-measured by the lead 2026-12-09 (W7 landed).
- W8–W10 not started; owner-ordered sequence resumes at **W8 (escape hatch + scripting
  parity)**.

## 14. Session log (2026-12-11) — W8 completion (escape hatch + scripting parity)

**Scope:** clause-4 W8 — (1) the `xml_patch` raw-XML escape-hatch PatchOp and (2) the
Rhai `script` document API. Executed under the one-subagent-at-a-time owner ordering:
subagent A (main implementation) → lead verification (found three gaps) → subagent B
(strictly-scoped follow-up) → lead re-verification + this record.

**Subagent A — main implementation:**

- *Part 1 (`xml_patch`):* additive `PatchOp::XmlPatch { part, xpath, action, xml?, attrs? }`
  + `XmlPatchAction` enum in `gp-core/src/patch.rs` (IR-level `apply_op` marker arm,
  MergeCells-style); new `adapters-ooxml/src/xml_patch.rs` (~1 550 lines): strict
  hand-rolled XPath-subset evaluator (grammar in the module doc; unsupported syntax is a
  parse error → OOX-E-077, never silently mis-evaluated) + atomic all-or-nothing applier
  (zero matches → OOX-E-076; missing part → OOX-E-075; bad operand → OOX-E-078; C10 policy
  gate on the target part → OOX-E-079; root-removal guard). Wired as an executor pre-pass
  in `OoxmlExecutor` (docx/xlsx/pptx) BEFORE the format writers — the writers carry
  explicit already-applied arms; `check_policy` classifies the op `MacroPartWrite`
  (element-level DOM write, not part deletion); revisions-on batches emit warning
  OOX-W-400 (raw edits are not revision-tracked). Diagnostics OOX-E-075…079 + OOX-W-400 +
  RHI-E-007/008 registered (+ `diag_registry` test extended). Capability rows `raw_xml`
  (docx/xlsx/pptx → Write; odt/ods/odp → explicit None) with executor-route guard probes
  (the route IS the pre-pass, so the guards go through `OoxmlExecutor`, not writer-direct).
  Tests: `xml_patch_w8.rs` 16 integration tests (byte-visible diffs with honest
  changed-part reporting, untouched-parts byte-identity, multi-part + mixed batches, every
  refusal code, batch atomicity, policy layering — a policy passing the part-name
  heuristic but not the real part URI still refuses — revisions warning); ~29 module unit
  tests (evaluator grammar + applier semantics incl. identity set_attr byte-stability);
  3 corpus sweeps (marker-attr set_attr on the main part, byte-visibility asserted) +
  gap-registry hygiene; ODF honest refusal pinned (table-driven ODF-E-020 case in
  `patch_executor.rs` + `real_corpus_apply.rs` limitation test → registry now 13 entries);
  `revision_writer.rs` XmlPatch arm; `xlsx.rs::first_sheet_extent` helper (for Part 2).
- *Part 2 (script document API):* `gp-core/src/script.rs` — `DocumentApplier` trait
  (host-injected; gp-core never touches the filesystem) + `ScriptDoc` handle +
  `run_script_with_doc`; journal list shared between the sandbox and the doc handle.
  CLI: `script --doc/--output/-o/--direct/--author` flags; `CliDocumentApplier` routes
  through the SAME format executors as `apply` (OoxmlExecutor / OdfPatchExecutor / PDF
  GP-I-005 refusal) and writes the sidecar `<stem>.edited.<ext>` (or `--output`);
  `first_sheet_extent` seeds `doc.append`'s next row + worksheet part. MCP: `script_tool`
  gained `doc`/`output`/`direct`/`author` params (schema_version 1.2.0 → 1.8.0; the two
  version-pin tests are whitelist maintenance — the table already carried 1.6.0/1.7.0 from
  W7 — not weakened). Tests: `script_doc_w8.rs` 6 CLI integration tests; 15 gp-core unit
  tests; 4 pyoracle script oracles (`stichos script --doc` e2e: docx add_paragraph /
  xlsx append / pptx add_slide / format-mismatch refusal).

**Lead verification (round 1) found three gaps → subagent B (follow-up):**

1. *Missing pyoracle oracles for the new write op* (project convention: every new write
   op gets a dev-only oracle read-back — W3–W6 all have them): added 3 `_apply`-route
   tests (docx append_child → python-docx read-back; xlsx set_attr → openpyxl loads +
   ET sees the marker; pptx `<p:sldSz>` cx doubling → python-pptx `slide_width`).
   Empirical finding: openpyxl's strict serialisable descriptors REJECT unknown attrs on
   workbook-root/`<sheet>` elements (reproduced) — the oracle targets `<sheetData>` in
   the worksheet part, which tolerates them.
2. *Scripts could not reach the escape hatch* (W8 is titled "escape hatch + scripting";
   only the hardcoded `doc.append` touched XmlPatch): added `doc.xml_patch(part, xpath,
   action[, xml|attrs])` — all three actions, arity-4 overloads resolved by fourth-arg
   type (verified empirically on rhai 1.26), operands validated BEFORE queueing (unknown
   action / missing / mistyped / empty → honest refusal; attr values strings-only — no
   dishonest coercion), NO format gate (an ODF doc queues and refuses at commit with
   ODF-E-020 → RHI-E-008 — verified end-to-end on corpus `cjk-text-odt-001.odt`).
3. *`apply_patch` honesty (INV-2)*: the sandbox `apply_patch(path, ops)` returned a fake
   content-hash journal id and claimed success WITHOUT applying — even with a document
   attached. With an applier attached it now EXECUTES for real (`DocContext` on
   `SandboxShared`: path-consistency check (trimmed string equality — gp-core never
   canonicalizes) → RHI-E-007 on mismatch; ops-JSON parse errors honest; batch refusal →
   RHI-E-008 carrying the executor's codes; synthetic `script-{hash16}` journal id, same
   convention as `doc.commit`). WITHOUT `--doc` the legacy stub is byte-identical (the
   existing tests pin it and were not modified).
   Follow-up also added: 10 gp-core unit tests, 5 CLI integration tests (docx
   append_child / xlsx set_attr / apply_patch real execution + sidecar read-back /
   path-mismatch refusal / ODF refusal at commit), 1 pyoracle script-route xml_patch
   test.

**Lead verification (final, measured 2026-12-11, post-follow-up):** `cargo fmt --all
--check` clean; `cargo clippy --workspace --all-targets -- -D warnings` clean;
`tools/check-deps.sh` 0 errors. Workspace lib **2 784 / 0 / 2 ignored**, all-targets
**3 313 / 0 / 3** (baseline 2 731/0/2 and 3 229/0/3; a plain `cargo test --workspace`
run additionally shows the pre-existing lint `formula_parity` doctest as the 4th ignore —
`--all-targets` excludes doctests, matching the baseline convention). Per-crate
all-targets: stichos-core **737 / 0** (lib 734 + diag_registry 3), adapters-ooxml
**784 / 0** (lib 441, xml_patch_w8 **16**, real_corpus_apply **99**, capability_guard 4,
remainder as §13), adapters-odf **471 / 0** (lib 457 — the ODF-E-020 pin is a
table-driven case, not a new test fn —, capability_guard 4, real_corpus_apply **10**),
cli **158 / 0 / 1** (`script_doc_w8` **11**), mcp **93 / 0**. pyoracle **114 / 0**
(61 cross-check + 4 PDF parity + **49 write-parity**, +8 W8); goldens **12 / 12** against a
freshly built release binary. CLI smokes (release binary, independent of the test
suite): xml_patch append_child via `apply` → python-docx read-back + `validate` ok +
`journal_id` present; set_attr+remove batch; zero-match refusal OOX-E-076 with NO output
file; ODF refusal ODF-E-020 with NO output file; revisions-ON → OOX-W-400 + accepted;
`script --doc`: docx `add_paragraph` / xlsx `append` (openpyxl read-back, typed int+float
cells) / pptx `add_slide` (python-pptx read-back, 1→2 slides); no-doc refusal RHI-E-007;
format-mismatch RHI-E-007; script `xml_patch` append_child+set_attr (Rhai map literal);
unknown-action honest refusal; `apply_patch`-with-doc real execution + sidecar read-back;
path-mismatch RHI-E-007; ODF `xml_patch` via script → RHI-E-008 wrapping ODF-E-020.
AGENTS.md impacted lines re-measured by the lead 2026-12-11 (W8 landed).

**Deviations from the clause-4 spec (recorded honestly):**

1. *Script surface:* one format-gated `doc` handle (`doc.add_paragraph` / `doc.append` /
   `doc.add_slide` / `doc.xml_patch` / `doc.pending` / `doc.commit`) instead of the
   plan's illustrative `doc.`/`ws.`/`prs.` triple-object notation — `ws.append([...])` is
   `doc.append([...])` (FIRST sheet only in v1, no sheet selector), `prs.add_slide(layout)`
   is `doc.add_slide(layout)`. The clause-4 notation was illustrative ("mirroring lib
   ergonomics"); a single handle keeps the Rhai dispatch simple (rhai 1.26 method syntax
   resolves on the scoped `doc` global).
2. *`doc.add_paragraph` takes an explicit anchor* (`para:N` positional form — the same
   convention the W3 ops and pyoracle already use) rather than auto-appending at the
   document end.
3. *`doc.append` does not update the worksheet `<dimension>` ref* (advisory in OOXML;
   openpyxl recomputes on load — proven by the oracle read-back).
4. *Script-path journal ids are synthetic* content-hash entries (`script-{hash16}`),
   consistent with the pre-existing sandbox model; real `Journal` store commits remain on
   the `apply` verb path (which journals XmlPatch as `JournalAction::Replace` —
   smoke-verified). `apply_revision_patch` remains the legacy stub even with a doc
   attached (no applier route for revision ops in v1).
5. *Corpus sweeps use marker attributes* (`w:guard`/`zznetGuard`, "absent before,
   present after" byte-visibility) rather than semantic-identity set_attr; identity
   byte-stability is covered by unit/integration tests instead. The xlsx pyoracle target
   is `<sheetData>` because openpyxl rejects unknown attrs on workbook-root/`<sheet>`
   (empirical finding, see above).
6. *Path mismatch reuses RHI-E-007* (no new codes per the follow-up constraint); the
   check is trimmed string equality (gp-core never touches the filesystem — no
   canonicalization; `ScriptDoc::new` path `None` = host declared no path → no check
   possible, documented v1 limitation).
7. *MCP `script_tool` schema_version 1.2.0 → 1.8.0* (main session; the follow-up was
   description-only). The stale test comment ("1.0.0, 1.1.0, or 1.2.0") pre-dates W8
   (the table already carried 1.6.0/1.7.0) and was left as-is.
8. *Capability-guard `raw_xml` probes route through `OoxmlExecutor`* (not writer-direct)
   because the xml_patch route IS the executor pre-pass; writers carry explicit
   already-applied arms.

**What was NOT completed (honest list):**

- ODF/PDF `xml_patch`: the escape hatch is OOXML-scoped — ODF refuses honestly
  (ODF-E-020, pinned in two test layers + limitation registry), PDF has no write-back
  route at all (GP-I-005, pre-existing). Gap-registered, not fixed.
- `doc.append` is first-sheet-only; `next_row` seeds from `first_sheet_extent` (max
  `<row r>`); no sheet selector and no `<dimension>` update in v1.
- Mixed `apply_patch` + `doc.commit()` in ONE script: both flow through the same
  applier/output sink, so the sidecar reflects the LAST batch only (v1 semantics; edge
  case recorded, not tested, not fixed).
- Script-side `xml_patch` attribute values are strings-only (the DOM stores attribute
  values as strings; non-string Rhai values refuse with key + type name).
- The XPath subset is strict BY DESIGN (no `position()` beyond `[N]`/`[last()]`, no
  unions, no `..`, no `text()`, no whitespace tolerance) — unsupported syntax refuses
  OOX-E-077 rather than approximating.
- Dirty-part re-serialization normalizes attribute order + drops the post-declaration
  newline (pre-existing `xml.rs` behavior shared with the W3–W5 writers; rides along on
  real changes — documented in the variant doc comment; identity set_attr on an
  untouched part stays byte-stable).
- `apply_revision_patch` stub + no journal-store commit on the script path (synthetic ids
  only — deviation 4 above).
- The `annots resolve` persistence gap (§13 "W8+") was NOT taken into W8 — clause-4 W8
  does not include it; deferred to W9+.
- W9–W10 not started: `docs/support-matrix.md` sync, `project_concept.md` decision-log
  entry for the escape hatch, CHANGELOG, version bump 0.3.0 — W9/W10 scope, deliberately
  not touched here. Owner-ordered sequence resumes at **W9 (oracle & verification
  expansion)**.

## 15. Session log (2026-12-11) — W9 completion (oracle & verification expansion)

**Scope:** clause-4 W9 (5u): pyoracle read-back for every new write op, bidirectional
gap-registry extension + corpus-sweep audit for the new ops, and the stale-doc fixes
(`docs/support-matrix.md` retracted table, `docs/remaining-work.md` formula counts).

**Execution model:** lead session + ONE subagent session (sequential, per owner
instruction — "ideally running one, but never more, at any time"). The subagent landed
the two code deliverables; the lead performed the audit, the doc-sync, and the
independent end-to-end re-verification of every subagent claim (full suites re-run after
hand-off, W4 model).

**Lead audit (measured before any edit — this is what scoped the session):**
- **Oracle coverage:** 46/47 new write ops already had a pyoracle read-back test
  (W3 docx 16/16, W4 xlsx 15/15 + the CF/DV extensions, W5 pptx 12/13, W6 ODF all routed
  ops, W7 PDF 4 pikepdf tests, W8 xml_patch ×3 + script ×5). The single gap:
  `pptx_delete_table` (routed + Rust-tested in `pptx_w5_shape_table_text.rs`, swept in
  `real_corpus_apply.rs`, but no python-pptx read-back).
- **Registries/sweeps:** ooxml gap registry bidirectional and extended (legacy + W4 ×37 +
  W5 ×164 + xml_patch sweeps; `gap_registry_is_consistent` hygiene test green). W3 docx
  ops are deliberately outside the corpus sweeps (registry header comment: evidence =
  capability_guard + pyoracle) — but that exclusion was comment-only, unenforced. ODF
  (`odf_op_coverage` + 13-entry limitation registry cross-checked vs `CAPABILITIES`) and
  PDF (limitation registry + read/redact/form sweep halves) verified sound by reading.
- **Stale docs:** support-matrix retracted 26-row feature-parity table (false in both
  directions per its own 2026-11-27 retraction note), stale test counts (23/24 MCP tools
  vs actual 27; "Phase-5 Surface (current)"), remaining-work "126 formula tests" (module
  now measures 232) and Track F rows (F1–F4 implemented but marked pending; F1 still said
  XNPV/XIRR "refused unless implemented").

**Subagent 1 (the only subagent session) — two deliverables:**
1. `test_pptx_delete_table` in `harness/pyoracle/test_write_parity.py`: add-table →
   delete by read-back `shape_id` → delete default-first-table; python-pptx asserts the
   table is gone, the "Base Box" textbox survives, the slide count stays 2, and slide 1's
   title is intact. Placed after `test_pptx_table_ops`, neighbour style, no comments.
2. `ooxml_op_coverage` in `crates/adapters-ooxml/tests/real_corpus_apply.rs` (mirrors
   `odf_op_coverage`): 47 `OP_ROUTES` (wire, variant, format) + 8 `LEGACY_WIRES`;
   FORWARD — every new route has ≥1 acceptance source (corpus sweep `run_sweep("<wire>"`,
   guard probe `PatchOp::<Variant>`, or pyoracle); REVERSE — every `"op"` name extracted
   from the pyoracle source must be a known wire (exact-name hand-rolled scanner,
   deliberately NOT substring: `merge_cells` ⊂ `docx_merge_cells`, `pptx_add_table` ⊂
   `pptx_add_table_row`), and every listed variant must exist in `patch.rs` source so the
   lists cannot drift from the enum. Summary line:
   `[op-coverage] 47 new OOXML routes all covered (sweep/guard/pyoracle); 55 pyoracle op names, all known`.

**Deviations from the task spec (recorded honestly):**
1. *patch.rs include_str path:* the spec's `../../../gp-core/src/patch.rs` resolves
   outside `crates/` — the subagent used `../../gp-core/src/patch.rs` per the
   verify-paths instruction. The pyoracle path was correct as written.
2. *Variant-existence check is substring-based* (`MergeCells` would still "pass" via
   `DocxMergeCells`) — reported by the subagent, accepted as a typo net (not a bijection
   proof); both variants exist today, so the check is accurate on the current tree.
3. *Oracle test uses `len(prs.slides)`* where neighbours use `prs.slides._sldIdLst` —
   equivalent on python-pptx 1.0.2 (verified by the passing test).
4. *rustfmt single-file:* `cargo fmt --check` flagged exactly one hunk workspace-wide (in
   the new test); `rustfmt` on that one file only, as authorized.

**W3-sweep decision (kept, now enforced):** the 16 W3 docx ops stay outside the corpus
sweeps per the documented W4 registry decision. Adding 16 docx sweeps was scoped out: it
is a W4-subagent-3-scale effort (resolvers + marker design + expected registry entries
like `docx_reply_comment` × comment-less files), its marginal value over the existing
guard + pyoracle + LO-render evidence is small, and it would have consumed the whole W9
budget. The new coverage net makes the exclusion machine-audited instead of
comment-only: if a W3 op ever loses its pyoracle/guard/sweep source, the suite fails.

**Lead end-to-end verification (all measured on the final tree):**
- `cargo test --workspace --lib --no-fail-fast` → **2 784 pass / 0 fail / 2 ignored**
  (unchanged — W9 touched no lib code)
- `cargo test --workspace --all-targets --no-fail-fast` → **3 314 pass / 0 fail / 3
  ignored** (baseline 3 313 + 1 `ooxml_op_coverage`)
- adapters-ooxml all-targets **785 / 0** (real_corpus_apply **100** = 99 + 1); the other
  crates unchanged (odf 471, pdf 207/0/2, gp-core 737, mcp 93, cli 158/0/1, oxfuzz 226)
- `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` →
  **115 passed** (114 + 1 `test_pptx_delete_table`)
- goldens `run_goldens.sh --check` (STICHOS_BIN pinned to debug) → **12 / 12 match**;
  `bash tools/check-deps.sh` → exit 0; `cargo fmt --check` clean;
  `cargo clippy --all-targets -- -D warnings` clean
- AGENTS.md impacted lines re-measured by the lead (W9 landed): workspace all-targets
  3 313→3 314, adapters-ooxml 784→785 (real_corpus_apply 99→100), pyoracle 114→115
  (write-parity 49→50, pptx W5 8→9); lib 2 784 unchanged.

**Doc-sync deliverables (lead):**
- `docs/support-matrix.md`: new **Capability matrix (product truth — measured
  2026-12-11)** section — 78 rows generated by a throwaway projection script directly
  from `CAPABILITIES` (no hand transcription; the section states the regenerate-never-
  hand-edit rule + the guard/net provenance); new **Current surface** section (27 MCP
  tools per `spec.rs` assert, 25 CLI verbs listed, schema 1.8.0, version 0.2.2, W10 gate
  pointer); Phase-5 header "(current)" → "(historical)"; the retracted Phase-8 table +
  legend + retraction note replaced by a 5-line retraction pointer (history preserved,
  false content removed); Test Counts section refreshed to the measured figures above
  with the superseded-figures note.
- `docs/remaining-work.md`: Rev 8 header note; Track F status block (F1–F4 ✅ with
  fixture paths, F6 ✅ refusal-branch GP-F-022 + C15 record, F5 🟡 — evaluator-side
  resolution + tests landed but `XlsxCellContext`/`OdfCellContext` do not supply
  `definedNames`, F7 🟡 — parser handles structured refs, production resolution unwired,
  F8 🟡 — 4 fixture files + `parity_formula.sh --ci` + C15 revision row landed; XIRR/
  XNPV/COUNTIF/RATE lack fixture pairs; open work listed); F1 row's stale "(still
  refused: XNPV, XIRR unless implemented)" corrected; P7-3 header updated; P3-b "126
  formula tests" annotated with the measured 232. §0 dated snapshot rows deliberately
  untouched (historical by convention).

**What was NOT completed (honest list):**
- **No corpus sweeps added for the 16 W3 docx ops** (decision above — the coverage net
  substitutes enforcement; a literal "corpus sweeps per W3–W5" reading would still want
  them; est. one full W4-subagent-3 session if the owner reverses the decision).
- **`annots resolve` persistence gap** (§13 "W8+", §14 "deferred to W9+"): NOT taken —
  clause-4 W9 does not include it, and neither does clause-4 W10. Still open; needs an
  owner call (W10 add-on or post-track).
- **Track F open items** (F5 production named-range wiring, F7 structured-ref
  resolution, F8 fixture completion): recorded as open in `docs/remaining-work.md`;
  they are Track F work, not clause-4 W9 work.
- **The reverse wire-check whitelist** covers the 8 legacy wires the ODF pyoracle
  section uses; a future pyoracle test exercising a DIFFERENT legacy wire needs a
  `LEGACY_WIRES` entry (the test's failure message says exactly that).
- **W10 not started:** `tools/parity_gate.sh`, `project_concept.md` decision-log entry
  for the escape hatch (D-number TBD) + verification log, CHANGELOG, version bump 0.3.0
  (no winget trigger — owner decision 5). Owner-ordered sequence resumes at **W10**.
- Pre-existing uncommitted tree state (all W2–W9 work uncommitted on `main`) untouched;
  no commits were made this session (owner has not requested any).

## 16. Session log (2026-12-13) — W10 completion (verification & release gate)

**Scope:** complete W10 per clause 4 — `tools/parity_gate.sh` + `project_concept.md`
decision/verification logs + CHANGELOG + version bump 0.3.0. One subagent (verification
only, no file modifications) ran the full test battery; the lead did everything else.
No commits were made (owner has not requested any).

**Deliverables (lead):**

1. **`tools/parity_gate.sh` (new, executable)** — the four clause-4 checks, nine
   sub-checks total:
   - **Check 1 — capability matrix complete:** embedded Python parses `CAPABILITIES`
     (line comments stripped first — they contain parens) from
     `crates/gp-core/src/capability.rs` and the `docs/support-matrix.md` table, then
     asserts an exact two-way bijection (nothing in the product missing from the doc and
     vice versa, no duplicate rows either side). Measured 78↔78.
   - **Check 2 — guards green:** `capability_guard` test targets of adapters-ooxml /
     adapters-odf / adapters-pdf (4/4/5 tests) + both op-coverage nets
     (`ooxml_op_coverage`, `odf_op_coverage`), each a separate `cargo test` invocation.
   - **Check 3 — pyoracle green:** `cargo build -p stichos` (skipped when `STICHOS_BIN`
     is set — the override is honoured) then `python3 -m pytest harness/pyoracle -q`
     (115 passed).
   - **Check 4 — duplicate-part check:** Python `zipfile` scan of all 157 zip-based
     corpus blobs (docx/xlsx/pptx/odt/ods/odp) for duplicate entry names — the OPC
     corruption class in §5's risk register; an unreadable zip is a hard fail. The 12
     PDF blobs are out of scope (not ZIP) and the scan reports them as such.
   - Design: KI-09 doctrine — nothing is skipped silently; every check runs even if an
     earlier one fails; a failure log is saved to `parity_gate_fail.log`; exit 0 only
     when all nine sub-checks are green.
   - First run (pre-bump): **9/9 PASS**.

2. **Version bump 0.3.0** — `tools/version_bump.sh 0.3.0` (workspace `Cargo.toml` +
   stub changelog entry), then:
   - `cargo update -w` initially **failed**: 22 internal path-dependency requirements
     across `crates/*/Cargo.toml` still pinned `version = "0.2.0"`. All 22 bumped to
     `"0.3.0"` (external deps untouched); `cargo update -w` then clean; `Cargo.lock`
     records stichos 0.3.0; `stichos --version` → `stichos 0.3.0`.
   - CHANGELOG: the generated stub + the stale `[Unreleased] — T1-advanced (IR contract)`
     section were replaced by a substantive `[0.3.0] — 2026-12-13` section (the
     T1-advanced IR bullet preserved verbatim under Added; lib-parity W1–W10 track
     summary; records that the planned 0.2.3 W0 release was never tagged — `git tag`
     shows `v0.2.2` as the last — and rides in 0.3.0; no winget trigger, owner
     decision 5).

3. **Doc-sync (lead):**
   - `project_concept.md`: **D30** row in §16 decision log (the W8 xml_patch escape
     hatch — owner decision 2026-11-29; rationale + revisit triggers), a W10 gate row in
     the §17 verification log (measured 9/9 + battery figures), header refresh.
   - `docs/support-matrix.md`: Current-surface version bullet 0.2.2 → 0.3.0 (in-tree
     bump; tag/publish pending) + W1–W10 / gate pointer.
   - `AGENTS.md`: release lines (0.3.0 in-tree bump; last published tag `v0.2.2`),
     Development section gained `tools/parity_gate.sh`, and a **stale figure corrected**:
     adapters-pdf `capability_guard` is **5** (not 6) and `real_corpus_apply` is **6**
     (not 5) — measured this session; the crate total 207/0/2 and the workspace totals
     are unaffected.

4. **Goldens re-bless (required by the bump; pre-existing staleness found):**
   - The verification subagent's `run_goldens.sh --check` run failed **12/12 drift** —
     the committed goldens recorded `rendered_by: stichos/0.2.2`. Re-blessed via the
     script's dev mode with `STICHOS_BIN=target/debug/stichos`.
   - Resulting diff vs HEAD: `rendered_by` 0.2.2→0.3.0 in all 12 goldens; the four pptx
     goldens (theme/notes/shape_tree/charts) additionally gained the W1
     presentation-level surfacing nodes the committed goldens never carried
     (`accent_color:0..5`, `theme_font:{major,minor}.{latin,cs}`, `slide_size`, the
     matching `total_elements` deltas + a `slide:0` sort-position move). The docx/xlsx
     goldens changed only in `rendered_by`.
   - Root-cause note: `goldens/parity/pptx_theme.json` was last committed in `e1ea56c`
     (2026-11-29) — **before** the W1 theme surfacing (2026-12-01, §8). The §15
     "12/12 match" claim (2026-12-11) is therefore inconsistent with committed
     goldens vs post-W1 code: that run must have used a stale `target/debug/stichos`
     — exactly the failure mode the AGENTS.md golden note warns about. The historical
     claim is not re-litigated here; the current state is measured and blessed.
   - Post-bless: `run_goldens.sh --check` → **12/12 match**.

**Verification subagent (one session, verification-only, post-bump tree):**
- `cargo test --workspace --lib --no-fail-fast` → **2 784 pass / 0 fail / 2 ignored**
  (baseline match; per-crate: odf lib 457, ooxml lib 441, pdf lib 196/2 ign, gp-core
  734, engines 337, lint 300, mcp 93, oxfuzz 226).
- `cargo test --workspace --all-targets --no-fail-fast` → **3 314 pass / 0 fail /
  3 ignored** (baseline match; every per-crate total matches the AGENTS.md breakdown
  except the adapters-pdf guard/real_corpus_apply swap recorded above).
- `cargo fmt --check` clean; `cargo clippy --all-targets -- -D warnings` clean;
  `bash tools/check-deps.sh` exit 0.
- `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` →
  **115 passed**.
- `bash tools/parity_gate.sh` (post-bump) → **9/9 PASS**.
- `./target/debug/stichos --version` → `stichos 0.3.0`.

**What was NOT completed (honest list):**
- **Release tag + publish NOT cut** (release-playbook steps 4–6: commit, annotated tag
  `v0.3.0`, CI ×6 targets, crates.io publish, GitHub release). Clause-4 W10 ends at
  gate + logs + CHANGELOG + version bump, and the playbook's clean-tree precondition is
  not met: all W2–W10 work is uncommitted on `main`. Owner action; no winget manifest
  bump (owner decision 5).
- **Goldens are not part of `parity_gate.sh`** — clause 4 names exactly four checks, so
  the golden re-bless stays a manual release-prep step (done this session). Consequence:
  the gate alone would not have caught the 0.2.2→0.3.0 `rendered_by` drift — the
  verification battery did. A fifth `run_goldens.sh --check` sub-check is a small
  add-on if the owner wants it.
- **`annots resolve` persistence gap** (§13/§14 deferrals, §15 honest list): still
  open; not clause-4 W10 work.
- **Track F open items** (F5 production named-range wiring, F7 structured-ref
  resolution, F8 fixture completion): remain open in `docs/remaining-work.md`; Track F
  work, not clause-4.
- **W3 docx corpus sweeps** remain excluded per the W4 registry decision, mechanically
  enforced by `ooxml_op_coverage` (§15 decision kept).
- **The exact provenance of the stale goldens** (which binary produced §15's 12/12
  claim) is not fully reconstructable; the stale-binary hypothesis above is inference,
  recorded as such.
- **No commits** — owner has not requested any; the tree carries all W2–W10 + W10
  changes uncommitted on `main`.

---

## 17. Session log (2026-12-20) — alignment-audit remediation Waves A–D

**Scope:** the pylib alignment-audit workplan (`docs/alignment-audit-2026-12-13.md` §4,
waves A–D) executed 2026-12-14…2026-12-20 — one subagent session per task, lead-verified,
nothing committed. The **authoritative detailed record is the audit doc's execution logs**
(Wave A §8, Wave B §9, Wave C §10, Wave D §11 — §11 written by the lead); this section is
the pointer + the tree-level numbers only, in the §16 session-log style.

**What landed (one line per wave; per-task detail + deferrals in the audit doc):**

- **Wave A (2026-12-14, audit §8):** 11 defect fixes (A1–A11 — the V1–V15 audit classes:
  xlsx shared-string write path, unloadable pptx/odf creates, dead comment-add, the
  silent-accept class, xlsx id-addressing, tracked-insert validity + help-text honesty) +
  codes OOX-E-080…088 / ENG-E-031…034 / ENG-I-001 + the deep create-gate. Workspace lib
  2 784 → 2 857; pyoracle 115 → 142.
- **Wave B (2026-12-19, audit §9):** read-surface parity B1–B5 — docx/xlsx/pptx content
  surfaces with pagination + `--export` (`inspect_document` schema 1.9.0; GP-W-317 first
  emission), chart read completion, matrix honesty sync (79 rows). Tests → 2 864;
  pyoracle → 161; 5 xlsx goldens re-blessed IDs-only.
- **Wave C (2026-12-20, audit §10):** feature gaps C1–C8 — para props, core props ×3,
  hyperlinks, docx sections/vertical-merges/style-delete, pptx table/para props, xlsx
  minors, chart create/read (32 python-pptx-creatable types; the V12 chart-slide-delete
  cascade fixed), Track F formula remainders; codes OOX-E-089…098 / ENG-W-012; matrix
  84 rows. Tests → 2 926; pyoracle → 231.
- **Wave D (2026-12-20, audit §11):** hardening + doc-sync — D1 load-assertion sweep
  (**72 of 73** write wires load-asserted; new `ooxml_load_assertion_coverage` net; five
  legacy pptx span routes' silent no-op fixed → OOX-E-081), D2 corpus 171→**174** +
  pr.yml nightly-set sync, D3 `e2e-cycle` CI job (create→load→edit→load per format),
  D4 doc-sync (AGENTS.md, support-matrix test counts, CHANGELOG 0.3.0 subsection, C7 +
  phase2/4-concept + ADR-0007 A9 corrections, this §17, remaining-work Rev 10).

**Final measured state (2026-12-20, D4 doc-sync session):** workspace lib **2 927 / 0 /
2 ignored**, all-targets **3 532 / 0 / 4 ignored**; pyoracle **248**; `tools/parity_gate.sh`
green (capability-matrix two-way projection **84↔84** exact; with `STICHOS_BIN` pinned the
summary counts 8 checks — the build sub-check is the ninth and is skipped by the override);
goldens **12/12**; corpus **174** fixtures (`EXPECTED_CORPUS_COUNT`, gp-core testkit).

**What was NOT completed (honest list):**

- **The audit §10.5 deferrals** (C1 pPr-position/shading-whitelist items, C2 pdf-props +
  create-as-revisions metadata + ODF meta.xml route, C3 pptx hyperlink read surface, C4
  vMerge split, C5 table-cell paragraphs/bullets, C6 autofilter criteria write, C7
  embedded worksheet workbook + the 41 python-pptx-uncreatable chart types, C8 frozen
  evaluator semantics) — recorded there, not re-litigated here.
- **D3-discovered defect (open):** `validate` is not wired for ODF — the OOXML package
  validator misreads ODF's manifest-based layout (bogus orphan-part "errors" on a freshly
  created odt, pre-existing; pinned in `harness/pyoracle/test_e2e_cycle.py`). A3's
  `crates/adapters-odf/src/validate.rs` exists unrouted; the fix is a routing task for a
  future wave.
- **D3 runner-green pending owner push** — the `e2e-cycle` pr.yml job has not run on a GH
  runner (nothing is committed).
- **No commits** — all Waves A–D work sits uncommitted on `main` (session-start baseline
  `27ff953`); repo convention: no commits without owner request. The 0.3.0 tag/publish
  (release-playbook steps 4–6) remains the owner action, now also carrying the A–D batch.

## 18. Session log (2026-12-21) — post-Wave-D remaining-tasks tranche (T1–T11 + doc-sync)

**Scope:** the "everything open" tranche after Waves A–D — the §11.4 doable items plus all
actionable §9.5/§10.5 deferrals, executed 2026-12-20/21 one subagent at a time,
lead-verified between tasks: T1 validate-ODF wiring (closes the §11.4 #2 D3-discovered
defect), T2 ods/odp e2e edit legs (the create phantom-cell fix), T3 ODF core props
read+write (matrix 84→87), T4 docx read remainder (sections + space_between), T5/T6 pptx
read remainder (chart caches/embedded workbook/orphans/masters/placeholder-type/`<a:br>`),
T7 xlsx autofilter criteria WRITE + the two §9.5 B3 decisions (new code OOX-E-099;
grounded record audit §12), T8 docx write remainder (pPr position, ST_Shd whitelist,
vMerge split), T9 pptx write remainder C5 (bullets, table-cell paragraphs, frame-ext
honesty), T10 pptx hyperlink READ (capability `hyperlinks` Write→ReadWrite), T11
chart-type refusal audit (docs-only; grounded record audit §13) — plus doc-sync (C7.md
version reconciliation, AGENTS.md, CHANGELOG, this §18, gate-verified support-matrix).
**The authoritative detailed record is audit-doc §14**
(`docs/alignment-audit-2026-12-13.md` — per-task record, gate trajectory, the explicitly
NOT-executable list, and out-of-scope observations); this section is the pointer +
tree-level numbers only, in the §17 style. Final measured state (2026-12-21): workspace
lib **2 986 / 0 / 2 ignored** (baseline 2 927), all-targets **3 616 / 0 / 3 ignored**,
pyoracle **277** (baseline 248), capability matrix **87 rows** (two-way projection 87↔87
green), `tools/parity_gate.sh` normal run **9/9**, goldens **12/12**; one transient
workspace-lib flake was observed once during T9 verification (five subsequent runs clean,
non-reproducing — audit §14.3). Nothing committed (repo convention); the 0.3.0 tag/publish
remains the owner action, now also carrying the tranche.
