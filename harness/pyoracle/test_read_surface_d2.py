# SPDX-License-Identifier: MIT OR Apache-2.0
"""D2 read-surface oracle: the three corpus-expansion fixtures, cross-checked
against their read-side ground truth libraries.

- ``shared-strings-xlsx-002`` — rich SST runs (``<si><r><rPr>…``): the surface
  ``rich[]`` runs are compared against ``openpyxl.load_workbook(rich_text=True)``
  (CellRichText / TextBlock / InlineFont), which reads the table back run by
  run.  This is the first corpus fixture where openpyxl itself is the rich-text
  ground truth (001's rich-free table could only be checked against the raw XML).
- ``charts-pptx-002`` — the B4 chart surface extended to the D2 chart families
  (stacked area / doughnut / radar / XY scatter with ``c:xVal`` caches / bubble
  with ``c:bubbleSize`` caches), compared against python-pptx plus the chart
  part's raw caches for the additive ``x_values``/``bubble_sizes`` fields.
- ``multi-master-pptx-001`` — deep-walk load (two masters, 11+1 layouts, the
  slide→layout→master links straddling both chains) plus the CLI-visible
  surface slide/layout linkage AND — B2 remainder — the deck-level
  ``surface.pptx.masters[]`` block (per-master part URI + its layouts with
  ``<p:cSld @name>``), cross-checked against python-pptx
  (``len(prs.slide_masters)`` / ``master.part.partname`` /
  ``master.slide_layouts``).  The IR-level feature oracle remains the Rust
  reader test ``test_parse_multi_master_corpus_fixture`` in
  ``crates/adapters-ooxml/src/pptx.rs``.

Known surface behavior pinned here (each an honest emit-what-is-set choice,
never a silent drop):
- the xlsx DOM stores text VERBATIM — entities are NOT decoded (xml.rs:
  "no network, no entity resolution … byte-exact for re-serialization") — so
  the run whose source ``<t>`` carries ``&amp;`` surfaces the encoded form
  while openpyxl decodes it;
- the B3 run parser drops italic (and underline): an ``<i/>`` run surfaces as
  a property-less run (CellRun has no italic field);
- python-pptx's ``legend.position = RIGHT`` serializes as an EMPTY
  ``<c:legendPos/>`` (the attribute is an OptionalAttribute defaulting to
  RIGHT), so the surface honestly omits ``legend_pos`` for chart4's legend;
- python-pptx's XySeries/BubbleSeries expose no x-value or bubble-size API
  (only ``values`` = the y axis), so the ground truth for ``x_values`` /
  ``bubble_sizes`` is the chart part's raw ``<c:xVal>``/``<c:bubbleSize>``
  caches, parsed with ElementTree; python-pptx is cross-checked for series
  names, y values and categories.

Corpus blobs are gitignored — every corpus test skips when its blob is absent.
stdlib-only plus openpyxl + python-pptx (no new deps).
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
except ImportError:  # pragma: no cover
    openpyxl = None

try:
    from pptx import Presentation
    from pptx.enum.chart import XL_CHART_TYPE, XL_LEGEND_POSITION
except ImportError:  # pragma: no cover
    Presentation = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent
CORPUS_SHARED_STRINGS = REPO_ROOT / "corpus" / "blobs" / "shared-strings-xlsx-002.xlsx"
CORPUS_CHARTS_002 = REPO_ROOT / "corpus" / "blobs" / "charts-pptx-002.pptx"
CORPUS_MULTI_MASTER = REPO_ROOT / "corpus" / "blobs" / "multi-master-pptx-001.pptx"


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


def _needs(deps_ok):
    """Stack the skip conditions (ground-truth lib missing / stichos not built)."""

    def deco(fn):
        fn = pytest.mark.skipif(not deps_ok, reason="ground-truth library not installed")(fn)
        return pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)

    return deco


requires_openpyxl = _needs(openpyxl is not None)
requires_pptx = _needs(Presentation is not None)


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
# shared-strings-xlsx-002 — rich SST runs vs openpyxl rich_text=True
# ---------------------------------------------------------------------------


def _verbatim(text):
    """stichos's OOXML DOM stores text verbatim — entities are NOT decoded
    (xml.rs: byte-exact re-serialization contract) — while openpyxl decodes
    them.  The fixture's only entity is ``&amp;`` (si[3]'s "Blue & Co"), so
    re-encoding the oracle's ``&`` reproduces the surface's verbatim form."""
    return text.replace("&", "&amp;")


@requires_openpyxl
@pytest.mark.skipif(not CORPUS_SHARED_STRINGS.is_file(), reason="corpus blob absent (gitignored)")
def test_rich_sst_runs_vs_openpyxl():
    result = _inspect(CORPUS_SHARED_STRINGS)
    wb = openpyxl.load_workbook(CORPUS_SHARED_STRINGS, rich_text=True)
    ws = wb.active
    assert ws.title == "Data"

    surface_cells = {
        c["ref"]: c for row in result["surface"]["xlsx"]["sheets"][0]["rows"] for c in row["cells"]
    }
    oracle_cells = {c.coordinate: c.value for row in ws.iter_rows() for c in row if c.value is not None}
    assert set(surface_cells) == set(oracle_cells) == {
        "A1", "B1", "A2", "B2", "A3", "B3", "A4", "B4",
    }

    allowed_run_keys = {"text", "bold", "strikethrough", "color", "size_pt"}
    for ref, oracle_value in oracle_cells.items():
        surf = surface_cells[ref]
        if isinstance(oracle_value, CellRichText):
            # Rich cell: the surface must carry one run per oracle element.
            rich = surf["rich"]
            assert len(rich) == len(list(oracle_value)), ref
            concat = ""
            for run, element in zip(rich, oracle_value):
                assert set(run) <= allowed_run_keys, ref
                if isinstance(element, TextBlock):
                    oracle_text = element.text
                    font = element.font
                else:
                    oracle_text = str(element)
                    font = None
                # Text: verbatim-entity rule (see _verbatim docstring).
                assert run["text"] == _verbatim(oracle_text), (ref, run)
                concat += run["text"]
                if font is None:
                    # Plain str element: no properties at all.
                    assert set(run) == {"text"}, (ref, run)
                    continue
                # bold: the parser sets bold only for <b/>; openpyxl reports
                # b=False (not None) for unset — compare on True.
                if font.b is True:
                    assert run.get("bold") is True, (ref, run)
                else:
                    assert "bold" not in run, (ref, run)
                # italic: parsed but DROPPED by the B3 reader (known limit) —
                # an <i/>-only run surfaces as a property-less run.
                assert "italic" not in run, (ref, run)
                if font.i is True:
                    assert set(run) == {"text"}, (ref, run)
                # strikethrough
                if font.strike is True:
                    assert run.get("strikethrough") is True, (ref, run)
                else:
                    assert "strikethrough" not in run, (ref, run)
                # color (8-digit ARGB -> last-6 RGB)
                if font.color is not None:
                    assert run.get("color") == _rgb6(font.color.rgb), (ref, run)
                else:
                    assert "color" not in run, (ref, run)
                # size
                if font.sz is not None:
                    assert run.get("size_pt") == float(font.sz), (ref, run)
                else:
                    assert "size_pt" not in run, (ref, run)
            # The cell's plain value is the run concatenation (verbatim form).
            assert surf["value"] == concat, ref
            assert surf["value"] == _verbatim(str(oracle_value)), ref
        else:
            # Plain or numeric cell: no rich runs, value matches the oracle.
            assert "rich" not in surf, ref
            assert surf["value"] == _verbatim(str(oracle_value)), ref

    # Spot pins (not just the cross-check) so a mapping regression fails loudly.
    a1 = surface_cells["A1"]
    assert a1["value"] == "Plain Alpha" and "rich" not in a1
    b1 = surface_cells["B1"]
    assert b1["rich"][0] == {"bold": True, "text": "Bold "}
    # The italic run: parsed by openpyxl (i=True), dropped by the reader.
    assert b1["rich"][2] == {"text": "ital "}
    assert b1["rich"][3] == {"color": "FF0000", "text": "red"}
    a2 = surface_cells["A2"]
    assert a2["rich"] == [{"size_pt": 14.0, "text": "Fourteen point"}]
    b2 = surface_cells["B2"]
    # The entity cell: openpyxl reads "struck Blue & Co"; the surface shows the
    # verbatim source form (entities NOT decoded — xml.rs contract).
    assert b2["value"] == "struck Blue &amp; Co"
    assert b2["rich"][0] == {"strikethrough": True, "text": "struck "}
    assert b2["rich"][1] == {"color": "1F4E79", "text": "Blue &amp; Co"}
    a3 = surface_cells["A3"]
    assert a3["value"] == " padded " and "rich" not in a3
    b3 = surface_cells["B3"]
    assert b3["value"] == "trim  kept  "
    assert b3["rich"] == [{"text": "trim"}, {"text": "  kept  "}]
    # A4 reuses si[1] (count=7 > uniqueCount=6): same rich runs as B1.
    assert surface_cells["A4"]["rich"] == b1["rich"]
    b4 = surface_cells["B4"]
    assert b4["value"] == "42" and "rich" not in b4
    assert oracle_cells["B4"] == 42  # numeric cell, openpyxl ground truth


# ---------------------------------------------------------------------------
# charts-pptx-002 — B4 chart surface vs python-pptx + raw caches
# ---------------------------------------------------------------------------

# python-pptx reports an enum; the surface reports the raw plot-area element
# name + grouping + barDir that ENCODE that enum. D2 families:
TYPE_MARKERS_D2 = {
    XL_CHART_TYPE.AREA_STACKED: ("areaChart", "stacked", None),
    XL_CHART_TYPE.DOUGHNUT: ("doughnutChart", None, None),
    XL_CHART_TYPE.RADAR: ("radarChart", None, None),
    XL_CHART_TYPE.XY_SCATTER_LINES: ("scatterChart", None, None),
    XL_CHART_TYPE.BUBBLE: ("bubbleChart", None, None),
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
    data; the surface emits the package truth, never the library default)."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read(f"ppt/charts/{chart_name}.xml"))
    legend = root.find(f".//{{{_C_NS}}}legend")
    if legend is None:
        return None
    lp = legend.find(f"{{{_C_NS}}}legendPos")
    return lp.get("val") if lp is not None else None


def _raw_series_caches(path, chart_name):
    """Ground truth for the additive `x_values`/`bubble_sizes` fields: the raw
    `<c:xVal>`/`<c:yVal>`/`<c:bubbleSize>` cache strings per `<c:ser>` (python-
    pptx's XySeries/BubbleSeries expose no x-value/bubble-size API)."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read(f"ppt/charts/{chart_name}.xml"))
    out = []
    for ser in root.iter(f"{{{_C_NS}}}ser"):
        caches = {}
        for tag in ("cat", "val", "xVal", "yVal", "bubbleSize"):
            el = ser.find(f"{{{_C_NS}}}{tag}")
            if el is not None:
                caches[tag] = [v.text for v in el.iter(f"{{{_C_NS}}}v")]
        out.append(caches)
    return out


@requires_pptx
@pytest.mark.skipif(not CORPUS_CHARTS_002.is_file(), reason="corpus blob absent (gitignored)")
def test_charts_002_surface_vs_python_pptx():
    result = _inspect(CORPUS_CHARTS_002)
    charts = result["surface"]["pptx"]["charts"]

    prs = Presentation(str(CORPUS_CHARTS_002))
    oracle = []
    for idx, slide in enumerate(prs.slides):
        for shape in slide.shapes:
            if shape.has_chart:
                oracle.append((idx, shape.chart))
    assert len(charts) == len(oracle) == 5

    for surf_chart, (slide_idx, oracle_chart) in zip(charts, oracle):
        xlt, grouping, bar_dir = TYPE_MARKERS_D2[oracle_chart.chart_type]
        assert surf_chart["type"] == xlt
        if grouping is None:
            assert "grouping" not in surf_chart, f"{xlt} must not fabricate grouping"
            assert "bar_dir" not in surf_chart, f"{xlt} must not fabricate bar_dir"
        else:
            assert surf_chart["grouping"] == grouping

        assert oracle_chart.has_title is True
        assert surf_chart["title"] == oracle_chart.chart_title.text_frame.text

        assert surf_chart["has_legend"] is oracle_chart.has_legend
        raw_pos = _raw_legend_pos(CORPUS_CHARTS_002, surf_chart["name"])
        assert surf_chart.get("legend_pos") == raw_pos
        if raw_pos is not None:
            assert LEGEND_POS_VALS[oracle_chart.legend.position] == raw_pos

        assert surf_chart["slide_index"] == slide_idx

        oracle_plot = oracle_chart.plots[0]
        oracle_series = list(oracle_plot.series)
        assert len(surf_chart["series"]) == len(oracle_series)
        raw_caches = _raw_series_caches(CORPUS_CHARTS_002, surf_chart["name"])
        assert len(raw_caches) == len(oracle_series)
        is_xy = oracle_chart.chart_type in (
            XL_CHART_TYPE.XY_SCATTER_LINES,
            XL_CHART_TYPE.BUBBLE,
        )
        for surf_ser, oracle_ser, caches in zip(
            surf_chart["series"], oracle_series, raw_caches
        ):
            assert surf_ser["name"] == oracle_ser.name
            # Categories: python-pptx reads the c:cat cache for the category
            # families; XyPlot/BubblePlot report [] (their x-axis is c:xVal).
            assert surf_ser["categories"] == [str(c) for c in oracle_plot.categories]
            # Values: python-pptx `values` = the y axis (c:val for category
            # families, c:yVal for scatter/bubble); surface emits raw strings.
            assert [float(v) for v in surf_ser["values"]] == list(oracle_ser.values)
            if is_xy:
                assert surf_ser["categories"] == []
                assert surf_ser["x_values"] == caches["xVal"]
                assert surf_ser["values"] == caches["yVal"]
                if oracle_chart.chart_type == XL_CHART_TYPE.BUBBLE:
                    assert surf_ser["bubble_sizes"] == caches["bubbleSize"]
                else:
                    assert "bubble_sizes" not in surf_ser
            else:
                # Emit-what-is-set: category families carry neither field.
                assert "x_values" not in surf_ser
                assert "bubble_sizes" not in surf_ser
                assert surf_ser["values"] == caches["val"]

    # The scatter chart's legend is RIGHT-set → python-pptx wrote an EMPTY
    # <c:legendPos/> → the surface honestly omits legend_pos while python-pptx
    # still reads RIGHT back.
    scatter = charts[3]
    assert scatter["type"] == "scatterChart"
    assert "legend_pos" not in scatter
    assert scatter["has_legend"] is True
    assert oracle[3][1].legend.position == XL_LEGEND_POSITION.RIGHT

    # Spot pins (not just the cross-check) so a mapping regression fails loudly.
    area = charts[0]
    assert area["name"] == "chart1"
    assert (area["type"], area["grouping"]) == ("areaChart", "stacked")
    assert area["title"] == "Stacked Area Totals"
    assert area["legend_pos"] == "b"
    assert area["slide_index"] == 0
    assert [s["name"] for s in area["series"]] == ["North", "South"]
    assert area["series"][0]["categories"] == ["Q1", "Q2", "Q3"]
    assert area["series"][0]["values"] == ["10.0", "20.0", "30.0"]
    assert area["series"][1]["values"] == ["15.0", "25.0", "35.0"]

    doughnut = charts[1]
    assert doughnut["name"] == "chart2"
    assert doughnut["type"] == "doughnutChart"
    assert "grouping" not in doughnut and "bar_dir" not in doughnut
    assert doughnut["legend_pos"] == "l"
    assert doughnut["series"][0]["values"] == ["0.5", "0.3", "0.2"]

    radar = charts[2]
    assert radar["name"] == "chart3"
    assert radar["type"] == "radarChart"
    assert radar["legend_pos"] == "t"
    assert radar["series"][0]["values"] == ["4.0", "7.0", "3.0", "5.0"]

    assert scatter["name"] == "chart4"
    assert scatter["title"] == "Scatter Trajectory"
    assert scatter["slide_index"] == 3
    assert scatter["series"][0]["name"] == "Trajectory"
    assert scatter["series"][0]["x_values"] == ["1.0", "2.0", "3.0", "4.0"]
    assert scatter["series"][0]["values"] == ["2.0", "4.0", "9.0", "16.0"]

    bubble = charts[4]
    assert bubble["name"] == "chart5"
    assert bubble["type"] == "bubbleChart"
    assert bubble["legend_pos"] == "b"
    assert bubble["slide_index"] == 4
    assert bubble["series"][0]["name"] == "Bubbles"
    assert bubble["series"][0]["x_values"] == ["1.0", "2.0", "3.0"]
    assert bubble["series"][0]["values"] == ["2.0", "4.0", "6.0"]
    assert bubble["series"][0]["bubble_sizes"] == ["10.0", "20.0", "30.0"]


# ---------------------------------------------------------------------------
# multi-master-pptx-001 — deep-walk load + CLI-visible slide/layout linkage
# ---------------------------------------------------------------------------

_REL_LAYOUT = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout"


@requires_pptx
@pytest.mark.skipif(not CORPUS_MULTI_MASTER.is_file(), reason="corpus blob absent (gitignored)")
def test_multi_master_deep_walk_and_surface_links():
    # python-pptx ground truth: both master chains reachable, one slide owned
    # by each, text intact.
    prs = Presentation(str(CORPUS_MULTI_MASTER))
    masters = list(prs.slide_masters)
    assert len(masters) == 2, "both slide masters must load"
    assert [len(m.slide_layouts) for m in masters] == [11, 1], "layout counts wrong"

    owners = set()
    layout_targets = []
    texts = []
    for slide in prs.slides:
        target = None
        for rel in slide.part.rels.values():
            if rel.reltype == _REL_LAYOUT:
                target = str(rel.target_part.partname)
        assert target is not None
        layout_targets.append(target)
        owner = next(
            (
                mi
                for mi, m in enumerate(masters)
                for lay in m.slide_layouts
                if str(lay.part.partname) == target
            ),
            None,
        )
        assert owner is not None, f"layout {target} owned by no master"
        owners.add(owner)
        for sh in slide.shapes:
            if sh.has_text_frame:
                texts.append(sh.text_frame.text)
    assert owners == {0, 1}, "both masters must own a slide"
    assert layout_targets == [
        "/ppt/slideLayouts/slideLayout7.xml",
        "/ppt/slideLayouts/slideLayout12.xml",
    ], "slide2 must hang off the cloned layout12"
    assert texts == ["Master A slide", "Master B slide"]

    # The cloned chain's parts exist and are declared (CT overrides).
    with zipfile.ZipFile(CORPUS_MULTI_MASTER) as z:
        names = set(z.namelist())
        for part in (
            "ppt/slideMasters/slideMaster2.xml",
            "ppt/slideLayouts/slideLayout12.xml",
            "ppt/theme/theme2.xml",
        ):
            assert part in names, part
        ct = z.read("[Content_Types].xml").decode("utf-8")
        for part in (
            "/ppt/slideMasters/slideMaster2.xml",
            "/ppt/slideLayouts/slideLayout12.xml",
            "/ppt/theme/theme2.xml",
        ):
            assert f'PartName="{part}"' in ct, f"CT override missing: {part}"
        # theme2 is the renamed copy of theme1.
        theme2 = ET.fromstring(z.read("ppt/theme/theme2.xml"))
        theme1 = ET.fromstring(z.read("ppt/theme/theme1.xml"))
        n2 = theme2.attrib.get("name", "")
        n1 = theme1.attrib.get("name", "")
        assert n2.startswith(n1) and n2 != n1, "theme2 must be a renamed copy of theme1"

    # CLI surface: the slide→layout linkage IS visible (slide.layout.part_uri)
    # AND — B2 remainder — the deck-level masters[] block now surfaces too
    # (master count + per-master part URI + its layouts with <p:cSld @name>),
    # cross-checked against python-pptx (len(prs.slide_masters),
    # master.part.partname, master.slide_layouts).  The master NAME is
    # stichos-side (root @name or the reader's URI-derived fallback — the
    # fixture's masters declare no @name, so both surface the fallback;
    # python-pptx has no master-name API).
    result = _inspect(CORPUS_MULTI_MASTER)
    surface = result["surface"]["pptx"]
    surf_masters = surface["masters"]
    assert len(surf_masters) == len(masters), "master count must match python-pptx"
    by_part = {m["part_uri"]: m for m in surf_masters}
    for m in masters:
        puri = str(m.part.partname).lstrip("/")
        sm = by_part.get(puri)
        assert sm is not None, f"master {puri} must surface"
        assert sm.get("name"), "master name must surface (@name or fallback)"
        lay_uris = [str(lay.part.partname).lstrip("/") for lay in m.slide_layouts]
        surf_lays = [lay["part_uri"] for lay in sm["layouts"]]
        assert surf_lays == lay_uris, f"master {puri} layout URIs must match"
        for lay, slay in zip(m.slide_layouts, sm["layouts"]):
            assert slay.get("name") == lay.name, (
                f"layout name for {puri}: {slay.get('name')!r} != {lay.name!r}"
            )
    slides = surface["slides"]
    assert [s["layout"]["part_uri"] for s in slides] == [
        "ppt/slideLayouts/slideLayout7.xml",
        "ppt/slideLayouts/slideLayout12.xml",
    ]
    assert [s["layout"]["name"] for s in slides] == ["Blank", "Blank"]
    surface_texts = [
        run["text"]
        for s in slides
        for sh in s["shapes"]
        for para in sh.get("paragraphs", [])
        for run in para.get("runs", [])
    ]
    assert "Master A slide" in surface_texts
    assert "Master B slide" in surface_texts