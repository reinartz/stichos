# stichos vs openpyxl 3.1.5 — independent RE-VERIFICATION audit (XLSX)

Date: 2026-12-27 (probes run 2026-12-27).
Auditor: independent verification session (verification ONLY — no code changes, nothing committed).
Repo state: working tree with uncommitted Wave A–D + tranche T1–T11 work (repo convention: agents
never commit). HEAD baseline `27ff953` per the audit trail.
Binary audited: `/localdata/workspace/stichos/target/debug/stichos` — verified current: `cargo build`
is a no-op ("Finished dev in 0.27s"). All probes used THIS binary.
Reference library: openpyxl **3.1.5**, installed for python3 (python 3.15.3,
`/usr/lib/python3.15/site-packages/openpyxl`; version asserted at runtime).
python-docx / python-pptx are installed but out of scope (other auditors cover them).
Probe artifacts: `/tmp/opencode/reverify/xlsx/` (fixtures, probe JSON outputs, this audit's
introspection dump `pyopenpyxl_api_2026.txt`, fixture builder `build_fixtures.py`).

Read first: `AGENTS.md`; `docs/alignment-audits/02-openpyxl.md` (the 2026-12-13 original XLSX
audit — 62 rows, G1–G20 + probe log 1–35); `docs/alignment-audit-2026-12-13.md` §8 (Wave A:
A2/A5/A6/A10/A11), §9 (B3 xlsx read surface), §10 (C6/C8), §12 (T7 autofilter criteria WRITE +
the two B3 decisions), §14 (T1–T11, §14.4 not-executed, §14.5 out-of-scope); `docs/support-matrix.md`
(the 22 XLSX capability rows).

---

## 0. Method

1. Introspected the installed openpyxl 3.1.5 API at runtime (`dir()` over Workbook / Worksheet /
   Cell / CellRichText / styles / filters / protection / pivot / packaging modules + signatures;
   dump: `/tmp/opencode/reverify/xlsx/pyopenpyxl_api_2026.txt`) and compared it to the original
   audit's §1 inventory.
2. Re-tested every BLOCKER/MAJOR finding of the original audit with live probes: fixtures built
   with openpyxl 3.1.5 **plus one hand-built Excel-native shared-strings workbook** (raw
   `t="s"` XML + `xl/sharedStrings.xml` — the corpus had zero such files at the time of the
   original audit), run through the fresh binary (inspect / apply / edit / create / script /
   validate / serve), read back with openpyxl (default AND `rich_text=True` loads).
3. Spot-verified the Wave B B3 read-surface claims, the C6/T7 autofilter-criteria items, the
   §12.2 recorded decisions, and the §14.5 xlsx-flagged item; scanned for new parity gaps
   against the 3.1.5 API surface and the op-wire surface (89 op variants, obtained from the
   honest unknown-op refusal, §5 #3).
4. New-finding sweep targeted at the class the DOCX re-verification (04) found: unknown
   payload fields silently swallowed by serde; JSON-mode refusal exit codes; refused-preview
   byte_diffs size.
5. Gate spot-checks: `cargo test -p adapters-ooxml --test capability_guard`,
   `cargo test -p adapters-ooxml --test xlsx_write_correctness`,
   `STICHOS_BIN=… python3 -m pytest harness/pyoracle -k xlsx -q`, `tools/parity_formula.sh --ci`.
   Full workspace suite NOT re-run (the lead already measured 2 986 / 0 / 2 on 2026-12-21).

---

## 1. openpyxl 3.1.5 surface today vs the original audit's inventory

Same library version as the 2026-12-13 audit, so the §1 inventory **still matches**. Verified
highlights (full dump: `pyopenpyxl_api_2026.txt`):

- `load_workbook(filename, read_only=False, keep_vba=False, data_only=False, keep_links=True,
  rich_text=False)` — signature unchanged.
- `Worksheet`: all the audit-listed members present (`merge_cells/unmerge_cells`, `add_table`,
  `add_data_validation`, `add_chart`, `add_image`, `add_pivot`, `set_printer_settings`,
  `freeze_panes`, `column_groups`, `print_area/print_title_rows/cols`, `sheet_view`,
  `SHEETSTATE_*`, `BREAK_*`, `PAPERSIZE_*`, …). `Workbook`: `add_named_style`,
  `create_named_range`, `create_chartsheet`, `copy_worksheet`, `move_sheet`, `named_styles`,
  `security` (WorkbookProtection). `Cell`/`CellRichText`/`TextBlock`/`InlineFont` unchanged.
- Filters module: `AutoFilter` / `FilterColumn` (with `filters`, `customFilters`, `top10`,
  `dynamicFilter`, `iconFilter`, `colorFilter`), `Filters` (`filter`, `dateGroupItem`, `blank`),
  `CustomFilters`, `Top10`, `SortState`, `DateGroupItem` — the multi-kind criterion model the
  original audit's R19/C12 rows were measured against is unchanged.
- Styles: `Font`/`PatternFill`/`Border`/`Side`/`Alignment`/`Protection`/`NamedStyle` unchanged.
  `WorkbookProtection` with `hash_password` (the SHA-512+salt+spinCount hashing stichos
  deliberately refuses to implement — A6 deferral §8.5).

**What the original audit's inventory did not enumerate** (all present in 3.1.5; candidates for
the §5 new-gap scan): `openpyxl.worksheet.cell_watch` (CellWatch), `openpyxl.worksheet.controls`
(form controls), `openpyxl.worksheet.custom` (CustomProperties), `openpyxl.worksheet.scenario`,
`openpyxl.worksheet.ole` (OleObjects), `openpyxl.worksheet.formula` (**ArrayFormula /
DataTableFormula**), `openpyxl.workbook.web` (WebPublishing), `openpyxl.workbook.views`
(BookView / CustomWorkbookView), `openpyxl.workbook.smart_tags`, `openpyxl.workbook.
external_reference`, `openpyxl.pivot.cache` (CacheDefinition read), `openpyxl.packaging.custom`
(CustomXml), `openpyxl.chartsheet`. None of these is claimed by any stichos capability row, so
there is no honesty issue — but the original inventory's "what openpyxl CAN" list should not be
read as exhaustive (same caveat as the DOCX re-verification recorded).

---

## 2. Fixed-defect confirmations (original findings re-tested with live probes)

Every finding below is re-verified against the fresh binary; evidence is the probe
command + read-back (artifacts in `/tmp/opencode/reverify/xlsx/`).

### 2.1 Original BLOCKER G1 (V1) — `set_cell_value` on shared-string cells → **FIXED**

| Probe | Result |
|---|---|
| Hand-built `ss_probe.xlsx` (raw `t="s"` cells + `xl/sharedStrings.xml`; A1 and A2 BOTH point at `<si>` 0 to discriminate lazy in-place si edits) → `apply set_cell_value A1 "REWRITTEN-SS"` | `accepted=true`, `changed_parts=[xl/worksheets/sheet1.xml, xl/sharedStrings.xml]` (honest). Raw XML: A1 becomes `<c r="A1" t="s"><v>2</v></c>`, A2 untouched at `<v>0</v>`, SST gains `<si><t>REWRITTEN-SS</t></si>` with `uniqueCount` 2→3. **openpyxl loads the output and reads A1=`REWRITTEN-SS`, A2=`Alpha` (the shared entry intact), B1=`Bravo`.** |

The A2 fix mechanics are textbook: append-new-`<si>` + repoint + `uniqueCount` bump, exactly as
recorded in audit §8.2 A2. The 2026-12-13 "output refuses to load in openpyxl" class is dead.

**Cell-type matrix (A2 follow-ups) — all verified:**
- numeric `42` → string value: cell converts to `t="inlineStr"><is><t>…` (raw verified); loads, reads the new value.
- bool `D1` / error `E1` → string value: same conversion; loads.
- string cell `B1` ← numeric `42`: new `<si>` appended, `<v>` repointed; openpyxl reads `42`.
- formula cell `A3` → `accepted=false`, **`OOX-E-084`** ("holds a formula — refusing"), no sidecar.
- nonexistent cell `Z99` → `accepted=false`, **`OOX-E-081`** ("refusing a silent no-op") — the
  original G13 silent-accept defect is fixed on this route too.
- shared-string cell whose `<si>` carries rich runs (`ss_rich.xlsx`, A1→si2 = `<r><rPr><b/></rPr>
  <t>BOLDPART</t></r><r><t> plainpart</t></r>`): `set_cell_value` appends a new plain `<si>` and
  repoints → openpyxl reads exactly the new value (`WHOLE-NEW`), the rich SST entry left orphaned
  (harmless, as the docstring records). **One residual on the inline rich path — see §5 N1.**

### 2.2 Original MAJOR G2 (V5) — `set_cell_rich` double `<is>` → **FIXED**

- Non-empty plain cell `C1` and existing rich cell `A1` (`rich_probe.xlsx`, openpyxl-authored
  `CellRichText`): both produce ONE `<is>` with one `<r>` per run
  (`<c r="C1" t="inlineStr"><is><r><rPr><b/></rPr><t>NEWRICH</t></r><r><rPr><color rgb="0093A0B8"/></rPr><t xml:space="preserve"> and-italic-tail</t></r></is></c>`).
  **openpyxl `rich_text=True` reads the NEW value** (`CellRichText([TextBlock NEWRICH b=True,
  TextBlock ' and-italic-tail' color=0093A0B8])`). The 2026-12-13 "openpyxl reads the OLD value"
  is gone.
- Empty cell `Z9` → honest refusal **`OOX-E-081`** (empty-cell content creation out of scope, as
  the op docstring records).
- Formula-cell refusal `OOX-E-086` — covered by pyoracle `test_xlsx_set_cell_rich_formula_refused`
  (green in the `-k xlsx` run below); not re-probed live separately.
- The op is in `OP_ROUTES` and has a capability row (`rich_text` ReadWrite in support-matrix) —
  the original §3 "set_cell_rich coverage WEAK" hole is closed (audit §9.5 B5 confirms; the
  matrix row + guard were checked this session via `capability_guard` green).

### 2.3 Original MAJOR G3 (V6) — workbook protection password → **FIXED**

- `set_workbook_protection{password:"pw"}` → `accepted=false`, **`OOX-E-087`** ("password
  supplied but workbook password hashing is not implemented — refusing to write"), no sidecar.
  The non-spec `password=` attribute is never emitted; openpyxl can no longer be crashed by our
  output via this route.
- Flags-only `set_workbook_protection{protect_structure:true, protect_windows:true}` →
  `<workbookProtection lockStructure="1" lockWindows="1"/>`; **openpyxl loads the workbook and
  reads `wb.security.lockStructure == True`, `lockWindows == True`**.
- (A6 deferral "no password hashing — refused instead" stands as recorded, §8.5.)

### 2.4 Original MAJOR G4 (V7) — `set_cell_style` destructive reset → **FIXED (A10)**

`style_probe.xlsx` A1 = Courier New / 20 / FF008000 / 0.00% / center →
`apply set_cell_style{cell_ref:"A1","bold":true}` → openpyxl read-back:
**font.name `Courier New`, size `20.0`, color `FF008000`, number_format `0.00%`,
alignment `center` all survive; bold `True` added; B1 untouched** (Calibri 11).
The 2026-12-13 "name/size/color/numfmt all reset" class is dead. (Remaining coverage limit —
no underline/strike/font-name/size/alignment/locked op fields — stays as recorded, §8.5 A10.)

### 2.5 V15 / A11 — dual addressing → **VERIFIED**

- `inspect --ids` emits `cell:0,0 → id-e8d0f5625cd9` etc.; `set_cell_value{cell:"id-e8d0f5625cd9"}`
  → `accepted=true`, openpyxl reads the new value in A1, B1 untouched; `cell:0,1`'s id → B1.
  Native refs (`"A1"`) keep working throughout every probe above.
- Unknown id `id-deadbeef1234` → `accepted=false`, **`OOX-E-081`**, no sidecar written.

### 2.6 C6 / T7 — autofilter criteria WRITE + preservation + refusals → **VERIFIED**

- Criteria WRITE (T7, §12.1): `set_auto_filter{sheet_name:"Criteria", range:"A1:C4",
  filter_columns:[{col_id:0, values:["keep","drop"]},{col_id:2, values:["1"]}]}` → openpyxl
  reads `filterColumn colId 0 filters ['keep','drop']` and `colId 2 filters ['1']` — the
  `add_filter_column` layout, exactly as the audit record describes.
- Preservation (C6/G10): re-setting the range only (`A1:C4`→`A1:B4`, `filter_columns` absent)
  KEEPS both criteria sets (openpyxl read-back confirms both survive the repoint).
- Refusals (OOX-E-099) — all three honest, none mutated: duplicate `col_id`; empty `values`;
  `col_id` outside the range span.
- **§14.5 item CONFIRMED still open**: `customFilters` / `top10` are not writable (no op field
  expresses them; a probe supplying `top10`/`custom_filters` keys on the spec silently wrote
  plain `<filters>` instead — see §5 N2) and remain unparsed on the read side
  (`xlsx.rs:1347` comment; writer grep: only the CF `top10` cf_type exists,
  `xlsx_writer.rs:66/1702` — a different feature).

### 2.7 C6 — dims outline/index-basis + sort refusal → **VERIFIED**

- `set_row_col_dim{col_index:1, index_basis:"one", width:25, hidden:true, outline_level:2,
  collapsed:true}` → `<col min="1" max="1" collapsed="1" hidden="1" outlineLevel="2" …
  width="25.00">`; openpyxl reads col A width 25.0 / hidden True / outline 2 / collapsed True.
- Default 0-basis re-verified: `col_index:2` → `<col min="3" max="3">` (column C) — the
  documented 0-based default (the original probe-7 trap) is unchanged and now documented in the
  op docstring + CLI help.
- Refusals: `outline_level:8` / `index_basis:"two"` / no target → **`OOX-E-097`** each.
- Inverted sort: `sort_range{range:"B1:A2"}` and `range:"A2:A1"` → **`OOX-E-056`** both
  (original G14 fixed).

### 2.8 B3 read surface → **VERIFIED (all five sub-claims)**

`inspect fixture.xlsx --detail=full --export fixture_full.json` (fixture built with openpyxl:
2 comments, hidden + veryHidden sheets, tabColor, SST rich runs + inline rich runs, typed
values, formula, merge, hyperlink, dims with outline, freeze, CF×5, DV, defined names, print
area/titles, page setup, sheet protection, chart+image fixture separate):

- **comments**: `surface.xlsx.sheets[].comments[]` = `{author:"Ada", cell_ref:"A7",
  text:"Probe comment body"}` + Bob/B7 — **author + text + ref all emitted** (2026-12-13 R24 GAP
  closed); `annotations.comments=2`; `comment:A7`/`comment:B7` feature kinds present.
- **sheet state + tabColor**: `state:"visible"/"hidden"/"veryHidden"` per sheet;
  `tab_color:"FFE2483A"` (raw 8-char ARGB per the recorded §12.2 split).
- **rich runs from shared strings**: SST-run cell surfaces `rich:[{bold:true, text:"BOLDPART"},
  {text:" plainpart"}]` + flat `value:"BOLDPART plainpart"`; the inline rich cell surfaces
  per-run `bold/color/size_pt` (`color` 6-char — alpha stripped per the recorded convention).
- **per-cell styles**: full `style` block — font (name/size_pt/bold/italic/underline/color),
  fill (fg/bg 6-char + pattern_type), border (top/bottom style + color), alignment
  (horizontal/vertical/wrap_text), number_format incl. the built-in numFmtId fallback
  (`yyyy-mm-dd h:mm:ss` on a date cell). R12 is closed.
- **core properties**: `surface.xlsx.core_properties` = creator/title/created/modified (from a
  workbook whose properties openpyxl wrote). The `--styles` flag honestly carries nothing for
  xlsx (help text says so; verified empty).

Pagination block present (`elements_emitted/elements_total/truncated`); `--export` wrote the
uncapped surface JSON; `--output-format csv` grid works (flattened rich, `true`, serial
`46095.4375`, `#DIV/0!` — see §4 #7 for the type-fidelity caveat, unchanged).

### 2.9 E8 — chart/image preservation → **RE-VERIFIED**

`chart_probe.xlsx` (openpyxl BarChart + PNG) → `apply set_cell_value B2` →
`xl/charts/chart1.xml`, `xl/drawings/drawing1.xml`, `xl/drawings/_rels/drawing1.xml.rels`,
`xl/media/image1.png` **all byte-identical** (sha256 compared); openpyxl still sees 1 chart +
1 image after the edit. (openpyxl's own re-save would drop them — stichos still exceeds it.)
Pivot-part preservation was NOT re-probed this session (no pivot fixture; unchanged since the
original audit's read-only verdict).

### 2.10 W2 creation claims → **VERIFIED**

- `create --source csv_data.csv --source-type csv --format xlsx --creator "Audit Creator"
  --title "CSV Created 2026"` → store blob; openpyxl read-back: typed values (row 2 =
  `['Paris', 2148 (int), 1 (int)]`), **bold header**, creator/title honored.
- `--source-type markdown-table` → typed `Paris/2148` grid.
- `--template style_probe.xlsx` → the created workbook carries `xl/theme/theme1.xml`
  **byte-identical to the template's** (sha256-equal) — the W2 template-carry claim holds for
  xlsx theme; the created data cells are fresh (Calibri 11), which is correct semantics.
- Invalid `--source-type spreadsheet` payloads refuse honestly: `ENG-E-003 "invalid spreadsheet
  IR JSON: missing field 'ir_version'"` (garbage JSON) — the C3/ENG-E-003 honesty holds.

### 2.11 W4 shift engine + spot battery → **RE-VERIFIED**

`insert_rows{at:2,count:1}` on the fixture shifted the cached formula `=SUM(A2:A2)` →
`=SUM(A3:A3)` AND shifted the CF range (A2:A5→A3:A6) and DV range (C2:C7→C3:C8) — the full
ref-shift engine (E1) behaves as recorded. Spot battery all applied with openpyxl read-back:
`set_cell_comment` (text+author), `merge_cells`/`unmerge_cells`, `set_cell_hyperlink`,
`set_defined_name` (wb-scoped), `set_page_setup` (orientation/paperSize/margins),
`set_freeze_pane` (B2), `set_sheet_protection` (sheet=True). `copy_sheet` on a sheet with
comment+VML internal rels → honest **`OOX-E-047`** and the WHOLE BATCH refused with
`changed_parts:[]` (atomicity).

### 2.12 core properties edit (T3-era `set_core_props` on xlsx) → **VERIFIED**

`set_core_props{title, creator, keywords, subject, last_modified_by}` → `changed_parts=
[docProps/core.xml]`; openpyxl reads all five back; the cell data untouched. A payload with
NO known fields refuses honestly (**`OOX-E-090`** "op carries no property fields — nothing to
set") — but see §5 N2 for the mixed-fields swallow.

### 2.13 script / MCP / validate surfaces → **VERIFIED**

- `script s1.rhai --doc merge_probe.xlsx` (`doc.xml_patch("xl/worksheets/sheet1.xml",
  "//sheetView", "set_attr", #{…})` + `doc.commit()`) → sidecar with `zoomScale="90"` written.
  Wrong argument order → honest **`RHI-E-002`**, no sidecar.
- MCP `serve --transport http`: **27 tools** (matches the AGENTS.md claim). `edit_cell` with
  `dry_run:false` persisted `MCP-CELL-EDIT` into B1 (openpyxl read-back; sidecar written).
  Default is a dry-run preview (see §5 N4).
- `validate` → `ok:true` on every edited output this session (benign `OOX-W-027`
  fallback-content-type warnings on the chart/comment outputs — warnings only).

---

## 3. Feature-row re-verification (62 rows, deltas vs 2026-12-13)

Tally at the original audit: COVERED 33 · PARTIAL 14 · GAP 12 · N/A 5 · EXCEEDS 3.
Deltas this session (rows re-judged only where this session has evidence; unre-probed rows keep
their 2026-12-13 verdicts):

| Row | 2026-12-13 | Today | Why |
|---|---|---|---|
| R5 sheet state | GAP | **COVERED** | `state` per sheet in surface (§2.8) |
| R6 tabColor | GAP | **COVERED** | `tab_color` 8-char ARGB in surface |
| R9 typed values | PARTIAL | **PARTIAL (unchanged)** | still no data_type field; datetime serial `46095.4375`; bool `true` as string (§4 #7) |
| R11 rich text read | PARTIAL | **COVERED** | SST + inline runs both surface per-run props (§2.8) |
| R12 cell styles read | PARTIAL | **COVERED** | full font/fill/border/alignment/number_format block (§2.8) |
| R24 comments read | GAP | **COVERED** | author + text + ref (§2.8) |
| R26/R27 charts/images read | GAP | **GAP (unchanged)** | zero chart/image kinds; `image_count:0` (§4 #3) |
| R30 workbook protection read | GAP | **GAP (unchanged)** | 0 mentions in the full surface (§4 #9) |
| R33 external links | GAP | **GAP (unchanged)** | 0 `externalLink` refs in `xlsx.rs` |
| R34 wb properties read | GAP | **COVERED** | `surface.xlsx.core_properties` + `set_core_props` (§2.12) |
| C5 cell value write | PARTIAL (blocker) | **COVERED** (one new inline-rich residual, §5 N1) | §2.1 |
| C6 rich-text write | GAP (broken) | **COVERED** | §2.2 |
| C7 style objects | PARTIAL | **COVERED (field-set caveat)** | merge semantics fixed; settable fields still 7 (§2.4) |
| C10 dims write | PARTIAL | **COVERED** | outlineLevel + collapsed + index_basis (§2.7) |
| C12 autofilter write | PARTIAL | **COVERED (customFilters/top10 caveat)** | criteria write + preservation (§2.6) |
| C19/C20 protection | PARTIAL | **PARTIAL (unchanged)** | workbook-pw now refuses honestly; sheet-pw still plaintext legacy attr (§4 #6) |
| C21 page setup write | PARTIAL | **PARTIAL (unchanged)** | orientation/paper/margins only (§4 #5) |
| C22/C23/C24 images/charts/named-style create | GAP | **GAP (unchanged)** | no ops (matrix honest) |
| E6/E7 cell value edit | COVERED / GAP (blocker) | **COVERED / COVERED** | §2.1 |

Net row-level movement: 33→**44** COVERED-class, 14→**8** PARTIAL, 12→**6** GAP, N/A 5,
EXCEEDS 3 (E1 ref-shift, E2 sort, E8 preservation, E11 evaluator, E12 journal/diff/revert
all re-confirmed as exceeds — the formula gate `tools/parity_formula.sh --ci` PASSES with
6 fixtures / 29 formulas / 246 formula-module tests, and `XNPV`/`XIRR`/`COUNTIF` are in the
`w4-tranche-001` fixture; F5/F7/F8 remain ✅ as claimed, `parity_formula` exit 0).

---

## 4. Still-open gaps, ranked

Severity: **major** = capability missing/deceptive with real-world impact or an honesty footgun;
**minor** = narrow piece or cosmetic. **No blocker remains.** (The 2026-12-13 BLOCKER G1 and
MAJORS G2/G3/G4 are all fixed — §2.)

1. **MAJOR (NEW, N1) — `set_cell_value` on a rich inlineStr cell replaces only the FIRST run's
   text.** openpyxl writes `CellRichText` cells as `t="inlineStr"` with multiple `<r>` runs
   (raw-verified). `set_cell_value A1 "VIA-ID-A1"` on such a cell →
   `<c r="A1" t="inlineStr"><is><r><rPr><b val="1"/></rPr><t>VIA-ID-A1</t></r><r><rPr><i val="1"/></rPr><t xml:space="preserve"> red…</t></r>…`
   → openpyxl reads **"VIA-ID-A1 red plain"** — the cell's value is NOT the requested value and
   the leftover formatting runs survive. Contrast: rich SST cells and plain inlineStr cells
   whole-replace correctly (§2.1). The route should replace the whole `<is>` content (as
   `set_cell_rich` does) when the cell carries runs. Real-world common: any openpyxl-authored
   or Excel rich-formatted cell.
2. **MAJOR (NEW, honesty, N2) — unknown payload fields are silently swallowed on xlsx op
   routes** (serde default; the same class the DOCX re-verification found). Live-confirmed on:
   `set_cell_style{numfmt}` (accepted=true, bytes changed, number_format NOT applied — the
   correct field is `number_format`); `add_sheet{posn}` (correct field `position`; sheet
   appended last); `sort_range{descendingg}` (sorted ASCENDING); `set_workbook_protection{
   lock_structure/lock_windows}` (correct fields `protect_*`; wrote an EMPTY
   `<workbookProtection/>`); `set_auto_filter` spec extras `{top10, custom_filters}` (wrote
   plain `<filters>`); `set_core_props{author}` alongside `creator` (author silently dropped;
   correct field is `creator`); `set_cell_value{extraneous}` (accepted). No diagnostic ever
   names the ignored key. Partial mitigation verified: a payload with ONLY unknown fields
   refuses (`OOX-E-090` on set_core_props) and missing REQUIRED fields are hard serde errors
   ("missing field `value`"), so the swallow needs a mixed payload to bite. Suggested: emit a
   warning diagnostic (or `deny_unknown_fields`) for unknown keys in PatchOp variant payloads.
3. **MAJOR (carried, G5) — charts/images/pivots have no read surface and no capability row.**
   `inspect` on the chart+image fixture: zero chart/drawing/image kinds, `image_count:0`
   (element_kinds only carries cell/row/col/…). pptx has `charts: Read`; xlsx has none. The
   byte-preservation mitigation is real (§2.9) but a consumer cannot see that a chart exists
   before editing. Recorded by the repo as known (original G5); unchanged.
4. **MINOR (carried, G12) — OOX-W-032 (single-sheet fallback) never reaches the CLI JSON.**
   `merge_cells{sheet_name:"NoSuchSheet"}` on a 1-sheet workbook → `accepted=true`,
   `diagnostics:[]`, and the merge silently applied to Sheet1 (openpyxl confirms
   `merged:['B1:C1']`). Mechanism is now locatable: the writer emits the warning into the
   structural-op `local_diags` (`xlsx_writer.rs:870-905`), and `finish_structural`
   (`xlsx_writer.rs:7092-7103`) propagates only Errors. (The original audit's citation
   "executor.rs:604-607 admits the commit's own diagnostics are not carried over" is stale —
   the A1 carry now exists at `executor.rs:475/617/759` — but the behavior still drops this
   warning before the commit result.)
5. **MINOR (carried, G11) — page-setup write covers orientation/paper_size/margins only** (no
   scale/fitToPage/print-area-as-op/print titles/H&F). Read side is full. Unchanged.
6. **MINOR (carried, G16) — sheet-protection password written plaintext into the legacy
   `password` attr** (`set_sheet_protection{password:"sp"}` → openpyxl reads `'sp'` back; Excel
   will misinterpret it as a hash). Workbook-protection side now refuses honestly (§2.3);
   sheet side unchanged.
7. **MINOR (carried, G17/R9) — no cell data-type field anywhere in the IR/surface**; datetimes
   surface as serials (`46095.4375`), bools as `"true"`, errors as strings. A consumer cannot
   distinguish type without re-parsing number_format. Unchanged since the original R9.
8. **MINOR (carried, §14.5) — `customFilters` / `top10` / `dateGroupItem`-as-criterion not
   writable; `dateGroupItem` read-side only.** Confirmed live + code grep (§2.6). The recorded
   parity target (openpyxl `add_filter_column` multi-select) is met; the multi-kind criterion
   model is not.
9. **MINOR (carried, R30) — workbook-protection state not read back** (`wb.security`
   equivalent absent; 0 mentions in `--detail full`). Write side verified (§2.3).
10. **MINOR (carried, R33) — external links not read** (parts preserved byte-identical;
    `grep -c externalLink xlsx.rs` = 0). Unchanged.
11. **MINOR (carried, C24) — no named-style create op** (`add_named_style` has no stichos
    equivalent; read-side named styles resolve). Unchanged.
12. **MINOR (carried, G19) — `edit --kind comment` sugar refuses xlsx** (honest JSON
    `CLI-E-001 "comment write-back: unsupported format 'xlsx' — only docx and odt have comment
    routes"`) while `apply set_cell_comment` works — asymmetric UX, unchanged (now exits 0 in
    JSON mode — see §5 N3).
13. **MINOR (carried) — autofilter criteria are parsed (IR) but projected onto no shipped read
    surface** (`--detail full` surface: 0 mentions; `element_kinds` carries a bare
    `autofilter:3` count). openpyxl exposes `filterColumn` values; a stichos consumer must use
    the IR/MCP or nothing. (The matrix row's read direction is substantiated by the guard's IR
    round-trip probe — honest, but thin on the CLI surface.)
14. **MINOR (carried, E4) — rename cross-sheet ref rewrite not done** (documented v1 limit;
    not re-probed this session).
15. **INFO (NEW, N6) — entity-verbatim read policy diverges from openpyxl's decoded values.**
    A cell whose stored text is `Blue &amp; Co &lt;tag&gt;` / `caf&#233; &#8212; &#252;`
    (openpyxl itself writes numeric character references for non-ASCII — raw bytes verified)
    surfaces VERBATIM in `inspect`/CSV/export, where openpyxl reads "Blue & Co <tag>" /
    "café — ü". This is the recorded deliberate contract (§12.4 item 5, `&amp;` handling
    flagged for the owner, not changed) — user-visible in every shipped read surface.
16. **INFO (carried, G8-remainder) — sheet STATE has no write op** (read closed by B3; write
    via `xml_patch set_attr state` on `//sheet` only).

---

## 5. NEW findings (not in the original audit)

1. **`set_cell_value` first-run replacement on rich inlineStr cells (§4 #1 / N1).** Evidence:
   `rich_probe.xlsx` A1 → `id_addr2.edited.xlsx` openpyxl default load reads
   `'VIA-ID-A1 red plain'`; raw XML shows only the first `<r><t>` replaced. openpyxl writes
   rich cells exactly this way (`t="inlineStr"` + `<r>` runs), so the path is common.
2. **Unknown payload-field swallow across xlsx ops (§4 #2 / N2)** — sampled routes listed in
   §4 #2, all live-probed with `accepted=true` and no diagnostic naming the ignored key. Also
   confirms the §14.5 "not writable" item cannot even be detected: a payload asking for
   `top10` silently produces a different filter than requested.
3. **`apply` refusal exit-code contract: refusals exit 0 in BOTH modes.** A refused batch
   (`OOX-E-081` etc.) with `--apply -j` → `rc=0, accepted=false`; without `-j` → `rc=0` with a
   human "apply: failed" line. Only serde-level errors (unknown op / missing field / wrong
   type) exit 1. Scripted consumers checking `$?` cannot detect an `apply` refusal. (The
   DOCX audit recorded the same contract gap for the `edit` verb; `apply` adds the
   non-JSON-mode half.) Unknown-op refusal also prints the full 89-variant op list — itself
   the current op inventory (`not_an_op` probe).
4. **MCP `edit_cell` default is a dry-run, and its dry-run preview undercounts.** Default call
   → `accepted:true`, `GP-I-001 "Dry-run: 1 ops would modify 0 parts"`, `output_path:null`,
   nothing persisted. With `dry_run:false` the op really modifies `xl/worksheets/sheet1.xml`
   (0→1 parts). The preview's "0 parts" understates a real 1-part change — a preview-fidelity
   nit on the MCP surface.
5. **`script` JSON echoes `operations_used: 1000000`** (the max-ops limit, not the count) —
   same cosmetic quirk the DOCX audit logged for docx; reproduces on the xlsx path.
6. **Entity-verbatim read policy** (§4 #15) — confirmed live with an openpyxl-authored
   non-ASCII cell; recorded as deliberate by §12.4, flagged here because it is a systematic
   openpyxl-read-parity deviation, not a corner case.
7. **Favorable**: openpyxl 3.1.5 discards one malformed CF rule of my own fixture on read-back
   ("Failed to load a conditional formatting rule … Value must be a sequence" — a fixture
   quirk, not a stichos issue), while stichos parses and surfaces **5** CF kinds including
   that colorScale (`cf:2:colorScale` in element_kinds) — stichos's CF reader is more
   permissive than openpyxl's on that input. Also favorable: `set_core_props` refuses
   all-unknown payloads (`OOX-E-090`) instead of silently accepting them — better than the
   swallow (which still applies to MIXED payloads).

---

## 6. Doc/claim contradictions found (grounded)

1. **`docs/alignment-audit-2026-12-13.md` §4 G12's code citation is stale (behavior still
   open).** The audit cited `executor.rs:604-607` "the commit's own diagnostics are not
   carried over"; A1 replaced that comment with an explicit carry (`executor.rs:475/617/759`
   extend `result.diagnostics`). The W-032 warning is nonetheless still dropped — by
   `finish_structural` (`xlsx_writer.rs:7092-7103`, errors only) before it ever reaches the
   commit result. The GAP is real and open (§4 #4); the mechanism description in the docs
   should move to the writer.
2. **Original-audit R34 "workbook properties not parsed on read" is superseded and would
   mislead if read alone** — B3/T3-era work closed it (`surface.xlsx.core_properties` +
   `set_core_props`, §2.8/§2.12). The current support-matrix row (`core_properties` ReadWrite)
   is the truth; no current doc contradicts it. (Original-audit rows R24/R11/R12/R5/R6 have
   the same superseded status — audit-trail records them; flagged here only for readers of the
   2026-12-13 file.)
3. **Formula-module test count drift (trivial).** `tools/parity_formula.sh --ci` reports
   **246** formula-module tests passing; §10.1's gate table says "245 pass" (C8) and §12.3's
   T7 note adds "+1: the new gp-core criteria round-trip test" — the numbers reconcile (245+1),
   but the §10.1 table was never refreshed. Cosmetic.
4. **support-matrix XLSX rows: all 22 behaved as documented this session** — `cell_comments`
   ReadWrite (§2.8/§2.11), `rich_text` ReadWrite (§2.2/§2.8), `core_properties` ReadWrite
   (§2.12), `workbook_protection` Write with the honest refusal (§2.3), `sort`/`row_col_dims`/
   `row_col_shift` (§2.7/§2.11), `autofilter` ReadWrite incl. criteria write (§2.6),
   `raw_xml` Write (§2.13), `sheets`/`merges`/`formulas`/`tables`/`protection`/
   `page_setup`/`hyperlinks`/`defined_names`/`conditional_formatting`/`data_validation`/
   `freeze_panes`/`number_formats`/`cell_styles` (§2.11/§2.4). No row over-claims what the
   probes exercised; the two "legend-honest but user-misleading" cases from the original §3
   (`cell_styles` destructive reset, `number_formats` byte-different) were re-checked: the
   destructive-reset half is FIXED (§2.4); the byte-different half remains technically true.
5. **AGENTS.md claim spot-checks**: 27 MCP tools ✓ (§2.13), 25 CLI verbs ✓ (`--help` count),
   pyoracle `-k xlsx` green ✓, capability_guard/xlsx_write_correctness green ✓, goldens and
   the full workspace suite NOT re-run here (lead's 2 986 / 0 / 2 stands).

---

## 7. Gate spot-checks (this session, fresh binary)

| Check | Result |
|---|---|
| `cargo build` | no-op ("Finished dev in 0.27s") — binary matches tree |
| `cargo test -p adapters-ooxml --test capability_guard` | **4 passed / 0 failed** (0.45s) |
| `cargo test -p adapters-ooxml --test xlsx_write_correctness` | **57 passed / 0 failed** |
| `STICHOS_BIN=… python3 -m pytest harness/pyoracle -k xlsx -q` | **55 passed / 222 deselected** (1.59s) |
| `bash tools/parity_formula.sh --ci` | **PASS** — 6 fixtures / 29 formulas; 246 formula tests; exit 0 |
| `stichos serve` tools/list | **27 tools** |
| CLI verbs | **25** (from `stichos --help`) |
| Full workspace suite / parity_gate / goldens | NOT run (lead: 2 986 / 0 / 2 + 9/9 + 12/12) |

---

## 8. Verdict

| Dimension | Verdict | Basis |
|---|---|---|
| **Analysis (read)** | **achieved-with-limits** | B3 surface verified end-to-end: values, formulas + cached, SST/inline rich runs, full per-cell styles (font/fill/border/alignment/number_format incl. built-in numFmt fallback), comments (author+text+ref), sheet states, tabColor, dims (width/hidden/outline/collapsed), CF×5 kinds, DV, tables, defined names (global/local/_xlnm), hyperlinks, protection, page setup, core properties; pagination + `--export`; CSV/TSV grids. Limits: no cell data-type field (serial datetimes, string bools), charts/images/pivots/external-links/workbook-protection invisible to the read surface, criteria values IR-only, entity-verbatim policy. |
| **Creation** | **achieved** | csv/markdown-table → xlsx with typed values + bold header; `--creator/--title` honored; template theme carried byte-identical; invalid sources refuse honestly (ENG-E-003). The openpyxl-style "build a workbook from objects" API has no stichos equivalent beyond these sources (charts/images/named-styles create remain no-ops — honestly not claimed by any row). |
| **Editing** | **achieved-with-limits** | The 2026-12-13 BLOCKER (shared-string corruption) and all four corruption/destruction-class MAJORS (rich double-`<is>`, workbook-protection crash, style reset) are fixed and re-verified with openpyxl read-backs; silent no-ops are dead (OOX-E-081); refusals are honest and atomic (batch-level too); criteria write + preservation + refusals work; dual addressing works; the ref-shift engine still exceeds openpyxl; chart/image parts survive byte-identical. Limits: rich-inlineStr `set_cell_value` first-run replacement (N1), unknown-field swallow (N2), W-032 warning drop (G12), sheet-pw plaintext, customFilters/top10 not writable, page-setup write subset, refusal exit-code 0. |

Compared to 2026-12-13 (analysis PARTIAL / creation achieved-with-caveats / editing
**NOT achieved**): the editing verdict moves decisively — the shared-strings blocker is dead,
every acceptance probe from the original audit's G-list now goes green with openpyxl
read-backs, and the remaining limits are the ones the repo records (§14.5) plus this
session's two new honesty findings (N1/N2). **Zero blockers remain on the XLSX surface.**

**Repo honesty:** the 22 capability rows are guard-backed and behaved as documented; the
audit trail's fix records (§8 A2/A5/A6/A10/A11, §9 B3, §10 C6/C8, §12 T7, §14 T1–T11) matched
observed behaviour in every probe this session, with the stale-mechanism nit (§6 #1) and the
superseded-row caveat (§6 #2) recorded above. The new honesty warts (unknown-field swallow,
refusal exit codes, dry-run preview undercount) are in §5.

Nothing committed; probe artifacts live in `/tmp/opencode/reverify/xlsx/`.
