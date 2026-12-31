# SPDX-License-Identifier: MIT OR Apache-2.0
"""F2 read-surface oracle: the xlsx read remainder — cell data types
(`data_type` + `typed_value`) and the sheet-level `auto_filter` criteria
block on `surface.xlsx` — cross-checked against openpyxl's own read-back
(the read-side parity target, openpyxl 3.1.5).

Covers the F2 acceptance rows (reverify-workplan §4 Wave F / §3.3 X4):
- datetime cells (real `datetime.datetime` / `datetime.date` assignments)
  surface `data_type: "d"` + an ISO 8601 `typed_value` equal to openpyxl's
  `cell.value.isoformat()` (openpyxl reads these back as `data_type == 'd'`
  + `is_date == True` — the mapping matches exactly);
- boolean cells surface `data_type: "b"` + a real JSON bool `typed_value`
  equal to openpyxl's `cell.value`;
- an error cell (patched to `t="e"` after the openpyxl save — openpyxl
  cannot author one) surfaces `data_type: "e"` with the error text;
- a formula cell surfaces `data_type: "f"` (openpyxl: the `<f>` child wins);
- strings / plain numbers surface `s` / `n` (openpyxl folds inlineStr and
  str to `s`, exactly like the mapping);
- `<workbookPr date1904>` switches the serial epoch — the same datetime
  resolves under the 1904 calendar in both readers;
- an autofilter with multi-select `<filters>`-wrapper criteria (openpyxl
  `add_filter_column`) surfaces as `auto_filter {ref_range, filter_columns
  [{col, filters [{val1}]}]}` — cross-checked against openpyxl's
  `ws.auto_filter` read-back.

Honest scope: `customFilters` / `top10` are not claimed by any fixture here
(they were unparsed at F2 — Wave G4 added the parse + surface projection;
see test_read_surface_g4.py).

stdlib-only plus openpyxl (odfpy banned GPLv2; no new deps).
"""

import datetime
import json
import os
import pathlib
import re
import subprocess
import zipfile

import pytest

try:
    import openpyxl
    from openpyxl.utils.datetime import CALENDAR_MAC_1904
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


def _cell(sheet, ref):
    for row in sheet["rows"]:
        for cell in row["cells"]:
            if cell.get("ref") == ref:
                return cell
    raise AssertionError(f"cell {ref} not on the surface")


def _patch_cell_to_error(path, ref, error_text="#DIV/0!"):
    """Rewrite one cell of the saved workbook to `t="e"` — openpyxl cannot
    author an error cell, so the fixture is patched post-save (the same
    hand-built-fixture discipline as the B3 SST-rich-run oracle)."""
    with zipfile.ZipFile(path) as z:
        items = {n: z.read(n) for n in z.namelist()}
    xml = items["xl/worksheets/sheet1.xml"].decode()
    patched = re.sub(
        rf'<c r="{ref}"[^>]*>.*?</c>',
        f'<c r="{ref}" t="e"><v>{error_text}</v></c>',
        xml,
        count=1,
        flags=re.S,
    )
    assert patched != xml, f"cell {ref} not found in sheet1.xml"
    items["xl/worksheets/sheet1.xml"] = patched.encode()
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for n, d in items.items():
            z.writestr(n, d)


# ---------------------------------------------------------------------------
# cell data types
# ---------------------------------------------------------------------------


@requires
def test_cell_data_types_read_back(tmp_path):
    path = tmp_path / "data_types.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = datetime.datetime(2023, 3, 15, 12, 0)  # → custom numFmt 164
    ws["A2"] = datetime.date(2023, 1, 1)  # → "yyyy-mm-dd"
    ws["A3"] = True
    ws["A4"] = "err"  # patched to t="e" below (openpyxl cannot author one)
    ws["A5"] = "=1+2"  # formula cell
    ws["B1"] = "apple"  # shared string
    ws["C1"] = 42  # plain number
    wb.save(path)
    _patch_cell_to_error(path, "A4")

    result = _inspect(path)
    sheet = _sheet(result)

    # Ground truth: openpyxl's own read-back.
    wb2 = openpyxl.load_workbook(path)
    ws2 = wb2["Data"]

    for ref in ("A1", "A2", "A3", "A4", "A5", "B1", "C1"):
        oracle = ws2[ref]
        surface = _cell(sheet, ref)
        # openpyxl 3.1.5 reads date cells back as data_type 'd' — the
        # stichos mapping matches exactly (no folding needed on this path).
        assert surface["data_type"] == oracle.data_type, (
            f"{ref}: surface {surface.get('data_type')} != openpyxl {oracle.data_type}"
        )
        # is_date cross-check: 'd' on the surface ⟺ is_date on the oracle.
        assert (surface["data_type"] == "d") == oracle.is_date, ref

    # Datetimes: typed_value == openpyxl's value.isoformat(); the raw
    # serial stays in `value` (honest raw-cache semantics, B3 §9.5).
    for ref in ("A1", "A2"):
        oracle = ws2[ref]
        surface = _cell(sheet, ref)
        assert surface["typed_value"] == oracle.value.isoformat(), ref
        assert surface["value"] is not None, f"{ref} must keep the raw serial"

    # Bools: a real JSON bool equal to openpyxl's value.
    assert _cell(sheet, "A3")["typed_value"] is True
    assert ws2["A3"].value is True

    # Error cell: data_type 'e', the error text as the value.
    err = _cell(sheet, "A4")
    assert err["data_type"] == "e"
    assert err["value"] == ws2["A4"].value == "#DIV/0!"
    assert "typed_value" not in err

    # Formula cell: the <f> child wins (openpyxl parity).
    formula_cell = _cell(sheet, "A5")
    assert formula_cell["data_type"] == "f"
    assert formula_cell["formula"] == "1+2"
    assert ws2["A5"].data_type == "f"

    # Strings / numbers.
    assert _cell(sheet, "B1")["data_type"] == "s"
    assert _cell(sheet, "B1")["value"] == ws2["B1"].value == "apple"
    assert _cell(sheet, "C1")["data_type"] == "n"
    assert "typed_value" not in _cell(sheet, "C1")


@requires
def test_date1904_switches_epoch(tmp_path):
    path = tmp_path / "date1904.xlsx"
    wb = openpyxl.Workbook()
    wb.epoch = CALENDAR_MAC_1904  # → <workbookPr date1904="1"/>
    ws = wb.active
    ws["A1"] = datetime.datetime(2027, 3, 16, 12, 0)
    wb.save(path)

    # The fixture must actually carry the flag, or the test proves nothing.
    with zipfile.ZipFile(path) as z:
        workbook_xml = z.read("xl/workbook.xml").decode()
    assert 'date1904="1"' in workbook_xml

    result = _inspect(path)
    sheet = _sheet(result)
    oracle = openpyxl.load_workbook(path).active["A1"]
    assert oracle.data_type == "d"
    surface = _cell(sheet, "A1")
    assert surface["data_type"] == "d"
    assert surface["typed_value"] == oracle.value.isoformat()
    # Under the 1900 epoch the same serial would read as 2023 — the 1904
    # calendar is what makes 2027-03-16 the honest resolution.
    assert surface["typed_value"].startswith("2027-")


# ---------------------------------------------------------------------------
# autofilter criteria
# ---------------------------------------------------------------------------


@requires
def test_autofilter_criteria_read_back(tmp_path):
    path = tmp_path / "autofilter.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Data"
    ws["A1"] = "fruit"
    ws["B1"] = "count"
    ws["A2"] = "apple"
    ws["B2"] = 30
    ws.auto_filter.ref = "A1:B2"
    # Multi-select criteria — openpyxl's native <filters>-wrapper layout.
    ws.auto_filter.add_filter_column(0, ["apple", "banana"])
    ws.auto_filter.add_filter_column(1, ["30"])
    wb.save(path)

    result = _inspect(path)
    sheet = _sheet(result)

    af = sheet.get("auto_filter")
    assert af is not None, "surface.xlsx must carry the auto_filter block"
    assert af["ref_range"] == ws.auto_filter.ref

    oracle_cols = list(ws.auto_filter.filterColumn)
    surface_cols = af["filter_columns"]
    assert len(surface_cols) == len(oracle_cols), (
        f"{len(surface_cols)} surface columns vs {len(oracle_cols)} openpyxl"
    )
    for o_col, s_col in zip(oracle_cols, surface_cols):
        assert s_col["col"] == o_col.colId
        # openpyxl 3.1.5: fc.filters.filter is the <filter> value list
        # (plain strings for the add_filter_column model).
        oracle_vals = [
            v if isinstance(v, str) else v.val for v in (o_col.filters.filter if o_col.filters else [])
        ]
        surface_vals = [f.get("val1") for f in s_col["filters"]]
        assert sorted(map(str, surface_vals)) == sorted(map(str, oracle_vals)), (
            f"colId {o_col.colId}: {surface_vals} vs {oracle_vals}"
        )
        # Emit-what-is-set: the add_filter_column model carries no operator.
        for f in s_col["filters"]:
            assert "operator" not in f


@requires
def test_sheet_without_autofilter_emits_no_key(tmp_path):
    path = tmp_path / "plain.xlsx"
    wb = openpyxl.Workbook()
    ws = wb.active
    ws["A1"] = "plain"
    wb.save(path)

    result = _inspect(path)
    sheet = _sheet(result)
    assert "auto_filter" not in sheet, (
        "a sheet without <autoFilter> must not emit the key (emit-what-is-set)"
    )