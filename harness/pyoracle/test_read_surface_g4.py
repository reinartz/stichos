# SPDX-License-Identifier: MIT OR Apache-2.0
"""G4 read-surface oracle (Wave G, finding X3): the `surface.xlsx`
`auto_filter` block's customFilters/top10 projection — cross-checked against
openpyxl 3.1.5's own read-back (the read-side parity target).

The fixtures are openpyxl-AUTHORED (the library natively models all three
criterion kinds — `add_filter_column`'s `<filters>` wrapper,
`FilterColumn(customFilters=CustomFilters(...))`, and
`FilterColumn(top10=Top10(...))`), so the ground truth is openpyxl's parsed
state on BOTH sides: the fixture build and the read-back.

Covers the G4 acceptance rows (reverify-workplan §4 Wave G / §3.3 X3):
- a `<customFilters and="1">` column surfaces
  `custom_filters[{operator, val}]` + `custom_filters_and: true`, equal to
  openpyxl's `fc.customFilters.customFilter` (operator, val) pairs and
  `fc.customFilters._and`;
- a `<customFilters>` without `@and` and a `<customFilter>` without
  `@operator` surface WITHOUT those keys (emit-what-is-set — the ECMA
  defaults apply, never fabricated);
- a `<top10 top="1" percent="0" val="2"/>` column surfaces
  `top10 {top, percent, val}` equal to openpyxl's `fc.top10` fields (the
  rank attribute is ECMA `@val`, never a "rank" field); a val-only
  `<top10 val="7"/>` surfaces just `val`;
- a `<filters>`-criteria column (the F2 layout) carries NO `custom_filters`
  / `custom_filters_and` / `top10` keys (emit-what-is-set);
- the raw XML of the openpyxl-authored fixture carries the operand elements
  (the fixture-build ground truth).

stdlib-only plus openpyxl (odfpy banned GPLv2; no new deps).
"""

import json
import os
import pathlib
import subprocess
import zipfile

import pytest

try:
    import openpyxl
    from openpyxl.worksheet.filters import (CustomFilter, CustomFilters,
                                            FilterColumn, Top10)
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


def _sheet(result):
    return result["surface"]["xlsx"]["sheets"][0]


@requires
def test_autofilter_customfilters_top10_surface(tmp_path):
    path = tmp_path / "autofilter_g4.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    for r, row in enumerate([["name", "score", "flag"],
                             ["a", 10, "x"], ["b", 20, "y"], ["c", 30, "z"]], 1):
        for c, v in enumerate(row, 1):
            ws.cell(r, c, v)
    ws.auto_filter.ref = "A1:C4"
    # col 0 — the F2 <filters> multi-select layout (control column).
    ws.auto_filter.add_filter_column(0, ["a", "c"])
    # col 1 — customFilters, AND-joined, two operated conditions.
    ws.auto_filter.filterColumn.append(
        FilterColumn(
            colId=1,
            customFilters=CustomFilters(
                _and=True,
                customFilter=[
                    CustomFilter(operator="greaterThan", val="5"),
                    CustomFilter(operator="lessThan", val="25"),
                ],
            ),
        )
    )
    # col 2 — top10, full operand except filterVal.
    ws.auto_filter.filterColumn.append(
        FilterColumn(colId=2, top10=Top10(top=True, percent=False, val=2))
    )
    wb.save(path)

    # Fixture-build ground truth: openpyxl wrote the operand elements.
    with zipfile.ZipFile(path) as z:
        sheet_xml = z.read("xl/worksheets/sheet1.xml").decode()
    assert "<customFilters" in sheet_xml
    assert "<top10" in sheet_xml

    # Openpyxl's parsed state — the read-back oracle.
    oracle = openpyxl.load_workbook(path)["Data"].auto_filter

    result = _inspect(path)
    sheet = _sheet(result)
    af = sheet.get("auto_filter")
    assert af is not None, "surface.xlsx must carry the auto_filter block"
    assert af["ref_range"] == oracle.ref

    surface_cols = {c["col"]: c for c in af["filter_columns"]}
    assert sorted(surface_cols) == sorted(fc.colId for fc in oracle.filterColumn)

    for o_col in oracle.filterColumn:
        s_col = surface_cols[o_col.colId]
        # Every column carries the (possibly empty) F2 filters list.
        assert isinstance(s_col["filters"], list)
        if o_col.filters is not None:
            # col 0 — the <filters> layout: NO G4 keys (emit-what-is-set).
            assert "custom_filters" not in s_col
            assert "custom_filters_and" not in s_col
            assert "top10" not in s_col
            oracle_vals = [
                v if isinstance(v, str) else v.val for v in o_col.filters.filter
            ]
            assert [f.get("val1") for f in s_col["filters"]] == [
                str(v) for v in oracle_vals
            ]
        if o_col.customFilters is not None:
            # customFilters: the surface equals openpyxl's parsed state.
            assert s_col["filters"] == [], (
                "a customFilters column carries no <filter> rules"
            )
            o_cf = o_col.customFilters
            assert s_col["custom_filters"] == [
                {"operator": c.operator, "val": c.val} for c in o_cf.customFilter
            ], (o_cf.customFilter, s_col)
            if o_cf._and is not None:
                assert s_col["custom_filters_and"] is o_cf._and
            else:
                assert "custom_filters_and" not in s_col
            assert "top10" not in s_col
        if o_col.top10 is not None:
            o_t = o_col.top10
            assert "custom_filters" not in s_col
            s_t = s_col["top10"]
            # Emit-what-is-set per field; `val` is the ECMA @val (the
            # top/bottom value), never a "rank" field.
            assert "rank" not in s_t
            if o_t.top is not None:
                assert s_t["top"] is o_t.top
            else:
                assert "top" not in s_t
            if o_t.percent is not None:
                assert s_t["percent"] is o_t.percent
            else:
                assert "percent" not in s_t
            if o_t.val is not None:
                assert s_t["val"] == o_t.val
            else:
                assert "val" not in s_t
            if o_t.filterVal is not None:
                assert s_t["filter_val"] == o_t.filterVal
            else:
                assert "filter_val" not in s_t


@requires
def test_autofilter_minimal_top10_surface(tmp_path):
    # A val-only <top10 val="7"/> — openpyxl-authored (Top10(val=7) leaves
    # top/percent/filterVal None → the attributes are omitted on save).
    path = tmp_path / "autofilter_min.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "x"
    ws.auto_filter.ref = "A1:B2"
    ws.auto_filter.filterColumn.append(FilterColumn(colId=1, top10=Top10(val=7)))
    wb.save(path)

    with zipfile.ZipFile(path) as z:
        sheet_xml = z.read("xl/worksheets/sheet1.xml").decode()
    assert "<top10 val=" in sheet_xml

    oracle = openpyxl.load_workbook(path)["Data"].auto_filter
    o_t = oracle.filterColumn[0].top10
    assert o_t.val == 7.0
    assert o_t.top is None and o_t.percent is None and o_t.filterVal is None

    result = _inspect(path)
    sheet = _sheet(result)
    s_t = sheet["auto_filter"]["filter_columns"][0]["top10"]
    assert s_t["val"] == 7.0
    assert "top" not in s_t
    assert "percent" not in s_t
    assert "filter_val" not in s_t