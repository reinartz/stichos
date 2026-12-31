# stichos ↔ python-docx / openpyxl / python-pptx — alignment verification & workplan

**Created:** 2026-12-13. **Question:** did the lib-parity track (W1–W10, version 0.3.0 in-tree)
achieve full functional alignment with **python-docx 1.2.0**, **openpyxl 3.1.5**, and
**python-pptx 1.0.2** for Office document **analysis (read)**, **creation**, and **editing**?

**Method:** (1) lead re-ran the repo's own gates; (2) three sequential subagent audits — one per
library — introspecting the installed packages, mapping every feature to the stichos surface with
file:line evidence, and running 10–25 live probes per format (full reports:
[`docs/alignment-audits/`](alignment-audits/)); (3) the lead **independently re-verified every
blocker-class finding** with its own probes and code reads (commands in §6). ODF/PDF are out of
comparison scope (none of the three libraries covers them).

---

## 1. Verdict

**Alignment is NOT fully achieved.** The guarded write-op surface that W1–W10 claims is largely
real and genuinely works, and the repo's honesty infrastructure is sound — but the audits found
**3 format-specific blockers**, a **systemic silent-accept defect class** that violates the repo's
own INV-2 doctrine, a **cross-cutting read-surface gap** (analysis is structure-only), and ~9
majors. Creation parity fails outright for pptx; editing parity fails for xlsx on Excel's native
string encoding; the comment-add journey is dead on both shipped surfaces for docx.

| Format | Analysis (read) | Creation | Editing | Audit counts |
|---|---|---|---|---|
| python-docx 1.2.0 | **Partial** — structure-only; no text/run props/styles/core props emitted | **Achieved-with-limits** — core props silently dropped | **Achieved-with-defects** — 16 ops work; comment-add dead, split_cell no-op, track_insert invalid | 52 features: 19 covered · 8 partial · 13 gap · 6 beyond · 6 n/a |
| openpyxl 3.1.5 | **Partial** — values/formulas/merges/dims covered; comments, rich runs, full cell styles missing | **Achieved** — csv/md-table→xlsx loadable, typed | **NOT achieved** — `set_cell_value` corrupts shared-string workbooks (Excel-native encoding) | 62 rows: 33 covered · 14 partial · 12 gap · 5 n/a · 3 exceeds |
| python-pptx 1.0.2 | **Partial** — structure/notes/theme-presence; run fonts, placeholder idx, layout mapping, table grid, chart data missing | **NOT achieved** — created packages unloadable by python-pptx AND by stichos's own `validate` | **Achieved-with-known-limits** — 15/15 valid ops round-trip clean; 7/7 invalid ops honestly refused | 16 ranked gaps: 1 blocker · 5 major · 10 minor |

### What verified TRUE (do not over-correct)

- `bash tools/parity_gate.sh` → **9/9 PASS**; `cargo test --workspace --lib --no-fail-fast` →
  **2 784 pass / 0 fail / 2 ignored** — exact match with AGENTS.md claims (re-measured 2026-12-13).
- The capability matrix is an exact two-way projection of `CAPABILITIES`; guards are real in both
  directions; the 115-test pyoracle suite is genuine (python-lib read-back).
- Runtime-verified working: all 16 `docx_*` ops, the xlsx W4 op set (on openpyxl-encoded files),
  all 15 valid pptx ops (zip-clean + `validate`-green + python-pptx-loadable), `xml_patch`
  escape hatch (incl. pptx slide-size via `set_attr`), Rhai `script --doc`, `finish
  --delete-leading`, slide delete+add adversarial probe (zero duplicate zip entries).
- **Beyond** the libraries: chart/image/VBA parts preserved byte-identical through edits
  (openpyxl's own re-save drops them), C15 formula evaluation, tracked revisions/journal/diff/revert.
- The audits confirmed the repo's recorded known-limits are accurate (all four §W5 notes, §10
  comment-read + copy_sheet refusal, Track F F5/F7 🟡 statuses) and the matrix rows are
  guard-backed (xlsx 19/19, pptx 13/13, docx 16/16 rows have guard arms).

---

## 2. Verified defects

Severity: **B** = blocker (shipped route produces corrupt/ununloadable output or a dead surface),
**M** = major (parity gap or wrong behaviour on a mainstream path), **m** = minor. "Lead ✓" =
independently re-verified by the lead (probe or code read), not just reported by a subagent.

| ID | Sev | Format | Defect | Root cause | Lead |
|----|-----|--------|---------|-----------|--------|
| V1 | B | xlsx | `set_cell_value` on `t="s"` (shared-string, Excel-native) cells replaces the `<v>` index-span with literal text while keeping `t="s"` → output **refuses to load in openpyxl**; `accepted=true`, no diagnostics. The 21-file corpus has **zero** sharedStrings files, so no sweep can catch it. | `route_set_cell_value` (xlsx_writer.rs:801) blindly `ReplaceText`s the value span | ✓ live: `<c r="A1" t="s"><v>world</v></c>` + openpyxl ValueError |
| V2 | B | pptx | `create --source-type presentation --format pptx` ships packages python-pptx **hard-crashes** on (`relationship_lst` AttributeError); stichos's own `validate` flags 5 problems on the file it just shipped; CLI still reports `status=created`, exit 0, empty diagnostics. `--template` carry-over copies 3 part bytes without rels/tableStyles. | `build_presentation_rels` wrong root namespace (create_pptx.rs:404 `NS_R`); orphan layout/master/theme parts; missing CT overrides; no `sldSz`; dangling rIds; clrMap namespace-URI values | ✓ live: pp-created.pptx load fails |
| V3 | B | docx | Comment-add dead on **both** surfaces: CLI `edit --kind comment` always errors "unsupported format for comment write-back: docx" (hint `extension()` = `"docx"` has no dot; dispatch compares `ends_with(".docx")`). MCP `add_comment` computes the new bytes (`AddCommentResult.output`) but **never persists them** — returns `status:ok` + `changed_parts` on a byte-identical file. No `docx_add_comment` PatchOp exists. | main.rs:1513 vs sugar_edits.rs:129; main.rs:2220–2270 (no `fs::write` of `res.output`) | ✓ live CLI error + code read |
| V4 | M (systemic) | all | **Silent-accept class (INV-2 violation).** Failed/no-op routes report `accepted=true` with zero diagnostics: executor drops the commit's own diagnostics (executor.rs:604–607 comment admits it); pptx route catch-all `=> {}` silently drops `AddHyperlink`, `SetCellStyle`, `SetFreezePane`, `SetRowColDim`, `SetAutoFilter`, `SetConditionalFormat`, `SetSheetProtection`, `SetPageSetup`, `SetCellHyperlink`, `SetDefinedName` (pptx_writer.rs:4895+); unmatched element ids → `Ok(())` with no mutation (xlsx_writer.rs route_*); docx failed ops (bad anchor, vertical merge, reply-to-nonexistent-comment) fabricate success. Guards only exercise valid ops → the suite cannot catch this class. | multiple | ✓ live: edit-sugar no-op `accepted=true`; code reads |
| V5 | M | xlsx | `set_cell_rich` appends a **second `<is>`** to non-empty cells (schema-invalid); openpyxl reads the OLD value. Acceptance signals pass vacuously: byte-substring sweep, unit test with `ElementId::default()` (matches nothing), op absent from OP_ROUTES/LEGACY_WIRES/pyoracle/capability rows — a hole in the advertised `ooxml_op_coverage` net. | InsertNode child-push (span_mut.rs:1065) | reported (probe 17) |
| V6 | M | xlsx | `set_workbook_protection` with a password writes a non-spec `password=` attribute → openpyxl **hard-crash on load** (whole workbook unreadable). §10 limit note understates ("cannot read it back"); pyoracle asserts raw XML only, never loadability. | workbook protection writer | reported |
| V7 | M | xlsx | `set_cell_style` is **destructive**: unlisted props (font name/size/color, number_format, alignment) reset to defaults; only 5 props settable (no underline/strike/font-name/alignment/locked). | set_cell_style route | reported (probe 33) |
| V8 | M | docx | `docx_split_cell` is a **silent no-op**: span lookup reads `gridSpan` among tc's direct children, but merge writes it inside `tcPr` — gridSpan survives split; plan's "restores one cell per call" is wrong (zero). pyoracle merge+split test never asserts the unmerge. | docx_writer.rs:3472 vs 3449 | reported |
| V9 | M | pptx | **Geometry unit bug:** reader divides EMU by 914 400 (inches) into `_pt`-named fields (pptx.rs:238,1634); writer uses ×12 700 (pt→EMU) → read→write round-trip **shrinks shapes 72×**; `bbox_pt` manifests wrong (0.5 in textbox → bbox_pt [0.5,…]); `test_parse_xfrm` bakes the wrong values. | pptx.rs units | reported |
| V10 | M | docx | Tracked revisions defective: `track_insert` emits `<w:ins>` **missing required id/author/date** (schema-invalid); `apply`'s "default: tracked-revisions" help text tracks nothing (false). | revision writer; help text | reported |
| V11 | M | pptx | `charts:Read` **overstates**: `Presentation.charts` never populated (dead IR structs); python-pptx reads chart type/series/categories/values/title/legend. Guard comment is honest; the matrix row is not. | pptx reader | reported |
| V12 | M | pptx | Chart-bearing slides **cannot be deleted**: cascade misses chart/embedding parts → honest OOX-E-023 refusal where python-pptx's drop_rel pattern succeeds. | slide-delete cascade | reported |
| V13 | M | all | **Read surface is structure-only** (cross-cutting): inspect/CLI/MCP expose no text, run props, per-paragraph style, cell text, section props, core props, or header content — parsed IR-internally but not emitted (inspect.rs:775). python-docx/python-pptx/openpyxl expose all of it. This is the bulk of the "analysis" parity gap. | inspect emission | ✓ (docx+pptx probes) |
| V14 | M | docx/xlsx | Core properties: no edit op in any format; `create --creator/--title` silently dropped on the docx (pandoc) path (works for xlsx/pptx — verified). No read surface. | create path; missing op | reported |
| V15 | m | xlsx | **ID-addressing inconsistency:** `inspect` emits content-hash ids (`id-…`) but xlsx write routes match the cell `r` attribute (`"A1"`); `edit --kind cell --element-id id-…` → silent no-op (`accepted=true`). Two addressing schemes, neither errors. | route matching vs id emission | ✓ live |

**Minor findings** (not lead-verified individually — see reports): docx table-style no-op, no
`add_section`/start_type, vertical-merge silent success, `--old-text` unvalidated, run-font
coverage 4/7 vs ~30 props, no style delete, cell rich-text plain-only, footnote read never parsed;
xlsx `set_auto_filter` destroys existing criteria, inverted sort range silently accepted despite
promised OOX-E-056, `set_row_col_dim` 0-based vs InsertRows 1-based, sheet state/tabColor not
read, rich-text read inline-string-only; pptx shape rotation/z-order/grouping/freeform/connector
gaps, bullet-level no-op, tableStyleId GUID + per-col widths not settable, mis-target footgun.

---

## 3. Contradictions of repo claims

1. `create` help + support-matrix:184 "presentation → pptx" — contradicted at runtime (V2).
2. Matrix `comments: Write` (docx) guarded only via the **reply** route; the add-comment journey
   is dead on both surfaces (V3).
3. `charts: Read` (pptx) overstates what ships (V11); `theme: None` / `slide_size: None`
   **under-claim** with a stale rationale ("parsed and dropped by the reader", capability.rs:55-57)
   — both are parsed and surfaced as feature nodes since W9/W10 (goldens expect them). None-rows
   are unprobeable by guard design, so the drift is invisible to the gates.
4. §10 workbookProtection-password limit understates severity: output is **unloadable**, not just
   unread-back (V6).
5. `SetCellRich` docstring advertises T2 CellRichText write; the route is broken with
   false-confidence tests (V5).
6. The `ooxml_op_coverage` net ("a NEW write op must be added to OP_ROUTES") never covered
   pre-W4 `set_cell_rich`; its table also omits 3 real pptx routes (`set_slide_notes`,
   `set_table_cell_text`, `insert_picture` — mitigated: all three have sweep+guard acceptance).
7. T1's "all writes byte-visible" is contradicted by the V1/V3/V5 side paths (writes that lie or
   corrupt).
8. `inspect --styles` help claims docProps for xlsx (absent); `apply --direct` help claims a
   tracked-revisions default that doesn't happen (V10).

---

## 4. Workplan

Conventions per `docs/remaining-work.md`: each **subtask** is scoped so one ~200k-token subagent
session finishes it end-to-end; sizes **S** ≈ single file/<50 LoC, **M** ≈ 2–4 files,
**L** ≈ crate-spanning (split before delegating). 👤 = owner, not delegable.

### P0 — prerequisite (👤)

Commit the current **101-file dirty tree** (the W9/W10 work, gates green on it) so the waves start
from a committed baseline. Repo convention: subagents never commit.

### Wave A — defect fixes (correctness of shipped behaviour)

**Order:** A1 → (A2 ∥ A3 ∥ A4) → A5 ∥ A6 ∥ A7 ∥ A8 ∥ A9 ∥ A10 → A11 (last in wave: touches the
same xlsx route files as A2/A10). A1 first: it establishes the diagnostic discipline every other
task's tests depend on. A2/A3/A4 touch disjoint files.

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| A1 | M | executor.rs:604–607 (carry commit diagnostics into `ExecuteResult`); route catch-alls (pptx_writer.rs:4895+, xlsx/docx sugar routes); unmatched-id paths (xlsx_writer.rs `route_*`); new refusal code(s) in the diag registry (e.g. OOX-E-08x "op not routable to target format" / "element id not found") | Every failed or no-op route reports `accepted=false` + a registry diagnostic (INV-2). Regression tests for each probe class: edit-sugar no-op, unmatched id, pptx catch-all op, docx bad anchor. Acceptance: the lead's four live probes (V1/V3/V4/V15) all become honest errors; `cargo test --workspace --lib` green; diag_gate green. |
| A2 | M | `route_set_cell_value` (xlsx_writer.rs:801): detect `t="s"` → append new `<si>` to sharedStrings (bump count/uniqueCount) and repoint `<v>`, or convert the cell to `inlineStr`; refuse honestly otherwise. Add a sharedStrings corpus fixture + sweep entry + pyoracle openpyxl load-and-value assertion | Acceptance: hand-built `t="s"` workbook → `set_cell_value A1` → openpyxl loads, value correct; corpus sweep green; fixture registered in the gap registry. |
| A3 | L | create_pptx.rs:404 (`NS_R` → package/2006/relationships namespace), orphan layout/master/theme parts, CT overrides, `sldSz` emission, dangling rIds, clrMap namespace URIs; `--template` carry-over with rels + tableStyles; **self-gate**: create runs `validate` + a python-pptx-loadability check before reporting `status=created` (emit diagnostics on failure). pyoracle create-load tests for ALL create routes (docx/xlsx/pptx/odt/ods/odp) | Acceptance: the pp-created probe loads in python-pptx; `stichos validate` clean on created output; CLI status reflects validity. Split into A3a (writer fixes) + A3b (self-gate + oracles) if the session overflows. |
| A4 | M | CLI hint normalisation (main.rs:1513 / sugar_edits.rs:129 — accept `"docx"` and `".docx"`); MCP `add_comment` persists `AddCommentResult.output` (sidecar `<stem>.edited.<ext>` per W8 convention, or in-place — record the choice); new `docx_add_comment` PatchOp route + capability-guard arm; e2e python-docx comment read-back (count + text); verify the odt path end-to-end too | Acceptance: CLI `edit --kind comment` works on .docx; MCP `add_comment` actually changes the file; pyoracle test added; matrix `comments` row guarded on the ADD route (not only reply). |
| A5 | M | `set_cell_rich`: replace the cell's existing `<is>`/`<v>`/`<f>` content span instead of appending (span_mut.rs:1065); add the op to OP_ROUTES + LEGACY_WIRES + the `ooxml_op_coverage` net + a capability row; fix the vacuous unit test (real ElementId); pyoracle `rich_text=True` read-back | Acceptance: openpyxl reads the NEW rich value; coverage net includes the route; unit test fails on the old bug. |
| A6 | S | workbook-protection writer: drop the non-spec `password=` attribute (or encode per ECMA-376); pyoracle load assertion | Acceptance: openpyxl `load_workbook` succeeds on a protected workbook; protection state readable; §10 note updated. |
| A7 | S | `docx_split_cell`: look up `gridSpan` inside `tcPr` (docx_writer.rs:3472 vs write at 3449); pyoracle asserts split → two cells | Acceptance: split genuinely unmerges; test asserts cell count. |
| A8 | M | Unify pptx geometry units: pptx.rs:238,1634 (EMU÷914400 into `_pt` fields) vs writer ×12700 — pick EMU end-to-end or fix conversions; fix `test_parse_xfrm`; regenerate `bbox_pt` manifests | Acceptance: 0.5 in textbox → bbox_pt [36,…]; read→write round-trip preserves size within tolerance; manifests re-blessed via `run_goldens.sh`. |
| A9 | S | `track_insert`: emit required `<w:ins>` id/author/date; make `apply`'s tracked-revisions default real or fix the help text | Acceptance: xmllint/ECMA-valid `w:ins`; help matches behaviour. |
| A10 | M | `set_cell_style` merge semantics: read the existing xf, patch only the listed props | Acceptance: probe M10 (Courier New/20/green/0.00% + bold) preserves name/size/color/numfmt. |
| A11 | M | **OD3-B addressing normalisation (resolved 2026-12-13: accept both).** xlsx write routes resolve inspect-emitted `ElementId`s (`id-…`) in addition to native refs (`"A1"`): mirrored reader-id index (W6 ODF precedent — `ir_convert` tagged-id aliases) wired into the xlsx writer's span finders; resolution order ref → id, documented in verb help + support-matrix; `"Sheet1!A1"` cross-sheet sugar explicitly out of scope for this tranche. Pairs with A1 (honest errors for genuinely-unknown ids). | Acceptance: `edit --kind cell --element-id id-…` works on xlsx (V15 probe goes honest-green); `"A1"` keeps working; unknown id → `accepted=false` + registry diagnostic; regression tests for both addressing schemes. |

### Wave B — read/analysis surface parity (V13, the cross-cutting major)

**Order:** B1 ∥ B3 → B2 (needs A8) → B4 → B5 (needs A4, B4).

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| B1 | L | docx inspect emission per **OD2-C (resolved)**: paragraph text + per-para style, run text + run props (bold/italic/size/color/font), table cell text, section props (margins/orientation/page size), core props, header/footer text — behind the EXISTING detail levels (`detail=full`/`feature`) with pagination caps (`max_elements`/`offset`, the `diff --max-ops` pattern) + `inspect --export <path>` file/CSV export (flag, no new verb); `summary` stays < 500 tokens (C14 budget gate); C7 schema 1.8.0 → 1.9.0 additive wire fields | Acceptance: `inspect --detail=full` surfaces all of the above on the corpus docx; `--export` writes the full surface to file; budget gate green; guard test. |
| B2 | L | pptx inspect emission (same **OD2-C** design: `detail=full` + caps + `--export`): run-level fonts/colors, paragraph structure, placeholder idx/type, slide→layout link, table grid (col widths, tableStyleId), notes text, core props, slide-size VALUES in correct units (needs A8), text content | Acceptance: skill scenario S1 (analyze a deck) fully satisfiable from inspect output alone; caps + export behave as in B1. |
| B3 | M | xlsx read surface: comments read (currently `comments=0`), sheet state/tabColor, rich-text runs from shared strings, per-cell font/fill/border/alignment/number_format in IR + inspect | Acceptance: report-02 rows R11/R12/R14-equivalents covered; guards extended. |
| B4 | M | pptx chart read completion: populate `Presentation.charts` (type, series, categories, values, title, legend) — currently dead IR structs | Acceptance: chart-fixture probe surfaces chart data; `charts: Read` row becomes true; guard arm added. |
| B5 | M | Matrix + nets honesty sync: pptx `theme`/`slide_size` row state+rationale (stale "parsed and dropped"); `charts` row after B4; `comments` row after A4; op-coverage net += 3 pptx routes (`set_slide_notes`, `set_table_cell_text`, `insert_picture`) + `set_cell_rich` hole closed; regenerate support-matrix from CAPABILITIES | Acceptance: `tools/parity_gate.sh` 9/9 with updated rows; no stale rationale strings remain. |

### Wave C — feature gaps (reaching full library parity)

Independent per task; C3 after A1 (catch-all behaviour changes). C7 **in scope** (owner
decision 2026-12-13, OD1 resolved); run C7a after A1, B4 in flight or done (its chart reader is
the oracle for C7 verification), and V12 (chart-slide delete cascade) fixed alongside — chart
creation makes the cascade load-bearing.

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| C1 | M | docx paragraph-level formatting op (alignment/indent/spacing/keepNext/pageBreakBefore/shading) — extend `DocxSetStyleExt` or new `DocxSetParagraphProps` | op + route + guard + pyoracle read-back |
| C2 | M | core-props read+write ops ×3 formats; fix `create --creator/--title` silent drop on docx (and pptx) paths | props surface in inspect; create honours flags; verified with python-lib read-back |
| C3 | S | pptx hyperlink op (`AddHyperlink` currently catch-all-dropped; python-pptx writes `run.hyperlink`); verify xlsx `SetCellHyperlink` route (matrix claims RW) | hyperlink write e2e + read-back |
| C4 | M | docx: `add_section` (start_type), table cell merge, style delete | ops + guards + oracles |
| C5 | M | pptx: table column-width op + tableStyleId GUID set; paragraph level/bullet, line-spacing, alignment ops | ops + guards + oracles; skill scenario S5 satisfiable |
| C6 | S | xlsx: `SetRowColDim` outlineLevel + 0-based/1-based index consistency with InsertRows; `set_auto_filter` criteria preservation; enforce OOX-E-056 on inverted sort ranges | probes from report-02 minors go green |
| C7a | L | pptx chart CREATE — infrastructure + common types (owner decision 2026-12-13: **in scope**). New `PptxAddChart` PatchOp {slide_id, chart_type, x/y/cx/cy, categories, series, title}; chart-XML generator (`c:chartSpace`: bar/line/pie first); **new-part creation** via `SurgicalWriter::PartMutation::Add` (comments.xml precedent, comment_writer.rs:78+) with rels + CT override; `<p:graphicFrame>` with `r:id` on the slide; embedded worksheet workbook part (`/ppt/embeddings/*.xlsx`) if cheap enough for this tranche. Capability row `pptx charts` → Write (composes with B4 Read); guard + coverage-net arms; pyoracle python-pptx read-back (chart type/series/categories/values); chart-slide corpus fixture. | Acceptance: `apply PptxAddChart` on a copied deck → output loads in python-pptx, `slide.shapes` exposes the chart with the written series/categories; `stichos validate` clean; zip dedup-clean; guards green. Split from C7b if the session overflows. |
| C7b | M | Remaining chart types (full python-pptx `XL_CHART_TYPE` set: area/doughnut/radar/scatter/bubble/surface/stock combos) + axes/title/legend/series formatting + embedded-workbook fidelity + matrix/oracle/corpus completion | Acceptance: every python-pptx chart type round-trips through create→read-back; B4 reader surfaces them all. |
| C8 | M | Track-F remainders (already recorded): F5 named-range production wiring (`XlsxCellContext`/`OdfCellContext` supply `definedNames`), F7 structured-table-ref resolution, F8 fixture completion (XIRR/XNPV/COUNTIF/RATE pairs) | remaining-work.md Track F statuses → ✅ |

### Wave D — hardening & regression nets

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| D1 | M | pyoracle **loadability sweep**: after every write route's probe, assert the python lib (openpyxl/python-docx/python-pptx) LOADS the output; replace vacuous acceptance signals (`ElementId::default()` tests, byte-substring sweeps, raw-XML-only assertions) with load+value assertions | every route in OP_ROUTES has a load-asserted oracle |
| D2 | M | corpus expansion: sharedStrings xlsx (A2), chart-slide pptx (B4), multi-master pptx, rich shared-string xlsx; extend sweeps + gap registry | sweeps exercise the new fixtures; dedup/validate gates cover them |
| D3 | S | CI e2e loop: create → load → edit → load per format in `pr.yml` | green on a runner |
| D4 | S | doc sync: support-matrix regeneration (after B5), lib-parity-plan.md §16 session log, remaining-work.md track entry, CHANGELOG | docs consistent with shipped state |

### Owner decisions

- **OD1 — RESOLVED 2026-12-13: chart creation IN SCOPE.** C7 split into C7a (infrastructure +
  bar/line/pie + graphicFrame/rels/CT + oracle) and C7b (full `XL_CHART_TYPE` set + embedded
  workbook + formatting). Sequencing: after A1, alongside B4 (chart read-back is C7's oracle),
  with V12 (chart-slide delete cascade) fixed in the same window.
- **OD2 — RESOLVED 2026-12-13: option (C), Hybrid.** `detail=full` emission with pagination caps
  for interactive/small docs + file/CSV export for bulk; `region` verb unchanged for
  coordinate-scoped pulls; `summary` stays < 500 tokens. Propagated into B1/B2 below. Original
  analysis (blocks B1/B2): the C14 context-budget envelope is
  frozen and the inspect `summary` detail is gate-enforced < 500 tokens (Track A′ R-A: 5 988 →
  ~230 tokens, 34 KB → 1 385 bytes) — a deliberate agent-first invariant. B1/B2 must expose text,
  run props, styles, cell text, section props, core props, headers/footers, placeholder idx, and
  table grids; on a real document that is orders of magnitude past 500 tokens. Three options:
  - **(A) Detail levels** — keep `summary` < 500 tokens (structure only, as today); extend the
    EXISTING `detail=full`/`feature` parameter (MCP Wave-6 already parses it) to emit the full
    surface with pagination caps (`max_elements`/`offset`, the `diff --max-ops` pattern). Budget
    reported honestly (`tokens_est` reflects actual size). Additive wire change; C7 schema bump
    1.8.0 → 1.9.0.
  - **(B) File export** — `inspect --export <path>` (or extend the existing CROSS `csv_export`
    capability) writes the full surface to a file; the response carries only path + summary.
    Scales to bulk extraction; the agent then reads selectively.
  - **(C) Hybrid (recommended)** — (A) for interactive/small docs + (B) for bulk; the `region`
    verb already covers coordinate-scoped extraction.
  - **DECIDED 2026-12-13: option (C).** `detail=full` responses carry pagination caps
    (`max_elements`/`offset`); export ships as a flag on `inspect` (`--export <path>`, file/CSV) —
    no new verb, so no TOOLS bump; C7 schema bump 1.8.0 → 1.9.0 for the additive wire fields.
- **OD3 — RESOLVED 2026-12-13: option (B), accept both.** Routes try the native-ref match first,
  then id-index resolution (order documented); cell-ref sugar (`"A1"`) stays the canonical xlsx
  addressing form; inspect-emitted `id-…` must work everywhere (wiring task A11). Honest errors
  for genuinely-unknown ids land via A1 regardless. Original analysis:
  two addressing schemes coexist:
  (1) content-hash `ElementId`s emitted by `inspect` (`id-594e55d4c378`), resolved by most routes
  through the reader's id index (W3 docx stable targets; W6 ODF mirrored reader-id index);
  (2) native XML refs matched directly — the xlsx cell route compares the cell `r` attribute
  against the `ElementId` string (xlsx_writer.rs `find_cell_value_node`), so `"A1"` works while
  an inspect-emitted `id-…` silently no-ops (and vice-versa on other routes). A1 makes mismatches
  honest errors regardless; OD3 decides the ergonomics:
  - **(A) Canonicalise on inspect ids** — every route resolves via a mirrored id index (xlsx
    writer gains one, like ODF's). One scheme everywhere, consistent with docx/odf; most wiring.
  - **(B) Accept both (recommended)** — routes try native-ref match, then id-index resolution
    (order documented); cheapest; keeps `"A1"` ergonomics (xlsx users think in refs — openpyxl
    parity) AND makes inspect ids work everywhere. Ambiguity risk negligible (`id-…` prefix vs
    ref shapes).
  - **(C) Deprecate native refs** — breaking behaviour change; C7 is additive-only → version bump
    + opt-out required; not recommended.
  - **DECIDED 2026-12-13: option (B).** `"A1"`-style refs remain canonical xlsx sugar (no
    `"Sheet1!A1"` cross-sheet sugar in this tranche); id-index resolution added to the xlsx
    routes so inspect-emitted ids work everywhere; resolution order (ref → id) documented in
    verb help + support-matrix.
- **OD4 — DONE 2026-12-13:** W10 tree committed as `b3504dc` (feat: 0.3.0 — lib-parity track
  W0–W10, 103 files) + audit docs as `27ff953` (docs: pylib alignment audit). Tree clean.

---

## 5. Notes for subagents

- Read first: `AGENTS.md`, this file, the relevant report in `docs/alignment-audits/`, and the
  task's scope files. Do not modify `project_concept.md` (no unverified claims there).
- Keep the dependency DAG (`bash tools/check-deps.sh` green); contracts additive-only
  (C7/C15); new refusal codes go in the diag registry with gate entries.
- Every write-route fix must land WITH a python-lib loadability assertion (D1 doctrine) —
  "byte-substring changed" is not acceptance.
- Do not commit/push — hand back the patch (P0/E-style git ops are 👤).
- Test commands: `cargo test --workspace --lib --no-fail-fast`, `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `bash tools/parity_gate.sh`,
  `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q`.
- Report back: files touched, test tails, measured numbers, anything contradicting this plan.

## 6. Lead spot-check reproduction commands

Run from the workspace root (probe fixtures in `/tmp/opencode/alignment/`, regenerable):

```bash
# V1 — xlsx shared-string corruption (build xl-ss2.xlsx with t="s" + sharedStrings, then):
target/debug/stichos apply --ops '[{"op":"set_cell_value","cell":"A1","value":"world"}]' \
    --apply xl-ss5.xlsx -j          # → accepted=true, sheet1.xml gets <c r="A1" t="s"><v>world</v></c>
python3 -c "import openpyxl; openpyxl.load_workbook('xl-ss5.edited.xlsx')"
#   → ValueError: Unable to read workbook: could not read worksheets

# V15 — id-addressing no-op (inspect emits id-…, routes want "A1"):
target/debug/stichos inspect xl-ss2.xlsx -j | jq '.element_ids_sample'   # id-594e55d4c378
target/debug/stichos apply --ops '[{"op":"set_cell_value","cell":"id-594e55d4c378","value":"world"}]' \
    --apply xl-ss4.xlsx -j          # → accepted=true, changed parts: []  (silent no-op)

# V2 — pptx create unloadable (pp-created.pptx from a Presentation-IR source):
python3 -c "from pptx import Presentation; Presentation('pp-created.pptx')"
#   → AttributeError: 'lxml.etree._Element' object has no attribute 'relationship_lst'

# V3 — docx comment-add dead on CLI:
target/debug/stichos edit --kind comment --element-id id-1 --new-text "test" --apply dc-cmt.docx
#   → Error: unsupported format for comment write-back: docx
# MCP side: main.rs:2220-2270 builds AddCommentResult.output but never fs::writes it.

# Repo gates (re-measured 2026-12-13, dirty W10 tree):
bash tools/parity_gate.sh                              # → 9/9 PASS
cargo test --workspace --lib --no-fail-fast            # → 2 784 pass / 0 fail / 2 ignored
```

## 7. Evidence archive

- [`docs/alignment-audits/01-python-docx.md`](alignment-audits/01-python-docx.md) — 52-feature
  inventory, ~50 runtime probes, 20 ranked findings.
- [`docs/alignment-audits/02-openpyxl.md`](alignment-audits/02-openpyxl.md) — 62-row inventory,
  34 probes, substantiation check (19/19 matrix rows guard-backed).
- [`docs/alignment-audits/03-python-pptx.md`](alignment-audits/03-python-pptx.md) — inventories,
  skill-scenario parity (S1–S6), 25+ probes, substantiation check.

## 8. Wave A execution log (2026-12-14)

**Status: COMPLETE — all 11 Wave A tasks (A1–A11) implemented and independently
lead-verified on the cumulative tree. Nothing committed (repo convention: no commits
without owner request).**

### 8.1 Final verified state (cumulative tree, re-measured 2026-12-14)

| Gate | Result |
|------|--------|
| `cargo test --workspace --lib --no-fail-fast` | **2 857 pass / 0 fail / 2 ignored** (audit-time baseline 2 784) |
| `cargo test --workspace --no-fail-fast` | **3 409 pass / 0 fail / 4 ignored** (audit-time baseline 3 314) |
| `harness/pyoracle` (D1 loadability oracles) | **142 pass** (baseline 115) |
| `tools/parity_gate.sh` | **9/9 PASS** |
| `goldens/parity/run_goldens.sh --check` | **12/12 match, 0 drift** |
| `cargo fmt --check` · `cargo clippy --all-targets -D warnings` · `tools/check-deps.sh` | green |

### 8.2 What landed (per task)

- **A1 — diagnostics honesty (silent-accept defect class).** Executor now carries commit
  diagnostics and flips `accepted=false`; the pptx/xlsx/docx/sugar catch-all arms that used to
  `Ok(())` silently now refuse with new codes `OOX-E-080` (op not routable to format),
  `OOX-E-081` (element not found), `OOX-E-082` (registered but emitted nowhere). MCP
  `add_comment` gained an honesty guard.
- **A2 — xlsx shared-string write path (+ full cell-type matrix).** `set_cell_value` on `t="s"`
  appends `<si>` to `xl/sharedStrings.xml`, bumps `uniqueCount`, repoints `<v>`; new code
  `OOX-E-083` (missing/broken SST). Same-route follow-up: numeric/untyped cells given a
  non-numeric value convert to `t="inlineStr"`; formula cells refuse `OOX-E-084`. New corpus
  fixture `shared-strings-xlsx-001` (+ manifest/reference; `EXPECTED_CORPUS_COUNT` 169→170).
- **A3 — pptx/odf creation parity (audit V2).** Fixed `.rels` root namespace, orphan wiring, CT
  overrides, `sldSz`, dangling rIds, clrMap; added `crates/engines/src/create_gate.rs` (deep
  self-probe) + `crates/engines/src/template_carryover.rs` (BFS rel closure, honest refusal
  `ENG-E-034`); new `crates/adapters-odf/src/validate.rs`; new
  `harness/pyoracle/test_create_load.py` (9 tests). New code `OOX-E-085` (relationships part
  uses wrong root namespace). Also fixed a latent `create_xlsx` defect (emitted
  `styles.xml`/`sharedStrings.xml` without workbook rels).
- **A4 — comment-add on both surfaces (audit V3).** CLI `edit --kind comment` hint normalisation;
  MCP `add_comment` now persists output; new `docx_add_comment` PatchOp routed through the odt
  path; capability ADD-route guard; `cmd_edit` non-JSON refusal now exits 1.
- **A5 — `set_cell_rich` replace fix.** Rich write replaces cell content with a single rich
  `<is>` (`CellRichDecision` / `op_convert_cell_to_inline_rich`); ARGB `00`-prefix color
  convention; added to `OP_ROUTES` + capability row; formula cells refuse `OOX-E-086`
  (mirror of `OOX-E-084`).
- **A6 — workbook-protection honesty.** `set_workbook_protection` with a password refuses
  `OOX-E-087` before any mutation (CT_WorkbookProtection has no `password` attribute;
  spec-conformant SHA-512+salt+spinCount hashing is out of scope). Flags-only path emits spec
  attrs and loads in openpyxl. `set_sheet_protection` added to `OP_ROUTES`.
- **A7 — `docx_split_cell` gridSpan fix.** Reads `w:gridSpan` from inside `w:tcPr` (new
  `tc_grid_span` helper); unmerged cell refuses `OOX-E-088`; pyoracle merge+split test now
  asserts raw `_tr.tc_lst` counts.
- **A8 — pptx reader geometry units.** Six `/914400.0` (inch) divisions corrected to
  `/12700.0` (EMU→pt); `test_parse_xfrm` → 144/72/576/288, `test_parse_slide_size` → 960/540;
  zero golden drift. Probe bbox `[36.0, 21.6, 648.0, 72.0]` matches python-pptx ground truth.
- **A9 — tracked-insert validity + help-text honesty.** `create_track_insert_element` emits
  `w:id`/`w:author`/`w:date` (mirrors `revision_writer::build_revision_attrs`; empty timestamp →
  `utc_now_iso()`); `WrapDelete { author, timestamp }`; help text + module comment + README +
  CODEBASE.md corrected to state the default `apply`/`edit` is a committed direct edit (owner
  decision: fix the help text, do NOT wire the revision writer into the default path).
- **A10 — `set_cell_style` merge semantics.** Clones existing xf attrs/children + deep-clones the
  font, patching only supplied props; added `CT_FONT_CHILD_ORDER`; `set_cell_style` added to
  `OP_ROUTES`; M10 probe green (Courier New/20/FF008000/0.00% preserved + bold added).
- **A11 — xlsx id-addressing (OD3-B, audit V15).** New `CellIdIndex` in `xlsx_writer.rs` (built
  via `xlsx::read_xlsx` → `ir_convert::ir_document_from_spreadsheet`, lazily once per `write()`
  only when a batch carries an `id-…` address); resolution wired into `write()`/`route_ops`/
  `apply_structural_op`. Both addressing schemes accepted (native ref first, then id index).
  Help text (`main.rs`, `sugar_edits.rs`) + `support-matrix.md` note +
  `harness/pyoracle/test_write_parity.py::test_xlsx_id_addressed_roundtrip`. **V15 probe now
  honest-green:** `inspect` emits `id-594e55d4c378` → `set_cell_value` accepted=true, A1="world",
  B1 untouched; unknown `id-deadbeef` → accepted=false `OOX-E-081`, no sidecar; native `A1`
  still works.

### 8.3 New diagnostic codes (registered in `diagnostics.rs` + gated in `diag_registry.rs`)

`OOX-E-080`…`OOX-E-088` (9 codes; mapping per §8.2). Engine side: A3 adds `ENG-E-031`…`ENG-E-034`
+ `ENG-I-001`.

### 8.4 Latent defects found and fixed along the way (beyond the audit's V-list)

1. `commit.rs` mis-classified deleted parts as "unchanged", firing `OOX-E-031` on legitimate
   cascade deletes (A1).
2. `create_xlsx` emitted `styles.xml`/`sharedStrings.xml` without workbook rels (A3).
3. `cmd_edit` swallowed non-JSON refusals with exit 0 (A4).
4. `cargo fmt` drift in `real_corpus_apply.rs` a subagent had claimed clean (A10 — lead caught
   and fixed).

### 8.5 What was NOT completed (deferred / out of Wave A scope)

Per-task deferrals:
- **A2:** cell creation (writing to an empty/nonexistent cell) out of scope; formula cells refuse
  rather than write.
- **A6:** workbook-protection password hashing (SHA-512 + salt + spinCount) not implemented —
  refused instead. Sheet-protection `password=` (spec-legal) untouched.
- **A7:** `vMerge` (vertical-merge) split explicitly out of scope — refused.
- **A9:** stale "tracked revisions default" claims left in `CHANGELOG.md:180`, `C7.md:110`,
  phase2/4/6-concept.md, `ADR-0007:9` — owner doc-sync (Wave D / D4), not Wave A. CLI
  `track_delete` route is policy-gated (`GP-E-002`) — pre-existing product decision, not
  markup-related.
- **A10:** no new settable props (underline/strike/font-name/size/alignment/locked) — Wave C.
  fill/border built fresh when specified (not cloned) — intentional.
- **A11:** cross-sheet `"Sheet1!A1"` sugar excluded (per scope); multi-cell-range id resolution
  and autoFilter/CF sqref id resolution not done (documented as ref-only).

Cross-cutting (later waves — status):
- **Wave B** (read/analysis-surface parity, V13) — **COMPLETE 2026-12-19** (B1–B5; see §9).
- **Wave C** (feature gaps C1–C8) — **COMPLETE 2026-12-20** (see §10).
- **Wave D** (hardening + doc sync) — **COMPLETE 2026-12-20** (D1–D4; see §11; the
  doc-sync items listed here — support-matrix test counts, lib-parity-plan session log,
  CHANGELOG, remaining-work.md — all landed in D4).
  `project_concept.md` intentionally untouched (no unverified claims).

### 8.6 Tree / commit state

- **Nothing committed.** All Wave A changes are uncommitted in the working tree (repo convention:
  no commits without owner request). Session-start baseline was `27ff953`.
- `corpus/blobs/` clean — no stray `*.edited.*` sidecars.
- The tree also contains **unrelated owner changes** observed 2026-12-14 15:43 (during the
  session): `.github/workflows/release.yml`, `CHANGELOG.md`, `docs/release-playbook.md`,
  `packaging/windows/winget-manifest.json` — a winget-submission / release-policy update
  (release.yml notes "Owner policy is no winget version bump/submission … until further
  notice"). These are **not part of Wave A** and were left untouched.
- `target/release/stichos` is stale (predates Wave A); all gate runs pinned
  `STICHOS_BIN=target/debug/stichos`. Owner may want to rebuild release before trusting
  `run_goldens.sh` defaults.

---

## 9. Wave B execution log (2026-12-19)

**Status: COMPLETE — all 5 Wave B tasks (B1–B5) implemented and independently
lead-verified. Execution order B1 → B3 → B2 → B4 → B5 (one subagent session per
task, sequential; B2 needed a completion session — see §9.6). Nothing committed
(repo convention: no commits without owner request).**

### 9.1 Final verified state (cumulative tree, re-measured 2026-12-19 by the lead)

| Gate | Result | Baseline reference |
|------|--------|--------------------|
| `cargo test --workspace --lib --no-fail-fast` | **2 864 pass / 0 fail / 2 ignored** | 2 784 (audit) → 2 857 (Wave A) → 2 864 |
| `cargo test --workspace --no-fail-fast` (all targets) | **3 447 pass / 0 fail / 4 ignored** | 3 314 (audit) → 3 409 (Wave A) → 3 447 |
| `harness/pyoracle` (read-surface oracles added) | **161 pass** | 115 (audit) → 142 (Wave A) → 161 (B3 +8, B2 +7, B4 +4) |
| `tools/parity_gate.sh` | **9/9 PASS** (matrix projection 79↔79 exact; dup-part scan clean over 159 zip blobs) | 9/9 |
| `goldens/parity/run_goldens.sh --check` | **12/12 match, 0 drift** (B3 IDs-only re-bless; see §9.4.3) | 12/12 |
| `cargo fmt --check` · `cargo clippy --all-targets -D warnings` · `tools/check-deps.sh` | green · green · 0 errors | green |

Lead-verified acceptance probes (independent of subagent reports): B1 summary
byte-stability diff empty + row-level pagination bound (500-row table: 51 KB at
default cap, `truncated=true`; offset-at-last-element `truncated=false`) +
`--export` uncapped file; B3 surface vs openpyxl ground truth (comments 4/4 on
corpus fixture, sheet state, tabColor, SST rich runs bold/size/text, font/fill/
alignment/number_format incl. the numFmtId-10 built-in fallback); B2 S1 checklist
(a)–(k) from inspect output alone incl. schemeClr→theme accent resolution and
table col widths EMU→pt; B4 chart data (type/grouping/series/categories/values/
title/legend/slide_index) + malformed-chart refusal `OOX-E-002` exit 1 +
`validate` clean on the new fixture; B5 row states, OP_ROUTES additions, and the
two-way matrix projection.

### 9.2 What landed (per task)

- **B1 — docx content surface (V13, docx side).** `inspect --detail full|feature`
  emits `surface.docx`: per-paragraph text + style, run text + props (bold/italic/
  size_pt/color/font — `Run.color` IR field added, body `w:color` now parsed),
  table cell text grids, section props (margins/page/columns/orientation), core
  props, header/footer text. Row-level pagination (`max_elements`/`offset`,
  default cap 200, `0`=unlimited; straddling tables report `rows_offset/
  rows_emitted/rows_total`; `truncated = window_end < elements_total`).
  `--export <path>` writes the full uncapped surface (json/csv/tsv by extension);
  stdout keeps summary + export metadata. `inspect_document` schema
  **1.6.0 → 1.9.0** (additive; freeze/expectation tests updated in lockstep).
  Invalid `--detail` refuses `CLI-E-001` (exit 1); MCP degrades with warning
  `GP-W-317` (registered code, first emitted here). odt rides the Word surface
  for free (shared IR). 12 guard tests (`inspect_surface_b1.rs`).
- **B3 — xlsx read surface (audit R5/R6/R11/R12/R24).** Reader now parses:
  worksheet comments parts (corpus fixture reports **comments=4**, was 0;
  `comment:<ref>` tree nodes feed `--annots`), workbook `<sheet>` state +
  `<tabColor>`, **shared-string rich runs** (SST and inline; openpyxl
  `rich_text=True` ground truth matched), and per-cell resolved styles
  (font/fill/border/alignment/number_format — `resolve_cell_style` was dead
  code, now wired, incl. built-in numFmtId fallback). `surface.xlsx` (sheets/
  rows/cells, row-level pagination, emit-what-is-set). Capability rows
  `cell_comments` + `rich_text` → **ReadWrite** with the stale
  "Write-only until B3" reservation comment retired; 2 capability-guard read
  probes + 10 inspect-surface guards + 8 pyoracle tests.
- **B2 — pptx content surface (V13, pptx side; audit G5/S1).** `<a:rPr>` run
  props parsed (were hardcoded None): fonts, sizes, bold/italic, colors —
  srgbClr direct **and schemeClr resolved via theme accents** (honest
  fallback: scheme name, never a fabricated hex). Paragraph structure (runs
  no longer space-joined), `<p:ph>` idx, slide→layout link (name + part URI),
  table grid (col widths pt via A8 units, tableStyleId, first-row/band-row
  flags, per-cell text), full notes text (100-char tagged-tree truncation
  bypassed; stray debug `eprintln!` removed), docProps core props (new
  `Presentation` field; reader had never parsed them), slide-size values in
  pt, theme fonts + accent colors surfaced. `surface.pptx` with the same
  caps/export behavior; documented B4 plug-in point. 9 guard tests + 7
  pyoracle tests. **S1 checklist (a)–(k) satisfiable from inspect output
  alone** (chart data → B4).
- **B4 — chart read completion (audit V11).** `Presentation.charts` populated
  from `ppt/charts/chart*.xml` discovered via slide rels: type (plot-area
  element), grouping, barDir, series (name/categories/values from caches),
  title, legend presence/pos, slide_index. `surface.pptx.charts[]`. Malformed
  chart part = hard refusal `OOX-E-002` (exit 1), never silence. Corpus
  fixture **`charts-pptx-001.pptx`** (2 charts: clustered column + pie;
  manifest + reference per the A2 precedent; `EXPECTED_CORPUS_COUNT`
  170→171; blob gitignored like all corpus blobs). `pptx_read_charts` guard
  flipped from "data not parsed" to asserting real chart data. 6 reader unit
  tests + 4 pyoracle tests (incl. a retinted-theme determinism probe and the
  python-pptx RIGHT-`legendPos` empty-attribute quirk pinned).
- **B5 — matrix + nets honesty sync.** pptx `theme` and `slide_size` rows
  **None → Read** (stale "parsed and dropped by the reader" rationale
  retired; audit contradiction 3 closed) with new read-direction guard arms
  (`pptx_read_theme`, `pptx_read_slide_size`). docx `comments` **Write →
  ReadWrite** (add+reply guarded since A4; read direction = `comment:<id>`
  feature nodes, new `docx_read_comments` guard arm; audit contradiction 2
  closed). pptx `charts: Read` now TRUE (row comment updated). Op-coverage
  net += 3 real pptx routes (`set_slide_notes`, `set_table_cell_text`,
  `insert_picture` — each verified to have sweep+guard acceptance before
  adding; net now 54 routes, two-way green); `set_cell_rich` hole confirmed
  **already closed by A5**. `support-matrix.md` resynced to the exact
  two-way projection (**79 rows** — B3's rich_text row made it 79, not 78).
  Stale-rationale sweep: no "parsed and dropped"/"until B3"-class strings
  remain; the two surviving "not parsed" hits are true limitation statements
  (embedded workbook), kept deliberately.

### 9.3 Diagnostic codes

**No new codes registered in Wave B.** Reused: `OOX-W-020` (SST index out of
range, B3), `OOX-E-002` (malformed part, B4), `GP-W-317` (MCP detail-level
degradation warning — registered long ago, first emitted by B1;
`diag_registry.rs` EMITTED_CODES updated), `CLI-E-001` (invalid `--detail`),
`OOX-E-081` (unmatched element id, Wave A — now asserted by the rewritten
`d32_preservation_xlsx` test).

### 9.4 Latent defects found and fixed along the way (beyond the audit's V-list)

1. **B1 — docx page size units:** `pgSz` is twips; the reader divided by the
   wrong constant (fixed to ÷20 → pt).
2. **B1 — body-level `w:sectPr` routing:** real documents carry `w:sectPr` as
   the LAST CHILD of `w:body`; the reader only parsed the sibling-of-body
   (test-fixture) shape, so real docx surfaced no page geometry/headers/
   footers. Fixed + guard test `test_body_level_sectpr_parsed`.
3. **B3 — two xlsx color-parse bugs** exposed by wiring style resolution: fill
   colors read as attributes instead of `<fgColor>` children; a `[2..]` alpha
   strip broke 6-char RGB values (last-6-chars convention adopted). Golden
   impact: 5 xlsx goldens re-blessed — verified **IDs-only drift** (0 non-id
   diff lines; content-addressed ids legitimately change when resolved style
   data joins the hash input; deterministic per file+binary).
4. **B2 — stray debug `eprintln!`** in the notes parse path removed.
5. **B4 — fixture footprint handled honestly:** `charts-pptx-001.pptx` broke
   12 pre-existing tests (op sweeps assumed every deck carries table/picture/
   text shapes). Addressed with **9 gap-registry entries** (honest refusals:
   "deck has no table shape" etc.) + **3 brittle `files.first()` tests
   hardened** to the in-file "first deck satisfying the precondition" pattern
   (assertions untouched; precedent `test_pptx_table_cell_text_write`).
6. **B2 session hygiene:** the first B2 subagent session died before
   reporting, leaving `cargo fmt`/`clippy` drift in 3 files; the completion
   session fixed the drift (mechanical) and re-verified the 9 guards.

### 9.5 What was NOT completed (deferred / out of Wave B scope)

Per-task deferrals:

- **B1:** paragraph-level `w:pPr/w:sectPr` section breaks still collapse to a
  single section; `columns.space_between` ignores `@w:space`; odt
  `core_properties` omitted (odt reader sets `properties: None`); MCP
  `GP-W-317` emission is unit+registry-covered but not e2e-tested (needs a
  live server).
- **B2:** placeholder TYPE for typeless `<p:ph>` deferred — `Layout
  .placeholders` is dead (always empty), `Placeholder` has no `idx` field, and
  populating it would churn every layout-bearing golden; the surface honestly
  reports `kind:"shape"` + `placeholder_idx` (pinned in pyoracle). Chart data
  landed via B4.
- **B3:** `cached_value` on `t="s"` cells is the raw SST index (pre-existing
  semantics, cosmetic blemish); color convention is 6-char RGB for font/fill
  vs full 8-char ARGB for `tab_color` (documented, slightly inconsistent);
  VML drawing parts not parsed (comments read from `commentsN.xml` only —
  VML is legacy display encoding).
- **B4:** embedded worksheet workbook (`ppt/embeddings/*.xlsx`) not parsed —
  values come from the chart part's caches (the same caches python-pptx
  reads); scatter/bubble `xVal`/`yVal` not parsed (only `c:val`) —
  superseded by C7b (§10.2); strRef-
  linked titles surface as `""`; multi-level categories → first level only;
  `<a:br>` not represented; orphan chart parts (no slide rel) not surfaced.
- **B5:** ambiguous rows deliberately left for the owner — docx
  `paragraphs`/`tables`/`sections`/`headers_footers` and xlsx
  `cell_styles`/`number_formats` remain `Write` even though B1/B3 now ship
  their read surfaces (no wave handed these off and they carry no false
  rationale; candidate ReadWrite syncs for a future wave). No matrix row
  exists for core props in any format (B1/B2 surface them; C2 planned).

Cross-cutting (later waves — status):

- **Wave C** (feature gaps C1–C8) — **COMPLETE 2026-12-20** (see §10; OD1
  sequencing honoured — C7 ran with B4's reader as its oracle, and V12
  (chart-slide delete cascade) was fixed in the same window as C7a).
- **Wave D** (hardening + doc sync) — **COMPLETE 2026-12-20** (D1–D4; see
  §11). **D4** doc-sync landed: `support-matrix.md` test counts + `AGENTS.md`
  ("78-row matrix" annotated in place — 84 rows measured; counts refreshed)
  + CHANGELOG 0.3.0 subsection + `lib-parity-plan.md` §17 session log +
  `remaining-work.md` Rev 10. **D2** corpus expansion landed: sweeps/gap
  registry extended (18 entries for the new fixtures), multi-master pptx +
  rich shared-string xlsx + the chart-type fixture C7b deferred
  (`charts-pptx-002`).
- **V13 remediation is substantial but not 100%:** the residual analysis-
  parity gap is exactly the B4 known-limits list + the B1/B3 items above.
  `project_concept.md` intentionally untouched (no unverified claims).

### 9.6 Tree / commit state + execution model

- **Nothing committed.** All Wave B changes sit uncommitted in the working
  tree on top of Wave A (session-start baseline `27ff953`; 81 dirty files
  cumulative, incl. the four pre-existing owner-file changes from §8.6 —
  untouched by Wave B).
- Corpus: `charts-pptx-001.pptx` blob is gitignored (`.gitignore:9` — corpus
  blobs are locally generated/managed, same status as every other blob);
  `corpus/manifests/charts-pptx-001.json` + `corpus/reference/
  charts-pptx-001.txt` are untracked new files (same status as A2's).
- `target/release/stichos` remains stale; every gate run in §9.1 pinned
  `STICHOS_BIN=target/debug/stichos`.
- Execution model: one subagent session per task, never more than one at a
  time (lead-directed). The B2 session died before returning a report — its
  implementation had landed and compiled but was unverified (fmt/clippy
  drift, no pyoracle file); a fresh completion session finished verification,
  added the oracle, and reported. Every task's acceptance was then
  re-verified by the lead with independent probes (§9.1) plus the full gate
  suite re-run on the cumulative tree.

---

## 10. Wave C execution log (2026-12-20)

**Status: COMPLETE — all 9 Wave C tasks (C1, C2, C3, C4, C5, C6, C7a, C7b,
C8) implemented and independently lead-verified on the cumulative tree.
Execution model: one subagent session per task, strictly sequential
(§9.6 model; C7a before C7b per OD1); the lead re-verified every task with
its own live probes before starting the next, and re-ran the full gate suite
at wave close. Nothing committed (repo convention: no commits without owner
request).**

### 10.1 Final verified state (cumulative tree, re-measured 2026-12-20 by the lead)

| Gate | Result | Baseline trajectory |
|------|--------|---------------------|
| `cargo test --workspace --lib --no-fail-fast` | **2 926 pass / 0 fail / 2 ignored** | 2 784 (audit) → 2 857 (A) → 2 864 (B) → 2 926 |
| `cargo test --workspace --no-fail-fast` (all targets) | **3 530 pass / 0 fail / 4 ignored** | 3 314 (audit) → 3 409 (A) → 3 447 (B) → 3 530 |
| `harness/pyoracle` | **231 pass** | 115 → 142 (A) → 161 (B) → 171 (C2) → 175 (C3) → 183 (C4) → 188 (C5) → 191 (C6) → 197 (C7a) → 231 (C7b; C8 added none) |
| `tools/parity_gate.sh` | **9/9 PASS** — matrix projection 84↔84 exact | 9/9 |
| `goldens/parity/run_goldens.sh --check` | **12/12 match, 0 drift** | 12/12 |
| `cargo fmt --check` · `cargo clippy --all-targets -D warnings` · `tools/check-deps.sh` | green · green · 0 errors | green |
| formula module (`cargo test -p stichos-core --lib formula::`) | **245 pass** | 232 (W9 doc-sync) → 245 (C8) |
| `tools/parity_formula.sh --ci` | **PASS** — 6 fixtures, 29 formulas | 4 fixtures → 6 (C8) |

Lead-verified acceptance probes (independent of subagent reports; all against
`target/debug/stichos` with the python libs as read-back oracles):

- **C1:** para-props round-trip (python-docx: JUSTIFY/CENTER + keep_with_next
  + shd fill; `w:pPr` first child; sibling untouched); unknown target →
  accepted=false `OOX-E-081`.
- **C2:** `create --creator/--title` on the pandoc docx path → python-docx
  reads back 'C2 Probe'/'Auditor2' (the V14 drop is dead); `set_core_props`
  on a corpus xlsx → openpyxl `wb.properties` read-back, only
  `docProps/core.xml` changed; `inspect --detail full` emits
  `surface.xlsx.core_properties`.
- **C3:** `add_hyperlink` on a corpus pptx → python-pptx
  `run.hyperlink.address` + `<a:hlinkClick r:id tooltip>` at its schema slot
  + external rel added; xlsx `set_cell_hyperlink` and docx `add_hyperlink`
  verified working (no fix needed) + oracle coverage added.
- **C4:** `docx_add_section` (sections 1→2, last start_type EVEN_PAGE);
  vertical merge (vMerge restart/continue + row-major content harvest,
  python-docx-parity); the P3b degenerate single-cell merge now refuses
  `OOX-E-094` (silent-no-op class dead); already-merged fixture cell refuses
  honestly; `docx_delete_style` (Heading1 gone from python-docx styles;
  unknown id → `OOX-E-093`).
- **C5:** `pptx_set_table_props` (col widths [2.4, 4.75, 4.75] in read back
  through `columns[i].width` + Medium-style GUID in raw XML);
  `pptx_set_paragraph_props` (level 2 / CENTER / 1.5 / 6 pt read back through
  the public paragraph API; level 9 → `OOX-E-096`).
- **C6:** autofilter criteria PRESERVED on repoint (filterColumn
  [(0, ['keep'])] survives, ref updated); `outlineLevel`/`collapsed` on col C
  (0-based default) and `index_basis:"one"` → `<col min="2">`; outline_level
  9 → `OOX-E-097`; inverted sort `B3:A1` → `OOX-E-056` + no sidecar (G14
  enforced as the docstring always promised); valid sort still sorts.
- **C7a:** `pptx_add_chart` column_clustered (2 series + title) →
  python-pptx reads back type/title/categories/series; `validate` clean; B4
  inspect surface round-trips it (`type: barChart`, `bar_dir: col`, values);
  line+pie batch; length-mismatch refusal `OOX-E-098` is atomic (no output
  file); **V12:** chart-slide delete on `charts-pptx-001` now ACCEPTED (was
  OOX-E-023) with a precise cascade (chart1.xml + rels + its embedding
  removed; the chart2 family untouched; no duplicate zip entries; validate
  clean; python-pptx loads).
- **C7b:** area_stacked_100 / doughnut / radar_filled create → python-pptx
  read-back incl. legend position TOP, axis titles "Quarter"/"Units", series
  fill `E2483A`; xy_scatter_lines with `x_values`; `surface` refuses
  `OOX-E-098` — the lead re-verified python-pptx itself raises
  `NotImplementedError` for SURFACE/STOCK_HLC/THREE_D_BAR_CLUSTERED, so the
  refusal matrix is python-pptx-creatability-bound, not a stichos shortfall;
  xval length-mismatch refusal.
- **C8:** production resolution through `read_xlsx` (fixture: `TaxRate*100`
  →25, sheet-local `LocalOnly*100`→50, current-row `[@Price]*2`→20,
  `SUM(Table1[Price])`→60; unknown/multi-cell/cross-sheet/constant names +
  missing table/column refuse GP-F-040/GP-F-023 honestly); ODF production
  test green; fixture corrections independently recomputed by the lead
  (PMT −536.82 for 5%/360/100k ✓, NPER ln2/ln1.05=14.21 ✓, DATEVALUE
  45092 ✓, FV 1257.79 ✓).

### 10.2 What landed (per task)

- **C1 — docx paragraph-level direct formatting (audit C10/finding 5).** New
  `PatchOp::DocxSetParaProps` (wire `docx_set_para_props`; 16 optional
  fields: alignment, indent_left/right_pt, first_line_pt, hanging_pt,
  spacing_before/after_pt, line_spacing + line_rule, keep_next, keep_lines,
  page_break_before, shading/pattern/color). Schema-ordered pPr upsert
  (CT_PPr order — `shd` precedes spacing/ind/jc; the plan's parenthetical
  order was wrong and the spec order was followed), pt→twips ×20,
  line-spacing multiple (×240, auto) vs points (×20, exact/atLeast),
  first_line/hanging mutual exclusion, validate-before-mutate. New code
  `OOX-E-089`; unmatched target reuses `OOX-E-081`. Guard extended
  (`docx_write_paragraphs`), OP_ROUTES +1, 8 unit tests, 2 pyoracle
  read-backs. No capability-row change (`paragraphs` Write covers).
- **C2 — core properties ×3 + create-flag fix (audit V14/R9/R34/C13/C14).**
  New `set_core_props` (12 fields; merge-edit of `docProps/core.xml`;
  `dcterms:modified` refresh; C10 MacroPartWrite-gated) routed for
  docx/xlsx/pptx; ODF refuses honestly (ODF-E-020). New
  `crates/adapters-ooxml/src/core_props.rs` surgery module (schema-order
  insertion, app.xml Company/Manager, `patch_created_docx` post-pandoc fix —
  `create --creator/--title` now survives the docx path; non-docx pandoc
  targets warn `ENG-W-012`). xlsx reader parses `docProps/core.xml` →
  `Spreadsheet.properties` → `surface.xlsx.core_properties` (docx/pptx
  surfaces had shipped in B1/B2). 3 new capability rows (`core_properties`
  ReadWrite ×3) + 6 guard probes; `OOX-E-090`; 8 pyoracle tests. Known
  limits: pdf create paths still drop props; create-as-revisions takes none;
  no ODF `meta.xml` route.
- **C3 — hyperlink completion (audit W10/R22/G2).** `AddHyperlink` is now
  ROUTED for pptx (was an A1 `OOX-E-080` catch-all refusal): target
  resolution (shape id/name/element-id, all slides in order), `hlinkClick`
  at its CT_TextCharacterProperties slot on the first run's rPr (created on
  demand), external rel with unique rIds (rels part created on demand). New
  pptx `hyperlinks` row = **Write** (the reader does not parse hyperlink
  reads — R22 read-side remains). xlsx `SetCellHyperlink` + docx
  `AddHyperlink` verified working e2e (no fixes needed); oracle coverage
  added for both. `OOX-E-091`; 5 unit tests + 4 pyoracle.
- **C4 — docx sections / merges / style delete (audit C7/C18/P19/P3b).**
  New `docx_add_section` (mirrors python-docx `CT_Body.add_section_break()`:
  sentinel clone → fresh `w:p`, header/footer refs stripped from the
  sentinel, `w:type` only on the sentinel); new `docx_delete_style` (removes
  the `w:style` element, references left dangling per python-docx);
  `DocxMergeCells.row_end` (additive, serde-defaulted) enabling vertical and
  rectangular merges — row-major harvest into the origin, `gridSpan`→
  `vMerge` schema order, restart/continue encoding, per-row dxa width
  accumulation, python-docx parity cross-checked. `OOX-E-092/093/094`. 13
  unit tests + 8 pyoracle. No row change (sections/tables Write, styles
  ReadWrite).
- **C5 — pptx table + paragraph props (audit S5/W9/W12/W13/G8/G9).** New
  `pptx_set_table_props` (tableStyleId GUID with honest validation,
  firstRow/bandRow with default-removal semantics, col_widths_pt/
  row_heights_pt updating `gridCol/@w` + `tr/@h` with the graphicFrame ext
  re-synced to the grid sums — python-pptx `notify_*_changed` parity) and
  `pptx_set_paragraph_props` (lvl 0-8, algn friendly+OOXML names, lnSpc
  spcPct multiple ×100000 / spcPts centipoints within python-pptx's measured
  bounds, spcBef/spcAft; pPr created as first child;
  CT_TextParagraphProperties order). Reader: `PptxParagraph` gained 4
  additive spacing fields (closes part of R15). `OOX-E-095/096`. **S5
  checklist satisfiable.** Add-time default GUID deliberately NOT written
  (stichos tables stay styleId-less unless an op asks — documented). 9 unit
  + 5 pyoracle. No row change (tables/rich_text Write).
- **C6 — xlsx minor trio (audit G10/G14/G15).** `SetRowColDim` +
  `outline_level`/`collapsed`/`index_basis` (explicit `"zero"`(default)/
  `"one"` basis field — the established 0-based semantics preserved, the
  ambiguity resolved by an explicit wire field, not a silent redefinition;
  `<col>` merges into an existing same-min element so unsupplied attrs
  survive); `set_auto_filter` repoints `@ref` and PRESERVES
  `filterColumn`/date-group children (G10 fixed; criteria-write fields
  deferred); `sort_range` validates endpoints as written → inverted/invalid
  ranges refuse `OOX-E-056` as the docstring always promised (1-cell range =
  valid no-op, documented). New capability row `row_col_dims` Write + guard
  arm; `OOX-E-097`; 6 unit + 3 pyoracle.
- **C7a — pptx chart CREATE + V12 (OD1).** New `PatchOp::PptxAddChart`
  (slide_id, chart_type, title, categories, series[{name, values}],
  x/y/width/height_pt): `c:chartSpace` generator for the bar/line/pie
  families, new part via `PartMutation::Add` + slide rel + CT override +
  `<p:graphicFrame>` with `r:id`; per-series `<c:marker>`/`<c:smooth>`
  elements for python-pptx `chart_type` fidelity. **V12 FIXED:**
  `pptx_delete_slide` cascade now removes chart parts reached via the
  slide's rels + their rels parts + embeddings no longer referenced by any
  remaining chart (+ CT overrides); chart-slide delete accepted where it
  used to refuse OOX-E-023; `pptx_delete_shape` cascade covered by oracle.
  Capability pptx `charts` Read→**ReadWrite**. `OOX-E-098`; 6 pyoracle
  (incl. batch two-chart naming and same-batch add+delete).
- **C7b — chart-type matrix + formatting (OD1 completion).** Method: a
  python-pptx reference harness (every `XL_CHART_TYPE` member created and
  read with python-pptx 1.0.2 itself; the generated XML mirrored).
  **32/73 types supported** — area×3, bar/col×6, line×6, pie×2, doughnut×2,
  radar×3, scatter×5, bubble×2, area3D×3 — each round-tripping
  create→python-pptx read-back; **41 refused by design** (surface×4,
  stock×4, 3D bar/column/line/pie×10, cone×7, cylinder×7, pyramid×7,
  bar_of_pie/pie_of_pie×2 — python-pptx raises NotImplementedError/
  ValueError on create; honest `OOX-E-098` whose message lists the supported
  set, never a coerced chart). Wire (additive): series +`x_values`/
  `bubble_sizes`/`color`; op +`legend`/`legend_position`/
  `category_axis_title`/`value_axis_title`. B4 reader now surfaces
  `xVal`/`yVal`/`bubbleSize` (closes the B4 known-limit "scatter/bubble
  xVal/yVal not parsed"). **Embedded-workbook part DEFERRED** (documented
  in `pptx_writer.rs` header + `capability.rs` + support-matrix: charts
  load in python-pptx without it — the numCache/strCache carry the read-back
  — and shipping it correctly needs `<c:externalData>` + a cascade-aware
  rels pass). Chart-type corpus fixture deferred to D2 (§9.4.5 sweep-churn
  lesson). 32-type parameterized pyoracle matrix + formatting probes.
- **C8 — Track F remainders (F5/F7/F8 → ✅; remaining-work.md Rev 9).**
  F5: `XlsxCellContext` supplies workbook `definedNames` (incl.
  `localSheetId` interpreted as 0-based sheet position, Excel/ECMA
  convention), `OdfCellContext` supplies `table:named-expressions`
  (leftmost-dot split); single-cell names resolve through the PRODUCTION
  read path, unknown/multi-cell/cross-sheet/constant names refuse GP-F-040
  honestly. F7: structured refs resolve against IR tables — `Table1[Col]`,
  `[@Col]`/`[Col]` current-row forms; missing table/column refuses
  GP-F-023. F8: new fixtures `w4-tranche-001` (COUNTIF/XNPV/XIRR) +
  `financial-rate-001` (RATE); three pre-existing fixtures CORRECTED (their
  expected values were arithmetically wrong: PMT −599.55→−536.82 was a 6%
  value on a 5% formula, NPER 12.53→14.21, DATEVALUE 45086→45092, FV
  1257.80→1257.79) and three engine divergences now RECORDED instead of
  hidden (WEEKNUM ISO-week semantics, PV magnitude/sign, TEXT percent
  fallback — frozen C15 semantics; tracked in C15 §2.8). C15 §2.8 additive
  note (no version bump per C15 §5). Formula tests 232→245.

### 10.3 Diagnostic codes

Registered in `diagnostics.rs` + gated in `diag_registry.rs`
(`EMITTED_CODES`): `OOX-E-089` (C1 invalid paragraph-prop operand),
`OOX-E-090` (C2 core-props operand/missing part), `OOX-E-091` (C3 hyperlink
target), `OOX-E-092` (C4 add_section bad start_type/no sentinel),
`OOX-E-093` (C4 delete_style unknown id/no styles part), `OOX-E-094` (C4
merge degenerate/out-of-range/already-merged), `OOX-E-095` (C5 table-props
refusals), `OOX-E-096` (C5 paragraph-props refusals), `OOX-E-097` (C6 dims
operand validation), `OOX-E-098` (C7a/b chart refusal — unsupported type or
operand mismatch; lists the supported set). Engine side: `ENG-W-012` (C2 —
requested core properties not applied on a non-docx pandoc target; honest
warning). Reused: `OOX-E-081` (unmatched target), `OOX-E-056` (inverted
sort — now actually enforced), `OOX-E-023/027`, `ODF-E-020`.

### 10.4 Latent defects found and fixed along the way (beyond the audit's V-list)

1. **C8 — production formula diagnostics were dropped.** `read_sheet`
   accumulated sheet-level GP-F diagnostics in a function-local vec and
   discarded them on `Ok` — GP-F-030/031 surfacing was a no-op in the
   production read path. Fixed (`&mut Vec<Diagnostic>` threading).
2. **C8 — `build_table_from_attrs` missed `<tableColumns>`-nested
   `<tableColumn>` elements** (the standard CT_Table layout — and the one
   the repo's own writer emits), so every production table read carried an
   empty column list and F7 was unresolvable in practice. Both layouts now
   parse.
3. **C7a — line charts read back as `LINE_MARKERS`** without per-series
   `<c:marker><c:symbol val="none"/>` + `<c:smooth val="0"/>` (python-pptx
   chart_type detection reads those) — found by the oracle, fixed, pinned by
   unit + pyoracle assertions.
4. **C8 — three pre-existing parity fixtures carried arithmetically wrong
   expected values** (PMT/NPER/DATEVALUE/FV — see 10.2); corrected with
   independent recomputation + in-file documentation.
5. **Lead — `cargo fmt` drift in `adapters-odf/src/ods.rs`** after the C8
   session (same class as §8.4 item 4); fixed mechanically at wave close,
   odf lib re-verified 464/0.

### 10.5 What was NOT completed (deferred / out of Wave C scope)

Per-task deferrals:

- **C1:** `set_list_props`/`set_style_ext` still append `w:pPr` at the END
  of `w:p` (schema-invalid position; pre-existing, recorded not fixed);
  `shading_pattern` passes through unvalidated (a partial ST_Shd whitelist
  would falsely reject valid values).
- **C2:** pdf create paths still drop props; create-as-revisions takes no
  metadata flags; no ODF `meta.xml` write route (honest refusal); the
  surface emits raw DOM text per house policy.
- **C3:** pptx hyperlink READ surface not added (row stays Write; the R22
  read-side gap remains for a future wave).
- **C4:** `vMerge` (vertical-merge) SPLIT still refused (A7 scope);
  `docx_split_cell` unchanged.
- **C5:** table-cell paragraphs not addressable (graphicFrame targets
  refuse `OOX-E-096`); buChar/buNone bullet-character writes deferred
  ("bullet" shipped as indent `level` per G9); add-time default tableStyleId
  deliberately not written; negative widths refused (deliberate honesty
  deviation from python-pptx, which accepts them); frame-ext sync skipped
  for the bare-table edge (no `p:xfrm`).
- **C6:** autofilter criteria WRITE deferred (preservation only — the op
  cannot yet express new filterColumn criteria); docstring documents it.
- **C7a/C7b:** embedded worksheet workbook part NOT shipped (documented
  rationale — see 10.2 C7b); 41/73 `XL_CHART_TYPE` members refused
  (python-pptx-creatability-bound; the lead re-verified the
  NotImplementedError class on SURFACE/STOCK_HLC/THREE_D_BAR_CLUSTERED);
  of the 41, readability of the 38 non-area3D members was not independently
  audited (the refusal decision keys on create-capability, the stricter
  oracle — a looser read-based criterion could admit more types in a future
  tranche); chart-type corpus fixture deferred to D2; `justLow` accepted
  though it postdates the transitional schema; multi-level categories /
  orphan chart parts remain B4 limits.
- **C8:** multi-cell, cross-sheet, and constant named ranges still refuse
  GP-F-040 (frozen evaluator semantics; C15 §2.8); external workbook refs
  refuse; ODF-native `[.A1:.A4]` refs refuse; `eval_sum`'s None/Error→0
  swallow and `collect_range_values` ignoring StructuredRef left frozen
  (tests route around them); the pre-existing mojibake dash in GP-F-030/031
  messages left untouched; **the three corrected/divergent fixtures
  (WEEKNUM/PV/TEXT) record ENGINE behaviour where it diverges from Excel —
  they are honest about the divergence but are not Excel ground truth for
  those functions; flagged for owner review.**
- **Wave-level:** nothing committed; **Wave D (D1–D4) COMPLETE 2026-12-20
  (§11)** — D4 doc-sync landed (`AGENTS.md` test counts + "78-row matrix"
  annotated, `support-matrix.md` test counts, CHANGELOG 0.3.0 subsection,
  `lib-parity-plan.md` §17 session log, `remaining-work.md` Rev 10); D2 took
  the C7b chart-type fixture (`charts-pptx-002`).
  (`remaining-work.md` Track F was updated by C8 itself — Rev 9.)
  `project_concept.md` intentionally untouched (no unverified claims).

### 10.6 Tree / commit state + execution model

- **Nothing committed.** Session-start baseline `27ff953`; all Wave A+B+C
  work sits uncommitted in the working tree (~140 dirty/untracked files,
  incl. the four pre-existing owner changes from §8.6 — untouched).
- New untracked files from Wave C include
  `crates/adapters-ooxml/src/core_props.rs` (C2) and
  `corpus/fixtures/formula-parity/{w4-tranche-001,financial-rate-001}.json`
  (C8), alongside the Wave A/B untracked files.
- `docs/remaining-work.md` is excluded via `.git/info/exclude:15` (owner's
  local exclusion) — C8's Track F status edits live on disk only.
- Corpus: no new blobs in Wave C (C7b deferred the chart fixture to D2);
  `charts-pptx-001.pptx` + `shared-strings-xlsx-001` fixtures from B4/A2
  unchanged.
- `target/release/stichos` remains stale; every gate run pinned
  `STICHOS_BIN=target/debug/stichos`.
- Execution model: nine sequential subagent sessions (C1→C2→C3→C4→C5→C6→
  C7a→C7b→C8), never more than one running at a time; every task's
  acceptance re-verified by the lead with independent probes (§10.1) before
  the next task started; full gate suite re-run on the cumulative tree at
  wave close (§10.1).

---

## 11. Wave D execution log (hardening & regression nets) — COMPLETE 2026-12-20

**Execution model:** lead-directed, four sequential subagent sessions (D1 → D2 → D3 → D4,
one at a time, each lead-verified before the next; subagent prompts mandated honest reporting
of unfinished work and no commits/pushes — repo convention). Every number below is lead-measured
or lead-reproduced. Baseline for the wave: post-Wave-C tree on top of `27ff953`.

### 11.0 Prior-wave remainder review (done first, per the workplan)

Re-read §8.5/§9.5/§10.5 before Wave D started. Conclusion: **no unassigned prior-wave
remainder blocks Wave D.** The only items still open from §§8–10 are (a) C7b's chart-type
coverage — explicitly assigned to D2's fixture (done below), (b) doc-sync items — explicitly
assigned to D4 (done below), (c) the §10.5 deferred list (Wave C follow-ups + Track F
remainders) — future-tranche material by decision, untouched, and (d) Wave B read-surface
limits §9.5 — accepted, future-tranche. **One NEW defect surfaced during D3** (lead-confirmed):
`validate` is not wired for ODF documents — CLI `validate` on a fresh ODT reports bogus
`ok:false` with OOX-E-023/024/030 orphan-part errors (A3's `adapters-odf/src/validate.rs`
exists but is unrouted). **Not fixed in Wave D** — recorded for a future wave (§11.4).

### 11.1 Final verified state (lead-measured, 2026-12-20)

| Gate | Result |
|---|---|
| `cargo test --workspace --lib --no-fail-fast` | **2 927 pass / 0 fail / 2 ignored** (trajectory: 2 784 → 2 857 A → 2 864 B → 2 926 C → **2 927 D**) |
| `cargo test --workspace --no-fail-fast` (all targets) | **3 532 pass / 0 fail / 4 ignored** |
| pyoracle (`STICHOS_BIN=target/debug/stichos`) | **248 passed** (trajectory: 115 → 142 → 161 → 231 → **248**) |
| `tools/parity_gate.sh` | **9/9 green** (unpinned; matrix projection 84 ↔ 84) |
| goldens `run_goldens.sh --check` | **12/12** |
| fmt + clippy `-D warnings` + `check-deps.sh` | clean |
| generator `gen verify --no-blobs` | 0 problems |
| corpus | **174 fixtures** (171 + D2's 3); dedup scan clean (**162** zip blobs of 174) |

Lead-verified probes (own runs, not subagent reports): D1's mutation experiment (net
deliberately failed on a stripped load arg, then green on restore); D2 fixture probes via
python-pptx/openpyxl (shape inventory, master count, chart XML part + embedded workbook);
D3's validate-ODF defect reproduction; D3's e2e tests re-run verbose (6/6); full gate suite
above re-run at wave close.

### 11.2 What landed per task

**D1 — load-assertion requirement + coverage net** (subagent session 1):
- New test `ooxml_load_assertion_coverage` in
  `crates/adapters-ooxml/tests/real_corpus_apply.rs`: mechanically asserts every write wire
  (47 `OP_ROUTES` + 8 legacy wires, extracted from `patch.rs` + `writer.rs` source) carries a
  post-commit `assert!(loaded…)` in its corpus sweep, capability-guard probe, or pyoracle
  test; unknown pyoracle op names also fail (bidirectional). **72 of 73 wires load-asserted.**
  One justified exclusion: `delete` (legacy wire) — the C10 policy gate refuses destructive
  delete, so the wire's honesty path is the refusal, not a load assertion.
- **Real defect found + fixed (lead-accepted as in-scope):** five legacy pptx span routes
  (`route_replace_text` / `route_insert` / `route_delete` / `route_track_insert` /
  `route_track_delete`) returned `Ok(())` with zero mutations when no shape matched the id —
  a silent no-op class violation. Now they refuse with `OOX-E-081` (`element_not_found`).
- 8 new load-assertion oracles in pyoracle; pyoracle 231 → 239.

**D2 — C7b chart fixture + corpus expansion** (subagent session 2):
- 3 new fixtures, corpus 171 → **174** (`EXPECTED_CORPUS_COUNT` synced at
  `crates/gp-core/src/testkit.rs`): `charts-pptx-002` (second charts instance — frozen
  one-shot; embedded worksheets carry wall-clock timestamps so byte-reproducibility is
  impossible by construction), `shared-strings-xlsx-002` (deterministic builder, second
  shared-strings instance), `multi-master-pptx-001` (new category — deterministic builder).
- 18 gap-registry entries; pr.yml `_expected_deferred` set extended (this also **fixed a
  pre-existing PR-subset lint breakage** — `charts`/`shared-strings` were missing from the
  deferred set before D2 touched it).
- 3 feature oracles in `harness/pyoracle/test_read_surface_d2.py` (chart part + embedded
  workbook, shared-strings dedup read-back, multi-master inventory) + Rust reader test
  `test_parse_multi_master_corpus_fixture` (`crates/adapters-ooxml/src/pptx.rs`). pyoracle
  239 → 242.

**D3 — e2e cycle tests + CI job** (subagent session 3):
- `harness/pyoracle/test_e2e_cycle.py` — 6 tests: docx/xlsx/pptx/odt full
  create → load → edit → re-load cycles; ods/odp structural create-load cycles (edit legs
  refused honestly by current ODF op routing, ODF-E-021 — asserted as refusals, §11.4).
- New `e2e-cycle` job in `.github/workflows/pr.yml` (runs the e2e file against a debug build).
  **Runner-green is NOT verified** — the tree is uncommitted, so CI cannot have run this
  (owner action); local simulation of the exact job commands is the evidence (§11.4).

**D4 — doc-sync** (subagent session 4):
- `AGENTS.md` current-status refreshed (measured counts above, alignment-audit track bullet,
  grounded-record pointer §§8–11); `docs/support-matrix.md` Test Counts + 84-row header
  (table itself is gate-generated, untouched); `CHANGELOG.md` new [0.3.0] remediation
  subsection + dated correction marker at the stale :185 claim (owner's pre-existing winget
  hunk preserved verbatim); `docs/contracts/C7.md` correction note + Frozen-section remark;
  `docs/lib-parity-plan.md` §17 session log; `docs/remaining-work.md` (on-disk, git-excluded).
- Historical docs (`docs/phase2-concept.md`, `docs/phase4-concept.md`,
  `docs/adr/ADR-0007-review-session.md`) got dated correction addenda only — never rewritten.
- **Doc-drift flagged, not fixed:** `docs/contracts/C7.md` header says schema 1.7.0 and its
  matrix table 1.6.0 while `spec.rs` is at 1.9.0 — pre-existing drift, correction note added,
  version reconciliation left to a future wave (§11.4).
- Attribution correction found by lead: D4's report credited D1 for a lib +1; the C→D lib
  delta (+1, 2 926 → 2 927) is actually **D2's multi-master reader test**. D1's contribution
  is the all-targets net (+1), not a lib test. All-targets +2 = D1 net + D2 reader test.

### 11.3 Diagnostic codes

No new codes in Wave D. D1's silent-no-op fix reuses existing `OOX-E-081`
(element-not-found); no registry/diag_gate churn.

### 11.4 NOT completed in Wave D (explicit)

1. **D3 runner-green**: `e2e-cycle` has never run on a GitHub runner — the tree is
   uncommitted (owner-only ops). Local simulation only.
2. **validate-ODF wiring defect** (found during D3, lead-confirmed): CLI `validate`
   reports bogus OOXML orphan-part errors on ODF; `adapters-odf/src/validate.rs` exists
   unrouted. Not fixed — future wave.
3. **ods/odp e2e edit legs**: refused by current ODF op routing (cell-id resolution
   ODF-E-021); tests assert the refusal rather than a cycle. Rust-side work.
4. **D1 exclusions**: `delete` legacy wire excluded from the load-assertion net (C10
   refusal path); ODF wires are outside the net by scope (odfpy GPL-banned; stdlib-only
   doctrine — the ODF analogue would need hand-rolled readers).
5. **D2 nuances**: `shared-strings-xlsx-002` read-back shows `Blue &amp; Co` verbatim in
   the stichos surface vs openpyxl's decoded `Blue & Co` — a pre-existing `xml.rs`
   entity-handling contract difference, flagged for owner, not changed. `charts-pptx-002`'s
   embedded worksheets are not parsed by the read surface (fixture carries them; parsing is
   future work). Multi-master is asserted at reader level only — not on the CLI surface.
6. **C7.md version drift** (header 1.7.0 / table 1.6.0 vs `spec.rs` 1.9.0) — noted, not
   reconciled.
7. **All §10.5 deferred items** (Wave C follow-ups, Track F remainders) and **§9.5 Wave B
   read-surface limits** remain deferred by decision — untouched.
8. **Nothing committed**: baseline `27ff953`; the whole Wave A–D body (~107 dirty/untracked
   files) sits uncommitted per repo convention. Tagging/publish (0.3.0) also pending owner.

### 11.5 Tree state at wave close

Uncommitted on top of `27ff953`: all Wave A–D changes. Four pre-existing owner changes
untouched (except the CHANGELOG append, which preserves the owner's winget hunk).
Git-excluded docs (`docs/remaining-work.md`, `docs/phase*.md`, `corpus/PLAN.md`) are
on-disk-only per `.git/info/exclude`. `target/release/stichos` is stale — pin
`STICHOS_BIN=target/debug/stichos` for any harness run.

**Wave D is COMPLETE. The alignment-audit remediation workplan (§4, Waves A–D) is closed.**

---

## 12. Post-Wave-D tranche — xlsx autofilter criteria WRITE + the two §9.5 B3 read-remainder decisions (2026-12-20)

A follow-up tranche (not a Wave) closing the two findings the task named:
**§10.5 C6** (autofilter criteria WRITE) and the two **§9.5 B3** read-remainder
items (`cached_value` on `t="s"` cells; the colour-convention inconsistency).
Grounded record for the decisions lives in the code comments at the two sites
plus this section; `project_concept.md` is intentionally untouched.

### 12.1 What landed — autofilter criteria WRITE (§10.5 C6, the substantive deliverable)

`PatchOp::SetAutoFilter` gains ONE additive wire field,
`filter_columns: Option<Vec<AutoFilterColumnSpec>>` (C7 additive-only — the
legacy two-field payload still deserialises; `filter_columns` serde-defaults to
`None`, and a criteria-bearing op derives a criteria-aware `ElementId` while a
`None` op keeps the historical range-only key).  Each `AutoFilterColumnSpec` is
`{col_id, values[]}` — openpyxl's `ws.auto_filter.add_filter_column(col_id,
blk_list)` model.  The writer emits the ECMA-376 CT_FilterColumn layout
openpyxl reads back:
`<filterColumn colId="N"><filters><filter val="…"/>…</filters></filterColumn>`
(values XML-escaped; caller column order preserved).

**Semantics.**  When `filter_columns` is supplied it REPLACES the element's
existing `<filterColumn>` children (set semantics — an explicit empty list
clears them) while `<sortState>`/`<extLst>` survive and the new `<filterColumn>`
elements sit at the front per the CT_AutoFilter sequence; the `@ref` is still
repointed.  The C6 preservation behaviour (repoint `@ref`, KEEP the children) is
unchanged for the `None` default — the C6 preservation test stays green.

**Honest refusals (INV-2, validated before ANY mutation).**  New code
**OOX-E-099** (registered in `diagnostics.rs` + gated in `diag_registry.rs`): a
duplicate `col_id` within one op (Excel keeps one criteria set per column), an
empty `values` list (filters nothing — malformed), or a `col_id` outside the
filter range's column span (when the range parses as an A1 ref; an unparseable
range skips the span check rather than adding a new refusal class — the op never
validated range syntax).

**Reader side (additive).**  `parse_auto_filter_from_worksheet` now descends into
the `<filters>` wrapper so written criteria round-trip through `read_xlsx`; the
legacy direct-`<filter>` tolerance is kept unchanged.  (`customFilters`/`top10`
remain unparsed — the writer does not emit them either.)

**Acceptance.**  Capability-guard arms (`xlsx_write_autofilter` create /
replace-with-sortState-survival / OOX-E-099 refusal; `xlsx_read_autofilter`
criteria round-trip), `xlsx_write_correctness` unit tests
(`auto_filter_criteria_write` / `auto_filter_criteria_malformed_refuses` /
`auto_filter_criteria_reader_roundtrip`), and the pyoracle openpyxl read-back
`test_xlsx_auto_filter_criteria_write` (`ws.auto_filter.ref` /
`filterColumn[].colId` / `filterColumn[].filters.filter`, plus the three
OOX-E-099 refusals).  The op docstring's "criteria-write deferred" note is
corrected; the `set_auto_filter` CLI help text and the `ooxml_op_coverage`
net's acceptance-source comment are updated.  The capability row stays
`ReadWrite` (no state change → no matrix drift; `parity_gate.sh` two-way
projection green).

### 12.2 The two §9.5 B3 read-remainder decisions — DOCUMENTED, not changed

Both are cosmetic and neither has a safe additive "fix" that avoids changing
surface output, so per the task's guidance both are recorded as deliberate
decisions (code comment at the site + this entry).  **No behaviour change.**

1. **`cached_value` on `t="s"` cells keeps the RAW SST index.**  For a `t="s"`
   cell the surface `value` is the RESOLVED string (via sharedStrings) and
   `cached_value` is the literal `<v>` text — the SST index.  This is honest
   raw-cache semantics: `cached_value` is the cache payload a consumer would
   diff against the SST, and the display chain prefers `value`
   (`ir_convert`: value → cached_value → formula), so the surface never shows a
   bare index for a resolvable cell.  Resolving `cached_value` here would
   destroy the raw-cache meaning and mislead SST-diffing consumers for zero
   display gain.  **Decision: keep + document** (comment at the `t="s"` site in
   `adapters-ooxml/src/xlsx.rs`).  Probe (`shared-strings-xlsx-001`): A1
   surfaces `value:"Alpha"`, `cached_value:"0"`.

2. **Colour convention stays split (6-char RGB for font/fill vs 8-char ARGB for
   `tab_color`) — by design.**  font/fill colours surface as 6-char RGB (alpha
   stripped — the IR's documented convention, same as `CellRun::color`);
   `tab_color` surfaces the raw 8-char ARGB verbatim because tabColor is NOT
   part of the cell-style normalisation path (a raw-attribute pass-through).
   Unifying either way would change surface output (golden CONTENT drift,
   re-bless) and break consumers of one of the two conventions.  **Decision:
   keep + document** (comment at `parse_tab_color` in
   `adapters-ooxml/src/xlsx.rs`).  Probe: a workbook with `fgColor FFE2483A`,
   `font color FF93A0B8`, `tabColor 00E2483A` surfaces
   `style.fill.fg_color:"E2483A"`, `style.font.color:"93A0B8"`,
   `tab_color:"00E2483A"`.

### 12.3 Gates (measured, this tranche)

| Gate | Result |
|------|--------|
| `cargo fmt --check` | clean |
| `cargo clippy --all-targets -- -D warnings` | clean |
| `cargo test --workspace --lib --no-fail-fast` | **2 972** pass / 0 fail / 2 ignored (baseline 2 971 → +1: the new gp-core criteria round-trip test) |
| `cargo test --workspace --all-targets --no-fail-fast` | 3 594 pass / 0 fail / 3 ignored |
| `cargo test -p adapters-ooxml --no-fail-fast` | **938** pass / 0 fail (baseline 935 → +3: the three new `xlsx_write_correctness` tests) |
| `cargo test -p stichos --no-fail-fast` | 211 pass / 0 fail / 1 ignored (baseline unchanged — no CLI tests added) |
| `bash tools/check-deps.sh` | 0 errors |
| `bash tools/parity_gate.sh` | **9/9 PASS** |
| `goldens/parity/run_goldens.sh --check` | **12/12 match** — no drift, no re-bless (the `xlsx_autofilter` golden is unchanged) |
| `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` | **268** passed (baseline 267 → +1: `test_xlsx_auto_filter_criteria_write`) |

### 12.4 Not done / surprises

- Nothing committed (repo convention); baseline `27ff953` + the dirty remediation
  tree.  No golden re-bless was needed (the read-surface `<filters>` descent did
  not perturb any golden — none of the 12 carries a criteria-bearing autofilter
  whose rules feed the hash).
- The reader's raw-DOM entity policy (entities not decoded — `&amp;` surfaces
  verbatim) is pre-existing (§11.4 item 5) and untouched; the criteria
  round-trip test deliberately uses entity-free values and write-side escaping is
  proven byte-wise.
- `customFilters` / `top10` / `dateGroupItem`-as-criterion are still not writable
  (out of scope — the openpyxl `add_filter_column` multi-select model is the
  parity target); the reader parses `dateGroupItem` but the writer does not emit
  it.

---

## 13. Post-Wave-D tranche — independent parity audit of the C7b chart-type refusal set (2026-12-21)

**Outcome: the accepted-32 / refused-41 split is PARITY-CONSISTENT in both
directions against python-pptx 1.0.2 creatability. DOCUMENTED ONLY — no code or
test change.** Closes the open question left by §10.5 (C7a/C7b): the lead's
C7b re-verification was a 3-member spot check (SURFACE / STOCK_HLC /
THREE_D_BAR_CLUSTERED, §10.1); nobody had swept all 73 `XL_CHART_TYPE` members
in both directions until this tranche.

### 13.1 Method (2026-12-21, python-pptx 1.0.2, stichos `target/debug`)

Two full-sweep probes, one per side:

1. **Ground truth (python-pptx creatability).** For every one of the 73
   `XL_CHART_TYPE` members: `add_chart` on a blank slide with the matching data
   class (`BubbleChartData` for `BUBBLE_*`, `XyChartData` for `XY_*`,
   `CategoryChartData` otherwise), save, **reopen** with `Presentation()`, read
   `chart.chart_type`. Not-creatable = create raised OR the file would not
   reopen (both counted, per the parity criterion); `type_match` recorded
   separately.
2. **stichos side.** For every member: `stichos apply <base.pptx> --ops-file
   [pptx_add_chart] --apply --direct --output --json` with the wire name
   (member name lower-cased) and a family-appropriate payload (cat / x_values /
   bubble_sizes); recorded `accepted` + diagnostic codes per member.

### 13.2 Results — the two-direction table

| direction | members | verdict |
|---|---|---|
| python-pptx-creatable ∧ stichos **accepts** | **29** (all, `type_match=True` on read-back) | ✓ parity |
| python-pptx-creatable ∧ stichos **refuses** | **∅ (0)** | ✓ no under-delivery |
| python-pptx-**not**-creatable ∧ stichos **refuses** | **41** (surface×4, stock×4, bar_of_pie/pie_of_pie×2, cone×7, cylinder×7, pyramid×7, 3D bar/col/line/pie×10) — all refused with sole code `OOX-E-098` | ✓ parity |
| python-pptx-**not**-creatable ∧ stichos **accepts** | **3** — `THREE_D_AREA`, `THREE_D_AREA_STACKED`, `THREE_D_AREA_STACKED_100` | ✓ the documented C7b area3D exception (below) |

Measured totals: ground truth **29 creatable / 44 not** (every one of the 44
raised `NotImplementedError` at `add_chart` — zero members created a file that
python-pptx could not reopen); stichos **32 accepted / 41 refused** (every
refusal the sole code `OOX-E-098`). The split is exactly
`accepted(32) = creatable(29) ∪ area3D(3)` and
`refused(41) = not-creatable(44) − area3D(3)`.

The 3-member exception is the family §10.2 C7b already recorded: python-pptx
can READ `<c:area3DChart>` (PlotFactory `Area3DPlot` → `chart_type` reads the
member back) but has no XML writer to CREATE it. stichos creates it and
python-pptx loads the output and reads the member back — the read-back leg is
pinned per-member by `C7B_CHART_MATRIX` (`test_pptx_add_chart_c7b_matrix_
roundtrip`, series data asserted off raw XML for area3D because
`_SeriesFactory` has no area3D entry). Not an over-acceptance defect.

### 13.3 Scope notes

- This audit keys on **create**-capability only, matching the refusal decision's
  stated oracle. The §10.5 caveat that a looser READ-based criterion could admit
  more of the 41 in a future tranche remains open and untouched.
- No code, test, capability-row, or matrix change was warranted; the refusal
  message's supported-set list and `parse_chart_spec`'s 32 arms were verified
  consistent with the CLI probe's accepted set.
- Probe scripts were ephemeral (`/tmp/opencode/chartaudit/`); the method above
  is the reproducible record.

### 13.4 Gates (measured, this tranche — docs-only change)

`cargo build` clean; `cargo test -p adapters-ooxml --no-fail-fast` green;
`STICHOS_BIN=target/debug/stichos bash goldens/parity/run_goldens.sh --check`
**12/12**. Workspace-lib + `tools/parity_gate.sh` not re-run (no code change —
per the tranche's outcome rules). Nothing committed (repo convention).

---

## 14. Post-Wave-D tranche — remaining-tasks execution record (T1–T11, 2026-12-20/21)

### 14.1 Scope

The "everything open" tranche: execute every actionable item the alignment-audit
workplan still left open after Wave D — the §11.4 doable items (validate-ODF
wiring, ods/odp e2e edit legs) plus all §9.5 (Wave B read-surface limits) and
§10.5 (Wave C follow-ups + Track F remainders) deferrals that are executable
under repo policy — run as one subagent session at a time with the lead
re-verifying each task before the next (the Waves A–D execution model, §9.6).
Tasks T1–T11 landed 2026-12-20/21; the doc-sync item (this section, plus
`AGENTS.md` / `CHANGELOG.md` / `docs/contracts/C7.md` / `docs/lib-parity-plan.md`
and the gate-verified `docs/support-matrix.md`) closes the tranche. What was
deliberately NOT executed, with reasons, is recorded in §14.4; out-of-scope
observations flagged for future waves in §14.5.

### 14.2 Per-task record (T1–T11; each lead-verified before the next)

- **T1 — validate-ODF wiring (2026-12-20).** `validate_document_bytes` helper in
  `crates/cli/src/main.rs` (ext-based odt/ods/odp → `adapters_odf::validate`);
  MCP `validate_package` tool routed likewise; new `crates/cli/tests/validate_odf.rs`
  (4 tests) + 1 unit test; the e2e odt leg now cross-checks `stichos validate`.
  Lead probes: corpus odt/ods/odp `ok:true`; corrupt odt (no mimetype) →
  ODF-E-027 exit 1; docx path unchanged. Closes **§11.4 #2** (the D3-discovered
  defect).
- **T2 — ods/odp e2e edit legs (2026-12-20).** Root cause: csv→ods create emitted
  `number-columns-repeated="1024"` → the reader minted 1024 phantom pseudo-cells
  (empty-path ids) → inspect emitted phantoms first and the alias layer honestly
  skipped them (ODF-E-021). Fix in `adapters-odf/src/create.rs`: bare per-column
  declarations (no repeated attr). Inspect surface 1037→12 elements; the first
  emitted cell id is the real `cell:0,0` and edits by id now work; the odp
  `replace_text` leg (already working) was added to the e2e. 4 new Rust tests;
  e2e legs converted to full create→load→edit→reload cycles. No new codes.
  Closes **§11.4 #3**. Side effect flagged: empty-spreadsheet ods create → zero
  IR sheets (honest — §14.5).
- **T3 — ODF core properties read + write (2026-12-20).** New
  `adapters-odf/src/core_props.rs` (meta.xml parse → IR Properties for odt/ods/odp;
  `office:meta` container + flat + legacy shapes; missing part → properties
  absent, no crash). `SetCoreProps` routed for ODF (merge-edit meta.xml,
  create-part-on-demand with manifest wiring; refusals reuse ODF-E-022 — no new
  codes). Capability `core_properties` ReadWrite ×3 — matrix **84→87 rows**,
  87↔87 two-way. Lead follow-up: the subagent had skipped `_validate_ok` on the
  new ODF oracles citing a "validate defect" that was actually fixture
  non-compliance — `_odf_package` fixed to emit spec-shaped per-part manifest
  file-entries and `_validate_ok` cross-checks added to all three oracles.
  Closes **§9.5 B1** (odt props) + **§10.5 C2** (ODF write).
- **T4 — docx read remainder (2026-12-20).** (1) The §9.5 B1 `space_between`
  claim VERIFIED + fixed: `parse_columns` was passed w:cols' CHILDREN and scanned
  for a nested `w:cols` (never exists) → always 1-col/240-twip defaults, and read
  non-spec `count` instead of `w:num`; now reads the `w:cols` node itself
  (`@w:num`, `@w:space` twips, `w:col` widths) — probe: space_between 36.0
  (=720 twips/20, was 12.0). (2) Section splitting: `build_document_full` walks
  the body in order; a `w:p` whose direct `w:pPr` holds `w:sectPr` terminates the
  current section (break para = last para of the section it closes); trailing
  body-level sectPr closes the last; per-section ordinal ids (ordinal 0
  byte-identical to history); single-section docs take the old path (no churn).
  Inspect surface needed no change; no schema bump. Writer round-trip limit
  (multi-section → write collapses) recorded, out of scope (§14.5) —
  **retracted 2026-12-27**: did not reproduce (report 04 §6 #1; see §14.5).
  Closes **§9.5 B1** (section breaks + space_between).
- **T5 — pptx chart read remainder (2026-12-20).** All four B4 items landed:
  (1) strRef titles — cached strRef now reads cache text (was `""`); no-cache
  keeps honest `""` + new `title_ref` (raw `c:f` link); (2)
  `multi_level_categories` (`Vec<Vec<String>>` per `c:lvl`; `categories` keeps
  level 1); (3) `orphan_charts[]` (deck-level; unparseable orphan = hard refusal
  INV-2); (4) embedded-workbook parse — reuses the crate's own `parse_opc` +
  `read_xlsx` on `ppt/embeddings/*.xlsx` → `{part_uri, sheets[],
  referenced_cells[]}` (every `c:f` collected, ranges expanded, absent cell =
  honest null; unparseable wb = field omitted + soft OOX-W-201, chart never
  refused). New additive IR (`title_ref`/`embedded_workbook`/
  `multi_level_categories`/`orphan_charts` + `ChartEmbeddedWorkbook`/
  `ChartEmbeddedCell`); no schema bump; charts row stays ReadWrite (rationale
  updated, not strengthened). Probe: charts-pptx-002 — all 5 charts carry
  embedded_workbook, cells match openpyxl ground truth. Closes **§9.5 B4** +
  **§11.4 #5** (embedded workbook).
- **T6 — pptx read remainder (2026-12-20).** (1) Placeholder `type` for typed
  `<p:ph @type>` — honest omission for typeless ph, never python-pptx's
  OBJECT/idx=0 library defaults (the audit's feared `Layout.placeholders`
  blocker dissolved: python-pptx reads the shape's own `@type`, no inheritance);
  (2) `<a:br>` → additive `line_break:true` run + flat text carries `\n` (flat
  path + chart-title rich text still don't carry a:br — §14.5); (3) deck-level
  `masters[]` surface block (name/part_uri/layouts) — multi-master-pptx-001 →
  2 masters (11+1 layouts) matching python-pptx `len(slide_masters)`. Additive
  IR; no schema bump; capability comment-only rationale updates; no golden
  re-bless. Closes **§9.5 B2** + **§11.4 #5**.
- **T7 — xlsx autofilter criteria WRITE + the two §9.5 B3 decisions
  (2026-12-20/21).** `SetAutoFilter` gains additive `filter_columns`
  (openpyxl `add_filter_column` model); writer emits ECMA CT_FilterColumn;
  supplied list REPLACES existing `<filterColumn>` children (empty = clear),
  sortState/extLst survive; new code **OOX-E-099** (dup `col_id` / empty
  `values` / `col_id` outside span, validated pre-mutation); reader descends
  into the `<filters>` wrapper. The two §9.5 B3 read-remainder items are
  DOCUMENTED not changed (raw-SST `cached_value`; split colour convention) —
  grounded record **§12**. `customFilters`/`top10` still not writable (§14.5).
  Closes **§10.5 C6** + records **§9.5 B3** decisions.
- **T8 — docx write remainder (2026-12-21).** (1) pPr schema-position fix:
  `set_list_props`/`set_style_ext` now create `w:pPr` as FIRST child of `w:p`
  (CT_P) with schema-ordered pPr/rPr children. (2) ST_Shd `shading_pattern`:
  full 38-value ECMA enumeration validated pre-mutation, invalid refuses
  OOX-E-089 (reused) — the lead independently verified the whitelist against
  `wml.xsd`; the subagent correctly caught that the task prompt's example values
  (darkHorizontal/darkVertical/…) are MS-DOC Ipat names, NOT valid ST_Shd.
  (3) vMerge split: `docx_split_cell` routes vMerge cells to
  `split_cell_vertical` (maximal consecutive run by GRID column, two-phase
  collect-then-mutate); unmerged+unspanned still refuses OOX-E-088. Closes
  **§10.5 C1** (pPr position + shading) + **§10.5 C4 / §8.5 A7** (vMerge
  split). `set_cell_props` tcPr child-order still append-order (§14.5).
- **T9 — pptx write remainder C5 (2026-12-21).** (1) Bullets:
  `PptxSetParagraphProps` + `bullet_char` (→ `<a:buChar>`, one-char validated) /
  `bullet_none`; schema choice-group semantics (one replaces the group),
  conflict refuses OOX-E-096, written at PPR_ORDER slot. (2) Table-cell
  paragraph addressing: + `table_row`/`table_col` (together; half-address
  refuses) on `PptxSetParagraphProps`, single code path; graphicFrame-without-
  cell-address still refuses OOX-E-096 (working addressed path, not a loosened
  refusal). (3) Bare-table frame-ext: the prompt's premise ("python-pptx
  tolerates missing xfrm") was DISPROVEN — the lead independently confirmed
  python-pptx 1.0.2 raises InvalidXmlError on frame-geometry r/w; ECMA requires
  `xfrm` minOccurs=1 → honest OOX-E-095 refusal on col_widths/row_heights for
  bare tables (styleId/firstRow/bandRow still work; no xfrm fabricated). Kept
  as-is: add-time default tableStyleId, negative-width refusal (deliberate,
  §14.4). Closes **§10.5 C5**. Read surface still lacks bullet fields (§14.5).
- **T10 — pptx hyperlink READ surface (2026-12-21).** The §10.5 C3 read-side
  gap: the pptx reader parses run `<a:hlinkClick r:id>` (SlideLinkScope
  resolves slide rels); external rel → URL verbatim (python-pptx parity),
  internal jump → package part URI (xlsx-W7c/docx convention), unresolvable rid
  → `{rid, target:None}` (honest). Additive IR `PptxRun.hyperlink:
  Option<Hyperlink>` (reuses the docx/xlsx struct); surface `runs[].hyperlink`
  emit-what-is-set. Capability pptx `hyperlinks` **Write → ReadWrite** +
  both-direction guard (`pptx_read_hyperlinks`). No schema bump. Closes
  **§10.5 C3** read-side. Table-cell hyperlinks not surfaced (§14.5).
- **T11 — chart-type refusal audit, §10.5 C7a/b (2026-12-21).** DOCUMENT-ONLY
  outcome (grounded record **§13**): the accepted-32 / refused-41 split is
  parity-consistent in both directions against python-pptx 1.0.2 creatability
  (ground truth 29 creatable / 44 NotImplementedError, all `type_match=True`;
  under-delivery ∅; over-acceptance = the 3 documented area3D read-only
  exceptions; every refusal sole code OOX-E-098; split identity
  accepted(32) = creatable(29) ∪ area3D(3)). The lead independently re-ran the
  full 73-member sweep and direct-CLI-probed both sides. No code/test/
  capability-row change. Open note kept: the refusal oracle is
  create-capability-only; the read-based criterion stays §10.5-open (§14.5).

### 14.3 Gate trajectory (measured)

Baseline verified by the lead 2026-12-20 (post-Wave-D): workspace lib
**2 927 / 0 / 2**, pyoracle **248**. Per-task trajectory (lib / pyoracle):

| task | workspace lib | pyoracle | note |
|---|---|---|---|
| baseline | 2 927 | 248 | post-Wave-D |
| T1 | 2 927 | 248 | CLI-only (+5 CLI all-targets) |
| T2 | 2 931 | 248 | odf create fix + 4 tests |
| T3 | 2 960 | 251 | ODF core props (+29 lib, +3 oracles) |
| T4 | 2 963 | 258 | docx read (+3 lib, +7 oracles) |
| T5 | 2 968 | 263 | chart read (+5 lib, +5 oracles) |
| T6 | 2 971 | 267 | pptx read (+3 lib, +4 oracles) |
| T7 | 2 972 | 268 | autofilter write (+1 lib, +1 oracle) |
| T8 | 2 982 | 272 | docx write (+10 lib, +4 oracles) |
| T9 | 2 984 | 276 | pptx write (+2 lib, +4 oracles) |
| T10 | 2 986 | 277 | hyperlink read (+2 lib, +1 oracle) |
| T11 | — | — | docs-only (no code change; gates not re-run per outcome rules) |

Honest note: during T9 verification ONE transient workspace-lib flake was
observed (fail=1); the five subsequent runs were clean and it did not reproduce
— no code or test change was made in response; recorded here per the tranche's
honest-reporting rule rather than dropped. The lead's final post-doc-sync gate
re-run (2026-12-21) observed one more transient of the same class: the first
`cargo test --workspace --lib --no-fail-fast` reported `-p engines --lib` as a
failed target; the isolated re-run passed 354/0 and the full suite re-run was
green (workspace lib exit 0) — non-reproducing; the engines suite spawns real
external engines (pandoc/chromium/typst/poppler), so load-sensitive flakes are
plausible. No code change made in response.

Final doc-sync measurement (2026-12-21, this section's companion run — all
freshly measured, not copied):

| Gate | Result |
|------|--------|
| `cargo test --workspace --lib --no-fail-fast` | **2 986 pass / 0 fail / 2 ignored** |
| `cargo test --workspace --all-targets --no-fail-fast` | **3 616 pass / 0 fail / 3 ignored** |
| `cargo test -p adapters-ooxml --no-fail-fast` | **957 pass / 0 fail** |
| `cargo test -p stichos --no-fail-fast` | **212 pass / 0 fail / 1 ignored** |
| `cargo test -p adapters-odf --no-fail-fast` | **513 pass / 0 fail** |
| `cargo test -p adapters-pdf --no-fail-fast` | **207 pass / 0 fail / 2 ignored** (unchanged — the tranche did not touch PDF) |
| `cargo test -p stichos-core --all-targets` | **754 pass / 0 fail** (lib 751 + diag_registry 3) |
| `cargo test -p stichos-mcp --lib` | **93 pass / 0 fail** |
| `cargo test -p adapters-ooxfuzz --all-targets` | **226 pass / 0 fail** |
| `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` | clean |
| `bash tools/check-deps.sh` | exit 0 |
| `bash tools/parity_gate.sh` (NORMAL run, no `STICHOS_BIN` override) | **9/9 PASS** — capability-matrix two-way projection **87 ↔ 87** |
| `STICHOS_BIN=target/debug/stichos python3 -m pytest harness/pyoracle -q` | **277 passed** |
| `STICHOS_BIN=target/debug/stichos bash goldens/parity/run_goldens.sh --check` | **12/12 match**, no drift |

(Note: the gp-core crate's package name is `stichos-core` — `cargo test -p gp-core`
does not match; the task-plan shorthand referred to the `crates/gp-core` directory.)

### 14.4 Explicitly NOT executed (deliberate, with reasons)

Recorded, not done — each item was weighed during planning and excluded on
purpose:

1. **§11.4 #1 D3 runner-green** — owner-only: the tree is uncommitted (repo
   convention), so CI cannot have run; local simulation is the evidence.
2. **§11.4 #8 commit/tag/publish 0.3.0** — owner-only (repo convention).
3. **§11.4 #4 D1 exclusions** — policy: odfpy is GPL-banned (stdlib-only
   doctrine) and the `delete` legacy wire's honesty path is the C10 refusal,
   not a load assertion.
4. **§10.5 C8 frozen evaluator semantics** — C15 is a frozen contract
   (additive-only rule): multi-cell/cross-sheet/constant named ranges,
   external workbook refs, ODF-native refs, the `eval_sum` swallow, and the
   GP-F-030/031 mojibake dash all stay frozen.
5. **§11.4 #5 `&amp;` entity-handling contract difference** — flagged for the
   owner, not changed (pre-existing `xml.rs` policy).
6. **§10.5 C5 negative widths refused** — deliberate honesty deviation from
   python-pptx (kept).
7. **§10.5 C5 add-time default tableStyleId** — deliberate (kept).
8. **§9.5 B1 GP-W-317 e2e** — needs a live MCP server; unit + registry
   coverage stands. **Closable 2026-12-26:** the docx re-audit e2e-verified
   the invalid-detail degradation live — MCP `inspect_document` with an
   invalid detail degrades with a `GP-W-317` warning (report 04 §2.4 + §5 #6;
   workplan §3.5.8).
9. **§9.5 B3 VML drawing parts** — legacy display encoding (recorded
   decision; comments read from `commentsN.xml` only).
10. **§10.5 C7 `justLow`** — accepted though it postdates the transitional
    schema (recorded).

### 14.5 Out-of-scope observations flagged for future waves

Surfaced during the tranche; deliberately not acted on (scope or risk):

- **`set_cell_props` tcPr child-order still append-order** (T8) — the pPr
  schema-position fix covered `w:p`/pPr/rPr only; tcPr children are still
  appended, not schema-ordered.
- **pptx read surface lacks bullet fields** (T9) — buChar/buNone are now
  writable but the read surface does not surface bullets back (T5/T6 scope did
  not include them).
- **Table-cell hyperlinks not surfaced** (T10) — the flat `PptxTable.rows` IR
  carries no run nodes; `hlinkHover` is also unparsed (no IR / python-pptx
  accessor), and there are no tagged-tree run nodes for table cells.
- **Empty-spreadsheet ods create → zero IR sheets** (T2 side effect) — honest
  consequence of dropping the `number-columns-repeated` phantom path; a
  consumer expecting ≥1 sheet from an empty-sheet template gets none.
- **xlsx `customFilters` / `top10` not writable** (T7) — the openpyxl
  `add_filter_column` multi-select model is the parity target; the reader
  parses `dateGroupItem` but the writer does not emit it.
- **Chart refusal oracle is create-capability-only** (T11) — the §10.5 caveat
  that a looser READ-based criterion could admit more of the 41 refused types
  stays open.
- **Multi-section docx write collapses sections** (T4) — the reader now
  splits sections, but the writer's round-trip does not preserve them.
  **RETRACTED 2026-12-27** (re-verification): did not reproduce — six write
  paths on multi.docx (add_paragraph, set_section_props, edit-sugar text
  replace, --direct apply, create-as-revisions, plain edit) ALL preserve
  **3 sections** with correct start types + text (python-docx read-back each
  time); the lead independently reproduced `add_paragraph --direct` →
  3 sections + types survive. Evidence:
  `docs/alignment-audits/04-reverify-docx-2026-12-26.md` §6 #1 + workplan
  §3.5.4. Kept as a historical record.
- **`<a:br>` absent from the flat-text and chart-title rich-text paths** (T6) —
  the run-level `line_break` flag landed; the two flat projections still drop
  it.

### 14.6 Doc-sync (the tranche's closing task)

- **This section** — the grounded record for T1–T11 (§§14.1–14.5).
- **`docs/contracts/C7.md`** — the §11.4 #6 version drift reconciled: header
  Version 1.7.0 → **1.9.0** (the doc's own Versioning convention: the surface
  version is the max across tools' `schema_version`; current max =
  `inspect_document` 1.9.0), Status line extended with the missing post-M6
  additive revisions (v1.7.0 W7, v1.8.0 W8, v1.9.0 audit Wave B — all grounded
  in `crates/mcp/src/spec.rs` comments + CHANGELOG), tool matrix completed with
  the eight rows it lacked — the one pre-M6 miss (`add_comment` v1.3.0 P4-14)
  plus the post-M6 revisions (`validate_package` v1.6.0 T1.4, `create_document`
  patch bump v1.2.1, `redact_region`/`list_form_fields`/`fill_form_field` v1.7.0
  W7, `script_tool` v1.8.0 W8, `inspect_document` v1.9.0 audit Wave B) —
  Frozen-section list extended, and a dated reconciliation note added. No
  versions invented.
- **`AGENTS.md`** — Current-status refreshed with 2026-12-21 measured figures
  (prior figures kept as explicitly superseded history); new
  remaining-tasks-tranche status bullet pointing here.
- **`CHANGELOG.md`** — tranche bullets added under the [0.3.0] Unreleased
  section (T7's existing bullet kept).
- **`docs/lib-parity-plan.md`** — §18 session-log entry pointing here.
- **`docs/support-matrix.md`** — NOT hand-edited (gate-generated); verified
  current via a NORMAL `tools/parity_gate.sh` run (no `STICHOS_BIN` override):
  **9/9 PASS** — capability-matrix two-way projection **87 ↔ 87** exact,
  capability guards + both op-coverage nets green, debug build + pyoracle
  **277** green, duplicate-part scan clean (162 zip blobs of 174). The matrix
  projection is consistent; no drift to fix.

Nothing committed (repo convention): baseline `27ff953` + the whole Waves
A–D + tranche body sits uncommitted in the working tree.
