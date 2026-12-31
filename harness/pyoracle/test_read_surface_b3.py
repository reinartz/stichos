# SPDX-License-Identifier: MIT OR Apache-2.0
"""B3 read-surface oracle: build xlsx fixtures with openpyxl (the read-side
ground truth for the OOXML spreadsheet surface), run ``stichos inspect
--detail full``, and cross-check the `surface.xlsx` block against what
openpyxl itself reads back.

Covers the B3 acceptance rows (audit §4/§5):
- R5  sheet `state` (visible default reported explicitly / hidden);
- R6  sheet `tabColor` (raw rgb value);
- R11 rich-text runs on BOTH encodings — inline `<is><r>` (openpyxl's native
     write form, cross-checked against `load_workbook(rich_text=True)`) and
     SST `<si><r>` (openpyxl never writes this form, so the fixture is
     hand-built and the ground truth is the fixture XML parsed with
     ElementTree);
- R12 resolved cell styles — font/fill/border/alignment + number_format,
     including the built-in numFmtId fallback (openpyxl writes "0.00%" as
     built-in id 10 with no custom <numFmt>);
- R24 cell comments — surface.xlsx `comments[]` + the `--annots` annotation
     count, cross-checked against openpyxl's comment read-back.

Plus the additive-only guards: the default summary path emits no `surface`
key, and the pagination unit is the sheet row (`--max-elements`/`--offset`
vs openpyxl's row count).

stdlib-only plus openpyxl (odfpy banned GPLv2; no new deps).
"""

import json
import os
import pathlib
import subprocess
import xml.etree.ElementTree as ET
import zipfile

import pytest

try:
    import openpyxl
    from openpyxl.cell.rich_text import CellRichText, TextBlock
    from openpyxl.cell.text import InlineFont
    from openpyxl.comments import Comment
    from openpyxl.styles import Alignment, Font, PatternFill
except ImportError:  # pragma: no cover
    openpyxl = None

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


def requires(fn):
    """Stack the two skip conditions (openpyxl missing / stichos not built)."""
    fn = pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")(fn)
    fn = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)
    return fn


def _inspect(path, extra_args=()):
    cmd = [str(STICHOS), "inspect", str(path), "--json", "--detail", "full", *extra_args]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


def _rgb6(value):
    """stichos normalizes colors to the 6-digit RGB convention (last 6 chars
    of an 8-digit ARGB); openpyxl ground truth carries 8-digit ARGB."""
    return value[-6:] if len(value) >= 6 else value


# ---------------------------------------------------------------------------
# R24 — cell comments
# ---------------------------------------------------------------------------


@requires
def test_cell_comments_read_back(tmp_path):
    path = tmp_path / "comments.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "hello"
    ws["A1"].comment = Comment("note one", "Guard")
    ws["B2"].comment = Comment("note two", "Bot")
    wb.save(path)

    result = _inspect(path, ["--annots"])
    sheets = result["surface"]["xlsx"]["sheets"]
    data = next(s for s in sheets if s["name"] == "Data")
    comments = {c["cell_ref"]: c for c in data.get("comments", [])}
    assert set(comments) == {"A1", "B2"}

    # Ground truth: openpyxl's own comment read-back.
    wb2 = openpyxl.load_workbook(path)
    for ref in ("A1", "B2"):
        oracle = wb2["Data"][ref].comment
        assert comments[ref]["author"] == oracle.author, ref
        assert comments[ref]["text"] == oracle.text, ref

    # --annots: the comment: tree nodes count.
    assert result["annotations"]["comments"] == 2


@requires
def test_sheet_without_comments_omits_key(tmp_path):
    path = tmp_path / "plain.xlsx"
    wb = openpyxl.Workbook()
    wb.active["A1"] = "x"
    wb.save(path)

    result = _inspect(path)
    for sheet in result["surface"]["xlsx"]["sheets"]:
        assert "comments" not in sheet, sheet["name"]


# ---------------------------------------------------------------------------
# R5 / R6 — sheet state + tabColor
# ---------------------------------------------------------------------------


@requires
def test_sheet_state_and_tab_color(tmp_path):
    path = tmp_path / "states.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws.sheet_properties.tabColor = "FFE2483A"
    hidden = wb.create_sheet("Hidden")
    hidden.sheet_state = "hidden"
    wb.save(path)

    result = _inspect(path)
    sheets = {s["name"]: s for s in result["surface"]["xlsx"]["sheets"]}

    # Ground truth: openpyxl's own state read-back.
    wb2 = openpyxl.load_workbook(path)
    assert sheets["Data"]["state"] == wb2["Data"].sheet_state
    assert sheets["Hidden"]["state"] == wb2["Hidden"].sheet_state
    assert sheets["Hidden"]["state"] == "hidden"
    assert sheets["Data"]["tab_color"] == "FFE2483A"
    assert "tab_color" not in sheets["Hidden"]


# ---------------------------------------------------------------------------
# R11 — rich-text runs, inline encoding (openpyxl native)
# ---------------------------------------------------------------------------


@requires
def test_rich_text_inline_runs(tmp_path):
    path = tmp_path / "rich.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws["A1"] = CellRichText(
        [
            TextBlock(InlineFont(b=True, color="FF0000"), "bold"),
            TextBlock(InlineFont(), " plain"),
        ]
    )
    wb.save(path)

    result = _inspect(path)
    cells = result["surface"]["xlsx"]["sheets"][0]["rows"][0]["cells"]
    a1 = cells[0]
    assert a1["ref"] == "A1"
    assert a1["value"] == "bold plain"
    rich = a1["rich"]
    assert len(rich) == 2

    # Ground truth: openpyxl rich_text read-back.
    wb2 = openpyxl.load_workbook(path, rich_text=True)
    oracle = wb2.active["A1"].value
    assert isinstance(oracle, CellRichText)
    assert rich[0]["text"] == "bold"
    assert rich[0]["bold"] is True
    assert rich[0]["color"] == "FF0000"
    assert rich[1]["text"] == " plain"
    assert "bold" not in rich[1]  # unset props are omitted
    # The concatenation matches the oracle's plain-text projection.
    assert a1["value"] == str(oracle)


# ---------------------------------------------------------------------------
# R11 — rich-text runs, SST encoding (hand-built: openpyxl writes rich
# text inline, never into sharedStrings — the ground truth here is the
# fixture XML itself, parsed with ElementTree)
# ---------------------------------------------------------------------------


def _build_sst_fixture(path):
    """Minimal xlsx whose A1 is `t="s"` → a RICH `<si>` (two runs)."""
    ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
    rns = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
    prns = "http://schemas.openxmlformats.org/package/2006/relationships"
    ct_ns = "http://schemas.openxmlformats.org/package/2006/content-types"

    content_types = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<Types xmlns="{ct_ns}">'
        f'<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        f'<Default Extension="xml" ContentType="application/xml"/>'
        f'<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>'
        f'<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>'
        f'<Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/>'
        f"</Types>"
    )
    root_rels = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<Relationships xmlns="{prns}">'
        f'<Relationship Id="rId1" Type="{rns}/officeDocument" Target="xl/workbook.xml"/>'
        f"</Relationships>"
    )
    workbook = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<workbook xmlns="{ns}" xmlns:r="{rns}">'
        f'<sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>'
    )
    workbook_rels = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<Relationships xmlns="{prns}">'
        f'<Relationship Id="rId1" Type="{rns}/worksheet" Target="worksheets/sheet1.xml"/>'
        f'<Relationship Id="rId2" Type="{rns}/sharedStrings" Target="sharedStrings.xml"/>'
        f"</Relationships>"
    )
    sheet1 = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<worksheet xmlns="{ns}"><sheetData>'
        f'<row r="1"><c r="A1" t="s"><v>0</v></c></row>'
        f"</sheetData></worksheet>"
    )
    shared_strings = (
        f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<sst xmlns="{ns}" count="1" uniqueCount="1">'
        f"<si>"
        f'<r><rPr><b/><color rgb="FFFF0000"/></rPr><t>Bold</t></r>'
        f'<r><t> plain</t></r>'
        f"</si>"
        f"</sst>"
    )

    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", content_types)
        z.writestr("_rels/.rels", root_rels)
        z.writestr("xl/workbook.xml", workbook)
        z.writestr("xl/_rels/workbook.xml.rels", workbook_rels)
        z.writestr("xl/worksheets/sheet1.xml", sheet1)
        z.writestr("xl/sharedStrings.xml", shared_strings)


@requires
def test_rich_text_sst_runs(tmp_path):
    path = tmp_path / "sst.xlsx"
    _build_sst_fixture(path)

    result = _inspect(path)
    a1 = result["surface"]["xlsx"]["sheets"][0]["rows"][0]["cells"][0]
    assert a1["value"] == "Bold plain"
    rich = a1["rich"]
    assert len(rich) == 2
    assert rich[0]["text"] == "Bold"
    assert rich[0]["bold"] is True
    assert rich[0]["color"] == "FF0000"
    assert rich[1]["text"] == " plain"

    # Ground truth: the fixture XML itself (ElementTree).
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("xl/sharedStrings.xml"))
    ns = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}
    si = root.find("m:si", ns)
    runs = si.findall("m:r", ns)
    assert len(runs) == len(rich)
    for xml_run, surf_run in zip(runs, rich):
        rpr = xml_run.find("m:rPr", ns)
        bold = rpr is not None and rpr.find("m:b", ns) is not None
        color_el = rpr.find("m:color", ns) if rpr is not None else None
        color = color_el.get("rgb") if color_el is not None else None
        text = "".join(t.text or "" for t in xml_run.findall("m:t", ns))
        assert surf_run["text"] == text
        assert surf_run.get("bold", False) == bold
        if color is None:
            assert "color" not in surf_run
        else:
            assert surf_run["color"] == _rgb6(color)


# ---------------------------------------------------------------------------
# R12 — resolved cell styles + number formats (built-in fallback)
# ---------------------------------------------------------------------------


@requires
def test_cell_styles_and_number_format(tmp_path):
    path = tmp_path / "styles.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws["A1"] = 0.5
    # Built-in numFmtId 10 — openpyxl writes NO custom <numFmt> for this.
    ws["A1"].number_format = "0.00%"
    ws["B2"] = "styled"
    ws["B2"].font = Font(bold=True, size=14, name="Arial", color="FF0000")
    ws["B2"].fill = PatternFill("solid", fgColor="FFFFFF00")
    ws["B2"].alignment = Alignment(horizontal="center", wrap_text=True)
    ws["B2"].border = openpyxl.styles.Border(
        bottom=openpyxl.styles.Side(style="thin", color="FF0000")
    )
    wb.save(path)

    result = _inspect(path)
    rows = result["surface"]["xlsx"]["sheets"][0]["rows"]
    a1 = rows[0]["cells"][0]
    b2 = next(c for r in rows for c in r["cells"] if c["ref"] == "B2")

    # Ground truth: openpyxl's own style read-back.
    wb2 = openpyxl.load_workbook(path)
    oracle_a1 = wb2.active["A1"]
    oracle_b2 = wb2.active["B2"]

    assert a1["number_format"] == oracle_a1.number_format == "0.00%"

    of = oracle_b2.font
    sf = b2["style"]["font"]
    assert sf["bold"] == of.bold is True
    assert sf["size_pt"] == of.size
    assert sf["name"] == of.name == "Arial"
    assert sf["color"] == _rgb6(of.color.rgb) == "FF0000"

    assert b2["style"]["fill"]["pattern_type"] == "solid"
    assert b2["style"]["fill"]["fg_color"] == _rgb6(
        oracle_b2.fill.start_color.rgb
    ) == "FFFF00"

    assert b2["style"]["alignment"]["horizontal"] == "center"
    assert b2["style"]["alignment"]["wrap_text"] is True

    assert b2["style"]["border"]["bottom"]["style"] == "thin"
    assert b2["style"]["border"]["bottom"]["color"] == "FF0000"
    # Empty border lines (Excel/openpyxl always write them) are filtered.
    assert "left" not in b2["style"]["border"]


# ---------------------------------------------------------------------------
# Additive-only guards: summary shape + pagination unit
# ---------------------------------------------------------------------------


@requires
def test_summary_emits_no_surface(tmp_path):
    path = tmp_path / "plain.xlsx"
    wb = openpyxl.Workbook()
    wb.active["A1"] = "x"
    wb.save(path)

    proc = subprocess.run(
        [str(STICHOS), "inspect", str(path), "--json"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert "surface" not in result, "summary path must stay byte-stable"


@requires
def test_pagination_unit_is_sheet_row(tmp_path):
    path = tmp_path / "many.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for i in range(1, 31):
        ws.cell(row=i, column=1, value=f"r{i}")
    wb.save(path)

    # Default cap 200 > 30 rows: complete window.
    result = _inspect(path)
    pag = result["surface"]["xlsx"]["pagination"]
    assert pag["elements_total"] == 30
    assert pag["elements_emitted"] == 30
    assert pag["truncated"] is False

    # Cap 10: truncated, honest row window.
    result = _inspect(path, ["--max-elements", "10"])
    pag = result["surface"]["xlsx"]["pagination"]
    sheet = result["surface"]["xlsx"]["sheets"][0]
    assert pag["elements_total"] == 30
    assert pag["elements_emitted"] == 10
    assert pag["truncated"] is True
    assert sheet["rows_total"] == 30
    assert sheet["rows_emitted"] == 10
    assert sheet["rows_offset"] == 0
    assert len(sheet["rows"]) == 10

    # Offset 25: the last 5 rows; window_end 35 >= 30 → not truncated.
    result = _inspect(path, ["--offset", "25", "--max-elements", "20"])
    pag = result["surface"]["xlsx"]["pagination"]
    sheet = result["surface"]["xlsx"]["sheets"][0]
    assert pag["elements_emitted"] == 5
    assert pag["truncated"] is False
    assert sheet["rows_offset"] == 25
    assert sheet["rows_emitted"] == 5
    first = sheet["rows"][0]["cells"][0]
    assert first["ref"] == "A26"
    assert first["value"] == "r26"