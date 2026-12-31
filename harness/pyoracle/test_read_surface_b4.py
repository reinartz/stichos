# SPDX-License-Identifier: MIT OR Apache-2.0
"""B4 read-surface oracle: chart data (audit finding V11 — `charts:Read`
overstated while `Presentation.charts` was dead IR). Build pptx fixtures with
python-pptx (the read-side ground truth for chart data), run ``stichos inspect
--detail full``, and cross-check the additive `surface.pptx.charts` block
against what python-pptx itself reads back:

- chart type: the surface emits the RAW plot-area element name + grouping +
  barDir (e.g. `barChart`/`clustered`/`col`), which is what python-pptx's
  `XL_CHART_TYPE.COLUMN_CLUSTERED` encodes — the mapping is pinned here;
- series names, categories, and values (the surface emits the raw `<c:v>`
  cache strings; python-pptx returns floats — compared via float());
- chart title (`chart_title.text_frame.text` vs the surface `title`);
- legend: `has_legend` (c:legend element presence) + position (the raw
  `<c:legendPos @val>` string);
- `slide_index` linkage back to the referencing slide;
- emit-what-is-set: a deck without chart parts emits no `charts` key; a pie
  chart (no grouping/barDir elements) omits those fields;
- INV-2: a truncated (malformed) chart part is a hard refusal — non-zero exit
  with the registered OOX-E-002 diagnostic naming the chart part, never a
  silent drop and never a crash;
- the corpus fixture `charts-pptx-001.pptx` (B4's committed fixture) carries
  the same guarantees (skipped when the blob is absent — corpus blobs are
  gitignored).

Known surface behavior pinned here:
- chart VALUES come from the chart part's own caches (the same caches
  python-pptx reads); since the B4 read completion the embedded worksheet
  workbook (`ppt/embeddings/*.xlsx`) is ALSO parsed and surfaced as
  `embedded_workbook` (part URI + sheet names + the cells the chart's `c:f`
  references point at — the link target, never an alternative data source);
- a `<c:strRef>`-linked title WITHOUT a `<c:strCache>` is honestly
  unreadable-as-text (`title == ""`); its `<c:f>` link surfaces in
  `title_ref`; with a cache, the cached labels are the title text;
- multi-level categories (`<c:multiLvlStrRef>`) surface ALL levels in the
  additive `multi_level_categories` field (`categories` keeps level 1);
- orphan chart parts (no slide rel reaches them) surface in the deck-level
  `orphan_charts` block (no `slide_index` key) instead of being hidden;
- `legend.position = XL_LEGEND_POSITION.RIGHT` makes python-pptx write an
  EMPTY `<c:legendPos/>` (its `val` is an OptionalAttribute defaulting to
  RIGHT, so the attribute is omitted when it equals the default) while
  reading RIGHT back. The surface's `legend_pos` is the RAW package
  attribute — absent for RIGHT-set legends (honest null, never the library
  default); python-pptx is cross-checked where the attribute IS present.

stdlib-only plus python-pptx and openpyxl (no new deps; both already used
across the pyoracle suite — the embedded-workbook oracles cross-check the
parsed workbook against openpyxl reading the same part).
"""

import io
import json
import os
import pathlib
import subprocess
import xml.etree.ElementTree as ET
import zipfile

import pytest

try:
    from pptx import Presentation
    from pptx.chart.data import CategoryChartData
    from pptx.enum.chart import XL_CHART_TYPE, XL_LEGEND_POSITION
    from pptx.util import Inches
except ImportError:  # pragma: no cover
    Presentation = None

try:
    import openpyxl
except ImportError:  # pragma: no cover
    openpyxl = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent
CORPUS_CHARTS = REPO_ROOT / "corpus" / "blobs" / "charts-pptx-001.pptx"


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
# Ground-truth mappings (python-pptx enum ↔ raw chart-XML markers)
# ---------------------------------------------------------------------------

# python-pptx reports an enum; the surface reports the raw plot-area element
# name + grouping + barDir that ENCODE that enum. Pinned mappings:
TYPE_MARKERS = {
    XL_CHART_TYPE.COLUMN_CLUSTERED: ("barChart", "clustered", "col"),
    XL_CHART_TYPE.PIE: ("pieChart", None, None),
}

LEGEND_POS_VALS = {
    XL_LEGEND_POSITION.LEFT: "l",
    XL_LEGEND_POSITION.TOP: "t",
    XL_LEGEND_POSITION.RIGHT: "r",
    XL_LEGEND_POSITION.BOTTOM: "b",
    XL_LEGEND_POSITION.CORNER: "tr",
}


_C_NS = "http://schemas.openxmlformats.org/drawingml/2006/chart"


def _raw_legend_pos(path, chart_name):
    """Ground truth for the surface's `legend_pos`: the RAW `<c:legendPos
    @val>` attribute from the chart part (None when the attribute is absent —
    python-pptx's RIGHT is an OptionalAttribute library default, not package
    data; see the module docstring)."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read(f"ppt/charts/{chart_name}.xml"))
    legend = root.find(f".//{{{_C_NS}}}legend")
    if legend is None:
        return None
    lp = legend.find(f"{{{_C_NS}}}legendPos")
    return lp.get("val") if lp is not None else None


def _assert_chart_matches(path, surface_chart, oracle_chart, oracle_slide_index):
    """Compare one surface chart entry against the python-pptx ground truth."""
    xlt, grouping, bar_dir = TYPE_MARKERS[oracle_chart.chart_type]
    assert surface_chart["type"] == xlt
    if grouping is None:
        assert "grouping" not in surface_chart, "pie chart must not fabricate grouping"
        assert "bar_dir" not in surface_chart, "pie chart must not fabricate bar_dir"
    else:
        assert surface_chart["grouping"] == grouping
        assert surface_chart["bar_dir"] == bar_dir

    # Title (python-pptx: has_title + chart_title.text_frame.text).
    assert oracle_chart.has_title is True
    assert surface_chart["title"] == oracle_chart.chart_title.text_frame.text

    # Legend: element presence + the RAW position attribute. python-pptx's
    # `legend.position` applies its RIGHT default when the val attribute is
    # absent; the surface emits the package truth (emit-what-is-set), so the
    # raw attribute is the honest comparison — python-pptx is cross-checked
    # where the attribute IS present.
    assert surface_chart["has_legend"] is oracle_chart.has_legend
    raw_pos = _raw_legend_pos(path, surface_chart["name"])
    assert surface_chart.get("legend_pos") == raw_pos
    if raw_pos is not None:
        assert LEGEND_POS_VALS[oracle_chart.legend.position] == raw_pos

    # Slide linkage.
    assert surface_chart["slide_index"] == oracle_slide_index

    # Series: names, categories, values (surface emits raw cache strings).
    oracle_series = list(oracle_chart.series)
    assert len(surface_chart["series"]) == len(oracle_series)
    oracle_plot = oracle_chart.plots[0]
    oracle_categories = [str(c) for c in oracle_plot.categories]
    for surf_ser, oracle_ser in zip(surface_chart["series"], oracle_series):
        assert surf_ser["name"] == oracle_ser.name
        assert surf_ser["categories"] == oracle_categories
        assert [float(v) for v in surf_ser["values"]] == list(oracle_ser.values)


def _oracle_charts(path):
    """python-pptx ground truth: [(slide_index, chart)] in deck order."""
    prs = Presentation(str(path))
    out = []
    for idx, slide in enumerate(prs.slides):
        for shape in slide.shapes:
            if shape.has_chart:
                out.append((idx, shape.chart))
    return out


# ---------------------------------------------------------------------------
# Synthetic fixture
# ---------------------------------------------------------------------------


def _build_deck(path):
    """Two charts: clustered column (2 series, title, bottom legend) on slide
    0; pie (1 series, title, right legend) on slide 1."""
    prs = Presentation()

    slide1 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    cd1 = CategoryChartData()
    cd1.categories = ["North", "South", "East", "West"]
    cd1.add_series("Q1 Sales", (19.2, 22.3, 26.1, 32.4))
    cd1.add_series("Q2 Sales", (15.1, 18.9, 23.4, 29.8))
    gf1 = slide1.shapes.add_chart(
        XL_CHART_TYPE.COLUMN_CLUSTERED, Inches(1), Inches(1), Inches(6), Inches(4), cd1
    )
    c1 = gf1.chart
    c1.has_title = True
    c1.chart_title.text_frame.text = "Quarterly Sales"
    c1.has_legend = True
    c1.legend.position = XL_LEGEND_POSITION.BOTTOM
    c1.legend.include_in_layout = False

    slide2 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    cd2 = CategoryChartData()
    cd2.categories = ["Red", "Blue", "Green"]
    cd2.add_series("Share", (0.45, 0.35, 0.20))
    gf2 = slide2.shapes.add_chart(
        XL_CHART_TYPE.PIE, Inches(1), Inches(1), Inches(5), Inches(4), cd2
    )
    c2 = gf2.chart
    c2.has_title = True
    c2.chart_title.text_frame.text = "Market Share"
    c2.has_legend = True
    c2.legend.position = XL_LEGEND_POSITION.RIGHT
    c2.legend.include_in_layout = False

    prs.save(path)


@requires
def test_chart_surface_synthetic(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    charts = result["surface"]["pptx"]["charts"]
    oracle = _oracle_charts(path)
    assert len(charts) == len(oracle) == 2

    # Deck order: chart1 on slide 0, chart2 on slide 1 (reader discovery order
    # follows the slide rels walk, which follows sldIdLst order).
    for surf_chart, (slide_idx, oracle_chart) in zip(charts, oracle):
        _assert_chart_matches(path, surf_chart, oracle_chart, slide_idx)

    # The pie chart's legend was set to RIGHT — python-pptx writes an EMPTY
    # <c:legendPos/> (RIGHT is its attribute default), so the surface honestly
    # omits legend_pos while python-pptx still reads RIGHT back.
    assert charts[1]["has_legend"] is True
    assert "legend_pos" not in charts[1]

    # Spot-pin the concrete values (not just the cross-check) so a mapping
    # regression fails loudly.
    bar = charts[0]
    assert bar["name"] == "chart1"
    assert [s["name"] for s in bar["series"]] == ["Q1 Sales", "Q2 Sales"]
    assert bar["series"][0]["categories"] == ["North", "South", "East", "West"]
    assert bar["series"][0]["values"] == ["19.2", "22.3", "26.1", "32.4"]
    assert bar["title"] == "Quarterly Sales"
    pie = charts[1]
    assert pie["name"] == "chart2"
    assert pie["series"][0]["values"] == ["0.45", "0.35", "0.2"]


@requires
def test_no_charts_key_when_package_has_none(tmp_path):
    """Emit-what-is-set: a deck without chart parts emits no `charts` key."""
    path = tmp_path / "text-only.pptx"
    prs = Presentation()
    slide = prs.slides.add_slide(prs.slide_layouts[6])
    slide.shapes.add_textbox(Inches(1), Inches(1), Inches(4), Inches(1)).text_frame.text = (
        "no charts here"
    )
    prs.save(path)

    result = _inspect(path)
    assert "charts" not in result["surface"]["pptx"]


# ---------------------------------------------------------------------------
# INV-2: malformed chart part is an honest refusal
# ---------------------------------------------------------------------------


@requires
def test_malformed_chart_part_refused(tmp_path):
    """A truncated chart part refuses the read with the registered OOX-E-002
    diagnostic naming the chart part — never a silent drop, never a crash."""
    src = tmp_path / "deck.pptx"
    _build_deck(src)
    broken = tmp_path / "broken.pptx"

    with zipfile.ZipFile(src) as z:
        entries = {name: z.read(name) for name in z.namelist()}
    chart = entries["ppt/charts/chart1.xml"]
    entries["ppt/charts/chart1.xml"] = chart[: len(chart) // 2]  # truncate
    with zipfile.ZipFile(broken, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)

    proc = subprocess.run(
        [str(STICHOS), "inspect", str(broken), "--json"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode != 0, "malformed chart part must refuse the read"
    combined = proc.stdout + proc.stderr
    assert "OOX-E-002" in combined, combined
    assert "chart1.xml" in combined, combined


# ---------------------------------------------------------------------------
# Corpus fixture (B4's committed fixture; blobs are gitignored → skip if absent)
# ---------------------------------------------------------------------------


@requires
@pytest.mark.skipif(not CORPUS_CHARTS.is_file(), reason="corpus blob absent (gitignored)")
def test_chart_surface_corpus_fixture():
    result = _inspect(CORPUS_CHARTS)
    charts = result["surface"]["pptx"]["charts"]
    oracle = _oracle_charts(CORPUS_CHARTS)
    assert len(charts) == len(oracle) == 2

    for surf_chart, (slide_idx, oracle_chart) in zip(charts, oracle):
        _assert_chart_matches(CORPUS_CHARTS, surf_chart, oracle_chart, slide_idx)

    # Spot-pin the committed fixture's data (frozen sha256 in the manifest).
    bar = charts[0]
    assert bar["name"] == "chart1"
    assert (bar["type"], bar["grouping"], bar["bar_dir"]) == ("barChart", "clustered", "col")
    assert bar["title"] == "Quarterly Revenue vs Expenses"
    assert bar["legend_pos"] == "b"
    assert bar["slide_index"] == 0
    assert [s["name"] for s in bar["series"]] == ["Revenue", "Expenses"]
    assert bar["series"][0]["categories"] == ["Q1", "Q2", "Q3", "Q4"]
    assert bar["series"][0]["values"] == ["1850.25", "2140.5", "1975.75", "2380.0"]
    assert bar["series"][1]["values"] == ["1420.0", "1585.5", "1510.25", "1690.75"]

    pie = charts[1]
    assert pie["name"] == "chart2"
    assert pie["type"] == "pieChart"
    assert "grouping" not in pie and "bar_dir" not in pie
    assert pie["title"] == "Market Share by Region"
    # The fixture's pie legend is RIGHT-set → python-pptx wrote an empty
    # <c:legendPos/> → the surface honestly omits legend_pos.
    assert pie["has_legend"] is True
    assert "legend_pos" not in pie
    assert pie["slide_index"] == 1
    assert pie["series"][0]["name"] == "Share"
    assert pie["series"][0]["categories"] == ["Alpha", "Beta", "Gamma"]
    assert pie["series"][0]["values"] == ["0.42", "0.33", "0.25"]


# ---------------------------------------------------------------------------
# B4 read completion (audit §9.5): strRef title links, multi-level
# categories, orphan chart parts, embedded worksheet workbooks
# ---------------------------------------------------------------------------

CORPUS_CHARTS_002 = REPO_ROOT / "corpus" / "blobs" / "charts-pptx-002.pptx"

_C = "http://schemas.openxmlformats.org/drawingml/2006/chart"


def _zip_surgery(src, dst, replace=None, add=None):
    """Rewrite a zip: `replace` = {uri: bytes} overwrites entries, `add` =
    {uri: bytes} inserts new entries."""
    with zipfile.ZipFile(src) as z:
        entries = {name: z.read(name) for name in z.namelist()}
    for uri, data in (replace or {}).items():
        assert uri in entries, f"{uri} must exist in the source deck"
        entries[uri] = data
    entries.update(add or {})
    with zipfile.ZipFile(dst, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)


def _strref_title_chart_xml(title_cache=None):
    """A chart part whose title is a <c:strRef> cell link (no rich text).
    `title_cache=None` → a PURE link (no cache; the honestly-unreadable case).
    """
    cache = ""
    if title_cache is not None:
        cache = (
            f'<c:strCache><c:ptCount val="1"/>'
            f"<c:pt idx=\"0\"><c:v>{title_cache}</c:v></c:pt></c:strCache>"
        )
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
        f'<c:chartSpace xmlns:c="{_C}"'
        ' xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
        ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        "<c:chart>"
        f"<c:title><c:tx><c:strRef><c:f>Sheet1!$B$1</c:f>{cache}</c:strRef></c:tx></c:title>"
        "<c:plotArea><c:barChart><c:barDir val=\"col\"/><c:grouping val=\"clustered\"/>"
        "<c:ser><c:idx val=\"0\"/><c:order val=\"0\"/>"
        "<c:tx><c:strRef><c:f>Sheet1!$C$1</c:f><c:strCache><c:ptCount val=\"1\"/>"
        '<c:pt idx="0"><c:v>S1</c:v></c:pt></c:strCache></c:strRef></c:tx>'
        "<c:cat><c:strRef><c:f>Sheet1!$A$2:$A$3</c:f><c:strCache><c:ptCount val=\"2\"/>"
        '<c:pt idx="0"><c:v>c1</c:v></c:pt><c:pt idx="1"><c:v>c2</c:v></c:pt></c:strCache></c:strRef></c:cat>'
        "<c:val><c:numRef><c:f>Sheet1!$B$2:$B$3</c:f><c:numCache><c:formatCode>General</c:formatCode>"
        '<c:ptCount val="2"/><c:pt idx="0"><c:v>10.0</c:v></c:pt><c:pt idx="1"><c:v>20.0</c:v></c:pt></c:numCache></c:numRef></c:val>'
        "</c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"
    ).encode()


def _multilevel_categories_chart_xml():
    """A chart part whose series categories are a <c:multiLvlStrRef> with two
    <c:lvl> levels."""
    return (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'
        f'<c:chartSpace xmlns:c="{_C}"'
        ' xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"'
        ' xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">'
        "<c:chart><c:plotArea><c:barChart><c:barDir val=\"col\"/>"
        '<c:grouping val="clustered"/>'
        "<c:ser><c:idx val=\"0\"/><c:order val=\"0\"/>"
        "<c:tx><c:strRef><c:f>Sheet1!$D$1</c:f><c:strCache><c:ptCount val=\"1\"/>"
        '<c:pt idx="0"><c:v>ML</c:v></c:pt></c:strCache></c:strRef></c:tx>'
        "<c:cat><c:multiLvlStrRef><c:f>Sheet1!$A$2:$B$4</c:f><c:multiLvlStrCache>"
        "<c:lvl><c:strRef><c:f>Sheet1!$A$2:$A$4</c:f><c:strCache><c:ptCount val=\"3\"/>"
        '<c:pt idx="0"><c:v>North</c:v></c:pt><c:pt idx="1"><c:v>North</c:v></c:pt>'
        '<c:pt idx="2"><c:v>South</c:v></c:pt></c:strCache></c:strRef></c:lvl>'
        "<c:lvl><c:strRef><c:f>Sheet1!$B$2:$B$4</c:f><c:strCache><c:ptCount val=\"3\"/>"
        '<c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt>'
        '<c:pt idx="2"><c:v>Q3</c:v></c:pt></c:strCache></c:strRef></c:lvl>'
        "</c:multiLvlStrCache></c:multiLvlStrRef></c:cat>"
        "<c:val><c:numRef><c:f>Sheet1!$C$2:$C$4</c:f><c:numCache><c:formatCode>General</c:formatCode>"
        '<c:ptCount val="3"/><c:pt idx="0"><c:v>1.0</c:v></c:pt><c:pt idx="1"><c:v>2.0</c:v></c:pt>'
        '<c:pt idx="2"><c:v>3.0</c:v></c:pt></c:numCache></c:numRef></c:val>'
        "</c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"
    ).encode()


@requires
def test_strref_title_ref(tmp_path):
    """A strRef-linked title: the cached labels ARE the title text (what
    python-pptx reads); a PURE cell link (no cache) is honestly
    unreadable-as-text and surfaces its <c:f> link in `title_ref` — never
    fabricated text. A rich-text title carries no `title_ref`."""
    src = tmp_path / "deck.pptx"
    _build_deck(src)

    # No cache: honest empty title + the link.
    nocache = tmp_path / "nocache.pptx"
    _zip_surgery(src, nocache, replace={"ppt/charts/chart1.xml": _strref_title_chart_xml()})
    charts = _inspect(nocache)["surface"]["pptx"]["charts"]
    assert charts[0]["title"] == ""
    assert charts[0]["title_ref"] == "Sheet1!$B$1"

    # With cache: the cached label is the title text; the link still surfaces.
    cached = tmp_path / "cached.pptx"
    _zip_surgery(
        src,
        cached,
        replace={"ppt/charts/chart1.xml": _strref_title_chart_xml("Linked Title")},
    )
    charts = _inspect(cached)["surface"]["pptx"]["charts"]
    assert charts[0]["title"] == "Linked Title"
    assert charts[0]["title_ref"] == "Sheet1!$B$1"

    # Rich-text title (the python-pptx-authored deck): no title_ref key.
    charts = _inspect(src)["surface"]["pptx"]["charts"]
    assert charts[0]["title"] == "Quarterly Sales"
    assert "title_ref" not in charts[0]


@requires
def test_multi_level_categories(tmp_path):
    """Multi-level categories surface ALL levels in `multi_level_categories`
    (one array per <c:lvl>, document order); `categories` keeps level 1; a
    single-level chart omits the additive field."""
    src = tmp_path / "deck.pptx"
    _build_deck(src)
    dst = tmp_path / "multilevel.pptx"
    _zip_surgery(
        src, dst, replace={"ppt/charts/chart1.xml": _multilevel_categories_chart_xml()}
    )
    charts = _inspect(dst)["surface"]["pptx"]["charts"]
    ser = charts[0]["series"][0]
    assert ser["categories"] == ["North", "North", "South"]
    assert ser["multi_level_categories"] == [
        ["North", "North", "South"],
        ["Q1", "Q2", "Q3"],
    ]
    # The single-level pie chart on slide 1 omits the field.
    assert "multi_level_categories" not in charts[1]["series"][0]


@requires
def test_orphan_chart_part_surface(tmp_path):
    """A chart part no slide rel reaches surfaces in the deck-level
    `orphan_charts` block (no `slide_index` key) instead of being hidden; a
    deck without orphans emits no `orphan_charts` key (emit-what-is-set)."""
    src = tmp_path / "deck.pptx"
    _build_deck(src)
    dst = tmp_path / "orphan.pptx"
    _zip_surgery(
        src,
        dst,
        add={"ppt/charts/chart9.xml": _strref_title_chart_xml("Orphan")},
    )
    surface = _inspect(dst)["surface"]["pptx"]
    # The slide-referenced charts are unchanged...
    assert len(surface["charts"]) == 2
    assert all("slide_index" in c for c in surface["charts"])
    # ...and the orphan surfaces alongside them.
    orphans = surface["orphan_charts"]
    assert len(orphans) == 1
    assert orphans[0]["name"] == "chart9"
    assert "slide_index" not in orphans[0], "an orphan belongs to no slide"
    assert orphans[0]["title"] == "Orphan"

    # No orphans → no key.
    assert "orphan_charts" not in _inspect(src)["surface"]["pptx"]


@requires
@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
def test_embedded_workbook_synthetic(tmp_path):
    """python-pptx always embeds a worksheet workbook with each chart; the
    surface parses it: `embedded_workbook` carries the part URI, the sheet
    names, and the cells the chart's <c:f> references point at — cross-checked
    against openpyxl reading the same embedded part."""
    path = tmp_path / "deck.pptx"
    _build_deck(path)
    charts = _inspect(path)["surface"]["pptx"]["charts"]

    with zipfile.ZipFile(path) as z:
        names = z.namelist()
        # Per-chart oracle: each chart's references resolve against ITS OWN
        # embedded workbook (python-pptx embeds one per chart).
        for chart in charts:
            ew = chart["embedded_workbook"]
            assert ew["part_uri"] in names
            wb = openpyxl.load_workbook(io.BytesIO(z.read(ew["part_uri"])))
            oracle_cells = {
                f"{ws.title}!{cell.coordinate}": cell.value
                for ws in wb.worksheets
                for row in ws.iter_rows()
                for cell in row
                if cell.value is not None
            }
            assert ew["sheets"] == wb.sheetnames
            assert ew["referenced_cells"], "chart references must resolve"
            for cell in ew["referenced_cells"]:
                # Every referenced cell's value matches the embedded workbook
                # (openpyxl ground truth); an absent cell carries no value key.
                if "value" in cell:
                    assert str(oracle_cells[cell["reference"]]) == cell["value"], cell
                else:
                    assert cell["reference"] not in oracle_cells, cell


@requires
@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(not CORPUS_CHARTS_002.is_file(), reason="corpus blob absent (gitignored)")
def test_embedded_workbook_corpus_002():
    """The D2 fixture `charts-pptx-002.pptx` carries embedded worksheets for
    all five charts: every chart surfaces its workbook (part URI + sheet
    names), and the referenced cells resolve against the raw workbook
    (openpyxl ground truth)."""
    result = _inspect(CORPUS_CHARTS_002)
    charts = result["surface"]["pptx"]["charts"]
    assert len(charts) == 5
    assert "orphan_charts" not in result["surface"]["pptx"]

    with zipfile.ZipFile(CORPUS_CHARTS_002) as z:
        for i, chart in enumerate(charts, start=1):
            ew = chart["embedded_workbook"]
            assert ew["part_uri"] == f"ppt/embeddings/Microsoft_Excel_Sheet{i}.xlsx"
            emb = z.read(ew["part_uri"])
            wb = openpyxl.load_workbook(io.BytesIO(emb))
            assert ew["sheets"] == wb.sheetnames == ["Sheet1"]
            assert ew["referenced_cells"], f"chart{i} references must resolve"
            oracle = {
                f"{ws.title}!{cell.coordinate}": cell.value
                for ws in wb.worksheets
                for row in ws.iter_rows()
                for cell in row
                if cell.value is not None
            }
            for cell in ew["referenced_cells"]:
                if "value" in cell:
                    assert str(oracle[cell["reference"]]) == cell["value"], (i, cell)
                else:
                    assert cell["reference"] not in oracle, (i, cell)

    # Spot-pin chart1 (area, stacked): the series names/categories/values all
    # link into Sheet1 — the raw workbook stores "10" where the chart cache
    # stores "10.0" (the workbook value is the package truth here).
    by_name = {c["name"]: c for c in charts}
    refs = {
        cell["reference"]: cell.get("value")
        for cell in by_name["chart1"]["embedded_workbook"]["referenced_cells"]
    }
    assert refs["Sheet1!B1"] == "North"
    assert refs["Sheet1!C1"] == "South"
    assert refs["Sheet1!A2"] == "Q1"
    assert refs["Sheet1!A4"] == "Q3"
    assert refs["Sheet1!B2"] == "10"
    assert refs["Sheet1!C4"] == "35"
