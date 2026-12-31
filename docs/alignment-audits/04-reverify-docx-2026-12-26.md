# stichos vs python-docx 1.2.0 — independent RE-VERIFICATION audit (DOCX)

Date: 2026-12-26 (probes run 2026-12-26/27; session spanned midnight).
Auditor: independent verification session (no code changes; read-only audit + report).
Repo state: working tree with uncommitted Wave A–D + tranche T1–T11 work (repo convention:
agents never commit). HEAD baseline `27ff953` per the audit trail.
Binary audited: `/localdata/workspace/stichos/target/debug/stichos` — verified current:
`cargo build` is a no-op ("Finished dev in 0.18s"); exactly one `.rs` file in `crates/`
is newer than the binary and it is a test file (`crates/cli/tests/inspect_surface_pptx_remainder.rs`),
which does not affect the binary. All probes used THIS binary.
Reference library: python-docx **1.2.0**, installed for python3
(`/home/orei/.local/lib/python3.15/site-packages/docx`; pip metadata `python-docx 1.2.0`).
openpyxl 3.1.5 / python-pptx 1.0.2 are installed but out of scope here.
Probe artifacts: `/tmp/opencode/reverify/docx/` (fixtures, probe scripts, outputs,
this audit's own introspection dump `pydocx_api_2026.txt`).

Read first: `AGENTS.md`; `docs/alignment-audits/01-python-docx.md` (the 2026-12-13
original audit — 52 rows, 20 findings); `docs/alignment-audit-2026-12-13.md` §8 (Wave A),
§9–§11 (Waves B–D), §14 (T1–T11); `docs/support-matrix.md` (17 DOCX capability rows).

---

## 0. Method

1. Introspected the installed python-docx 1.2.0 API at runtime (`dir()` over every public
   class + `inspect.signature` on constructors and key methods; dump:
   `/tmp/opencode/reverify/docx/pydocx_api_2026.txt`) and compared it to the original
   audit's §0 inventory.
2. Re-tested every blocker/major finding of the original audit with live probes: fixtures
   built with python-docx 1.2.0, run through the fresh binary (inspect / apply / edit /
   create / script / validate / revisions / serve), read back with python-docx.
3. Spot-verified the Wave B B1 read-surface claims and the T4/T8 tranche items; confirmed
   the §14.5 DOCX-flagged items as recorded (one did NOT reproduce — see §6).
4. Scanned for new parity gaps against the 1.2.0 API surface and the op-wire surface
   (the full 89-variant op list obtained from the honest unknown-op refusal, §4.12).
5. Optional gates: `cargo test -p adapters-ooxml --test capability_guard` (4/4) and
   `STICHOS_BIN=… python3 -m pytest harness/pyoracle -k docx -q` (**52 passed**, 225
   deselected, 10.5s). Full workspace suite NOT run (lead is running it).

---

## 1. python-docx 1.2.0 surface today vs the original audit's §0 inventory

The original audit's inventory (written 2026-12-13 against the same 1.2.0 version)
**still matches** the installed library. Verified highlights:

- `Document`: `add_comment, add_heading, add_page_break, add_paragraph, add_picture,
  add_section, add_table, comments, core_properties, element, inline_shapes,
  iter_inner_content, paragraphs, part, save, sections, settings, styles, tables` — all 19
  present. `Document.add_comment(runs: Run | Sequence[Run], text='', author='',
  initials=None) -> Comment` (runtime signature confirmed).
- `Paragraph`/`Run`/`_Cell`/`Section`/`Comment` all expose `iter_inner_content`
  (RenderedPageBreak-era API) — the original inventory listed these on Document only;
  it missed `Run.iter_inner_content` / `Run.contains_page_break` and the `.part`
  accessors. Cosmetic omissions only; nothing the audit missed materially.
- `Font`: 27 format properties (+`element`/`part` = 29 via `dir()`) — bold, italic,
  underline, strike, double_strike, color, highlight_color, name, size, subscript,
  superscript, small_caps, all_caps, shadow, outline, emboss, imprint, rtl, no_proof,
  web_hidden, spec_vanish, hidden, math, snap_to_grid, complex_script, cs_bold, cs_italic.
  The original audit said "~30 props"; the exact count is 27 format props. Immaterial.
- `ParagraphFormat` (16 attrs incl. element/part): alignment, first_line_indent,
  left/right_indent, space_before/after, line_spacing(+rule), keep_together,
  keep_with_next, page_break_before, widow_control, tab_stops.
- `Table`: add_column, add_row, alignment, autofit, cell, column_cells, columns,
  row_cells, rows, style(getter+setter), table_direction. `_Cell`: add_paragraph,
  add_table (**nested tables**), grid_span, merge, paragraphs, tables, text,
  vertical_alignment, width, iter_inner_content.
- `Section`: full margins + gutter + header/footer distances, page size, orientation,
  start_type, different_first_page_header_footer, first_page_/even_page_ header/footer,
  iter_inner_content. (`is_linked_to_previous` lives on the header/footer proxy objects.)
- **Comments (1.2.0 headline)**: `Comments` class (add_comment/get + dunders), `Comment`
  (add_paragraph, add_table(rows, cols, width), author, comment_id, initials, paragraphs,
  tables, text, timestamp), `Run.mark_comment_range`. No comment delete/resolve API —
  still true in 1.2.0.
- `CoreProperties`: 15 read+write props (author…version). `Styles`: add_style,
  get_by_id, get_style_id, latent_styles, default. `Settings`: only
  `odd_and_even_pages_header_footer`. `LatentStyles`: add_latent_style, default_*
  knobs, load_count. Raw XML: `docx.oxml.OxmlElement` / `parse_xml` + full lxml tree.
- Module layout is the restructured 1.2.0 layout (`docx.shape`, `docx.dml`,
  `docx.comments`, `docx.image`; `docx.opc.coreprops` — the original audit's probe used
  `docx.opc.core_properties`, which does not exist in 1.2.0; `docx.text.hyperlink`,
  not `docx.hyperlink`).

**python-docx 1.2.0 still cannot** (re-verified absent): footnotes/endnotes API,
public numbering/lists API, bookmarks, fields, content controls (sdt), document
protection, tracked changes, native row/column/paragraph/table deletion, comment
delete/resolve, image replace/remove; cell split/unmerge.

---

## 2. Fixed-defect confirmations (original findings re-tested with evidence)

Every finding below is re-verified against the fresh binary with a live probe; evidence
is the probe command/output (artifacts in `/tmp/opencode/reverify/docx/`).

### 2.1 Original BLOCKER #1 (V3) — comment ADD, both surfaces → **FIXED**

| Probe | Result |
|---|---|
| CLI `edit withcomment.docx --kind comment --element-id id-459af55b103c --new-text "CLI comment probe 2026" --apply` | `accepted=true`; `changed_parts=[word/comments.xml, word/document.xml]`; sidecar `cli_comment.edited.docx`. python-docx read-back: comment `id=1, author=agent, text="CLI comment probe 2026"` (count 2 with the fixture's original). |
| CLI on a comments-LESS docx (`freshc.docx` from base.docx) | `changed_parts=[word/comments.xml, word/document.xml, word/_rels/document.xml.rels, [Content_Types].xml]` — the comments part, its rel and the CT override are all created; python-docx reads `comment 0 agent "Comment on fresh doc"`. |
| MCP `serve` → `tools/call add_comment {path, text, author, element_id}` | `accepted=true`, `comment_id=1`, `output_path=mcp_comment.edited.docx`; python-docx reads `id=1 author=Auditor text="MCP comment probe 2026"`. **The bytes are really persisted** (sidecar sha ≠ input sha; `changed_parts` is honest). |
| Extension-less file (`noext_file`) | JSON `status:error`, `CLI-E-001 "comment write-back: unsupported format '' — only docx and odt have comment routes"`; non-JSON mode exits 1. (The old misleading "unsupported format for comment write-back: docx" dispatch bug is gone.) |

Notes: (a) the persisted result lands in a `<stem>.edited.docx` sidecar — in-place is
never touched (W8 convention, recorded in Wave A §8.2 A4); (b) the CLI-added comment's
timestamp reads `2026-01-01T00:00:00Z` (fixed epoch, not wall clock) — see §5 #10;
(c) MCP `add_comment` requires `element_id` (schema `required: [path, text, element_id]`).

### 2.2 Original MAJOR #2 (V4) — op-level error swallowing → **FIXED (5 probes, all honest)**

| Probe | Result |
|---|---|
| `docx_add_paragraph{anchor:"para:999"}` (bad anchor) | `accepted=false`, `success=false`, diagnostic `OOX-E-002 "anchor paragraph para:999 not found"`, no sidecar written, `changed_parts=[]`. |
| `docx_merge_cells{col_start==col_end}` (degenerate merge; was silent no-op P3b) | `accepted=false`, `OOX-E-094 "a merge needs at least two cells"`, no sidecar. |
| `docx_reply_comment{comment:"99"}` (nonexistent; fabricated structure at the audit) | `accepted=false`, `OOX-E-081 "Element '99' not found … (reply target comment 99 is absent from word/comments.xml)"`, no sidecar, zero parts changed. |
| Unknown op `{"op":"definitely_not_an_op"}` | exit 1, serde `unknown variant` + the full 89-variant op list (which is itself the current op inventory — see §4.12). |
| `add_hyperlink{elem:"id-PLACEHOLDER"}` | `accepted=false`, `OOX-E-081`. |

The executor now carries commit diagnostics into `ExecuteResult` and flips `accepted`
(A1) — the silent-no-op class is dead on every probe this session.

### 2.3 Original MAJOR #3 (V8) — `docx_split_cell` after merge → **FIXED**

- Horizontal: merge row0 col0..1 → grid collapses to `["r0c0"]` (python-docx read-back);
  `docx_split_cell` → `accepted=true`; raw XML: **4 `<w:tc>`, 0 gridSpan**; python-docx
  grid restored to 2×2 (`[['r0c0',''],['r1c0','r1c1']]`).
- Vertical (T8): vMerge cells → `split_cell_vertical` (`docx_writer.rs:4173-4256`)
  removes `w:vMerge` from the whole run; 0 vMerge + 0 gridSpan after split. Structural
  unmerge only — the row-major content harvested by the merge stays in the origin cell
  (`cell(0,0).text == "r0c0\nr1c0"`); this matches the code's two-phase
  collect-then-mutate design and is honest unmerge semantics (python-docx has no unmerge
  at all).

### 2.4 Original MAJOR #4 (V13) — read surface → **FIXED (B1 confirmed, one residual)**

`inspect --detail=full` on base.docx / rich.docx / multi.docx / bigtable.docx emits
`surface.docx` with:

- **paragraph text + per-paragraph style** (`[('Heading One','Heading1'),
  ('Body text.','FirstParagraph')]` on a created doc; base.docx paragraphs carry
  text + runs).
- **run text + props**: bold (`{"bold": true, "text": " tail-run"}`) and on
  fontprops.docx: `{'color':'FF0000','font':'Courier New','size_pt':16.0,'text':'fancy',
  'underline': True}` (R4 closed).
- **table cell text grids** (`rows: [["r0c0","r0c1"],…]` with
  rows_offset/rows_emitted/rows_total) (R5 closed).
- **section props**: margins_pt (top/bottom/left/right/header/footer/gutter), page
  width/height, orientation, columns incl. `space_between_pt` (36.0 on base.docx —
  T4's fix, matching raw `<w:cols w:space="720"/>` ÷ 20) (R6 closed; T4 verified).
- **core properties**: `{"creator":"python-docx","title":"Base Probe",…}` (R9 closed).
- **header/footer text**: runs `Stichos HDR` / `Stichos FTR` present in the surface
  (R7 closed for text; header part structure not re-emitted).
- **hyperlink URLs** in the surface (`https://parity.example/` in the export).
- **pagination**: 250-row table → `elements_emitted:200, max_elements:200,
  truncated:true`, rows_emitted/rows_total; `--export` writes the full uncapped surface
  (CSV export: 753 lines, long-form `section,section_kind,element,…,text`).
- **summary budget**: tokens_est 208 (bigtable) / 223 (rich) / 215 (withcomment) — the
  < 500-token C14 gate holds.
- MCP `inspect_document` `detail=full` returns the full surface (tokens_est 8859 — no
  500-token cap on full detail, per design); an invalid detail **degrades with a
  `GP-W-317` warning** (e2e-verified live — §14.4 #8 recorded this as untested; it works).

Residual read gap: **comment author/text are still not emitted on any shipped surface**
(`--annots` = count only; `element_kinds` carries a bare `comment:0` kind; `Ada` /
"Probe comment body" absent from summary, `--detail=feature`, and `--export` output) —
see §5 #3. `diff` also still emits id/kind/op only (`ir_diff.ops[{id,kind,op}]`), not text.

### 2.5 Original MAJOR #5 (C10) — paragraph-level direct formatting → **FIXED (C1)**

`docx_set_para_props` (16 fields, `patch.rs:1129-1161`): alignment/keep_next/
spacing_after_pt/shading round-trip through python-docx (`alignment: CENTER (1)`,
`keep_with_next: True`, `space_after: 152400` EMU = 12 pt). Invalid operands refuse
(`OOX-E-081` on unknown id).

### 2.6 Original MAJOR #6 (V14) — core properties → **FIXED (C2)**

- Edit op: `set_core_props{title,creator,subject,keywords,category,language,…}` →
  python-docx reads back title/subject/keywords/category/language; `creator` +
  `last_modified_by` round-trip (`'Auditor2-Creator'`/`'Auditor2-LMB'`).
- Create: `create --source-content … --source-type markdown --format docx --creator
  "Create Auditor" --title "Created 2026"` → store blob read-back
  `creator='Create Auditor', title='Created 2026'` (the pandoc-path drop is dead;
  `patch_created_docx` post-pandoc fix). Markdown heading creates with
  `Heading 1` / `First Paragraph` styles.
- Read surface: `surface.docx.core_properties` (§2.4).
- Field-name caveat: the op field is `creator`, not `author` — passing `author` is
  silently swallowed (see §5 #7).

### 2.7 Original MAJOR #7 (V10) — tracked-revisions quality → **FIXED (A9)**

`track_insert{anchor,kind,author,timestamp}` emits
`<w:ins xmlns:w="…" w:author="Tracker" w:date="2026-12-26T10:00:00Z"
w:id="18f4f0a3ee897697">` — id/author/date all present (schema-valid). `revisions list`
now reports `author: "Tracker", date: "2026-12-26T10:00:00Z"` (the old
`"<unknown>"` is gone). `apply`'s help text is honest: default is a committed direct
edit; revision markup comes only from track_insert/track_delete — and the default-mode
probe emits **0 `<w:ins>`** (help matches behaviour). §8.5 A9's owner doc-sync deferral
(CHANGELOG/ADR/phase-doc stale strings) was closed by D4 per §11.2.

### 2.8 Original MAJOR #8 — paragraph delete → **STILL OPEN (policy refusal, as recorded)**

`apply --ops '[{"op":"delete","elem":"<paragraph id>"}]' --direct` →
`accepted=false`, `GP-E-002 "Edit policy denied 3 parts: [Content_Types]: DeletePart
denied; _rels/.rels: DeletePart denied; word/: DeleteP…"`. The escape hatch still works:
`xml_patch{action:"remove", xpath:"/w:document/w:body/w:p[2]"}` → `accepted=true`,
python-docx reads one paragraph left. This matches the repo's own record (D1 excluded the
`delete` legacy wire from the load-assertion net precisely because the C10 policy gate is
its honesty path; gap-registry entries remain).

### 2.9 Original minors — status after re-test

| # | Finding (2026-12-13) | Status today | Evidence |
|---|---|---|---|
| 9 | Table style: no op | **STILL OPEN (partially improved)**: `docx_add_table{…, "style":"Table Grid"}` is accepted but writes **no tblStyle** (python-docx reads 'Normal Table'); `assign_style` on a table now refuses honestly (`OOX-E-081` — was a silent no-op). The wire op has no style field at all (`patch.rs:843-849`) and serde silently ignores the unknown field (§5 #7). Table style remains xml_patch-only. | probe p20v + q2v |
| 10 | add_section / start_type | **FIXED (C4)**: `docx_add_section{start_type:"EVEN_PAGE"}` → sections 1→2, python-docx reads `start_type NEW_PAGE/EVEN_PAGE`. | asv.edited |
| 11 | vertical merge silent success | **FIXED (C4)**: vertical/rectangular merge works (content harvest row-major, vMerge restart/continue encoding); degenerate single-cell merge refuses `OOX-E-094`. | pmv/p3b probes |
| 12 | replace_text ignores `old` | **STILL OPEN**: `--old-text NOMATCH-XYZ` → `accepted=true`, whole text replaced anyway (`patch.rs:1971` `old: _` unchanged). | rt1 probe |
| 13 | run-font coverage 4/7 vs ~30 | **STILL OPEN**: `RunProperties` = bold/italic/font_name/font_size_pt (4; `patch.rs:89-96`); `RichRun` = text/bold/italic/underline/font_name/font_size_pt/color (7; `patch.rs:100-114`). No strike/highlight/sub/superscript/small_caps/… at op level (xml_patch covers). | patch.rs read |
| 14 | no style delete | **FIXED (C4)**: `docx_delete_style{style_id:"Heading1"}` → Heading 1 absent from python-docx styles. | dstyle probe |
| 15 | reply-to-nonexistent fabricates | **FIXED**: honest `OOX-E-081` refusal (§2.2). | prj2 probe |
| 16 | cell rich runs plain-only | **STILL OPEN**: `DocxSetTableCell{table,row,col,content:String}` (`patch.rs:851-855`) — no runs payload. | patch.rs read |
| 17 | create --template styles-only | not re-probed (documented pandoc reference-doc semantics; unchanged by the audit trail) | — |
| 18 | footnote READ never parsed | **STILL OPEN (parity-neutral)**: `grep -c "footnotes.xml" docx.rs` = 0; footnote content absent from inspect surface. Write side works: `docx_add_note{note_type:"footnote"}` → footnotes.xml + body text present. | fn1 probe + grep |
| 19 | revisions accept/reject message | **STILL OPEN (cosmetic)**: `revisions accept` prints "accepted in acc1.docx" while writing `acc1.revised.docx`. | acc1 probe |
| 20 | script JSON `operations_used: 1000000` | **STILL OPEN (cosmetic)**: script run echoes `operations_used: 1000000` (the max-ops limit). | q5f probe |

### 2.10 T4 / T8 tranche items (DOCX) — all verified

- **T4 read remainder**: multi.docx (3 sections via python-docx `add_section`) →
  `surface.docx.sections` = **3**, each with its own paragraphs (break paras assigned to
  the section they close); `space_between_pt` 36.0 matches raw `w:space="720"` (was 12.0
  before T4). No schema bump needed — correct.
- **T8 (1) pPr position**: after `docx_set_list_props`, the paragraph XML is
  `<w:p><w:pPr><w:numPr>…</w:numPr></w:pPr><w:r>…` — `w:pPr` is the **first child**
  (CT_P schema order; was appended at the end pre-T8).
- **T8 (2) ST_Shd whitelist**: the 38-value ECMA list (`docx_writer.rs:5423-5462`) is
  correctly strict: `notARealPattern` → refused `OOX-E-089`; `diagH` → refused (MS-DOC
  Ipat name, not ST_Shd — matching the T8 record's own caution); my probe typo
  `horizStripe` → refused; the real ECMA spelling `horzStripe` → accepted and emitted
  `<w:shd w:color="auto" w:fill="AABBCC" w:val="horzStripe"/>` (fill via the `shading`
  field).
- **T8 (3) vMerge split**: §2.3 above.

### 2.11 Other re-verified working surfaces (no change needed)

- `docx_set_header_footer{kind,variant,content}` on rich.docx → header text replaced,
  footer untouched, landscape + page size preserved (python-docx read-back).
- `assign_style` on a paragraph → style 'Quote' applied (python-docx read-back).
- `docx_set_style_ext` → 'Audit Style' visible to python-docx (font Courier New, bold,
  13pt).
- `add_hyperlink` on a real paragraph id works (original P13; refusal on a bogus id is
  honest). Hyperlink READ confirmed in the full surface.
- `insert_picture`, `docx_insert_break`, `docx_resolve_comment` (`w15:done="1"` in
  commentsExtended.xml), `docx_add_note` — all re-verified or unchanged-since-W3.
- `script --doc` (Rhai): `doc.add_paragraph("para:0", "Rhai-added paragraph", "")` +
  `doc.commit()` → sidecar, python-docx reads the paragraph. (Note: Rhai reserves
  `null`, so the style argument must be `""` — pre-existing ergonomics.)
- `validate` on docx → `ok:true` with the two pre-existing `OOX-W-027` fallback-CT
  warnings (customXml/thumbnail) — warnings only, exit ok.
- `revisions accept` → `.revised.docx` sidecar written, w:ins unwrapped.

---

## 3. Feature-row re-verification (52 rows, deltas vs 2026-12-13)

Tally at the audit: COVERED 19 → **31** · PARTIAL 8 → **5** · GAP 13 → **2** ·
BEYOND 6 · N/A 6 (rows re-judged only where this session has evidence; unrere-probed
rows keep their 2026-12-13 verdicts).

Row-level deltas (read side first):

| Row | 2026-12-13 | Today | Why |
|---|---|---|---|
| R2 paragraph text+runs | GAP (surface) | **COVERED** | B1 surface.docx paragraphs/runs text |
| R3 per-paragraph style | GAP | **COVERED** | `style` field per paragraph (`Heading1`) |
| R4 run props read | GAP | **COVERED** | bold/italic/size/color/font/underline emitted |
| R5 cell text | PARTIAL | **COVERED** | cell text grids + pagination |
| R6 section props read | GAP | **COVERED** | margins/page/orientation/columns+space_between |
| R7 headers/footers read | GAP | **COVERED (text)** | header/footer run text in surface |
| R9 core props read | GAP | **COVERED** | surface.docx.core_properties |
| R12 comments read | PARTIAL | **PARTIAL (unchanged)** | count + `comment:<id>` kind only; author/text absent from every shipped surface (IR alt_text never emitted) |
| R13 footnote read | N/A | N/A | reader still never parses footnotes.xml (parity-neutral) |
| R19 raw XML | COVERED (narrower) | COVERED | `xml_patch` remove re-verified |
| C7 add_section | GAP | **COVERED** | `docx_add_section{start_type}` |
| C10 para format | GAP (op) | **COVERED** | `docx_set_para_props` |
| C12 style delete | GAP (minor) | **COVERED** | `docx_delete_style` |
| C13 core props create | PARTIAL | **COVERED** | --creator/--title survive the docx path |
| C14 core props edit | GAP (op) | **COVERED** | `set_core_props` |
| C18 cell merge | PARTIAL+honesty | **COVERED** | vertical/rect + degenerate refusal |
| E5 delete | GAP ≍ pydoc | **GAP (unchanged)** | GP-E-002 policy refusal; xml_patch escape hatch works |
| E7 comment add | GAP (critical) | **COVERED** | CLI + MCP + comments-less path all persist |
| E9 resolve | BEYOND | BEYOND | re-verified |
| E10 reply | COVERED w/ defect | **COVERED** | nonexistent-id refusal fixed |
| E12 tracked writes | BEYOND + defects | **BEYOND (defects fixed)** | w:ins attrs valid; help honest |
| E1/E2/E3/E4/E6/E8/E11 | unchanged | unchanged | E2's table half is now an honest refusal |

Creation verdict driver: `create --creator/--title` verified; markdown heading create
verified; `create --template` (styles-only reference-doc semantics) unchanged — still
PARTIAL vs python-docx full-document-template semantics (C2 row).

---

## 4. Still-open gaps, ranked

Severity: **blocker** = a 1.2.0 capability with no working stichos equivalent on any
shipped surface; **major** = capability missing/deceptive at op or surface level with an
escape-hatch-only workaround; **minor** = narrow piece or cosmetic.

**No blockers remain.** (The audit's only blocker, comment-add, is fixed end-to-end.)

1. **MAJOR — element `delete` op unreachable by policy (original #8).** `delete` on a
   paragraph → `GP-E-002` policy denial (executor maps Delete→DeletePart, deny-all
   default). The docx writer path is otherwise fully honest now; the gap is that
   python-docx users reach deletion via unrestricted lxml while stichos's only route is
   `xml_patch remove` (verified working). Recorded by the repo as deliberate
   (D1 §11.4 #4 exclusion), but it is still the widest single edit-parity gap.
   Evidence: p9v probe; executor policy gate.
2. **MAJOR (narrow) — comment READ surface: no author/text/paragraphs anywhere**
   (original R12 PARTIAL persists). `--annots` emits `{"comments": 1}`; the
   `comment:<id>` feature node exists only as an element-kind label; `Ada` (author) and
   the comment body are absent from `--detail=full`, `--detail=feature`, and
   `--export`. python-docx 1.2.0 exposes the full Comment object. The IR carries
   `alt_text: Some(author)` (`docx.rs:2750`) but no shipped surface emits it.
   Evidence: rich.docx probes; docx.rs:2733-2760.
3. **MAJOR (borderline minor) — table style has no write op (original #9).**
   `docx_add_table` has no style field (`patch.rs:843-849`); a `style` key in the JSON is
   silently ignored (serde unknown-field swallow); `assign_style` on a table refuses
   honestly (`OOX-E-081`). python-docx supports `add_table(style=)` and
   `table.style=`. Workaround: `xml_patch append_child w:tblStyle` (verified working in
   the original audit, unchanged).
4. **MINOR — `replace_text` `old`/`--old-text` unvalidated (original #12).** Whole-text
   replace regardless of the supplied old text (`patch.rs:1971`); CLI still exposes
   `--old-text` as if it were validated. Suggested: refuse on mismatch or drop the flag.
5. **MINOR — run-prop write coverage 4/27 (original #13).** `RunProperties` (4 props)
   and `RichRun` (7) vs python-docx Font's 27. Strike/highlight/sub/superscript/
   small_caps/spacing are xml_patch-only.
6. **MINOR — `docx_set_table_cell` is plain-text only (original #16).** No runs payload
   (`patch.rs:851-855`); python-docx can style cell paragraph runs.
7. **MINOR — `set_cell_props` tcPr child order (T8 §14.5 item, CONFIRMED still open).**
   Emitted order `shd, vAlign, tcW` (and `vAlign, tcW` when no shd) is not ECMA CT_TcPr
   order (tcW, gridSpan…, vAlign, …, shd). Word/LO tolerate it; strict validators may
   not. Evidence: tcpr2 probe; §14.5 recorded as open.
8. **MINOR — footnote READ never parsed (original #18).** Write side works
   (`docx_add_note`), read side absent (0 `footnotes.xml` references in `docx.rs`).
   Parity-neutral (python-docx has no footnote API) but a fidelity-lint blind spot: a
   footnote-bearing document edits invisibly to the read surface.
9. **MINOR — `create --template` = pandoc reference-doc (styles only), not
   python-docx full-document template semantics (original #17).** Unchanged; documented.
10. **MINOR — comment timestamp is a fixed epoch.** CLI/MCP-added comments carry
    `w:date` = `2026-01-01T00:00:00Z` (python-docx reads it as 2026-01-01 00:00:00+00:00);
    python-docx's own `add_comment` stamps wall-clock time. Cosmetic but user-visible.
11. **MINOR — `revisions accept/reject` message says "in <orig>" while writing
    `<stem>.revised.docx` (original #19).**
12. **MINOR — `script` JSON echoes `operations_used: 1000000` (original #20).**

---

## 5. NEW findings (not in the original audit)

1. **Unknown payload fields are silently swallowed (serde default) — an honesty
   footgun.** Examples all live-probed: `docx_add_table{…, "style":"Table Grid"}` →
   accepted, style ignored; `set_core_props{author:"Auditor2"}` → accepted, creator
   unchanged (the correct field is `creator`); `docx_set_cell_props{elem:…,
   shading_fill:"FFFF00"}` → accepted, shading not applied (the correct field is
   `shading`, and `elem` is not a field of the op at all). The op is partially applied
   with `accepted=true` and no diagnostic naming the ignored key. Suggested: emit a
   warning diagnostic (or refuse) for unknown keys in PatchOp variant payloads.
2. **`edit` (sugar) JSON-mode refusal exits 0.** On an unroutable file
   (`noext_file`, no extension), `edit --kind comment` prints `status:"error"` +
   `CLI-E-001` in JSON but the process exits **0**; the same command without `-j`
   exits 1. A4's claim ("cmd_edit non-JSON refusal now exits 1") holds for the non-JSON
   path only; the JSON exit-code contract is inconsistent. Scripted consumers checking
   `$?` miss refusals.
3. **Refused previews emit the full `byte_diffs` array** (~6 KB of part hashes for a
   refusal whose only effect is `accepted=false`), e.g. the degenerate-merge and
   reply-to-nonexistent responses. Honest but noisy; the lead's MCP clients will pay
   the token cost. Suggested: suppress byte_diffs when accepted=false.
4. **CLI-added comment timestamps** — see §4 #10.
5. **python-docx 1.2.0 API bits with no stichos equivalent (new minor gaps / N-A
   rows the original inventory did not enumerate):**
   - `Table.alignment`, `Table.autofit`, `Table.table_direction` — no ops (minor).
   - `_Cell.add_table` (nested tables) — no op (minor; python-docx supports it).
   - `ParagraphFormat.tab_stops` (add/clear_all) — no op (minor).
   - `Run.add_tab` / run-level `add_break` — no direct op (minor; paragraph-level
     `docx_insert_break` covers page breaks, and text replace can carry a tab char).
   - `Comment.add_paragraph`/`Comment.add_table` (rich comment content) — stichos
     writes comment text only (minor).
   - `Document.settings` / `Settings.odd_and_even_pages_header_footer` /
     `Styles.latent_styles` — no stichos read/write surface (N/A-tier; python-docx
     itself only exposes one settings property).
   - `Run.mark_comment_range(last_run, comment_id)` is fully covered by
     `docx_add_comment{element_id}`.
   None of these is claimed by any capability row, so no honesty issue — but the
   original audit's "python-docx 1.2.0 CANNOT" list should not be read as exhausting
   what 1.2.0 CAN.
6. **Favorable**: MCP `GP-W-317` invalid-detail degradation is e2e-verified live this
   session (§14.4 #8 recorded it as unit/registry-only) — that open item can be closed.

---

## 6. Doc/claim contradictions found (grounded)

1. **`docs/alignment-audit-2026-12-13.md` §14.5 — "Multi-section docx write collapses
   sections (T4)": NOT reproducible today.** Six different write paths on multi.docx
   (add_paragraph, set_section_props landscape, edit-sugar text replace, --direct
   apply, create-as-revisions `--target`, plus the earlier plain edit) ALL preserve
   **3 sections** with correct start types and text (python-docx read-back each time).
   The docx writer is byte-surgical on `word/document.xml` and never re-serializes the
   body from the IR's section model, so sectPr nodes survive by construction. The
   recorded limitation is either stale or needs a trigger this session could not find;
   it should be re-verified or retracted. (The T4 READ-side record — section splitting
   — is correct and verified.)
2. **support-matrix/AGENTS comments-row rationale — "`comment:<id>` feature-node reads
   with author"**: the author is carried in the IR node's `alt_text`
   (`docx.rs:2750`) but is **never emitted** by `inspect` (summary/full/feature/export)
   or MCP `inspect_document`. The matrix row's read direction is substantiated only by
   a bare kind label + count. Recommend tightening the rationale to match the shipped
   surface (or surfacing the author).
3. **`inspect --styles` help — "(styles, numbering, docProps)"**: for docx the
   `--styles` output contains `resolved_styles` but **no core properties** (creator
   "python-docx" absent; docProps appear only via `--detail full`). The help text
   concedes the xlsx case but still over-claims for docx. (Original §3.1 #5, partially
   addressed.)
4. **Wave B B1 record §9.5** — "MCP `GP-W-317` emission … not e2e-tested": now
   e2e-verified (see §5 #6). Doc-only update opportunity.
5. **A4 record** — "cmd_edit non-JSON refusal now exits 1": true, but the JSON-mode
   refusal exits 0 (§5 #2) — the A4 note is accurate as written but incomplete as a
   contract.

No other contradictions: the 27-tools/25-verbs/schema-1.9.0 claims, the 17 DOCX matrix
rows' write directions, and the two op-coverage nets all behaved as documented this
session.

---

## 7. Gate spot-checks (this session, fresh binary)

| Check | Result |
|---|---|
| `cargo build` | no-op (binary matches tree; 1 newer file = a test .rs) |
| `cargo test -p adapters-ooxml --test capability_guard` | **4 passed / 0 failed** |
| `STICHOS_BIN=… python3 -m pytest harness/pyoracle -k docx -q` | **52 passed / 225 deselected** (10.5s) |
| `stichos serve` tools/list | **27 tools** (matches spec.rs claim) |
| CLI verbs | **25** (from `stichos --help`) |
| `inspect_document` schema version | 1.9.0 in `crates/mcp/src/spec.rs:93` (not carried on the tools/list descriptor wire — pre-existing shape) |
| Full workspace suite / parity_gate / goldens | NOT run (lead is running them) |

---

## 8. Verdict

| Dimension | Verdict | Basis |
|---|---|---|
| **Analysis (read)** | **achieved-with-limits** | B1 content surface real and verified end-to-end (text, run props, styles, cell grids, sections incl. space_between, core props, header/footer text, hyperlinks; pagination + export; summary ≤ ~225 tokens). Residuals: comment author/text not surfaced; footnotes never read (parity-neutral); diff still ids-only; exotic run props not surfaced. |
| **Creation** | **achieved** | markdown→docx heading/body + styles verified; `--creator/--title/--subject/…` honoured on the docx path (post-pandoc fix); blob loadable by python-docx. Template path remains styles-only reference-doc semantics (documented; the one C2-style limit). |
| **Editing** | **achieved-with-limits** | All 16 W3 ops + C1/C2/C4 ops verified working with python-docx read-backs; merges (h/v/rect) + splits (incl. vMerge) honest; refusals for every invalid op class probed (bad anchor, degenerate merge, unknown id, unknown op, bad shading, reply-to-nonexistent); comment add works CLI+MCP incl. the comments-part-creation path; tracked-insert markup valid. Limits: element delete policy-refused (xml_patch only); table style op missing (xml_patch only); run-prop coverage 4/27; `old` unvalidated; tcPr child order; unknown-field swallow; comment timestamp epoch. |

Compared to 2026-12-13 (analysis Partial / creation achieved-with-limits / editing
achieved-with-defects): the read verdict moves to achieved-with-limits (B1), creation to
achieved (C2), editing to achieved-with-limits (A1/A4/A7/A9 + C1/C2/C4 + T4/T8), with
**zero blockers** and one policy-gated feature (delete) as the largest remaining edit gap.

**Repo honesty:** the capability matrix rows are guard-backed and behaved as documented;
the audit trail's fix records (§8/§10/§14) matched observed behaviour in every probe
except the two contradictions in §6 (one favorable — the §14.5 multi-section collapse
does not reproduce; one unfavorable-to-the-doc — the comments-row "with author"
read claim). The new honesty warts (unknown-field swallow, JSON exit-code) are recorded
in §5.
