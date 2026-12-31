# SPDX-License-Identifier: MIT OR Apache-2.0
"""W3 DOCX + W4 XLSX + W5 PPTX + W6 ODF write-parity oracle: apply stichos
ops, then read the result back with python-docx / openpyxl / python-pptx (and
direct XML or zipfile where the library has no API — e.g. the slide-delete
notes/media cascade).  The W6 ODF section is stdlib-only (zipfile +
ElementTree + hashlib) — odfpy is banned (GPLv2)."""

import base64
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import xml.etree.ElementTree as ET
import zipfile

import pytest

try:
    import docx
    from docx.enum.section import WD_ORIENT
    from docx.enum.section import WD_SECTION_START
    from docx.enum.text import WD_ALIGN_PARAGRAPH
    from docx.oxml.ns import qn
    from docx.shared import Pt
except ImportError:  # pragma: no cover
    docx = None

try:
    import openpyxl
    from openpyxl.cell.rich_text import CellRichText, TextBlock
    from openpyxl.comments import Comment
except ImportError:  # pragma: no cover
    openpyxl = None

try:
    import pptx
    from pptx import Presentation
    from pptx.chart.data import CategoryChartData
    from pptx.dml.color import RGBColor
    from pptx.enum.chart import XL_CHART_TYPE
    from pptx.enum.dml import MSO_FILL
    from pptx.enum.shapes import MSO_SHAPE_TYPE
    from pptx.enum.text import MSO_ANCHOR, PP_ALIGN
    from pptx.util import Emu, Inches, Pt
except ImportError:  # pragma: no cover
    pptx = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent


def _find_stichos():
    env = os.environ.get("STICHOS_BIN")
    if env and pathlib.Path(env).is_file():
        return pathlib.Path(env)
    candidates = [REPO_ROOT / r for r in ("target/debug/stichos", "target/release/stichos")]
    existing = [p for p in candidates if p.is_file()]
    if existing:
        return max(existing, key=lambda p: p.stat().st_mtime)
    return None


STICHOS = _find_stichos()


def _base_docx(path, text="First paragraph", with_table=False):
    d = docx.Document()
    d.add_heading("Heading", 0)
    d.add_paragraph(text)
    if with_table:
        t = d.add_table(rows=2, cols=2)
        t.cell(0, 0).text = "A"
        t.cell(0, 1).text = "B"
        t.cell(1, 0).text = "1"
        t.cell(1, 1).text = "2"
    d.save(path)


def _apply(src, ops, out):
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True, text=True,
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert result.get("accepted") is True, result.get("diagnostics")
    errors = [d for d in result.get("diagnostics") or [] if d.get("severity") == "error"]
    assert not errors, errors
    return result


def _validate_ok(path):
    """Cross-check the native gate: `stichos validate` must report no ERRORS.
    (Mirrors test_create_load.py's helper, but asserts `error_count` rather than
    `problem_count`: python-pptx / python-docx template parts — printerSettings,
    thumbnail — trip pre-existing OOX-W-027 content-type-fallback WARNINGS that
    are unrelated to the edit under test.)"""
    proc = subprocess.run(
        [str(STICHOS), "validate", str(path), "-j"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    assert data.get("ok") is True, data
    assert data.get("error_count") == 0, data
    errors = [d for d in data.get("diagnostics") or []
              if d.get("severity") == "error"]
    assert not errors, errors


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_paragraph_rich_runs(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "docx_add_paragraph",
        "anchor": "para:0",
        "content": "",
        "runs": [
            {"text": "Bold", "bold": True},
            {"text": "Italic", "italic": True, "color": "FF0000"},
        ],
    }], out)
    d = docx.Document(out)
    p = d.paragraphs[1]
    assert [r.text for r in p.runs] == ["Bold", "Italic"]
    assert p.runs[0].bold is True
    assert p.runs[1].italic is True
    assert str(p.runs[1].font.color.rgb) == "FF0000"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_table_row_col_merge_split(tmp_path):
    """A7 / audit V8: merge+split must GENUINELY unmerge.  The pre-A7 split
    was a silent no-op — its gridSpan lookup read the `<w:tc>` element's
    DIRECT children while the merge writer puts `w:gridSpan` inside
    `w:tcPr`, so the span always read 1 and zero cells were restored.

    Structural assertions use the raw tc count (`_tr.tc_lst`) because
    python-docx's `row.cells` EXPANDS merged cells by span — the expansion
    makes the row look structurally correct even while the merge survives
    (this is why the old test never caught the defect).  The output must
    LOAD in python-docx (D1)."""
    src = tmp_path / "in.docx"
    merged = tmp_path / "merged.docx"
    out = tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_add_table", "anchor": "para:0", "rows": 2, "cols": 2,
         "data": [["A", "B"], ["1", "2"]]},
        {"op": "docx_add_row", "table": "table:0", "data": ["new1", "new2"]},
        {"op": "docx_add_col", "table": "table:0", "width_pt": 120},
        {"op": "docx_set_table_cell", "table": "table:0", "row": 0, "col": 0,
         "content": "Changed"},
        {"op": "docx_merge_cells", "table": "table:0", "row": 0,
         "col_start": 0, "col_end": 1},
    ], merged)
    # Merged state: row 0 collapsed from three tcs to two — the first
    # carries gridSpan=2 inside tcPr (cols 0-1 merged; the add_col cell
    # survives as the second tc).
    t_merged = docx.Document(merged).tables[0]
    row0 = t_merged.rows[0]
    assert len(row0._tr.tc_lst) == 2, f"merge must collapse two tcs: {row0._tr.xml}"
    assert "gridSpan" in row0._tr.xml, f"merged tc must carry gridSpan: {row0._tr.xml}"
    assert 'w:val="2"' in row0._tr.xml, f"gridSpan must be 2: {row0._tr.xml}"
    _apply(merged, [
        {"op": "docx_split_cell", "table": "table:0", "row": 0, "col": 0},
    ], out)
    d = docx.Document(out)  # D1: the split output loads in python-docx
    t = d.tables[0]
    assert len(t.rows) == 3
    assert len(t.columns) == 3
    assert t.cell(0, 0).text == "Changed"
    assert t.cell(2, 0).text == "new1"
    # The unmerge is real: row 0 carries three <w:tc> elements again (the
    # 3-column grid) and no gridSpan survives in the row.
    row0 = t.rows[0]
    assert len(row0._tr.tc_lst) == 3, (
        f"split must restore one tc per call, got {len(row0._tr.tc_lst)}: {row0._tr.xml}"
    )
    assert "gridSpan" not in row0._tr.xml, f"gridSpan must be gone: {row0._tr.xml}"
    # The restored second cell is a fresh empty cell — with the pre-A7 no-op
    # the merged cell expanded over it and read "Changed".
    assert t.cell(0, 1).text == ""


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_split_cell_unmerged_refused(tmp_path):
    """A7 / audit V8 (INV-2): splitting a cell that is NOT horizontally
    merged is an honest refusal (OOX-E-088) — the pre-A7 route reported
    accepted=true while restoring zero cells."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(
        src,
        [
            {"op": "docx_add_table", "anchor": "para:0", "rows": 2, "cols": 2,
             "data": [["A", "B"], ["1", "2"]]},
            {"op": "docx_split_cell", "table": "table:0", "row": 0, "col": 0},
        ],
        out,
        "OOX-E-088",
    )


# ----------------------------------------------------------------------
# Wave C4 (audit C7/P19/C12/C18): docx_add_section, docx_delete_style,
# and the vertical/rectangular docx_merge_cells extension.  Each op is
# read back with python-docx (D1 doctrine) and cross-checked against the
# NATIVE library behaviour — the encodings must match byte-for-byte in
# structure (vMerge restart/continue, gridSpan-before-vMerge schema order,
# the CT_SectPr clone + w:type section break, dangling style references).
# ----------------------------------------------------------------------


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_merge_cells_vertical(tmp_path):
    """C18/P3b: a vertical merge (row_end > row, one column) moves the lower
    cell's content into the origin, marks the origin `w:vMerge restart` and
    the lower cell a bare `w:vMerge` (continue) holding one empty paragraph —
    matching python-docx `_Cell.merge()` exactly."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{"op": "docx_merge_cells", "table": "table:0", "row": 0,
                  "row_end": 1, "col_start": 0, "col_end": 0}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    t = d.tables[0]
    row0, row1 = t.rows[0]._tr, t.rows[1]._tr
    # A pure vertical merge swallows nothing horizontally: one tc per row.
    assert len(row0.tc_lst) == 2 and len(row1.tc_lst) == 2
    # Origin (0,0): vMerge restart; content "A" + moved "1" = "A1".
    tc00 = row0.tc_lst[0]
    vm = tc00.tcPr.find(qn("w:vMerge"))
    assert vm is not None and vm.get(qn("w:val")) == "restart", row0.xml
    assert "".join(n.text or "" for n in tc00.iter(qn("w:t"))) == "A1"
    # Continuation (1,0): bare vMerge (the ECMA-376 continue default), empty.
    tc10 = row1.tc_lst[0]
    vm10 = tc10.tcPr.find(qn("w:vMerge"))
    assert vm10 is not None and vm10.get(qn("w:val")) is None, row1.xml
    assert "".join(n.text or "" for n in tc10.iter(qn("w:t"))) == ""


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_merge_cells_rect(tmp_path):
    """C18: a rectangular merge (rows AND columns) gives the origin gridSpan +
    vMerge restart in CT_TcPr schema order (gridSpan BEFORE vMerge) and
    accumulates every merged cell's content row-major — python-docx parity."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{"op": "docx_merge_cells", "table": "table:0", "row": 0,
                  "row_end": 1, "col_start": 0, "col_end": 1}], out)
    d = docx.Document(out)  # D1
    t = d.tables[0]
    row0, row1 = t.rows[0]._tr, t.rows[1]._tr
    # Both rows collapse to ONE tc (the horizontal cells are swallowed).
    assert len(row0.tc_lst) == 1 and len(row1.tc_lst) == 1
    tc00 = row0.tc_lst[0]
    gs = tc00.tcPr.find(qn("w:gridSpan"))
    assert gs is not None and gs.get(qn("w:val")) == "2", row0.xml
    vm = tc00.tcPr.find(qn("w:vMerge"))
    assert vm is not None and vm.get(qn("w:val")) == "restart", row0.xml
    # gridSpan precedes vMerge in tcPr (ECMA-376 CT_TcPr sequence).
    names = [c.tag.split("}")[-1] for c in tc00.tcPr]
    assert names.index("gridSpan") < names.index("vMerge"), names
    # Origin accumulates all four cells row-major: "A"+"B"+"1"+"2".
    assert "".join(n.text or "" for n in tc00.iter(qn("w:t"))) == "AB12"
    # Continuation row: gridSpan=2 + bare vMerge continue, empty.
    tc10 = row1.tc_lst[0]
    assert tc10.tcPr.find(qn("w:gridSpan")).get(qn("w:val")) == "2"
    assert tc10.tcPr.find(qn("w:vMerge")).get(qn("w:val")) is None


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_merge_cells_degenerate_refused(tmp_path):
    """C18/P3b (INV-2): a degenerate 1x1 "merge" (col_end == col_start with no
    row_end) is an honest OOX-E-094 refusal — the pre-A1 route reported
    accepted=true while writing NOTHING."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply_expect_reject(
        src,
        [{"op": "docx_merge_cells", "table": "table:0", "row": 0,
          "col_start": 0, "col_end": 0}],
        out,
        "OOX-E-094",
    )


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_split_cell_vertical_unmerge(tmp_path):
    """C4/A7 close-out (audit §10.5 C4): the INVERSE of the vertical merge —
    docx_split_cell on ANY cell of a vMerge run removes w:vMerge from the
    whole run and leaves independent cells.  python-docx 1.2.0 has NO
    split/unmerge API (only merge), so parity = the output LOADS and the
    read-back shows no vMerge + independent cell content."""
    src, merged_p, out = (tmp_path / "in.docx", tmp_path / "merged.docx",
                          tmp_path / "out.docx")
    _base_docx(src, with_table=True)
    # Vertical merge of (0,0)-(1,0): origin keeps "A1", continuation goes bare.
    _apply(src, [{"op": "docx_merge_cells", "table": "table:0", "row": 0,
                  "row_end": 1, "col_start": 0, "col_end": 0}], merged_p)
    # Split FROM THE CONTINUATION cell (1,0) — naming any cell of the run
    # splits the whole thing, origin above included.
    _apply(merged_p, [{"op": "docx_split_cell", "table": "table:0", "row": 1,
                       "col": 0}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    t = d.tables[0]
    row0, row1 = t.rows[0]._tr, t.rows[1]._tr
    # No vMerge survives anywhere in the table.
    assert "vMerge" not in t._tbl.xml, t._tbl.xml
    # Independent cells: one tc per row (nothing structural changed), the
    # origin keeps the accumulated "A1", the former continuation is empty
    # (the merge moved its content up — the split does not fabricate it back).
    assert len(row0.tc_lst) == 2 and len(row1.tc_lst) == 2
    assert "".join(n.text or "" for n in row0.tc_lst[0].iter(qn("w:t"))) == "A1"
    assert "".join(n.text or "" for n in row1.tc_lst[0].iter(qn("w:t"))) == ""
    # The untouched column survives.
    assert t.cell(0, 1).text == "B"
    assert t.cell(1, 1).text == "2"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_section(tmp_path):
    """C7/P19: docx_add_section mirrors python-docx `add_section(start_type)` —
    the section count grows by exactly one and the new last section reports
    the requested start_type (read back with python-docx)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_add_section", "start_type": "continuous"}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    assert len(d.sections) == 2, "section count must grow by exactly one"
    assert d.sections[-1].start_type == WD_SECTION_START.CONTINUOUS
    # The outgoing (first) section keeps the default NEW_PAGE start.
    assert d.sections[0].start_type == WD_SECTION_START.NEW_PAGE


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_section_default_new_page(tmp_path):
    """C7: an absent start_type is NEW_PAGE — python-docx's setter REMOVES the
    `w:type` element rather than writing `w:val="nextPage"`, so the read-back
    start_type is NEW_PAGE and no w:type element is emitted."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_add_section"}], out)
    d = docx.Document(out)  # D1
    assert len(d.sections) == 2
    assert d.sections[-1].start_type == WD_SECTION_START.NEW_PAGE
    # No w:type element anywhere in the body (NEW_PAGE == absence).
    assert "w:type" not in d.element.body.xml


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_section_refuses_invalid_type(tmp_path):
    """C7 (INV-2): an unrecognised start_type is an honest OOX-E-092 refusal,
    validated BEFORE any mutation — no half-inserted section is written."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(
        src,
        [{"op": "docx_add_section", "start_type": "diagonally"}],
        out,
        "OOX-E-092",
    )


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_delete_style(tmp_path):
    """C12: docx_delete_style removes the w:style element (python-docx
    `style.delete()`); references are NOT rewritten, so a paragraph that used
    the deleted style reads back with the default style name — and the package
    still loads (D1)."""
    src = tmp_path / "in.docx"
    mid, out = tmp_path / "mid.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_set_style_ext", "style_id": "GuardStyle",
         "name": "Guard Style", "style_type": "paragraph"},
        {"op": "assign_style", "elem": "para:1", "style_id": "GuardStyle"},
    ], mid)
    dm = docx.Document(mid)
    assert "Guard Style" in [s.name for s in dm.styles]
    assert dm.paragraphs[1].style.name == "Guard Style"
    _apply(mid, [{"op": "docx_delete_style", "style_id": "GuardStyle"}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    assert "Guard Style" not in [s.name for s in d.styles]
    # The dangling reference falls back to the default style (python-docx
    # behaviour: CT_Style.delete() never rewrites pStyle references).
    assert d.paragraphs[1].style.name == "Normal"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_delete_style_refuses_unknown(tmp_path):
    """C12 (INV-2): deleting an unknown styleId is an honest OOX-E-093 refusal
    — never a silent no-op."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(
        src,
        [{"op": "docx_delete_style", "style_id": "NoSuchStyle"}],
        out,
        "OOX-E-093",
    )


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_section_props(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "docx_set_section_props", "section_index": 0,
        "orientation": "landscape", "margin_top_pt": 36, "margin_left_pt": 54,
        "columns": 2,
    }], out)
    s = docx.Document(out).sections[0]
    assert s.orientation == WD_ORIENT.LANDSCAPE
    assert round(s.top_margin.pt) == 36
    assert round(s.left_margin.pt) == 54


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_break_list_style(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_set_list_props", "elem": "para:1", "level": 1,
         "list_type": "bullet", "restart": True},
        {"op": "docx_insert_break", "anchor": "para:0", "break_type": "page"},
        {"op": "docx_set_style_ext", "style_id": "Heading1", "bold": True,
         "color": "112233", "font_size_pt": 28},
    ], out)
    d = docx.Document(out)
    assert any("w:br" in p._p.xml for p in d.paragraphs)
    assert "numId" in d.paragraphs[-1]._p.xml
    h = next(s for s in d.styles if s.name == "Heading 1")
    assert h.font.bold is True
    assert str(h.font.color.rgb) == "112233"
    assert h.font.size.pt == 28


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_header_footer_and_cell_props(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_set_header_footer", "kind": "header",
         "variant": "default", "content": "My Header"},
        {"op": "docx_set_header_footer", "kind": "footer",
         "variant": "first", "content": "First Footer"},
        {"op": "docx_add_table", "anchor": "para:0", "rows": 1, "cols": 1},
        {"op": "docx_set_cell_props", "table": "table:0", "row": 0, "col": 0,
         "shading": "FFFF00", "valign": "center", "width_pt": 80},
    ], out)
    d = docx.Document(out)
    s = d.sections[0]
    assert s.header.paragraphs[0].text == "My Header"
    assert s.first_page_footer.paragraphs[0].text == "First Footer"
    cell = d.tables[0].cell(0, 0)
    shd = cell._tc.tcPr.find(qn("w:shd"))
    assert shd is not None and shd.get(qn("w:fill")) == "FFFF00"
    assert cell.vertical_alignment is not None


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_note_preserves_existing(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_add_note", "note_type": "footnote",
         "anchor": "para:0", "content": "first note"},
        {"op": "docx_add_note", "note_type": "endnote",
         "anchor": "para:1", "content": "end note"},
    ], out)
    # D1: the output LOADS in python-docx (package + document.xml parse).
    # python-docx 1.2.0 exposes no footnote/endnote API (verified: no
    # footnotes/endnotes surface on Document or its oxml module), so the
    # VALUE assertions below stay on the raw part bytes — the loadability
    # check is the library's, the value pin is the XML's.
    d = docx.Document(out)
    assert d.paragraphs[0].text.startswith("Heading")
    assert d.paragraphs[1].text == "First paragraph"
    with zipfile.ZipFile(out) as z:
        foot = z.read("word/footnotes.xml").decode()
        end = z.read("word/endnotes.xml").decode()
        doc = z.read("word/document.xml").decode()
    assert "first note" in foot and 'w:id="1"' in foot
    assert "end note" in end and 'w:id="1"' in end
    assert "footnoteReference" in doc and "endnoteReference" in doc


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_reply_and_resolve_comment(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    d = docx.Document()
    p = d.add_paragraph("Commented paragraph")
    d.add_comment(p.runs[0], text="original")
    d.save(src)
    _apply(src, [
        {"op": "docx_reply_comment", "comment": "comment:0",
         "content": "reply text", "author": "Oracle"},
        {"op": "docx_resolve_comment", "comment": "comment:0", "resolved": True},
    ], out)
    d2 = docx.Document(out)
    texts = [c.text for c in d2.comments]
    assert any("reply text" in t for t in texts)
    with zipfile.ZipFile(out) as z:
        ext = z.read("word/commentsExtended.xml").decode()
    assert 'w15:done="1"' in ext


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_para_props(tmp_path):
    """Wave C1 (audit C10 / ranked finding 5): paragraph-level direct
    formatting.  python-docx is the read-back oracle (D1): every field must
    round-trip through the library's own API, the pPr children must follow
    the ECMA-376 CT_PPr schema order, and a second alignment-only op must
    merge without clobbering the rest (A10-style partial patch)."""
    src = tmp_path / "in.docx"
    out = tmp_path / "out.docx"
    out2 = tmp_path / "out2.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "docx_set_para_props",
        "elem": "para:1",
        "alignment": "justify",
        "indent_left_pt": 36,
        "first_line_pt": 18,
        "spacing_before_pt": 6,
        "spacing_after_pt": 12,
        "line_spacing": 1.5,
        "keep_next": True,
        "page_break_before": True,
        "shading": "FFFF00",
    }], out)
    d = docx.Document(out)
    p = d.paragraphs[1]
    pf = p.paragraph_format
    assert p.alignment == WD_ALIGN_PARAGRAPH.JUSTIFY
    assert pf.left_indent == Pt(36)
    assert pf.first_line_indent == Pt(18)
    assert pf.space_before == Pt(6)
    assert pf.space_after == Pt(12)
    assert pf.line_spacing == 1.5
    assert pf.keep_with_next is True
    assert pf.page_break_before is True
    # Raw XML: justify serializes as w:val="both", shading as w:shd/w:fill,
    # pPr leads the paragraph (CT_P sequence) and its children follow the
    # CT_PPr schema order.
    xml = p._p.xml
    assert 'w:val="both"' in xml
    assert 'w:fill="FFFF00"' in xml
    assert xml.index("<w:pPr>") < xml.index("<w:r>")
    ppr_xml = re.search(r"<w:pPr>(.*?)</w:pPr>", xml, re.S).group(1)
    names = re.findall(r"<w:(\w+)[ />]", ppr_xml)
    assert names == ["keepNext", "pageBreakBefore", "shd", "spacing", "ind", "jc"], names
    # Merge semantics: an alignment-only second patch must preserve every
    # other property (nothing silently reset).
    _apply(out, [{"op": "docx_set_para_props", "elem": "para:1",
                  "alignment": "center"}], out2)
    d2 = docx.Document(out2)
    p2 = d2.paragraphs[1]
    pf2 = p2.paragraph_format
    assert p2.alignment == WD_ALIGN_PARAGRAPH.CENTER
    assert pf2.left_indent == Pt(36)
    assert pf2.first_line_indent == Pt(18)
    assert pf2.space_before == Pt(6)
    assert pf2.space_after == Pt(12)
    assert pf2.line_spacing == 1.5
    assert pf2.keep_with_next is True
    assert pf2.page_break_before is True
    with zipfile.ZipFile(out2) as z:
        doc2 = z.read("word/document.xml").decode()
    assert 'w:fill="FFFF00"' in doc2


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_para_props_refusals(tmp_path):
    """Honest refusals (A1/INV-2): an invalid enum value and a contradictory
    first-line/hanging pair refuse with OOX-E-089; an unmatched paragraph
    target refuses with OOX-E-081 — never a silent no-op or coercion."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(src, [{"op": "docx_set_para_props", "elem": "para:1",
                                "alignment": "sideways"}], out, "OOX-E-089")
    _apply_expect_reject(src, [{"op": "docx_set_para_props", "elem": "para:1",
                                "first_line_pt": 18, "hanging_pt": 18}],
                         out, "OOX-E-089")
    _apply_expect_reject(src, [{"op": "docx_set_para_props", "elem": "para:99",
                                 "alignment": "center"}], out, "OOX-E-081")


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_list_props_ppr_position(tmp_path):
    """C1 close-out (audit §10.5): docx_set_list_props on a paragraph WITHOUT
    a pPr must create the w:pPr as the FIRST child of w:p (CT_P sequence) —
    the pre-C1 route appended pPr+numPr at the END, which is schema-invalid.
    python-docx loads the output and the numbering reads back at level 1."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_set_list_props", "elem": "para:1", "level": 1,
                  "list_type": "bullet", "restart": True}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    p = d.paragraphs[1]
    assert p.text == "First paragraph"
    xml = p._p.xml
    # pPr is literally the paragraph's FIRST child element (CT_P sequence).
    first = list(p._p)[0]
    assert first.tag == qn("w:pPr"), xml
    assert xml.index("<w:pPr>") < xml.index("<w:r>"), xml
    # numPr carries the requested level + a numId (the bullet default).
    ppr = p._p.find(qn("w:pPr"))
    numpr = ppr.find(qn("w:numPr"))
    assert numpr is not None, xml
    assert numpr.find(qn("w:ilvl")).get(qn("w:val")) == "1", xml
    assert numpr.find(qn("w:numId")).get(qn("w:val")) is not None, xml


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_para_props_shading_pattern(tmp_path):
    """C1 close-out (audit §10.5): shading_pattern validates against the
    COMPLETE ECMA-376 ST_Shd enumeration (38 values, wml.xsd) — a valid value
    (horzStripe) writes and reads back.  The MS-DOC Ipat names (none /
    darkHorizontal / darkVertical / lightHorizontal / lightVertical) are NOT
    ST_Shd members — they name a DIFFERENT enum (ipatDkHorizontal maps to the
    ST_Shd value horzStripe) — and refuse with OOX-E-089 (INV-2) instead of
    landing schema-invalid <w:shd w:val="..."> markup."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_set_para_props", "elem": "para:1",
                  "shading": "FFFF00", "shading_pattern": "horzStripe"}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    p = d.paragraphs[1]
    ppr = p._p.find(qn("w:pPr"))
    shd = ppr.find(qn("w:shd"))
    assert shd is not None, p._p.xml
    assert shd.get(qn("w:val")) == "horzStripe", p._p.xml
    assert shd.get(qn("w:fill")) == "FFFF00", p._p.xml
    # The MS-DOC Ipat names are a different enum — honest refusals (a fresh
    # output path: the reject helper asserts no output file is written).
    for bad in ("none", "darkHorizontal", "darkVertical",
                "lightHorizontal", "lightVertical"):
        _apply_expect_reject(src, [{"op": "docx_set_para_props", "elem": "para:1",
                                    "shading_pattern": bad}],
                             tmp_path / "reject.docx", "OOX-E-089")


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_style_ext_schema_order(tmp_path):
    """C1 close-out (audit §10.5): docx_set_style_ext must slot the style's
    w:pPr BEFORE its w:rPr (CT_Style child sequence) and the rPr/pPr children
    at their CT_RPr / CT_PPr schema positions — the pre-C1 route appended
    rPr then pPr at the END (schema-invalid) and each child in write order.
    A fresh style id keeps the DOM clean for the strict order assertions."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_set_style_ext", "style_id": "GPStyle",
                  "name": "GP Oracle", "style_type": "paragraph",
                  "bold": True, "italic": True, "font_name": "Inter",
                  "font_size_pt": 14, "color": "112233", "underline": True,
                  "alignment": "center", "numbering_id": 2}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    s = next(st for st in d.styles if st.style_id == "GPStyle")
    assert s.font.bold is True
    assert s.font.italic is True
    assert s.font.name == "Inter"
    assert s.font.size.pt == 14
    assert str(s.font.color.rgb) == "112233"
    assert s.font.underline is True
    # Raw XML: the strict schema orders — parsed with ElementTree so the
    # assertions read DIRECT children only (a regex would also match the
    # ilvl/numId nested inside numPr).
    W = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"
    with zipfile.ZipFile(out) as z:
        root = ET.fromstring(z.read("word/styles.xml"))
    style_el = next(
        el for el in root.iter(W + "style") if el.get(W + "styleId") == "GPStyle"
    )
    # CT_Style: name < pPr < rPr (the pre-C1 route appended rPr then pPr).
    names = [el.tag[len(W):] for el in style_el]
    assert names == ["name", "pPr", "rPr"], names
    # CT_RPr: write order was b, i, u, rFonts, sz, color.
    rpr_names = [el.tag[len(W):] for el in style_el.find(W + "rPr")]
    assert rpr_names == ["rFonts", "b", "i", "color", "sz", "u"], rpr_names
    # CT_PPr: write order was jc, then numPr.
    ppr_names = [el.tag[len(W):] for el in style_el.find(W + "pPr")]
    assert ppr_names == ["numPr", "jc"], ppr_names


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_hyperlink_readback(tmp_path):
    """Wave C3 (audit W10/R22/G2): the pre-existing DOCX AddHyperlink route,
    sanity-checked with the python-docx read-back oracle (the route was already
    covered by sweep_docx_add_hyperlink; C3 adds the library-level read-back).
    The hyperlink address round-trips through python-docx and the external
    relationship lands in word/_rels/document.xml.rels."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "add_hyperlink",
        "target": "https://example.com/docx",
        "elem": "para:1",
        "tooltip": "Doc Tip",
    }], out)
    _validate_ok(out)
    d = docx.Document(out)
    p = d.paragraphs[1]
    assert p.hyperlinks, "no hyperlink surfaced on the paragraph"
    assert p.hyperlinks[0].address == "https://example.com/docx"
    with zipfile.ZipFile(out) as z:
        rels = z.read("word/_rels/document.xml.rels").decode()
    assert "relationships/hyperlink" in rels, rels
    assert "https://example.com/docx" in rels, rels
    assert 'TargetMode="External"' in rels, rels


def test_docx_set_table_props_readback(tmp_path):
    """B5 (workplan 2026-12-30, landed 2026-12-31): the docx_set_table_props
    route — the python-docx 1.2.0 ``Table.alignment`` / ``Table.autofit`` /
    ``Table.table_direction`` surface.  Read-back ground truth:
    ``table.alignment == WD_TABLE_ALIGNMENT.CENTER`` (the same enum view
    python-docx 1.2.0 returns), ``table.autofit is False`` (``w:tblLayout
    w:type="fixed"``), and ``table.table_direction is True`` (the
    ``bidiVisual.val`` bool view: RTL ≡ True, the python-docx getter's
    actual return type).  The emitted ``w:tblPr`` children sit in ECMA-376
    CT_TblPr order (bidiVisual < tblW < jc < tblLayout) — a wrong order is
    schema-invalid, so the byte-level check rides along."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{
        "op": "docx_set_table_props",
        "table": "table:0",
        "alignment": "center",
        "autofit": False,
        "table_direction": "rtl",
    }], out)
    _validate_ok(out)
    d = docx.Document(out)
    t = d.tables[0]
    from docx.enum.table import WD_TABLE_ALIGNMENT
    assert t.alignment == WD_TABLE_ALIGNMENT.CENTER, t.alignment
    assert t.autofit is False, t.autofit
    assert t.table_direction is True, t.table_direction
    # Byte-level CT_TblPr child order.
    with zipfile.ZipFile(out) as z:
        xml = z.read("word/document.xml").decode()
    tblpr = xml[xml.find("<w:tblPr>"):xml.find("</w:tblPr>")]
    order = ["bidiVisual", "tblW", "jc", "tblLayout"]
    pos = [tblpr.find("<w:%s" % n) for n in order]
    assert all(p >= 0 for p in pos), tblpr
    assert pos == sorted(pos), tblpr
    # Merge semantics: a second op touching the other two spellings keeps
    # reading back through python-docx (LEFT → "left", LTR → the
    # ``bidiVisual.val`` False view, autofit True → "autofit").
    out2 = tmp_path / "out2.docx"
    _apply(out, [{
        "op": "docx_set_table_props",
        "table": "table:0",
        "alignment": "left",
        "autofit": True,
        "table_direction": "ltr",
    }], out2)
    _validate_ok(out2)
    d2 = docx.Document(out2)
    t2 = d2.tables[0]
    assert t2.alignment == WD_TABLE_ALIGNMENT.LEFT, t2.alignment
    assert t2.autofit is True, t2.autofit
    assert t2.table_direction is False, t2.table_direction
    # The bare-element → w:val="0" flip must UPDATE the element in place,
    # never duplicate it.
    with zipfile.ZipFile(out2) as z:
        xml2 = z.read("word/document.xml").decode()
    tblpr2 = xml2[xml2.find("<w:tblPr>"):xml2.find("</w:tblPr>")]
    assert tblpr2.count("<w:bidiVisual") == 1, tblpr2
    assert tblpr2.count("<w:jc") == 1, tblpr2
    assert tblpr2.count("<w:tblLayout") == 1, tblpr2


def test_docx_add_nested_table_readback(tmp_path):
    """B6 (workplan 2026-12-30, landed 2026-12-31): the docx_add_nested_table
    route — the python-docx 1.2.0 ``_Cell.add_table`` surface.  Read-back:
    the target cell exposes exactly one nested table with the requested
    row/col counts and cell texts; the outer table's grid survives (the
    2×2 outer reads back untouched — gridSpan/vMerge churn would corrupt
    it); ``stichos validate`` stays green; and the nested table is
    ADDRESSABLE afterwards: the whole-tree ``table:1`` ordinal edits the
    nested table's cell (the pre-B6 top-level-only addressing refused here)
    while the outer cells stay untouched."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{
        "op": "docx_add_nested_table",
        "table": "table:0",
        "row": 1,
        "col": 1,
        "rows": 2,
        "cols": 3,
        "data": [["n00", "n01", "n02"], ["n10", "n11", "n12"]],
    }], out)
    _validate_ok(out)
    d = docx.Document(out)
    t = d.tables[0]
    # The outer grid survives: 2×2, original texts intact.
    assert len(t.rows) == 2 and len(t.columns) == 2, (len(t.rows), len(t.columns))
    assert t.cell(0, 0).text == "A" and t.cell(0, 1).text == "B"
    assert t.cell(1, 0).text == "1"
    assert t.cell(1, 1).text.startswith("2"), t.cell(1, 1).text
    # The nested table: one per target cell, 2×3, texts verbatim.
    cell = t.cell(1, 1)
    assert len(cell.tables) == 1, len(cell.tables)
    nt = cell.tables[0]
    assert len(nt.rows) == 2 and len(nt.columns) == 3
    assert nt.cell(0, 0).text == "n00" and nt.cell(1, 2).text == "n12"
    # The nested table carries its own grid: 3 columns inside a 2-col outer.
    with zipfile.ZipFile(out) as z:
        xml = z.read("word/document.xml").decode()
    assert xml.count("<w:tblGrid>") == 2, "outer grid + nested grid"
    # The python-docx serialization: table then a bare trailing paragraph
    # inside the tc (a cell must not end on a table).
    assert "</w:tbl><w:p/></w:tc>" in xml, xml[xml.find("</w:tbl>"):][:60]
    # Round-trip edit: the nested table is addressable via the whole-tree
    # ordinal (the B6 addressing change), and the edit lands INSIDE it.
    out2 = tmp_path / "out2.docx"
    _apply(out, [{
        "op": "docx_set_table_cell",
        "table": "table:1",
        "row": 0,
        "col": 0,
        "content": "EDITED",
    }], out2)
    _validate_ok(out2)
    d2 = docx.Document(out2)
    nt2 = d2.tables[0].cell(1, 1).tables[0]
    assert nt2.cell(0, 0).text == "EDITED", nt2.cell(0, 0).text
    assert d2.tables[0].cell(0, 0).text == "A", "outer cells must not move"


# ---------------------------------------------------------------------------
# W4 XLSX write-parity oracle (openpyxl read-back; raw XML where openpyxl has
# no API — e.g. the workbookProtection password attribute, which openpyxl's
# reader rejects outright).
# ---------------------------------------------------------------------------


def _base_xlsx(path):
    """Minimal openpyxl-authored workbook: one 'Data' sheet with strings, a
    numeric cell and one formula (openpyxl stores no cached value)."""
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "Name"
    ws["B1"] = "Value"
    ws["C1"] = "=A1*2"
    ws["A2"] = "Alpha"
    ws["B2"] = 42
    wb.save(path)


def _sheetnames(path):
    return openpyxl.load_workbook(path).sheetnames


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_sheet_ops_cycle(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    # The writer validates each batch against the ORIGINAL workbook snapshot,
    # so chained sheet ops run one batch per invocation.
    _apply(src, [{"op": "add_sheet", "sheet_name": "Extra", "position": 0}], out)
    assert _sheetnames(out) == ["Extra", "Data"]
    s2 = tmp_path / "s2.xlsx"
    _apply(out, [
        {"op": "rename_sheet", "sheet_name": "Extra", "new_name": "Renamed"},
        {"op": "copy_sheet", "sheet_name": "Data", "new_name": "DataCopy"},
    ], s2)
    assert _sheetnames(s2) == ["Renamed", "Data", "DataCopy"]
    s3 = tmp_path / "s3.xlsx"
    _apply(s2, [
        {"op": "reorder_sheet", "sheet_name": "DataCopy", "position": 0},
        {"op": "delete_sheet", "sheet_name": "DataCopy"},
    ], s3)
    assert _sheetnames(s3) == ["Renamed", "Data"]
    with zipfile.ZipFile(s3) as z:
        names = z.namelist()
    # The added sheet's part survives; the copy's part was removed.
    assert "xl/worksheets/sheet2.xml" in names
    assert not any("sheet3" in n for n in names), names


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_merge_and_unmerge_cells(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "merge_cells", "sheet_name": "Data", "range": "E3:F4"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert [str(r) for r in ws.merged_cells.ranges] == ["E3:F4"]
    un = tmp_path / "un.xlsx"
    _apply(out, [{"op": "unmerge_cells", "sheet_name": "Data", "range": "E3:F4"}],
           un)
    ws2 = openpyxl.load_workbook(un)["Data"]
    assert list(ws2.merged_cells.ranges) == []
    with zipfile.ZipFile(un) as z:
        sheet = next(n for n in z.namelist() if n.startswith("xl/worksheets/"))
        assert "mergeCells" not in z.read(sheet).decode()


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_write_formula_no_cached_value(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "write_formula", "cell_ref": "C3", "formula": "=1+1"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert ws["C3"].value == "=1+1"
    # Refuse-eval policy: no cached <v> is ever invented.
    ws_cached = openpyxl.load_workbook(out, data_only=True)["Data"]
    assert ws_cached["C3"].value is None


def _shared_strings_xlsx(path):
    """Hand-built workbook with Excel-native shared-string encoding: every
    string cell is `t="s"` indexing into `xl/sharedStrings.xml`.  openpyxl's
    writer emits `t="inlineStr"` and never produces a sharedStrings part, so
    the package is constructed as raw zip entries (the V1-blocker encoding the
    corpus previously lacked).  A1->si[0] "Alpha", B1->si[1] "Beta & Co"
    (ampersand escaped), B2 numeric, B3 reuses si[0] — count=3 references,
    uniqueCount=2."""
    sst = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"'
        ' count="3" uniqueCount="2">'
        "<si><t>Alpha</t></si><si><t>Beta &amp; Co</t></si></sst>"
    )
    sheet = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
        "<sheetData>"
        '<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>'
        '<row r="2"><c r="B2"><v>42</v></c><c r="B3" t="s"><v>0</v></c></row>'
        "</sheetData></worksheet>"
    )
    styles = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">'
        '<fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts>'
        '<fills count="2"><fill><patternFill patternType="none"/></fill>'
        '<fill><patternFill patternType="gray125"/></fill></fills>'
        '<borders count="1"><border><left/><right/><top/><bottom/>'
        "<diagonal/></border></borders>"
        '<cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/>'
        "</cellStyleXfs>"
        '<cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/>'
        "</cellXfs>"
        '<cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/>'
        "</cellStyles></styleSheet>"
    )
    entries = {
        "[Content_Types].xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-'
            'package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.'
            'openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
            '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/'
            'vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
            '<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.'
            'openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>'
            '<Override PartName="/xl/styles.xml" ContentType="application/vnd.'
            'openxmlformats-officedocument.spreadsheetml.styles+xml"/>'
            "</Types>"
        ),
        "_rels/.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/'
            'relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.'
            'org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>'
            "</Relationships>"
        ),
        "xl/workbook.xml": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"'
            ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
            '<sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>'
        ),
        "xl/_rels/workbook.xml.rels": (
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/'
            'relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/'
            '2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>'
            '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/'
            '2006/relationships/sharedStrings" Target="sharedStrings.xml"/>'
            '<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/'
            '2006/relationships/styles" Target="styles.xml"/></Relationships>'
        ),
        "xl/worksheets/sheet1.xml": sheet,
        "xl/sharedStrings.xml": sst,
        "xl/styles.xml": styles,
    }
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_value_shared_string(tmp_path):
    """A2 / audit V1: `set_cell_value` on a `t="s"` cell must append a new
    `<si>` to the shared-string table, bump `uniqueCount`, and repoint the
    cell's `<v>` — never replace the index with literal text.  openpyxl must
    load the result and resolve every cell correctly."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _shared_strings_xlsx(src)
    # Baseline: openpyxl resolves the shared strings.
    ws0 = openpyxl.load_workbook(src)["Data"]
    assert ws0["A1"].value == "Alpha"
    _apply(src, [{"op": "set_cell_value", "cell": "A1", "value": "world"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    # The target cell now resolves to the new value ...
    assert ws["A1"].value == "world"
    # ... while untouched cells are unchanged (B3 still reuses the original
    # si[0], B1's ampersand is intact, B2 is still numeric).
    assert ws["B1"].value == "Beta & Co"
    assert ws["B2"].value == 42
    assert ws["B3"].value == "Alpha"
    # The table grew by exactly one <si>; uniqueCount was bumped to match.
    with zipfile.ZipFile(out) as z:
        sst = z.read("xl/sharedStrings.xml").decode()
    assert sst.count("<si>") == 3
    assert 'uniqueCount="3"' in sst
    # The appended entry is the new value; the originals are preserved.
    assert "<si><t>world</t></si>" in sst
    assert "<si><t>Alpha</t></si>" in sst
    assert "<si><t>Beta &amp; Co</t></si>" in sst


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_value_numeric_to_string_loads(tmp_path):
    """A3 / audit V1 follow-up: a string value onto a numeric (untyped) cell
    must convert it to a loadable string type.  openpyxl LOADS the result and
    the cell reads back as the string (data_type 's') — never as a corrupt
    untyped <v> that openpyxl tries to parse as a number (the V1 corruption
    class).  _base_xlsx's B2 is numeric (42); the value carries & and < > to
    prove escaping."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_cell_value", "cell": "B2", "value": "a & b <c>"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert ws["B2"].value == "a & b <c>"
    assert ws["B2"].data_type == "s", ws["B2"].data_type
    # Untouched cells survive.
    assert ws["A2"].value == "Alpha"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_value_numeric_keeps_numeric(tmp_path):
    """A numeric-looking value onto a numeric cell keeps the numeric path
    (undisturbed): openpyxl reads it back as a number (data_type 'n')."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_cell_value", "cell": "B2", "value": "123"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert ws["B2"].value == 123
    assert ws["B2"].data_type == "n", ws["B2"].data_type


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_value_formula_refused(tmp_path):
    """A3: setting a value on a formula cell is an honest refusal (OOX-E-084) —
    replacing the cached result would silently contradict the formula.  _base_xlsx's
    C1 is =A1*2 (a formula cell)."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply_expect_reject(
        src, [{"op": "set_cell_value", "cell": "C1", "value": "x"}], out, "OOX-E-084"
    )


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_value_rich_inlinestr_whole_replace(tmp_path):
    """G1 (X1): `set_cell_value` on a RICH inlineStr cell — the shape openpyxl
    writes for a `CellRichText` value (`t="inlineStr"` with multiple `<r>` runs,
    raw-verified) — must replace the WHOLE `<is>` content with the requested
    value.  The pre-G1 route spliced only the FIRST run's `<t>`, leaving the
    stale formatting runs in place: openpyxl read back the concatenation
    ("VIA-ID-A1 red plain") instead of the requested value."""
    from openpyxl.cell.text import InlineFont

    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = CellRichText(
        TextBlock(InlineFont(b=True), "VIA-ID-A1"),
        TextBlock(InlineFont(i=True), " red plain"),
    )
    ws["B1"] = "plain"
    wb.save(src)
    # Baseline: the raw XML proves the rich inlineStr shape (>= 2 <r> runs).
    with zipfile.ZipFile(src) as z:
        sheet0 = z.read("xl/worksheets/sheet1.xml").decode()
    a1_before = re.search(r'<c r="A1".*?</c>', sheet0).group(0)
    assert a1_before.count("<r>") >= 2, a1_before
    _apply(src, [{"op": "set_cell_value", "cell": "A1", "value": "REPLACED-OK"}], out)
    # openpyxl rich_text read-back: EXACTLY the requested value.
    ws = openpyxl.load_workbook(out, rich_text=True)["Data"]
    assert ws["A1"].value == "REPLACED-OK", ws["A1"].value
    # The default load agrees, and no stale run text survives anywhere.
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert ws2["A1"].value == "REPLACED-OK", ws2["A1"].value
    with zipfile.ZipFile(out) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
    a1_after = re.search(r'<c r="A1".*?</c>', sheet).group(0)
    assert "<r>" not in a1_after, f"stale rich runs survived: {a1_after}"
    assert "red plain" not in sheet
    # Untouched cell survives.
    assert ws2["B1"].value == "plain"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_id_addressed_roundtrip(tmp_path):
    """A11 / audit V15 (OD3-B): `inspect` emits content-hash cell ids
    (`id-…`) but the xlsx write routes matched only native refs (`"A1"`) —
    an inspect-emitted id was a silent no-op (pre-A1) / a refusal (post-A1).
    The decision is to ACCEPT BOTH: native-ref match first, then id-index
    resolution.  This is the e2e proof of the inspect→apply id round-trip:
    take a REAL emitted cell id, apply `set_cell_value` through it, and
    assert openpyxl LOADS the output (D1) and the CORRECT cell changed."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    # inspect → take a real emitted cell id (the first cell: entry is
    # cell:0,0 = A1, whose path proves the mapping).
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(src), "--json"],
        capture_output=True, text=True,
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    cells = [e for e in result.get("element_ids_sample", [])
             if e.get("kind", "").startswith("cell:")]
    assert cells, result.get("element_ids_sample")
    entry = cells[0]
    assert entry["kind"] == "cell:0,0", entry
    assert entry["path"].endswith("/cell:0,0"), entry
    cell_id = entry["id"]
    assert cell_id.startswith("id-"), cell_id
    # apply through the inspect-emitted id → A1 becomes the new value.
    _apply(src, [{"op": "set_cell_value", "cell": cell_id, "value": "world"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert ws["A1"].value == "world"
    # the CORRECT cell changed — untouched cells survive.
    assert ws["B2"].value == 42
    assert ws["A2"].value == "Alpha"
    # a genuinely unknown id still refuses honestly (OOX-E-081, no sidecar).
    _apply_expect_reject(
        src, [{"op": "set_cell_value", "cell": "id-deadbeef", "value": "x"}],
        tmp_path / "rej.xlsx", "OOX-E-081",
    )


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_rich_readback(tmp_path):
    """A5 / audit V5: `set_cell_rich` writes the run schema into a real rich
    `<is>` that openpyxl reads back with `rich_text=True`.  The CellRun schema
    maps to CT_Font: `bold`→<b/>, `color` (6-digit RGB)→<color rgb="00RRGGBB"/>,
    `size`→<sz/>, `strikethrough`→<strike/>.  openpyxl returns each formatted run
    as a TextBlock and a formatting-free run as a plain str."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(
        src,
        [
            {
                "op": "set_cell_rich",
                "cell": "A1",
                "runs": [
                    {"text": "Bold", "bold": True, "color": "FF0000"},
                    {"text": " and ", "size": 14.0},
                    {"text": "strike", "strikethrough": True},
                    {"text": " done"},
                ],
            }
        ],
        out,
    )
    ws = openpyxl.load_workbook(out, rich_text=True)["Data"]
    v = ws["A1"].value
    assert isinstance(v, CellRichText), type(v).__name__
    joined = "".join(it.text if isinstance(it, TextBlock) else it for it in v)
    assert joined == "Bold and strike done", joined
    blocks = [it for it in v if isinstance(it, TextBlock)]
    # bold + 6-digit color → openpyxl ARGB "00FF0000"
    assert blocks[0].text == "Bold"
    assert blocks[0].font.b is True
    assert blocks[0].font.color.rgb == "00FF0000"
    # size round-trips as points
    assert blocks[1].text == " and "
    assert blocks[1].font.sz == 14.0
    # strikethrough
    assert blocks[2].text == "strike"
    assert blocks[2].font.strike is True
    # a formatting-free run reads back as a plain str (not a TextBlock)
    assert v[-1] == " done"
    assert isinstance(v[-1], str) and not isinstance(v[-1], TextBlock)
    # untouched cells survive
    assert ws["B2"].value == 42
    assert ws["A2"].value == "Alpha"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_rich_replaces_content(tmp_path):
    """A5 / audit V5: the write REPLACES the cell's content with a single rich
    `<is>` — the pre-A5 route APPENDED a second `<is>` beside the old `<v>`/`<is>`
    (schema-invalid; openpyxl read the OLD value).  A1 was "Name"; after the write
    the cell carries exactly one `<is>`, no `<v>`, t="inlineStr", and openpyxl
    reads the marker — never "Name"."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    marker = "ZZRICHREPLACESZ"
    _apply(
        src,
        [{"op": "set_cell_rich", "cell": "A1", "runs": [{"text": marker, "bold": True}]}],
        out,
    )
    with zipfile.ZipFile(out) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
    cell = re.search(r'<c r="A1".*?</c>', sheet).group(0)
    assert 't="inlineStr"' in cell, cell
    assert cell.count("<is>") == 1, f"expected exactly one <is>: {cell}"
    assert "<v>" not in cell, f"stale <v> survived: {cell}"
    ws = openpyxl.load_workbook(out, rich_text=True)["Data"]
    v = ws["A1"].value
    assert isinstance(v, CellRichText)
    joined = "".join(it.text if isinstance(it, TextBlock) else it for it in v)
    assert joined == marker, joined
    assert "Name" not in joined


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_rich_shared_string_converts(tmp_path):
    """A5: a rich write onto a `t="s"` (shared-string) cell CONVERTS it to
    `t="inlineStr"` with one rich `<is>` — it never appends a rich `<si>` to the
    SST (the reader only surfaces inline runs; SST runs flatten on read, audit
    R11).  The SST is untouched, and the other shared-string cells still resolve."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _shared_strings_xlsx(src)
    # Baseline: A1 resolves through the SST.
    assert openpyxl.load_workbook(src)["Data"]["A1"].value == "Alpha"
    marker = "ZZSSRICHZ"
    _apply(
        src,
        [{"op": "set_cell_rich", "cell": "A1", "runs": [{"text": marker, "bold": True}]}],
        out,
    )
    with zipfile.ZipFile(out) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
        sst = z.read("xl/sharedStrings.xml").decode()
    cell = re.search(r'<c r="A1".*?</c>', sheet).group(0)
    assert 't="inlineStr"' in cell, cell
    assert cell.count("<is>") == 1, cell
    assert "<v>" not in cell, cell
    # The conversion is single-part: the SST did not grow.
    assert sst.count("<si>") == 2, sst
    ws = openpyxl.load_workbook(out, rich_text=True)["Data"]
    v = ws["A1"].value
    assert isinstance(v, CellRichText)
    assert "".join(it.text if isinstance(it, TextBlock) else it for it in v) == marker
    # Untouched shared-string / numeric cells still resolve.
    assert ws["B1"].value == "Beta & Co"
    assert ws["B3"].value == "Alpha"
    assert ws["B2"].value == 42


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_rich_formula_refused(tmp_path):
    """A5 / audit V5: a rich write onto a formula cell is an honest refusal
    (OOX-E-086) — the `set_cell_rich` mirror of OOX-E-084.  Rich content would
    silently contradict the formula or corrupt its cached result.  _base_xlsx's
    C1 is =A1*2."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply_expect_reject(
        src,
        [
            {
                "op": "set_cell_rich",
                "cell": "C1",
                "runs": [{"text": "x", "bold": True}],
            }
        ],
        out,
        "OOX-E-086",
    )


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_insert_rows_cols_shift(tmp_path):
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "x"
    ws["B1"] = "=A1*2"
    ws["C1"] = "=Other!A1"
    ws["A2"] = "y"
    ws["B2"] = "=$A$1+1"
    ws["A3"] = "z"
    ws["B3"] = "=Data!A1"
    wb.create_sheet("Other")["A1"] = "o"
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [
        {"op": "insert_rows", "sheet_name": "Data", "at": 1, "count": 1},
        {"op": "insert_cols", "sheet_name": "Data", "at": 1, "count": 1},
    ], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    # Everything shifted one row down and one column right; same-sheet refs
    # shifted per the ref-shift engine, $-anchored refs and refs qualified
    # with ANOTHER sheet stayed byte-identical.
    assert ws2["B2"].value == "x"
    assert ws2["C2"].value == "=B2*2"
    assert ws2["D2"].value == "=Other!A1"
    assert ws2["B3"].value == "y"
    assert ws2["C3"].value == "=$A$1+1"
    assert ws2["B4"].value == "z"
    assert ws2["C4"].value == "=Data!B2"
    assert ws2["A1"].value is None


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_delete_rows_cols_shift(tmp_path):
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "x"
    ws["B1"] = "=A1*2"
    ws["A2"] = "y"
    ws["B2"] = 42
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [
        {"op": "delete_rows", "sheet_name": "Data", "at": 1, "count": 1},
        {"op": "delete_cols", "sheet_name": "Data", "at": 1, "count": 1},
    ], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    # Row 1 deleted (rows shift up), then column A deleted: only the numeric
    # cell survives, at A1.
    assert ws2["A1"].value == 42
    assert ws2["B1"].value is None
    assert ws2["A2"].value is None


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_sort_range_ascending(tmp_path):
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "Name"
    ws["B1"] = "Value"
    ws["A2"] = "Alpha"
    ws["B2"] = 42
    ws["A3"] = "Beta"
    ws["B3"] = 7
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "sort_range", "sheet_name": "Data", "range": "A1:B3",
                  "sort_col": 1, "descending": False}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert [ws2.cell(row=r, column=1).value for r in (1, 2, 3)] == \
        ["Alpha", "Beta", "Name"]
    # Whole-cell records move row-wise: the B column follows its row.
    assert [ws2.cell(row=r, column=2).value for r in (1, 2, 3)] == [42, 7, "Value"]


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_sort_range_descending(tmp_path):
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "Name"
    ws["B1"] = "Value"
    ws["A2"] = "Alpha"
    ws["B2"] = 42
    ws["A3"] = "Beta"
    ws["B3"] = 7
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "sort_range", "sheet_name": "Data", "range": "A1:B3",
                  "sort_col": 1, "descending": True}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    # Descending by column A: Name, Beta, Alpha — whole-cell records move
    # row-wise, so the B column follows.
    assert [ws2.cell(row=r, column=1).value for r in (1, 2, 3)] == \
        ["Name", "Beta", "Alpha"]
    assert [ws2.cell(row=r, column=2).value for r in (1, 2, 3)] == \
        ["Value", 7, 42]


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_sort_range_inverted_refused(tmp_path):
    # C6 (audit G14, probe 22): an INVERTED range (end cell BEFORE start
    # cell) refuses with OOX-E-056 — the op docstring has promised this
    # since W4, but the pre-C6 route silently normalized the endpoints and
    # "sorted" the normalized span (accepted=true, data untouched).
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for r, vals in enumerate([[3, "c"], [1, "a"], [2, "b"]], start=1):
        for c, v in enumerate(vals, start=1):
            ws.cell(row=r, column=c, value=v)
    wb.save(src)
    ops_path = tmp_path / "ops.json"
    for inverted in ("ZZ1:AA3", "A5:A1"):
        ops_path.write_text(json.dumps([{"op": "sort_range", "sheet_name": "Data",
                                         "range": inverted, "sort_col": 1}]))
        proc = subprocess.run(
            [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
             "--apply", "--direct", "--json"],
            capture_output=True, text=True,
        )
        result = json.loads(proc.stdout)
        assert result.get("accepted") is False, (inverted, result)
        codes = [d.get("code") for d in result.get("diagnostics") or []]
        assert "OOX-E-056" in codes, (inverted, result)
        assert result.get("output_path") is None, result
    # No sidecar written for the refused batch.
    assert not (tmp_path / "in.edited.xlsx").exists()
    # A VALID range still sorts (the refusal is endpoint-order-only).
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "sort_range", "sheet_name": "Data", "range": "A1:B3",
                  "sort_col": 1, "descending": False}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert [ws2.cell(row=r, column=1).value for r in (1, 2, 3)] == [1, 2, 3]


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_row_col_dim_outline_level(tmp_path):
    # C6 (audit G15/C10, probe 7): set_row_col_dim writes the ECMA-376
    # grouping attrs (outlineLevel/collapsed) and MERGES into an existing
    # <col>/<row> (unsupplied attrs survive).  Also proves the index basis:
    # col_index is 0-BASED by default (col_index=2 → column C), and
    # index_basis="one" opts into the 1-based InsertRows convention.
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "x"
    # Pre-existing col C width (openpyxl-authored <col>) — the merge target.
    ws.column_dimensions["C"].width = 11.5
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "set_row_col_dim", "sheet_name": "Data",
                  "col_index": 2, "outline_level": 1, "collapsed": True,
                  "row_index": 0, "height": 30.0}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    # 0-based col_index=2 → column C; outlineLevel round-trips through
    # openpyxl's column_dimensions, and the pre-existing width survives.
    col_c = ws2.column_dimensions["C"]
    assert col_c.outlineLevel == 1, col_c.outlineLevel
    assert col_c.collapsed is True, col_c.collapsed
    assert col_c.width == 11.5, col_c.width
    # row_index=0 (0-based) → row 1: height merged onto the existing row;
    # outline_level/collapsed apply to BOTH targets (col and row).
    assert ws2.row_dimensions[1].height == 30.0
    assert ws2.row_dimensions[1].outlineLevel == 1
    assert ws2.row_dimensions[1].collapsed is True

    # index_basis="one": col_index=3 addresses column C the same way.
    out2 = tmp_path / "out2.xlsx"
    _apply(src, [{"op": "set_row_col_dim", "sheet_name": "Data",
                  "col_index": 3, "outline_level": 2, "index_basis": "one"}],
           out2)
    ws3 = openpyxl.load_workbook(out2)["Data"]
    assert ws3.column_dimensions["C"].outlineLevel == 2

    # outline_level > 7 refuses honestly (OOX-E-097, INV-2).
    ops_path = tmp_path / "ops-oob.json"
    ops_path.write_text(json.dumps([{"op": "set_row_col_dim", "sheet_name": "Data",
                                     "col_index": 0, "outline_level": 8}]))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--json"],
        capture_output=True, text=True,
    )
    result = json.loads(proc.stdout)
    assert result.get("accepted") is False, result
    codes = [d.get("code") for d in result.get("diagnostics") or []]
    assert "OOX-E-097" in codes, result
    assert result.get("output_path") is None, result
    assert not (tmp_path / "in.edited.xlsx").exists()


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_auto_filter_preserves_criteria(tmp_path):
    # C6 (audit G10, probe 29): re-setting the auto-filter range on a sheet
    # WITH filterColumn criteria PRESERVES the criteria — the @ref is
    # repointed and the children survive (the pre-C6 route replaced the
    # whole <autoFilter> element and destroyed the criteria).
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for i, v in enumerate(["keep", "drop", "keep"], start=1):
        ws.cell(row=i, column=1, value=v)
    ws.auto_filter.ref = "A1:A3"
    ws.auto_filter.filterColumn.append(
        openpyxl.worksheet.filters.FilterColumn(
            colId=0,
            filters=openpyxl.worksheet.filters.Filters(filter=["keep"]),
        )
    )
    wb.save(src)
    # Sanity: the fixture carries the criteria (openpyxl ground truth).
    ws0 = openpyxl.load_workbook(src)["Data"]
    assert ws0.auto_filter.ref == "A1:A3"
    assert [fc.colId for fc in ws0.auto_filter.filterColumn] == [0]

    # Same-range re-set: ref stays, criteria survive.
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:A3"}], out)
    ws1 = openpyxl.load_workbook(out)["Data"]
    assert ws1.auto_filter.ref == "A1:A3", ws1.auto_filter.ref
    assert [fc.colId for fc in ws1.auto_filter.filterColumn] == [0]
    assert ws1.auto_filter.filterColumn[0].filters.filter == ["keep"]

    # New-range re-set: ref repointed, criteria STILL survive.
    out2 = tmp_path / "out2.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B2"}], out2)
    ws2 = openpyxl.load_workbook(out2)["Data"]
    assert ws2.auto_filter.ref == "A1:B2", ws2.auto_filter.ref
    assert [fc.colId for fc in ws2.auto_filter.filterColumn] == [0]
    assert ws2.auto_filter.filterColumn[0].filters.filter == ["keep"]
    # Exactly one autoFilter element (no duplicate left behind).
    with zipfile.ZipFile(out2) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
    assert sheet.count("<autoFilter ") == 1, sheet


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_auto_filter_criteria_write(tmp_path):
    # C6-closure tranche (audit §10.5 C6): the additive filter_columns
    # operand WRITES new <filterColumn> criteria — openpyxl reads them back
    # through ws.auto_filter (the add_filter_column layout:
    # <filterColumn colId><filters><filter val/></filters></filterColumn>).
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for r, vals in enumerate([["keep", "a"], ["drop", "b"], ["keep", "c"]], start=1):
        for c, v in enumerate(vals, start=1):
            ws.cell(row=r, column=c, value=v)
    wb.save(src)

    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B3",
                  "filter_columns": [
                      {"col_id": 0, "values": ["keep", "drop"]},
                      {"col_id": 1, "values": ["b"]},
                  ]}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert ws2.auto_filter.ref == "A1:B3", ws2.auto_filter.ref
    fcs = ws2.auto_filter.filterColumn
    assert [fc.colId for fc in fcs] == [0, 1]
    assert fcs[0].filters.filter == ["keep", "drop"]
    assert fcs[1].filters.filter == ["b"]
    _validate_ok(out)

    # Replace semantics: a re-supply REPLACES the old criteria (set
    # semantics — not an append) and repoints the @ref.
    out2 = tmp_path / "out2.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B2",
                  "filter_columns": [
                      {"col_id": 1, "values": ["only"]},
                  ]}], out2)
    ws3 = openpyxl.load_workbook(out2)["Data"]
    assert ws3.auto_filter.ref == "A1:B2", ws3.auto_filter.ref
    fcs3 = ws3.auto_filter.filterColumn
    assert [fc.colId for fc in fcs3] == [1]
    assert fcs3[0].filters.filter == ["only"]
    _validate_ok(out2)

    # Malformed operands refuse honestly (OOX-E-099, INV-2): a duplicate
    # col_id within one op, an empty values list, and a col_id outside the
    # range's column span — no output file for any of them.
    for what, cols in [
        ("duplicate-col-id", [{"col_id": 0, "values": ["a"]},
                              {"col_id": 0, "values": ["b"]}]),
        ("empty-values", [{"col_id": 0, "values": []}]),
        ("col-id-outside-span", [{"col_id": 5, "values": ["a"]}]),
    ]:
        rej = tmp_path / f"rej-{what}.xlsx"
        _apply_expect_reject(
            src,
            [{"op": "set_auto_filter", "sheet_name": "Data",
              "range": "A1:B2", "filter_columns": cols}],
            rej, "OOX-E-099",
        )


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_auto_filter_customfilters_top10_write(tmp_path):
    # G4 (Wave G, X3): the customFilters/top10 operands WRITE — the openpyxl
    # FilterColumn(customFilters=CustomFilters(...)/top10=Top10(...)) model.
    # Read-back assertions follow what openpyxl 3.1.5 ACTUALLY round-trips
    # (verified by experiment: `fc.customFilters._and` + `fc.customFilters.
    # customFilter` list of (operator, val); `fc.top10.top/.percent/.val/
    # .filterVal` — the rank attribute is ECMA @val, NOT "rank"), plus the
    # raw XML for the attribute spellings openpyxl doesn't model as fields.
    from openpyxl.worksheet.filters import (CustomFilter, CustomFilters,
                                            FilterColumn, Top10)

    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for r, vals in enumerate([["a", 10], ["b", 20], ["c", 30]], start=1):
        for c, v in enumerate(vals, start=1):
            ws.cell(row=r, column=c, value=v)
    wb.save(src)

    # customFilters (AND-joined, two operated conditions) + top10 (bottom,
    # percent, with filterVal) on separate columns — one op.
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B3",
                  "filter_columns": [
                      {"col_id": 0,
                       "custom_filters": [
                           {"operator": "greaterThan", "val": "5"},
                           {"operator": "lessThan", "val": "25"}],
                       "custom_filters_and": True},
                      {"col_id": 1,
                       "top10": {"top": False, "percent": True,
                                 "val": 10, "filter_val": 15.5}},
                  ]}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert ws2.auto_filter.ref == "A1:B3", ws2.auto_filter.ref
    fcs = ws2.auto_filter.filterColumn
    assert [fc.colId for fc in fcs] == [0, 1]
    # customFilters read-back (openpyxl's own model).
    cf0 = fcs[0].customFilters
    assert cf0 is not None, "col 0 must carry customFilters"
    assert cf0._and is True
    assert [(c.operator, c.val) for c in cf0.customFilter] == [
        ("greaterThan", "5"), ("lessThan", "25")]
    assert fcs[0].filters is None
    # top10 read-back (openpyxl's own model — val is the rank value).
    t1 = fcs[1].top10
    assert t1 is not None, "col 1 must carry top10"
    assert t1.top is False
    assert t1.percent is True
    assert t1.val == 10.0
    assert t1.filterVal == 15.5
    _validate_ok(out)

    # Raw XML: the openpyxl-verified attribute spellings (and="1", the
    # operator/val pair, top/percent/val/filterVal on <top10/>).  Attribute
    # ORDER differs from openpyxl's emission (stichos serialises in BTreeMap
    # order — semantically irrelevant, both are valid XML).
    with zipfile.ZipFile(out) as z:
        sheet = z.read("xl/worksheets/sheet1.xml").decode()
    assert '<customFilters and="1">' in sheet, sheet
    assert '<customFilter operator="greaterThan" val="5"/>' in sheet, sheet
    assert '<customFilter operator="lessThan" val="25"/>' in sheet, sheet
    assert '<top10 filterVal="15.5" percent="1" top="0" val="10"/>' in sheet, sheet

    # Operator default: an omitted operator is written as "equal" (the
    # ECMA/openpyxl default — openpyxl materialises its own the same way);
    # an unset custom_filters_and omits the attribute (emit-what-is-set).
    out2 = tmp_path / "out2.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B3",
                  "filter_columns": [
                      {"col_id": 0,
                       "custom_filters": [{"val": "42"}]},
                  ]}], out2)
    ws3 = openpyxl.load_workbook(out2)["Data"]
    cf1 = ws3.auto_filter.filterColumn[0].customFilters
    assert [(c.operator, c.val) for c in cf1.customFilter] == [("equal", "42")]
    assert cf1._and is None
    with zipfile.ZipFile(out2) as z:
        sheet2 = z.read("xl/worksheets/sheet1.xml").decode()
    assert "<customFilters>" in sheet2 and "and=" not in sheet2.split(
        "<autoFilter")[1].split("</autoFilter>")[0], sheet2

    # Minimal top10: val only — top/percent/filterVal omitted (the ECMA
    # defaults apply; openpyxl serialises unset Top10 fields the same way).
    out3 = tmp_path / "out3.xlsx"
    _apply(src, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B3",
                  "filter_columns": [
                      {"col_id": 1, "top10": {"val": 2}},
                  ]}], out3)
    ws4 = openpyxl.load_workbook(out3)["Data"]
    t2 = ws4.auto_filter.filterColumn[0].top10
    assert t2.val == 2.0
    assert t2.top is None and t2.percent is None and t2.filterVal is None
    with zipfile.ZipFile(out3) as z:
        sheet3 = z.read("xl/worksheets/sheet1.xml").decode()
    assert '<top10 val="2"/>' in sheet3, sheet3

    # Replace semantics: a re-supply REPLACES the old criteria (the C6 set
    # semantics extend to the new kinds).
    out4 = tmp_path / "out4.xlsx"
    _apply(out, [{"op": "set_auto_filter", "sheet_name": "Data",
                  "range": "A1:B3",
                  "filter_columns": [
                      {"col_id": 0,
                       "custom_filters": [{"operator": "notEqual", "val": "0"}],
                       "custom_filters_and": False},
                  ]}], out4)
    ws5 = openpyxl.load_workbook(out4)["Data"]
    fcs5 = ws5.auto_filter.filterColumn
    assert [fc.colId for fc in fcs5] == [0]
    cf2 = fcs5[0].customFilters
    assert cf2._and is False
    assert [(c.operator, c.val) for c in cf2.customFilter] == [("notEqual", "0")]
    assert fcs5[0].top10 is None
    _validate_ok(out4)

    # Malformed operands refuse honestly (OOX-E-099 — the existing
    # autofilter-criteria refusal code, INV-2): no criterion kind, two
    # criterion kinds (CT_FilterColumn is a choice), empty custom_filters,
    # custom_filters_and without custom_filters, empty condition val, unknown
    # operator, three conditions (CT_CustomFilters maxOccurs=2), top10 val
    # zero — no output file for any of them.
    for what, cols in [
        ("no-criterion", [{"col_id": 0}]),
        ("values+top10", [{"col_id": 0, "values": ["a"],
                           "top10": {"val": 5}}]),
        ("values+custom", [{"col_id": 0, "values": ["a"],
                            "custom_filters": [{"val": "5"}]}]),
        ("empty-custom", [{"col_id": 0, "custom_filters": []}]),
        ("and-without-custom", [{"col_id": 0, "custom_filters_and": True}]),
        ("empty-val", [{"col_id": 0,
                        "custom_filters": [{"operator": "greaterThan",
                                            "val": ""}]}]),
        ("unknown-operator", [{"col_id": 0,
                               "custom_filters": [{"operator":
                                                   "greaterThanOrEqualTo",
                                                   "val": "5"}]}]),
        ("three-conditions", [{"col_id": 0,
                               "custom_filters": [{"val": "1"}, {"val": "2"},
                                                  {"val": "3"}]}]),
        ("top10-val-zero", [{"col_id": 0, "top10": {"val": 0}}]),
    ]:
        rej = tmp_path / f"rej-{what}.xlsx"
        _apply_expect_reject(
            src,
            [{"op": "set_auto_filter", "sheet_name": "Data",
              "range": "A1:B2", "filter_columns": cols}],
            rej, "OOX-E-099",
        )


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_comment_and_replace(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_cell_comment", "sheet_name": "Data",
                  "cell_ref": "A1", "text": "first", "author": "Author"}], out)
    ws = openpyxl.load_workbook(out)["Data"]
    assert ws["A1"].comment.text == "first"
    assert ws["A1"].comment.author == "Author"
    with zipfile.ZipFile(out) as z:
        part = next(n for n in z.namelist() if "comments" in n)
        assert "<commentList>" in z.read(part).decode()
    rep = tmp_path / "rep.xlsx"
    _apply(out, [{"op": "set_cell_comment", "sheet_name": "Data",
                  "cell_ref": "A1", "text": "second", "author": "Other"}], rep)
    ws2 = openpyxl.load_workbook(rep)["Data"]
    assert ws2["A1"].comment.text == "second"
    assert ws2["A1"].comment.author == "Other"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_comment_reuses_openpyxl_part(tmp_path):
    # An openpyxl-authored comment part is reused (not duplicated) and the
    # text/author are replaced in place.
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "Name"
    ws["A1"].comment = Comment("original", "Author")
    wb.save(src)
    out = tmp_path / "out.xlsx"
    _apply(src, [{"op": "set_cell_comment", "sheet_name": "Data",
                  "cell_ref": "A1", "text": "replaced", "author": "Oracle"}], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    assert ws2["A1"].comment.text == "replaced"
    assert ws2["A1"].comment.author == "Oracle"
    with zipfile.ZipFile(out) as z:
        # Exactly one comments XML part survives (no duplicate); openpyxl also
        # ships a VML display drawing, which is not a comments part.
        parts = [n for n in z.namelist()
                 if "comments" in n and n.endswith(".xml")
                 and not n.startswith("xl/drawings/")]
    assert len(parts) == 1, parts


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_comment_on_added_sheet(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "add_sheet", "sheet_name": "Extra", "position": None}], out)
    c = tmp_path / "c.xlsx"
    _apply(out, [{"op": "set_cell_comment", "sheet_name": "Extra",
                  "cell_ref": "B2", "text": "on added sheet", "author": "Oracle"}], c)
    ws = openpyxl.load_workbook(c)["Extra"]
    assert ws["B2"].comment.text == "on added sheet"
    assert ws["B2"].comment.author == "Oracle"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_workbook_protection_flags(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_workbook_protection", "protect_structure": True,
                  "protect_windows": True}], out)
    wb = openpyxl.load_workbook(out)
    # openpyxl surfaces workbookProtection via Workbook.security.
    assert wb.security is not None
    assert wb.security.lockStructure is True
    assert wb.security.lockWindows is True
    # A6 (audit V6): CT_WorkbookProtection has no plaintext `password`
    # attribute — the flag-only write must never emit one (it would make the
    # whole workbook unloadable in openpyxl).
    with zipfile.ZipFile(out) as z:
        wbxml = z.read("xl/workbook.xml").decode()
    assert "password=" not in wbxml, wbxml


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_workbook_protection_password_refused(tmp_path):
    # A6 (audit V6): the pre-fix writer emitted a non-spec `password=`
    # attribute on <workbookProtection>; openpyxl HARD-CRASHED on load while
    # stichos reported accepted.  The route now refuses honestly (OOX-E-087:
    # workbook password hashing is not implemented) and writes no output.
    src = tmp_path / "in.xlsx"
    _base_xlsx(src)
    ops_path = tmp_path / "ops.json"
    ops_path.write_text(json.dumps([{"op": "set_workbook_protection",
                                     "password": "secret",
                                     "protect_structure": True}]))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--json"],
        capture_output=True, text=True,
    )
    result = json.loads(proc.stdout)
    assert result.get("accepted") is False, result
    codes = [d.get("code") for d in result.get("diagnostics") or []]
    assert "OOX-E-087" in codes, result
    assert result.get("output_path") is None, result
    # No sidecar written either (<stem>.edited.<ext> is the no-output convention).
    assert not (tmp_path / "in.edited.xlsx").exists()


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_sheet_protection_password_loads(tmp_path):
    # D1 (audit V6 follow-up): the sheet-protection `password=` attribute IS
    # spec-legal on CT_SheetProtection (the workbook-level one is not), so the
    # sheet route keeps writing it — assert the output LOADS in openpyxl and
    # the protection state is readable (§10's note conflated the two paths).
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_sheet_protection", "sheet_name": "Data",
                  "password": "secret", "protect_sheet": True,
                  "protect_content": True}], out)
    wb = openpyxl.load_workbook(out)
    ws = wb["Data"]
    assert ws.protection.sheet is True


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_style_merges_existing_props(tmp_path):
    """A10 / audit V7 probe M10: set_cell_style must MERGE — read the cell's
    existing xf and override ONLY the supplied props.  The pre-A10 route was
    destructive: it built the new xf from the op's props alone and reset every
    unlisted class (font name/size/color, number_format, fill, border,
    alignment) to style index 0 / defaults.

    A1 carries a non-default font (Courier New / 20 / green) + 0.00% number
    format + solid yellow fill + centered alignment, and the op supplies bold
    ONLY — name/size/color/numfmt/fill/alignment must all survive.  B1
    exercises override-vs-inherit: a supplied font_color overrides the
    existing color while the unsupplied classes inherit.  C1 has no `s`
    attribute — the base case inherits the xf-0 semantics and applies bold on
    top.  openpyxl is the ground truth for the read-back; the output must
    LOAD (D1 loadability)."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "styled"
    ws["B1"] = "override-target"
    ws["C1"] = "base-case"
    ws["A1"].font = openpyxl.styles.Font(name="Courier New", size=20,
                                         color="FF008000")
    ws["A1"].number_format = "0.00%"
    ws["A1"].fill = openpyxl.styles.PatternFill(fill_type="solid",
                                                fgColor="FFFFFF00")
    ws["A1"].alignment = openpyxl.styles.Alignment(horizontal="center",
                                                    wrap_text=True)
    ws["B1"].font = openpyxl.styles.Font(name="Cambria", size=12)
    wb.save(src)
    # The unstyled cell's default font name, as openpyxl reads it back from
    # the SAVED file — the base-case merge must preserve it.
    base_font_name = openpyxl.load_workbook(src)["Data"]["C1"].font.name
    _apply(src, [
        {"op": "set_cell_style", "cell_ref": "A1", "bold": True},
        {"op": "set_cell_style", "cell_ref": "B1", "font_color": "#FF0000"},
        {"op": "set_cell_style", "cell_ref": "C1", "bold": True},
    ], out)
    ws2 = openpyxl.load_workbook(out)["Data"]
    a = ws2["A1"]
    assert a.font.name == "Courier New", a.font.name
    assert a.font.size == 20, a.font.size
    assert a.font.bold is True, a.font.bold
    assert str(a.font.color.rgb) == "FF008000", a.font.color
    assert a.number_format == "0.00%", a.number_format
    assert a.fill.fill_type == "solid", a.fill
    assert str(a.fill.fgColor.rgb) == "FFFFFF00", a.fill.fgColor
    assert a.alignment.horizontal == "center", a.alignment
    assert a.alignment.wrap_text is True, a.alignment
    b = ws2["B1"]
    assert str(b.font.color.rgb) == "FFFF0000", b.font.color
    assert b.font.name == "Cambria", b.font.name
    assert b.font.size == 12, b.font.size
    assert b.font.bold is not True, b.font.bold
    c = ws2["C1"]
    assert c.font.bold is True, c.font.bold
    assert c.font.name == base_font_name, (c.font.name, base_font_name)


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_conditional_formatting_kinds(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [
        {"op": "set_conditional_format", "sheet_name": "Data", "sqref": "E2:E4",
         "cf_type": "top10", "rank": 2, "bottom": True, "priority": 1},
        {"op": "set_conditional_format", "sheet_name": "Data", "sqref": "F2:F4",
         "cf_type": "containsText", "operator": "containsText", "text": "lorem",
         "priority": 2},
        {"op": "set_conditional_format", "sheet_name": "Data", "sqref": "G2:G4",
         "cf_type": "dataBar", "color": "FF6363", "min_type": "min",
         "min_value": "0", "max_type": "max", "max_value": "0", "priority": 3},
        {"op": "set_conditional_format", "sheet_name": "Data", "sqref": "H2:H4",
         "cf_type": "iconSet", "icon_set": "3Arrows", "reverse": True,
         "priority": 4},
        {"op": "set_conditional_format", "sheet_name": "Data", "sqref": "I2:I4",
         "cf_type": "formula", "formula": "I2>1", "priority": 5},
    ], out)
    ws = openpyxl.load_workbook(out)["Data"]
    rules = {}
    for cf in ws.conditional_formatting:
        for r in cf.rules:
            rules[str(cf.sqref)] = r
    assert set(rules) == {"E2:E4", "F2:F4", "G2:G4", "H2:H4", "I2:I4"}
    top = rules["E2:E4"]
    assert top.type == "top10" and top.rank == 2 and top.bottom is True
    ct = rules["F2:F4"]
    assert ct.type == "containsText" and ct.operator == "containsText"
    assert ct.text == "lorem"
    db = rules["G2:G4"]
    assert db.type == "dataBar" and db.dataBar is not None
    assert len(db.dataBar.cfvo) == 2
    assert db.dataBar.color.rgb.endswith("FF6363")
    icons = rules["H2:H4"]
    assert icons.type == "iconSet" and icons.iconSet is not None
    assert icons.iconSet.iconSet == "3Arrows"
    assert len(icons.iconSet.cfvo) == 3 and icons.iconSet.reverse is True
    expr = rules["I2:I4"]
    # The op-level cf_type "formula" is written as the OOXML ST_CfType
    # "expression" (Excel/openpyxl both use "expression").
    assert expr.type == "expression" and expr.formula == ["I2>1"]


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_data_validation_matrix(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [
        {"op": "set_data_validation", "cell_ref": "K2", "validation_type": "whole",
         "formula1": "1", "formula2": "10", "operator": "between",
         "prompt": "enter 1-10", "prompt_title": "Prompt", "error": "out of range",
         "error_title": "Error", "show_input_message": True,
         "show_error_message": True, "error_style": "stop"},
        {"op": "set_data_validation", "cell_ref": "K5", "validation_type": "list",
         "formula1": '"a,b,c"', "prompt": "pick one",
         "show_input_message": True, "allow_blank": True},
    ], out)
    ws = openpyxl.load_workbook(out)["Data"]
    dvs = {str(dv.sqref): dv for dv in ws.data_validations.dataValidation}
    assert set(dvs) == {"K2", "K5"}
    whole = dvs["K2"]
    assert whole.type == "whole"
    assert whole.formula1 == "1" and whole.formula2 == "10"
    assert whole.operator == "between"
    assert whole.prompt == "enter 1-10" and whole.promptTitle == "Prompt"
    assert whole.error == "out of range" and whole.errorTitle == "Error"
    assert whole.errorStyle == "stop"
    assert whole.showInputMessage is True and whole.showErrorMessage is True
    lst = dvs["K5"]
    assert lst.type == "list"
    assert lst.formula1 == '"a,b,c"'
    assert lst.prompt == "pick one"
    assert lst.showInputMessage is True and lst.allowBlank is True


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_cell_hyperlink_readback(tmp_path):
    """Wave C3 (audit W10/R22/G2): the pre-existing XLSX SetCellHyperlink route
    (W4), verified e2e with the openpyxl read-back oracle.  C3 adds the
    library-level read-back (the route itself was already covered by
    sweep_xlsx_set_cell_hyperlink): the target URL and tooltip round-trip
    through openpyxl's `cell.hyperlink`."""
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [
        {"op": "set_cell_hyperlink", "cell_ref": "A1",
         "target_url": "https://example.com/xlsx", "tooltip": "XL Tip"},
        {"op": "set_cell_hyperlink", "cell_ref": "A2",
         "target_url": "mailto:someone@example.com", "tooltip": None},
    ], out)
    _validate_ok(out)
    wb = openpyxl.load_workbook(out)
    ws = wb["Data"]
    a1 = ws["A1"]
    assert a1.hyperlink is not None
    assert a1.hyperlink.target == "https://example.com/xlsx"
    assert a1.hyperlink.tooltip == "XL Tip"
    a2 = ws["A2"]
    assert a2.hyperlink is not None
    assert a2.hyperlink.target == "mailto:someone@example.com"


# ---------------------------------------------------------------------------
# W5 PPTX write-parity oracle (python-pptx read-back; zipfile where the
# library has no API — e.g. the slide-delete notes/media cascade).
#
# One-batch-per-invocation semantics: within ONE apply batch, slide targets
# resolve against the ORIGINAL package snapshot — a slide added in batch N
# cannot be targeted by an op in batch N. Cross-batch chaining works.
# ---------------------------------------------------------------------------

# A 1x1 red PNG (known base64 constant — no external files).
_PNG_1X1 = (
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="
)


def _base_pptx(path):
    """Minimal python-pptx-authored deck: slide 0 from a blank layout with a
    textbox ("Base Box"), slide 1 from the title layout with title "Title One"."""
    prs = Presentation()
    s0 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    tb = s0.shapes.add_textbox(Inches(1), Inches(1), Inches(2), Inches(0.5))
    tb.text_frame.text = "Base Box"
    s1 = prs.slides.add_slide(prs.slide_layouts[0])  # Title Slide
    s1.shapes.title.text = "Title One"
    prs.save(path)


def _base_pptx_with_picture(path):
    """One blank slide carrying a single 1x1 picture (for crop/delete probes)."""
    prs = Presentation()
    s0 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    png = pathlib.Path(str(path) + ".png")
    png.write_bytes(base64.b64decode(_PNG_1X1))
    s0.shapes.add_picture(str(png), Inches(1), Inches(1), Inches(1), Inches(1))
    png.unlink()
    prs.save(path)


def _layout_part_uri(deck, slide_index):
    """The FULL part URI (ppt/slideLayouts/slideLayoutN.xml) of the layout a
    slide uses — discovered from the slide's .rels, so it never hardcodes a
    template part name. python-pptx names slide parts slide{N+1}.xml in deck
    order for decks it authors itself."""
    with zipfile.ZipFile(deck) as z:
        rels = z.read(f"ppt/slides/_rels/slide{slide_index + 1}.xml.rels").decode()
    m = re.search(r'Target="\.\./slideLayouts/(slideLayout\d+\.xml)"', rels)
    assert m, f"no slideLayout relationship in {deck} slide {slide_index}"
    return f"ppt/slideLayouts/{m.group(1)}"


def _slide_texts(slide):
    """(shape name, text) pairs of every shape carrying a non-empty text."""
    out = []
    for sh in slide.shapes:
        t = getattr(getattr(sh, "text_frame", None), "text", None)
        if t:
            out.append((sh.name, t))
    return out


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_slide_from_layout(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    # layout_ref as the FULL part URI of the blank layout (discovered, not
    # hardcoded).
    blank_uri = _layout_part_uri(src, 0)
    _apply(src, [{"op": "pptx_add_slide", "layout_ref": blank_uri}], out)
    prs = Presentation(out)
    assert len(prs.slides._sldIdLst) == 3
    new = prs.slides[2]
    assert new.slide_layout.name == "Blank"
    # The file opens and the original slides are untouched.
    assert prs.slides[0].shapes[0].text_frame.text == "Base Box"
    assert prs.slides[1].shapes.title.text == "Title One"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_slide_lifecycle_chain(tmp_path):
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    # batch1: add a slide from the TITLE layout — the cloned "Title 1"
    # placeholder gives batch2 a SetSlideText target on the new slide.
    b1 = tmp_path / "b1.pptx"
    title_uri = _layout_part_uri(src, 1)
    _apply(src, [{"op": "pptx_add_slide", "layout_ref": title_uri}], b1)
    assert len(Presentation(b1).slides._sldIdLst) == 3

    # batch2: text on the new slide (ordinal 2), duplicate slide "0", move
    # slide "1" to position 0. All targets resolve against the batch1 snapshot.
    b2 = tmp_path / "b2.pptx"
    _apply(b1, [
        {"op": "set_slide_text", "slide_id": "2", "shape_id": "Title 1",
         "text": "NEW SLIDE TEXT"},
        {"op": "pptx_duplicate_slide", "slide_id": "0"},
        {"op": "pptx_move_slide", "slide_id": "1", "position": 0},
    ], b2)
    prs = Presentation(b2)
    assert len(prs.slides._sldIdLst) == 4
    # Order after the move: [title-slide, base-slide, new-slide, copy-of-base].
    assert prs.slides[0].shapes.title.text == "Title One"
    assert ("TextBox 1", "Base Box") in _slide_texts(prs.slides[1])
    assert any(t == "NEW SLIDE TEXT" for _, t in _slide_texts(prs.slides[2]))
    # The duplicate copied the ORIGINAL slide-0 bytes (snapshot semantics).
    assert ("TextBox 1", "Base Box") in _slide_texts(prs.slides[3])

    # batch3: delete slide "0" (the title slide) — back to 3 slides and the
    # title slide is gone. (2 base + 1 added + 1 duplicated - 1 deleted = 3.)
    b3 = tmp_path / "b3.pptx"
    _apply(b2, [{"op": "pptx_delete_slide", "slide_id": "0"}], b3)
    prs = Presentation(b3)
    assert len(prs.slides._sldIdLst) == 3
    assert ("TextBox 1", "Base Box") in _slide_texts(prs.slides[0])
    assert any(t == "NEW SLIDE TEXT" for _, t in _slide_texts(prs.slides[1]))
    assert ("TextBox 1", "Base Box") in _slide_texts(prs.slides[2])
    assert not any(
        sh.has_text_frame and sh.text_frame.text == "Title One"
        for s in prs.slides for sh in s.shapes
    )


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_shape_textbox(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    _apply(src, [{
        "op": "pptx_add_shape", "slide_id": "0", "kind": "textbox",
        "text": "GUARD TB", "x_pt": 72, "y_pt": 72,
        "width_pt": 200, "height_pt": 40,
    }], out)
    prs = Presentation(out)
    s0 = prs.slides[0]
    tb = next(sh for sh in s0.shapes
              if getattr(getattr(sh, "text_frame", None), "text", None) == "GUARD TB")
    assert tb.text_frame.text == "GUARD TB"
    # pt -> EMU at 12700 per point.
    assert tb.left == pytest.approx(72 * 12700)
    assert tb.top == pytest.approx(72 * 12700)
    assert tb.width == pytest.approx(200 * 12700)
    assert tb.height == pytest.approx(40 * 12700)
    # The original textbox survives.
    assert any(t == "Base Box" for _, t in _slide_texts(s0))


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_run_text_rich(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    _apply(src, [{
        "op": "pptx_add_run_text", "slide_id": "0", "shape_id": "TextBox 1",
        "runs": [{"text": "bold red", "bold": True, "font_size_pt": 18,
                  "color": "E2483A", "font_name": "Inter"}],
        "replace": False,
    }], out)
    prs = Presentation(out)
    tb = next(sh for sh in prs.slides[0].shapes if sh.name == "TextBox 1")
    para = tb.text_frame.paragraphs[0]
    # The run APPENDED after the original "Base Box" run.
    assert [r.text for r in para.runs] == ["Base Box", "bold red"]
    run = para.runs[1]
    assert run.font.bold is True
    assert run.font.size == Pt(18)
    assert run.font.size == Emu(228600)
    assert run.font.color.rgb == RGBColor(0xE2, 0x48, 0x3A)
    assert run.font.name == "Inter"
    # The original run is untouched.
    assert para.runs[0].font.bold is None


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_table_ops(tmp_path):
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    # batch1: a 2x3 table with data.
    b1 = tmp_path / "b1.pptx"
    _apply(src, [{
        "op": "pptx_add_table", "slide_id": "0", "rows": 2, "cols": 3,
        "data": [["a", "b", "c"], ["d", "e", "f"]],
    }], b1)
    t = next(sh for sh in Presentation(b1).slides[0].shapes
             if sh.has_table).table
    assert (len(t.rows), len(t.columns)) == (2, 3)
    assert [[t.cell(r, c).text for c in range(3)] for r in range(2)] == \
        [["a", "b", "c"], ["d", "e", "f"]]

    # batch2: append a row + a column -> 3x4.
    b2 = tmp_path / "b2.pptx"
    _apply(b1, [
        {"op": "pptx_add_table_row", "slide_id": "0", "data": ["g", "h", "i"]},
        {"op": "pptx_add_table_col", "slide_id": "0", "width_pt": 50},
    ], b2)
    t = next(sh for sh in Presentation(b2).slides[0].shapes
             if sh.has_table).table
    assert (len(t.rows), len(t.columns)) == (3, 4)
    assert [t.cell(2, c).text for c in range(3)] == ["g", "h", "i"]

    # batch3: cell props on (0, 0).
    b3 = tmp_path / "b3.pptx"
    _apply(b2, [{
        "op": "pptx_set_table_cell_props", "slide_id": "0",
        "row": 0, "col": 0, "fill_color": "101A2E", "valign": "center",
    }], b3)
    cell = next(sh for sh in Presentation(b3).slides[0].shapes
                if sh.has_table).table.cell(0, 0)
    assert cell.fill.type == MSO_FILL.SOLID
    assert cell.fill.fore_color.rgb == RGBColor(0x10, 0x1A, 0x2E)
    assert cell.vertical_anchor == MSO_ANCHOR.MIDDLE


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_delete_table(tmp_path):
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    b1 = tmp_path / "b1.pptx"
    _apply(src, [{
        "op": "pptx_add_table", "slide_id": "0", "rows": 2, "cols": 3,
        "data": [["a", "b", "c"], ["d", "e", "f"]],
    }], b1)
    prs = Presentation(b1)
    tables = [sh for sh in prs.slides[0].shapes if sh.has_table]
    assert len(tables) == 1
    t = tables[0].table
    assert (len(t.rows), len(t.columns)) == (2, 3)
    assert [[t.cell(r, c).text for c in range(3)] for r in range(2)] == \
        [["a", "b", "c"], ["d", "e", "f"]]
    table_id = str(tables[0].shape_id)

    b2 = tmp_path / "b2.pptx"
    _apply(b1, [{"op": "pptx_delete_table", "slide_id": "0",
                 "shape_id": table_id}], b2)
    prs = Presentation(b2)
    assert not any(sh.has_table for sh in prs.slides[0].shapes)
    assert any(text == "Base Box" for _, text in _slide_texts(prs.slides[0]))
    assert len(prs.slides) == 2
    assert prs.slides[1].shapes.title.text == "Title One"

    b3 = tmp_path / "b3.pptx"
    _apply(b1, [{"op": "pptx_delete_table", "slide_id": "0"}], b3)
    prs = Presentation(b3)
    assert not any(sh.has_table for sh in prs.slides[0].shapes)
    assert any(text == "Base Box" for _, text in _slide_texts(prs.slides[0]))
    assert len(prs.slides) == 2


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_picture_crop(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx_with_picture(src)
    pic_id = str(next(sh for sh in Presentation(src).slides[0].shapes
                      if sh.shape_type == MSO_SHAPE_TYPE.PICTURE).shape_id)
    _apply(src, [{
        "op": "pptx_set_picture_crop", "slide_id": "0", "shape_id": pic_id,
        "crop_left": 0.1, "crop_top": 0.2,
    }], out)
    pic = next(sh for sh in Presentation(out).slides[0].shapes
               if sh.shape_type == MSO_SHAPE_TYPE.PICTURE)
    assert pic.crop_left == pytest.approx(0.1)
    assert pic.crop_top == pytest.approx(0.2)
    assert pic.crop_right == pytest.approx(0.0)
    assert pic.crop_bottom == pytest.approx(0.0)


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_delete_shape_cascade(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx_with_picture(src)
    pic_id = str(next(sh for sh in Presentation(src).slides[0].shapes
                      if sh.shape_type == MSO_SHAPE_TYPE.PICTURE).shape_id)
    _apply(src, [{"op": "pptx_delete_shape", "slide_id": "0",
                  "shape_id": pic_id}], out)
    prs = Presentation(out)
    assert len(prs.slides[0].shapes) == 0
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        media = [n for n in names if n.startswith("ppt/media/")]
        # Either no media parts remain, or every one still has an incoming rel.
        referenced = set()
        for n in names:
            if n.endswith(".rels"):
                for target in re.findall(r'Target="([^"]+)"', z.read(n).decode()):
                    referenced.add(target.split("/")[-1])
        for m in media:
            assert m.split("/")[-1] in referenced, f"unreferenced media {m}"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_delete_slide_cascade_notes(tmp_path):
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    # Give slide 1 (the title slide) notes via python-pptx.
    prs = Presentation(src)
    prs.slides[1].notes_slide.notes_text_frame.text = "Notes on slide two"
    prs.save(src)
    out = tmp_path / "out.pptx"
    _apply(src, [{"op": "pptx_delete_slide", "slide_id": "1"}], out)
    prs = Presentation(out)
    assert len(prs.slides._sldIdLst) == 1
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        # The deleted slide's notesSlide part is gone (notesMaster is a
        # package-level part and legitimately stays).
        notes_slides = [n for n in names
                        if re.match(r"ppt/notesSlides/notesSlide\d+\.xml$", n)]
        assert notes_slides == []
        # No dangling rel to a notesSlide anywhere.
        for n in names:
            if n.endswith(".rels"):
                assert "notesSlides/notesSlide" not in z.read(n).decode(), n


# ---------------------------------------------------------------------------
# Wave C7a (audit 03-python-pptx V11/V12): chart creation + delete cascades.
# ---------------------------------------------------------------------------


def _base_pptx_with_chart(path, chart_type=XL_CHART_TYPE.COLUMN_CLUSTERED):
    """One blank slide carrying a python-pptx-authored clustered chart (two
    named series, three categories) — the V12 cascade fixture. python-pptx
    wires the chart's embedded-workbook rel too, so the cascade has a real
    private part to remove."""
    prs = Presentation()
    s0 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    cd = CategoryChartData()
    cd.categories = ["North", "South", "East"]
    cd.add_series("Q1 Sales", (19.2, 22.3, 26.1))
    cd.add_series("Q2 Sales", (15.1, 18.9, 23.4))
    s0.shapes.add_chart(chart_type, Inches(1), Inches(1), Inches(6), Inches(4), cd)
    prs.save(path)


def _inspect_json(path):
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(path), "--json", "--detail", "full"],
        capture_output=True, text=True, timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    errors = [d for d in data.get("diagnostics") or [] if d.get("severity") == "error"]
    assert not errors, errors
    return data


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_column(tmp_path):
    """C7a: PptxAddChart creates a column_clustered chart. python-pptx loads
    the output and reads back type/title/categories/series/values; the B4
    reader round-trips the same data through `stichos inspect` (the written
    chart is a first-class chart part, not just bytes); the C7b scope gap
    (no embedded workbook, no externalData) is pinned."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    _apply(src, [{
        "op": "pptx_add_chart", "slide_id": "0",
        "chart_type": "column_clustered",
        "title": "Quarterly Sales",
        "categories": ["North", "South", "East"],
        "series": [
            {"name": "Q1 Sales", "values": [19.2, 22.3, 26.1]},
            {"name": "Q2 Sales", "values": [15.1, 18.9, 23.4]},
        ],
        "x_pt": 72, "y_pt": 72, "width_pt": 432, "height_pt": 252,
    }], out)
    _validate_ok(out)
    prs = Presentation(out)
    s0 = prs.slides[0]
    # The original textbox survives; the chart frame was appended.
    assert any(t == "Base Box" for _, t in _slide_texts(s0))
    gf = next(sh for sh in s0.shapes if sh.has_chart)
    # python-pptx frame naming: shape_id = max existing id + 1 (the textbox
    # here is id 2 → frame id 3), name = "Chart {shape_id - 1}".
    tb_id = max(sh.shape_id for sh in s0.shapes if not sh.has_chart)
    assert gf.shape_id == tb_id + 1
    assert gf.name == f"Chart {tb_id}", gf.name
    chart = gf.chart
    assert chart.chart_type == XL_CHART_TYPE.COLUMN_CLUSTERED
    assert chart.has_title is True
    assert chart.chart_title.text_frame.text == "Quarterly Sales"
    plot = chart.plots[0]
    assert [str(c) for c in plot.categories] == ["North", "South", "East"]
    assert len(plot.series) == 2
    assert plot.series[0].name == "Q1 Sales"
    assert [float(v) for v in plot.series[0].values] == pytest.approx([19.2, 22.3, 26.1])
    assert plot.series[1].name == "Q2 Sales"
    assert [float(v) for v in plot.series[1].values] == pytest.approx([15.1, 18.9, 23.4])
    # Geometry: pt -> EMU at 12700/pt.
    assert gf.left == pytest.approx(72 * 12700)
    assert gf.top == pytest.approx(72 * 12700)
    assert gf.width == pytest.approx(432 * 12700)
    assert gf.height == pytest.approx(252 * 12700)
    # C7b scope, documented: cache-only chart — no embedded workbook, no
    # chart rels part, no externalData element (python-pptx loads it anyway).
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert "ppt/charts/chart1.xml" in names
        assert not any(n.startswith("ppt/embeddings/") for n in names)
        assert not any(n.startswith("ppt/charts/_rels/") for n in names)
        chart_xml = z.read("ppt/charts/chart1.xml").decode()
        assert "externalData" not in chart_xml
    # B4 round-trip: stichos inspect reads the written chart back.
    charts = _inspect_json(out)["surface"]["pptx"]["charts"]
    assert len(charts) == 1
    c = charts[0]
    assert c["name"] == "chart1"
    assert c["type"] == "barChart"
    assert c["grouping"] == "clustered"
    assert c["bar_dir"] == "col"
    assert c["title"] == "Quarterly Sales"
    assert c["has_legend"] is False
    assert c["slide_index"] == 0
    assert len(c["series"]) == 2
    assert c["series"][0]["name"] == "Q1 Sales"
    assert c["series"][0]["categories"] == ["North", "South", "East"]
    assert [float(v) for v in c["series"][0]["values"]] == [19.2, 22.3, 26.1]
    assert c["series"][1]["name"] == "Q2 Sales"
    assert [float(v) for v in c["series"][1]["values"]] == [15.1, 18.9, 23.4]


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_families(tmp_path):
    """C7a: the other three families — bar_clustered (barDir=bar), line
    (lineChart, no axes for pie only), pie (pieChart, varyColors, NO axes and
    NO date1904 — the python-pptx template shape). Each reads back its chart
    type through python-pptx."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    cases = [
        ("bar_clustered", XL_CHART_TYPE.BAR_CLUSTERED, "barChart", "bar"),
        ("line", XL_CHART_TYPE.LINE, "lineChart", None),
        ("pie", XL_CHART_TYPE.PIE, "pieChart", None),
    ]
    for i, (wire, expected, raw_elem, bar_dir) in enumerate(cases):
        b = tmp_path / f"b{i}.pptx"
        _apply(src, [{
            "op": "pptx_add_chart", "slide_id": "1",
            "chart_type": wire,
            "categories": ["A", "B"],
            "series": [{"name": "S", "values": [1.0, 2.0]}],
        }], b)
        _validate_ok(b)
        gf = next(sh for sh in Presentation(b).slides[1].shapes if sh.has_chart)
        assert gf.chart.chart_type == expected, wire
        with zipfile.ZipFile(b) as z:
            xml = z.read("ppt/charts/chart1.xml").decode()
            assert f"<c:{raw_elem}>" in xml, wire
            if bar_dir is not None:
                assert f'<c:barDir val="{bar_dir}"/>' in xml, wire
            else:
                assert "<c:barDir" not in xml, wire
            if wire == "pie":
                assert "<c:catAx>" not in xml and "<c:valAx>" not in xml
                assert "<c:date1904" not in xml
                assert '<c:varyColors val="1"/>' in xml
            else:
                assert "<c:catAx>" in xml and "<c:valAx>" in xml
                assert '<c:date1904 val="0"/>' in xml


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_batch_two_slides(tmp_path):
    """C7a: one batch adding charts to two slides — the chart part naming
    stays collision-free (chart1 + chart2) and both read back."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    out = tmp_path / "out.pptx"
    _apply(src, [
        {
            "op": "pptx_add_chart", "slide_id": "0",
            "chart_type": "column_clustered",
            "categories": ["X", "Y"],
            "series": [{"name": "S0", "values": [1.0, 2.0]}],
        },
        {
            "op": "pptx_add_chart", "slide_id": "1",
            "chart_type": "pie",
            "categories": ["P", "Q"],
            "series": [{"name": "S1", "values": [3.0, 4.0]}],
        },
    ], out)
    _validate_ok(out)
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert "ppt/charts/chart1.xml" in names
        assert "ppt/charts/chart2.xml" in names
    charts = _inspect_json(out)["surface"]["pptx"]["charts"]
    assert len(charts) == 2
    by_name = {c["name"]: c for c in charts}
    assert by_name["chart1"]["type"] == "barChart"
    assert by_name["chart1"]["slide_index"] == 0
    assert by_name["chart2"]["type"] == "pieChart"
    assert by_name["chart2"]["slide_index"] == 1
    prs = Presentation(out)
    assert next(sh for sh in prs.slides[0].shapes if sh.has_chart).chart.chart_type \
        == XL_CHART_TYPE.COLUMN_CLUSTERED
    assert next(sh for sh in prs.slides[1].shapes if sh.has_chart).chart.chart_type \
        == XL_CHART_TYPE.PIE


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_delete_slide_cascades_chart(tmp_path):
    """V12 (audit 03-python-pptx): deleting the slide that carries a chart
    cascades the chart part AND its private embedded workbook (python-pptx
    authors both), leaving no dangling rels; the deck stays loadable and
    valid. A chart added earlier in the SAME batch dequeues the same way."""
    src = tmp_path / "in.pptx"
    _base_pptx_with_chart(src)
    # The fixture has the chart on slide 0 plus... add a second plain slide so
    # the delete is not the zero-slide pitfall.
    prs = Presentation(src)
    prs.slides.add_slide(prs.slide_layouts[6])
    prs.save(src)
    with zipfile.ZipFile(src) as z:
        assert any(n.startswith("ppt/charts/") for n in z.namelist())
        assert any(n.startswith("ppt/embeddings/") for n in z.namelist())
    out = tmp_path / "out.pptx"
    _apply(src, [{"op": "pptx_delete_slide", "slide_id": "0"}], out)
    _validate_ok(out)
    prs = Presentation(out)
    assert len(prs.slides._sldIdLst) == 1
    assert not any(sh.has_chart for sh in prs.slides[0].shapes)
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert not any(n.startswith("ppt/charts/") for n in names), names
        assert not any(n.startswith("ppt/embeddings/") for n in names), names
        for n in names:
            if n.endswith(".rels"):
                rels = z.read(n).decode()
                assert "charts/chart" not in rels, n
                assert "embeddings/" not in rels, n
    # Same-batch path: add a chart to slide 0 and delete slide 0 in ONE batch
    # — the queued chart part + rel dequeue instead of a package removal.
    b2 = tmp_path / "b2.pptx"
    _apply(src, [
        {
            "op": "pptx_add_chart", "slide_id": "0",
            "chart_type": "line",
            "categories": ["M", "N"],
            "series": [{"name": "L", "values": [5.0, 6.0]}],
        },
        {"op": "pptx_delete_slide", "slide_id": "0"},
    ], b2)
    _validate_ok(b2)
    prs = Presentation(b2)
    assert len(prs.slides._sldIdLst) == 1
    with zipfile.ZipFile(b2) as z:
        names = z.namelist()
        assert not any(n.startswith("ppt/charts/") for n in names), names
        for n in names:
            if n.endswith(".rels"):
                assert "charts/chart" not in z.read(n).decode(), n


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_delete_shape_cascades_chart(tmp_path):
    """V12 parity (W6 delete_shape doctrine): deleting a chart's
    graphicFrame cascades the chart rel + the chart part + its private
    embedded workbook; a surviving textbox and the rest of the deck are
    untouched."""
    src = tmp_path / "in.pptx"
    _base_pptx_with_chart(src)
    prs = Presentation(src)
    s0 = prs.slides[0]
    # A textbox alongside the chart — it must survive the chart delete.
    tb = s0.shapes.add_textbox(Inches(1), Inches(6), Inches(2), Inches(0.5))
    tb.text_frame.text = "Survivor"
    prs.save(src)
    gf = next(sh for sh in Presentation(src).slides[0].shapes if sh.has_chart)
    out = tmp_path / "out.pptx"
    _apply(src, [{"op": "pptx_delete_shape", "slide_id": "0",
                  "shape_id": str(gf.shape_id)}], out)
    _validate_ok(out)
    prs = Presentation(out)
    s0 = prs.slides[0]
    assert not any(sh.has_chart for sh in s0.shapes)
    assert any(t == "Survivor" for _, t in _slide_texts(s0))
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert not any(n.startswith("ppt/charts/") for n in names), names
        assert not any(n.startswith("ppt/embeddings/") for n in names), names
        for n in names:
            if n.endswith(".rels"):
                rels = z.read(n).decode()
                assert "charts/chart" not in rels, n
                assert "embeddings/" not in rels, n


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_refusals(tmp_path):
    """C7a/C7b INV-2 honesty: an unmappable chart_type, an empty series list,
    empty categories, and a values/categories length mismatch all refuse
    OOX-E-098 with NO output file — never a silently coerced chart.

    C7b note: `area` USED to be a refusal (C7a only knew 4 families); it is now
    a supported type, so the refusals below use the XL_CHART_TYPE members
    python-pptx 1.0.2 can NEITHER create NOR read back (its PlotFactory raises
    `ValueError: unsupported plot type`), for which a create→read-back
    round-trip is impossible."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    base = {
        "op": "pptx_add_chart", "slide_id": "0",
        "chart_type": "column_clustered",
        "categories": ["A", "B"],
        "series": [{"name": "S", "values": [1.0, 2.0]}],
    }
    cases = [
        ("surface", "python-pptx cannot read surfaceChart back"),
        ("surface_wireframe", "surface family"),
        ("stock_hlc", "python-pptx cannot read hlcChart back"),
        ("stock_ohlc", "stock family"),
        ("three_d_bar_clustered", "python-pptx cannot read bar3DChart back"),
        ("three_d_pie", "3D pie"),
        ("cone_col", "cone shapes unreadable"),
        ("cylinder_bar_stacked", "cylinder shapes unreadable"),
        ("pyramid_col_stacked_100", "pyramid shapes unreadable"),
        ("bar_of_pie", "of-pie unreadable"),
        ("pie_of_pie", "of-pie unreadable"),
        ("not_a_chart", "garbage"),
    ]
    for i, (ctype, _what) in enumerate(cases):
        ops = [dict(base, chart_type=ctype)]
        _apply_expect_reject(src, ops, tmp_path / f"r{i}.pptx", "OOX-E-098")
    # Empty series list.
    _apply_expect_reject(
        src, [dict(base, series=[])], tmp_path / "r1.pptx", "OOX-E-098")
    # Empty categories.
    _apply_expect_reject(
        src, [dict(base, categories=[])], tmp_path / "r2.pptx", "OOX-E-098")
    # Length mismatch: 3 values vs 2 categories.
    _apply_expect_reject(
        src,
        [dict(base, series=[{"name": "S", "values": [1.0, 2.0, 3.0]}])],
        tmp_path / "r3.pptx",
        "OOX-E-098",
    )
    # Zero/negative geometry.
    _apply_expect_reject(
        src, [dict(base, width_pt=0.0)], tmp_path / "r4.pptx", "OOX-E-098")
    _apply_expect_reject(
        src, [dict(base, x_pt=-1.0)], tmp_path / "r5.pptx", "OOX-E-098")
    # The base payload itself is accepted (the refusals above are operand-
    # specific, not a dead route).
    out = tmp_path / "ok.pptx"
    _apply(src, [base], out)
    _validate_ok(out)


# ---------------------------------------------------------------------------
# Wave C7b: the full chart-type matrix round-trip. Every python-pptx
# XL_CHART_TYPE member stichos supports is created via `pptx_add_chart`, then
# LOADED by python-pptx: `chart.chart_type` must equal the requested member and
# the series data must read back. The 41 members python-pptx 1.0.2 can neither
# create NOR read back (PlotFactory: "unsupported plot type") are refused
# honestly by `test_pptx_add_chart_refusals` above.
# ---------------------------------------------------------------------------

# (wire chart_type, python-pptx member, data kind). Data kind drives the
# payload: "cat" = categories + values; "xy" = per-series x_values + values;
# "bubble" = x_values + values + bubble_sizes.
C7B_CHART_MATRIX = [
    ("column_clustered", XL_CHART_TYPE.COLUMN_CLUSTERED, "cat"),
    ("column_stacked", XL_CHART_TYPE.COLUMN_STACKED, "cat"),
    ("column_stacked_100", XL_CHART_TYPE.COLUMN_STACKED_100, "cat"),
    ("bar_clustered", XL_CHART_TYPE.BAR_CLUSTERED, "cat"),
    ("bar_stacked", XL_CHART_TYPE.BAR_STACKED, "cat"),
    ("bar_stacked_100", XL_CHART_TYPE.BAR_STACKED_100, "cat"),
    ("area", XL_CHART_TYPE.AREA, "cat"),
    ("area_stacked", XL_CHART_TYPE.AREA_STACKED, "cat"),
    ("area_stacked_100", XL_CHART_TYPE.AREA_STACKED_100, "cat"),
    ("line", XL_CHART_TYPE.LINE, "cat"),
    ("line_markers", XL_CHART_TYPE.LINE_MARKERS, "cat"),
    ("line_stacked", XL_CHART_TYPE.LINE_STACKED, "cat"),
    ("line_markers_stacked", XL_CHART_TYPE.LINE_MARKERS_STACKED, "cat"),
    ("line_stacked_100", XL_CHART_TYPE.LINE_STACKED_100, "cat"),
    ("line_markers_stacked_100", XL_CHART_TYPE.LINE_MARKERS_STACKED_100, "cat"),
    ("pie", XL_CHART_TYPE.PIE, "cat"),
    ("pie_exploded", XL_CHART_TYPE.PIE_EXPLODED, "cat"),
    ("doughnut", XL_CHART_TYPE.DOUGHNUT, "cat"),
    ("doughnut_exploded", XL_CHART_TYPE.DOUGHNUT_EXPLODED, "cat"),
    ("radar", XL_CHART_TYPE.RADAR, "cat"),
    ("radar_markers", XL_CHART_TYPE.RADAR_MARKERS, "cat"),
    ("radar_filled", XL_CHART_TYPE.RADAR_FILLED, "cat"),
    ("xy_scatter", XL_CHART_TYPE.XY_SCATTER, "xy"),
    ("xy_scatter_lines", XL_CHART_TYPE.XY_SCATTER_LINES, "xy"),
    ("xy_scatter_lines_no_markers", XL_CHART_TYPE.XY_SCATTER_LINES_NO_MARKERS, "xy"),
    ("xy_scatter_smooth", XL_CHART_TYPE.XY_SCATTER_SMOOTH, "xy"),
    ("xy_scatter_smooth_no_markers", XL_CHART_TYPE.XY_SCATTER_SMOOTH_NO_MARKERS, "xy"),
    ("bubble", XL_CHART_TYPE.BUBBLE, "bubble"),
    ("bubble_three_d_effect", XL_CHART_TYPE.BUBBLE_THREE_D_EFFECT, "bubble"),
    # area3DChart: python-pptx can READ (PlotFactory Area3DPlot) but cannot
    # CREATE it — stichos creates, python-pptx reads the member back.
    ("three_d_area", XL_CHART_TYPE.THREE_D_AREA, "cat"),
    ("three_d_area_stacked", XL_CHART_TYPE.THREE_D_AREA_STACKED, "cat"),
    ("three_d_area_stacked_100", XL_CHART_TYPE.THREE_D_AREA_STACKED_100, "cat"),
]

_C_NS = "{http://schemas.openxmlformats.org/drawingml/2006/chart}"


def _c7b_payload(kind):
    """The op payload for a data kind: one series "S0" over 3 points."""
    if kind == "xy":
        series = [{"name": "S0", "x_values": [1.0, 2.0, 3.0],
                   "values": [2.0, 4.0, 6.0]}]
        return {"categories": [], "series": series}
    if kind == "bubble":
        series = [{"name": "S0", "x_values": [1.0, 2.0, 3.0],
                   "values": [2.0, 4.0, 6.0],
                   "bubble_sizes": [10.0, 20.0, 30.0]}]
        return {"categories": [], "series": series}
    series = [{"name": "S0", "values": [1.5, 2.5, 3.5]}]
    return {"categories": ["A", "B", "C"], "series": series}


def _chart_numcache_values(chart_xml, elem_local):
    """The `<c:v>` texts of the first `<c:{elem_local}>` numCache in a chart
    part (raw-XML read for the x-values python-pptx does not expose)."""
    root = ET.fromstring(chart_xml)
    el = root.find(f".//{_C_NS}{elem_local}")
    assert el is not None, f"no c:{elem_local} in chart"
    return [v.text for v in el.iter(f"{_C_NS}v")]


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
@pytest.mark.parametrize("wire,member,kind", C7B_CHART_MATRIX,
                         ids=[c[0] for c in C7B_CHART_MATRIX])
def test_pptx_add_chart_c7b_matrix_roundtrip(tmp_path, wire, member, kind):
    """C7b acceptance: stichos creates each supported chart type; python-pptx
    LOADS the output and reads back the SAME XL_CHART_TYPE member + the series
    data. `stichos validate` stays clean."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    out = tmp_path / "out.pptx"
    payload = _c7b_payload(kind)
    _apply(src, [{"op": "pptx_add_chart", "slide_id": "0",
                  "chart_type": wire, **payload}], out)
    _validate_ok(out)
    gf = next(sh for sh in Presentation(out).slides[0].shapes if sh.has_chart)
    chart = gf.chart
    assert chart.chart_type == member, f"{wire}: read back {chart.chart_type}"
    with zipfile.ZipFile(out) as z:
        xml = z.read("ppt/charts/chart1.xml").decode()
    # area3DChart read-limit: python-pptx's PlotFactory + PlotTypeInspector
    # recognise it (chart_type reads back — asserted above), but its
    # `_SeriesFactory` has NO area3DChart entry, so `plot.series` raises
    # NotImplementedError. The series data is therefore asserted off the raw
    # XML for area3D only; every other family reads back through the public API.
    if wire.startswith("three_d_area"):
        assert "<c:area3DChart>" in xml, wire
        assert _chart_numcache_values(xml, "val") == ["1.5", "2.5", "3.5"], wire
        return
    plot = chart.plots[0]
    assert len(plot.series) == 1, wire
    ser = plot.series[0]
    assert ser.name == "S0", wire
    if kind == "cat":
        assert [str(c) for c in plot.categories] == ["A", "B", "C"], wire
        assert [float(v) for v in ser.values] == pytest.approx([1.5, 2.5, 3.5]), wire
    elif kind == "xy":
        # python-pptx exposes the y-values via series.values; the x-values are
        # asserted off the raw XML (XySeries has no public x_values accessor).
        assert [float(v) for v in ser.values] == pytest.approx([2.0, 4.0, 6.0]), wire
    else:  # bubble
        assert [float(v) for v in ser.values] == pytest.approx([2.0, 4.0, 6.0]), wire
    # Raw-XML cross-check of the plot element + the x/bubble data.
    if kind == "xy":
        assert _chart_numcache_values(xml, "xVal") == ["1.0", "2.0", "3.0"], wire
        assert _chart_numcache_values(xml, "yVal") == ["2.0", "4.0", "6.0"], wire
    elif kind == "bubble":
        assert _chart_numcache_values(xml, "xVal") == ["1.0", "2.0", "3.0"], wire
        assert _chart_numcache_values(xml, "bubbleSize") == ["10.0", "20.0", "30.0"], wire
    # B4 reader round-trip: stichos inspect surfaces the chart with the right
    # raw plot element + grouping.
    charts = _inspect_json(out)["surface"]["pptx"]["charts"]
    assert len(charts) == 1, wire
    assert charts[0]["type"].endswith("Chart"), wire


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_c7b_formatting(tmp_path):
    """C7b P1: legend (+ position), axis titles, and per-series color round-trip
    through python-pptx's public API."""
    from pptx.enum.chart import XL_LEGEND_POSITION
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    out = tmp_path / "out.pptx"
    _apply(src, [{
        "op": "pptx_add_chart", "slide_id": "0",
        "chart_type": "column_clustered",
        "categories": ["A", "B", "C"],
        "series": [{"name": "S0", "values": [1.0, 2.0, 3.0], "color": "E2483A"}],
        "legend": True, "legend_position": "top",
        "category_axis_title": "Quarter", "value_axis_title": "Units",
    }], out)
    _validate_ok(out)
    chart = next(sh for sh in Presentation(out).slides[0].shapes
                 if sh.has_chart).chart
    assert chart.has_legend is True
    assert chart.legend.position == XL_LEGEND_POSITION.TOP
    assert chart.category_axis.has_title is True
    assert chart.category_axis.axis_title.text_frame.text == "Quarter"
    assert chart.value_axis.has_title is True
    assert chart.value_axis.axis_title.text_frame.text == "Units"
    # Series color: python-pptx reads the solidFill rgb.
    ser = chart.plots[0].series[0]
    assert ser.format.fill.type == MSO_FILL.SOLID
    assert ser.format.fill.fore_color.rgb == RGBColor(0xE2, 0x48, 0x3A)


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_chart_c7b_scatter_refusals(tmp_path):
    """C7b honesty: scatter/bubble without x_values (and bubble without
    bubble_sizes), plus length mismatches, refuse OOX-E-098."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    # scatter missing x_values
    _apply_expect_reject(src, [{
        "op": "pptx_add_chart", "slide_id": "0", "chart_type": "xy_scatter_lines",
        "categories": [], "series": [{"name": "S", "values": [1.0, 2.0]}],
    }], tmp_path / "s0.pptx", "OOX-E-098")
    # scatter x_values/values length mismatch
    _apply_expect_reject(src, [{
        "op": "pptx_add_chart", "slide_id": "0", "chart_type": "xy_scatter_lines",
        "categories": [],
        "series": [{"name": "S", "x_values": [1.0, 2.0, 3.0], "values": [1.0, 2.0]}],
    }], tmp_path / "s1.pptx", "OOX-E-098")
    # bubble missing bubble_sizes
    _apply_expect_reject(src, [{
        "op": "pptx_add_chart", "slide_id": "0", "chart_type": "bubble",
        "categories": [],
        "series": [{"name": "S", "x_values": [1.0, 2.0], "values": [1.0, 2.0]}],
    }], tmp_path / "s2.pptx", "OOX-E-098")
    # bubble bubble_sizes length mismatch
    _apply_expect_reject(src, [{
        "op": "pptx_add_chart", "slide_id": "0", "chart_type": "bubble",
        "categories": [],
        "series": [{"name": "S", "x_values": [1.0, 2.0], "values": [1.0, 2.0],
                    "bubble_sizes": [1.0]}],
    }], tmp_path / "s3.pptx", "OOX-E-098")


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_hyperlink(tmp_path):
    """Wave C3 (audit W10/R22/G2): the pptx AddHyperlink route writes
    `<a:hlinkClick r:id tooltip>` into the target shape's first run rPr and
    appends an EXTERNAL hyperlink relationship to the slide's .rels.  The
    address is read back through python-pptx's public `run.hyperlink.address`;
    the tooltip (python-pptx 1.0.2 exposes no public accessor) and the
    relationship are read off the raw element / package parts."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    # Target slide 0's textbox by its cNvPr id (read, not hardcoded).
    tb = Presentation(src).slides[0].shapes[0]
    assert tb.has_text_frame and tb.text_frame.text == "Base Box"
    _apply(src, [{
        "op": "add_hyperlink",
        "target": "https://example.com/c3",
        "elem": str(tb.shape_id),
        "tooltip": "C3 Tip",
    }], out)
    _validate_ok(out)
    slide = Presentation(out).slides[0]
    run = slide.shapes[0].text_frame.paragraphs[0].runs[0]
    hl = run.hyperlink
    # Public oracle: the address round-trips (resolved through the new rel).
    assert hl.address == "https://example.com/c3"
    # Surgical: the run text is untouched (only the run's rPr gained hlinkClick).
    assert run.text == "Base Box"
    # tooltip + r:id live on the a:hlinkClick element (no public accessor).
    assert hl._hlinkClick.get("tooltip") == "C3 Tip"
    # The external hyperlink rel lands on the slide's .rels part.
    with zipfile.ZipFile(out) as z:
        rels = z.read("ppt/slides/_rels/slide1.xml.rels").decode()
    assert "relationships/hyperlink" in rels, rels
    assert "https://example.com/c3" in rels, rels
    assert 'TargetMode="External"' in rels, rels

    # C3 read side (alignment-audit §10.5 completion) — the FULL cycle:
    # stichos's OWN inspect surface reads the written hyperlink back
    # (target + tooltip).  The write route and the new read surface agree
    # on the same package data.  (The r:id match is asserted in the
    # read-surface oracle — test_read_surface_pptx_remainder.py — which
    # owns the pptx-native `qn` import.)
    surface = _inspect_json(out)["surface"]["pptx"]
    s0 = next(s for s in surface["slides"][0]["shapes"] if s["kind"] == "text")
    srun = s0["paragraphs"][0]["runs"][0]
    assert srun["hyperlink"]["target"] == hl.address
    assert srun["hyperlink"]["tooltip"] == "C3 Tip"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_add_hyperlink_name_elem_and_refusals(tmp_path):
    """C3 target-resolution + honest-refusal branches: a name-addressed elem
    resolves the same shape, and an empty target refuses OOX-E-091 / an
    unresolvable elem refuses OOX-E-081 — never a silent no-op (A1/INV-2)."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    # Name-addressed elem resolves slide 0's textbox.
    out = tmp_path / "out.pptx"
    _apply(src, [{
        "op": "add_hyperlink",
        "target": "https://example.com/by-name",
        "elem": "TextBox 1",
        "tooltip": None,
    }], out)
    slide = Presentation(out).slides[0]
    run = slide.shapes[0].text_frame.paragraphs[0].runs[0]
    assert run.hyperlink.address == "https://example.com/by-name"
    assert run.hyperlink._hlinkClick.get("tooltip") is None

    # Refusals go through the CLI (the _apply helper asserts acceptance).
    _apply_expect_reject(src, [{"op": "add_hyperlink", "target": "",
                                "elem": "TextBox 1", "tooltip": None}],
                         tmp_path / "refuse1.pptx", "OOX-E-091")
    _apply_expect_reject(src, [{"op": "add_hyperlink",
                                "target": "https://x.example",
                                "elem": "9999", "tooltip": None}],
                         tmp_path / "refuse2.pptx", "OOX-E-081")


# ---------------------------------------------------------------------------
# Wave C5 (audit S5/R15/R17/G9): pptx_set_table_props +
# pptx_set_paragraph_props — the python-pptx read-back oracle (D1 doctrine).
# The S5 acceptance recipe: (a) tableStyleId set + raw-XML read-back,
# (b) column widths read back through `columns[i].width`, (c) paragraph
# level/alignment/line-spacing/space-before read back through the public
# paragraph API, (d) honest refusals (never a silent no-op).
# ---------------------------------------------------------------------------


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_table_props_columns_rows_style(tmp_path):
    """C5/R15: column widths, row heights, tableStyleId and the firstRow/
    bandRow flags — read back through python-pptx's public API
    (`columns[i].width`, `rows[i].height`, `table.first_row`,
    `table.horz_banding`) and the raw slide XML (the tableStyleId text,
    which python-pptx exposes no accessor for).  The graphicFrame extent is
    asserted to stay in sync with the grid sums (python-pptx
    `notify_width_changed`/`notify_height_changed`)."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    s.shapes.add_table(3, 3, Inches(1), Inches(1), Inches(6), Inches(1))
    prs.save(src)

    widths_pt = [172.8, 342.0, 342.0]  # 2.4in / 4.75in / 4.75in (S5 recipe)
    heights_pt = [28.8, 36.0, 36.0]
    style = "{97B3F7A7-1F8E-4C3C-9C0D-6E4F7A2B1D05}"
    _apply(src, [{
        "op": "pptx_set_table_props",
        "slide_id": "0",
        "table_style_id": style,
        "first_row": False,
        "band_row": True,
        "col_widths_pt": widths_pt,
        "row_heights_pt": heights_pt,
    }], out)
    _validate_ok(out)

    prs = Presentation(out)
    shape = prs.slides[0].shapes[0]
    t = shape.table
    # (b) widths/heights through the public API — pt → EMU at ×12700.
    for i, w in enumerate(widths_pt):
        assert t.columns[i].width == Emu(round(w * 12700)), (i, t.columns[i].width)
    for i, h in enumerate(heights_pt):
        assert t.rows[i].height == Emu(round(h * 12700)), (i, t.rows[i].height)
    # Flags: first_row=False REMOVED the attribute python-pptx's add wrote
    # (default-removal semantics); band_row=True is (still) set.
    assert t.first_row is False
    assert t.horz_banding is True
    # Frame extent synced to the grid sums.
    assert shape.width == Emu(sum(round(w * 12700) for w in widths_pt))
    assert shape.height == Emu(sum(round(h * 12700) for h in heights_pt))
    # (a) tableStyleId raw-XML read-back + the flag attributes.
    with zipfile.ZipFile(out) as z:
        xml = z.read("ppt/slides/slide1.xml").decode()
    m = re.search(r"<a:tableStyleId>([^<]*)</a:tableStyleId>", xml)
    assert m and m.group(1) == style, xml
    assert 'firstRow="1"' not in xml, xml
    assert 'bandRow="1"' in xml, xml


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_table_props_refusals(tmp_path):
    """C5 honest refusals (INV-2): a no-fields op, a malformed GUID, a
    width vector whose length != the column count, and a negative width all
    refuse OOX-E-095 — no output file is ever written."""
    src = tmp_path / "in.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    s.shapes.add_table(2, 2, Inches(1), Inches(1), Inches(4), Inches(1))
    prs.save(src)

    def op(**kw):
        base = {"op": "pptx_set_table_props", "slide_id": "0"}
        base.update(kw)
        return base

    _apply_expect_reject(src, [op(table_style_id="nope")],
                         tmp_path / "r1.pptx", "OOX-E-095")
    _apply_expect_reject(src, [op(col_widths_pt=[1.0, 2.0, 3.0])],
                         tmp_path / "r2.pptx", "OOX-E-095")
    _apply_expect_reject(src, [op(col_widths_pt=[1.0, -2.0])],
                         tmp_path / "r3.pptx", "OOX-E-095")
    _apply_expect_reject(src, [op()], tmp_path / "r4.pptx", "OOX-E-095")


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props(tmp_path):
    """C5/S5/G9: paragraph level, alignment, line spacing (multiple form)
    and space before/after — read back through python-pptx's public
    paragraph API; the sibling paragraph must stay untouched (surgical)."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(2))
    tb.text_frame.text = "Line One\nLine Two"
    prs.save(src)

    _apply(src, [{
        "op": "pptx_set_paragraph_props",
        "slide_id": "0",
        "shape_id": str(tb.shape_id),
        "paragraph_index": 1,
        "level": 2,
        "alignment": "center",
        "line_spacing": 1.5,
        "space_before_pt": 6.0,
        "space_after_pt": 3.0,
    }], out)
    _validate_ok(out)

    tf = Presentation(out).slides[0].shapes[0].text_frame
    p = tf.paragraphs[1]
    assert p.level == 2
    assert p.alignment == PP_ALIGN.CENTER
    assert p.line_spacing == 1.5
    assert p.space_before == Pt(6)
    assert p.space_after == Pt(3)
    # Surgical: the sibling paragraph keeps its defaults and its text.
    p0 = tf.paragraphs[0]
    assert p0.level == 0
    assert p0.alignment is None
    assert p0.line_spacing is None
    assert p0.space_before is None
    assert p0.text == "Line One"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props_line_spacing_pt(tmp_path):
    """C5: the points form writes `a:spcPts` (centipoints) and REPLACES an
    existing spcPct lnSpc wholesale (python-pptx setter semantics — the two
    forms never coexist inside one lnSpc)."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1))
    tb.text_frame.text = "Spacing"
    prs.save(src)

    _apply(src, [
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "line_spacing": 2.0},
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "line_spacing_pt": 12.0},
    ], out)
    _validate_ok(out)

    p = Presentation(out).slides[0].shapes[0].text_frame.paragraphs[0]
    assert p.line_spacing == Pt(12)
    with zipfile.ZipFile(out) as z:
        xml = z.read("ppt/slides/slide1.xml").decode()
    assert "spcPct" not in xml, xml
    assert xml.count("<a:lnSpc") == 1, xml


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props_refusals(tmp_path):
    """C5 honest refusals (INV-2): an out-of-range paragraph index, level > 8,
    an unknown alignment name, both spacing forms at once, and a no-fields op
    all refuse OOX-E-096 — no output file is ever written."""
    src = tmp_path / "in.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1))
    tb.text_frame.text = "One"
    prs.save(src)

    def op(**kw):
        base = {"op": "pptx_set_paragraph_props", "slide_id": "0",
                "shape_id": str(tb.shape_id), "paragraph_index": 0}
        base.update(kw)
        return base

    _apply_expect_reject(src, [op(paragraph_index=5, level=1)],
                         tmp_path / "r1.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(level=9)],
                         tmp_path / "r2.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(alignment="diagonal")],
                         tmp_path / "r3.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(line_spacing=1.5, line_spacing_pt=12.0)],
                         tmp_path / "r4.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op()], tmp_path / "r5.pptx", "OOX-E-096")
    # C5-remainder refusals (INV-2): a two-bullet payload, a multi-char and
    # an empty bullet_char, half a table-cell address, and a graphicFrame
    # target without cell addressing all refuse OOX-E-096.
    _apply_expect_reject(src, [op(bullet_char="•", bullet_none=True)],
                         tmp_path / "r6.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(bullet_char="ab")],
                         tmp_path / "r7.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(bullet_char="")],
                         tmp_path / "r8.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(level=1, table_row=0)],
                         tmp_path / "r9.pptx", "OOX-E-096")
    _apply_expect_reject(src, [op(level=1, table_col=0)],
                         tmp_path / "r10.pptx", "OOX-E-096")


# ---------------------------------------------------------------------------
# C5-remainder (closes the §10.5 C5 deferrals): bullet buChar/buNone writes,
# table-cell paragraph addressing, bare-table frame-ext refusal — the
# python-pptx read-back oracle (D1 doctrine).  Bullets have no clean
# python-pptx API (the library exposes none), so they are read back through
# raw-XML ElementTree; the paragraph's alignment/spacing/level still go
# through the public paragraph API.
# ---------------------------------------------------------------------------

_NS_A_ORACLE = "http://schemas.openxmlformats.org/drawingml/2006/main"


def _slide_root(out):
    with zipfile.ZipFile(out) as z:
        return ET.fromstring(z.read("ppt/slides/slide1.xml"))


def _shape_first_ppr(root, shape_idx=0):
    """The pPr of the first paragraph of the shape_idx-th sp's txBody.
    NOTE: a SHAPE's text body is <p:txBody> (PML namespace); only a table
    cell's is <a:txBody> (DrawingML) — the two namespaces differ."""
    ns_p = "http://schemas.openxmlformats.org/presentationml/2006/main"
    sp = root.findall(f".//{{{ns_p}}}sp")[shape_idx]
    p = sp.find(f"{{{ns_p}}}txBody/{{{_NS_A_ORACLE}}}p")
    return p.find(f"{{{_NS_A_ORACLE}}}pPr")


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props_bullet_char(tmp_path):
    """C5-remainder: buChar writes at the CT_TextParagraphProperties slot —
    the public paragraph API reads alignment/spacing back, and the raw XML
    shows <a:buChar char="…"/> AFTER the spacing children (the schema
    sequence), with python-pptx loading the result."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1))
    tb.text_frame.text = "Bulleted"
    prs.save(src)

    _apply(src, [{
        "op": "pptx_set_paragraph_props",
        "slide_id": "0",
        "shape_id": str(tb.shape_id),
        "paragraph_index": 0,
        "alignment": "center",
        "space_before_pt": 6.0,
        "bullet_char": "\u2022",
    }], out)
    _validate_ok(out)

    # Public API: the sibling props read back.
    p = Presentation(out).slides[0].shapes[0].text_frame.paragraphs[0]
    assert p.alignment == PP_ALIGN.CENTER
    assert p.space_before == Pt(6)
    assert p.text == "Bulleted"
    # Raw XML: buChar at its PPR_ORDER slot — after spcBef, before tabLst/
    # defRPr (absent here, so simply after the spacing children).
    ppr = _shape_first_ppr(_slide_root(out))
    assert ppr is not None
    kids = [c.tag.split("}")[1] for c in ppr]
    assert "buChar" in kids, kids
    bu = ppr.find(f"{{{_NS_A_ORACLE}}}buChar")
    assert bu.get("char") == "\u2022"
    assert kids.index("buChar") > kids.index("spcBef"), kids
    assert kids.count("buChar") == 1, kids


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props_bullet_none_lifecycle(tmp_path):
    """C5-remainder: bullet_none=true WRITES <a:buNone/> and REPLACES an
    existing buChar (the EG_TextBullet choice carries at most one member);
    bullet_none=false then REMOVES it (element-form default-removal)."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    tb = s.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1))
    tb.text_frame.text = "Bullet dance"
    prs.save(src)

    # buChar first, then bullet_none=true replaces it, then false removes it.
    _apply(src, [
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "bullet_char": "\u2022"},
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "bullet_none": True},
    ], out)
    _validate_ok(out)
    ppr = _shape_first_ppr(_slide_root(out))
    kids = [c.tag.split("}")[1] for c in ppr]
    assert "buNone" in kids and "buChar" not in kids, kids

    # bullet_none=false removes the buNone; the paragraph stays loadable and
    # the run text is untouched.
    _apply(src, [
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "bullet_char": "\u2022"},
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "bullet_none": True},
        {"op": "pptx_set_paragraph_props", "slide_id": "0",
         "shape_id": str(tb.shape_id), "paragraph_index": 0,
         "bullet_none": False},
    ], tmp_path / "out2.pptx")
    _validate_ok(tmp_path / "out2.pptx")
    ppr2 = _shape_first_ppr(_slide_root(tmp_path / "out2.pptx"))
    kids2 = [c.tag.split("}")[1] for c in ppr2] if ppr2 is not None else []
    assert "buNone" not in kids2 and "buChar" not in kids2, kids2
    tf = Presentation(tmp_path / "out2.pptx").slides[0].shapes[0].text_frame
    assert tf.paragraphs[0].text == "Bullet dance"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_paragraph_props_table_cell(tmp_path):
    """C5-remainder: table-cell paragraph addressing — paragraph-level props
    land on `table.cell(1, 0).text_frame.paragraphs[0]` (read back through
    the public API: alignment/level/line_spacing/space_before) + a buChar
    bullet via raw XML; the sibling cell stays at its defaults."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    gfx = s.shapes.add_table(2, 2, Inches(1), Inches(1), Inches(4), Inches(1))
    gfx.table.cell(0, 0).text = "A"
    gfx.table.cell(1, 0).text = "C"
    prs.save(src)

    _apply(src, [{
        "op": "pptx_set_paragraph_props",
        "slide_id": "0",
        "shape_id": str(gfx.shape_id),
        "paragraph_index": 0,
        "level": 1,
        "alignment": "center",
        "line_spacing": 1.5,
        "space_before_pt": 6.0,
        "bullet_char": "\u2022",
        "table_row": 1,
        "table_col": 0,
    }], out)
    _validate_ok(out)

    prs = Presentation(out)
    t = prs.slides[0].shapes[0].table
    p = t.cell(1, 0).text_frame.paragraphs[0]
    assert p.alignment == PP_ALIGN.CENTER
    assert p.level == 1
    assert p.line_spacing == 1.5
    assert p.space_before == Pt(6)
    assert p.text == "C"
    # Sibling cell: defaults untouched.
    p0 = t.cell(0, 0).text_frame.paragraphs[0]
    assert p0.alignment is None
    assert p0.level == 0
    assert p0.line_spacing is None
    # Raw XML: the buChar landed in the ADDRESSED cell's paragraph only.
    root = _slide_root(out)
    tbl = root.find(f".//{{{_NS_A_ORACLE}}}tbl")
    trs = tbl.findall(f"{{{_NS_A_ORACLE}}}tr")
    tc = trs[1].findall(f"{{{_NS_A_ORACLE}}}tc")[0]
    ppr = tc.find(
        f"{{{_NS_A_ORACLE}}}txBody/{{{_NS_A_ORACLE}}}p/"
        f"{{{_NS_A_ORACLE}}}pPr"
    )
    assert ppr is not None
    bu = ppr.find(f"{{{_NS_A_ORACLE}}}buChar")
    assert bu is not None and bu.get("char") == "\u2022"
    tc0 = trs[0].findall(f"{{{_NS_A_ORACLE}}}tc")[0]
    ppr0 = tc0.find(
        f"{{{_NS_A_ORACLE}}}txBody/{{{_NS_A_ORACLE}}}p/"
        f"{{{_NS_A_ORACLE}}}pPr"
    )
    assert ppr0 is None or ppr0.find(f"{{{_NS_A_ORACLE}}}buChar") is None


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_table_props_bare_table_refused(tmp_path):
    """C5-remainder item 3: a bare table (graphicFrame without <p:xfrm>)
    refuses the dimension fields OOX-E-095 — python-pptx raises
    InvalidXmlError on exactly this edge (measured 1.0.2) and ECMA-376
    requires p:xfrm on a graphicFrame; stichos does not fabricate geometry.
    The non-extent fields (tableStyleId) still work on a bare table."""
    src = tmp_path / "in.pptx"
    prs = Presentation()
    s = prs.slides.add_slide(prs.slide_layouts[6])
    s.shapes.add_table(2, 2, Inches(1), Inches(1), Inches(4), Inches(1))
    prs.save(src)
    # Strip the frame's <p:xfrm>…</p:xfrm> (the textbox-style a:xfrm blocks
    # differ in namespace and are not present in a table-only deck anyway).
    with zipfile.ZipFile(src) as zin:
        xml = zin.read("ppt/slides/slide1.xml").decode()
    bare = re.sub(r"<p:xfrm>.*?</p:xfrm>", "", xml, count=1)
    assert "<p:xfrm>" not in bare
    bare_path = tmp_path / "bare.pptx"
    with zipfile.ZipFile(src) as zin, \
            zipfile.ZipFile(bare_path, "w", zipfile.ZIP_DEFLATED) as zout:
        for item in zin.namelist():
            data = bare.encode() if item == "ppt/slides/slide1.xml" \
                else zin.read(item)
            zout.writestr(item, data)
    # python-pptx itself raises on this edge (the parity evidence —
    # CT_GraphicalObjectFrame.xfrm is OneAndOnlyOne; its get_or_add_xfrm
    # override never creates one, measured 1.0.2).
    from pptx.exc import InvalidXmlError
    with pytest.raises(InvalidXmlError):
        Presentation(bare_path).slides[0].shapes[0].width

    def op(**kw):
        base = {"op": "pptx_set_table_props", "slide_id": "0"}
        base.update(kw)
        return base

    _apply_expect_reject(bare_path, [op(col_widths_pt=[100.0, 200.0])],
                         tmp_path / "r1.pptx", "OOX-E-095")
    _apply_expect_reject(bare_path, [op(row_heights_pt=[30.0, 45.0])],
                         tmp_path / "r2.pptx", "OOX-E-095")
    # The refusal is scoped to the extent-sync contract: the non-extent
    # fields still work, and no xfrm is fabricated.
    out = tmp_path / "out.pptx"
    _apply(bare_path, [op(table_style_id="{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}")], out)
    _validate_ok(out)
    with zipfile.ZipFile(out) as z:
        xml = z.read("ppt/slides/slide1.xml").decode()
    assert "5C22544A-7EE6-4342-B048-85BDC9FD1C3A" in xml
    assert "<p:xfrm>" not in xml


# ---------------------------------------------------------------------------
# G2 (reverify P1 / report 06 N2) — generic replace_text on pptx must resolve
# the inspect-emitted ids in BOTH systems (the `--detail full` surface id and
# the `--ids` tagged-tree id), with a python-pptx read-back; a bogus id still
# refuses OOX-E-081 (E3 exit 1, no output).  The MCP `edit_text` tool builds
# the very same replace_text op, so this probe covers its path too.
# ---------------------------------------------------------------------------

def _inspect_ids(path, flag, kind_prefix, slide_path_prefix=None):
    """One inspect-emitted element id of `kind_prefix*` (optionally under
    `slide_path_prefix`), resolved through stichos itself — the workflow's
    own id source, no hard-coded content hashes."""
    args = [str(STICHOS), "inspect", str(path), flag, "--json"]
    if flag == "--detail":
        args.insert(-1, "full")
    proc = subprocess.run(args, capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    if flag == "--detail":
        slides = data["surface"]["pptx"]["slides"]
        for slide in slides:
            if slide_path_prefix and f"slide:{slide['index']}" != slide_path_prefix:
                continue
            for sh in slide.get("shapes", []):
                if sh["id"].startswith("id-") and sh.get("kind", "").startswith(kind_prefix):
                    return sh["id"]
        raise AssertionError(f"no {kind_prefix}* surface shape id found")
    for el in data["element_ids"]:
        if not el["kind"].startswith(kind_prefix):
            continue
        if slide_path_prefix and not el["path"].startswith(slide_path_prefix):
            continue
        return el["id"]
    raise AssertionError(f"no {kind_prefix}* tagged-tree id found")


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_replace_text_inspect_ids_both_systems(tmp_path):
    """G2/P1: `replace_text` addressed by an inspect-emitted pptx id APPLIES
    — both id systems — and python-pptx reads the replaced text back.  The
    pre-G2 writer searched only physical XML id attributes and refused every
    reader-minted id with OOX-E-081 (and its step-5 serialization gate even
    dropped matched span mutations, so the edit never reached the bytes)."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)  # slide 0: textbox "Base Box"; slide 1: title "Title One"

    surface_id = _inspect_ids(src, "--detail", "", slide_path_prefix="slide:0")
    tagged_id = _inspect_ids(src, "--ids", "shape:", slide_path_prefix="/document/presentation/slide:0/")
    assert surface_id.startswith("id-") and tagged_id.startswith("id-")
    assert surface_id != tagged_id, "the two id systems must differ"

    for elem_id, marker in [(surface_id, "G2 surface probe"),
                            (tagged_id, "G2 tagged probe")]:
        out = tmp_path / f"out-{marker.split()[-1]}.pptx"
        result = _apply(src, [{
            "op": "replace_text", "elem": elem_id,
            "old": "Base Box", "new": marker,
        }], out)
        # Truthful accounting (E4): the real slide part is named.
        assert any(p.startswith("ppt/slides/slide") for p in result["changed_parts"]), result
        _validate_ok(out)
        prs = Presentation(out)
        texts = dict(_slide_texts(prs.slides[0]))
        assert texts.get("TextBox 1") == marker, texts
        # Surgical: the other slide is untouched.
        assert any(t == "Title One" for _, t in _slide_texts(prs.slides[1]))

    # E3 refusal contract: a bogus id refuses OOX-E-081, exit 1, no output.
    _apply_expect_reject(src, [{
        "op": "replace_text", "elem": "id-deadbeefdead",
        "old": "Base Box", "new": "Nope",
    }], tmp_path / "bogus.pptx", "OOX-E-081")

    # G2 follow-up (corruption class): an id that resolves to a NON-text-
    # carrying element — the EMPTY title placeholder of a Title-Only layout
    # slide — must refuse OOX-E-100 (exit 1, no output), never inject a raw
    # text child at the `<p:sp>` level (schema-invalid, invisible to
    # python-pptx read-backs).
    title_deck = tmp_path / "title_only.pptx"
    prs = Presentation()
    prs.slides.add_slide(prs.slide_layouts[5])  # Title Only — empty title ph
    prs.save(title_deck)
    ph_id = _inspect_ids(title_deck, "--detail", "placeholder:")
    _apply_expect_reject(title_deck, [{
        "op": "replace_text", "elem": ph_id,
        "old": "", "new": "ALPHA",
    }], tmp_path / "ph_reject.pptx", "OOX-E-100")
    # The text-bearing shape on a NORMAL deck still applies (positive
    # control above) — and validate stays clean on the accepted output.
    _validate_ok(out)


# ---------------------------------------------------------------------------
# W6 ODF — stdlib XML read-back (odfpy banned: GPLv2)
# ---------------------------------------------------------------------------
#
# Fixtures are minimal ODF packages built with zipfile; the write path goes
# through the real CLI (`stichos apply --direct`), the read-back through
# stdlib zipfile + ElementTree.  Element ids are recomputed with the exact
# recipes the executor mirrors (gp-core ElementId::derive /
# content_anchored — sha256 of the serde_json value, first 12 hex chars).

_NS_OFFICE = "urn:oasis:names:tc:opendocument:xmlns:office:1.0"
_NS_TABLE = "urn:oasis:names:tc:opendocument:xmlns:table:1.0"
_NS_TEXT = "urn:oasis:names:tc:opendocument:xmlns:text:1.0"
_NS_FO = "urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"
_NS_STYLE = "urn:oasis:names:tc:opendocument:xmlns:style:1.0"
_NS_DC = "http://purl.org/dc/elements/1.1/"
_NS_META = "urn:oasis:names:tc:opendocument:xmlns:meta:1.0"
_NS_DRAW = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
_NS_PRES = "urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"
_NS_SVG = "urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"
_NS_MANIFEST = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"

_MIME_ODT = "application/vnd.oasis.opendocument.text"
_MIME_ODS = "application/vnd.oasis.opendocument.spreadsheet"
_MIME_ODP = "application/vnd.oasis.opendocument.presentation"


def _odf_package(path, mime, parts):
    """Minimal ODF package: mimetype stored first, then the given parts,
    then a spec-shaped manifest — one `manifest:file-entry` per part plus
    the root entry (the old root-only + bogus `manifest:default` manifest
    made `stichos validate` flag every part as an orphan, ODF-E-025)."""
    with zipfile.ZipFile(path, "w") as z:
        zi = zipfile.ZipInfo("mimetype")
        zi.compress_type = zipfile.ZIP_STORED
        z.writestr(zi, mime)
        for name, data in parts:
            z.writestr(name, data)
        entries = (
            f'<manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/>'
        )
        for name, _ in parts:
            entries += (
                f'<manifest:file-entry manifest:full-path="{name}"'
                f' manifest:media-type="text/xml"/>'
            )
        z.writestr(
            "META-INF/manifest.xml",
            f'<manifest:manifest xmlns:manifest="{_NS_MANIFEST}">'
            f"{entries}"
            f"</manifest:manifest>",
        )


def _content_anchored_id(kind, path_parts, content_hash=""):
    """Mirror of ElementId::content_anchored (gp-core/src/ir.rs)."""
    seed = f"{kind}/{'/'.join(path_parts)}{content_hash}"
    return "id-" + hashlib.sha256(seed.encode()).hexdigest()[:12]


def _derive_id(kind, path_parts, value):
    """Mirror of ElementId::derive — content hash of the serde_json value.

    For a string, serde_json emits the quoted JSON string; json.dumps matches
    (ensure_ascii=False — serde does not escape non-ASCII)."""
    content_hash = hashlib.sha256(
        json.dumps(value, ensure_ascii=False).encode()
    ).hexdigest()
    return _content_anchored_id(kind, path_parts, content_hash)


def _odt_para_id(text):
    return _derive_id("paragraph", ["para:0"], text)


def _odt_table_id():
    return _derive_id("table", ["table:0"], "")


def _ods_cell_id(row, col):
    return _content_anchored_id("sheet_cell", [f"row:{row}:col:{col}"])


def _odp_slide_id(si):
    return _content_anchored_id("slide", [f"slide:{si}"])


def _odp_shape_id(local_name):
    return _content_anchored_id(local_name, [])


def _odf_part(path, name):
    with zipfile.ZipFile(path) as z:
        return z.read(name).decode()


def _odf_meta_terms(path):
    """meta.xml terms (local-name → text) via stdlib ElementTree — the C2-ODF
    read-back oracle (odfpy banned: GPLv2).

    The spec shape nests the terms in an `<office:meta>` container inside the
    `<office:document-meta>` root (pandoc/LibreOffice emit it); flat direct
    children and a legacy `<office:meta>` root are tolerated too.  ElementTree
    DECODES entities on load — the writer escapes on write (the raw-text
    doctrine asserted in the Rust unit tests)."""
    root = ET.fromstring(_odf_part(path, "meta.xml"))
    terms = {}

    def walk(el):
        for child in el:
            tag = child.tag if isinstance(child.tag, str) else ""
            local = tag.split("}")[-1] if "}" in tag else tag
            if local == "meta" and tag.startswith("{%s}" % _NS_OFFICE):
                walk(child)  # the container itself is not a term
            else:
                terms[local] = child.text or ""

    walk(root)
    return terms


def _apply_expect_reject(src, ops, out, code):
    """The honest-rejection half: exit 1 (Wave E3, defect H3), the envelope
    carries accepted=false + the code, and no output file is written
    (INV-2 — never a silent success)."""
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True, text=True,
    )
    # Wave E3: a refusal exits 1 in JSON mode too (the envelope is still
    # printed on stdout); the pre-E3 "exit 0 even on refusal" contract is dead.
    assert proc.returncode == 1, \
        f"a refused apply must exit 1 (Wave E3), got {proc.returncode}: {proc.stderr}"
    result = json.loads(proc.stdout)
    assert result.get("accepted") is False, result
    codes = [d.get("code") for d in result.get("diagnostics") or []]
    assert code in codes, result.get("diagnostics")
    assert not out.exists(), "rejected apply must not write an output file"
    return result


def _base_odt(path):
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-content xmlns:office="{_NS_OFFICE}"'
        f' xmlns:text="{_NS_TEXT}" xmlns:table="{_NS_TABLE}"'
        f' xmlns:fo="{_NS_FO}" xmlns:style="{_NS_STYLE}"'
        f' xmlns:dc="{_NS_DC}">'
        "<office:body><office:text>"
        "<text:p>Guard Anchor</text:p>"
        "<text:p>Second Para</text:p>"
        '<text:p><text:span fo:font-weight="bold">Spanned</text:span></text:p>'
        "<table:table><table:table-row>"
        "<table:table-cell><text:p>CellOne</text:p></table:table-cell>"
        "<table:table-cell><text:p>CellTwo</text:p></table:table-cell>"
        "</table:table-row></table:table>"
        "</office:text></office:body></office:document-content>"
    )
    styles = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-styles xmlns:office="{_NS_OFFICE}"'
        f' xmlns:style="{_NS_STYLE}" xmlns:fo="{_NS_FO}">'
        "<office:styles>"
        '<style:style style:name="GP Body" style:family="paragraph">'
        '<style:text-properties fo:font-size="12pt"/>'
        "</style:style>"
        "</office:styles></office:document-styles>"
    )
    _odf_package(path, _MIME_ODT,
                 [("content.xml", content), ("styles.xml", styles)])


def _base_ods(path):
    """Sheet1 (2x2 string cells), Calc (one cell), Grid (3 cols x 2 rows)."""
    def cell(ref, value):
        return (
            f'<table:table-cell office:value-type="string"'
            f' office:string-value="{value}"><text:p>{value}</text:p>'
            f"</table:table-cell>"
        )

    sheet1 = (
        '<table:table table:name="Sheet1">'
        "<table:table-row>"
        f"{cell('A1', 'Hello')}{cell('B1', 'World')}"
        "</table:table-row>"
        "<table:table-row>"
        f'{cell("A2", "Row2")}<table:table-cell><text:p>B2</text:p></table:table-cell>'
        "</table:table-row>"
        "</table:table>"
    )
    calc = (
        '<table:table table:name="Calc">'
        "<table:table-row>"
        f"{cell('A1', 'CalcCell')}"
        "</table:table-row>"
        "</table:table>"
    )
    grid_rows = ""
    for r in (1, 2):
        grid_rows += "<table:table-row>"
        for c in ("A", "B", "C"):
            grid_rows += cell(f"{c}{r}", f"G{c}{r}")
        grid_rows += "</table:table-row>"
    grid = f'<table:table table:name="Grid">{grid_rows}</table:table>'
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-content xmlns:office="{_NS_OFFICE}"'
        f' xmlns:table="{_NS_TABLE}" xmlns:text="{_NS_TEXT}">'
        f"<office:spreadsheet>{sheet1}{calc}{grid}</office:spreadsheet>"
        "</office:document-content>"
    )
    _odf_package(path, _MIME_ODS, [("content.xml", content)])


def _ods_with_column(path):
    """One sheet whose first row position is a table:table-column pseudo-row
    (number-columns-repeated) — the A1 slot op must honestly refuse."""
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-content xmlns:office="{_NS_OFFICE}"'
        f' xmlns:table="{_NS_TABLE}" xmlns:text="{_NS_TEXT}">'
        '<office:spreadsheet><table:table table:name="Data">'
        '<table:table-column table:number-columns-repeated="2"/>'
        "<table:table-row>"
        '<table:table-cell office:value-type="string" office:string-value="P1">'
        "<text:p>P1</text:p></table:table-cell>"
        '<table:table-cell office:value-type="string" office:string-value="P2">'
        "<text:p>P2</text:p></table:table-cell>"
        "</table:table-row>"
        "</table:table></office:spreadsheet></office:document-content>"
    )
    _odf_package(path, _MIME_ODS, [("content.xml", content)])


def _ods_one_col(path):
    """A 1-column, 2-row sheet — a full-width multi-row merge must refuse."""
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-content xmlns:office="{_NS_OFFICE}"'
        f' xmlns:table="{_NS_TABLE}" xmlns:text="{_NS_TEXT}">'
        '<office:spreadsheet><table:table table:name="Data">'
        "<table:table-row>"
        '<table:table-cell office:value-type="string" office:string-value="A1">'
        "<text:p>A1</text:p></table:table-cell>"
        "</table:table-row>"
        "<table:table-row>"
        '<table:table-cell office:value-type="string" office:string-value="A2">'
        "<text:p>A2</text:p></table:table-cell>"
        "</table:table-row>"
        "</table:table></office:spreadsheet></office:document-content>"
    )
    _odf_package(path, _MIME_ODS, [("content.xml", content)])


def _base_odp(path):
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-content xmlns:office="{_NS_OFFICE}"'
        f' xmlns:draw="{_NS_DRAW}" xmlns:text="{_NS_TEXT}"'
        f' xmlns:presentation="{_NS_PRES}">'
        "<office:presentation>"
        f'<draw:page draw:name="page1" xmlns:svg="{_NS_SVG}">'
        '<draw:frame draw:name="Frame1"><draw:text-box>'
        "<text:p>Old Shape Text</text:p>"
        "</draw:text-box></draw:frame>"
        "</draw:page>"
        "</office:presentation></office:document-content>"
    )
    _odf_package(path, _MIME_ODP, [("content.xml", content)])


def _ods_sheet_names(path):
    """Sheet names in document order (stdlib ElementTree read-back)."""
    root = ET.fromstring(_odf_part(path, "content.xml"))
    names = []
    for el in root.iter(f"{{{_NS_OFFICE}}}spreadsheet"):
        for sheet in el:
            if sheet.tag == f"{{{_NS_TABLE}}}table":
                names.append(sheet.get(f"{{{_NS_TABLE}}}name"))
    return names


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_odt_text_ops_readback(tmp_path):
    src = tmp_path / "in.odt"
    _base_odt(src)
    out1 = tmp_path / "out1.odt"
    _apply(src, [
        {"op": "replace_text", "elem": _odt_para_id("Guard Anchor"),
         "old": "Guard", "new": "ZZGuard"},
        {"op": "delete", "elem": _odt_para_id("Second Para")},
    ], out1)
    content1 = _odf_part(out1, "content.xml")
    assert "ZZGuard Anchor" in content1
    assert ">Guard Anchor<" not in content1
    assert "Second Para" not in content1
    # The rewritten paragraph's id is content-anchored on the NEW text.
    out2 = tmp_path / "out2.odt"
    _apply(out1, [
        {"op": "docx_add_paragraph", "anchor": _odt_para_id("ZZGuard Anchor"),
         "content": "ZZ Added"},
    ], out2)
    root = ET.fromstring(_odf_part(out2, "content.xml"))
    paras = root.findall(f".//{{{_NS_TEXT}}}p")
    assert "ZZ Added" in _odf_part(out2, "content.xml")
    # Fixture had 5 text:p (3 paragraphs + 2 table cells); +1 added, -1 deleted.
    assert len(paras) == 5, [ "".join(p.itertext()) for p in paras ]


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_odt_table_cell_readback(tmp_path):
    src = tmp_path / "in.odt"
    _base_odt(src)
    out = tmp_path / "out.odt"
    _apply(src, [
        {"op": "docx_set_table_cell", "table": _odt_table_id(),
         "row": 0, "col": 0, "content": "ZZCell"},
    ], out)
    content = _odf_part(out, "content.xml")
    assert "ZZCell" in content
    assert "CellOne" not in content
    assert "CellTwo" in content  # the sibling cell is untouched


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_odt_style_ops_readback(tmp_path):
    src = tmp_path / "in.odt"
    _base_odt(src)
    out = tmp_path / "out.odt"
    _apply(src, [
        {"op": "set_style", "style_id": "ZZGuardStyle",
         "name": "ZZ Guard Style", "style_type": "paragraph",
         "bold": True, "font_name": "Inter", "font_size_pt": 12.0},
        {"op": "assign_style", "elem": _odt_para_id("Guard Anchor"),
         "style_id": "ZZGuardStyle"},
    ], out)
    styles = _odf_part(out, "styles.xml")
    assert 'style:name="ZZGuardStyle"' in styles
    content = _odf_part(out, "content.xml")
    assert 'text:style-name="ZZGuardStyle"' in content


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_odt_run_props_readback(tmp_path):
    src = tmp_path / "in.odt"
    _base_odt(src)
    out = tmp_path / "out.odt"
    _apply(src, [
        {"op": "set_run_props", "elem": _odt_para_id("Guard Anchor"),
         "props": {"bold": True, "italic": False,
                   "font_name": "Inter", "font_size_pt": 11.0}},
    ], out)
    content = _odf_part(out, "content.xml")
    assert 'fo:font-weight="bold"' in content
    assert 'fo:font-name="Inter"' in content
    assert 'fo:font-size="11pt"' in content


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_ods_cell_value_readback(tmp_path):
    src = tmp_path / "in.ods"
    _base_ods(src)
    out = tmp_path / "out.ods"
    _apply(src, [
        {"op": "set_cell_value", "cell": _ods_cell_id(0, 0),
         "value": "ZZVal"},
    ], out)
    content = _odf_part(out, "content.xml")
    assert 'office:string-value="ZZVal"' in content
    assert ">Hello<" not in content
    assert 'office:string-value="World"' in content  # sibling untouched


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_ods_formula_readback(tmp_path):
    src = tmp_path / "in.ods"
    _base_ods(src)
    out = tmp_path / "out.ods"
    _apply(src, [
        {"op": "write_formula", "cell_ref": "B2", "formula": "=1+1"},
    ], out)
    content = _odf_part(out, "content.xml")
    assert 'table:formula="of:=1+1"' in content
    # refuse-eval policy: no cached value is fabricated.
    b2_region = content[content.index('table:formula="of:=1+1"'):]
    b2_tag = b2_region[: b2_region.index(">")]
    assert "office:value=" not in b2_tag


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_ods_sheet_lifecycle_readback(tmp_path):
    src = tmp_path / "in.ods"
    _base_ods(src)
    assert _ods_sheet_names(src) == ["Sheet1", "Calc", "Grid"]
    cur = src
    out1 = tmp_path / "out1.ods"
    _apply(cur, [{"op": "add_sheet", "sheet_name": "Extra"}], out1)
    cur = out1
    out2 = tmp_path / "out2.ods"
    _apply(cur, [{"op": "rename_sheet", "sheet_name": "Sheet1",
                  "new_name": "Renamed"}], out2)
    cur = out2
    out3 = tmp_path / "out3.ods"
    _apply(cur, [{"op": "reorder_sheet", "sheet_name": "Extra",
                  "position": 0}], out3)
    cur = out3
    out4 = tmp_path / "out4.ods"
    _apply(cur, [{"op": "copy_sheet", "sheet_name": "Renamed",
                  "new_name": "RenamedCopy"}], out4)
    cur = out4
    out5 = tmp_path / "out5.ods"
    _apply(cur, [{"op": "delete_sheet", "sheet_name": "Calc"}], out5)
    assert _ods_sheet_names(out5) == ["Extra", "Renamed", "Grid", "RenamedCopy"]


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_ods_merge_and_unmerge_readback(tmp_path):
    src = tmp_path / "in.ods"
    _base_ods(src)
    merged = tmp_path / "merged.ods"
    _apply(src, [
        {"op": "merge_cells", "sheet_name": "Grid", "range": "A1:B2"},
    ], merged)
    content = _odf_part(merged, "content.xml")
    assert 'table:number-columns-spanned="2"' in content
    assert 'table:number-rows-spanned="2"' in content
    assert "<table:covered-table-cell" in content
    unmerged = tmp_path / "unmerged.ods"
    _apply(merged, [
        {"op": "unmerge_cells", "sheet_name": "Grid", "range": "A1:B2"},
    ], unmerged)
    content2 = _odf_part(unmerged, "content.xml")
    assert "number-columns-spanned" not in content2
    assert "number-rows-spanned" not in content2
    assert "covered-table-cell" not in content2
    # Documented lossy round-trip: the master's value survives, the covered
    # cells' values were discarded at merge time.
    assert 'office:string-value="GA1"' in content2
    for lost in ("GB1", "GA2", "GB2"):
        assert f'office:string-value="{lost}"' not in content2


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_ods_cell_comment_readback(tmp_path):
    src = tmp_path / "in.ods"
    _base_ods(src)
    out = tmp_path / "out.ods"
    _apply(src, [
        {"op": "set_cell_comment", "sheet_name": "Sheet1",
         "cell_ref": "A1", "text": "ZZ Note", "author": "ZZGuard"},
    ], out)
    content = _odf_part(out, "content.xml")
    assert "<office:annotation" in content
    assert "ZZ Note" in content
    assert "ZZGuard" in content


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_odp_text_and_shape_readback(tmp_path):
    src = tmp_path / "in.odp"
    _base_odp(src)
    out1 = tmp_path / "out1.odp"
    _apply(src, [
        {"op": "set_slide_text", "slide_id": _odp_slide_id(0),
         "shape_id": _odp_shape_id("frame"), "text": "ZZ Slide"},
    ], out1)
    content1 = _odf_part(out1, "content.xml")
    assert "ZZ Slide" in content1
    assert "Old Shape Text" not in content1
    out2 = tmp_path / "out2.odp"
    _apply(out1, [
        {"op": "set_shape_props", "slide_id": _odp_slide_id(0),
         "shape_id": _odp_shape_id("frame"),
         "x_pt": 72.0, "y_pt": 36.0, "width_pt": 200.0, "height_pt": 50.0},
    ], out2)
    content2 = _odf_part(out2, "content.xml")
    assert 'svg:x="2.54cm"' in content2
    assert 'svg:width="7.056cm"' in content2


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_reject_slot_op_on_pseudo_row(tmp_path):
    src = tmp_path / "in.ods"
    _ods_with_column(src)
    out = tmp_path / "out.ods"
    # A1 lands on the table:table-column pseudo-row: present in the reader IR
    # but with no DOM node to patch — ODF-E-021 honest rejection.
    _apply_expect_reject(
        src,
        [{"op": "write_formula", "cell_ref": "A1", "formula": "=1+1"}],
        out,
        "ODF-E-021",
    )
    # Positive control: A2 is the first real cell — the same op applies.
    out2 = tmp_path / "out2.ods"
    _apply(src, [
        {"op": "write_formula", "cell_ref": "A2", "formula": "=1+1"},
    ], out2)
    content = _odf_part(out2, "content.xml")
    assert 'table:formula="of:=1+1"' in content


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odf_reject_full_width_multi_row_merge(tmp_path):
    src = tmp_path / "in.ods"
    _ods_one_col(src)
    out = tmp_path / "out.ods"
    # The merge would reduce row A2 to a covered placeholder — a
    # fully-covered row the coordinate layer skips: ODF-E-022.
    result = _apply_expect_reject(
        src,
        [{"op": "merge_cells", "sheet_name": "Data", "range": "A1:A2"}],
        out,
        "ODF-E-022",
    )
    msgs = " ".join(d.get("message", "")
                    for d in result.get("diagnostics") or [])
    assert "would fully cover row" in msgs


# ---------------------------------------------------------------------------
# W8 xml_patch escape-hatch oracle: the raw-XML op applied through the `apply`
# verb (executor pre-pass), read back with python-docx / openpyxl / python-pptx
# (and zipfile+ElementTree where the library has no API for the mutation).
# ---------------------------------------------------------------------------


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xml_patch_docx_append_child(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "xml_patch",
        "part": "word/document.xml",
        "xpath": "//w:body/w:p[1]",
        "action": "append_child",
        "xml": '<w:r><w:t xml:space="preserve"> APPENDED</w:t></w:r>',
    }], out)
    # Read-back: python-docx sees the appended run's text on the paragraph.
    d = docx.Document(out)
    assert any("APPENDED" in p.text for p in d.paragraphs)


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xml_patch_xlsx_set_attr(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    # Marker attribute on <sheetData> — the corpus-sweep convention
    # (ZZNET-prefixed, absent everywhere else).  Target choice is empirical:
    # openpyxl's readers REJECT unknown attributes on <workbook> and <sheet>
    # (strict serialisable descriptors), but tolerate them on <sheetData> —
    # so the marker must land somewhere the python oracle can still load.
    _apply(src, [{
        "op": "xml_patch",
        "part": "xl/worksheets/sheet1.xml",
        "xpath": "//sheetData",
        "action": "set_attr",
        "attrs": {"zznetGuard": "ZZNETXMLPATCH"},
    }], out)
    # openpyxl still loads the workbook with its content intact...
    wb = openpyxl.load_workbook(out)
    assert wb["Data"]["A1"].value == "Name"
    assert wb["Data"]["B2"].value == 42
    # ...and zipfile+ElementTree sees the marker attribute in the part.
    with zipfile.ZipFile(out) as z:
        root = ET.fromstring(z.read("xl/worksheets/sheet1.xml"))
    sheet_data = root.find(
        "{http://schemas.openxmlformats.org/spreadsheetml/2006/main}sheetData")
    assert sheet_data is not None
    assert sheet_data.attrib.get("zznetGuard") == "ZZNETXMLPATCH"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xml_patch_pptx_slide_size(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    # Discover the original <p:sldSz> cx from the INPUT deck (zipfile+ET)...
    ns = {"p": "http://schemas.openxmlformats.org/presentationml/2006/main"}
    with zipfile.ZipFile(src) as z:
        pres = ET.fromstring(z.read("ppt/presentation.xml"))
    orig_cx = int(pres.find("p:sldSz", ns).attrib["cx"])
    doubled = orig_cx * 2
    assert doubled != orig_cx  # sanity: doubling is a real change
    _apply(src, [{
        "op": "xml_patch",
        "part": "ppt/presentation.xml",
        "xpath": "//p:sldSz",
        "action": "set_attr",
        "attrs": {"cx": str(doubled)},
    }], out)
    # ...read-back: python-pptx sees the doubled slide width (EMU).
    prs = Presentation(out)
    assert prs.slide_width == doubled


# ---------------------------------------------------------------------------
# W8 script tool oracle: `stichos script --doc` (the document API) — the
# script writes through the sandboxed host, the python lib reads back.
# ---------------------------------------------------------------------------


def _script(src, rhai, out, direct=False):
    """Run `stichos script --doc src <rhai> --output out --json` and parse."""
    script_path = pathlib.Path(str(out) + ".rhai")
    script_path.write_text(rhai)
    cmd = [str(STICHOS), "script", str(script_path), "--doc", str(src),
           "--output", str(out), "--json"]
    if direct:
        cmd.append("--direct")
    proc = subprocess.run(cmd, capture_output=True, text=True)
    assert proc.returncode == 0, proc.stderr
    return json.loads(proc.stdout)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_script_docx_add_paragraph(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    src_before = src.read_bytes()
    result = _script(
        src,
        'doc.add_paragraph("para:0", "Script-added paragraph");\ndoc.commit();\n',
        out,
        direct=True,
    )
    assert result.get("success") is True, result.get("diagnostics")
    errors = [d for d in result.get("diagnostics") or [] if d.get("severity") == "error"]
    assert not errors, errors
    ids = result.get("journal_ids") or []
    assert len(ids) == 1 and ids[0].startswith("script-"), ids
    assert result.get("output_path") == str(out)
    # Read-back: python-docx sees the scripted paragraph.
    d = docx.Document(out)
    assert "Script-added paragraph" in [p.text for p in d.paragraphs]
    # The source is untouched: commits land in --output only.
    assert src.read_bytes() == src_before


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_script_xlsx_append_row(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)  # 'Data' sheet, rows 1-2
    result = _script(src, 'doc.append(["Beta", 7, true]);\ndoc.commit();\n', out)
    assert result.get("success") is True, result.get("diagnostics")
    ws = openpyxl.load_workbook(out)["Data"]
    # Row tracking: the append landed on the first free row (3).
    assert ws["A3"].value == "Beta"
    assert ws["B3"].value == 7
    assert ws["C3"].value is True
    # Existing content preserved.
    assert ws["A1"].value == "Name"
    assert ws["B2"].value == 42


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_script_pptx_add_slide(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)  # 2 slides; slide 0 uses the Blank layout
    blank_uri = _layout_part_uri(src, 0)
    result = _script(src, f'doc.add_slide("{blank_uri}");\ndoc.commit();\n', out)
    assert result.get("success") is True, result.get("diagnostics")
    prs = Presentation(out)
    assert len(prs.slides._sldIdLst) == 3
    assert prs.slides[2].slide_layout.name == "Blank"
    # Originals intact.
    assert prs.slides[0].shapes[0].text_frame.text == "Base Box"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_script_format_mismatch_refused(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    result = _script(src, 'doc.add_paragraph("para:0", "x");\ndoc.commit();\n', out)
    assert result.get("success") is False
    codes = [d.get("code") for d in result.get("diagnostics") or []]
    assert "RHI-E-007" in codes, codes
    assert not out.exists()


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_script_docx_xml_patch(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    src_before = src.read_bytes()
    # The raw escape hatch THROUGH THE SCRIPT route: append_child (string
    # operand) + set_attr (map operand) in ONE commit.  The Rhai fragment
    # carries escaped inner quotes (xml:space="preserve").
    rhai = (
        'doc.xml_patch("word/document.xml", "//w:body/w:p[1]", "append_child", '
        '"<w:r><w:t xml:space=\\"preserve\\"> APPENDED</w:t></w:r>");\n'
        'doc.xml_patch("word/document.xml", "//w:body", "set_attr", '
        '#{ "w:guard": "ZZNETSCRIPT" });\n'
        'doc.commit();\n'
    )
    result = _script(src, rhai, out, direct=True)
    assert result.get("success") is True, result.get("diagnostics")
    ids = result.get("journal_ids") or []
    assert len(ids) == 1 and ids[0].startswith("script-"), ids
    # Read-back: python-docx sees the appended run's text.
    d = docx.Document(out)
    assert any("APPENDED" in p.text for p in d.paragraphs)
    # The set_attr marker is byte-visible in the output part.
    with zipfile.ZipFile(out) as z:
        body = z.read("word/document.xml").decode("utf-8", "replace")
    assert "ZZNETSCRIPT" in body
    # The source is untouched: commits land in --output only.
    assert src.read_bytes() == src_before


# ---------------------------------------------------------------------------
# Wave A4 (audit V3): comment-add e2e — the journey that was dead on both
# shipped surfaces.  The new `docx_add_comment` PatchOp, the CLI
# `edit --kind comment` sugar and the MCP `add_comment` tool must all
# (a) persist the modified bytes to the `<stem>.edited.<ext>` sidecar (the
# input is never modified in place), (b) produce a package that LOADS in
# python-docx with the comment visible (D1 loadability doctrine), and
# (c) refuse honestly with registry diagnostics on a bogus anchor.  The odt
# path is stdlib-only (zipfile + ElementTree — odfpy banned: GPLv2).
# ---------------------------------------------------------------------------


def _run_edit_comment(src, text, element_id, extra=()):
    """Run `stichos edit --kind comment … --apply --json src` and parse.

    Exit-code contract (Wave E3, defect H3): a refusal (status error /
    accepted false) exits 1, success exits 0 — the envelope on stdout is
    printed in both cases."""
    cmd = [str(STICHOS), "edit", "--kind", "comment",
           "--element-id", element_id, "--new-text", text,
           "--apply", "--json", str(src), *extra]
    proc = subprocess.run(cmd, capture_output=True, text=True)
    result = json.loads(proc.stdout)
    refused = (result.get("status") == "error"
               or result.get("accepted") is False
               or result.get("success") is False)
    expected_rc = 1 if refused else 0
    assert proc.returncode == expected_rc, \
        (f"exit code {proc.returncode} inconsistent with the envelope "
         f"(refused={refused}): {result} stderr={proc.stderr}")
    return result


def _mcp_tools_call(requests):
    """Feed JSON-RPC lines to `stichos serve --transport stdio`; return
    {id: response} parsed from stdout."""
    inp = "\n".join(json.dumps(r) for r in requests) + "\n"
    proc = subprocess.run([str(STICHOS), "serve", "--transport", "stdio"],
                          input=inp, capture_output=True, text=True, timeout=120)
    out = {}
    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        out[msg.get("id")] = msg
    return out


def _mcp_initialize():
    return {"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}}}


def _minimal_odt(path):
    """Stdlib-built minimal odt: mimetype first (STORED) + manifest +
    content.xml with one paragraph — the shape the ODF validator accepts."""
    content = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<office:document-content '
        'xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" '
        'xmlns:dc="http://purl.org/dc/elements/1.1/" '
        'xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">'
        '<office:body><office:text><text:p>Note body</text:p></office:text></office:body>'
        '</office:document-content>'
    ).encode()
    manifest = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        '<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">'
        '<manifest:file-entry manifest:full-path="/" '
        'manifest:media-type="application/vnd.oasis.opendocument.text"/>'
        '<manifest:file-entry manifest:full-path="content.xml" '
        'manifest:media-type="text/xml"/>'
        '</manifest:manifest>'
    ).encode()
    with zipfile.ZipFile(path, "w") as z:
        info = zipfile.ZipInfo("mimetype")
        info.compress_type = zipfile.ZIP_STORED
        z.writestr(info, "application/vnd.oasis.opendocument.text")
        z.writestr("META-INF/manifest.xml", manifest)
        z.writestr("content.xml", content)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_add_comment_op_apply(tmp_path):
    """apply route: `docx_add_comment` → python-docx loads the output and
    sees the comment (count + text + author); range markup and the comments
    relationship are present; a second comment appends with a fresh numeric
    id (the pre-A1 append path nested a whole w:comments document)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [
        {"op": "docx_add_comment", "anchor": "para:0",
         "text": "applied comment", "author": "Oracle", "initials": "OR"},
    ], out)
    d2 = docx.Document(out)
    assert len(d2.comments) == 1
    c = list(d2.comments)[0]
    assert "applied comment" in c.text
    assert c.author == "Oracle"
    with zipfile.ZipFile(out) as z:
        rels = z.read("word/_rels/document.xml.rels").decode()
        body = z.read("word/document.xml").decode()
    assert "relationships/comments" in rels
    assert "commentRangeStart" in body and "commentReference" in body

    out2 = tmp_path / "out2.docx"
    _apply(out, [
        {"op": "docx_add_comment", "anchor": "para:0", "text": "second comment"},
    ], out2)
    d3 = docx.Document(out2)
    assert len(d3.comments) == 2
    assert len({cc.comment_id for cc in d3.comments}) == 2
    assert any("second comment" in cc.text for cc in d3.comments)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_cli_edit_comment_sidecar_loads(tmp_path):
    """CLI route: `edit --kind comment` persists the sidecar (input untouched),
    reports `output_path`, and python-docx loads the sidecar with the comment;
    inspect-emitted `id-…` anchors resolve through the IR id-index too."""
    src = tmp_path / "cli.docx"
    _base_docx(src)
    before = src.read_bytes()
    r = _run_edit_comment(src, "cli comment", "para:0",
                          extra=["--author", "Cli-Agent"])
    assert r.get("status") == "ok", r
    assert r.get("accepted") is True
    sidecar = tmp_path / "cli.edited.docx"
    assert r.get("output_path") == str(sidecar), r
    assert sidecar.exists()
    assert src.read_bytes() == before, "input must never be modified in place"
    d = docx.Document(sidecar)
    assert len(d.comments) == 1
    assert any("cli comment" in c.text for c in d.comments)
    assert list(d.comments)[0].author == "Cli-Agent"

    # inspect-emitted id anchor (the lead's V3 repro shape).
    src2 = tmp_path / "cli2.docx"
    shutil.copy(src, src2)
    insp_proc = subprocess.run([str(STICHOS), "inspect", str(src2), "-j"],
                               capture_output=True, text=True)
    assert insp_proc.returncode == 0, insp_proc.stderr
    insp = json.loads(insp_proc.stdout)
    para_ids = [e["id"] for e in insp.get("element_ids_sample", [])
                if e.get("kind") == "paragraph"]
    assert para_ids, "inspect must emit paragraph ids"
    r2 = _run_edit_comment(src2, "id anchored", para_ids[0])
    assert r2.get("status") == "ok", r2
    d2 = docx.Document(tmp_path / "cli2.edited.docx")
    assert any("id anchored" in c.text for c in d2.comments)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_mcp_add_comment_persists(tmp_path):
    """MCP route: tools/call add_comment actually changes bytes — the
    sidecar appears and python-docx loads it with the comment; the input is
    untouched (the pre-A4 arm computed the bytes and dropped them)."""
    src = tmp_path / "mcp.docx"
    _base_docx(src)
    before = src.read_bytes()
    reqs = [
        _mcp_initialize(),
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
         "params": {"name": "add_comment", "arguments": {
             "path": str(src), "text": "mcp comment",
             "element_id": "para:0", "author": "Mcp-Agent",
             "initials": "MA"}}},
    ]
    call = _mcp_tools_call(reqs)[2]
    assert call["result"].get("isError") is False, call
    sc = call["result"]["structuredContent"]
    assert sc.get("status") == "ok", sc
    assert sc.get("accepted") is True
    sidecar = tmp_path / "mcp.edited.docx"
    assert sc.get("output_path") == str(sidecar), sc
    assert sidecar.exists()
    assert src.read_bytes() == before
    d = docx.Document(sidecar)
    assert len(d.comments) == 1
    assert any("mcp comment" in c.text for c in d.comments)
    assert list(d.comments)[0].author == "Mcp-Agent"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_cli_edit_comment_bad_anchor_refused(tmp_path):
    """Negative: a bogus anchor is an honest refusal — status error,
    accepted=false, registry code OOX-E-081, NO sidecar, input untouched.
    An xlsx target has no comment route at all (CLI-E-001)."""
    src = tmp_path / "neg.docx"
    _base_docx(src)
    before = src.read_bytes()
    r = _run_edit_comment(src, "orphan", "para:99")
    assert r.get("status") == "error", r
    assert r.get("accepted") is False
    codes = [d.get("code") for d in r.get("diagnostics") or []]
    assert "OOX-E-081" in codes, codes
    assert r.get("output_path") is None
    assert not (tmp_path / "neg.edited.docx").exists()
    assert src.read_bytes() == before

    # MCP side: the refusal surfaces as a JSON-RPC error (isError).
    reqs = [
        _mcp_initialize(),
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
         "params": {"name": "add_comment", "arguments": {
             "path": str(src), "text": "orphan", "element_id": "para:99"}}},
    ]
    call = _mcp_tools_call(reqs)[2]
    assert call["result"].get("isError") is True, call
    assert "OOX-E-081" in call["result"]["content"][0]["text"], call
    assert not (tmp_path / "neg.edited.docx").exists()


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_cli_edit_comment_unsupported_format(tmp_path):
    """Negative: xlsx has no comment route — honest CLI-E-001 refusal."""
    src = tmp_path / "sheet.xlsx"
    _base_xlsx(src)
    r = _run_edit_comment(src, "nope", "A1")
    assert r.get("status") == "error", r
    assert r.get("accepted") is False
    codes = [d.get("code") for d in r.get("diagnostics") or []]
    assert "CLI-E-001" in codes, codes
    assert not (tmp_path / "sheet.edited.xlsx").exists()


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_cli_edit_comment_odt_annotation(tmp_path):
    """odt path end-to-end (stdlib only — odfpy banned): the sidecar is a
    valid ODF zip whose content.xml parses and carries the new
    office:annotation (creator + text) inside office:text; the fixture's
    pre-existing annotations survive."""
    src = tmp_path / "note.odt"
    _minimal_odt(src)
    before = src.read_bytes()
    r = _run_edit_comment(src, "odt comment", "para:0",
                          extra=["--author", "Odt-Agent"])
    assert r.get("status") == "ok", r
    assert r.get("accepted") is True
    sidecar = tmp_path / "note.edited.odt"
    assert r.get("output_path") == str(sidecar), r
    assert sidecar.exists()
    assert src.read_bytes() == before
    with zipfile.ZipFile(sidecar) as z:
        assert z.namelist()[0] == "mimetype"
        content = z.read("content.xml").decode()
    root = ET.fromstring(content)  # well-formedness
    office_ns = "urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    dc_ns = "http://purl.org/dc/elements/1.1/"
    annos = list(root.iter("{%s}annotation" % office_ns))
    assert len(annos) == 1
    txt = "".join(annos[0].itertext())
    assert "odt comment" in txt
    creators = [e.text for e in annos[0].iter("{%s}creator" % dc_ns)]
    assert "Odt-Agent" in creators


# ---------------------------------------------------------------------------
# Wave C2 (audit V14/R34/W22/C14): core document properties — `set_core_props`
# merge-edit read-back through python-docx / openpyxl / python-pptx, plus the
# honest-refusal negatives (no-fields, invalid W3CDTF, missing core part).
# C2-ODF (alignment-audit §9.5 B1): odt/ods/odp merge-edit — or CREATE with
# manifest wiring — meta.xml; read-back via stdlib ElementTree (odfpy banned:
# GPLv2); operands with no ODF equivalent refuse ODF-E-022.
# ---------------------------------------------------------------------------


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_core_props(tmp_path):
    from datetime import datetime, timezone

    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    # Preset distinguishable core values — including an OLD modified date,
    # which the op must REFRESH (editor-save semantics), and an old creator
    # that a merge of `title` alone must never touch.
    d = docx.Document(str(src))
    cp = d.core_properties
    cp.author = "Old Author"
    cp.title = "Old Title"
    cp.created = datetime(1999, 12, 31, 23, 59, 59, tzinfo=timezone.utc)
    cp.modified = datetime(2001, 2, 3, 4, 5, 6, tzinfo=timezone.utc)
    cp.revision = 7
    d.save(src)

    _apply(src, [{
        "op": "set_core_props",
        "title": "New Title",
        "creator": "New Creator",
        "subject": "Subj",
        "keywords": "kw1, kw2",
        "category": "Cat",
        "description": "Desc & <special>",
        "last_modified_by": "Editor",
        "revision": 42,
        "language": "en-US",
    }], out)

    d2 = docx.Document(str(out))
    cp2 = d2.core_properties
    assert cp2.title == "New Title"
    assert cp2.author == "New Creator"  # dc:creator
    assert cp2.subject == "Subj"
    assert cp2.keywords == "kw1, kw2"
    assert cp2.category == "Cat"
    # python-docx maps `comments` ↔ dc:description — the C2 op's
    # `description` field is the same element (escapes round-trip).
    assert cp2.comments == "Desc & <special>"
    assert cp2.last_modified_by == "Editor"
    assert cp2.revision == 42
    assert cp2.language == "en-US"
    # Merge semantics: `created` untouched; `modified` refreshed to now.
    assert cp2.created == datetime(1999, 12, 31, 23, 59, 59, tzinfo=timezone.utc)
    assert cp2.modified.year >= 2026
    assert cp2.modified != datetime(2001, 2, 3, 4, 5, 6, tzinfo=timezone.utc)
    # The document content survives the package-level surgery.
    assert any("First paragraph" in p.text for p in d2.paragraphs)

    # An explicit `modified` wins over the refresh; everything else merges.
    out2 = tmp_path / "out2.docx"
    _apply(out, [{"op": "set_core_props", "modified": "2020-05-05T05:05:05Z"}], out2)
    cp3 = docx.Document(str(out2)).core_properties
    assert cp3.modified == datetime(2020, 5, 5, 5, 5, 5, tzinfo=timezone.utc)
    assert cp3.title == "New Title"
    assert cp3.author == "New Creator"


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_set_core_props(tmp_path):
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    wb = openpyxl.load_workbook(str(src))
    wb.properties.creator = "Old Author"
    wb.properties.title = "Old Title"
    wb.save(src)

    _apply(src, [{
        "op": "set_core_props",
        "title": "New Title",
        "creator": "New Creator",
        "keywords": "k1",
        "category": "Cat",
        "description": "Desc",
        "last_modified_by": "Editor",
        "revision": 9,
        "language": "de-DE",
    }], out)

    wb2 = openpyxl.load_workbook(str(out))
    p = wb2.properties
    assert p.title == "New Title"
    assert p.creator == "New Creator"
    assert p.keywords == "k1"
    assert p.category == "Cat"
    assert p.description == "Desc"
    assert p.lastModifiedBy == "Editor"
    # openpyxl's DocumentProperties keeps `revision` as the raw string.
    assert str(p.revision) == "9"
    assert p.language == "de-DE"
    # openpyxl stamps `modified` itself on save, so the refresh is only
    # observable here as "still a valid datetime" — the exact refresh
    # semantics are asserted in the docx test and the Rust unit tests.
    assert p.modified is not None and p.modified.year >= 2026
    # The cells survive the package-level surgery.
    assert wb2["Data"]["A1"].value == "Name"
    assert wb2["Data"]["B2"].value == 42


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_core_props(tmp_path):
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    prs = Presentation(str(src))
    cp = prs.core_properties
    cp.author = "Old Author"
    cp.title = "Old Title"
    cp.comments = "Old Comments"
    prs.save(src)

    _apply(src, [{
        "op": "set_core_props",
        "title": "New Title",
        "creator": "New Creator",
        "description": "New Desc",
        "subject": "Subj",
    }], out)

    prs2 = Presentation(str(out))
    cp2 = prs2.core_properties
    assert cp2.title == "New Title"
    assert cp2.author == "New Creator"  # dc:creator
    # python-pptx maps `comments` ↔ dc:description — the op's `description`.
    assert cp2.comments == "New Desc"
    assert cp2.subject == "Subj"
    # The slides survive the package-level surgery.
    assert len(prs2.slides._sldIdLst) == 2


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odt_set_core_props_creates_meta_xml(tmp_path):
    """C2-ODF create path: _base_odt carries NO meta.xml — the op must
    create the part, wire the manifest, and nest the terms in the spec
    `<office:meta>` container (stdlib ElementTree read-back)."""
    src, out = tmp_path / "in.odt", tmp_path / "out.odt"
    _base_odt(src)

    _apply(src, [{
        "op": "set_core_props",
        "title": "New Title",
        "creator": "New Creator",
        "subject": "Subj",
        "keywords": "kw1",
        "description": "Desc & <special>",
        "language": "en-US",
    }], out)

    # The created part is wired into the manifest ...
    with zipfile.ZipFile(out) as z:
        assert "meta.xml" in z.namelist()
        manifest = z.read("META-INF/manifest.xml").decode()
    assert "meta.xml" in manifest, manifest
    # ... parses, and the terms land in the spec container.
    terms = _odf_meta_terms(out)
    assert terms["title"] == "New Title"
    assert terms["creator"] == "New Creator"
    assert terms["subject"] == "Subj"
    assert terms["keyword"] == "kw1"
    # Raw-text doctrine: the writer escapes `& < >`; ElementTree decodes.
    assert terms["description"] == "Desc & <special>"
    assert terms["language"] == "en-US"
    # The create path stamps both dates (modified:None refresh semantics).
    assert terms["date"].startswith("20")
    assert terms["creation-date"].startswith("20")
    # The document content survives the package-level surgery.
    assert "Guard Anchor" in _odf_part(out, "content.xml")
    # validate is wired for ODF (T1 / audit §11.4 #2 fix) — cross-check it.
    _validate_ok(out)


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_ods_set_core_props_merge_existing_meta(tmp_path):
    """C2-ODF merge path: an existing spec-shaped meta.xml (LibreOffice
    style) — the op replaces the named term in place, refreshes dc:date
    only when the operand is absent, and never touches the other terms."""
    src, out = tmp_path / "in.ods", tmp_path / "out.ods"
    _base_ods(src)
    meta = (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<office:document-meta xmlns:office="{_NS_OFFICE}"'
        f' xmlns:meta="{_NS_META}" xmlns:dc="{_NS_DC}" office:version="1.2">'
        "<office:meta>"
        "<meta:generator>LibreOffice/7</meta:generator>"
        "<dc:title>Old Title</dc:title>"
        "<meta:creation-date>2001-02-03T04:05:06</meta:creation-date>"
        "<dc:date>2001-02-03T04:05:06</dc:date>"
        "<meta:editing-duration>PT10S</meta:editing-duration>"
        "</office:meta></office:document-meta>"
    )
    # Append meta.xml AND wire it into the manifest (a spec-shaped package
    # lists every part; the validator flags an unmanifested part as an
    # orphan, ODF-E-025).
    with zipfile.ZipFile(src) as zin:
        existing = {n: zin.read(n) for n in zin.namelist()}
    existing["meta.xml"] = meta.encode()
    manifest = existing["META-INF/manifest.xml"].decode()
    manifest = manifest.replace(
        "</manifest:manifest>",
        f'<manifest:file-entry manifest:full-path="meta.xml"'
        f' manifest:media-type="text/xml"/></manifest:manifest>',
    )
    with zipfile.ZipFile(src, "w") as z:
        for n, data in existing.items():
            if n == "META-INF/manifest.xml":
                data = manifest.encode()
            z.writestr(n, data)

    _apply(src, [{
        "op": "set_core_props",
        "title": "New Title",
        "modified": "2020-05-05T05:05:05Z",
    }], out)

    terms = _odf_meta_terms(out)
    assert terms["title"] == "New Title"  # replaced in place
    assert terms["generator"] == "LibreOffice/7"  # untouched
    assert terms["editing-duration"] == "PT10S"  # untouched
    assert terms["creation-date"] == "2001-02-03T04:05:06"  # untouched
    # An explicit `modified` wins over the refresh.
    assert terms["date"] == "2020-05-05T05:05:05Z"
    # The sheets survive the package-level surgery.
    assert _ods_sheet_names(out) == ["Sheet1", "Calc", "Grid"]
    # validate is wired for ODF (T1 / audit §11.4 #2 fix) — cross-check it.
    _validate_ok(out)


@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_odp_set_core_props_creates_meta_xml(tmp_path):
    """C2-ODF create path on odp (same route, presentation media type)."""
    src, out = tmp_path / "in.odp", tmp_path / "out.odp"
    _base_odp(src)  # no meta.xml part

    _apply(src, [{
        "op": "set_core_props",
        "title": "Deck Title",
        "creator": "Deck Author",
    }], out)

    terms = _odf_meta_terms(out)
    assert terms["title"] == "Deck Title"
    assert terms["creator"] == "Deck Author"
    # The refresh-stamped dc:date + creation-date are both recorded.
    assert terms["date"].startswith("20")
    assert terms["creation-date"].startswith("20")
    # The slide content survives the package-level surgery.
    assert "Old Shape Text" in _odf_part(out, "content.xml")
    # validate is wired for ODF (T1 / audit §11.4 #2 fix) — cross-check it.
    _validate_ok(out)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_set_core_props_refusals(tmp_path):
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)

    # (a) No-field op — ambiguous input, never a silent no-op.
    _apply_expect_reject(src, [{"op": "set_core_props"}], out, "OOX-E-090")

    # (b) Invalid W3CDTF operands refuse before any mutation.
    _apply_expect_reject(
        src,
        [{"op": "set_core_props", "title": "T", "created": "not-a-date"}],
        out,
        "OOX-E-090",
    )
    _apply_expect_reject(
        src,
        [{"op": "set_core_props", "modified": "2026-13-01T00:00:00Z"}],
        out,
        "OOX-E-090",
    )

    # (c) A package WITHOUT docProps/core.xml refuses — the route merges
    # into an existing core-properties part, it never fabricates one.
    stripped = tmp_path / "no-core.docx"
    core_rel = ("http://schemas.openxmlformats.org/package/2006/"
                "relationships/metadata/core-properties")
    with zipfile.ZipFile(src) as zin, zipfile.ZipFile(stripped, "w") as zout:
        for item in zin.infolist():
            if item.filename == "docProps/core.xml":
                continue
            data = zin.read(item.filename)
            if item.filename == "_rels/.rels":
                root = ET.fromstring(data)
                for rel in list(root):
                    if rel.get("Type") == core_rel:
                        root.remove(rel)
                data = ET.tostring(root, xml_declaration=True, encoding="UTF-8")
            zout.writestr(item, data)
    _apply_expect_reject(
        stripped, [{"op": "set_core_props", "title": "T"}], out, "OOX-E-090")

    # (d) ODF (odt/ods/odp): the route exists since C2-ODF, but the
    # operands with no ODF meta.xml equivalent — plus empty ops and
    # invalid W3CDTF — refuse ODF-E-022 (stdlib-only fixture, odfpy banned).
    odt = tmp_path / "in.odt"
    _base_odt(odt)
    for op, why in [
        ({"op": "set_core_props", "title": "T", "last_modified_by": "X"},
         "last-modified-by"),
        ({"op": "set_core_props", "title": "T", "category": "C"}, "category"),
        ({"op": "set_core_props", "title": "T", "revision": 3}, "revision"),
        ({"op": "set_core_props"}, "empty"),
        ({"op": "set_core_props", "title": "T", "created": "not-a-date"},
         "bad-date"),
        ({"op": "set_core_props", "modified": "2026-13-01T00:00:00Z"},
         "bad-modified"),
    ]:
        _apply_expect_reject(
            odt, [op], tmp_path / f"rej-{why}.odt", "ODF-E-022")


# ---------------------------------------------------------------------------
# Wave D1 (loadability sweep): every route in OP_ROUTES must have at least one
# load-asserted oracle — a test that runs the route through the stichos CLI,
# LOADS the output with the format's python lib (python-docx / openpyxl /
# python-pptx), and asserts the written VALUE.  "Byte-substring changed" is
# not acceptance.  The enforcement net is `ooxml_load_assertion_coverage` in
# crates/adapters-ooxml/tests/real_corpus_apply.rs; this section closes the
# routes that had sweep+guard acceptance but no python-lib oracle, plus the
# LEGACY_WIRES OOXML routes the D1 audit found oracle-less.
#
# ODF routes are EXCLUDED from the load-assertion requirement (W6 doctrine:
# odfpy is GPL-banned and no python ODF lib exists — the ODF oracles above
# are stdlib-only zipfile/ElementTree checks).
# ---------------------------------------------------------------------------


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_insert_picture_readback(tmp_path):
    """D1: `insert_picture` had sweep+guard acceptance only (B5 added it to
    OP_ROUTES).  The output must LOAD in python-pptx and the picture must
    carry the written bytes, geometry and alt text — read back through the
    library's own APIs, not a byte-substring check."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    png = base64.b64decode(_PNG_1X1)
    _apply(src, [{
        "op": "insert_picture", "slide_id": "0",
        "data": list(png), "mime_type": "image/png",
        "alt_text": "D1 oracle picture",
        "x_pt": 100, "y_pt": 50, "width_pt": 200, "height_pt": 100,
    }], out)
    prs = Presentation(out)  # D1: the output loads in python-pptx
    s0 = prs.slides[0]
    pics = [sh for sh in s0.shapes if sh.shape_type == MSO_SHAPE_TYPE.PICTURE]
    assert len(pics) == 1
    pic = pics[0]
    # geometry: pt -> EMU at 12700 per point.
    assert pic.left == pytest.approx(100 * 12700)
    assert pic.top == pytest.approx(50 * 12700)
    assert pic.width == pytest.approx(200 * 12700)
    assert pic.height == pytest.approx(100 * 12700)
    # the written image bytes round-trip through the package.
    assert pic.image.blob == png
    assert pic.image.content_type == "image/png"
    # alt text lands on cNvPr/@descr.
    assert pic._element.nvPicPr.cNvPr.get("descr") == "D1 oracle picture"
    # the original textbox survives.
    assert any(t == "Base Box" for _, t in _slide_texts(s0))


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_slide_notes_readback(tmp_path):
    """D1: `set_slide_notes` had sweep+guard acceptance only.  Read back
    through python-pptx's notes_slide API."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    _apply(src, [{"op": "set_slide_notes", "slide_id": "0",
                  "notes": "D1 speaker notes"}], out)
    prs = Presentation(out)  # D1: the output loads in python-pptx
    assert prs.slides[0].notes_slide.notes_text_frame.text == "D1 speaker notes"
    # The slide content is untouched.
    assert any(t == "Base Box" for _, t in _slide_texts(prs.slides[0]))


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_table_cell_text_readback(tmp_path):
    """D1: `set_table_cell_text` had sweep+guard acceptance only.  The cell
    text + bold flag are read back through python-pptx's table API."""
    src = tmp_path / "in.pptx"
    _base_pptx(src)
    b1 = tmp_path / "b1.pptx"
    _apply(src, [{"op": "pptx_add_table", "slide_id": "0", "rows": 2, "cols": 2,
                  "data": [["a", "b"], ["c", "d"]]}], b1)
    out = tmp_path / "out.pptx"
    _apply(b1, [{"op": "set_table_cell_text", "slide_id": "0",
                 "table_row": 1, "table_col": 0, "text": "D1 cell",
                 "bold": True, "italic": False}], out)
    prs = Presentation(out)  # D1: the output loads in python-pptx
    table = next(sh for sh in prs.slides[0].shapes if sh.has_table).table
    cell = table.cell(1, 0)
    assert cell.text == "D1 cell"
    run = cell.text_frame.paragraphs[0].runs[0]
    assert run.font.bold is True
    # Untouched cells keep their content.
    assert table.cell(0, 0).text == "a"
    assert table.cell(1, 1).text == "d"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_replace_text_readback(tmp_path):
    """D1: the legacy `replace_text` wire had sweep-only acceptance on the
    OOXML side (the pyoracle ODF tests exercise the stdlib-only ODF path).
    The positional `run:N` id scheme addresses the writer's own target
    resolution; the route sets the run's text to `new`.  (G5/D4: a non-empty
    `old` is now validated for equality — this probe pins the documented
    unconditional-set form, `old: ""`; the validation itself is covered by
    test_wave_g5.py.)"""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "replace_text", "elem": "run:0", "old": "",
                  "new": "Replaced Heading"}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    assert d.paragraphs[0].text == "Replaced Heading"
    assert d.paragraphs[1].text == "First paragraph"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_run_props_readback(tmp_path):
    """D1: the legacy `set_run_props` wire had sweep-only acceptance on the
    OOXML side.  bold/font/size are read back through python-docx's run API."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "set_run_props", "elem": "run:1",
                  "props": {"bold": True, "italic": False,
                            "font_name": "Arial", "font_size_pt": 14}}], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    run = d.paragraphs[1].runs[0]
    assert run.text == "First paragraph"
    assert run.bold is True
    # Route semantics pinned: `italic: false` means "don't set" — the writer
    # only emits `<w:i/>` for true and never an explicit `<w:i w:val="0"/>`,
    # so a run that was not italic reads back as None (audit minor: the
    # legacy route covers 4 run props; unsetting is out of its scope).
    assert run.italic is None
    assert run.font.name == "Arial"
    assert run.font.size == Pt(14)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_set_style_readback(tmp_path):
    """D1: the legacy `set_style` wire had sweep-only acceptance.  The custom
    style is read back through python-docx's styles API (by NAME — the
    library's canonical key; style_id lookup is deprecated)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "set_style", "style_id": "D1Style", "name": "D1 Style",
        "style_type": "paragraph", "based_on": "Normal",
        "bold": True, "italic": None, "font_name": "Calibri",
        "font_size_pt": 14,
    }], out)
    d = docx.Document(out)  # D1: the output loads in python-docx
    style = d.styles["D1 Style"]
    assert style.style_id == "D1Style"
    assert style.font.bold is True
    assert style.font.name == "Calibri"
    assert style.font.size == Pt(14)


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_pptx_set_shape_props_readback(tmp_path):
    """D1: the legacy `set_shape_props` wire had sweep-only acceptance on the
    OOXML side (the ODF odp path is stdlib-only).  Geometry + fill are read
    back through python-pptx's shape API."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    _base_pptx(src)
    tb = next(sh for sh in Presentation(src).slides[0].shapes
              if sh.name == "TextBox 1")
    shape_id = str(tb.shape_id)
    _apply(src, [{
        "op": "set_shape_props", "slide_id": "0", "shape_id": shape_id,
        "x_pt": 100, "y_pt": 50, "width_pt": 200, "height_pt": 100,
        "fill_color": "123456",
    }], out)
    prs = Presentation(out)  # D1: the output loads in python-pptx
    sh = next(s for s in prs.slides[0].shapes if s.name == "TextBox 1")
    assert sh.left == pytest.approx(100 * 12700)
    assert sh.top == pytest.approx(50 * 12700)
    assert sh.width == pytest.approx(200 * 12700)
    assert sh.height == pytest.approx(100 * 12700)
    assert sh.fill.type == MSO_FILL.SOLID
    assert sh.fill.fore_color.rgb == RGBColor(0x12, 0x34, 0x56)


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_delete_readback(tmp_path):
    """G8 (OD7, workplan 2026-12-27): the element-scoped `delete` op — the
    D1 blanket C10 refusal is RETIRED.  `delete` removes the located element
    (body paragraph `w:p`, table `w:tbl` incl. its rows/cells wholesale,
    run) from its parent part; DeletePart (package-level part removal) stays
    policy-denied — TrackDelete is the wire that still maps to it (GP-E-002,
    pinned below).  python-docx has no native delete either, so this route
    lands BEYOND parity.  This test is the load oracle for the `delete`
    wire in the `ooxml_load_assertion_coverage` net (the former explicit
    exclusion is retired with the policy change)."""
    src = tmp_path / "in.docx"
    _base_docx(src, with_table=True)

    # The inspect-emitted table id (the reader mints a content-anchored id
    # for every w:tbl; element_ids carries it with kind "table").
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(src), "--ids", "--json"],
        capture_output=True, text=True,
    )
    assert proc.returncode == 0, proc.stderr
    ids = json.loads(proc.stdout)["element_ids"]
    table_id = next(e["id"] for e in ids if e["kind"] == "table")

    # 1. Paragraph delete (positional id): the text paragraph goes, the
    #    heading and the table survive.
    out1 = tmp_path / "out1.docx"
    _apply(src, [{"op": "delete", "elem": "para:1"}], out1)
    d1 = docx.Document(out1)  # D1: the output loads in python-docx
    texts = [p.text for p in d1.paragraphs]
    assert "First paragraph" not in texts, texts
    assert any("Heading" in t for t in texts), texts
    assert len(d1.tables) == 1
    _validate_ok(out1)

    # 2. Table delete by inspect-emitted id: the table goes wholesale, the
    #    paragraphs survive.
    out2 = tmp_path / "out2.docx"
    _apply(src, [{"op": "delete", "elem": table_id}], out2)
    d2 = docx.Document(out2)
    assert len(d2.tables) == 0
    assert any("First paragraph" in p.text for p in d2.paragraphs)
    _validate_ok(out2)

    # 3. Last-block policy: deleting EVERY block-level element is ALLOWED —
    #    ECMA-376 CT_Body permits an empty block sequence and python-docx
    #    reads a zero-paragraph body (documented G8 decision; the corpus
    #    carries no contrary doctrine).  The body keeps its sectPr.
    out3 = tmp_path / "out3.docx"
    _apply(src, [
        {"op": "delete", "elem": "para:0"},
        {"op": "delete", "elem": "para:1"},
        {"op": "delete", "elem": table_id},
    ], out3)
    d3 = docx.Document(out3)
    assert len(d3.paragraphs) == 0, [p.text for p in d3.paragraphs]
    assert len(d3.tables) == 0
    _validate_ok(out3)

    # 4. Refusals — genuinely undele-able targets exit 1 with named codes:
    #    an unknown id (OOX-E-081) and a structural target (w:sectPr is not
    #    addressable by any id scheme → the same honest OOX-E-081).
    out = tmp_path / "out4.docx"
    _apply_expect_reject(src, [{"op": "delete", "elem": "id-zznotfound"}],
                         out, "OOX-E-081")
    _apply_expect_reject(src, [{"op": "delete", "elem": "sectPr"}],
                         out, "OOX-E-081")

    # 5. DeletePart stays denied: TrackDelete (revision-family wire) still
    #    maps to DeletePart → the default policy refuses it (GP-E-002).
    _apply_expect_reject(
        src,
        [{"op": "track_delete", "elem": "para:0", "author": "G8",
          "timestamp": "2026-12-29T00:00:00Z"}],
        out, "GP-E-002")
