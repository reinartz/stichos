# SPDX-License-Identifier: MIT OR Apache-2.0
"""F3a read-surface oracle: the xlsx charts + images read surface (gap X2,
reverify-workplan §4 Wave F task F3a / §3.3 X2) — an openpyxl-authored
chart/image workbook read back through `stichos inspect --detail full` and
cross-checked against openpyxl's / Pillow's own view.

Covers the F3a acceptance rows:
- an openpyxl `BarChart` (two cached series after the post-save cache
  injection below) surfaces `surface.xlsx.charts[0]` with the raw plot-area
  type (`barChart`), the raw `<c:grouping @val>`, the title, the anchoring
  sheet + approximate anchor cell, and the series' names/categories/values
  from the chart part's caches — cross-checked against openpyxl's own
  read-back (`ws._charts[0]` tagname / grouping / series count) and the
  injected cache values (spot-pinned, the B4 synthetic-probe precedent);
- HONEST NULLS: an openpyxl-authored chart carries NO caches — before the
  injection the series surface with empty names/categories/values (the
  reader never fabricates them);
- an openpyxl `Image` (Pillow-authored PNG) surfaces `surface.xlsx.images[0]`
  with the part URI, content kind (`png`), byte size, pixel dimensions
  (PNG IHDR) cross-checked against Pillow's own `Image.size`, the
  `<xdr:cNvPr>` name/descr, and the anchoring sheet + anchor cell;
- a workbook with no charts/images emits NO `charts`/`orphan_charts`/
  `images` keys (emit-what-is-set);
- an orphaned chart part (sheet rels stripped) surfaces in
  `orphan_charts` instead of `charts` (pptx B4 read-completion precedent).

The chart-cache injection follows the F2 post-save-patch precedent: openpyxl
cannot author `<c:numCache>`/`<c:strCache>` on write, so the probe patches
the saved chart XML to carry known caches — at inspect time they are package
data like any other, and the reader's cache-backed values are cross-checked
against the injected ground truth.

stdlib-only plus openpyxl + Pillow (both skip-guarded; odfpy banned GPLv2).
"""

import json
import os
import pathlib
import re
import shutil
import subprocess
import zipfile

import pytest

try:
    import openpyxl
    from openpyxl.chart import BarChart, Reference
    from openpyxl.drawing.image import Image as XLImage
except ImportError:  # pragma: no cover
    openpyxl = None

try:
    from PIL import Image as PILImage
except ImportError:  # pragma: no cover
    PILImage = None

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
    """Stack the skip conditions (openpyxl/Pillow missing / stichos not built)."""
    fn = pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")(fn)
    fn = pytest.mark.skipif(PILImage is None, reason="Pillow not installed")(fn)
    fn = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)
    return fn


def _inspect(path):
    cmd = [str(STICHOS), "inspect", str(path), "--json", "--detail", "full"]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


def _xlsx_surface(result):
    return result["surface"]["xlsx"]


# ---------------------------------------------------------------------------
# Fixture authoring
# ---------------------------------------------------------------------------

# The ground truth the cache injection writes into the chart part.
CATS = ["North", "South"]
SERIES = [
    {"name": "Q1", "values": ["19.2", "22.3"]},
    {"name": "Q2", "values": ["15.1", "18.9"]},
]


def _inject_chart_caches(chart_xml: str) -> str:
    """Inject known str/num caches into each `<ser>` of an openpyxl-authored
    chart part (openpyxl writes references WITHOUT caches — the F2
    post-save-patch precedent). The injection is per-series, in document
    order, matching the fixture's data order (B then C).

    openpyxl authors chart XML in the DEFAULT namespace (no `c:` prefix) and
    uses `<numRef>` for its category references, so the regexes are
    prefix-agnostic (an optional `c:` group) and the category injection
    rewrites the `<numRef>` to a schema-faithful `<strRef>` carrying the
    `<strCache>` (a string cache inside a numRef would be schema-wrong; the
    reader takes the first str/numCache descendant either way)."""

    def pts(pre, values):
        return "".join(
            f'<{pre}pt idx="{i}"><{pre}v>{v}</{pre}v></{pre}pt>'
            for i, v in enumerate(values)
        )

    out = []
    pos = 0
    for ser in SERIES:
        start = re.search(r"<(?:c:)?ser>", chart_xml[pos:]).start() + pos
        end = re.search(r"</(?:c:)?ser>", chart_xml[start:]).end() + start
        block = chart_xml[start:end]

        # series name: the <tx> strRef gains a 1-point strCache
        def tx_sub(m, name=ser["name"]):
            pre = m.group("pre") or ""
            cache = (
                f'<{pre}strCache><{pre}ptCount val="1"/>'
                f'<{pre}pt idx="0"><{pre}v>{name}</{pre}v></{pre}pt></{pre}strCache>'
            )
            return m.group(0).replace(
                f"</{pre}strRef>", cache + f"</{pre}strRef>"
            )

        block = re.sub(
            r"<(?P<pre>c:)?tx><(?:c:)?strRef><(?:c:)?f>[^<]*</(?:c:)?f></(?:c:)?strRef></(?:c:)?tx>",
            tx_sub,
            block,
            count=1,
        )

        # categories: <cat><numRef><f>..</f></numRef></cat> → strRef + strCache
        def cat_sub(m):
            pre = m.group("pre") or ""
            cache = (
                f'<{pre}strCache><{pre}ptCount val="2"/>'
                f"{pts(pre, CATS)}</{pre}strCache>"
            )
            return (
                f"<{pre}cat><{pre}strRef><{pre}f>{m.group('f')}</{pre}f>"
                f"{cache}</{pre}strRef></{pre}cat>"
            )

        block = re.sub(
            r"<(?P<pre>c:)?cat><(?:c:)?numRef><(?:c:)?f>(?P<f>[^<]*)</(?:c:)?f></(?:c:)?numRef></(?:c:)?cat>",
            cat_sub,
            block,
            count=1,
        )

        # values: the <val> numRef gains a 2-point numCache
        def val_sub(m, vals=ser["values"]):
            pre = m.group("pre") or ""
            cache = (
                f'<{pre}numCache><{pre}ptCount val="2"/>'
                f"{pts(pre, vals)}</{pre}numCache>"
            )
            return m.group(0).replace(
                f"</{pre}numRef>", cache + f"</{pre}numRef>"
            )

        block = re.sub(
            r"<(?P<pre>c:)?val><(?:c:)?numRef><(?:c:)?f>[^<]*</(?:c:)?f></(?:c:)?numRef></(?:c:)?val>",
            val_sub,
            block,
            count=1,
        )
        out.append(chart_xml[pos:start])
        out.append(block)
        pos = end
    out.append(chart_xml[pos:])
    return "".join(out)


def _rewrite_zip(src: pathlib.Path, dst: pathlib.Path, part: str, data: bytes):
    with zipfile.ZipFile(src) as zin, zipfile.ZipFile(dst, "w") as zout:
        for item in zin.infolist():
            payload = data if item.filename == part else zin.read(item.filename)
            zout.writestr(item, payload)


def _make_png(tmp_path: pathlib.Path, size=(9, 7)):
    """A Pillow-authored PNG fixture; returns (path, (w, h), byte_size)."""
    png = tmp_path / "probe-image.png"
    PILImage.new("RGB", size, (200, 30, 30)).save(png)
    return png, size, png.stat().st_size


def _author_workbook(tmp_path: pathlib.Path, with_chart=True, with_image=True):
    """Author the openpyxl fixture workbook (chart at B2, image at D6 on
    sheet "Data"); returns (path, png_size_or_None)."""
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws.append(["Region", "Q1", "Q2"])
    ws.append(["North", 19.2, 15.1])
    ws.append(["South", 22.3, 18.9])

    png_info = None  # ((w, h), byte_size) when the fixture carries the image
    if with_chart:
        chart = BarChart()
        data = Reference(ws, min_col=2, min_row=1, max_col=3, max_row=3)
        cats = Reference(ws, min_col=1, min_row=2, max_row=3)
        chart.add_data(data, titles_from_data=True)
        chart.set_categories(cats)
        chart.title = "Probe Chart"
        ws.add_chart(chart, "B2")
    if with_image:
        png, size, byte_size = _make_png(tmp_path)
        ws.add_image(XLImage(str(png)), "D6")
        png_info = (size, byte_size)

    path = tmp_path / "f3a-openpyxl.xlsx"
    wb.save(path)
    return path, png_info


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------


@requires
def test_chart_surface_openpyxl_authored(tmp_path):
    """The chart read surface: type/grouping/title/sheet/anchor + the cache
    values, cross-checked against openpyxl's own read-back view."""
    path, _ = _author_workbook(tmp_path)

    # Honest nulls FIRST: openpyxl authors no caches — the raw workbook must
    # surface the chart with EMPTY series data (never fabricated).
    raw = _xlsx_surface(_inspect(path))
    assert "charts" in raw, "chart part not surfaced"
    raw_chart = raw["charts"][0]
    assert raw_chart["series"][0]["values"] == [], "openpyxl wrote no cache — values must be empty"
    assert raw_chart["series"][0]["categories"] == []
    assert raw_chart["series"][0]["name"] == ""

    # Inject known caches (F2 post-save-patch precedent) and re-inspect.
    with zipfile.ZipFile(path) as z:
        chart_xml = z.read("xl/charts/chart1.xml").decode()
    injected = _inject_chart_caches(chart_xml).encode()
    cached = tmp_path / "f3a-cached.xlsx"
    _rewrite_zip(path, cached, "xl/charts/chart1.xml", injected)

    surf = _xlsx_surface(_inspect(cached))
    assert len(surf["charts"]) == 1
    assert "orphan_charts" not in surf, "sheet-referenced chart misclassified"
    chart = surf["charts"][0]

    # Chart identity + anchor attribution.
    assert chart["name"] == "chart1"
    assert chart["part_uri"] == "xl/charts/chart1.xml"
    assert chart["sheet_index"] == 0
    assert chart["sheet_name"] == "Data"
    assert chart["anchor_cell"] == "B2", "anchor cell not from the drawing anchor"

    # Cross-check against openpyxl's own read-back view.
    wb2 = openpyxl.load_workbook(cached)
    ws2 = wb2["Data"]
    assert len(ws2._charts) == 1, "openpyxl lost the chart on read-back"
    oc = ws2._charts[0]
    assert type(oc).__name__ == "BarChart"
    assert chart["type"] == "barChart", "raw plot-area element name expected"
    assert chart["grouping"] == oc.grouping, "grouping mismatch vs openpyxl"
    assert len(chart["series"]) == len(oc.series), "series count mismatch"
    assert chart["title"] == "Probe Chart"

    # The cache-backed data: spot-pinned against the injected ground truth.
    for i, ser in enumerate(chart["series"]):
        assert ser["name"] == SERIES[i]["name"]
        assert ser["categories"] == CATS
        assert ser["values"] == SERIES[i]["values"]


@requires
def test_image_surface_openpyxl_authored(tmp_path):
    """The image read surface: part URI / kind / byte size / PNG IHDR dims /
    name+descr / sheet+anchor, cross-checked against Pillow + openpyxl."""
    path, png_info = _author_workbook(tmp_path)
    size, byte_size = png_info
    surf = _xlsx_surface(_inspect(path))

    assert "images" in surf, "anchored image not surfaced"
    assert len(surf["images"]) == 1
    img = surf["images"][0]
    assert img["part_uri"] == "xl/media/image1.png"
    assert img["format"] == "png"
    # Pillow's own view of the fixture: IHDR dims + the real part byte size.
    assert (img["width_px"], img["height_px"]) == size, "PNG IHDR dims mismatch"
    assert img["size_bytes"] == byte_size, "size_bytes is not the part byte size"
    # openpyxl's read-back: one image, anchored at D6.
    wb2 = openpyxl.load_workbook(path)
    ws2 = wb2["Data"]
    assert len(ws2._images) == 1
    assert img["sheet_name"] == "Data"
    assert img["sheet_index"] == 0
    assert img["anchor_cell"] == "D6", "anchor cell not from the drawing anchor"
    # cNvPr name/descr (openpyxl's authored defaults).
    assert img["name"] == "Image 2"
    assert img["descr"] == "Picture"
    # The sibling chart still surfaces (one drawing, two anchors).
    assert len(surf["charts"]) == 1


@requires
def test_no_chart_image_keys_when_absent(tmp_path):
    """Emit-what-is-set: a plain workbook emits no charts/orphan_charts/images
    keys at all."""
    path, _ = _author_workbook(tmp_path, with_chart=False, with_image=False)
    surf = _xlsx_surface(_inspect(path))
    assert "charts" not in surf
    assert "orphan_charts" not in surf
    assert "images" not in surf


@requires
def test_orphan_chart_part_surface(tmp_path):
    """A chart part no worksheet drawing reaches lands in `orphan_charts`
    (pptx B4 read-completion precedent) — strip the sheet's drawing rel."""
    path, _ = _author_workbook(tmp_path, with_image=False)
    # Rewrite the workbook with the worksheet→drawing rel removed: the chart
    # part stays in the package but no sheet drawing references it.
    orphaned = tmp_path / "f3a-orphan.xlsx"
    with zipfile.ZipFile(path) as zin, zipfile.ZipFile(orphaned, "w") as zout:
        for item in zin.infolist():
            if item.filename == "xl/worksheets/_rels/sheet1.xml.rels":
                payload = (
                    b'<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
                    b'<Relationships xmlns="http://schemas.openxmlformats.org/'
                    b'package/2006/relationships"/>'
                )
            else:
                payload = zin.read(item.filename)
            zout.writestr(item, payload)

    surf = _xlsx_surface(_inspect(orphaned))
    assert "charts" not in surf, "orphaned chart surfaced as sheet-referenced"
    assert len(surf.get("orphan_charts", [])) == 1
    chart = surf["orphan_charts"][0]
    assert chart["part_uri"] == "xl/charts/chart1.xml"
    assert chart["type"] == "barChart"
    assert "sheet_index" not in chart, "orphan chart must carry no sheet attribution"
    assert "anchor_cell" not in chart