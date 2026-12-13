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

**Order:** A1 → (A2 ∥ A3 ∥ A4) → A5 ∥ A6 ∥ A7 ∥ A8 ∥ A9 ∥ A10. A1 first: it establishes the
diagnostic discipline every other task's tests depend on. A2/A3/A4 touch disjoint files.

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

### Wave B — read/analysis surface parity (V13, the cross-cutting major)

**Order:** B1 ∥ B3 → B2 (needs A8) → B4 → B5 (needs A4, B4).

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| B1 | L | docx inspect emission: paragraph text + per-para style, run text + run props (bold/italic/size/color/font), table cell text, section props (margins/orientation/page size), core props, header/footer text — behind the EXISTING detail levels (`detail=full`/`feature`); `summary` stays < 500 tokens (C14 budget gate) | Acceptance: `inspect --detail=full` surfaces all of the above on the corpus docx; budget gate green; guard test. 👤 OD2 first (design: detail levels vs CSV export). |
| B2 | L | pptx inspect emission: run-level fonts/colors, paragraph structure, placeholder idx/type, slide→layout link, table grid (col widths, tableStyleId), notes text, core props, slide-size VALUES in correct units (needs A8), text content | Acceptance: skill scenario S1 (analyze a deck) fully satisfiable from inspect output alone. |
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
- **OD2 — read-surface budget design (blocks B1/B2; open).** The C14 context-budget envelope is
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
  - **Decision needed:** option choice; whether `detail=full` responses default-cap; whether CSV
    export is a flag on `inspect` or a new verb (new verb = C7 minor + spec.rs TOOLS bump).
- **OD3 — ID-addressing normalisation (V15/V4 companion; open).** Two addressing schemes coexist:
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
  - **Decision needed:** option; and whether cell-ref sugar (`"A1"`, optionally `"Sheet1!A1"`)
    becomes the documented canonical xlsx addressing form.
- **OD4 — P0 commit of the W10 tree: IN PROGRESS 2026-12-13** (owner-directed; lands as the
  0.3.0 feature commit + a separate docs commit for this audit).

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
