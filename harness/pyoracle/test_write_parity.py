# SPDX-License-Identifier: MIT OR Apache-2.0
"""W3 DOCX + W4 XLSX + W5 PPTX + W6 ODF write-parity oracle: apply stichos
ops, then read the result back with python-docx / openpyxl / python-pptx (and
direct XML or zipfile where the library has no API — e.g. the workbookProtection
password attribute, or the slide-delete notes/media cascade).  The W6 ODF
section is stdlib-only (zipfile + ElementTree + hashlib) — odfpy is banned
(GPLv2)."""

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
    from docx.oxml.ns import qn
except ImportError:  # pragma: no cover
    docx = None

try:
    import openpyxl
    from openpyxl.comments import Comment
except ImportError:  # pragma: no cover
    openpyxl = None

try:
    import pptx
    from pptx import Presentation
    from pptx.dml.color import RGBColor
    from pptx.enum.dml import MSO_FILL
    from pptx.enum.shapes import MSO_SHAPE_TYPE
    from pptx.enum.text import MSO_ANCHOR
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
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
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
        {"op": "docx_split_cell", "table": "table:0", "row": 0, "col": 0},
    ], out)
    d = docx.Document(out)
    t = d.tables[0]
    assert len(t.rows) == 3
    assert len(t.columns) == 3
    assert t.cell(0, 0).text == "Changed"
    assert t.cell(2, 0).text == "new1"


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


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_xlsx_workbook_protection_password_raw_xml(tmp_path):
    # openpyxl's reader REJECTS the password attribute (its WorkbookProtection
    # model has no such field), so the password route is asserted on raw XML.
    src, out = tmp_path / "in.xlsx", tmp_path / "out.xlsx"
    _base_xlsx(src)
    _apply(src, [{"op": "set_workbook_protection", "password": "secret",
                  "protect_structure": True}], out)
    with zipfile.ZipFile(out) as z:
        wbxml = z.read("xl/workbook.xml").decode()
    assert 'password="secret"' in wbxml
    assert 'lockStructure="1"' in wbxml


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
_NS_DRAW = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
_NS_PRES = "urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"
_NS_SVG = "urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"
_NS_MANIFEST = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"

_MIME_ODT = "application/vnd.oasis.opendocument.text"
_MIME_ODS = "application/vnd.oasis.opendocument.spreadsheet"
_MIME_ODP = "application/vnd.oasis.opendocument.presentation"


def _odf_package(path, mime, parts):
    """Minimal ODF package: mimetype stored first, then the given parts."""
    with zipfile.ZipFile(path, "w") as z:
        zi = zipfile.ZipInfo("mimetype")
        zi.compress_type = zipfile.ZIP_STORED
        z.writestr(zi, mime)
        for name, data in parts:
            z.writestr(name, data)
        z.writestr(
            "META-INF/manifest.xml",
            f'<manifest:manifest xmlns:manifest="{_NS_MANIFEST}">'
            f'<manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/>'
            f'<manifest:default manifest:full-path="" manifest:media-type="text/xml"/>'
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


def _apply_expect_reject(src, ops, out, code):
    """The honest-rejection half: accepted=false, the code is reported, and
    no output file is written (INV-2 — never a silent success)."""
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True, text=True,
    )
    assert proc.returncode == 0, proc.stderr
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
