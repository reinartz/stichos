# stichos 0.3.0 vs openpyxl 3.1.5 — XLSX functional-parity audit

Date: 2026-12-13. Tree: /localdata/workspace/stichos (working tree incl. uncommitted W9/W10).
Binary: target/debug/stichos (0.3.0). openpyxl 3.1.5 (python3.14, /usr/lib/python3.14/site-packages/openpyxl).
Method: static mapping (capability.rs / patch.rs / xlsx.rs / xlsx_writer.rs / executor.rs / guards / pyoracle)
+ 35 runtime probes (scratch: /tmp/opencode/alignment/xl-*). No repo files modified.

## Overall verdict

**NOT ACHIEVED as full parity — and "achieved-with-known-limits" does NOT hold either.**
The *claimed* capability surface is honest and guard-backed (19/19 matrix rows have probes;
14 pyoracle xlsx oracles real; F5/F7/§10 limits accurate). But three runtime defects found are
**outside or understate the documented known-limits**:

1. **BLOCKER** — `set_cell_value` corrupts shared-string-encoded workbooks (Excel's native
   encoding): output refuses to load in openpyxl. The 21-file corpus has **zero** sharedStrings
   files, so no sweep can catch it.
2. **MAJOR** — `set_cell_rich` emits schema-invalid double `<is>` on any non-empty target cell;
   openpyxl reads the OLD value. Its only acceptance signals (byte-substring sweep, unit test with
   `ElementId::default()`) pass vacuously on the malformed output.
3. **MAJOR** — `set_workbook_protection` with a password writes a non-standard `password=`
   attribute that makes openpyxl **hard-crash on load** (whole workbook unreadable). §10 says
   "openpyxl cannot read it back" — understated.

Counts (62-row inventory below): **COVERED 33 · PARTIAL 14 · GAP 12 · N/A/EXCEEDS 8** (N/A+exceeds
counted separately: 5 N/A, 3 exceeds-openpyxl).

---

## 1. Feature inventory

Verdict key: COVERED (evidence-backed both claimed direction), PARTIAL, GAP, N/A.
Evidence refs: CAP = crates/gp-core/src/capability.rs; PATCH = crates/gp-core/src/patch.rs;
XLSX = crates/adapters-ooxml/src/xlsx.rs (reader); XW = xlsx_writer.rs; IR = crates/gp-core/src/ir.rs;
GUARD = crates/adapters-ooxml/tests/capability_guard.rs; SWEEP = tests/real_corpus_apply.rs;
PYO = harness/pyoracle/test_write_parity.py; EXEC = crates/adapters-ooxml/src/executor.rs.

### 1a. Read / analysis

> **UPDATE 2026-12-27:** rows R5/R6/R11/R12/R24/R34 below are **SUPERSEDED** —
> fixed by audit Waves A–D and re-tested fixed with openpyxl read-backs in
> `05-reverify-xlsx-2026-12-27.md` §2 (all five read-surface claims in §2.8:
> sheet state + tabColor; SST rich runs; per-cell styles — "R12 is closed";
> comments — "2026-12-13 R24 GAP closed"; core properties).

| # | Feature | openpyxl API | stichos surface | Verdict | Evidence |
|---|---------|--------------|-----------------|---------|----------|
| R1 | Load workbook, sheets, order | `load_workbook`, `wb.sheetnames` | `read_xlsx` → Spreadsheet IR, document order | COVERED | XLSX:2708; probe: inspect kinds sheet:Data/Hidden/VeryHidden in order |
| R2 | read_only=True streaming | `load_workbook(read_only=True)` | none (whole-package parse) | N/A | architecture difference; no streaming claim |
| R3 | data_only cached values | `load_workbook(data_only=True)` | `SheetCell.cached_value` + `__cached_value` IR nodes | COVERED | IR:1122; probe M4: formulas-cached corpus → 4 formula + 9 cached nodes |
| R4 | Sheet names/order | `ws.title`, `sheetnames` | `Sheet.name` | COVERED | IR:1067 |
| R5 | Sheet state visible/hidden/veryHidden | `ws.sheet_state` | **not parsed** — `read_sheets` extracts name+sheetId only | GAP | XLSX:793-827; IR Sheet has no state field (SheetView.state reads a different, rarely-set attr, XLSX:1017) |
| R6 | tabColor | `ws.sheet_properties.tabColor` | **not parsed** | GAP | grep tabColor in xlsx.rs: none |
| R7 | sheet_view zoom/gridlines | `ws.sheet_view.*` | `SheetView.zoom_scale/show_grid_lines/show_row_col_headers` | COVERED | XLSX:1008-1016; IR:1195-1203 |
| R8 | Cell values numeric/string | `ws[c].value` | `SheetCell.value` | COVERED | XLSX:2448+; probe CSV export |
| R9 | bool/datetime/error type fidelity | typed values (True, datetime, "#DIV/0!") | value strings only; **no data_type field**; datetimes stay serial (46369.4375) | PARTIAL | IR:1113-1133 (no type field); probe CSV: `true`, `46369.4375`, `#DIV/0!` |
| R10 | Formula strings | `ws[c].value` ("=...") | `SheetCell.formula` | COVERED | IR:1120; probe: `__formula` nodes |
| R11 | Rich text CellRichText | `load_workbook(rich_text=True)` | inline-string runs only (`parse_rich_runs_from_is`); **shared-string runs flattened** to plain text | PARTIAL | XLSX:252-330, 2448-2455; XLSX:216-239 (`read_shared_strings` concatenates, drops rPr); probe M5: openpyxl `CellRichText('BOLDRUN plain')` vs stichos csv `BOLDRUN plain` |
| R12 | Cell styles font/fill/border/alignment/protection | `ws[c].font/.fill/.border/.alignment/.protection` | per-cell `style_name` + `number_format` only; styles.xml table parsed but NOT in IR (resolution-only) | PARTIAL | XLSX:33-113 (XlsxStyles), 2361, 683-691; IR SheetCell has no font/fill/border fields |
| R13 | Named styles | `wb.named_styles` | `style_names` parsed + per-cell resolution | COVERED (read) | XLSX:367-677 |
| R14 | Merged cells | `ws.merged_cells` | `Sheet.merged_ranges` | COVERED | IR:1070; probe: `__merged_ranges` |
| R15 | Column dims width/hidden/outline | `ws.column_dimensions` | `ColumnDimension{width,best_fit,hidden,outline_level,style}` | COVERED | IR:1216-1224 |
| R16 | Row dims height/hidden/outline | `ws.row_dimensions` | `RowDimension{height,custom_height,hidden,outline_level,collapsed,ph}` | COVERED | IR:1228-1236 |
| R17 | freeze_panes | `ws.freeze_panes` | `Sheet.freeze_panes` (pane x/ySplit/topLeft) | COVERED | XLSX:1020-1050; GUARD:226; probe: B2 round-trip |
| R18 | autofilter range | `ws.auto_filter.ref` | `AutoFilter.ref_range` | COVERED | IR:1240; GUARD:227 |
| R19 | autofilter criteria | `auto_filter.filterColumn` | `AutoFilterColumn{col,blank,filter_rules}` parsed | COVERED (read) | IR:1247-1257 |
| R20 | Defined names wb+local scope | `wb.defined_names`, `ws.defined_names` | `DefinedName{name,ref_formula,local_sheet_id,builtin,comment,hidden}` | COVERED | IR:1173-1180; probe: definedname:MyRange + definedname:LocalName + _xlnm.* |
| R21 | Conditional formatting all kinds | `ws.conditional_formatting` | `Sheet.conditional_formats`; guard read probe | COVERED | IR:1088; GUARD:228; probe: 5 rules cellIs/expression/colorScale/dataBar/iconSet |
| R22 | Data validations | `ws.data_validations` | `Sheet.data_validations`; guard read probe | COVERED | IR:1090; GUARD:229; probe: list+whole |
| R23 | Tables ListObject name/ref/style | `ws.tables`, `TableStyleInfo` | `XlsxTable{name,display_name,ref_range,table_style_info,columns,totals_row_shown}` | COVERED (read) | IR:1292-1302; probe: table:DataTable |
| R24 | Cell comments | `ws[c].comment` | **not parsed** (xl/commentsN.xml ignored) | GAP | §10 honest list; probe: inspect annotations.comments=0 on commented fixture; capability row honestly `cell_comments: Write` |
| R25 | Hyperlinks | `ws[c].hyperlink` | `Hyperlink{target,tooltip,anchor,rid,display_text}` | COVERED | IR:929-937; GUARD:234; probe round-trip |
| R26 | Charts | `ws._charts` (read) | **no surface, no capability row** (pptx has `charts: Read`; xlsx has none) | GAP | probe M8: fixture with BarChart → zero chart/drawing kinds; parts preserved byte-identical on edit (M11) |
| R27 | Images | `ws._images` (read) | no surface | GAP | probe M8: image_count=0 with --media on fixture holding a PNG |
| R28 | Pivot definitions | `openpyxl.pivot` (limited read) | no surface; parts preserved | GAP | grep pivot: none in adapters-ooxml |
| R29 | Sheet protection read | `ws.protection` | `Sheet.protection` (SheetProtection) | COVERED | IR:1094; GUARD:232; probe |
| R30 | Workbook protection read | `wb.security` | **no IR field** (Spreadsheet = sheets + defined_names only) | GAP | IR:1054-1061 |
| R31 | Print area / print titles | `ws.print_area`, `print_title_rows` | surfaced as `_xlnm.Print_Area` / `_xlnm.Print_Titles` defined names | COVERED | probe: definedname:_xlnm.Print_Area, _xlnm.Print_Titles |
| R32 | Page setup read | `ws.page_setup`, `page_margins` | `PageSetup{orientation,paper_size,scale,fit_to_*,...}` + `header_footer` | COVERED | IR:1345+; GUARD:233; probe: pagesetup:landscape + headerfooter |
| R33 | External links | `wb._external_links` | not parsed; parts preserved byte-identical | GAP | grep externalLink: none |
| R34 | Workbook properties (creator/title) | `wb.properties` | not parsed on read (create supports --creator/--title, W2.5) | GAP | grep core.xml/creator in xlsx.rs: none |
| R35 | Raw XML / low-level read | lxml via `openpyxl.xml` | no raw-part dump in CLI/MCP (IR only); xml_patch is WRITE-only raw access | PARTIAL | xml_patch docstring xml_patch.rs:1-24 |

### 1b. Creation

| # | Feature | openpyxl API | stichos surface | Verdict | Evidence |
|---|---------|--------------|-----------------|---------|----------|
| C1 | Workbook from CSV | `Workbook()` + manual fill | `create --source-type csv --format xlsx` | COVERED | probe M1/csv: typed int/float, bold header, openpyxl reads back |
| C2 | Workbook from markdown table | — | `create --source-type markdown-table` | COVERED | probe M1: ('city','pop'),('Paris',2148) |
| C3 | Workbook from IR JSON | — | `create --source-type spreadsheet` (IR JSON; TSV honestly refused ENG-E-003) | COVERED | probe M2 |
| C4 | create_sheet | `wb.create_sheet` | `add_sheet` op (+position) | COVERED | PATCH:415-419; probe: S2 added |
| C5 | Cell value + formula write | `ws[c]=...` | `set_cell_value` (inline-str encoding), `write_formula` | PARTIAL | probes PASS on openpyxl files; **BLOCKER on shared-string files** (see G1); PATCH:490 |
| C6 | Rich-text write | `CellRichText` assign | `set_cell_rich` op + `edit --kind cell --runs` sugar | GAP (broken) | probe: double `<is>`; XW:938-961 + span_mut.rs:1065-1070 (InsertNode appends child); see G2 |
| C7 | Style objects Font/Fill/Border/Alignment/Protection | style assignment | `set_cell_style`: font_color/fill_color/bold/italic/number_format/border ONLY; **destructive reset of unlisted props** | PARTIAL | PATCH:246-255; probe M10: Courier/20/green/0.00% → name/size/color/numfmt all reset |
| C8 | number_format | `cell.number_format` | via set_cell_style | COVERED (w/ C7 caveat) | probe P5: 0.00% round-trip |
| C9 | merge/unmerge | `merge_cells` | `merge_cells`/`unmerge_cells` + OOX-E-051/052/053 refusals | COVERED | PATCH:500-507; probes + error battery |
| C10 | Row/col dims write | `column_dimensions[...].width` | `set_row_col_dim` width/height/hidden; **0-based indices** (col_index=2→col C); no outlineLevel | PARTIAL | XW:2929-3019 (`(ci+1)`); probe: col_index=2 → `<col min="3">`; inconsistent with InsertRows 1-based (PATCH:516) |
| C11 | Freeze panes | `ws.freeze_panes` | `set_freeze_pane` (wire name singular!) | COVERED | probe: row=1,col=1 → pane xSplit=1 ySplit=1 B2 |
| C12 | Autofilter write | `ws.auto_filter` | `set_auto_filter` range ONLY; **destroys existing filterColumn criteria** | PARTIAL | PATCH:271-275; probe M6: criteria ['keep'] → gone after re-set |
| C13 | CF create all kinds | CellIs/Formula/ColorScale/DataBar/IconSet rules | `set_conditional_format` 6 kinds (cellIs/formula/top10/containsText/dataBar/iconSet) | COVERED | PATCH:287-332; PYO:528-571; probe |
| C14 | DV create all types | DataValidation | `set_data_validation` full matrix + prompt/error fields | COVERED | PATCH:369-397; PYO:573+; probe |
| C15 | add_table + TableStyleInfo | `add_table`, `TableStyleInfo` | `add_table`/`remove_table`; **no style param** | PARTIAL | PATCH:398-409; probe: T1 added, no style settable |
| C16 | Defined name add | `DefinedName` | `set_defined_name` (+sheet_id local scope) | COVERED | PATCH:356-361; probe |
| C17 | Comment add | `Comment` | `set_cell_comment` (no VML legacyDrawing — Excel UI display limit, documented) | COVERED (caveat) | PATCH:464-479; PYO:437-497; probe |
| C18 | Hyperlink add | cell.hyperlink | `set_cell_hyperlink` | COVERED | PATCH:350-355; probe |
| C19 | Sheet protect + per-cell unlock | `protect_sheet`, `Protection(locked=False)` | `set_sheet_protection` (sheet-level; plaintext password in legacy `password` attr); **no per-cell locked field anywhere** | PARTIAL | PATCH:333-339; XW:1660-1666; probe: prot=True, pw read back as 'pw' |
| C20 | Workbook protection (password) | `wb.security` | `set_workbook_protection`; flags OK, **password → openpyxl load crash** | PARTIAL (major caveat) | see G3; PYO:513-526 asserts raw XML only |
| C21 | Page setup write | `page_setup.*` | `set_page_setup`: orientation/paper_size/margins ONLY (no scale/fitToPage/print area/titles/H&F) | PARTIAL | PATCH:340-349; probe |
| C22 | add_image | `add_image` | **no op** | GAP | no PatchOp variant; see G5 |
| C23 | Chart creation | BarChart/LineChart/PieChart... | **no op** | GAP | see G5 |
| C24 | Named style create | `add_named_style` | no op | GAP | — |
| C25 | save | `wb.save` | apply writes `.edited.` sidecar / `-o` | COVERED | probes |

### 1c. Editing (beyond creation)

| # | Feature | openpyxl API | stichos surface | Verdict | Evidence |
|---|---------|--------------|-----------------|---------|----------|
| E1 | insert/delete rows+cols w/ shift | `insert_rows`/`delete_rows` (no ref-shift of formulas) | `insert_rows/delete_rows/insert_cols/delete_cols` + full ref-shift engine (formulas/merges/CF/DV/hyperlink/autofilter/dimension/tables) | COVERED | PATCH:508-605; xlsx_refshift.rs; xlsx_shift_property.rs (11 proptests); probe: C1 `=SUM(B1:B3)` → C2 `=SUM(B2:B4)`; documented limits ($-anchors, cross-sheet, 3-D, defined names) in PATCH:526-574 |
| E2 | sort | — (openpyxl has no sort) | `sort_range` (stable, numeric/string, empties last) | COVERED (exceeds) | PATCH:606-626; probe desc sort |
| E3 | Sheet lifecycle | create/remove/move/copy | add/delete/rename/reorder/copy; copy refuses internal rels (OOX-E-047, documented) | COVERED | PATCH:410-451; probe M9: OOX-E-047 accepted=false |
| E4 | rename cross-sheet ref rewrite | — (openpyxl doesn't either) | not done (documented v1 limit) | GAP (documented) | PATCH:426-434 |
| E5 | Raw XML edit | lxml manipulation | `xml_patch` (set_attr/append_child/remove, strict XPath subset, OOX-E-075…079) | COVERED | PATCH:1133-1141; probes: tabColor append_child → openpyxl reads FFE2483A; zoom/gridlines set_attr → 85/False |
| E6 | Cell value edit (inline-str files) | `ws[c]=...` | `set_cell_value` | COVERED | probe; but see G1 blocker |
| E7 | Cell value edit (shared-string files) | works | **corrupts** (`t="s"` kept, `<v>` span replaced with text) | GAP (blocker) | see G1 |
| E8 | Chart/image edit | n/a (openpyxl drops on re-save) | no ops; **preserved byte-identical** through edits | EXCEEDS | probe M11: chart1.xml/drawing1.xml/image1.png byte-identical, openpyxl still sees 1 chart + 1 image after edit |
| E9 | Pivot edit | n/a (read-only defs) | n/a | N/A | — |
| E10 | VBA edit | n/a (keep_vba preserve only) | no route; C10 gate refuses macro-part writes; zero-patch preserves vbaProject.bin | N/A/EXCEEDS (preserve) | executor.rs policy; PATCH xml_patch C10 gate |
| E11 | Formula evaluation | none (openpyxl never evaluates) | C15 engine (~70 fns incl. XIRR/XNPV/COUNTIF) | EXCEEDS | §10 subagent 4 |
| E12 | Tracked revisions/journal/diff/revert | none | revisions (docx), journal, diff, revert verbs | EXCEEDS | CLI verbs |
| E13 | edit --kind comment sugar | n/a | **honest refusal for xlsx**: "unsupported format for comment write-back: xlsx" | PARTIAL (asymmetry) | probe M3; sugar route docx-only; apply `set_cell_comment` works |

---

## 2. Runtime probe log (command → outcome)

All under /tmp/opencode/alignment/. BIN = target/debug/stichos.

| # | Probe | Command (abridged) | Outcome |
|---|-------|--------------------|---------|
| 1 | Fixture build | `python3 xl-make-fixture.py` (styles/merge/CF×5/DV×2/table/comment/hlink/dims/freeze/af/protection/tabColor/zoom/gridlines/print/hidden sheets/chart/image/rich/datetime/bool/error/defined-names×2) | saved; openpyxl read-back confirms all |
| 2 | Inspect fixture | `BIN inspect xl-fixture.xlsx --json --styles --annots --ids` | kinds: cells, `__formula`×2, `__cached_value`×8, merges, autofilter, cf×5 kinds, col/row dims, dataval×2, definedname×5 (incl. LocalName + _xlnm.*), headerfooter, hyperlink, pagesetup, sheetprotection, sheetview:freeze, tables, 3 sheets. **NO** comment/chart/image/pivot/tabcolor kinds. annotations.comments=0 |
| 3 | MCP inspect | JSON-RPC `inspect_document detail=full` | same summarized IR view; element_ids exposed |
| 4 | CSV export | `BIN inspect xl-fixture.xlsx --output-format csv` | values incl. rich flattened `RED-BOLD italic PLAIN-TAIL`, bool `true`, datetime serial `46369.4375`, error `#DIV/0!`; formula cells empty (no cache) |
| 5 | cell+formula edit | apply `set_cell_value A1` + `write_formula C1/C2` | PASS: X2, `=SUM(B1:B9)`, `=A1&"!"` read back |
| 6 | style edit | apply `set_cell_style A1 bold/color/fill/nf/border` | PASS (openpyxl reads bold/color/fill/0.00%) |
| 7 | dims edit | apply `set_row_col_dim col_index=2/row_index=2` | wrote `<col min="3">` + row r=3 → **0-based** (not a bug, undocumented trap) |
| 8 | freeze wire name | apply `set_freeze_panes` | honest CLI refusal: unknown variant, full valid list printed; corrected `set_freeze_pane` → pane B2 PASS |
| 9 | CF+DV edit | apply `set_conditional_format cellIs` + `set_data_validation list` | PASS: cf B1:B3, dv list |
| 10 | defined name | apply `set_defined_name MyName` | PASS |
| 11 | comment | apply `set_cell_comment A9` | PASS: openpyxl reads text+author |
| 12 | merge+sheet | apply `merge_cells A1:B2` + `add_sheet S2` | PASS |
| 13 | row shift | apply `insert_rows at=1 count=1` | PASS: formula `=SUM(B2:B4)` shifted, values moved |
| 14 | sort | apply `sort_range desc` | PASS: [15,10,5] |
| 15 | prot/page/hlink | apply sheet_protect+page_setup+hyperlink | PASS |
| 16 | table | apply `add_table T1` | PASS |
| 17 | **rich write** | apply `set_cell_rich A1` | **FAIL**: `<c r="A1" t="inlineStr"><is><t>x</t></is><is><r>...RICHWRITE...</r></is></c>` — two `<is>` (schema-invalid); openpyxl reads old 'x' |
| 18 | **rich write empty cell** | apply `set_cell_rich A5` (no such cell) | accepted=true, diags=[] — **silent no-op**, row not created |
| 19 | **wb protection pw** | apply `set_workbook_protection password=pw` | `<workbookProtection lockStructure="1" password="pw"/>`; **openpyxl load CRASH** (TypeError: unexpected kwarg 'password'); no-password variant loads fine |
| 20 | validate defective outputs | `BIN validate xl-wb_protection... / xl-cell_rich...` | ok=true, 0 problems — validate is OPC-scope only, passes both defective files |
| 21 | **shared-string corrupt** | hand-built t="s" workbook → apply `set_cell_value A1` | accepted=true; XML `<c r="A1" t="s"><v>CORRUPTED?</v></c>`; **openpyxl refuses to load** (ValueError wrapped "could not read worksheets") |
| 22 | error battery | 8 invalid ops | honest accepted=false + no write: single-cell merge, overlapping merge, delete-only-sheet, write_formula bad ref, unmerge no-match. **Silent accept**: set_cell_value Z99 (no-op), sort ZZ1:AA3 inverted (no-op, data intact), unknown sheet on 1-sheet wb (fallback + OOX-W-032 warning **dropped from CLI JSON**: diagnostics=[], W-032 nowhere in response) |
| 23 | csv create | `BIN create --source xl-data.csv --source-type csv --format xlsx` | store blob; openpyxl: typed int/float, bold header |
| 24 | md-table create | `--source-type markdown-table` | PASS: ('Paris', 2148) typed |
| 25 | spreadsheet source TSV | `--source-type spreadsheet` on .tsv | honest ENG-E-003 "invalid spreadsheet IR JSON" |
| 26 | **edit --kind comment** | `BIN edit --kind comment <file> --element-id A1 --new-text ...` | rc=1 "Error: unsupported format for comment write-back: xlsx" — honest refusal (docx-audit analogue: sugar route dead for xlsx, but loudly) |
| 27 | cached read | inspect formulas-cached-xlsx-001 | 4 formula + 9 cached nodes |
| 28 | **shared-string rich read** | hand-built `<si><r><rPr><b/>...` → inspect csv | stichos: `BOLDRUN plain` flattened; openpyxl rich_text=True: CellRichText — per-run formatting lost |
| 29 | **af criteria** | openpyxl fixture w/ filterColumn(['keep']) → apply `set_auto_filter` same range | `<autoFilter ref="A1:A3"/>` — **criteria destroyed**; op cannot express criteria |
| 30 | styles block | `BIN inspect --styles` on xlsx | no styles key for xlsx (docx-only block); style_name/nf live in IR only |
| 31 | chart/image surfaces | inspect fixture --media | zero chart/image/drawing/pivot kinds; image_count=0 |
| 32 | copy_sheet rels refusal | apply copy_sheet on comment-carrying sheet | accepted=false, OOX-E-047 — matches docs |
| 33 | **style overwrite** | fixture Courier New/20/green/0.00% → apply `set_cell_style bold` | name/size/color/numfmt **all reset to defaults**; only bold applied |
| 34 | **chart preservation** | apply set_cell_value on chart+image fixture | chart1.xml/drawing1.xml/media/image1.png **byte-identical**; openpyxl still sees chart+image (openpyxl's own re-save would drop them) |
| 35 | xml_patch workarounds | append_child `<tabColor rgb>` to //sheetPr; set_attr zoomScale/showGridLines on //sheetView | both accepted; openpyxl reads tabColor FFE2483A, zoom 85, gridlines False |

---

## 3. Substantiation check (repo honesty)

| Claim | Source | Verified? |
|-------|--------|-----------|
| 19 XLSX capability rows | CAP:84-107 = support-matrix.md:75-93 | ✓ identical; matrix generated-from-constant claim holds |
| Every row guard-backed both directions | GUARD:180-198 (19 write probes), 226-237 (12 read probes = exactly the 12 ReadWrite rows) | ✓ 19/19 write, 12/12 read |
| "14 xlsx W4 oracles" | PYO: 14 `test_xlsx_*` fns (268-664) + W8 xml_patch/script xlsx | ✓ |
| OP_ROUTES coverage net | SWEEP:6347+ (17 W4 xlsx ops + CF/DV + xml_patch; reverse check; variant-existence pin) | ✓ real; **but see hole below** |
| §10 "xlsx comment READ missing" | plan:687-690 | ✓ accurate (inspect comments=0; no commentsN.xml parse) |
| §10 "copy_sheet refuses internal rels OOX-E-047" | plan:692-693 | ✓ accurate (probe 32) |
| §10 "workbookProtection password raw attr only; openpyxl cannot read it back" | plan:706-707 | **UNDERSTATED** — openpyxl cannot LOAD the file at all (probe 19). PYO:513-526 documents the rejection but asserts raw XML only, never loadability |
| Track F5 🟡 "named-range production wiring open" | remaining-work.md:155-158; evaluator.rs:47-49 (`get_named_range` default None), 101-105 | ✓ accurate |
| Track F7 🟡 structured refs parse-only | remaining-work.md:159-161 | ✓ accurate (parser handles, resolution absent) |
| "cell_styles/number_formats Write" legend "byte-different, valid output" | CAP:50 | ✓ technically true (guards check byte-visibility) but **silent about destructive reset** of unlisted style props (probe 33) — honest per legend, misleading per user expectation |
| AGENTS.md "W4: 15 xlsx ops" | plan §10 | ✓ 15 + CF/DV extensions |
| set_cell_rich coverage | SWEEP:4603 sweep + 2057 unit test | **WEAK**: sweep = byte-substring `check_string_payload` (3788-3813) — passes on schema-invalid double-`<is>`; unit test uses `ElementId::default()` (matches no cell → vacuous Ok); op absent from OP_ROUTES **and** LEGACY_WIRES (forward net never required an acceptance source for it); absent from pyoracle + capability_guard; no capability row |

---

## 4. Ranked GAP/PARTIAL list

| Rank | Severity | Finding | Suggested fix (one line) |
|------|----------|---------|--------------------------|
| G1 | **BLOCKER** | `set_cell_value` on `t="s"` (shared-string) cells replaces the `<v>` index-span with literal text, keeping `t="s"` → openpyxl refuses to load the workbook (probe 21). Excel/SHEETS/LibreOffice all emit shared strings; corpus has 0 such files so no sweep exercises it. | In `route_set_cell_value` (XW:800), detect `t="s"`: append a new `<si>` to sharedStrings (bump count/uniqueCount) and repoint `<v>`, or convert the cell to `inlineStr`; refuse otherwise. Add a sharedStrings corpus fixture + sweep. |
| G2 | **MAJOR** | `set_cell_rich` appends a second `<is>` to cells that already have content (InsertNode child-push, span_mut.rs:1065) → schema-invalid; openpyxl reads the old value; acceptance net passes vacuously (probe 17, §3). | Replace the cell's existing `<is>`/`<v>`/`<f>` content span instead of appending; add an openpyxl `rich_text=True` read-back pyoracle; add `set_cell_rich` to OP_ROUTES + a capability row. |
| G3 | **MAJOR** | `set_workbook_protection password=` writes a non-spec attribute; openpyxl 3.1.5 hard-crash on load (whole workbook unreadable); §10 understates ("cannot read it back") (probe 19). | Write the spec `workbookPassword` (legacy hash) or refuse passwords until hashing lands; extend PYO:513 to assert `load_workbook(out)` succeeds. |
| G4 | **MAJOR** | `set_cell_style` destructively resets unlisted style props (font name/size/color, number_format, alignment → defaults) and exposes only 5 settable props (no underline/strike/font-name/size/alignment/wrap/locked) (probe 33). | Clone-and-patch the cell's existing xf (inherit unspecified attrs from current font/fill/border/numFmt) and extend the op field set toward openpyxl's StyleArray. |
| G5 | MAJOR | Charts/images/pivots: no read surface, no capability row (pptx at least has `charts: Read`), no create/write ops. Mitigation: parts preserved byte-identical through edits (probe 34) — exceeds openpyxl's re-save. | Surface opaque chart/image/pivot nodes in the reader (mirror pptx `charts: Read` row) so `inspect` reports presence; defer write ops. |
| G6 | MAJOR | Cell comments not read (xl/commentsN.xml ignored) — known open item, honestly Write-only row (probe 2). | Parse comments part into IR (write side already exists from W4); flip row to ReadWrite. |
| G7 | MINOR | Rich-text READ: shared-string runs flattened (Excel's common encoding); only inline-string runs survive (probe 28). | Parse `<r><rPr>` runs in `read_shared_strings` (XLSX:216) into per-cell CellRun list. |
| G8 | MINOR | Sheet visibility state (hidden/veryHidden) not read (XLSX:793-827 drops `state`) and no write op (xml_patch workaround works). | Parse `<sheet state>` into Sheet IR; add set_sheet_state op or document xml_patch route. |
| G9 | MINOR | tabColor not read; writable only via xml_patch (probe 35). | Parse `<tabColor>` child of sheetPr into Sheet IR. |
| G10 | MINOR | `set_auto_filter` destroys existing filterColumn criteria and cannot express criteria (read side parses them, IR:1247) (probe 29). | Preserve existing filterColumn when only `range` given; add criteria fields to the op. |
| G11 | MINOR | Page-setup write covers orientation/paper/margins only (no scale/fitToPage/print area/print titles/H&F); read is full (PATCH:340-349). | Extend SetPageSetup fields to mirror the PageSetup IR. |
| G12 | MINOR | Writer warnings dropped on success path: OOX-W-032 (single-sheet fallback to a *different* sheet than requested) never reaches CLI JSON — `diagnostics: []` (probe 22; EXEC:604-607 comment admits "the commit's own diagnostics are not carried over"). | Carry commit-result diagnostics into ExecuteResult on the success path (executor.rs:595). |
| G13 | MINOR | Silent no-ops: `set_cell_value`/`set_cell_rich` on nonexistent cells → accepted=true, zero diagnostics (XW:820, 960; probe 18/22) — the docx-audit "swallowed op error" analogue. | Emit an Error diagnostic when the target cell ref matches no `<c>` (INV-2 parity with xml_patch's OOX-E-076). |
| G14 | MINOR | Inverted sort range (ZZ1:AA3) silently accepted though docs promise OOX-E-056 (PATCH:615-618; probe 22). | Validate range endpoint order in the sort handler; emit OOX-E-056. |
| G15 | MINOR | `set_row_col_dim` 0-based indices, inconsistent with 1-based InsertRows/DeleteRows (PATCH:262-270 vs 516); no outlineLevel/collapsed write (grouping). | Document the basis in the op docstring (or align to 1-based) and add outline_level fields. |
| G16 | MINOR | Per-cell protection (locked/unlock) not settable; sheet-protection password written plaintext into the legacy hash attr (Excel will misinterpret) (PATCH:333-339, XW:1660-1666). | Add locked field to set_cell_style xf writing; hash sheet passwords per legacy algorithm or refuse. |
| G17 | MINOR | Cell data types not distinguished in IR (no data_type; datetime stays serial; bool raw string) (R9). | Add a type tag from the `t` attribute to SheetCell. |
| G18 | MINOR | External links, workbook properties (creator/title), named-style create: no read/write surface (R33/R34/C24). | Low priority: parse docProps/core.xml + externalLink presence; named-style op if demand. |
| G19 | MINOR | `edit --kind comment` sugar refuses xlsx (honest, rc=1) while `apply set_cell_comment` works — asymmetric UX (probe 26). | Route the sugar to set_cell_comment for xlsx or document the split. |
| G20 | INFO | `stichos validate` passes schema-invalid outputs (double-`<is>`, bad workbookProtection) — OPC-scope only (probe 20). | Optional: add a worksheet-schema well-formedness check (single `<is>`, attr whitelist) to validate. |

> **Reader flag (2026-12-27):** the G12 row's citation "EXEC:604-607 comment
> admits 'the commit's own diagnostics are not carried over'" is **stale** —
> the A1 diagnostic-carry now exists at `executor.rs:475/617/759`; the
> warning-drop mechanism is now locatable at the structural-op `local_diags`
> (`xlsx_writer.rs:870-905`) and `finish_structural`
> (`xlsx_writer.rs:7092-7103`, propagates Errors only). The behavior itself
> (OOX-W-032 never reaches the CLI JSON) still holds — grounded record:
> `05-reverify-xlsx-2026-12-27.md` §4 item 4.

### N/A / exceeds (not gaps)

- read_only streaming (R2): architectural N/A.
- VBA editing (E10): openpyxl cannot edit VBA either; stichos preserves via zero-patch + C10 refusal.
- Formula evaluation (E11), revisions/journal/diff/revert (E12), sort (E2), ref-shift engine (E1): **exceed openpyxl**.
- Chart/image **preservation** through edits (E8): exceeds openpyxl (which drops them on re-save of foreign files).
- Pivot editing (E9): N/A (openpyxl pivot support is read-only definitions).

---

## 5. Contradictions of repo claims (summary)

1. **§10 workbookProtection password** — "openpyxl cannot read it back" understates: the output is
   **unloadable** by openpyxl (hard crash). The pyoracle test knows about the rejection but never
   asserts loadability, so the suite is green on a file the reference reader cannot open.
2. **SetCellRich docstring / T2 presence** — patch.rs:167-171 advertises "Set a spreadsheet cell's
   rich text runs (T2 — CellRichText)" and the route exists with a sweep, but the route produces
   schema-invalid output on every non-empty cell and its acceptance signals (byte-substring sweep,
   default-id unit test) pass vacuously. Track H was declined, yet T2 write surface ships with
   false-confidence tests. (No capability row claims it — the matrix itself is not contradicted.)
3. **ooxml_op_coverage forward net** — "a NEW write op must be added to OP_ROUTES or the forward
   check will never see it": `set_cell_rich` (pre-W4) is in neither OP_ROUTES nor LEGACY_WIRES, so
   the net never required an acceptance source for it — a hole in the very net advertised as
   mechanically proving every route.
4. Everything else checked out: 19/19 matrix rows guarded, 12/12 read probes match ReadWrite rows,
   14 pyoracle xlsx oracles real, F5/F7/§10 comment-read/copy_sheet-refusal claims accurate,
   support-matrix == CAPABILITIES projection.

## 6. Verdict detail

- **Claimed surface**: honest. The guard-enforced matrix, op-coverage net (minus the set_cell_rich
  hole), and pyoracle suite are real and mostly meaningful.
- **openpyxl read parity**: largely achieved (values/formulas/cached/merges/dims/CF/DV/tables/
  defined-names/hyperlinks/protection/page-setup/print-areas/autofilter-criteria/named-styles) with
  gaps: comments, charts/images/pivots, sheet state, tabColor, shared-string rich runs, style detail,
  type fidelity, external links, wb properties.
- **openpyxl creation parity**: achieved for CSV/markdown-table/IR sources + all structural ops
  except charts/images/named-styles; rich-text write broken; style write partial+destructive.
- **openpyxl edit parity**: the W4 shift engine exceeds openpyxl, but the two corruption-class
  defects (G1 shared-string set_cell_value, G2 set_cell_rich) plus G3/G4 mean "surgical edit"
  guarantees do not hold on the most common real-world encoding (Excel-authored files).