# stichos ↔ python-docx / openpyxl / python-pptx — re-verification verdict & workplan

**Date:** 2026-12-27. **Supersedes:** §1 of `docs/alignment-audit-2026-12-13.md` ("Alignment is NOT
fully achieved") — that verdict no longer holds in its original form.

**Question:** did the alignment track (W1–W10 + audit Waves A–D + remaining-tasks tranche T1–T11,
finished 2026-12-21) achieve functional alignment with **python-docx 1.2.0**, **openpyxl 3.1.5**,
and **python-pptx 1.0.2** for Office document **analysis (read)**, **creation**, and **editing**?

**Method:** (1) lead re-ran every repo gate on the current dirty tree; (2) three sequential
independent re-verification audits — one per library — re-testing every blocker/major finding of
the 2026-12-13 audit against the fresh `target/debug/stichos` binary with live probes and
python-lib read-backs, plus a new-gap sweep (reports: `docs/alignment-audits/04-reverify-docx-2026-12-26.md`,
`05-reverify-xlsx-2026-12-27.md`, `06-reverify-pptx-2026-12-27.md`); (3) the lead independently
re-verified the four highest-impact findings with its own probes/code reads (marked **lead ✓**).

---

## 1. Verdict

**Blocker-level alignment is achieved for all three libraries — zero blockers remain.**
Every blocker and corruption-class major from the 2026-12-13 audit re-tested as **fixed** with
python-lib loadability evidence. What remains is a bounded set of majors (mostly honesty-of-surface
and read-surface completions), a **new cross-cutting honesty class not in the original audit**, and
minors. Full library parity (the "everything python-docx/openpyxl/python-pptx can do" reading) is
**not yet 100%**; the gap list below is the authoritative remainder.

| Format | Analysis (read) | Creation | Editing | Re-audit tally |
|---|---|---|---|---|
| python-docx 1.2.0 | achieved-with-limits (B1 surface verified end-to-end; comment author/text still absent) | **achieved** | achieved-with-limits (all 16 W3 ops + C1/C2/C4 round-trip; zero blockers) | 9 still-open gaps (1 major carried, 1 major-narrow, 1 major-ish minor, 6 minors) |
| openpyxl 3.1.5 | achieved-with-limits (B3 surface verified; no cell data-type field; charts/images/pivots invisible) | **achieved** | achieved-with-limits (BLOCKER V1 dead — shared-string workbook loads; zero blockers) | 13 still-open gaps (2 new majors, 1 carried major, 10 minors/limited) |
| python-pptx 1.0.2 | achieved-with-limits (43/43 read probes pass; §14.5 items confirmed open) | achieved-with-limits (2026 BLOCKER V2 dead — created deck deep-walk loads, validate clean) | achieved-with-limits (every re-tested op works; honest refusals; zip dedup-clean) | 13 still-open gaps (2 new majors, 2 carried moderates, 9 minors) |

### Gates re-measured 2026-12-26/27 (lead, dirty tree, debug binary no-op-build-fresh)

| Gate | Result |
|---|---|
| `cargo test --workspace --lib --no-fail-fast` | **2 986 pass / 0 fail / 2 ignored** (8 crates: 497+226+569+196+354+751+300+93) — matches AGENTS.md |
| `bash tools/parity_gate.sh` | **9/9 PASS** (matrix 87↔87, 3 capability guards, 2 op-coverage nets, pyoracle **277**, dup-part scan clean) |
| `bash goldens/parity/run_goldens.sh --check` | **12/12 match** |
| `cargo fmt --check` / `cargo clippy --all-targets -- -D warnings` / `tools/check-deps.sh` | clean |
| Surface counts | 25 CLI verbs ✓ / 27 MCP tools ✓ (live) / schema 1.9.0 |
| Spot suites run by the re-auditors | capability_guard 4/4 · xlsx_write_correctness 57/57 · pptx_write_correctness 36/0 · pptx_w5_shape_table_text 42/0 · pyoracle `-k docx` 52/0, `-k xlsx` 55/0, `-k pptx` 89/0 · `parity_formula.sh --ci` PASS (246 formula tests) |

---

## 2. Fixed-defect record (re-verified 2026-12-26/27)

Every blocker/major from `docs/alignment-audit-2026-12-13.md` §2 re-tested as fixed (evidence in
the three reverify reports, §2 of each):

- **V1 (xlsx shared-string corruption, the xlsx BLOCKER)** — `set_cell_value` on hand-built
  `t="s"` workbooks: openpyxl loads, shared `<si>` preserved, `uniqueCount` bumped. FIXED (A2).
- **V2 (pptx create unloadable, the pptx BLOCKER)** — created decks load in python-pptx
  deep-walk, `validate` ok/0 problems, correct rels namespace, sldSz, clrMap scheme values,
  ×12700 EMU geometry; `--template` carries 11 layouts + rels. FIXED (A3).
- **V3 (docx comment-add dead)** — works on BOTH surfaces incl. comments-part creation and real
  byte persistence (MCP verified over stdio). FIXED (A4).
- **V4 (systemic silent-accept)** — failed/no-op routes now report honest refusals
  (`OOX-E-002/081/094…`, exit-1 unknown-op); 5 refusal classes re-verified. FIXED (A1) — but see
  H1/H2 below: a **new sibling class** exists (unknown payload fields, MCP op-encoding drop).
- **V5 (set_cell_rich second `<is>`)** / **V6 (workbook-protection crash)** / **V7 (destructive
  set_cell_style)** — all FIXED with openpyxl read-backs.
- **V8 (docx_split_cell no-op)** — genuinely unmerges (4 tc, 0 gridSpan; vMerge split too). FIXED (A7).
- **V9 (pptx geometry 72× shrink)** — bbox/round-trip in correct units. FIXED (A8).
- **V10 (track_insert schema-invalid)** — `w:ins` carries id/author/date. FIXED (A9).
- **V11 (pptx charts Read overstated)** — full chart data read incl. scatter xVal + embedded-workbook
  cells. FIXED (B4).
- **V12 (chart-slide delete cascade)** — precise cascade, no orphans, validate clean. FIXED (C7 window).
- **V13 (structure-only read surface)** — B1/B2/B3 verified: paragraph text/style, run text+props,
  cell text grids, sections (+T4 `space_between`), core props, header/footer text, comments
  (xlsx: author+text), sheet states/tabColor, rich runs, per-cell styles, placeholder idx+type,
  slide→layout link, table grids/styleId, notes, slide-size in pt, theme, masters, hyperlinks;
  pagination cap + `--export`; `summary` 208–223 tokens (C14 gate intact). FIXED.
- **V14 (core properties)** — read+write ×6 formats; `create --creator/--title/--subject/…`
  survive the docx path (C2). FIXED.
- **V15 (id-addressing)** — both schemes work on xlsx; unknown ids refuse OOX-E-081. FIXED (A11/OD3-B).
- **Wave C feature gaps** — docx para props/sections/style delete, xlsx CF/DV/autofilter-criteria
  write (OOX-E-099), pptx table props/bullets/rich-run/hyperlink RW, chart CREATE (32
  python-pptx-creatable types; 41 refusals OOX-E-098 re-audited two-directionally) all re-verified.
- **"Beyond the libraries"** — chart/drawing/media/VBA byte-identical through edits (E8), C15
  formula evaluation (246 tests), tracked revisions/journal/diff/revert. Still true.

---

## 3. Remaining gaps (ranked inventory)

Severity: **MAJOR** = parity gap or honesty defect on a mainstream path · **MODERATE** · **minor**.
Evidence: `04-…-docx…` = docs/alignment-audits/04-reverify-docx-2026-12-26.md, likewise 05/06.

### 3.1 Systemic honesty class (cross-format; the re-verification's headline finding)

| ID | Sev | Finding | Evidence |
|----|-----|---------|----------|
| H1 | **MAJOR** | **Unknown payload fields silently swallowed.** A misspelled/extra key in an op payload is silently ignored; the op applies partially with `accepted=true` and no diagnostic naming the dropped key. Confirmed on docx (`docx_set_cell_props{shading_fill}` — lead ✓ live: width applied, shading lost, only unrelated OOX-W-027 warnings), xlsx (`set_cell_style{numfmt}`, `add_sheet{posn}`, `sort_range{descendingg}`, `set_workbook_protection{lock_structure}`, `set_auto_filter` spec-level, mixed `set_core_props{author}`), pptx (`pptx_add_shape{widht_pt}` → shape written without width, `set_slide_notes`, `add_table`, `add_chart`). Not vulnerable: missing required fields (hard serde error), unknown op variant (hard error + 89-variant list), all-unknown `set_core_props` (OOX-E-090). Root cause: serde default ignores unknown fields; no `deny_unknown_fields` discipline on `PatchOp` variants. | reports 04 §new-①, 05 §new, 06 N3; lead probe 2026-12-26 |
| H2 | **MAJOR** | **MCP `apply_patch` silently drops object-typed ops.** `crates/cli/src/main.rs:2056–2058` (`filter_map(|v| v.as_str())`) discards any `ops` entry that is a JSON object instead of a string → empty op list → `accepted=true`, output written, `changed_parts=[]`, nothing applied — verified live on pptx and docx. The only non-erroneous ops encoding applies nothing (INV-2 violation, worst class found). | report 06 N1; lead code read 2026-12-27 |
| H3 | MODERATE | **Refusals exit 0.** `apply`/`edit` refusal paths exit 0 in BOTH JSON and plain mode (only serde errors exit 1). Contract gap for automation. | reports 04 new-②, 05, 06 N4 |
| H4 | minor | Preview undercounts: MCP `edit_cell`/`edit_text` dry-run preview says "would modify 0 parts" for a real 1-part change; persists correctly with `dry_run:false`. | reports 05, 06 N2-half |
| H5 | minor | Refused previews emit ~6 KB of `byte_diffs` (noise); `script` echoes `operations_used: 1000000` (max-ops echo, all formats). | reports 04 new-③, 05, 06 N9 |
| H6 | minor | MCP `dry_run` handler default `true` (`main.rs:2061`) vs `spec.rs:249` "default false" doc contradiction. | report 06 N8 |

**Status update (Wave E, 2026-12-27):** H1 closed by E1 (GP-E-012 strict
whitelist validation at every op-parse site — top-level keys only); H2 closed by
E2 (dual ops encoding, hard-error on junk — never dropped; C7 apply_patch
v1.6.1); H3 closed by E3 (apply/edit refusals exit 1 in both modes); H4 + H5
closed by E4 (truthful previews; `byte_diffs` suppressed on refusals; real
`operations_used`); H6 closed by E2 (spec.rs corrected to default true per D27).
Details + evidence: the §4 Wave E execution record.

### 3.2 DOCX

| ID | Sev | Finding | Evidence |
|----|-----|---------|----------|
| D1 | MAJOR (carried) | Element `delete` op policy-refused (GP-E-002); xml_patch is the only delete route. Recorded deliberate (C10 policy / §14.4 #3); parity-neutral vs python-docx (which has no native delete either) but it remains the widest edit gap in practice. Owner decision: keep deliberate + document, or land a scoped element-delete route. **CLOSED by G8 (2026-12-28): OD7 resolved — generic `delete` reclassified (policy DeletePart→MacroPartWrite); docx paragraph/table element-delete lands (positional `para:N`/`run:N`/`table:N` + IR ids) with python-docx read-back; DeletePart (package-level) + TrackDelete still refuse GP-E-002; capability row `element_delete` (matrix 91→92); the pptx generic-delete corruption route now refuses OOX-E-080 — §4 Wave G record.** | report 04 gap-1 |
| D2 | MAJOR-narrow | Comment READ: author/text absent from every shipped surface (IR `alt_text` at docx.rs:2750 never emitted; only count + `comment:0` kind). **lead ✓ live** (python-docx comment → inspect --detail=full: author and body both absent). Matrix comments-row rationale ("feature-node reads with author") overstates. **CLOSED by F1 (2026-12-27): `surface.docx.comments[]` author+text(+date/initials) under `--detail full`; matrix rationale + `--styles` help fixed — §4 Wave F record.** | report 04 gap-2; lead probe 2026-12-26 |
| D3 | major-ish minor | Table style: no op field (`patch.rs:843-849`); `add_table{style}` silently ignored (an H1 instance); `assign_style` on tables refuses honestly; xml_patch is the workaround. **CLOSED by G5 (2026-12-28): `docx_add_table{style}` writes schema-ordered `w:tblStyle` (first tblPr child, new CT_TBLPR_CHILD_ORDER table); `assign_style` on tables routes to tblStyle; python-docx reads "Table Grid" — §4 Wave G record.** **G5b amendment (2026-12-30): the style VALUE now resolves against `word/styles.xml` at write time (styleId verbatim, style `w:name` → that style's styleId, unknown → refuses `OOX-E-103`) — the original G5 oracle was styleId-only.** | report 04 gap-3 |
| D4 | minor set | `replace_text` `old` unvalidated (patch.rs:1971); run-prop write coverage 4/27 vs python-docx Font ~30; `docx_set_table_cell` plain-text only (no runs payload); tcPr child-order append-only (`shd,vAlign,tcW` ≠ ECMA — §14.5 item CONFIRMED reproducing); footnote READ never parsed (write side fine); comment timestamp fixed `2026-01-01`; revisions "in <orig>" message. **Partial (2026-12-28): `old` validation lands (G5 — mismatch refuses GP-E-013; equality rule; empty `old` = unconditional set), runs payload lands (G5 — `docx_set_table_cell{runs}`), run-props 4/27→9/27 (G6 — strike/highlight/vertAlign/smallCaps; OOX-E-102 value refusals). **B1 (2026-12-30, workplan 2026-12-30): run-props 9/27→27/27** — the remaining 18 python-docx 1.2.0 Font data props landed on `set_run_props` (underline/color/caps/…; 16 tri-state bools Some(true) bare element / Some(false) `w:val="0"`, python-docx `_set_bool_prop` parity; `underline`/`color` pre-validated, OOX-E-102 — see the B1 row in `docs/alignment-workplan-2026-12-30.md`); the "~18 Font props" open item is CLOSED. Still open after the B-smalls (2026-12-31, workplan 2026-12-30) — the four named items are CLOSED, not open: **B2 tcPr child-order CLOSED** (`docx_set_cell_props` routes every tcPr child through the shared `tcpr_set_child` slot router + `CT_TCPR_CHILD_ORDER`; python-docx reload shows `[tcW, shd, tcMar, vAlign]` per ECMA CT_TcPrBase — the §14.5 memory listing was wrong, the repo table was right; LibreOffice load unchanged; out-of-scope note: `create.rs` `build_table_xml` writes `w:tblCellMar` inside `w:tcPr` — flagged, not fixed here), **B3 footnote READ CLOSED** (reader parses `word/footnotes.xml` → IR `Footnote` `note_type`/`reference_id` → `surface.docx.footnotes[]` complete and unpaginated; python-docx 1.2.0 has NO footnotes API, so the oracle is the fixture XML itself), **both B4 halves CLOSED** (`docx_add_comment{date}` validated W3CDTF → OOX-E-089 refusal, deterministic 2026-01-01 default documented; revisions accept/reject stderr names the sidecar + "input file untouched"). B4 out-of-scope pre-existing finding, recorded here not fixed: `revisions accept --all` under the default policy is policy-denied (GP-E-002) yet the CLI still exits 0, prints "0 revision(s) accepted", and writes an EMPTY 0-byte sidecar (no `--allow-all` flag exists) — an honest-refusal defect of the CLI wrapper, separate from the message reword. — §4 Wave G record.** | report 04 gaps 4–9 |
| D5 | minor set (new) | No ops for python-docx-creatable: `Table.alignment/autofit/table_direction`, `_Cell.add_table` (nested tables), `ParagraphFormat.tab_stops`, `Run.add_tab`, rich comment content. **Partial (2026-12-31): `ParagraphFormat.tab_stops` + `Run.add_tab` CLOSED by B7 (workplan 2026-12-30) — `docx_set_para_props{tab_stops}` (set-valued `w:tabs`, ST_TabJc-validated, OOX-E-089 refusals) + `'\t'` in run text → `<w:tab/>`; see the B7 row. The rest remain open (B5/B6/B8).** **CLOSED (2026-12-31): the remaining three CLOSED by B5/B6/B8 (workplan 2026-12-30) — `docx_set_table_props` (jc/tblLayout/bidiVisual at the ECMA CT_TblPr slots, exact python-docx 1.2.0 wire forms, vocabulary refusals OOX-E-089), `docx_add_nested_table` (real `w:tbl` inside the target `w:tc` + the python-docx trailing-paragraph serialization; whole-tree addressing for ALL table ops; nested-in-nested refuses OOX-E-106; `inspect --ids` now covers cell contents so the nested table is id-addressable) and `docx_add_comment{runs}` (rich-run payload replacing `text`, empty-runs refuses OOX-E-101; python-docx exposes `Comment.text` only, formatting ground truth is the comments-part XML). The five D5 items are all closed; see the B5/B6/B8 rows in the workplan.** | report 04 new-④ |

### 3.3 XLSX

| ID | Sev | Finding | Evidence |
|----|-----|---------|----------|
| X1 | MAJOR (new) | Rich-inlineStr cells: `set_cell_value` replaces only the FIRST run's text → value ≠ requested ("VIA-ID-A1 red plain"). **CLOSED by G1 (2026-12-28): a value-typed op on a rich inlineStr cell rewrites the whole `<is>` as a single run (ConvertToInlineStr route); openpyxl `rich_text=True` read-back equals the request — §4 Wave G record.** | report 05 gap-1 |
| X2 | MAJOR (carried G5) | Charts/images/pivots/external-links/workbook-protection invisible to the read surface (preservation-only); no capability rows claim them honestly. **Charts/images CLOSED by F3a (xlsx `charts`/`images` Read rows + reader surfaces); pivots/external-links honest-absent `None` rows F3b; workbook-protection READ still open (X4) — §4 Wave F record.** | report 05 gap-3 |
| X3 | minor-carried | `customFilters`/`top10` not writable (§14.5 item CONFIRMED still open; openpyxl `add_filter_column` multi-select model is the parity target). **CLOSED by G4 (2026-12-28): `set_auto_filter` gains customFilters (+`and`) / top10 operands (one criterion kind per column, CT_FilterColumn choice), the F2 read surface projects them, malformed refusals OOX-E-099; openpyxl read-back probes — §4 Wave G record.** | report 05 gap-8 |
| X4 | minor set | OOX-W-032 fallback warning never reaches CLI JSON (mechanism now `finish_structural`, xlsx_writer.rs:7092 — old citation stale); page-setup write subset; sheet-protection password plaintext; no cell data-type field (serial datetimes/string bools); wb-protection read; external links; named-style create; comment-sugar asymmetry; autofilter criteria not projected on any read surface. **Partial: cell data-type field + autofilter-criteria read surface CLOSED by F2 (2026-12-27) — §4 Wave F record; the other sub-items open.** | report 05 gaps 4–13 |

### 3.4 PPTX

| ID | Sev | Finding | Evidence |
|----|-----|---------|----------|
| P1 | MAJOR (new) | Generic text edit can't address ANY inspect-emitted pptx id: `replace_text`/MCP `edit_text` → OOX-E-081 for BOTH id systems (surface + tagged-tree), while docx works; preview undercounts. Workarounds (`pptx_add_run_text`/`set_slide_text`) DO resolve ids. **CLOSED by G2 (2026-12-28): mirrored reader-id index wired into the pptx replace_text route — both id systems resolve (python-pptx read-back); the preview undercount was the id-resolution failure itself (post-E4 previews are truthful); a latent pptx span write-loss fixed; ids resolving to non-text-carrier targets refuse OOX-E-100 (corruption guard) — §4 Wave G record.** | report 06 N2 |
| P2 | MODERATE (carried G12) | Same-batch ordinal→part-name mis-target: duplicate+move "4" silently moved the wrong slide; the suggested fallback warning never landed. | report 06 N5 |
| P3 | minor (new) | `create` silently drops IR slide `notes` (create_pptx.rs:528). **CLOSED by G3 (2026-12-28): create emits notesSlide parts (the edit path's encoding reused); python-pptx `notes_slide` read-back probes (multi-line exact) — §4 Wave G record.** | report 06 N6 |
| P4 | minor (new) | `create --template` doesn't carry `tableStyles.xml`, contradicting the module doc (template_carryover.rs:18). **CLOSED by G3 (2026-12-28): template carry now includes `tableStyles.xml` (presentation-rels pickup + closure + dangling/uncarried-target refusals ENG-E-034 + CT coverage); module doc rewritten to match — §4 Wave G record.** | report 06 N7 |
| P5 | minor set | CSV/TSV silently 0 rows for pptx; placeholder inherited geometry + rotation + crop not readable; scatter/bubble wire requires explicit `"categories": []`; cell merge/split still has no op. **Partial: inherited geometry + rotation + crop read CLOSED by F4 (2026-12-27) — §4 Wave F record; CSV/TSV, scatter/bubble wire, cell merge/split open.** | report 06 N9–N13 |
| P6 | minor set (new) | python-pptx-creatable with no stichos equivalent (unclaimed): freeform builder, connector create/connect, `add_ole_object`, movie bytes/poster frames; group children flattened with no container node. **RESOLVED honest-absent per OD6 (owner, 2026-12-28): G7 not implemented — the rationale in §4 OD6 is adopted as the decision record (niche APIs; media/embedding corruption risk; tagged-tree contract churn; honesty doctrine) — §4 Wave G record.** | report 06 new-findings |

### 3.5 Doc-sync (all verified by the re-auditors)

1. `docs/support-matrix.md` Test Counts table stale (2 960/251 from 12-20 vs AGENTS' 2 986/277
   from 12-21; matrix rows themselves gate-green — only the test-count section drifts).
2. `template_carryover.rs:18` module doc claims table styles carry — they don't (P4).
3. `spec.rs:249` `dry_run` "default false" vs handler default true (H6).
   **Closed by E2 (2026-12-27)** — spec.rs now documents "default true —
   preview; pass dry_run:false to commit" (the handler was right per D27/C14;
   the spec text was wrong).
4. §14.5 "multi-section docx write collapses sections" did **NOT reproduce** — 6 write paths
   (create-as-revisions, set_section_props, edit sugar, --direct…) preserved 3 sections/types;
   **lead ✓ independently reproduced one path** (add_paragraph --direct → 3 sections + types
   survive). Retract the observation with evidence.
5. Matrix DOCX comments-row rationale overstates the shipped read surface (D2); `inspect --styles`
   help still claims docProps for docx (absent; only via `--detail full`).
   **Closed by F1 (2026-12-27)** — the rationale is now true (the F1 read
   surface ships author+text) and the help text is corrected.
6. §12.4 G12 citation stale (executor.rs → `finish_structural`, xlsx_writer.rs:7092).
7. The 2026-12-13 audit files' superseded GAP rows (R24/R11/R12/R5/R6/R34 xlsx; G-tally pptx) —
   the reverify reports record the supersessions; add reader-flag notes to the originals.
8. §14.4 #8 (GP-W-317 e2e "untested") is now closable — the pptx re-audit e2e-verified the
   invalid-detail degradation live.
   **(Erratum 2026-12-29, Wave H1): the evidence is in report 04 (docx) §2.4 + §5 #6 + §6 #4,
   NOT the pptx re-audit — report 06 contains no GP-W-317/invalid-detail probe (zero grep
   matches). The §14.4 #8 note added by H1 cites report 04.**

### 3.6 Owner-only (unchanged)

- P0/§14.4: **commit the dirty tree** (the whole tranche + this re-verification is uncommitted);
  tag/publish 0.3.0 (`v0.2.2` last published); D3 runner-green (CI on a real runner).

---

## 4. Workplan

Conventions per `docs/remaining-work.md`: each subtask scoped to one ~200k-token subagent session;
sizes **S** ≈ single file/<50 LoC, **M** ≈ 2–4 files, **L** ≈ crate-spanning (split before
delegating); 👤 = owner. Sequencing: **E1 first** (it defines the payload-honesty discipline every
later task's tests rely on), then E2∥E3∥E4, then F/G waves (disjoint, any order), H last in each
session that touches docs. Subagents never commit.

### Wave E — honesty hardening (the new systemic class)

**Status 2026-12-27: all four tasks (E1–E4) EXECUTED and lead-verified — see the
execution record below the table. Nothing committed (repo convention).**

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| E1 | L | **Strict op-payload validation (H1).** For every `PatchOp` variant: reject unknown payload keys with `accepted=false` + a new registry code (e.g. `OOX-E-100 "unknown field '<name>' in op '<variant>'"`) naming BOTH the key and the variant; implement via a pre-parse whitelist pass over `serde_json::Value` (generated from the enum definitions — one table, all 89 variants) rather than `deny_unknown_fields` per-variant (untagged enum breaks that), so the same check guards CLI apply/edit AND MCP apply_patch AND Rhai `script` payloads. Extend `diag_gate` + registry. | Every misspelled-key probe from reports 04/05/06 (≥12 routes across docx/xlsx/pptx) refuses with the named-field diagnostic; valid ops unaffected (2 986-lib + pyoracle stay green); new unit tests per format family + one pyoracle probe per format. |
| E2 | S | **MCP `apply_patch` ops encoding (H2).** main.rs:2051–2058: serialize object entries (`v.to_string()`) instead of dropping them, and/or hard-error on non-string non-object entries; align the tool schema description; record the chosen contract in C7 + spec.rs. Acceptance alternative: refuse object entries with a type error — pick one, document it. Plus fix the `dry_run` default/doc contradiction (H6). | Object-typed ops APPLY (or refuse with a named type error — never silently vanish); `changed_parts` truthful; MCP test asserting a real change lands; spec/doc contradiction closed. |
| E3 | S | **Refusal exit codes (H3).** `apply`/`edit` refusals exit non-zero (1) in both plain and JSON mode; document the contract (`--json` callers get `error` payload + exit 1). | CLI tests assert exit codes for ≥3 refusal classes per mode; serde errors keep exit 1; help/docs note the contract. |
| E4 | S | **Preview/echo hygiene (H4/H5).** MCP `edit_cell`/`edit_text` preview counts reflect the real change; refused previews cap/omit `byte_diffs`; `script` echoes the actual queued-op count instead of the max. | CLI/MCP tests asserting truthful counts; byte_diffs absent-or-capped on refusals; `operations_used` real. |

**Wave E execution record (2026-12-27).** One subagent per task, lead-verified
between tasks (gates re-run by the lead, plus live probes); nothing committed.

- **E1 (H1) — strict op-payload validation.** New `gp_core::patch_payload`
  module: `OP_PAYLOAD_WHITELIST` — one entry per `PatchOp` variant (**81**
  variants, not this plan's 89 — counted three independent ways),
  `parse_ops_strict()` (pre-parse whitelist pass; an unknown top-level payload
  key refuses the WHOLE batch atomically), `OpsError::{UnknownFields,
  Malformed}`. New registry code **GP-E-012** — message `unknown field
  '<name>' in op '<variant>'`, naming BOTH key and variant — NOT this plan's
  suggested OOX-E-100: the check is format-neutral (it guards OOXML *and* ODF
  ops alike) and lives in gp-core, where the GP- prefix is the established
  convention (GP-E-002 = patch failure); GP-E-012 was the next free number.
  Drift guard: a test parses the `PatchOp` enum source and compares BOTH
  directions against the table (variant count pinned at 81) — adding a
  variant/field without a table update fails CI. Wired at the two parse sites
  covering every surface: `apply_tool.rs` (CLI `apply` + MCP `apply_patch`;
  refusal = envelope `accepted:false` + GP-E-012 diagnostics, fail-fast before
  the document read, no output file, no journal) and `script.rs` (Rhai
  `apply_patch` with doc; `[GP-E-012]`-prefixed Rhai error + a registered
  script diagnostic). **Scope limit: TOP-LEVEL keys only** — nested payload
  objects (`set_cell_rich` runs, `xml_patch` attrs, …) are deliberately not
  key-checked. All 14 recorded misspelling probes from reports 04/05/06 refuse
  naming key+variant (CLI integration tests `patch_payload_e1.rs` + 3 pyoracle
  probes `test_payload_strict.py`); valid ops unaffected; ZERO pre-existing
  payloads in corpus/goldens/pyoracle needed fixing.
- **E2 (H2 + H6) — MCP `apply_patch` ops encoding.** `extract_apply_patch_ops`
  (main.rs): object entries normalize as-is; string entries must parse to an
  object; any other entry type hard-errors naming the index and JSON type —
  nothing is ever dropped; both accepted forms flow through `parse_ops_strict`
  (GP-E-012 refusals included). Stdio e2e test (`mcp_apply_patch_e2.rs`)
  proves a real change lands (object AND string forms), junk refuses at the
  JSON-RPC level, and GP-E-012 flows through MCP. Contract recorded in
  `docs/contracts/C7.md` + spec.rs: apply_patch schema_version **1.6.0 →
  1.6.1** (additive patch per C7 rules; surface version stays 1.9.0). **H6
  resolved by fixing the SPEC, not the handler**: dry_run now documented
  "default true — preview; pass dry_run:false to commit" — D27/C14 already
  recorded the true default (the handler was right; the spec text was wrong).
  `ops` ParamType stays StringArray (historical wire type; object acceptance
  is additive leniency — rationale comment in spec.rs).
- **E3 (H3) — refusal exit codes.** `cmd_apply`/`cmd_edit` exit **1** on
  refusal (predicate: `status=="error"` or `success`/`accepted` explicitly
  false; a missing key is not a refusal) in BOTH plain and JSON modes; stdout
  envelopes unchanged; clap help on both verbs documents the contract. 10
  integration tests (`refusal_exit_codes_e3.rs`): 3 refusal classes × 2 verbs
  × 2 modes + 4 non-regression. Fallout fixed: `cli_tests.rs` + pyoracle
  `_apply_expect_reject` / `_run_edit_comment` expectations 0 → 1. Note: the
  PDF write-back refusal's registry code is **PDF-E-001** (GP-I-005 appears in
  message text only). Scope was apply/edit per plan — other envelope-printing
  verbs (create/script/validate/finish/review/form/annots/revisions) were NOT
  audited for the same class (open, see the NOT-completed list below).
- **E4 (H4 + H5) — preview/echo hygiene.** (a) **Truthful dry-run**: the OOXML
  executor's dry-run branch now runs the SAME real in-memory pipeline a commit
  runs (verified side-effect-free: no fs/journal/ContentStore writes; both
  sinks gated upstream in apply_tool) and reports real `changed_parts` +
  GP-I-001 in the registry-template form ("Dry-run: N ops would modify M
  parts"); the minimal-IR preview (`execute_dry_run*`) and apply_tool's
  dry-run-only `ir_diff` overlay are REMOVED (preview `ir_diff` is null in
  both modes — the overlay was the fake signal; the real path never fills it).
  **Deliberate semantic flip**: a would-refuse op now refuses IN the preview
  (accepted=false + real refusal diagnostics → E3's exit-1 predicate fires);
  E3/p606/xml_patch_w8 test expectations updated accordingly. ODF previews
  were already truthful (the ODF executor ignores dry_run — real pipeline,
  writes gated upstream; no GP-I-001 by design) — verified live and pinned by
  a test, no change. The gp-core base executor's own dry-run path was left
  as-is (nearly unreachable from the apply flows; future-wave candidate).
  (b) Refusal envelopes carry `byte_diffs: []` (key kept for shape stability;
  the ~6KB part-hash token noise on refusals is gone). (c) `script`
  `operations_used` is now the REAL queued-op count (counter in the script doc
  state, incremented at doc-API queue time + per `apply_patch` host-call op;
  the legacy no-doc stub counts a lenient parse, 0 if unparseable) — it used
  to echo the 1 000 000 max-ops cap. 4 acceptance tests (`preview_truth_e4.rs`,
  incl. the MCP `edit_cell` dry-run — the original H4 finding) + 6 script
  counter unit tests.
- **Verification (lead, per task + final battery):** workspace lib 2 986 →
  **3 005 / 0 fail / 2 ignored** (gp-core 751→768, mcp 93→94, adapters-ooxml
  lib 569→570; all-targets adapters-ooxml **958/0**); cli package 212 →
  **237 / 0 / 1**; pyoracle 277 → **280**; `parity_gate.sh` **9/9 PASS**;
  goldens **12/12 match** (no re-bless); fmt / clippy `--all-targets -D
  warnings` / `check-deps.sh` clean throughout. Lead live probes: GP-E-012
  refusal envelope (CLI + MCP stdio, key AND variant named), object/string/
  junk ops encodings over stdio, truthful preview ("1 ops would modify **1**
  parts" + real `changed_parts`), would-refuse preview exit 1 + empty
  `byte_diffs`, exit codes for GP-E-012 / OOX-E-081 / CLI-E-001 in both modes,
  `operations_used: 2` for a 2-op script.
- **NOT completed in Wave E (honest list):** nested-payload key validation
  (top-level only — documented scope limit); the refusal-exit-code audit of
  verbs other than apply/edit; the gp-core base executor's near-unreachable
  dry-run path; Wave F/G/H entirely (read-surface completions, edit/creation
  parity remainders, doc-sync — CHANGELOG + AGENTS.md current-status counts
  still say 2 986/277 and are stale until H2; support-matrix test-count
  refresh §3.5.1 still open); commit/tag/publish (owner-only, OD5). Probe
  artifacts: `/tmp/opencode/wave-e-probes/` (ephemeral).

### Wave F — read-surface completions

**Status 2026-12-27: all four tasks (F1–F4; F3 executed as the plan's
F3a/F3b split) EXECUTED and lead-verified — see the execution record below
the table. Nothing committed (repo convention).**

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| F1 | S | **docx comment author/text emission (D2).** Emit the IR `alt_text` (docx.rs:2750) author+text into the comment feature nodes under `detail=full`; fix the matrix comments-row rationale + `inspect --styles` help (doc-sync 3.5.5). | python-docx-authored comment → inspect surfaces author + text; matrix rationale true; help text corrected. |
| F2 | M | **xlsx read remainder (X1-adjacent + X4).** Cell data-type field (serial-datetime → typed value; string-bool), autofilter criteria projected on the read surface. | openpyxl-authored datetime/bool/autofilter workbook → inspect surfaces typed values + criteria; guards extended. |
| F3 | L | **xlsx charts/images/pivots read surface (X2).** Capability rows `charts`/`images` → Read (pptx charts-read precedent); reader surfaces chart type/series/categories/values, image presence/dims; pivot/external-link honest-absent rows (None) if not read. Split F3a (charts+images) / F3b (pivot/external-link honesty rows) if needed. | openpyxl-authored chart/image workbook → inspect surfaces data; matrix rows true; guards both directions. |
| F4 | M | **pptx read remainder (§14.5 + P5).** Bullet fields (buChar/buNone) read-back; table-cell hyperlinks surfaced; placeholder inherited geometry, rotation, crop readable. | python-pptx-authored deck with bullets/cell-links/rotated-cropped shapes → inspect surfaces all; §14.5 items closed. |

**Wave F execution record (2026-12-27).** One subagent per task, run strictly
one at a time, lead-verified between tasks (gates re-run by the lead plus
independent live probes); nothing committed (repo convention). F3 was
executed as the plan-allowed F3a/F3b split (two sequential subagent runs).

- **F1 (D2) — docx comment author/text.** New `comments[]` block in
  `surface.docx` under `--detail full` (crates/cli/src/inspect.rs): one entry
  per comment `{id, comment_id, author, text}` plus `date`/`initials`
  emit-what-is-set; emitted only when comments exist (summary path +
  comment-free docs byte-unchanged — C14 intact; odt gets the block for free
  via the shared builder). CAPABILITIES docx `comments`-row rationale +
  support-matrix prose resynced to describe the shipped surface (rows stay
  87); `inspect --styles` help corrected (docProps surfaces via `--detail
  full`, not `--styles` — doc-sync §3.5.5 closed). Tests: +1
  `inspect_surface_b1`, +1 `docx_read_surfacing`, `docx_read_comments`
  capability-guard probe extended (feature nodes AND IR author+text), new
  pyoracle `test_read_surface_f1.py` (2 python-docx 1.2.0 probes). Deliberate
  scope call: feature-node `alt_text` left author-only (no shipped surface
  emits it; the surface block is the user-visible fix).
- **F2 (X4 subset) — xlsx cell data types + autofilter criteria.**
  `SheetCell` gains `data_type` + `typed_value` (serde-additive) with an
  openpyxl-parity mapping: `from_excel`+`isoformat` port (1899-12-30 epoch,
  +1-day compensation for 0<serial<60, ms rounding with day carry, 1904 epoch
  via `<workbookPr @date1904>`, out-of-range serials → `typed_value` absent);
  date detection = openpyxl heuristic port (built-ins 14–22/45–47 only —
  parity over ECMA ideal, documented); `"b"` → real JSON bool; `"e"`/`"f"`
  faithful; non-date numFmt stays `"n"` (no fabricated types). Sheet-level
  `auto_filter` block on `surface.xlsx` projects the already-parsed
  filterColumn criteria (multi-select `<filters>` wrapper included);
  customFilters/top10 honestly absent (Wave G4). No new capability row (B3
  read-fidelity precedent; matrix stays 87); no tagged-tree nodes (golden
  stability). **5 xlsx goldens IDs-only re-blessed** (B3 §9.4.3 precedent;
  lead-verified: 15 changed lines across 5 files, ZERO non-`id` lines).
  Documented divergences: out-of-range serial stays `"d"` without
  `typed_value` (openpyxl downgrades to `'e'`); empty cell → `data_type`
  None. Tests: 6 xlsx unit + 5 CLI (`inspect_surface_f2.rs`) + 4 pyoracle.
- **F3a (X2) — xlsx charts + images read.** New `XlsxChart`/`XlsxImage` IR +
  `Spreadsheet.charts`/`orphan_charts`/`images`; the xlsx chart ML is
  format-identical to pptx's, so `pptx::parse_chart_part` is reused
  (`pub(crate)`; `is_chart_elem` relaxed to accept the prefix-less
  default-namespace XML openpyxl authors — acceptance widened only). Walk:
  sheet rels → drawing rels → chart/`<xdr:pic>` parts; anchor cells derived
  from drawing anchors; image dims via PNG IHDR **and** JPEG SOF (other
  formats → honest `None`); orphan chart parts surfaced (pptx precedent,
  unparseable = hard refusal); `OOX-W-024` soft warnings + `OOX-R031` info
  diag. Capability rows xlsx `charts`/`images` → **Read** (no write route;
  edits preserve parts byte-identically — live-verified); matrix 87→**89**.
  Guards: `xlsx_read_charts`/`xlsx_read_images` on a synthetic package (no
  corpus xlsx chart/image fixture exists); 4 pyoracle oracles (chart-cache
  injection pattern; Pillow cross-check).
- **F3b (X2) — pivot/external-link honest-absent rows.** xlsx `pivots` +
  `external_links` → `FeatureState::None` rows (preservation-only: parts ride
  edits byte-identically; no reader, no write route; the rows exist so the
  matrix truthfully claims nothing); capability.rs `None`-semantics note
  updated (now "No docx/pptx row claims None"); matrix 89→**91**. Guard:
  negative half automatic (None rows register no probes); positive half new
  `xlsx_none_pivot_external_link_preservation` — synthetic workbook carrying
  pivotCacheDefinition + externalLink parts reads cleanly with the features
  unsurfaced, and a cell edit preserves every part byte-identically (E8
  guarantee proven). No pyoracle probe (Rust guards only — see NOT-completed).
- **F4 (P5/§14.5) — pptx read remainder.** (a) Bullets: per-paragraph
  `bullet_char` (verbatim buChar), `bullet_autonum_type`, `bullet_size_pct`
  (÷1000), `bullet_none` (explicit buNone — distinct from key absence =
  unspecified/inherited). (b) Table-cell hyperlinks: new
  `PptxTable.cell_paragraphs` → `table.cells[row][col][]` with run
  hyperlinks (cell runs already shared the hyperlink-parsing path; the
  flat-strings IR dropped them — now surfaced; flat `rows` unchanged).
  (c) Rotation `<a:xfrm @rot>` ÷60 000 (sp/cxnSp/pic; python-pptx
  `shape.rotation` parity) + picture crop `<a:srcRect>` ÷100 000 mirroring
  the W5 write representation (write→read round-trip test); `None` when
  absent, never python-pptx's implicit 0.0. (d) Placeholder inherited
  geometry: full slide→layout→master chain resolution with `geometry_source`
  provenance (exact EMU÷12700 parity vs python-pptx on the default-template
  title); the idx-0-vs-idx-less title pair resolves via type **uniqueness**
  in the layout (never fabricating an idx; ambiguous types honestly stop).
  Two real defects found+fixed en route: blipFill is a sibling of `spPr`
  (parse looked inside it — caught by the round-trip test); the title-matcher
  refinement above. Capability `picture_crop` Write→**ReadWrite** (row count
  stays 91) + placeholders-row rationale resync. Tests: capability_guard
  **6/6** (new crop read probe, extended hyperlink/placeholder probes,
  `f4_picture_crop_write_read_round_trip`), 4 CLI (`inspect_surface_f4.rs`),
  5 pyoracle (python-pptx 1.0.2 cross-checks). Doctrine-driven divergences
  kept + oraclared: typeless layout ph never folds to master BODY; bare
  `<p:ph/>` never matches.
- **Verification (lead, per task + final battery):** live probes re-run by
  the lead for every task (comment author/text; typed cells + autofilter
  criteria; charts/images blocks; all four F4 surfaces; summary paths stay
  surface-free). Final battery: workspace lib 3 005 → **3 012 / 0 / 2**;
  adapters-ooxml all-targets 959 → **968 / 0**; cli all-targets 238 →
  **247 / 0 / 1**; pyoracle 282 → **295**; `parity_gate.sh` **9/9 PASS**
  (matrix **91↔91** two-way green — 87 at Wave-E close, +2 F3a, +2 F3b);
  goldens **12/12 match** (STICHOS_BIN=target/debug/stichos — the release
  binary is stale, Dec 13, pre-Wave E); fmt / clippy `--all-targets -D
  warnings` / `check-deps.sh` clean. The F2 golden re-bless was independently
  verified IDs-only by the lead.
- **NOT completed in Wave F (honest list):**
  - F1: feature-node `alt_text` still author-only (surface block is the fix);
    comment-body tables/lists not emitted (paragraph texts only); pre-existing
    `Document.comments` string-keyed ordering quirk untouched (10+ comments
    order lexicographically).
  - F2: customFilters/top10 parsing (→ G4); no capability row (deliberate);
    ODF cell typing not attempted; the two documented openpyxl divergences.
  - F3a: no write routes (Read by design); pictures inside group shapes /
    blipFills unparsed; dims PNG/JPEG only; orphan *media* parts unsurfaced;
    `absoluteAnchor` → no anchor cell; series-level `<c:f>` refs unsurfaced
    (parity bar = pptx B4); no corpus xlsx chart/image fixture (synthetic
    guard package instead).
  - F3b: no pyoracle probe (cheap to add); readers/write routes explicitly
    out of scope; workbook-protection READ (X4 minor) untouched.
  - F4: `hlinkHover` unparsed (parity-neutral); pic off/ext position/size
    unsurfaced (golden-drift avoidance); graphicFrame (chart) geometry
    absent (N11 partial); master-stage placeholder match is first-type-match,
    not uniqueness-gated (flagged for a future wave).
  - Wave-level: Wave G (G1–G8) and Wave H (H1/H2) NOT executed — CHANGELOG +
    AGENTS.md current-status counts and the support-matrix Test Counts section
    still carry pre-Wave-F numbers (2 986/277 era) until H; commit/tag/publish
    owner-only (OD5). Probe artifacts: `/tmp/opencode/wave-f-probes/`
    (ephemeral).

### Wave G — edit/creation parity remainders

**Status 2026-12-28: G1–G6 + G8 EXECUTED and lead-verified; G7 honest-absent
per OD6 (owner decision, resolved before the wave started) — see the execution
record below the table. Nothing committed (repo convention).**

| Task | Size | Scope | Deliverable / acceptance |
|---|---|---|---|
| G1 | S | **xlsx rich-inlineStr `set_cell_value` (X1).** Replace the whole `<is>` content with a single requested run (or refuse honestly when the cell carries runs and the op is value-typed). | openpyxl `rich_text=True` read-back equals the requested value; pyoracle probe. |
| G2 | M | **pptx text-edit id resolution (P1).** Wire the mirrored reader-id index (docx/ODF/xlsx precedent) into the pptx `replace_text` path so inspect-emitted ids (both systems) resolve; fix the preview undercount. | `replace_text` on an inspect-emitted pptx id applies + python-pptx read-back; unknown ids still refuse OOX-E-081. |
| G3 | S | **pptx create remainder (P3/P4).** Emit IR slide notes on create (create_pptx.rs:528); carry `tableStyles.xml` on `--template` or fix the module doc (template_carryover.rs:18). | Created deck exposes notes to python-pptx; template carry matches the doc (or doc fixed). |
| G4 | S | **xlsx customFilters/top10 write (X3/§14.5).** openpyxl `add_filter_column` model as parity target: multi-select + top10 operands on `set_auto_filter`. | openpyxl read-back of filter columns incl. top10; OOX-E-099 malformed refusals; §14.5 item closed. |
| G5 | M | **docx table style + cell runs (D3/D4).** `style` field on `docx_add_table` (tblStyle written); `assign_style` on tables routes to tblStyle (or keeps honest refusal + documents); optional `runs` payload on `docx_set_table_cell`; `replace_text` `old` validation. | python-docx reads "Table Grid" after add_table{style}; rich cell runs read back; old-text mismatch refuses. |
| G6 | M | **docx run-prop extension (D4).** strike/highlight/sub-superscript/small-caps at op level (mirror the T8 pPr fix discipline). | python-docx reads the extended props; pyoracle probe; matrix rationale unchanged (write-only row). |
| G7 | L | **pptx python-pptx-creatable remainder (P6)** — owner decision on scope: connector create/connect, freeform builder, OLE object, movie/poster frame, group container node. Split per feature; each needs reader+writer+guard+oracle. | Each feature: python-pptx read-back e2e; capability row/guard updated; refusals for the unclaimed ones stay honest. |
| G8 | M | **Scoped element-delete op (D1) — DECIDED 2026-12-27 (owner): land it.** Replace the blanket C10 DeletePart policy refusal with element-scoped delete ops (docx paragraphs/tables first — python-docx has no native delete either, so this lands BEYOND parity and is documented as such), keeping DeletePart (package-level part removal) policy-denied as today. New ops + writer routes + capability rows/guards + pyoracle read-backs + refusal tests for genuinely undele-able targets. pptx/xlsx already have element deletes (`pptx_delete_shape`/`pptx_delete_slide`, `delete_rows`/`delete_cols`/`delete_sheet`) — audit their honesty while here. | `delete` of a docx paragraph/table applies with python-docx read-back; DeletePart still refuses; capability rows + guard arms; gap-registry delete entries (real_corpus_apply.rs:2150-2155) retired. |

**Wave G execution record (2026-12-28).** One subagent per task, run strictly
one at a time, lead-verified between tasks (gates re-run by the lead plus
independent live probes written by the lead); nothing committed (repo
convention). G7 was NOT executed — OD6 resolved honest-absent by the owner
before the wave started. Two defects found DURING verification were fixed by
follow-up runs of the owning task's subagent (the G2 corruption guard; the
G6 rich-run rPr ordering), both lead-verified.

- **G1 (X1) — xlsx rich-inlineStr `set_cell_value`.** A value-typed op on a
  rich inlineStr cell now rewrites the WHOLE `<is>` as a single plain run via
  the existing A3 `ConvertToInlineStr` structural route (was: first-text-span
  splice leaving stale runs); plain inlineStr cells keep the byte-identical
  in-place splice. openpyxl `rich_text=True` read-back equals the request
  (pyoracle probe; the read-back is a plain `str` post-fix — the cell is now
  plain inlineStr). 3 unit tests incl. edge cases (style attr preserved,
  formula/missing-`<is>` cells).
- **G2 (P1) — pptx text-edit id resolution.** Root cause: TWO stacked
  defects. (a) The span route resolved only physical XML `id`/`w:id` attrs,
  while inspect emits reader-minted content-anchored hashes — fixed by wiring
  the mirrored reader-id index (docx/ODF/xlsx precedent) into the pptx
  `replace_text` route: BOTH id systems resolve (surface IR id + tagged-tree
  `shape_derived_id`, via IR-element ordinal ↔ spTree ordinal; slide-level
  ids honestly refuse — not text-editable). (b) A latent WRITE-LOSS bug: the
  pptx writer's step-5 gate re-serialized only DIRTY documents, so every
  matched span mutation reported `changed_parts` while writing the ORIGINAL
  bytes — fixed (gate widened to dirty-or-modified; untouched parts stay
  byte-identical, zip-hash verified). The preview undercount was the
  id-resolution failure itself (post-E4 previews are truthful; pinned by a
  CLI test sourcing ids from `inspect` itself). **Lead probe then caught a
  CORRUPTION-CLASS defect:** ids resolving to NON-text-carrying targets (e.g.
  an empty `placeholder:title`) injected raw text at shape level
  (`</p:txBody>ALPHA</p:sp>` — schema-invalid, silently ignored by
  python-pptx). Follow-up run fixed it: both resolution stages now guard via
  `node_has_text_carrier` (exact mirror of the span walker — cannot
  over/under-refuse) and refuse **OOX-E-100** (new code; the element WAS
  found — deliberately distinct from OOX-E-081); physical-id matches
  (cNvPr) get the same guard. The follow-up also confirmed the SAME hazard
  LIVE in docx (physical-id → raw text into `commentRangeStart`) — fixed
  centrally in G5 sub-task 4. Insert/TrackInsert/Delete/TrackDelete do NOT
  share the text-injection surface (node insert/remove mutations).
- **G3 (P3/P4) — pptx create remainder.** (a) Create emits notesSlide parts
  for IR slide notes — the edit path's `build_notes_slide_bytes` reused (one
  encoding, no divergent copy), sequential part numbering over notes-bearing
  slides, slide-rel + back-rel + CT wiring, empty-string notes emit nothing
  (round-trip exact: reader maps empty notes back to `None`); python-pptx
  `notes_slide` read-back probes (multi-line exact). (b) P4 resolved by
  CARRYING `tableStyles.xml` (the workplan's option 1): template
  presentation-rels pickup + closure set + dangling/uncarried-target
  refusals (ENG-E-034, same honesty policy as the BFS) + CT coverage; the
  module doc (template_carryover.rs:18) rewritten to match — the doc is now
  TRUE. No notesMaster emitted (python-pptx reads notes without one; the
  edit path uses the same policy — flagged for maximal-realism future work).
- **G4 (X3) — xlsx customFilters/top10 write.** `set_auto_filter`
  filter-column specs gain `custom_filters` (+`custom_filters_and`) and
  `top10` operands; the three criterion kinds (values/custom_filters/top10)
  are MUTUALLY EXCLUSIVE per column (CT_FilterColumn xsd:choice); openpyxl
  3.1.5 emission shapes verified by live experiment, not guessed; malformed
  operands refuse OOX-E-099 (existing code — registry description extended,
  no new number: no criterion kind, >1 kind, empty list, empty `val`,
  unknown operator (6-value ST_FilterOperator whitelist), >2 conditions,
  `top10.val ≤ 0`); the F2 read surface projects the new kinds (additive,
  emit-what-is-set). No new top-level op keys → GP-E-012 whitelist
  unchanged (drift guard green); nested-key leniency inside condition
  objects is E1's documented scope limit. 5 Rust tests + 3 pyoracle probes;
  openpyxl read-back + refusal legs verified live by the lead.
- **G5 (D3/D4 + discovered defect) — docx table style, cell runs, old-
  validation, carrier guard.** (1) `docx_add_table{style}` writes
  schema-ordered `w:tblStyle` (new CT_TBLPR_CHILD_ORDER table, T8
  discipline; python-docx reads "Table Grid"; style existence unvalidated —
  mirrors the paragraph-style policy); `assign_style` on tables routes to
  tblStyle. (2) `docx_set_table_cell{runs}` accepts the W3 `RichRun` shape
  (no divergent encoding; present+non-empty REPLACES `content`, tcPr kept;
  empty list refuses **OOX-E-101** — new code); ODF refuses `runs` ODF-E-022
  honestly. (3) `replace_text` `old` validation: EQUALITY rule against the
  element's reader-computed current text; empty `old` = unconditional set
  (revision_writer diff-to-ops + corpus sweeps + pyoracle probes rely on
  it); mismatch refuses **GP-E-013** (new code, format-neutral GP family)
  at the gp-core IR path AND both docx/pptx writer routes; whole-text-replace
  semantics preserved (NOT substring — that's a cross-codebase change out of
  scope); xlsx route deliberately untouched (~unreachable — see NOT-completed).
  (4) The docx non-text-carrier corruption vector (G2 follow-up's live
  confirmation: physical-id → raw text into `commentRangeStart`/bookmarks)
  fixed CENTRALLY in `span_mut.rs`: the raw-injection fallback now refuses
  OOX-E-100 naming the element (legit `w:p`/`w:r` creation branches
  preserved — empty-paragraph text set still works via `para:N`, verified
  live); a SECOND latent bug fixed en route: `apply_mut_recursive` swallowed
  the inner error via `.ok()` (downgrading refusals to generic OOX-E-002 —
  INV-2 misreport); real diagnostics now propagate. New whitelisted fields
  (table `style`, cell `runs`) added to OP_PAYLOAD_WHITELIST (drift guard
  green; variant count stays 81). **G5b amendment (2026-12-30): the
  table-style value now resolves against `word/styles.xml` at write time —
  a `w:styleId` match is used verbatim, a style `w:name` match (the
  python-docx NAME form, `"Table Grid"`) writes that style's styleId, and
  anything else refuses OOX-E-103 (new code) instead of writing a
  dangling reference python-docx silently reads back as "Normal Table" —
  both `docx_add_table{style}` and table-target `assign_style` (the
  paragraph-style policy is unchanged); the original G5 oracle only
  exercised the styleId form, and a name-form read-back probe closes that
  gap.**
- **G6 (D4) — docx run-prop extension.** `RunProperties` gains
  `strike`/`small_caps` (set-only, the bold/italic pattern), `highlight`
  (the 16-value python-docx-1.2.0-compatible ST_Highlight subset; ECMA
  `"none"` deliberately EXCLUDED — python-docx raises reading it back),
  `vert_align` (ONE field — the CT_RPr schema choice; a superscript+
  subscript conflict is structurally unrepresentable); unknown values refuse
  **OOX-E-102** (new code) pre-mutation in both the docx route and the
  gp-core IR path; ODF refuses ODF-E-022 when ANY G6 field is set (no
  partial application). rPr ordering: the existing `CT_RPR_CHILD_ORDER`
  table (C1) was CONSOLIDATED — `span_mut::rpr_rank` now delegates to it
  (the old hand-rolled table had NO `highlight` entry — a highlight would
  have trailed the rPr, schema-invalid); G6 writes follow T8 discipline
  (insert-only-if-absent for bools, value-upsert-in-place for value
  carriers). Run-prop coverage 4/27 → 9/27. **Follow-up run (lead-accepted):
  fixed the rich-run rPr ORDER defect the task itself discovered** —
  `build_rich_run` (W3 `docx_add_paragraph{runs}` + G5 cell-runs path),
  legacy `build_style_element` (set_style), and create's `build_run_xml`
  emitted rPr children in WRITE order (schema-invalid — the C1 defect
  class); all three now stable-rank-sort over the shared table; the rest of
  the rPr emitters audited and left untouched with reasons (set_style_ext
  already C1-fixed; span_mut already ordered; note_ref single-child;
  comment/revision writers emit no rPr).
- **G7 — honest-absent (OD6, owner).** NOT implemented; the workplan's
  rationale stands as the decision record (niche APIs; OLE/movie/poster
  corruption-class risk — V2's lesson; tagged-tree contract churn; the
  honesty doctrine prefers unclaimed minors over overclaimed rows). The
  features remain unclaimed and the matrix claims nothing false.
- **G8 (D1/OD7) — scoped element-delete.** NO new op variant: the generic
  `PatchOp::Delete` wire was reclassified in the C10 policy gate
  (DeletePart → MacroPartWrite — the W5-element-op classification; the
  default policy denies only DeletePart + ExternalRelAdd), so docx
  paragraph/table deletes now apply (positional `para:N`/`run:N` + NEW
  `table:N`, plus content-anchored IR ids). **DeletePart stays
  policy-denied** (GP-E-002 — pinned in c10 contract tests + a CLI probe)
  and **TrackDelete stays denied** (the revision-family wire is out of
  scope). A real writer defect was fixed en route: the pre-G8 `DeleteNode`
  arm searched the matched node's OWN children, so NO delete at depth ≥1
  ever applied (the corpus gap-registry "writer-defect" reason) — replaced
  by a parent-side recursive remover + a root-element refusal guard.
  Policies: last-block delete ALLOWED (ECMA CT_Body permits an empty block
  sequence; python-docx reads a zero-paragraph body — verified live);
  sectPr/structural targets are unaddressable by any id scheme → OOX-E-081;
  comment-range cascade NOT performed (deleting a paragraph removes its
  commentRangeStart/End with it; comments.xml untouched; orphan comments
  tolerated, not corruption — full cascade = future wave). Capability row
  `element_delete` (Write) added — matrix 91→**92** (docs/support-matrix.md
  regenerated; two-way projection 92↔92 green). Gap-registry delete entries
  40/41 retired (1 honest re-entry: `revision-empty-body-docx-001` has no
  package-unique run text to delete — the registry mechanism working as
  designed, not an open defect); `LOAD_ASSERTION_EXCLUSIONS` delete entry
  retired (list now empty; the new pyoracle test is the load oracle).
  **Audit of existing element deletes (workplan ask):** pptx/xlsx DEDICATED
  ops honest (cascade + refusal coverage enforced by the op-coverage net);
  the pptx GENERIC delete route had a corruption defect (physical id `2` →
  removed the REQUIRED `p:cNvPr` child → python-pptx-unreadable output yet
  `accepted=true`; the lightweight schema gate missed it) — fixed by
  refusing both arms **OOX-E-080** (no safe target class exists on pptx);
  DeleteSheet leaves sheet-local parts (comments/VML) orphaned but the
  post-commit OPC gate refuses the batch (OOX-E-023 — honest refusal, not
  dirty output); xlsx generic delete is honest in practice but
  structurally fragile (prefixed-attr parsing means bare-`id` matching
  never fires on real workbooks) — flagged, unchanged.
- **Verification (lead, per task + final battery):** independent live probes
  written and run by the lead for EVERY task: G1 whole-`<is>` replace (a
  malformed probe payload also confirmed GP-E-012 still fires); G2 id
  resolution + the OOX-E-100 guard repro + physical-id guard; G3 create
  notes (multi-line exact) + validate clean; G4 filter XML shapes +
  openpyxl read-back + OOX-E-099 refusal (exit 1, no output); G5 tblStyle
  first-child + "Table Grid" read-back + cell runs + GP-E-013 mismatch +
  OOX-E-101 empty-runs + OOX-E-100 commentRangeStart refusal + `para:1`
  empty-paragraph creation; G6 run-props read-back (strike/YELLOW/
  superscript/small_caps) + rPr ECMA order + OOX-E-102 refusals + rich-run
  order; G8 para+table delete read-back + GP-E-002 track_delete + OOX-E-081
  unknown id + empty-body sequence + pptx OOX-E-080 refusal. Final battery:
  workspace lib 3 012 → **3 051 / 0 / 2**; adapters-ooxml all-targets 968 →
  **1 011 / 0**; cli all-targets 247 → **251 / 0 / 1**; adapters-odf
  **514 / 0**; gp-core **775 / 0**; pyoracle 295 → **322**; `parity_gate.sh`
  **9/9 PASS** (matrix **92↔92** two-way); goldens **12/12 match — no
  re-bless all wave** (write-path changes don't touch the read-surface
  goldens); fmt / clippy `--all-targets -D warnings` / `check-deps.sh`
  clean. New registry codes this wave: **OOX-E-100** (non-text-carrier text
  edit / not-routable pptx generic delete), **OOX-E-101** (empty runs
  payload), **OOX-E-102** (unknown run-prop value), **GP-E-013**
  (replace_text old mismatch).
- **NOT completed in Wave G (honest list):**
  - G7 features (honest-absent per OD6 — owner DECISION, not a gap); the
    group-container node etc. remain unclaimed by design.
  - Run-props: ~18 python-docx Font props still unwritable (caps, color,
    complex_script, cs_bold, cs_italic, double_strike, emboss, hidden,
    imprint, math, no_proof, outline, rtl, shadow, snap_to_grid,
    spec_vanish, **underline** — RichRun carries it but RunProperties never
    did, web_hidden); set-only semantics (no unset) everywhere.
  - xlsx `replace_text` old-validation: deliberately NOT added — the route
    is ~unreachable via documented flows (SpreadsheetML cells carry `r=`
    refs, not `id=` attrs); flagged for a future wave.
  - TrackDelete / tracked-delete semantics: stays DeletePart-denied; the
    revision-family wire is a future-wave feature.
  - ODF: `delete` already routes (`plan_delete` works — confirmed by code
    read + existing pyoracle test); G6 run-prop fields refuse ODF-E-022
    honestly; ODF cell typing etc. untouched.
  - docx comment-range cascade on delete: orphan comments in comments.xml
    tolerated; full cascade future-wave.
  - DeleteSheet: sheet-local parts (comments/VML) not cascaded (the
    post-commit gate refuses honestly); formulas/defined names referencing
    a deleted sheet not rewritten (same class as the documented RenameSheet
    v1 limitation, undocumented on DeleteSheet).
  - pptx/xlsx `insert`/`replace_text`/`track_insert` share the same
    physical-id heuristic as the fixed delete family (insert-after-cNvPr /
    replace-on-cNvPr would produce the same class of invalid output the
    lightweight schema gate misses) — needs its own audit/wave; pptx
    replace_text IS guarded (G2 OOX-E-100), the insert family is not.
  - `create.rs::build_styles` Normal style: invalid `<w:ppr/>` element name
    (should be `w:pPr`) + pPr/rPr order in the static create template —
    byte-visible on every created docx; discovered by the G6 follow-up;
    its own task + golden consideration (NOT done).
  - `build_run_xml` quirk `bold: Some(false) → <w:bCs/>` (explicit-false
    bold emits complex-script bold) — preserved per ordering-fix-only
    scope; flagged.
  - Schema gate (`lint::validate_xml_schema`) doesn't model required-child
    constraints (it missed the cNvPr deletion) — lint-crate work.
  - GP-E-012 nested-payload scope limit unchanged (misspelled keys INSIDE
    nested payloads still silently ignored — the H1 class one level down;
    cross-op project, not a Wave-G item).
  - Wave H (doc-sync) NOT executed: CHANGELOG + AGENTS.md current-status
    counts and the support-matrix Test Counts section still carry
    pre-Wave-G numbers (2 986/277 era) until H; the support-matrix ROWS are
    current (92, regenerated by G8) but its test-count section drifts.
  - Commit/tag/publish (owner-only, OD5). Probe artifacts:
    `/tmp/opencode/wave-g-probes/` (ephemeral).

### Wave H — doc-sync (close of the wave that touched it)

**Status 2026-12-29: H1 + H2 EXECUTED and lead-verified — see the execution
record below the task paragraph. Docs-only wave (no code/test/matrix-row
changes); nothing committed (repo convention).**

H1 (S): support-matrix test counts refresh; §14.5 multi-section retraction (evidence: report 04 +
lead probe); G12 citation fix; template_carryover/spec.rs doc contradictions (with E2/G3);
comments-row rationale (with F1); superseded-row reader-flags on the 2026-12-13 audit files;
§14.4 #8 GP-W-317 closable note. H2 (S): CHANGELOG + AGENTS.md current-status bullet pointing at
this file and the three reverify reports.

**Wave H execution record (2026-12-29).** Two subagent runs (H1, then H2),
strictly one at a time, each lead-verified by clause-by-clause diff against a
pre-task snapshot (`/tmp/opencode/wave-h-pre/`, ephemeral); docs-only wave —
no code, tests, or generated matrix rows touched; nothing committed (repo
convention). Both subagents' outputs were accurate; the only deviations were
two lead-side corrections found during verification (below).

- **H1 — doc-sync batch.** (1) **support-matrix Test Counts refresh, after
  LIVE re-measurement** (the subagent re-ran the suites rather than trusting
  the Wave G record): workspace lib **3 051 / 0 / 2**, workspace all-targets
  **3 736 / 0 / 3** (new measurement — the old table's 3 568 was stale), MCP
  **94** (93→94 measured; corroborated by the Wave E record), pyoracle
  **322** — every figure matches the Wave G record exactly (per-crate lib
  breakdown: odf 498 · oxfuzz 226 · ooxml 607 · pdf 196 (2 ign) · engines 358
  · core 772 · lint 300 · mcp 94); section re-dated "measured 2026-12-29,
  post Wave G"; trajectory + superseded-notes extended through E/F/G; matrix
  row count sanity-checked at **92** (matrix NOT regenerated). (2) **§14.5
  multi-section bullet RETRACTED in place** (kept as a historical record with
  the retraction noted — six write paths preserve 3 sections; evidence report
  04 §6 #1 + the lead's independent `add_paragraph --direct` probe) + a
  cross-reference note at the T4 record (~line 1294). (3) **G12 reader-flag**
  added after the 02-openpyxl.md §4 table: the "EXEC:604-607" citation is
  stale (the A1 carry now exists at `executor.rs:475/617/759`; the
  warning-drop mechanism is now locatable at `local_diags`
  `xlsx_writer.rs:870-905` + `finish_structural` `xlsx_writer.rs:7092-7103`,
  Errors only); the row itself untouched. (4) **Supersession banners** (rows
  not rewritten): 02-openpyxl.md §1a (R5/R6/R11/R12/R24/R34 → fixed by Waves
  A–D, re-tested fixed in report 05 §2/§2.8), 03-python-pptx.md §5 (ranked
  list + §6 verdict deductions → report 06), and — a sound judgment call by
  the subagent, accepted — 01-python-docx.md (the docx file HAS an analogous
  tally: §1 tally + §4 list + §5 verdict → report 04; §3.5.7 had named only
  the xlsx rows + pptx G-tally). (5) **§14.4 #8 GP-W-317 marked closable**
  (e2e-verified live degradation). (6) **Verify-only checks — all
  consistent, no edits needed:** `template_carryover.rs` module doc truthful
  (G3; note: the file lives at `crates/engines/src/`, the P4 citation names
  no crate), `spec.rs` dry_run "default true — preview; pass dry_run:false to
  commit" + guard test (E2), matrix comments-row rationale true +
  `inspect --styles` help corrected (F1).
- **Lead corrections during H1 verification (the only deviations):** (a)
  **§3.5.8 erratum** — the subagent correctly flagged that this workplan
  attributed the GP-W-317 e2e evidence to "the pptx re-audit"; the evidence
  is actually in report **04** (docx) §2.4 + §5 #6 + §6 #4, and report 06
  has ZERO GP-W-317 matches (lead grep-confirmed). The H1 note cites report
  04; erratum added to §3.5.8. (b) **Lead note on the 03-python-pptx.md
  banner** — it lists G13/G14 as "remain open", accurate per report 06 as
  written but superseded the same day by Wave E3/E4; the banner now carries
  the clarification (G12/G15 remain open).
- **H2 — CHANGELOG + AGENTS.md.** CHANGELOG: one new `### Re-verification +
  honesty/parity waves E–H (2026-12-26…29)` subsection under `[0.3.0]` (the
  release is untagged — everything rides in the 0.3.0 batch, exactly like the
  existing Waves A–D / T1–T11 subsections), inserted after the T1–T11
  subsection — single-hunk insertion, diff-verified: verdict + grounded-record
  pointers (this file + reports 04/05/06), one bullet per wave (E/F/G/H), the
  new codes (GP-E-012/013, OOX-E-100/101/102), matrix 87→92, full count
  trajectory. AGENTS.md — `## Current status` ONLY: the test-counts bullet
  updated (measured 2026-12-29; headlines + trajectory extended; the
  2026-12-21 figures marked superseded following the bullet's existing
  pattern; per-suite sub-breakdowns kept with explicit "as of 2026-12-21"
  flags where not re-measured) + one new "**Re-verification + waves E–H
  status**" bullet after the tranche bullet (verdict, E/F/G/H summaries,
  codes, OD6, `element_delete` + matrix 92, gate trajectory, grounded-record
  pointers). Diff-verified: 56 changed lines, all inside those two bullets;
  no other section touched.
- **§3.5 doc-sync inventory — ALL 8 ITEMS CLOSED:** 1 test counts ✓ (H1);
  2 template_carryover doc ✓ (verified, closed by G3); 3 spec.rs dry_run ✓
  (verified, closed by E2); 4 §14.5 retraction ✓; 5 comments-row rationale ✓
  (verified, closed by F1); 6 G12 citation ✓; 7 superseded-row reader-flags
  ✓ (01/02/03 banners); 8 §14.4 #8 ✓ (+ erratum).
- **NOT completed in Wave H (honest list):**
  - Goldens NOT re-run (docs-only wave — the 12/12 figure is the Wave G
    record; no code changed since); `parity_gate.sh` NOT re-run (9/9 from the
    Wave G close); the AGENTS.md goldens parenthetical still reads "`--check`
    green 2026-12-21, no re-bless since" (still true; H2 deliberately did not
    claim a new measurement date for it).
  - The AGENTS.md / support-matrix per-suite SUB-breakdowns (xlsx_write_
    correctness 57, pyoracle per-file split, cli sub-suite counts, etc.)
    remain as of 2026-12-21 — explicitly flagged in place; only the headline
    numbers were re-measured on 2026-12-29. A full sub-suite re-measurement
    is a future-session item, not a Wave-H one.
  - The workplan's own §3 tables (gap inventory) were deliberately NOT
    annotated with per-item CLOSED markers the way Waves E/F/G did for §3.1–
    3.4 — the Wave H record above + the §3.5 closure list are the record;
    §3.5 items 2/3/5 were verify-only closes (already marked in their own
    sections).
  - Commit/tag/publish (owner-only, OD5) — unchanged; the whole reverify
    tranche (reports 04–06 + Waves E–H) remains uncommitted by convention.
  - No new probe artifacts (docs-only); the verification snapshot lives at
    `/tmp/opencode/wave-h-pre/` (ephemeral).

### Owner decisions (👤)

- **OD5 — commit/tag/publish:** the tranche + this re-verification is uncommitted (repo
  convention); gates are green on the dirty tree — commit baseline, tag 0.3.0, push (D3 runner-green
  then verifyable).
- **OD6 — G7 scope (RESOLVED 2026-12-28, owner): honest-absent — G7 not implemented; the
  rationale below is adopted as the decision record.** The question was: are connector
  create/connect, freeform builder, OLE objects, movie bytes/poster frames, and group
  container nodes in scope for full python-pptx parity? Rationale for **honest-absent**
  (adopted): (1) niche APIs — none appear in mainstream programmatic deck generation (the templated create/copy-edit workflow,
  placeholders, text frames, tables, charts, and images are all covered); (2) cost — each op needs
  writer + reader + guard + capability row + pyoracle read-back (the repo's own discipline), and the
  media/embedding family (OLE/movie/poster) is exactly where corruption-class bugs live (V2's
  lesson), making safe delivery L-sized per feature; freeform means generating `custGeom` path
  lists; connector/connect needs shape-to-shape relationship wiring; (3) the group-container node
  would churn the tagged-tree contract (C7 additive-only) for a structure-only benefit; (4) the
  repo's honesty doctrine prefers unclaimed minors over overclaimed rows — honest-absent costs
  nothing and misleads no one. Counter-consideration: a purist "full parity" reading would include
  them; if the owner disagrees with the above, G7 splits per feature.
- **OD7 — D1 delete policy (RESOLVED 2026-12-27, owner): land a scoped element-delete op** — see
  task G8 (now a scheduled M task, not a decision).
- **Session note 2026-12-27:** per owner instruction, this session stops after the workplan;
  Waves E/F/G/H are handed off unexecuted.
  **Update (later 2026-12-27, owner-directed execution session): Wave E EXECUTED
  and lead-verified** (E1–E4; see the Wave E execution record above) — Waves F/G/H
  remain handed off unexecuted.
  **Update 2 (later 2026-12-27, owner-directed execution session): Wave F EXECUTED
  and lead-verified** (F1–F4, F3 run as the planned F3a/F3b split; one subagent at
  a time; see the Wave F execution record above) — Waves G/H remain handed off
  unexecuted.
  **Update 3 (2026-12-28, owner-directed execution session): Wave G EXECUTED
  and lead-verified** (G1–G6 + G8; G7 honest-absent per OD6 owner decision;
  two defects found during verification — the pptx non-text-carrier
  corruption injection and the docx rich-run rPr ordering — fixed via
  follow-up subagent runs and lead-verified; matrix 91→92; see the Wave G
  execution record above) — Wave H remains handed off unexecuted.
  **Update 4 (2026-12-29, owner-directed execution session): Wave H EXECUTED
  and lead-verified** (H1 + H2, docs-only, one subagent at a time; the §3.5
  doc-sync inventory is fully closed; one erratum added to §3.5.8 — the
  GP-W-317 evidence is in report 04, not 06; test counts live re-measured and
  matching the Wave G record) — **all four waves (E/F/G/H) of this workplan
  are now complete**; nothing committed (repo convention); commit/tag/publish
  remains owner-only (OD5).

---

## 5. Evidence archive

- Reports: `docs/alignment-audits/04-reverify-docx-2026-12-26.md`,
  `05-reverify-xlsx-2026-12-27.md`, `06-reverify-pptx-2026-12-27.md` (probe artifacts in
  `/tmp/opencode/reverify/{docx,xlsx,pptx}/`).
- Lead spot-checks (2026-12-26/27): serde silent partial-accept probe (`docx_set_cell_props{
  shading_fill}` → accepted=true, shading lost, no diagnostic); comment author/body absent from
  `inspect --detail=full`; multi-section docx write preserves 3 sections (contradicts §14.5);
  main.rs:2051/2061 code reads. Gate logs in `/tmp/opencode/`.
