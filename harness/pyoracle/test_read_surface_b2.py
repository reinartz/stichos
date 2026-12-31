# SPDX-License-Identifier: MIT OR Apache-2.0
"""B2 read-surface oracle: build a pptx fixture with python-pptx (the read-side
ground truth for the OOXML presentation surface), run ``stichos inspect
--detail full``, and cross-check the `surface.pptx` block against what
python-pptx itself reads back.

Covers the B2 acceptance rows (audit §4/§5, skill scenario S1):
- run-level fonts (name/size/bold/italic) and colors — srgbClr emitted as
  6-digit RGB (B1/B3 convention), and `<a:schemeClr val="accent1"/>` resolved
  to the theme accent hex read from THIS package's theme1.xml (the fixture
  retints accent1 to a known value so resolution is deterministic and provably
  package-derived, never a coincidence with the stock template);
- paragraph structure (run-concatenated text, alignment, level);
- placeholder idx + the slide→layout link (python-pptx `placeholder_format.idx`
  / `SlideLayout.name`);
- table grid: col widths (EMU/12700 → pt), per-cell text (multi-paragraph
  cells newline-joined, matching python-pptx `cell.text`), tableStyleId GUID,
  firstRow/bandRow flags;
- speaker notes text + core properties (title/author/created);
- slide size VALUES in pt; theme accent colors + fonts (ground truth: theme1.xml
  parsed with ElementTree — python-pptx has no theme read-back API);
- the additive-only guard: the default summary path emits no `surface` key.

Known surface behavior pinned here: a TYPELESS `<p:ph idx="1"/>` (python-pptx
clones layout placeholders without a `type` attribute) surfaces as kind
`shape` + `placeholder_idx` — the inherited type is NOT resolved (deferred:
`Layout.placeholders` is never populated by the reader and `Placeholder`
carries no idx; resolving it needs IR churn, see the B2 session report).

stdlib-only plus python-pptx (no new deps).
"""

import json
import os
import pathlib
import re
import subprocess
import xml.etree.ElementTree as ET
import zipfile
from datetime import datetime, timezone

import pytest

try:
    from pptx import Presentation
    from pptx.dml.color import RGBColor
    from pptx.enum.dml import MSO_COLOR_TYPE, MSO_THEME_COLOR
    from pptx.enum.shapes import MSO_SHAPE_TYPE
    from pptx.enum.text import PP_ALIGN
    from pptx.oxml.ns import qn
    from pptx.util import Emu, Pt
except ImportError:  # pragma: no cover
    Presentation = None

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
    """Stack the two skip conditions (python-pptx missing / stichos not built)."""
    fn = pytest.mark.skipif(Presentation is None, reason="python-pptx not installed")(fn)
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


# ---------------------------------------------------------------------------
# Fixture
# ---------------------------------------------------------------------------

ACCENT1_HEX = "123456"  # distinctive: not the stock template's 4F81BD

SLIDE_W_EMU = 9144000  # → 720 pt
SLIDE_H_EMU = 6858000  # → 540 pt
COL_WIDTHS_EMU = [914400, 1828800, 1828800]  # → [72, 144, 144] pt
STYLE_ID = "{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}"
NOTES_TEXT = "Oracle notes text"
CORE_TITLE = "Oracle Deck"
CORE_AUTHOR = "oracle-author"
CORE_CREATED = datetime(2026, 5, 1, 12, 0, 0, tzinfo=timezone.utc)


def _build_deck(path):
    """A python-pptx deck exercising the full B2 surface, then retinted:
    theme1.xml accent1 → ACCENT1_HEX so scheme-color resolution is
    deterministic and provably read from this package's theme.

    Slide 1 ("Title and Content" layout): title placeholder, body placeholder
    (typeless `<p:ph idx="1"/>` clone → surface kind `shape` + idx 1), a 2×3
    table (explicit Emu column widths, multi-paragraph cell, firstRow/bandRow),
    and a text box with styled runs (bold+srgbClr, italic+size+font,
    schemeClr accent1) plus a centered level-1 paragraph. Speaker notes and
    core properties (title/author/created).
    """
    prs = Presentation()
    prs.slide_width = Emu(SLIDE_W_EMU)
    prs.slide_height = Emu(SLIDE_H_EMU)

    slide = prs.slides.add_slide(prs.slide_layouts[1])  # Title and Content
    slide.shapes.title.text = "Oracle Title"
    slide.placeholders[1].text = "Body text"

    tb = slide.shapes.add_textbox(Emu(0), Emu(0), Emu(3000000), Emu(1000000))
    p1 = tb.text_frame.paragraphs[0]
    r1 = p1.add_run()
    r1.text = "BoldRed"
    r1.font.bold = True
    r1.font.color.rgb = RGBColor(0xE2, 0x48, 0x3A)
    r2 = p1.add_run()
    r2.text = " Italic"
    r2.font.italic = True
    r2.font.size = Pt(20)
    r2.font.name = "Courier New"
    r3 = p1.add_run()
    r3.text = " Scheme"
    r3.font.color.theme_color = MSO_THEME_COLOR.ACCENT_1
    p2 = tb.text_frame.add_paragraph()
    p2.alignment = PP_ALIGN.CENTER
    p2.level = 1
    p2.add_run().text = "levelled"

    gf = slide.shapes.add_table(2, 3, Emu(0), Emu(2000000), Emu(4572000), Emu(914400))
    tbl = gf.table
    for col, w in zip(tbl.columns, COL_WIDTHS_EMU):
        col.width = Emu(w)
    tbl.cell(0, 0).text = "R0C0"
    tbl.cell(1, 1).text = "x\ny"  # multi-paragraph cell → "x\ny" read-back
    tbl.first_row = True
    tbl.horz_banding = True

    slide.notes_slide.notes_text_frame.text = NOTES_TEXT
    cp = prs.core_properties
    cp.title = CORE_TITLE
    cp.author = CORE_AUTHOR
    cp.created = CORE_CREATED

    prs.save(path)
    _retint_theme(path)


def _retint_theme(path):
    """Rewrite theme1.xml accent1 → ACCENT1_HEX (zip in place)."""
    with zipfile.ZipFile(path) as z:
        entries = {name: z.read(name) for name in z.namelist()}
    theme = entries["ppt/theme/theme1.xml"].decode("utf-8")
    theme, n = re.subn(
        r'(<a:accent1>\s*<a:srgbClr val=")[0-9A-Fa-f]{6}(")',
        rf"\g<1>{ACCENT1_HEX}\g<2>",
        theme,
        count=1,
    )
    assert n == 1, "theme1.xml accent1 not found — template changed?"
    entries["ppt/theme/theme1.xml"] = theme.encode("utf-8")
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)


def _theme_accents(path):
    """Ground truth: accent1..accent6 srgbClr values from theme1.xml."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("ppt/theme/theme1.xml"))
    a = "http://schemas.openxmlformats.org/drawingml/2006/main"
    scheme = root.find(f".//{{{a}}}clrScheme")
    accents = []
    for i in range(1, 7):
        el = scheme.find(f"{{{a}}}accent{i}/{{{a}}}srgbClr")
        accents.append(el.get("val"))
    return accents


def _theme_latin_fonts(path):
    """Ground truth: major/minor latin typefaces from theme1.xml."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("ppt/theme/theme1.xml"))
    a = "http://schemas.openxmlformats.org/drawingml/2006/main"
    out = {}
    for type_name, tag in (("major", "majorFont"), ("minor", "minorFont")):
        latin = root.find(f".//{{{a}}}themeElements//{{{a}}}{tag}/{{{a}}}latin")
        out[type_name] = latin.get("typeface")
    return out


# ---------------------------------------------------------------------------
# Run properties + colors (srgb + scheme resolution)
# ---------------------------------------------------------------------------


@requires
def test_run_props_and_color_resolution(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    pptx = result["surface"]["pptx"]
    slide = pptx["slides"][0]
    text_shape = next(s for s in slide["shapes"] if s["kind"] == "text")
    paras = text_shape["paragraphs"]
    runs = paras[0]["runs"]
    assert len(runs) == 3

    # Ground truth: python-pptx read-back.
    prs2 = Presentation(path)
    oracle_tb = next(
        sh for sh in prs2.slides[0].shapes if sh.shape_type == MSO_SHAPE_TYPE.TEXT_BOX
    )
    oracle_runs = oracle_tb.text_frame.paragraphs[0].runs
    assert len(oracle_runs) == 3

    # Run 1: bold + srgbClr → 6-digit RGB, no `#` (B1/B3 convention).
    assert runs[0]["text"] == oracle_runs[0].text == "BoldRed"
    assert runs[0]["bold"] is True
    assert oracle_runs[0].font.bold is True
    assert runs[0]["color"] == str(oracle_runs[0].font.color.rgb) == "E2483A"
    # Emit-what-is-set: unset props are omitted.
    assert "italic" not in runs[0]
    assert "size_pt" not in runs[0]
    assert "font" not in runs[0]

    # Run 2: italic + size (sz=2000 → 20.0 pt) + latin typeface.
    assert runs[1]["text"] == oracle_runs[1].text == " Italic"
    assert runs[1]["italic"] is True
    assert runs[1]["size_pt"] == oracle_runs[1].font.size.pt == 20.0
    assert runs[1]["font"] == oracle_runs[1].font.name == "Courier New"

    # Run 3: schemeClr accent1 → the theme accent hex FROM THIS PACKAGE.
    assert runs[2]["text"] == oracle_runs[2].text == " Scheme"
    ocolor = oracle_runs[2].font.color
    assert ocolor.type == MSO_COLOR_TYPE.SCHEME
    assert ocolor.theme_color == MSO_THEME_COLOR.ACCENT_1
    assert runs[2]["color"] == ACCENT1_HEX
    assert runs[2]["color"] == _theme_accents(path)[0]


# ---------------------------------------------------------------------------
# Paragraph structure (text concatenation / alignment / level)
# ---------------------------------------------------------------------------


@requires
def test_paragraph_structure(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    slide = result["surface"]["pptx"]["slides"][0]
    text_shape = next(s for s in slide["shapes"] if s["kind"] == "text")
    paras = text_shape["paragraphs"]
    assert len(paras) == 2

    # Paragraph text = run concatenation.
    assert paras[0]["text"] == "BoldRed Italic Scheme"
    assert paras[0]["text"] == "".join(r["text"] for r in paras[0]["runs"])

    # p2: alignment CENTER ↔ "center"; level 1.
    assert paras[1]["text"] == "levelled"
    assert paras[1]["alignment"] == "center"
    assert paras[1]["level"] == 1

    # Ground truth: python-pptx read-back of the same paragraph.
    prs2 = Presentation(path)
    oracle_tb = next(
        sh for sh in prs2.slides[0].shapes if sh.shape_type == MSO_SHAPE_TYPE.TEXT_BOX
    )
    op2 = oracle_tb.text_frame.paragraphs[1]
    assert op2.alignment == PP_ALIGN.CENTER
    assert op2.level == 1


# ---------------------------------------------------------------------------
# Placeholder idx + slide→layout link
# ---------------------------------------------------------------------------


@requires
def test_placeholder_idx_and_layout_link(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    pptx = result["surface"]["pptx"]
    slide = pptx["slides"][0]

    # Body placeholder: python-pptx clones it as a TYPELESS `<p:ph idx="1"/>`;
    # the surface reports kind `shape` + placeholder_idx (inherited type not
    # resolved — deferred, see module docstring).
    body = next(s for s in slide["shapes"] if s.get("placeholder_idx") == 1)
    assert body["kind"] == "shape"
    assert body["name"] == "Content Placeholder 2"
    assert body["paragraphs"][0]["text"] == "Body text"

    prs2 = Presentation(path)
    oracle_body = next(
        sh for sh in prs2.slides[0].placeholders if sh.placeholder_format.idx == 1
    )
    assert oracle_body.name == "Content Placeholder 2"
    assert oracle_body.text_frame.text == "Body text"

    # Title placeholder keeps its explicit type (kind `placeholder:title`).
    title = next(
        s for s in slide["shapes"] if s["kind"] == "placeholder:title"
    )
    assert title["paragraphs"][0]["text"] == "Oracle Title"

    # Slide→layout link: part_uri + name (python-pptx `SlideLayout.name`).
    layout = slide["layout"]
    assert layout["part_uri"] == "ppt/slideLayouts/slideLayout2.xml"
    assert layout["name"] == "Title and Content"
    assert layout["name"] == prs2.slides[0].slide_layout.name


# ---------------------------------------------------------------------------
# Table grid: col widths / cell text / style id / flags
# ---------------------------------------------------------------------------


@requires
def test_table_grid(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    slide = result["surface"]["pptx"]["slides"][0]
    table_shape = next(s for s in slide["shapes"] if s["kind"] == "table")
    table = table_shape["table"]

    # Ground truth: python-pptx read-back (col widths EMU → pt via /12700).
    prs2 = Presentation(path)
    oracle_tbl = next(
        sh for sh in prs2.slides[0].shapes if sh.has_table
    ).table

    expected_widths = [w / 12700.0 for w in (c.width for c in oracle_tbl.columns)]
    assert expected_widths == [72.0, 144.0, 144.0]
    assert table["col_widths_pt"] == pytest.approx(expected_widths)

    # Cell text grid (multi-paragraph cell newline-joined, python-pptx
    # `cell.text` semantics).
    rows = table["rows"]
    assert len(rows) == 2
    for r in range(2):
        for c in range(3):
            assert rows[r][c] == oracle_tbl.cell(r, c).text, (r, c)
    assert rows[1][1] == "x\ny"

    # Style id + flags (ground truth: the raw tblPr XML / python-pptx props).
    assert table["style_id"] == STYLE_ID
    assert (
        table["style_id"]
        == oracle_tbl._tbl.tblPr.find(qn("a:tableStyleId")).text
    )
    assert table["first_row"] is True
    assert oracle_tbl.first_row is True
    assert table["band_row"] is True
    assert oracle_tbl.horz_banding is True


# ---------------------------------------------------------------------------
# Notes + core properties
# ---------------------------------------------------------------------------


@requires
def test_notes_and_core_properties(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    pptx = result["surface"]["pptx"]
    slide = pptx["slides"][0]

    assert slide["notes"] == NOTES_TEXT

    cp = pptx["core_properties"]
    assert cp["title"] == CORE_TITLE
    assert cp["creator"] == CORE_AUTHOR

    # Ground truth: python-pptx read-back (created round-trips as the naive
    # UTC wall time; stichos emits the ISO-8601 `Z` form).
    prs2 = Presentation(path)
    ocp = prs2.core_properties
    assert ocp.title == CORE_TITLE
    assert ocp.author == CORE_AUTHOR
    assert cp["created"] == ocp.created.isoformat() + "Z"
    assert cp["created"] == "2026-05-01T12:00:00Z"


# ---------------------------------------------------------------------------
# Slide size (pt) + theme accents/fonts
# ---------------------------------------------------------------------------


@requires
def test_slide_size_and_theme(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    pptx = result["surface"]["pptx"]

    # Slide size VALUES in pt (EMU/12700).
    assert pptx["slide_size"]["width_pt"] == SLIDE_W_EMU / 12700.0 == 720.0
    assert pptx["slide_size"]["height_pt"] == SLIDE_H_EMU / 12700.0 == 540.0

    prs2 = Presentation(path)
    assert pptx["slide_size"]["width_pt"] == prs2.slide_width / 12700.0
    assert pptx["slide_size"]["height_pt"] == prs2.slide_height / 12700.0

    # Theme accent colors (ground truth: theme1.xml — accent1 is the retint).
    accents = pptx["theme"]["accent_colors"]
    assert accents == _theme_accents(path)
    assert accents[0] == ACCENT1_HEX
    assert all(not c.startswith("#") for c in accents)

    # Theme fonts: major/minor latin typefaces (ground truth: theme1.xml).
    oracle_fonts = _theme_latin_fonts(path)
    fonts = {(f["type_name"], f["panel"]): f["typeface"] for f in pptx["theme"]["fonts"]}
    assert fonts[("major", "latin")] == oracle_fonts["major"]
    assert fonts[("minor", "latin")] == oracle_fonts["minor"]


# ---------------------------------------------------------------------------
# Additive-only guard: summary shape stays byte-stable
# ---------------------------------------------------------------------------


@requires
def test_summary_emits_no_surface(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    proc = subprocess.run(
        [str(STICHOS), "inspect", str(path), "--json"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert "surface" not in result, "summary path must stay byte-stable"