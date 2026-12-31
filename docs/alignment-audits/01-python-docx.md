# stichos vs python-docx 1.2.0 — functional parity audit (DOCX)

Date: 2026-12-13. Auditor: independent research session (RE-VERIFICATION of interrupted audit).
Repo state: working tree with ~101 uncommitted files (W9/W10 work), HEAD `1a59be7`, version 0.3.0 in-tree.
Binary audited: `target/debug/stichos` (built 2026-12-13 00:37; verified current — zero `.rs` sources newer than the binary).
Reference library: python-docx 1.2.0 (`/home/orei/.local/lib/python3.14/site-packages/docx`, pip metadata `python-docx 1.2.0`, Steve Canny, requires lxml+typing_extensions). API surface introspected at runtime (full dump: `pydocx_api.txt`).

Established beforehand (not re-run): `tools/parity_gate.sh` 9/9 PASS; `cargo test --workspace --lib --no-fail-fast` 2 784/0/2.

---

## 0. Method notes

- The interrupted session left probe scripts (`probes.py`…`probes4.py`) but **no outcome log** — all four were re-run in this session (`probes_rerun1..4.log`), plus ~25 additional targeted probes. Probe artifacts live in this directory.
- python-docx 1.2.0 API inventory was built by introspection (`dir()` on every public class + constructor signatures + source reads), not from memory. Note: the installed 1.2.0 has a restructured module layout (`docx.shape`, `docx.dml`, `docx.comments`, `docx.image`) vs 1.1.x (`docx.shapes`).
- Every stichos claim below is backed by a runtime probe (command in §2) or a file:line reference.

### python-docx 1.2.0 surface (as installed)

- **Document**: `add_comment, add_heading, add_page_break, add_paragraph, add_picture, add_section, add_table, comments, core_properties, element, inline_shapes, iter_inner_content, paragraphs, part, save, sections, settings, styles, tables`; `Document(path)` opens custom templates (verified).
- **Paragraph**: `add_run, alignment, clear, contains_page_break, hyperlinks, insert_paragraph_before, paragraph_format, rendered_page_breaks, runs, style, text` (+setter).
- **Run**: `add_break, add_picture, add_tab, add_text, bold, clear, font, italic, mark_comment_range, style, text` (+setter), `underline`.
- **Font** (30 props): bold, italic, underline, strike, double_strike, color, highlight_color, name, size, subscript, superscript, small_caps, all_caps, shadow, outline, emboss, imprint, rtl, no_proof, web_hidden, spec_vanish, hidden, math, snap_to_grid, complex_script, cs_bold, cs_italic, …
- **ParagraphFormat**: alignment, first_line_indent, left/right_indent, space_before/after, line_spacing(+rule), keep_together, keep_with_next, page_break_before, widow_control, tab_stops(add/clear_all).
- **Table**: `add_column, add_row, alignment, autofit, cell, column_cells, columns, row_cells, rows, style(getter+setter), table_direction`; **_Cell**: `text(getter+setter), merge(other_cell), grid_span, width, vertical_alignment, add_paragraph, add_table`.
- **Section**: margins (top/bottom/left/right/gutter/header_distance/footer_distance), page_width/height, orientation, start_type, different_first_page_header_footer, header/footer + first_page_/even_page_ variants, `is_linked_to_previous`.
- **Comments (1.2.0 headline feature)**: `Document.add_comment(runs|text, author, initials)`, `comments.add_comment/get/len/iter`; `Comment`: author, initials, timestamp, comment_id, text, paragraphs/tables (block container); `Run.mark_comment_range`. **No comment delete/resolve API.**
- **CoreProperties** (read+write): author, category, comments, content_status, created, identifier, keywords, language, last_modified_by, last_printed, modified, revision, subject, title, version.
- **Styles**: iteration/len/getitem, `add_style(name, style_type, builtin)`, `get_by_id`, `get_style_id`, `latent_styles`, `default`; style objects: name, builtin, delete(), base_style, next_paragraph_style, priority, quick_style, hidden, locked, font, paragraph_format.
- **Raw XML escape hatch**: `docx.oxml.OxmlElement` / `parse_xml` + unrestricted lxml tree via `document.element` / `part._element`.
- **python-docx 1.2.0 CANNOT** (verified absent): footnotes/endnotes (no part, no API), numbering/lists (no public API; CT_NumPr exists in oxml only), bookmarks, fields (fldSimple/instrText), content controls (sdt), document protection, tracked changes, row/column/paragraph/table deletion (native), comment delete/resolve, image replace/remove, table style at add time is supported (`add_table(style=)`) but **cell split/unmerge is not**.

---

## 1. Feature inventory

Verdict key: **COVERED** = working stichos surface matching python-docx capability · **PARTIAL** = surface exists with specific missing pieces · **GAP** = no route at op/CLI/MCP level · **BEYOND** = stichos-only (python-docx has no API; not a gap) · **N/A** = neither library has it.

"Surface" distinction that pervades this table: stichos **reads** parse far more than the **inspect/CLI/MCP output exposes**. The reader (`adapters-ooxml/src/docx.rs`) builds a rich IR (run props, section info, core properties `document.properties` docx.rs:153, header/footer content `load_header_part` docx.rs:1778, comments, fields, revisions), but `inspect`'s tagged tree (`crates/cli/src/inspect.rs:775 build_tagged_root_from_document`) emits only section/paragraph/run/cell/list **kinds + ids — no text, no props** (verified: paragraph text, cell text, comment author all absent from CLI and MCP `inspect_document` output; `diff` likewise emits id/kind/op only). Rows below judge the **shipped surface** (CLI/MCP), noting IR-internal presence.

### 1a. Read / analysis

| # | Feature | python-docx 1.2.0 API | stichos surface | Verdict | Evidence |
|---|---------|----------------------|-----------------|---------|----------|
| R1 | Open document | `Document(path)` | `inspect`/`apply`/`edit`/`region`/`render` all open docx | COVERED | probes on base.docx; inspect JSON |
| R2 | Paragraph text + runs iteration | `paragraphs[i].text/.runs` | IR Paragraph/Run carry text+props; **inspect output has NO text** (run nodes = kind/path/id only) | GAP (surface) | §2 probe: "First paragraph alpha" absent from inspect JSON (CLI + MCP) |
| R3 | Per-paragraph style name | `p.style.name` | IR `Paragraph.style_name`; not in inspect output; `--styles` lists style *definitions* only | GAP (surface) | inspect.rs:804-822 (paragraph node alt_text=None) |
| R4 | Run props read (bold/italic/font/size/color/underline) | `run.bold/.font.*` | IR Run struct has bold/italic/font_name/font_size_pt/underline/strikethrough; not in inspect output | GAP (surface) | ir.rs:519; inspect output probe |
| R5 | Tables: cell.text/rows/cols | `table.cell(r,c).text` | inspect shows table/cell **nodes** (structure) but cell alt_text=None — no cell text | PARTIAL | inspect.rs:824-835; "r0c0" absent from inspect JSON |
| R6 | Sections: page size/margins/orientation | `section.page_width/.top_margin/...` | reader populates IR `SectionInfo` (docx.rs:1556,2112-2122); not in inspect output; matrix honestly `sections=Write` | GAP (surface) | inspect probe; capability.rs:69 |
| R7 | Headers/footers read | `section.header.paragraphs` | reader **loads** header/footer content into IR (docx.rs:1778/1817, headers.push 3658); inspect tree omits; `docx_feature_nodes` omits; matrix `headers_footers=Write` (honest) | GAP (surface) | §2 Q4b: "Stichos HDR" absent from inspect of p5_out |
| R8 | Styles collection | `styles` iter, `get_by_id`, style props | `inspect --styles` → resolved_styles (name/font/size/bold/…); custom styles visible | COVERED | §2 P10/Q probes; capability_guard read probe `docx_read_styles` |
| R9 | Core properties read | `core_properties.title/.author/...` | reader parses core+app into IR `document.properties` (docx.rs:95-102,153); **inspect does not surface** (`--styles` help claims "docProps" — false); no MCP route | GAP (surface) | §2 probe: creator "python-docx" absent from inspect --styles of base.docx |
| R10 | Inline shapes / images read | `inline_shapes` iter | `inspect --media` → media key + drawing nodes; `drawings_media`/`images` rows guarded ReadWrite | COVERED | §2 probe P12 out: media surface; capability_guard.rs:218-219 |
| R11 | Hyperlinks read | `paragraph.hyperlinks` | hyperlink feature nodes (docx.rs:2573) + IR Paragraph.hyperlinks; guarded ReadWrite | COVERED | capability_guard.rs:217; docx_feature_nodes |
| R12 | Comments read | `comments` iter, `.text/.author` | `inspect --annots` → `annotations.comments` **count** + `comment:<id>` feature nodes (id/author in node alt_text) — but author/text absent from actual output (ids-only tree) | PARTIAL | §2 probe probe_rich: count=1, author string absent |
| R13 | Footnotes/endnotes read | **no API** | reader never parses footnotes.xml/endnotes.xml (always `vec![]`, docx.rs:2064-65/2120-21/2182-83); IR structs exist unused; matrix `footnotes_endnotes=Write` (honest) | N/A (pydoc has none) | grep: no footnote read path in docx.rs |
| R14 | Numbering / lists read | **no public API** | reader parses numbering.xml; inspect shows `list`/`list_item` nodes | BEYOND | §2 P14-out probe: element_kinds list=1,list_item=1 |
| R15 | Fields read | **no API** | fldSimple + fldChar complex + grouped fields parsed (docx.rs:266-340); `complex_fields=Read` guarded | BEYOND | capability_guard.rs:220; docx.rs:124-142 |
| R16 | Bookmarks | **no API** | only bookmark refs inside PAGEREF/REF instruction text (docx.rs:562-568); no bookmark surface | N/A | grep docx.rs |
| R17 | Content controls (sdt) | **no API** | reader unwraps `w:sdt` (parses children, sdt itself unmodeled, docx.rs:2151) | N/A | docx.rs:2151-2155 |
| R18 | Tracked changes read | **no API** | `revisions list` works (detects w:ins/w:del; author "<unknown>" when attrs missing) | BEYOND | §2 H probe: revision_count=1 on pti_out |
| R19 | Raw XML escape hatch | `OxmlElement`/`parse_xml` + full lxml tree | `xml_patch` (set_attr/append_child/remove; strict XPath subset; unsupported syntax refuses OOX-E-077 — verified) | COVERED (narrower) | §2 strict-XPath probe; W8 plan §14 |
| R20 | Settings read | `settings.odd_and_even_pages_header_footer` | settings.xml parsed internally; no user surface | N/A≈ | docx.rs settings parse |

### 1b. Creation

| # | Feature | python-docx API | stichos surface | Verdict | Evidence |
|---|---------|-----------------|-----------------|---------|----------|
| C1 | Default-template document | `Document()` | `create --format docx` (pandoc route) → store blob; read-back: Heading 1 / Compact list styles | COVERED | §2 create probe + readback |
| C2 | Custom template | `Document('template.docx')` (full doc base) | `create --template` = pandoc reference-doc → **styles carried, content NOT** (verified: template paragraph absent); full-doc base workflow = copy + apply | PARTIAL | §2 template probe |
| C3 | add_paragraph(text, style=) | `add_paragraph` | `docx_add_paragraph{anchor,content,style,runs}` — style applied ("Heading 1"), rich runs w/ bold+color | COVERED | §2 P1 |
| C4 | add_heading(text, level) | `add_heading` | `docx_add_paragraph{style:"Heading1"}` + markdown create → Heading 1 | COVERED | §2 P1, create readback |
| C5 | add_table(rows, cols, style=) | `add_table` w/ style | `docx_add_table{anchor,rows,cols,data}` — **no style field**; `style` param silently ignored (no tblStyle written); table style reachable only via xml_patch (verified: python-docx reads "Table Grid") | PARTIAL | §2 P20 + q2b probes; patch.rs:637-644 |
| C6 | add_picture(width/height) | `add_picture(path, w, h)` | `insert_picture{slide_id,data(bytes),mime_type,width_pt,height_pt}` works on docx → inline_shapes=1 + media part. Bytes-not-path ergonomics | COVERED | §2 P12 |
| C7 | add_section(start_type) | `add_section` | **no op** (unknown variant `docx_add_section`/`add_section`); `docx_set_section_props` has no start_type field | GAP | §2 P19 probe |
| C8 | add_page_break() | `add_page_break` | `docx_insert_break{break_type:"page"}` → `<w:br w:type="page"/>` | COVERED | §2 P22 |
| C9 | Run font formatting | Font (30 props) | `set_run_props`: **4 props** (bold/italic/font_name/font_size_pt, patch.rs:70-77); RichRun (add_paragraph.runs): **7 props** (+underline/color, patch.rs:81-96). Missing at op level: strike, highlight, sub/superscript, small_caps, shadow, rtl, … (xml_patch escape hatch covers) | PARTIAL | patch.rs:70-96; §2 P1/P21 |
| C10 | paragraph_format (alignment/indent/spacing/keepNext/pageBreakBefore/borders/shading) | ParagraphFormat (14 props) | **no paragraph-level direct-format op**. Style-level subset via `docx_set_style_ext` (alignment, spacing_before/after, line_spacing, border_color, numbering_id — patch.rs:749-781); direct formatting only via xml_patch pPr surgery | GAP (op level) | op list (P18 error dump); patch.rs |
| C11 | Style creation | `add_style(name, type, builtin)` | `docx_set_style_ext` (rich props) + legacy `set_style` — created style visible to python-docx | COVERED | §2 P10 |
| C12 | Style deletion | `_ParagraphStyle.delete()` | no op | GAP (minor) | op list |
| C13 | Core props write — create | (n/a; set after Document()) | `create --creator/--title/--subject/...`: **works for xlsx/pptx native path** (verified "XLS Title"/"Auditor" in core.xml); **dropped for docx** (pandoc path — created docx core.xml title/creator empty) | PARTIAL | §2 create probes (xlsx + docx) |
| C14 | Core props write — existing doc | `core_properties.title = ...` | **no op**; xml_patch remove+append_child workaround verified (python-docx reads new title; appended element lands at coreProperties end — schema-order caveat) | GAP (op level) | §2 Q1/q1c probes |
| C15 | Headers/footers content | `header.add_paragraph`, is_linked_to_previous | `docx_set_header_footer{kind,variant:default/first/even,content,remove}` — header + first-page footer verified | COVERED | §2 P5; patch.rs:707-716 |
| C16 | Table cell formatting | cell paragraph runs' font | `docx_set_cell_props{shading,valign,margins,width_pt}` ✓; **no cell run/formatting op** (docx_set_table_cell is plain `content:String`) | PARTIAL | §2 P4/D probes; patch.rs:645-651,783-800 |
| C17 | Column widths | `_Cell.width`, gridCol | `docx_add_col{width_pt}` + `docx_set_cell_props{width_pt}` (verified 120pt → 1524000 EMU) | COVERED | §2 P4/D |
| C18 | Cell merge | `_Cell.merge(other)` (arbitrary rect incl. vertical) | `docx_merge_cells{table,row,col_start,col_end}` — **horizontal only**; vertical (col_start==col_end) → writer Err swallowed → **accepted=true silent no-op** (verified) | PARTIAL + honesty defect | §2 P3/P3b/P3c2; docx_writer.rs:3417-3421,419-422 |
| C19 | save to path/file-like | `save(path|stream)` | `apply -o`, edit sidecar `.edited.`, create store blobs, revisions `.revised.` sidecars | COVERED (model differs) | §2 throughout |

### 1c. Editing

| # | Feature | python-docx API | stichos surface | Verdict | Evidence |
|---|---------|-----------------|-----------------|---------|----------|
| E1 | Run/paragraph text mutation | `p.text=`, `run.text=` (whole-element replace) | `replace_text{elem,old,new}` — ≡ python-docx setter semantics; **`old` field ignored, no validation** (mismatched old-text still replaces whole text — verified) | COVERED (caveat) | §2 P8 + old-text-mismatch probe; patch.rs:1180 (`old: _`) |
| E2 | Style assignment | `p.style = ...` | `assign_style{elem,style_id}` works on paragraphs (Quote applied); **on tables: silent no-op** (no tblStyle) | COVERED (paragraphs) / GAP (tables) | §2 P21/Q2 |
| E3 | Table cell edit | `cell.text=` | `docx_set_table_cell{table,row,col,content}` ✓ | COVERED | §2 P4 |
| E4 | Section property edit | `section.top_margin=...` | `docx_set_section_props{orientation,margins,page size,columns}` ✓ (landscape/0.5in/792x612 verified; pyoracle asserts) | COVERED | §2 P2; test_write_parity.py:141 |
| E5 | Paragraph/table delete | **no native API** (lxml only) | `delete` op → **policy-denied GP-E-002** (Delete mapped to DeletePart, executor.rs:518; default policy denies) in BOTH direct and tracked mode; `edit --kind structure --action delete` same refusal. Writer defect separately recorded in gap registry (real_corpus_apply.rs:2150-2155). **xml_patch remove works** (verified: paragraph deleted). W0.2 fix planned (lib-parity-plan.md:171) but W0 never completed (plan §7 lists W0 as remaining) | GAP (op level) ≍ python-docx (also no native) | §2 P9/Q3/xml_patch-remove probes |
| E6 | Row/column delete | **no native API** | no docx op (add_row/add_col exist) | GAP ≍ pydoc | op list |
| E7 | **Comment add** | `Document.add_comment(...)` (1.2.0 headline) | **BROKEN at both shipped surfaces**: (1) CLI `edit --kind comment` — dispatch bug: format_hint "docx" (no dot, main.rs:1514) never matches `ext.ends_with(".docx")` (sugar_edits.rs:170) → always errors "unsupported format for comment write-back"; (2) MCP `add_comment` — calls `add_comment_to_docx`, gets updated bytes in `res.output`, **never writes them to disk** (main.rs:2220-2240: no fs::write) → returns `status:ok` + fabricated `changed_parts` while file is byte-identical (verified: no comments part after MCP call). Underlying writer function exists but both callers discard/fail before persisting. No docx_add_comment PatchOp exists. | **GAP (critical)** | §2 P7, no-ext, MCP probes; main.rs:2220-2270; sugar_edits.rs:126-131,170 |
| E8 | Comment delete | **no API** | no op | N/A | op list |
| E9 | Comment resolve | **no API** | `docx_resolve_comment{comment,resolved}` → `w15:done="1"` in commentsExtended.xml (verified) | BEYOND | §2 P25 |
| E10 | Comment reply/thread | **no API** | `docx_reply_comment` works (P24: 2 comments visible to python-docx, commentsExtended written); **but replying to a nonexistent comment fabricates structure, no refusal** (verified comment:99 → accepted, 5 parts changed) | COVERED (w/ honesty defect) | §2 P24 + prj probe |
| E11 | Image replace/remove | **no API** | insert_picture ✓; no replace/remove op (xml_patch can remove drawing nodes) | N/A | op list |
| E12 | Tracked changes write | **no API** | `track_insert`/`track_delete` ops produce w:ins/w:del — but **w:ins lacks required w:id/w:author/w:date** (create_track_insert_element, docx_writer.rs:2959-2973: `attributes: BTreeMap::new()`; author/timestamp op fields ignored) → schema-invalid markup; reader shows author "<unknown>". `revisions accept/reject` work via `.revised.` sidecar (verified: accept unwraps w:ins; reject removes content). **`apply` default "tracked" mode does NOT track**: revision_meta set on ctx but never consumed by docx writer (no w:ins on default apply — verified P15 + ptr probe); CLI help "default: tracked-revisions for docx" is false for docx | BEYOND + quality defects | §2 P15/ptr/pti/acc/rej probes; docx_writer.rs:701-720,2959 |
| E13 | Scripting doc handle | n/a | `script --doc` Rhai handle (doc.add_paragraph(anchor,text,style)/xml_patch/commit/pending) works → sidecar (verified) | BEYOND | §2 q5d probe; script.rs:533-551 |

### Tally (52 feature rows)

COVERED: 19 · PARTIAL: 8 · GAP: 13 (of which 1 critical: E7 comment-add; 6 read-surface gaps R2/R3/R4/R6/R7/R9; E2 counted COVERED-for-paragraphs, its table half is a no-op) · BEYOND: 6 (R14/R15/R18/E9/E12/E13) · N/A: 6 (R13/R16/R17/R20/E8/E11).

> **UPDATE 2026-12-26 — this tally, the §4 ranked list, and the §5 verdict
> are SUPERSEDED:** `04-reverify-docx-2026-12-26.md` re-tested all 52 rows
> (§3): blocker #1 (comment-add) and majors #2–#7 fixed, #8 (delete policy)
> still open; report 04 §8 verdict: read achieved-with-limits (B1), creation
> achieved, editing achieved-with-limits — **zero blockers**.

---

## 2. Runtime probe log (command → outcome)

All commands run from `/tmp/opencode/alignment/` against `target/debug/stichos` (current build). Probe scripts: probes.py, probes2.py, probes3.py, probes4.py (re-run; logs probes_rerun1..4.log) + targeted follow-ups.

### Re-run suite (interrupted session's scripts)

| Probe | Command (abbrev.) | Outcome |
|-------|-------------------|---------|
| base | python-docx: 2 paras + 2x2 table → base.docx | ok |
| P1 | apply `docx_add_paragraph{anchor:para:1, style:Heading1, runs:[Rich, bold-run FF0000 16pt]}` | rc=0; styles=[Normal,Normal,**Heading 1**]; run bold=True color=FF0000 ✓ |
| P2 | apply `docx_set_section_props{landscape, 0.5in margins, 792x612pt}` | python-docx: orient=LANDSCAPE, margins 457200 EMU (=36pt) ✓ |
| P3 | apply `docx_merge_cells{row0, col0..1}` | accepted; gridSpan=2, single tc ✓ |
| P3b | apply `docx_merge_cells{row0, col0..0}` (vertical attempt) | **accepted=true, success=true, changed_parts=[], NO error diag** — silent no-op (writer returns Err "col_end > col_start required", swallowed) |
| P4 | apply add_row + add_col{100pt} + set_table_cell + set_cell_props{FFFF00,center} | rows=3 cols=3 cell00='CHANGED' ✓ |
| P5 | apply set_header_footer{header default "Stichos HDR"} + {footer first} | python-docx: header='Stichos HDR', linked=False, first_page_footer exists ✓ |
| P6 | apply `docx_add_note{footnote, para:0}` | footnotes.xml created, content present, footnoteReference in document.xml ✓ |
| P7 | `edit p7.docx --kind comment --element-id para:0 --new-text ...` | **FAILED: "unsupported format for comment write-back: docx"** (dispatch bug — see E7) |
| P8 | `edit p8.docx --kind text --old-text alpha --new-text ALPHA-EDITED` | sidecar p8.edited.docx para0='ALPHA-EDITED' ✓ (whole-element replace; see E1) |
| P8-mismatch | edit --kind text with --old-text NOMATCH-XYZ | **accepted=true, text replaced anyway** — old-text not validated |
| P9 | apply `[delete para:1]` (direct AND tracked) | **refused GP-E-002** "Edit policy denied 3 parts: [Content_Types]/_rels/.rels/word/: DeletePart denied" |
| Q3 | `edit --kind structure --action delete para:1` | same GP-E-002 refusal |
| px | apply `xml_patch{remove /w:document/w:body/w:p[2]}` | accepted; python-docx: 1 para left ✓ — **escape hatch deletion works** |
| P10 | apply `docx_set_style_ext{MyStyle, bold, Courier New, 13pt, 112233, center}` | styles.xml written; **python-docx sees 'My Probe Style'** ✓ |
| P11 | apply `xml_patch{set_attr w:rsidR}` | rsid written ✓ |
| P12 | apply `insert_picture{para:1, png bytes, 36x36pt}` | inline_shapes=1, word/media/image1.png ✓ |
| P13 | apply `add_hyperlink{target, elem:para:0}` | python-docx: links=['https://parity.example/'] ✓ |
| P14 | apply `docx_set_list_props{bullet, level0}` | numbering.xml + numPr ✓; inspect shows list/list_item nodes ✓ |
| P15 | apply `docx_add_paragraph` **without --direct** (tracked default) | accepted; **w:ins NOT present** — tracked default is a no-op for Docx* ops |
| ptr | apply `replace_text` without --direct | accepted; **no w:ins/w:del** — same |
| pti | apply `track_insert{para:0, author, timestamp}` | w:ins present **but bare** (`<w:ins xmlns:w=...>` — no id/author/date attrs) |
| H | `revisions list --path pti_out.docx` | revision_count=1, author "<unknown>" (missing attrs) |
| acc/rej | `revisions accept/reject --path ...` | `.revised.docx` sidecars: accept unwraps w:ins, reject drops content ✓ (in-place file untouched; CLI msg "accepted in <orig>" slightly misleading) |
| P16 | `revisions p15_out.docx` | rc=2 — requires subcommand (list/accept/reject) + --path |
| P17/Q6 | `create --source-content md --format docx --creator Auditor --title "Created Doc"` | status=created; store blob read-back: Heading 1/Compact styles ✓; **title='' author='' — metadata DROPPED on docx path** |
| xlsx-create | `create --source-content csv --format xlsx --source-type csv --creator Auditor --title "XLS Title"` | core.xml title/creator ✓; openpyxl read-back: values+header bold ✓ |
| tmpl | `create --format docx --template tmpl.docx` | created; template **content not carried** (styles-only reference-doc semantics) |
| P18 | apply ops `set_core_properties`/`docx_set_core_props` | unknown variant (full 76-op list dumped) — **no core-props op exists** |
| P19 | apply ops `docx_add_section`/`add_section`/`docx_insert_section` | unknown variant — **no add-section op exists** |
| P20 | apply `docx_add_table{style:"Table Grid"}` | accepted; **no tblStyle written** — style field ignored |
| P21 | apply replace_text + set_run_props{bold,italic} + assign_style{Quote} | para0='omega' (whole-replace), run0_bold=True, para1_style='Quote' ✓ |
| P22 | apply `docx_insert_break{page}` | `<w:br w:type="page"/>` ✓ |
| P23 | apply `docx_split_cell` after merge | **gridSpan=2 REMAINS, 1 tc — split was a no-op** (span-lookup bug, docx_writer.rs:3472-3480 reads gridSpan among tc's direct children; merge writes it inside tcPr) |
| P24 | apply `docx_reply_comment{comment:0}` on probe_rich | python-docx sees 2 comments; commentsExtended written (numeric paraId — matches W3 known-limit note) ✓ |
| P25 | apply `docx_resolve_comment{resolved:true}` | `w15:done="1"` ✓ |
| prj | apply `docx_reply_comment{comment:99}` (nonexistent) | **accepted=true, 5 parts changed** — fabricates reply structure, no refusal |
| apj | apply `docx_add_paragraph{anchor:para:999}` (bad anchor) | **accepted=true, changed_parts=[], no error diag** — silent no-op (writer Err swallowed by executor) |
| q2 | apply `assign_style{table:0, TableGrid}` | **no tblStyle — silent no-op on tables** |
| q2b | apply `xml_patch{append_child w:tblStyle into w:tblPr}` | accepted; **python-docx reads style "Table Grid"** ✓ (escape hatch covers table style) |
| q1/q1c | core props via xml_patch: append only / remove+append | append-only: python-docx title='' (duplicate element, first wins); **remove+append: title='ViaXmlPatch2'** ✓ |
| D | apply `docx_set_cell_props{width_pt:120, valign:bottom}` | python-docx: width=1524000 EMU, valign=BOTTOM ✓ |
| Q5 | `script q5d.rhai --doc q5d.docx` (doc.add_paragraph ×2 + commit) | success; sidecar q5d.edited.docx has both paragraphs ✓ (note: ops_used echoed max-ops 1000000 — cosmetic) |
| strict-XPath | apply `xml_patch` with `contains()` XPath | **refused OOX-E-077** (honest rejection — W8 claim holds) |
| MCP tools | `serve` stdio tools/list | **27 tools** ✓ (matches spec.rs claim) |
| MCP add_comment | tools/call add_comment on mcp_comment.docx | **status:ok + changed_parts claimed — but file byte-unchanged: no comments part, no reference, no rels, no CT override. Silent lie.** |
| no-ext | `edit noext_file --kind comment` (extension-less copy) | also errors "unsupported format … noext_file" — writer unreachable from CLI for ANY file |
| inspect-text | `inspect base.docx -j` / MCP inspect_document / `diff base p8.edited` | **no text content anywhere** (para text, cell text, comment author all absent); structure/kinds/ids only |
| inspect-props | `inspect base.docx --styles -j` | resolved_styles present; **core properties absent** (creator "python-docx" not in output) despite help text claiming docProps |
| pyoracle | `pytest test_write_parity.py -k docx -q` | **10 passed, 0 failed** (2.35s) — W3 oracle green in this env |

---

## 3. Substantiated-claim check (repo honesty)

### 3.1 Capability matrix rows (docs/support-matrix.md ↔ capability.rs ↔ guards)

All 16 DOCX rows have guard arms in `crates/adapters-ooxml/tests/capability_guard.rs` (write arms :165-179; read arms :216-220 for styles/hyperlinks/drawings_media/images/complex_fields), and the corpus blobs exist in this environment (guards did NOT skip). `ooxml_op_coverage` (real_corpus_apply.rs:6345) lists all 16 `docx_*` wire names + xml_patch with pyoracle/guard cross-referencing. pyoracle docx tests: 10/10 pass. MCP tool count 27 ✓, CLI verbs 25 ✓ (runtime-verified).

**Rows flagged:**

1. **`comments: Write` — substantiated only for the REPLY route.** The guard (capability_guard.rs:735-750) exercises `DocxReplyComment` on a fixture that already has comments. The *add-comment* capability (python-docx 1.2.0's headline comment feature) is broken at both CLI and MCP surfaces (E7) and has no PatchOp route at all. The row is technically true but materially misleading: the primary comment-write user journey does not work.
2. **`tables: Write`** — true for the 7 guarded table ops, but `docx_split_cell` (one of the 16 W3 ops, listed in ooxml_op_coverage) is a **silent no-op** (P23; span-lookup bug). No guard asserts unmerge actually unmerges; the pyoracle merge+split test asserts only rows/cols/text. Also: table *style* has no route (C5/E2) — not claimed by the matrix, so honest, but a parity gap vs python-docx.
3. **Read rows (styles/hyperlinks/drawings_media/images/complex_fields)** — substantiated (feature nodes + --styles + --media verified at runtime).
4. **Write-only rows with IR-internal read data** (sections, headers_footers, paragraphs, tables, footnotes_endnotes) — the matrix honestly claims no read; but note the *reader* already parses header/footer content and core properties into the IR while `inspect` surfaces none of it (R6/R7/R9), and never parses footnotes at all (R13). The plan's W1.5 claim "docx footnotes/endnotes + headers/footers ✅ COMPLETE — shown via --annots/structure" (lib-parity-plan.md:203) is **inaccurate for the current build**: neither footnotes (never parsed) nor headers (parsed, not surfaced) appear in inspect output.
5. **`inspect --styles` help text** ("Include style information (styles, numbering, docProps)") — **docProps are not included** (R9). Minor doc bug.
6. **`apply --direct` help** ("default: tracked-revisions for docx") — **false for docx**: default apply produces no revision markup (P15/ptr); revision_meta is never consumed by the docx writer.
7. **W3 known limits (lib-parity-plan.md:240-242)**: "split_cell restores one cell per call" — **inaccurate** (it restores ZERO cells; P23 + code). "commentsExtended uses numeric ids" — accurate (paraId="0" observed). "docx_add_paragraph treats runs as complete payload" — accurate (P1).
8. **W8 known limits** — spot-checked accurate: OOXML-only hatch ✓, strict XPath subset refuses OOX-E-077 ✓ (runtime-verified).
9. **W0.2 (delete fix)** — planned at lib-parity-plan.md:171 with acceptance "edit --action delete works on ≥40 corpus docx"; **W0 was never completed** (plan §7 "Remaining work" still lists W0 without a COMPLETE marker, unlike W2–W10). Runtime confirms delete still refused (GP-E-002) and the gap-registry delete entries (real_corpus_apply.rs:2150-2155) remain. The repo is honest about the defect (§3.6 #2) but the plan's overall status header ("W1–W10 complete") obscures that W0 — the trust floor — is outstanding.
10. **T1 claim "all writes byte-visible"** — contradicted by: MCP add_comment (reports changed_parts, writes nothing), split_cell (accepted, no-op), vertical merge (accepted, no-op), reply-to-nonexistent-comment (accepted, fabricates). The *guarded* W3-W5 op routes are byte-visible; these side paths are not.

### 3.2 Systemic defect: op-level error swallowing (INV-2 violation in the OOXML docx path)

`DocxPatchWriter::write()` collects per-op errors from `apply_direct_op` into its diagnostics (docx_writer.rs:419-422), and `commit.rs:334-345` carries them into `CommitResult.diagnostics` — but `OoxmlExecutor::execute_docx` builds `ExecuteResult::success(...)` **without carrying the commit's diagnostics** (executor.rs:443-490; the code comment at :487-489 literally says "the commit's own diagnostics are not carried over by the existing flow"). Net effect, runtime-verified three times: failed docx ops (bad anchor apj, vertical merge P3c2, reply-to-missing prj*) report **accepted=true, success=true, no error diagnostic**. *prj additionally fabricates comment structure rather than refusing.

This is exactly the defect class W6 fixed for ODF (honest rejections ODF-E-020…023) and the repo's INV-2 doctrine ("never a silent no-op") — but the OOXML writer path still exhibits it. The capability guards and pyoracle only exercise *valid* ops, so the suite never catches it.

---

## 4. Ranked GAP/PARTIAL list

Severity: **blocker** = a python-docx 1.2.0 capability has no working stichos equivalent on any shipped surface · **major** = capability missing/deceptive at op or surface level with workaround only via escape hatch · **minor** = narrow missing piece or cosmetic defect.

| # | Sev | Finding | Evidence | Suggested fix (one line) |
|---|-----|---------|----------|--------------------------|
| 1 | **blocker** | Comment ADD broken on both surfaces: CLI `edit --kind comment` dispatch bug (dot-less format hint vs ".docx"); MCP `add_comment` computes new bytes then never writes them (false `status:ok`) | P7, no-ext, MCP probes; main.rs:1514+2220-2270; sugar_edits.rs:126-131 | Fix hint comparison (`ends_with("docx")` on both) + persist `res.output` in the MCP handler; add a CLI/MCP end-to-end test asserting the comments part exists |
| 2 | **major** | Op-level errors swallowed: failed Docx* ops report accepted=true (executor drops commit diagnostics — admitted in code comment) | apj/P3c2/prj probes; executor.rs:487-490 | Carry `result.diagnostics` into `ExecuteResult::success` and set accepted=false when any Error-severity diag originates from an op application |
| 3 | **major** | `docx_split_cell` silent no-op — span lookup reads gridSpan among tc's direct children, but merge writes it inside tcPr | P23; docx_writer.rs:3472-3480 vs 3449-3453 | Read gridSpan from `tc_pr_mut(tc)` children (mirror the removal code); add a gridSpan-removal assertion to the pyoracle merge+split test |
| 4 | **major** | Read surface: inspect/MCP expose no text content, run props, per-para style, cell text, section props, core props, header/footer content (all IR-internal) | inspect-text/props probes; inspect.rs:775-799 | Emit run/cell alt_text + section/core-prop/header nodes into the tagged tree (budget-capped), or add a `--text` flag; correct the `--styles` help text |
| 5 | **major** | Paragraph-level direct formatting (alignment/indent/spacing/keepNext/pageBreakBefore/borders/shading): no op | C10; op list | Add `docx_set_para_props` (mirror docx_set_cell_props shape) or extend set_run_props into a pPr route |
| 6 | **major** | Core properties: no edit op; `create --creator/--title` dropped on the docx (pandoc) path; no read surface | P18, create probes; docx core.xml empty title | Apply metadata flags after pandoc (post-process core.xml) + add `docx_set_core_props` op (or xml_patch sugar) |
| 7 | **major** | Tracked-revisions quality: `track_insert` w:ins lacks required w:id/w:author/w:date (schema-invalid); `apply` default "tracked" mode tracks nothing (help text false) | pti/ptr/P15 probes; docx_writer.rs:2959 | Populate id/author/date from op fields + RevisionMeta; either wire revision_meta into the writer or fix the help text |
| 8 | **major** | Paragraph/table `delete` unreachable: policy maps Delete→DeletePart (deny-all default); W0.2 fix planned, never landed; writer defect also open | P9/Q3 probes; executor.rs:518; plan §3.6#2/§7; gap registry :2150 | Land W0.2: map element-scoped deletes to a non-DeletePart action; fix the DeleteNode child-resolution defect; retire gap-registry entries |
| 9 | minor | Table style: no op (`docx_add_table` lacks style field; `assign_style` on table = silent no-op); xml_patch workaround verified | P20/Q2/q2b probes | Add `style` field to DocxAddTable + route assign_style(table)→tblStyle (or refuse honestly instead of no-op) |
| 10 | minor | `add_section` / `Section.start_type`: no op | P19 probe | Add `docx_add_section{start_type}` (sectPr duplication) or document the refusal |
| 11 | minor | Vertical cell merge unsupported AND silently succeeds (same swallow as #2) | P3b/P3c2 | Refuse honestly (OOX-E-xxx) until vMerge encoding lands |
| 12 | minor | `replace_text` ignores `old` (no validation, whole-element replace) while CLI exposes `--old-text` as if it matters | P8 + mismatch probes; patch.rs:1180 | Validate `old` against current text and refuse on mismatch (or rename the flag) |
| 13 | minor | Run-font coverage: set_run_props 4 props / RichRun 7 vs python-docx Font ~30 (no strike/highlight/sub-superscript at op level) | patch.rs:70-96 | Extend RunProperties/RichRun with strike/highlight/vertical-align at least |
| 14 | minor | Style delete missing (python-docx `_ParagraphStyle.delete`) | C12 | Add `docx_delete_style` or document |
| 15 | minor | `docx_reply_comment` on nonexistent comment fabricates structure (no refusal) | prj probe | Validate comment id exists; refuse OOX-E-xxx |
| 16 | minor | Cell rich formatting: `docx_set_table_cell` plain-text only | C16 | Add optional `runs` payload to DocxSetTableCell (mirror DocxAddParagraph) |
| 17 | minor | `create --template` for docx carries styles only (pandoc reference-doc), not python-docx full-document-template semantics | tmpl probe | Document the distinction; optionally add `--base-doc` (copy-then-apply) sugar |
| 18 | minor | Footnote READ: reader never parses footnotes.xml (IR structs unused); matrix honestly Write-only — parity-neutral (python-docx has no API either) | R13; docx.rs greps | Populate Section.footnotes from footnotes.xml if a read claim is ever wanted |
| 19 | minor | `revisions accept/reject` CLI message says "in <orig>" but writes `<stem>.revised.docx` sidecar | acc/rej probes | Clarify message (sidecar path) |
| 20 | minor | `script` JSON echoes `operations_used: 1000000` (= max-ops limit, cosmetic) | q5d probe | Echo actual queued-op count |

### What is NOT a gap (python-docx limitations; stichos beyond or equal)

Tracked changes (R18/E12), comment resolve (E9), fields (R15), lists/numbering read (R14), script document API (E13), ODF/PDF/XLSX/PPTX surfaces, revision accept/reject machinery — python-docx 1.2.0 has no API for any of these. Document protection, bookmarks, sdt, comment delete, image replace, row/col/paragraph delete (native): neither library has them. `xml_patch` ≈ python-docx's OxmlElement escape hatch (narrower: no set_text, strict XPath — but honest refusals verified).

---

## 5. Overall verdict

**Creation + editing: achieved-with-known-limits, plus three real defects** (comment-add broken end-to-end #1; error-swallowing accepted=true #2; split_cell dead #3) that the repo's own guards/oracles do not catch because they only exercise valid ops on valid targets. The 16 W3 ops + legacy ops + xml_patch + script handle genuinely work for valid inputs (all runtime-verified, pyoracle 10/10 green).

**Read/analysis: NOT achieved as functional parity with python-docx** — but the repo never claimed it: the capability matrix honestly marks paragraphs/tables/sections/core-props as write-only, and the guarded read rows (styles/hyperlinks/images/drawings/complex_fields) all verify. The shortfall is that python-docx is a full read library (text, props, cell text, section/core props, header content) while stichos's shipped inspect surfaces structure/counts/ids only — the data is largely parsed into the IR but not exposed.

**Repo honesty:** matrix rows are guarded and substantiated (with the comments-row caveat #1 and split_cell caveat #3); known-limits notes are mostly accurate except "split_cell restores one cell per call" (actually zero) and W1.5's "shown via --annots/structure" (footnotes/headers not shown); the plan's W0 trust-floor work (incl. the delete fix W0.2) is outstanding despite the "W1–W10 complete" headline; two help texts (`apply --direct` default-tracked, `inspect --styles` docProps) overstate behavior.