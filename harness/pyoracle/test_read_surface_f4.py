# SPDX-License-Identifier: MIT OR Apache-2.0
"""Wave F4 pptx read-remainder oracle (audit §14.5 + P5), cross-checked
against python-pptx 1.0.2 (the read-side ground truth):

- shape/picture ROTATION: ``shapes[].rotation`` is degrees — the raw
  ``<a:xfrm @rot>`` ÷ 60 000 (the writer's ``CDEG_PER_DEG`` convention).
  Ground truth ``shape.rotation`` (python-pptx writes/reads the same
  60 000ths encoding — exact parity).  A shape with NO ``@rot`` honestly
  carries NO ``rotation`` key: python-pptx reports its implicit 0.0
  LIBRARY default, which the surface never fabricates (the
  ``Chart::legend_pos`` precedent).
- picture CROP: ``shapes[].crop_left/crop_right/crop_top/crop_bottom`` are
  fractions — the raw ``<a:srcRect>`` ÷ 100 000 (mirrors the W5
  ``PptxSetPictureCrop`` write representation).  Ground truth
  ``picture.crop_*`` (exact parity on the sides the package sets); absent
  sides honestly carry NO key (python-pptx reports 0.0 — a library default).
- BULLET fields: ``paragraphs[].bullet_char`` (the ``<a:buChar @char>``
  verbatim), ``bullet_autonum_type`` (the raw ``<a:buAutoNum @type>``),
  ``bullet_none`` (``true`` ONLY for ``<a:buNone/>`` — an explicit "no
  bullet", distinct from the key's absence), ``bullet_size_pct``
  (``<a:buSzPct @val>`` ÷ 1 000).  GROUND TRUTH = the RAW package
  attributes: python-pptx has no public bullet read API (its
  ``paragraph._p.pPr`` element IS the ground truth — the same raw-attribute
  doctrine as the placeholder-type oracle).
- TABLE-CELL hyperlinks: ``table.cells[row][col][]`` carries the cell's
  structured paragraphs with run ``hyperlink {target, tooltip?, rid?}``.
  Ground truth ``run.hyperlink.address``: an EXTERNAL rel surfaces the URL
  verbatim (exact parity); a run without ``hlinkClick`` reports ``address``
  ``None`` and honestly carries NO ``hyperlink`` key.  The flat ``table.rows``
  projection is unchanged (the cell text still joins).
- placeholder INHERITED geometry: a placeholder with no explicit ``<a:xfrm>``
  resolves the slide→layout→master chain with ``geometry_source`` provenance.
  Ground truth ``shape.left/top/width/height`` (python-pptx DOES resolve
  inherited geometry).  The default-template TITLE (python-pptx clones it
  ``<p:ph type="title"/>`` without @idx; the layout title carries
  ``idx="0"``) resolves through the MASTER on BOTH sides — python-pptx via
  its idx-0 library default, stichos via TYPE UNIQUENESS (never fabricating
  an idx) — exact EMU÷12 700 parity.  The default-template BODY (typeless
  ``<p:ph idx="1"/>``) is the DOCUMENTED DIVERGENCE: python-pptx folds the
  typeless layout placeholder to the master BODY via its OBJECT→BODY library
  default; stichos honestly stops (a typeless layout placeholder never folds
  to the master's BODY — raw package attributes only).

stdlib-only plus python-pptx (no new deps).
"""

import io
import json
import os
import pathlib
import struct
import subprocess
import zlib

import pytest

try:
    from pptx import Presentation
    from pptx.oxml.ns import qn
    from pptx.util import Emu
except ImportError:  # pragma: no cover
    Presentation = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent

A_NS = "http://schemas.openxmlformats.org/drawingml/2006/main"


def _find_stichos():
    env = os.environ.get("STICHOS_BIN")
    if env and pathlib.Path(env).is_file():
        return env
    candidates = [REPO_ROOT / r for r in ("target/debug/stichos", "target/release/stichos")]
    existing = [p for p in candidates if p.is_file()]
    if existing:
        return str(max(existing, key=lambda p: p.stat().st_mtime))
    return None


STICHOS = _find_stichos()


def requires(fn):
    fn = pytest.mark.skipif(Presentation is None, reason="python-pptx not installed")(fn)
    return pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)


def _inspect(path):
    cmd = [STICHOS, "inspect", str(path), "--json", "--detail", "full"]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


def _png_bytes():
    """A minimal valid 1×1 PNG (python-pptx needs real image bytes)."""
    sig = b"\x89PNG\r\n\x1a\n"

    def chunk(tag, data):
        c = tag + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c))

    ihdr = chunk(b"IHDR", struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0))
    idat = chunk(b"IDAT", zlib.compress(b"\x00\xff\x00\x00"))
    iend = chunk(b"IEND", b"")
    return sig + ihdr + idat + iend


def _build_features_deck(path):
    """The F4 feature deck (python-pptx-authored, Blank layout):

    - "RotBox" textbox: ``rotation = 33.5`` + four paragraphs carrying the
      bullet group (buChar "•" + buSzPct 80000; buAutoNum arabicPeriod;
      buNone; a plain no-bullet paragraph);
    - "CropPic": ``crop_left = 0.25`` / ``crop_top = 0.1`` + ``rotation = 90``;
    - "BarePic": NO crop, NO rotation (honest-absence ground truth);
    - "PlainBox": a textbox with NO rotation (honest absence);
    - a 1×2 table: cell (0,0) one run with ``hyperlink.address`` set
      (external), cell (0,1) one PLAIN run.
    """
    prs = Presentation()
    slide = prs.slides.add_slide(prs.slide_layouts[6])  # Blank

    tb = slide.shapes.add_textbox(Emu(0), Emu(0), Emu(3000000), Emu(900000))
    tb.name = "RotBox"
    tb.rotation = 33.5
    tf = tb.text_frame
    p0 = tf.paragraphs[0]
    p0.add_run().text = "bulleted item"
    pPr0 = p0._p.get_or_add_pPr()
    pPr0.append(pPr0.makeelement(qn("a:buChar"), {"char": "•"}))
    pPr0.append(pPr0.makeelement(qn("a:buSzPct"), {"val": "80000"}))
    p1 = tf.add_paragraph()
    p1.add_run().text = "autonum item"
    pPr1 = p1._p.get_or_add_pPr()
    pPr1.append(pPr1.makeelement(qn("a:buAutoNum"), {"type": "arabicPeriod"}))
    p2 = tf.add_paragraph()
    p2.add_run().text = "no bullet item"
    pPr2 = p2._p.get_or_add_pPr()
    pPr2.append(pPr2.makeelement(qn("a:buNone"), {}))
    p3 = tf.add_paragraph()
    p3.add_run().text = "plain item"
    # p3: NO pPr bullet children at all (honest absence of all four keys).

    crop_pic = slide.shapes.add_picture(
        io.BytesIO(_png_bytes()), Emu(3200000), Emu(0), Emu(2000000), Emu(1500000)
    )
    crop_pic.name = "CropPic"
    crop_pic.crop_left = 0.25
    crop_pic.crop_top = 0.1
    crop_pic.rotation = 90

    bare_pic = slide.shapes.add_picture(
        io.BytesIO(_png_bytes()), Emu(3200000), Emu(1700000), Emu(2000000), Emu(1500000)
    )
    bare_pic.name = "BarePic"

    plain = slide.shapes.add_textbox(Emu(0), Emu(1700000), Emu(3000000), Emu(900000))
    plain.name = "PlainBox"
    plain.text_frame.paragraphs[0].add_run().text = "plain box"

    table = slide.shapes.add_table(
        1, 2, Emu(0), Emu(2800000), Emu(7000000), Emu(365760)
    ).table
    linked_run = table.cell(0, 0).text_frame.paragraphs[0].add_run()
    linked_run.text = "linked"
    linked_run.hyperlink.address = "https://example.com/cell-link"
    table.cell(0, 1).text_frame.paragraphs[0].add_run().text = "plain"

    prs.save(path)


def _surface_shapes(result):
    return result["surface"]["pptx"]["slides"][0]["shapes"]


def _by_name(shapes, name):
    return next(s for s in shapes if s.get("name") == name)


def _raw_bullet(paragraph_element):
    """GROUND TRUTH: the raw bullet-group attributes of an ``<a:p>`` element
    (python-pptx has no public bullet read API — the package element IS the
    ground truth, the same raw-attribute doctrine as the placeholder-type
    oracle).  Returns (char, autonum_type, has_bu_none, size_pct)."""
    pPr = paragraph_element.find(qn("a:pPr"))
    char = None
    autonum = None
    none = False
    size = None
    if pPr is not None:
        bu_char = pPr.find(qn("a:buChar"))
        if bu_char is not None:
            char = bu_char.get("char")
        bu_auto = pPr.find(qn("a:buAutoNum"))
        if bu_auto is not None:
            autonum = bu_auto.get("type")
        none = pPr.find(qn("a:buNone")) is not None
        bu_sz = pPr.find(qn("a:buSzPct"))
        if bu_sz is not None:
            size = int(bu_sz.get("val")) / 1000.0
    return char, autonum, none, size


# ---------------------------------------------------------------------------
# Item 1 — rotation (audit §14.5 / P5)
# ---------------------------------------------------------------------------


@requires
def test_rotation_parity(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_features_deck(path)

    result = _inspect(path)
    shapes = _surface_shapes(result)

    prs = Presentation(path)
    oracle = {sh.name: sh for sh in prs.slides[0].shapes}

    # Exact parity on the shapes that carry @rot.
    for name in ("RotBox", "CropPic"):
        assert shapes and _by_name(shapes, name)["rotation"] == oracle[name].rotation, (
            f"{name}: surface rotation must equal python-pptx shape.rotation"
        )
    assert _by_name(shapes, "RotBox")["rotation"] == 33.5
    assert _by_name(shapes, "CropPic")["rotation"] == 90.0

    # Honest absence: NO @rot in the package → NO rotation key. python-pptx
    # reports its implicit 0.0 LIBRARY default — the surface never fabricates
    # it (the Chart::legend_pos precedent).
    plain = _by_name(shapes, "PlainBox")
    assert "rotation" not in plain, (
        f"a shape without @rot must not fabricate a rotation: {plain}"
    )
    assert oracle["PlainBox"].rotation == 0.0, (
        "python-pptx ground truth: the implicit rotation default is 0.0"
    )
    bare_pic = _by_name(shapes, "BarePic")
    assert "rotation" not in bare_pic


# ---------------------------------------------------------------------------
# Item 2 — picture crop (audit §14.5 / P5)
# ---------------------------------------------------------------------------


@requires
def test_crop_parity(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_features_deck(path)

    result = _inspect(path)
    shapes = _surface_shapes(result)
    pic = _by_name(shapes, "CropPic")

    prs = Presentation(path)
    opic = next(sh for sh in prs.slides[0].shapes if sh.name == "CropPic")

    # Exact parity on the sides the package sets (÷ 100 000 fractions).
    assert pic["crop_left"] == opic.crop_left == 0.25
    assert pic["crop_top"] == opic.crop_top == 0.1

    # Honest absence: sides the package does NOT set carry NO key —
    # python-pptx reports 0.0 (a library default), the surface never
    # fabricates it.
    assert "crop_right" not in pic and "crop_bottom" not in pic
    assert opic.crop_right == 0.0 and opic.crop_bottom == 0.0, (
        "python-pptx ground truth: the implicit crop default is 0.0"
    )

    # A picture with no <a:srcRect> at all: all four keys honestly absent.
    bare = _by_name(shapes, "BarePic")
    for key in ("crop_left", "crop_right", "crop_top", "crop_bottom"):
        assert key not in bare, f"a pic without srcRect must not carry {key}: {bare}"
    obare = next(sh for sh in prs.slides[0].shapes if sh.name == "BarePic")
    assert (obare.crop_left, obare.crop_top, obare.crop_right, obare.crop_bottom) == (
        0.0,
        0.0,
        0.0,
        0.0,
    )


# ---------------------------------------------------------------------------
# Item 3 — bullet fields (audit §14.5)
# ---------------------------------------------------------------------------


@requires
def test_bullet_surface(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_features_deck(path)

    result = _inspect(path)
    shapes = _surface_shapes(result)
    rotbox = _by_name(shapes, "RotBox")
    paras = rotbox["paragraphs"]
    assert len(paras) == 4

    prs = Presentation(path)
    otb = next(sh for sh in prs.slides[0].shapes if sh.name == "RotBox")
    oparas = otb.text_frame.paragraphs

    # Ground truth = the RAW package attributes of each <a:p> element
    # (python-pptx has no public bullet read API).
    for i in range(4):
        char, autonum, none, size = _raw_bullet(oparas[i]._p)
        # buChar verbatim + buSzPct ÷ 1 000.
        if char is not None and char != "":
            assert paras[i]["bullet_char"] == char
        else:
            assert "bullet_char" not in paras[i]
        if autonum is not None and autonum != "":
            assert paras[i]["bullet_autonum_type"] == autonum
        else:
            assert "bullet_autonum_type" not in paras[i]
        # buNone: true ONLY for the explicit <a:buNone/> — distinct from the
        # key's absence (unspecified/inherited).
        if none:
            assert paras[i]["bullet_none"] is True
        else:
            assert "bullet_none" not in paras[i], (
                "buNone absent in the package must not surface bullet_none"
            )
        if size is not None:
            assert paras[i]["bullet_size_pct"] == size
        else:
            assert "bullet_size_pct" not in paras[i]

    # The explicit expectations of the fixture.
    assert paras[0]["bullet_char"] == "•"
    assert paras[0]["bullet_size_pct"] == 80.0
    assert paras[1]["bullet_autonum_type"] == "arabicPeriod"
    assert paras[2]["bullet_none"] is True
    for key in ("bullet_char", "bullet_autonum_type", "bullet_none", "bullet_size_pct"):
        assert key not in paras[3], f"no-bullet paragraph must not carry {key}"


# ---------------------------------------------------------------------------
# Item 4 — table-cell hyperlinks (audit §14.5)
# ---------------------------------------------------------------------------


@requires
def test_cell_hyperlink_parity(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_features_deck(path)

    result = _inspect(path)
    shapes = _surface_shapes(result)
    table = next(s for s in shapes if s["kind"] == "table")

    prs = Presentation(path)
    otable = next(sh for sh in prs.slides[0].shapes if sh.has_table).table

    # The flat rows projection is unchanged.
    assert table["table"]["rows"][0][0] == "linked"
    assert table["table"]["rows"][0][1] == "plain"

    # cells[][] parallel to rows; the linked cell run's hyperlink target ==
    # python-pptx run.hyperlink.address (EXTERNAL rels surface the URL
    # verbatim — exact parity).
    cells = table["table"]["cells"]
    assert len(cells) == len(otable.rows)
    linked = cells[0][0][0]["runs"][0]
    assert linked["text"] == "linked"
    assert linked["hyperlink"]["target"] == (
        otable.cell(0, 0).text_frame.paragraphs[0].runs[0].hyperlink.address
    )
    assert linked["hyperlink"]["target"] == "https://example.com/cell-link"

    # A run without hlinkClick: python-pptx reports address None; the surface
    # honestly carries NO hyperlink key.
    plain_run = cells[0][1][0]["runs"][0]
    assert "hyperlink" not in plain_run, (
        f"a cell run without hlinkClick must not carry a hyperlink: {plain_run}"
    )
    assert (
        otable.cell(0, 1).text_frame.paragraphs[0].runs[0].hyperlink.address is None
    )


# ---------------------------------------------------------------------------
# Item 5 — placeholder inherited geometry (audit §14.5 / P5 / N11)
# ---------------------------------------------------------------------------


@requires
def test_inherited_geometry_parity(tmp_path):
    path = tmp_path / "deck.pptx"
    # The DEFAULT template: python-pptx clones the title <p:ph type="title"/>
    # (no @idx) and the body typeless <p:ph idx="1"/>; the layout placeholders
    # carry NO xfrm, the MASTER's do.
    prs = Presentation()
    slide = prs.slides.add_slide(prs.slide_layouts[1])  # Title and Content
    slide.shapes.title.text = "Oracle Title"
    slide.placeholders[1].text = "Oracle Body"
    prs.save(path)

    result = _inspect(path)
    shapes = _surface_shapes(result)
    prs2 = Presentation(path)
    slide2 = prs2.slides[0]

    title_s = next(s for s in shapes if s.get("placeholder_type") == "title")
    otitle = slide2.shapes.title

    # TITLE: resolves through the MASTER on BOTH sides — python-pptx via its
    # idx-0 library default, stichos via TYPE UNIQUENESS (the layout title
    # carries idx="0"; the slide clone carries no @idx).  Exact EMU÷12 700
    # parity + provenance.
    assert title_s["geometry_source"] == "master"
    assert title_s["x_pt"] == otitle.left / 12700
    assert title_s["y_pt"] == otitle.top / 12700
    assert title_s["width_pt"] == otitle.width / 12700
    assert title_s["height_pt"] == otitle.height / 12700
    assert title_s["x_pt"] == 36.0  # 457200 EMU
    assert otitle.left == 457200, "python-pptx ground truth: master title offset"

    # BODY: the DOCUMENTED DIVERGENCE — the slide body clone is typeless
    # <p:ph idx="1"/>; the layout body placeholder is typeless and carries NO
    # xfrm.  python-pptx folds the typeless layout placeholder to the master
    # BODY via its OBJECT→BODY LIBRARY default and resolves the geometry;
    # stichos honestly stops (a typeless layout placeholder never folds to the
    # master's BODY — raw package attributes only, the Chart::legend_pos
    # precedent).
    body_s = next(
        s for s in shapes if s.get("placeholder_idx") == 1 and s is not title_s
    )
    obody = slide2.placeholders[1]
    assert "geometry_source" not in body_s, (
        "the typeless-fold divergence must stay honest — no fabricated source"
    )
    assert "x_pt" not in body_s and "y_pt" not in body_s
    assert obody.left == 457200 and obody.top == 1600200, (
        "python-pptx ground truth: it resolves the body via the OBJECT→BODY fold"
    )