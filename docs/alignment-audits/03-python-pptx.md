# 03 — python-pptx 1.0.2 ↔ stichos parity audit (PowerPoint)

Date: 2026-12-13. Repo: /localdata/workspace/stichos (working tree, 101 uncommitted W9/W10 files).
Binary: `target/debug/stichos` (mtime 2026-12-13 00:37, newer than every .rs source — reflects current tree).
Reference: python-pptx 1.0.2 (`/home/orei/.local/lib/python3.14/site-packages/pptx`).
Scratch: /tmp/opencode/alignment/ prefix `pp-`. Fixture: `pp-fix deck.pptx` (built by python-pptx:
4 slides, 16:9, title+subtitle ph, body ph idx 1 with 18pt bold #0070C0 run + level-2 14pt italic run
+ scheme accent1 run, hyperlink textbox, 3×3 table with tableStyleId {5C22544A-…} + firstRow/bandRow +
col widths 2.4/4.75/4.75in, picture (crop_left 0.1), clustered-column chart (2 series, title, legend),
notes "Req-ID: AUDIT-42…", core props title/author/revision=7).

Method: API introspection of installed pptx 1.0.2 (pp-api*.txt), source mapping (capability.rs,
patch.rs, pptx.rs, pptx_writer.rs, create_pptx.rs, ir_convert.rs, capability_guard.rs,
real_corpus_apply.rs, pyoracle), 25+ runtime probes (pp-edit-probes.py + ad-hoc). No repo file modified.

---

## 1. Feature inventory

Verdicts: COVERED / PARTIAL / GAP / N/A. "stichos surface" = what a user/agent can actually reach
(CLI inspect output, apply/edit/script ops, create, MCP tools), not IR-internal fields.

### 1.1 READ (analysis)

| # | Feature | python-pptx 1.0.2 API | stichos surface | Verdict | Evidence |
|---|---------|----------------------|-----------------|---------|----------|
| R1 | Slide count / iteration | `prs.slides`, `len()` | inspect `structure.slide_count`; slide:N nodes | COVERED | probe P1: slide_count=4 |
| R2 | Slide size (EMU) | `prs.slide_width/height` | IR `width_pt/height_pt` parsed (pptx.rs:226-243) + `slide_size` feature node; **values NOT in CLI output (count only); units wrong — EMU÷914400=inches labeled pt** | PARTIAL+defect | P1 element_kinds slide_size:1; ir_convert.rs:323-335; unit bug G3 below |
| R3 | Masters (multiple) | `prs.slide_masters` | `masters: Vec<Master>` (name, bg color); master nodes; reader loops all master rel ids (pptx.rs:210-223) — N-master capable (fixture 1 master; code path is a loop) | COVERED (code-evidenced) | pptx.rs:210-223; P1 master node |
| R4 | Layouts + names/types | `prs.slide_layouts`, `layout.name` | `layouts: Vec<Layout>` (name, layout_type — but layout_type hardcoded None, pptx.rs:332); layout nodes | PARTIAL | pptx.rs:296-334; P1 11 layout nodes |
| R5 | Which layout each slide uses | `slide.slide_layout` | **absent** — IR `Slide` has no layout ref (ir.rs:1610-1616) | GAP | ir.rs:1610; P1 |
| R6 | Layout placeholders (idx/type/geom) | `layout.placeholders`, `.placeholder_format.idx/.type` | **absent** — `Layout.placeholders` hardcoded `vec![]` (pptx.rs:333); IR Placeholder struct has no idx field (ir.rs:1528-1542) | GAP | pptx.rs:333; guard pptx_read_placeholders only tests slide-side ph classification |
| R7 | Slide placeholders (type) | `slide.placeholders`, ph type | element kind `placeholder:<type>` (pptx.rs:1030-1043) — type via kind tag only; **no idx** | PARTIAL | P1 kinds shape:placeholder:ctrTitle/subTitle/title |
| R8 | Shape name/type | `shape.name`, `.shape_type` | element kind tags (shape:text/shape/placeholder:*/table/image/drawing/connector) + cNvPr name in ids; pic name/descr (pptx.rs:786-822) | PARTIAL | P1; parse_pic_element |
| R9 | Shape position/size | `shape.left/top/width/height` (EMU, all shape kinds) | only `p:sp` with explicit xfrm (pptx.rs:1052-1065, 1107-1110); pic/table/chart frames hardcoded None (pptx.rs:838-841, 1190, 1307); **units: inches labeled pt** | PARTIAL+defect | P-bboxes probe: 1 bbox of 8 shapes, values [0.5,6.5,4,0.5] for a 0.5in-from-left textbox |
| R10 | Shape rotation | `shape.rotation` | not read (no IR field) | GAP | ir.rs:1620-1671 |
| R11 | Shape groups | `GroupShape.shapes` | flattened children with `parent_id` from group grpSpId (pptx.rs:912-930); no container node | PARTIAL | parse_group_sp |
| R12 | Connectors | `Connector` (read, begin/end_connect) | cxnSp → kind `connector` (pptx.rs test_parse_connector:2757-2781) | PARTIAL (read kind only) | pptx.rs:2757 |
| R13 | Text content (shape/para/run) | `tf.text`, `paragraphs`, `runs`, `.text` | text extracted but **flattened**: all `a:t` joined with single spaces, paragraph/run structure lost (pptx.rs:1121-1157); **and inspect/MCP output contains no text content at all — kinds/ids only** (cross-cutting, = 01-python-docx.md finding #4) | GAP (surface) | P1: no text strings in inspect JSON; pptx.rs:1143-1152 |
| R14 | Run-level fonts | `run.font.name/size/bold/italic/color` (+ `_SchemeColor` guard) | **not read** — SlideElement bold/italic/font_name/font_size_pt always None (pptx.rs:1102-1105); no color field at all | GAP | pptx.rs:1102-1105; ir.rs:1626-1637 |
| R15 | Paragraph props (align/level/spacing) | `p.alignment/level/space_before/after/line_spacing` | IR has `alignment` field but reader never sets it; no level/spacing fields | GAP | pptx.rs:1106; ir.rs:1638-1640 |
| R16 | Tables: grid/cell text | `table.cell(r,c).text`, rows/cols | flattened cell text (tab/CR-joined) + dims encoded in element id `table:RxRxCx` (pptx.rs:1242-1296); no per-cell nodes in output | PARTIAL | pptx.rs:1203-1307; P1 shape:table:1 |
| R17 | Tables: col widths/row heights/style | `columns[i].width`, `rows[i].height`, tableStyleId, firstRow/bandRow | not read | GAP | pptx.rs:1203-1310 |
| R18 | Cell merges | `_Cell.is_merge_origin/.is_spanned/.span_*` | not read | GAP | — |
| R19 | Pictures | `shape.image.blob/.ext/.filename` | pic name/descr only; **bytes not embedded** ("budget" comment pptx.rs:784-785); `--media` block null for pptx | PARTIAL | P-styles probe: media=null |
| R20 | Charts (data) | `shape.has_chart`, `chart.chart_type`, `.series` (name/values), `plot.categories`, `.chart_title`, `.has_legend`, axes | **opaque drawing node only** — `charts: Vec::new()` never populated (pptx.rs:87, only occurrence); IR Chart/ChartSeries + ir_convert chart nodes (ir_convert.rs:373-401) are dead code for the pptx read path | GAP (matrix row `charts:Read` = frame-surfacing only, guard comment honest: capability_guard.rs:1765-1792) | pptx.rs:87; probe: fixture chart → shape:drawing:1, no data; python-pptx ground truth: COLUMN_CLUSTERED, Q1/Q2 series, 4 categories, title "Quarterly Sales" |
| R21 | Speaker notes | `slide.notes_slide.notes_text_frame.text` | read into IR `Slide.notes` (pptx.rs:547-685, notesSlide part + embedded p:notes) + notes node; **text not in CLI inspect output (count only)** | PARTIAL | P1 notes:1; guard pptx_read_notes (IR-level) |
| R22 | Hyperlinks | `run.hyperlink.address/.type` | not read (no IR field; text flattened) | GAP | ir.rs:1620-1671 |
| R23 | Core properties | `prs.core_properties` (16 fields r/w) | **not read/surfaced for pptx** — `--styles` yields nothing (resolved_styles None for pptx, ir_convert.rs:290; build_styles_block requires it, inspect.rs:479-482) | GAP | P-styles probe: styles=null |
| R24 | Theme majorFont/minorFont | (no API — skill unzips theme1.xml) | parsed (pptx.rs:1472-1601) → `theme_fonts` + `theme_font:<panel>` nodes; accent1-6 → `accent_color:N` nodes; **values (e.g. "Calibri Light") in alt_text — not visible in CLI output, counts only** | PARTIAL | pptx.rs:66-67, 1472; P1 theme_font:major.latin:1 etc.; goldens/parity/pptx_shape_tree.json:40-66 |
| R25 | Animations/transitions | not supported by python-pptx | not read by stichos (transition elements ignored) | N/A (parity) | — |
| R26 | Sections | not in python-pptx 1.0.2 (verified: no `sections` attr on Presentation) | not read | N/A | P-api probe |
| R27 | Comments | **none in python-pptx 1.0.2** (verified: no comment API on Slide/Presentation) | not read for pptx (annotate verb = render-page boxes; add_comment is docx-scoped) | N/A | P-api probe |
| R28 | Embedded media (audio/video) | `Movie`/`Video` (media_format, poster_frame) | not read (no p:pic/movie handling beyond pic) | GAP (minor; python-pptx read-only too) | pptx.shapes.picture.Movie |
| R29 | Raw XML escape hatch (read) | `shape._element`, `qn()`, lxml | `xml_patch` (W8) mutates; no read-xml verb — but `diff` shows XML part diffs; IR JSON not dumped by any verb | PARTIAL | W8; xml_patch tests |
| R30 | Autofit/word_wrap/margins/v_anchor | `tf.auto_size/word_wrap/margins/vertical_anchor/fit_text` | not read, not written (valign exists for table CELLS only) | GAP | — |

### 1.2 CREATE

| # | Feature | python-pptx | stichos | Verdict | Evidence |
|---|---------|-------------|---------|---------|----------|
| C1 | New deck from default template | `Presentation()` | `create --source-type presentation` requires **Presentation IR JSON** (markdown→pptx refused: CLI-E-001) | PARTIAL (different model) | P15 probe; engines/creation.rs:481-502 |
| C2 | Created deck loadable by reference reader | `prs.save()` → reloads | **BROKEN** — python-pptx hard-crashes (`relationship_lst` AttributeError); stichos `validate` flags 5 problems (3× OOX-E-023 orphan, 2× OOX-W-027); CLI still reports status=created, exit 0, diagnostics=[] | **GAP (blocker)** | probes P15/P16 (pp-created.pptx, pp-created2.pptx, pp-created-tpl.pptx) |
| C3 | Slides + text + run props from content | add_slide/shapes/runs | IR slides→slideN.xml with text/bold/font/size/alignment/geometry; core props via --title/--creator (dc:title/creator written, verified) | COVERED-in-IR / output broken by C2 | create_pptx.rs; pp-created.pptx core.xml |
| C4 | Template carry (theme/masters/layouts/table styles) | copy file then edit (skill rule 2); python-pptx has no template API | `create --template X.pptx`: W2.2 `apply_template_parts` copies ONLY theme1.xml+slideMaster1.xml+slideLayout1.xml bytes (creation.rs:689-697) — **no .rels siblings, no tableStyles.xml, no extra masters/layouts**; output still broken by C2. `.potx` → content-type rewrite (potx.rs) + `finish --delete-leading` | PARTIAL+broken | probe P17: theme bytes identical=True, tableStyles=False, slide rels=[], load FAIL, validate 5 problems |
| C5 | Charts | `add_chart(CategoryChartData)` | no route; xml_patch cannot create new parts (actions = set_attr/append_child/remove on existing parts) | GAP | patch.rs:1078-1099 |
| C6 | Slide size | `prs.slide_width=` | no dedicated op; **xml_patch set_attr on //p:sldSz works** (probe E14: 9144000 read back) | PARTIAL (escape hatch) | E14; pyoracle test_xml_patch_pptx_slide_size |
| C7 | Tables/pictures/shapes at create | add_table/add_picture/add_shape | IR-driven creation emits text/shape elements; no table/pic IR create path exercised (SlideElement table data not in create path) | PARTIAL | create_pptx.rs |

### 1.3 EDIT (write)

All ops driven via `stichos apply --ops <json> --direct --apply -o OUT` (note: default is dry-run;
`--direct` alone still previews — see D6). Every output checked: zip duplicate scan + `stichos validate`
+ python-pptx load. **All 15 valid-op outputs passed all three checks.**

| # | Feature | python-pptx | stichos op | Verdict | Probe |
|---|---------|-------------|-----------|---------|-------|
| W1 | Add slide (layout by ref, position) | `slides.add_slide(layout)` | `pptx_add_slide{layout_ref,position?}` — URI/ordinal/part-name/IR-id refs | COVERED | E1 (pos=1, layout2="Title and Content" verified), E2, E3, pyoracle ×3 |
| W2 | Delete slide (rel+part+CT cleanup) | drop_rel pattern (manual XML) | `pptx_delete_slide{slide_id}` — sldId+rel+part+rels+CT override, cascades notesSlide+orphan media; refuses last slide OOX-E-058 | COVERED except chart slides (W2b) | E2 (del2+add2: **no dup zip entries**, 4 slides, loadable), E4, last-slide refusal OOX-E-058 verified |
| W2b | Delete slide containing a chart | works (drop_rel; orphan chart part tolerated/dropped on save) | **REFUSED**: cascade misses `ppt/charts/chartN.xml` + `ppt/embeddings/*.xlsx` → post-commit validate OOX-E-023 orphan → accepted=false | GAP (honest refusal, functional) | pp-chartdeck probes: picture slide delete accepted=True; chart slide delete accepted=False OOX-E-023; fixture slide-3 delete refused |
| W3 | Duplicate slide | no API (XML) | `pptx_duplicate_slide{slide_id}` — part bytes copied, rels cloned EXCLUDING notesSlide (documented v1 limit), media/layout shared | COVERED (limit verified: duplicate of notes slide has NO notes — runtime-confirmed) | E13, pp-dupn probe |
| W4 | Move/reorder slide | no API (sldIdLst XML) | `pptx_move_slide{slide_id,position}` — final-list position; out-of-range refused OOX-E-059 (E19) | COVERED | E13 (see D5 same-batch caveat), pyoracle lifecycle chain |
| W5 | Add textbox/autoshape | `add_textbox`, `add_shape(preset)` | `pptx_add_shape{kind,text?/runs?,name?,preset?,geom,fill,line}` — textbox txBox=1/rect; autoshape preset verbatim (ellipse→OVAL read back) | COVERED | E5, pp-as probe (OVAL, fill 0070C0, text) |
| W6 | Shape delete (+media cascade) | no API (XML) | `pptx_delete_shape{slide_id,shape_id}` — cascades blip rels + orphan media | COVERED | pyoracle test_pptx_delete_shape_cascade |
| W7 | Shape geometry/rotation/fill/line (existing) | `shape.left=...`, `.rotation=`, `.fill`, `.line` | `set_shape_props{x/y/w/h_pt,rotation,fill_color,line_color,line_width_pt}` — pt×12700→EMU verified (100pt→1270000) | COVERED (write); read side broken (R9/G3) | E11 (rot=45.0, left=1270000) |
| W8 | Rich-run text (size/bold/italic/underline/color/font) | `p.add_run()`, `run.font.*` | `pptx_add_run_text{shape_id,runs,replace?}` + RichRun{text,bold,italic,underline,font_name,font_size_pt,color} | COVERED | E5 (18pt bold Arial #0070C0 + 14pt italic round-trip), E6 (replace in placeholder idx-1 ph, 20pt bold) |
| W9 | Paragraph level/alignment/spacing | `p.level=`, `.alignment=`, `.space_*`, `.line_spacing` | **no op** — add_run_text writes runs only, no pPr | GAP (xml_patch partial) | patch.rs:1044-1050 |
| W10 | Hyperlink add/edit | `run.hyperlink.address=` | **no pptx route; SILENT SKIP defect** — AddHyperlink hits route_ops catch-all (pptx_writer.rs:4895-4925, comment-only, no diagnostic) → accepted=true, success=true, output written, changed_parts=[], zero op diagnostics | **GAP + defect (D2)** | E22/pp-hl probe |
| W11 | Add table + data + geometry | `add_table(rows,cols,...)` | `pptx_add_table{rows,cols,data?,x/y/w/h_pt}` — even col split, python-pptx default row height, **sets firstRow=1 bandRow=1 but NO tableStyleId** | COVERED (style partial) | E7 (2×3, widths 1828800×3, cell(0,0)="a", flags set, styleId=None) |
| W12 | Column widths / row heights (set existing) | `columns[i].width=`, `rows[i].height=` | no op (only even split at add; `pptx_add_table_col{width_pt}` for NEW cols) | GAP (minor; xml_patch gridCol w) | E7 |
| W13 | tableStyleId GUID + flags | tblPr XML (skill recipe) | flags auto-set on add; **no GUID write** (no op; xml_patch append_child tableStyleId possible) | PARTIAL | E7 |
| W14 | Table cell props (fill/bold/italic/size/color/valign/margins) | `cell.fill`, run fonts, `cell.vertical_anchor`, margins | `pptx_set_table_cell_props{row,col,fill_color,bold,italic,font_size_pt,color,valign,margin_*_pt}` — all verified incl. valign alias + CT_TableCellProperties sequence | COVERED | E8 (fill FFC000, bold, 13pt, #101A2E, valign MIDDLE) |
| W15 | Table cell text | `cell.text=`, `cell.text_frame` | `set_table_cell_text{table_row,table_col,text,bold,italic}` (legacy R26.5-6c) + W9 delete_table oracle | COVERED | real_corpus_apply sweeps (cjk/comments/custom-styles corpus) |
| W16 | Cell merge/split | `_Cell.merge(other)`, `.split()` (1.0.2 HAS these) | **no op** | GAP (minor) | pptx.table._Cell |
| W17 | Delete table/row/col ops | no API (XML) | `pptx_delete_table{shape_id?}`, `pptx_add_table_row{position?,data?}`, `pptx_add_table_col{position?,width_pt?}` | COVERED | pyoracle test_pptx_table_ops, test_pptx_delete_table (W9) |
| W18 | Picture insert | `add_picture` | `insert_picture{data:[u8 JSON array],mime_type,alt_text,geom}` — works (note: data is a number array, not base64) | COVERED | E12 |
| W19 | Picture crop | `pic.crop_left=` (fraction) | `pptx_set_picture_crop{crop_left/right/top/bottom}` — thousandths-of-percent srcRect, merge semantics, range refusals OOX-E-072/073 | COVERED | E9 (0.25/0.1 over fixture's 0.1) |
| W20 | Notes write | `notes_slide.notes_text_frame.text=` | `set_slide_notes{slide_id,notes}` | COVERED | E10 |
| W21 | Slide size write | `prs.slide_width=` | xml_patch only (E14 works); no dedicated op | PARTIAL | E14 |
| W22 | Core props edit | `core_properties.title=` etc. | no op (create-time --title/--creator only); xml_patch on docProps/core.xml possible | GAP (minor) | — |
| W23 | Z-order | no API (spTree XML) | no op; xml_patch remove+append_child = move-to-end workaround | N/A-ish (escape hatch) | W8 docs |
| W24 | Freeform create | `shapes.build_freeform` | no op | GAP (minor) | — |
| W25 | Connector create/connect | Connector.begin_connect/end_connect | no op (read kind only) | GAP (minor) | — |
| W26 | Raw XML surgery | lxml on `_element` | `xml_patch` (set_attr/append_child/remove, strict XPath, atomic, journal+validate gates) — slide-size probe E14 green | COVERED | E14; pyoracle test_xml_patch_pptx_slide_size |
| W27 | Scripting (Rhai doc API) | n/a | `script --doc`: doc.add_slide/xml_patch/commit — one atomic transaction, sidecar output | COVERED | pyoracle test_script_pptx_add_slide (python-pptx readback) |
| W28 | Template finish | n/a | `finish --staged X --delete-leading N` — pure-Rust PptxDeleteSlide + post-commit OPC validation (4 checks passed); --com opt-in Windows | COVERED | E4 (4→3 slides, first title "Body Slide") |
| W29 | Journal/revert/validate around edits | n/a | apply journal + `validate` (OOX-E-023/025/058 family) + revert verbs | COVERED (beyond python-pptx) | E4 validate output; validate probes |

---

## 2. Skill-scenario parity results (office-file-analysis-creation)

**Scenario 1 — Analyze a deck.** PARTIAL. Achieved: slide count, layout count (11), master count,
shape kind/name inventory, table dims (3x3 via id), notes presence, theme font nodes (major/minor
latin+cs), accent color nodes ×6, slide_size node, chart presence (as drawing). NOT achieved:
run-level fonts (the scenario's centerpiece — nothing read, no colors at all, so the _SchemeColor
guard never even comes up), placeholder idx (body idx 1 unreachable as data), which-layout-per-slide,
table col widths/tableStyleId/flags, chart data (python-pptx: type+series+categories+title+legend;
stichos: one opaque node), shape geometry (1 of 8 shapes, wrong units), core props, AND any text
content in the actual inspect output (kinds/ids only — cross-cutting finding #4 of 01-python-docx.md).
Theme values exist in IR alt_text but no CLI/MCP output surfaces them.

**Scenario 2 — Template-preserving creation.** NOT ACHIEVED via `create` (C2/C4: output unloadable by
python-pptx, own validator rejects, template carry = 3 part bytes without rels/tableStyles). The
skill's actual workflow ("copy the file, then edit") DOES map cleanly onto stichos in-place surgery:
`cp deck.pptx out.pptx && stichos apply out.pptx --ops …` — every edit probe output retained
theme/masters/layouts/tableStyles (python-pptx loadable, validate green, layout names intact). So the
workflow is achievable, but only through the edit path, never through `create`.

**Scenario 3 — Slide deletion done right.** ACHIEVED for non-chart slides. Adversarial duplicate-entry
probe (delete 2 → add 2, the exact corruption class): **no duplicate zip entries**, 4 slides,
validate ok, python-pptx loads (E2). `finish --delete-leading 1` works pure-Rust with post-commit
validation (E4). Last-slide deletion honestly refused (OOX-E-058). Notes cascade covered by pyoracle
test_pptx_delete_slide_cascade_notes. EXCEPTION: slides containing charts cannot be deleted at all
(W2b — cascade misses chart/embedding parts; honest OOX-E-023 refusal, no corruption, but the op fails
where python-pptx's drop_rel pattern succeeds).

**Scenario 4 — Layout reuse + placeholder fill by idx.** PARTIAL. add_slide by layout_ref works
(URI/ordinal/name forms; E1). Placeholder targeting works by shape NAME or id (E6 filled the idx-1
body placeholder via "Content Placeholder 2") — but idx is never exposed as data (R6/R7), so the
skill's "fill by idx 13/20, not position" discipline cannot be expressed; an agent must discover
names from... nowhere (inspect shows kinds, not shape names — names live in ids only with --ids).
Run formatting (size/bold/color/name/italic) round-trips perfectly (E5/E6). Paragraph level (bullet
indent): no write op (W9) — the skill's `p.level = 2` has no stichos equivalent except xml_patch.

**Scenario 5 — Tables with the template's style.** PARTIAL. add_table+data+geometry solid (E7);
cell formatting incl. fill/valign/margins solid (E8); firstRow/bandRow flags auto-set; row heights
python-pptx-default even split (matches "heights are hints" spirit). Missing: tableStyleId GUID —
stichos writes NO style GUID on new tables and offers no op to set one on existing tables (the skill's
core recipe); per-column widths only at add-time even split (no set-existing op). python-pptx sets a
default GUID ({5C22544A-…}) on add and exposes columns[i].width. A stichos table therefore renders
unstyled where python-pptx's renders Medium-style; GUID reuse requires xml_patch append_child.

**Scenario 6 — Render-verify loop.** Out of parity scope per instructions. stichos HAS the loop
natively and more broadly: `render` (engines: libreoffice/pandoc/chromium/typst), `diff` (IR + XML
part diff), `region` (crop/zoom), `annotate` (lint boxes), `doctor` (engine probe), `perf`. Not rerun.

---

## 3. Runtime probe log (command → outcome)

| ID | Command (abridged) | Outcome |
|----|--------------------|---------|
| P1 | `stichos inspect "pp-fix deck.pptx" -j [--styles --media --coords --ids --bboxes]` | exit 0; structure{layout_count:11,slide_count:4}; kinds incl. slide_size:1, theme_font:{major,minor}.{latin,cs}, accent_color:0-5, notes:1, shape:table/image/drawing/placeholder:*; styles=null, media=null, coordinates=[] (PDF-only), bboxes=[1 entry, wrong units]; NO text content anywhere |
| P1b | inspect --output-format csv | `# budget: rows_total=0` — tabular export emits NOTHING for pptx (silent empty) |
| P2 | MCP `inspect_document detail=full` via stdio | identical summary JSON (no extra depth); tools/list → 27 active tools |
| P15 | `create --source pp-src.md --source-type markdown --format pptx` | REFUSED CLI-E-001 (markdown→pptx unsupported; honest) |
| P15b | `create --source pp-ir.json --source-type presentation --format pptx --title "Created Deck" --creator Auditor` | status=created, exit 0, diagnostics=[] → blob; **python-pptx LOAD FAIL (relationship_lst AttributeError)**; `validate` ok=false 5 problems (3×OOX-E-023 orphan layout/master/theme, 2×OOX-W-027); rels root xmlns=officeDocument (wrong); clrMap accent*=namespace URIs; no sldSz; dc:title/creator written correctly |
| P16 | same with IR containing 1 layout + 1 master | identical failure (bug is unconditional: create_pptx.rs:404 NS_R root) |
| P17 | `create --template "pp-fix deck.pptx"` (IR source) | created; theme1.xml bytes identical to template=True; tableStyles NOT carried; slide rels NOT carried; python-pptx LOAD FAIL; validate 5 problems |
| E1 | apply `pptx_add_slide{layout_ref:slideLayout2.xml, position:1}` | 5 slides; slides[1].slide_layout="Title and Content" (= slideLayout2.xml in default template — verified part→name map); loadable, validate ok |
| E2 | apply del slide 0 + del slide 1, then add 2 (separate batches) | **dups=[]**; 4 slides; loadable; validate ok |
| E3 | same-batch del slide 0 + add slide | rc=0; 4 slides; package ok (snapshot targeting: add unaffected) |
| E4 | `finish --staged pp-e4.pptx --delete-leading 1` | "validation: 4 checks passed", 3 slides remain, first title "Body Slide" |
| E5 | `pptx_add_shape{kind:textbox, runs:[18pt bold Arial #0070C0, 14pt italic], fill FFFF00, line FF0000 w2}` | python-pptx: b=True sz=18 c=0070C0 n=Arial; r1 italic sz=14; 3 solidFill in shape xml; loadable |
| E6 | `pptx_add_run_text{shape_id:"Content Placeholder 2", replace:true, runs:[20pt bold #E2483A]}` | placeholder idx-1 text replaced; bold+20pt verified; loadable |
| E7 | `pptx_add_table{2×3, data, 432pt width}` | grid 2×3, widths [1828800×3], cell(0,0)="a"; tblPr firstRow=1 bandRow=1 **styleId=None**; loadable |
| E8 | `pptx_set_table_cell_props{r1c1, fill FFC000, bold, 13pt, #101A2E, valign center, marT 2pt}` | all verified (valign MIDDLE, fill in tc xml); loadable |
| E9 | `pptx_set_picture_crop{AuditPic, left 0.25, right 0.1}` | crop_left=0.25 crop_right=0.1 (was 0.1); loadable |
| E10 | `set_slide_notes{slide 1, "Edited notes AUDIT-99"}` | notes_slide text exact; loadable |
| E11 | `set_shape_props{TextBox 3, rotation 45, fill 00B050, x 100pt}` | rot=45.0, left=1270000 EMU (=100pt×12700 — writer pt semantics confirmed); loadable |
| E12 | `insert_picture{data:[u8 array], image/png, geom}` | 1 picture on slide; loadable |
| E13 | same-batch `duplicate_slide{0}` + `move_slide{4, pos 0}` | accepted=true, 5 slides — but final order [Blank, Title, T&C, TitleOnly, dup]: the move retargeted to slide4.xml (Blank) via the out-of-range-ordinal→part-name fallback (pptx_writer.rs:2392-2396); the duplicate did NOT move. Documented limit (batch-start snapshot) + documented resolution form; failure mode is silent mis-target, not refusal |
| E14 | `xml_patch set_attr //p:sldSz cx=9144000 cy=6858000` | python-pptx slide_width=9144000; loadable |
| E15-E21 | invalid ops: bad slide_id / empty runs / table data overflow / move pos 99 / bad layout_ref / crop 1.5 | **7/7 honest refusals**: accepted=false + correct codes (OOX-E-040/070/064/059/057/072); no output file written; BUT process exit code = 0 in all cases |
| E16 | delete-down-to-one chain | sid "3" (chart slide) REFUSED OOX-E-023 orphan chart1.xml — cascade gap surfaced; picture-only slide delete accepted; chart-slide delete refused; last-slide delete OOX-E-058 |
| E22 | `add_hyperlink{target, elem:"id-nonexistent"}` on pptx | **accepted=true, success=true, output written, changed_parts=[], byte_diffs all changed=false, ZERO op diagnostics** — silent skip (route_ops catch-all pptx_writer.rs:4895+) |
| P-chart | python-pptx ground truth on fixture chart | COLUMN_CLUSTERED, legend+title "Quarterly Sales", Q1/Q2 values, 4 categories — vs stichos shape:drawing:1 opaque |
| P-as | `pptx_add_shape{kind:autoshape, preset:ellipse}` | python-pptx: AUTO_SHAPE, auto_shape_type=OVAL(9), fill SOLID 0070C0, text "Oval" |
| P-dupn | `duplicate_slide{3}` (notes slide) | duplicate has NO notes (documented v1 limit — accurate) |
| P-bboxes | inspect --bboxes | 1 bbox of ~8 shapes; textbox at 0.5in → bbox_pt [0.5,6.5,4.0,0.5] (inches labeled pt) |
| P-validate-created | `stichos validate pp-created.pptx` | ok=false, 5 problems — validator CATCHES the create output that the CLI shipped as success |

Round-trip loadability: **15/15 valid edit outputs load in python-pptx** + zip-clean + validate-ok.
The only unloadable outputs come from the CREATE path (P15b/P16/P17).

---

## 4. Substantiation check (repo honesty)

| Claim | Evidence checked | Holds? |
|-------|------------------|--------|
| support-matrix.md 13 PPTX rows == CAPABILITIES | capability.rs:110-131 vs support-matrix.md:94-106 — identical 13 rows/states; parity_gate 9/9 (established, includes matrix projection) | YES |
| 10 write rows guarded | capability_guard.rs:199-208 write probes for shape_tree/placeholders/table_cells/notes/slide_ops/shape_ops/tables/rich_text/picture_crop/raw_xml; `probe_table_covers_every_claimed_direction` + `advertised_write_has_route` execute them | YES |
| 5 read rows guarded | read probes shape_tree/placeholders/table_cells/notes/charts (capability_guard.rs:221-225); charts probe honestly commented "chart data itself is NOT parsed — frame surfacing only" (:1765-1792) | YES (with the caveat below) |
| `charts: Read` row meaning | Row is true ONLY as "opaque frame surfaces"; python-pptx reads full chart data. capability.rs:55-57 doc says so. A reader of the matrix alone would overestimate | WEAK ROW (honest comment, misleading state name) |
| `theme: None` / `slide_size: None` + rationale "parsed and dropped by the pptx reader" (capability.rs:55-57) | **Rationale factually wrong since W9/W10**: read_pptx parses sldSz→width_pt/height_pt (pptx.rs:226-243) and theme→theme_fonts/accent_colors (pptx.rs:66-67, 1472-1601); ir_convert surfaces slide_size/theme_font/accent_color nodes (ir_convert.rs:323-365); goldens/parity/pptx_shape_tree.json:40-66 expects them. By the matrix's own semantics ("Read = reaches IR tree as tagged node"), these rows should be Read. Guard design (`none_rows_have_no_verified_direction`) makes None rows unprobeable by construction — the under-claim is invisible to the suite | **NO — stale rationale, under-claim** |
| §W5 known limits (lib-parity-plan.md:337-343) | (a) same-batch snapshot targeting — confirmed E13/E3; (b) duplicate_slide notes exclusion — confirmed P-dupn; (c) attribute-order normalization — pre-existing, rides along (E-probe outputs re-serialize, md5 differs with 0 changed parts, e.g. pp-hl); (d) add_run_text-on-table→first cell — documented, not re-probed (time-box) | YES (all accurate) |
| op-coverage net "every route listed" (real_corpus_apply.rs:6341-6346) | 13 pptx routes + xml_patch listed; reverse net real (pyoracle op-name scanner, variant-existence pins). **Hole**: legacy pptx routes `set_slide_notes`, `set_table_cell_text`, `insert_picture` are real write routes (pptx_writer.rs:1705-1790) in NEITHER OP_ROUTES nor LEGACY_WIRES — same class as the openpyxl audit's set_cell_rich hole, lower severity (all three DO have sweep+guard acceptance: real_corpus_apply.rs:1722-1790, 1879+, 2274-2286; capability_guard InsertPicture/SetTableCellText) | MOSTLY (net table incomplete) |
| "27 MCP tools" | tools/list runtime → 27 active | YES |
| W9 delete_table oracle | test_write_parity.py:820-853 (by-id + default-first-table routes) | YES |
| pyoracle pptx oracles real | 9 pptx op tests + xml_patch slide-size + script add_slide — all assert via python-pptx readback (Presentation(out), slide counts, layout names, cell text) | YES |
| "create: presentation → pptx native ooxml" (CLI help, support-matrix:184) | Output unloadable by python-pptx + own-validate-failing, yet status=created with no validate gate and no test asserting reference-reader loadability (create_pptx.rs unit tests check ZIP entry existence + stichos-internal roundtrip only; pyoracle has ZERO create-pptx tests) | **NO — broken claimed surface** |
| finish --delete-leading pure-Rust + validation | E4: "validation: 4 checks passed"; help text accurate | YES |

---

## 5. Ranked GAP / PARTIAL / defect list

> **UPDATE 2026-12-27 — this list and the §6 verdict deductions are
> SUPERSEDED:** every blocker and major finding below was re-tested and is
> fixed on the 2026-12-27 binary — G1/V2 create blocker dead, G2/E22
> silent-accept dead (honest OOX-E-080 refusals), G3 geometry units, G4 chart
> read, G5 read surface (43/43 read probes), G6 chart-slide delete, G7 chart
> create, G9/G10/G11/G16 fixed, G8 partial (cell merge/split still absent);
> G12 mis-target, G13 exit code, G14 preview, G15 CSV/TSV remain open
> (`06-reverify-pptx-2026-12-27.md` §2 F1–F17 + §4). *(Lead note 2026-12-29:
> G13 exit code + G14 preview were closed the same day by Wave E3/E4 —
> `docs/reverify-workplan-2026-12-27.md` §3.1 status update; G12/G15 remain
> open.)* The §6 verdict
> ("Read PARTIAL / Creation NOT ACHIEVED") is superseded by report 06 §1:
> all three surfaces achieved-with-limits.

| # | Sev | Finding | Evidence | Suggested fix (one line) |
|---|-----|---------|----------|--------------------------|
| G1 | **BLOCKER** | `create --source-type presentation --format pptx` output is unloadable by python-pptx (rels root xmlns = officeDocument instead of package relationships ns) + orphan layout/master/theme parts (no slide→layout/layout→master/master→theme rels) + missing CT overrides + schema-invalid clrMap (namespace URIs as scheme-color values) + no sldSz + dangling rIds when IR layouts/masters empty; CLI reports created/exit 0 with empty diagnostics; no test asserts reference-reader loadability | create_pptx.rs:25, 388-391, 401-438; probes P15b/P16 | Fix build_presentation_rels root ns to `package/2006/relationships`, emit per-part .rels (slide→layout, layout→master, master→theme), CT overrides, real clrMap values, sldSz; gate `create` on `validate` before reporting success; add a pyoracle create→python-pptx-load oracle |
| G2 | **MAJOR** | Silent-accept defect class (pptx analogue of docx/xlsx audit findings): ~30 docx/xlsx-specific ops incl. `add_hyperlink`/`set_cell_hyperlink` hit the pptx route_ops catch-all with NO diagnostic → accepted=true, success=true, file written, nothing changed. Contrast: SetRunProps/SetCellValue at least warn (OOX-W-023/024) | pptx_writer.rs:4895-4925; probe E22/pp-hl | Push a Warning diagnostic ("op not applicable to pptx") in the catch-all arm, or refuse at executor with accepted=false; add a coverage test that every PatchOp variant yields a diagnostic or a route per format |
| G3 | **MAJOR** | Geometry unit bug: reader divides EMU by 914400 (inches) into fields named `_pt` (sldSz + xfrm); docstrings say points; `test_parse_xfrm` bakes the wrong values (1828800 EMU → asserts 2.0; correct 144.0). Writer multiplies by 12700 (pt). Read→write round-trip shrinks shapes 72×; `bbox_pt` manifests wrong | pptx.rs:238-239, 1634-1645, 2751-2754; E11 vs P-bboxes | Divide by 12700.0 in both spots; fix test_parse_xfrm expectations (144.0/72.0/576.0/288.0); audit consumers of width_pt |
| G4 | **MAJOR** | Chart read = opaque frame only: `Presentation.charts` never populated (dead IR structs + dead ir_convert chart nodes); python-pptx reads chart_type/series/categories/values/title/legend. Matrix row `charts: Read` overstates vs reference lib (guard comment honest) | pptx.rs:87; ir.rs:1570-1578, 1544-1553; ir_convert.rs:373-401; P-chart | Populate `charts` from chartN.xml (c:ser/c:cat/c:val/c:tx) — the IR structs already exist; or rename the row `chart_frames` |
| G5 | **MAJOR** | Read surface for skill scenario 1: run-level fonts/colors never read (bold/italic/font/size hardcoded None; no color field), paragraph structure flattened (runs joined with spaces), placeholder idx + layout-placeholder list absent, slide→layout link absent, table grid/style/widths absent, core props absent, image bytes absent, rotation/autofit/hyperlinks/paragraph props absent; and inspect/MCP output carries no text content at all (cross-cutting with docx audit #4) | pptx.rs:1102-1105, 333, 1121-1157; ir.rs:1610-1671; P1 | Populate SlideElement run props + add paragraph/run child nodes with alt_text; add Placeholder.idx; add Slide.layout_ref; emit cell text + core props into the tagged tree (budget-capped) |
| G6 | **MAJOR** | Chart-bearing slides cannot be deleted: PptxDeleteSlide cascade covers notesSlide + media but not `ppt/charts/*.xml` / `ppt/embeddings/*.xlsx` → post-commit validate OOX-E-023 → honest refusal, op fails where python-pptx drop_rel succeeds | pp-chartdeck probes (picture slide ok, chart slide refused); pptx.rs cascade | Extend the delete cascade to chart parts + their embedding workbooks (and any rel-target part with no remaining referents) |
| G7 | MINOR | No chart CREATE (python-pptx add_chart); xml_patch cannot create parts | patch.rs XmlPatchAction (3 actions, existing parts only) | New `pptx_add_chart` op (series/categories payload → chartN.xml + rel + CT) or document as out-of-scope |
| G8 | MINOR | tableStyleId GUID: not written on add (flags firstRow/bandRow are), no op to set on existing tables; per-column/per-row width set-existing absent; cell merge/split absent (python-pptx 1.0.2 has _Cell.merge/split) | E7; patch.rs (no op) | Add tableStyleId/firstRow/bandRow + column-width fields to pptx_add_table / a new pptx_set_table_props op |
| G9 | MINOR | Paragraph-level write (level/alignment/space_before/after/line_spacing) absent — runs-only rich text; skill's bullet-indent recipe unreachable except via xml_patch | patch.rs:1044-1050 | Extend PptxAddRunText with optional pPr (lvl, algn, spcBef/spcAft, lnSpc) |
| G10 | MINOR | theme/slide_size matrix rows None with stale rationale ("parsed and dropped") — actually parsed AND surfaced as feature nodes (values not CLI-visible); under-claim invisible to guard by design | capability.rs:55-57; ir_convert.rs:323-365; goldens | Update row states to Read + rationale; optionally surface alt_text values in inspect |
| G11 | MINOR | Coverage-net table incomplete: set_slide_notes / set_table_cell_text / insert_picture unlisted in OP_ROUTES/LEGACY_WIRES (they do have sweep+guard acceptance, so not unvalidated — same class as openpyxl set_cell_rich hole) | real_corpus_apply.rs:6347-6440 vs pptx_writer.rs:1705-1790 | Add the three legacy wires to LEGACY_WIRES |
| G12 | MINOR | Same-batch compound ops can silently mis-target: out-of-range ordinal falls back to part name (slide "4" in a 4-slide deck → slide4.xml), so duplicate+move-by-ordinal moved the WRONG slide with accepted=true (documented limit + documented resolution, but the combination is a footgun) | pptx_writer.rs:2387-2397; E13 | When an ordinal is out of IR range, emit a warning diagnostic naming the part-name fallback target |
| G13 | MINOR | CLI exit code 0 on accepted=false refusals (7/7 invalid ops) — JSON is honest, shell pipelines are not | E15-E21 | Exit non-zero when accepted=false (or document loudly) |
| G14 | MINOR | `apply` defaults to dry-run; `--direct` alone still previews with accepted=true/success=true and output_path=null — success-shaped response with no file (help text does document --apply; agents can trip) | pp-sanity probe; apply --help | Make the preview response's status field say "preview" explicitly, or require --apply/--dry-run |
| G15 | MINOR | inspect CSV/TSV export silently emits 0 rows for pptx (no presentations support in export_tabular) | P1b | Implement or refuse honestly ("tabular export not available for pptx") |
| G16 | MINOR | Core-properties EDIT absent (create-time flags only); python-pptx has 16 r/w fields | — | set_core_props op or extend xml_patch docs with a core.xml recipe |

Not gaps (parity-neutral): animations/transitions/sections/comments — absent from BOTH libs
(verified python-pptx 1.0.2 has no comments/sections API); z-order/group-create/connector-create —
no python-pptx API either (XML-only; stichos xml_patch covers move-to-end).

---

## 6. Verdict detail

- **Edit parity (W5): ACHIEVED-WITH-KNOWN-LIMITS.** 15/15 valid write ops function (slide
  lifecycle, shapes, tables, rich text, crop, notes, picture insert, geometry+rotation, xml_patch,
  script, finish), every output zip-clean + validate-green + python-pptx-loadable; 7/7 invalid ops
  honestly refused with correct codes; all four §W5 documented limits verified accurate. Deducted
  for: G2 (silent-accept class), G6 (chart-slide delete), G12 (mis-target footgun), G13/G14 ergonomics.
- **Read parity: PARTIAL.** Structure/kinds/notes/theme-presence/chart-presence surface; the
  analysis content a real workflow needs (run fonts, placeholder idx, layout mapping, table grid,
  chart data, geometry — with G3's unit bug, core props, text-in-output) does not. G5 is the bulk.
- **Creation parity: NOT ACHIEVED.** The only native pptx creation path ships packages the reference
  reader cannot open and stichos's own validator rejects, while reporting success (G1). Template
  carry-over is cosmetic (3 parts, no rels). The skill's copy-then-edit workflow survives only via
  the edit path.
- **Repo honesty:** matrix rows substantiated and guarded (both-direction doctrine real); the two
  None rows under-claim with a stale rationale (G10); `charts:Read` is honest-in-comments but
  overstates vs python-pptx (G4); the create surface claim is contradicted by runtime (G1); the
  op-coverage net has a 3-route table hole (G11, mitigated by other acceptance sources).
