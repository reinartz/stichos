# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tranche B final items (workplan 2026-12-30 B5/B6/B8) — live oracles
against the parity library and the native gate:

B5 — table-level props.  `docx_set_table_props` writes `w:tblPr` children
   (`w:jc`, `w:tblLayout`, `w:bidiVisual`) at their ECMA-376 CT_TblPr slots
   via the shared `tblpr_set_child` router, with the exact python-docx 1.2.0
   wire forms (verified live: CENTER→"center", autofit False→"fixed",
   RTL→the BARE `<w:bidiVisual/>`, LTR→`<w:bidiVisual w:val="0"/>`).
   python-docx `Table.alignment` / `Table.autofit` /
   `Table.table_direction` (the `bidiVisual.val` bool view) are the
   read-back ground truth.  Values outside the WD_TABLE_ALIGNMENT /
   WD_TABLE_DIRECTION vocabularies refuse OOX-E-089.

B6 — nested tables.  `docx_add_nested_table` (the `_Cell.add_table`
   surface) appends a real `w:tbl` inside the target `w:tc` followed by a
   bare trailing paragraph (the python-docx serialization
   `</w:tbl><w:p/></w:tc>`); the outer grid survives.  python-docx
   `cell.tables` (len, row/col counts, cell texts) is the read-back ground
   truth.  The nested table is addressable afterwards: the whole-tree
   `table:1` ordinal AND the reader's `id-…` both resolve it (the B6
   whole-tree addressing).  A nested-in-nested target refuses OOX-E-106;
   an out-of-range cell refuses OOX-E-002; an unknown table refuses
   OOX-E-081.

B8 — rich comment content.  `docx_add_comment{runs}` mirrors the
   `docx_set_table_cell{runs}` RichRun shape: a non-empty runs list
   REPLACES `text` (the documented set_table_cell precedence rule); an
   empty runs list refuses OOX-E-101 (the same class).  python-docx 1.2.0
   exposes the comment's PLAIN text only (`Comment.text` — the run
   concatenation), so the formatting read-back ground truth is the
   comments-part XML; the oracle asserts BOTH.

Fixtures are python-docx authored; the read-back ground truth is the parity
library's own parsed state (plus ET-level XML assertions where the library
has no API).  stdlib only plus python-docx (odfpy banned GPLv2; no new deps).
"""

import json
import os
import pathlib
import subprocess
import xml.etree.ElementTree as ET
import zipfile

import pytest

try:
    import docx
    from docx.enum.table import WD_TABLE_ALIGNMENT
except ImportError:  # pragma: no cover
    docx = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent

W_NS = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"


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

requires = pytest.mark.skipif(
    docx is None or STICHOS is None,
    reason="python-docx / stichos binary not available",
)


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


def _apply_expect_reject(src, ops, out, code):
    """The honest-rejection half: exit 1 (Wave E3), the envelope carries
    accepted=false + the code, and no output file is written (INV-2)."""
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True, text=True,
    )
    assert proc.returncode == 1, \
        f"a refused apply must exit 1 (Wave E3), got {proc.returncode}: {proc.stderr}"
    result = json.loads(proc.stdout)
    assert result.get("accepted") is False, result
    codes = [d.get("code") for d in result.get("diagnostics") or []]
    assert code in codes, result.get("diagnostics")
    assert not out.exists(), "rejected apply must not write an output file"
    return result


def _validate_ok(path):
    """Cross-check the native gate: `stichos validate` must report no ERRORS."""
    proc = subprocess.run(
        [str(STICHOS), "validate", str(path), "-j"],
        capture_output=True, text=True,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    assert data.get("ok") is True, data
    assert data.get("error_count") == 0, data


def _base_docx_with_table(path):
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    tbl = d.add_table(rows=2, cols=2)
    tbl.cell(0, 0).text = "A"
    tbl.cell(0, 1).text = "B"
    tbl.cell(1, 0).text = "1"
    tbl.cell(1, 1).text = "2"
    d.save(path)


def _tblpr(xml):
    """The `<w:tblPr>` substring of the FIRST table in document.xml."""
    start = xml.find("<w:tblPr>")
    end = xml.find("</w:tblPr>") + len("</w:tblPr>")
    return xml[start:end]


# ---------------------------------------------------------------------------
# B5 — Table.alignment / autofit / table_direction
# ---------------------------------------------------------------------------


@requires
def test_b5_table_props_readback_per_property(tmp_path):
    """B5: each property reads back through python-docx 1.2.0 from ONE op
    (the python-docx `Table.alignment` enum view, the `Table.autofit` bool
    and the `Table.table_direction` bidiVisual bool view).  Each of the
    three WD_TABLE_ALIGNMENT spellings and both direction spellings is
    exercised; the emitted children sit in ECMA CT_TblPr order."""
    base = tmp_path / "b5_base.docx"
    _base_docx_with_table(base)
    out = tmp_path / "b5_out.docx"
    _apply(base, [{
        "op": "docx_set_table_props",
        "table": "table:0",
        "alignment": "center",
        "autofit": False,
        "table_direction": "rtl",
    }], out)
    _validate_ok(out)
    d = docx.Document(out)
    t = d.tables[0]
    assert t.alignment == WD_TABLE_ALIGNMENT.CENTER, t.alignment
    assert t.autofit is False, t.autofit
    assert t.table_direction is True, t.table_direction
    # Byte-level: bidiVisual < tblW < jc < tblLayout (the python-docx
    # order for the same triple, verified live).
    with zipfile.ZipFile(out) as z:
        xml = z.read("word/document.xml").decode()
    pr = _tblpr(xml)
    pos = [pr.find("<w:" + n) for n in ("bidiVisual", "tblW", "jc", "tblLayout")]
    assert all(p >= 0 for p in pos), pr
    assert pos == sorted(pos), pr
    assert "<w:bidiVisual/>" in pr, "RTL writes the bare element"
    assert '<w:jc w:val="center"/>' in pr, pr
    assert '<w:tblLayout w:type="fixed"/>' in pr, pr

    # LEFT + autofit True + LTR: the other spellings of the same fields.
    out2 = tmp_path / "b5_out2.docx"
    _apply(out, [{
        "op": "docx_set_table_props",
        "table": "table:0",
        "alignment": "left",
        "autofit": True,
        "table_direction": "ltr",
    }], out2)
    d2 = docx.Document(out2)
    t2 = d2.tables[0]
    assert t2.alignment == WD_TABLE_ALIGNMENT.LEFT, t2.alignment
    assert t2.autofit is True, t2.autofit
    assert t2.table_direction is False, t2.table_direction
    with zipfile.ZipFile(out2) as z:
        pr2 = _tblpr(z.read("word/document.xml").decode())
    assert '<w:bidiVisual w:val="0"/>' in pr2, pr2
    assert '<w:tblLayout w:type="autofit"/>' in pr2, pr2
    # In-place upsert: never duplicated.
    for needle in ("<w:bidiVisual", "<w:jc", "<w:tblLayout"):
        assert pr2.count(needle) == 1, pr2

    # RIGHT alone (merge semantics: the untouched fields stay).
    out3 = tmp_path / "b5_out3.docx"
    _apply(out2, [{
        "op": "docx_set_table_props",
        "table": "table:0",
        "alignment": "right",
    }], out3)
    d3 = docx.Document(out3)
    t3 = d3.tables[0]
    assert t3.alignment == WD_TABLE_ALIGNMENT.RIGHT, t3.alignment
    assert t3.autofit is True, "an absent field stays untouched"
    assert t3.table_direction is False, "an absent field stays untouched"


@requires
def test_b5_table_props_refusals(tmp_path):
    """B5 honesty: values outside the WD_TABLE_ALIGNMENT /
    WD_TABLE_DIRECTION vocabularies refuse OOX-E-089 pre-mutation (exit 1,
    accepted=false, no output file — INV-2); an unknown table refuses
    OOX-E-081."""
    base = tmp_path / "b5r_base.docx"
    _base_docx_with_table(base)
    for ops in (
        [{"op": "docx_set_table_props", "table": "table:0", "alignment": "justify"}],
        [{"op": "docx_set_table_props", "table": "table:0", "alignment": "start"}],
        [{"op": "docx_set_table_props", "table": "table:0", "table_direction": "bogus"}],
        [{"op": "docx_set_table_props", "table": "table:0", "table_direction": "rtltext"}],
        [{"op": "docx_set_table_props", "table": "table:9", "alignment": "center"}],
    ):
        out = tmp_path / "b5r_out.docx"
        code = "OOX-E-081" if "table:9" in ops[0]["table"] else "OOX-E-089"
        _apply_expect_reject(base, ops, out, code)


# ---------------------------------------------------------------------------
# B6 — nested tables
# ---------------------------------------------------------------------------


@requires
def test_b6_nested_table_readback_and_edit(tmp_path):
    """B6: python-docx 1.2.0 `cell.tables` read-back (len, row/col counts,
    cell texts), the outer grid intact, `stichos validate` green, and the
    round-trip edit of the nested table via BOTH addressing forms: the
    whole-tree `table:1` ordinal and the reader's `id-…` content-anchored
    id (from `inspect --ids`)."""
    base = tmp_path / "b6_base.docx"
    _base_docx_with_table(base)
    out = tmp_path / "b6_out.docx"
    _apply(base, [{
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
    # The outer grid survives (the corruption-risk contract: gridSpan/vMerge
    # untouched, the outer 2×2 reads back verbatim).
    assert len(t.rows) == 2 and len(t.columns) == 2
    assert t.cell(0, 0).text == "A" and t.cell(0, 1).text == "B"
    assert t.cell(1, 0).text == "1"
    assert t.cell(1, 1).text.startswith("2")
    # The nested table: 2×3, texts verbatim (the python-docx
    # `_Cell.add_table` view).
    cell = t.cell(1, 1)
    assert len(cell.tables) == 1, len(cell.tables)
    nt = cell.tables[0]
    assert len(nt.rows) == 2 and len(nt.columns) == 3
    assert nt.cell(0, 0).text == "n00" and nt.cell(1, 2).text == "n12"
    # The wire: table + bare trailing paragraph inside the tc, and TWO grids.
    with zipfile.ZipFile(out) as z:
        xml = z.read("word/document.xml").decode()
    assert "</w:tbl><w:p/></w:tc>" in xml
    assert xml.count("<w:tblGrid>") == 2
    assert "w:gridSpan" not in xml and "w:vMerge" not in xml

    # Round-trip edit #1: whole-tree ordinal (the B6 addressing).
    out2 = tmp_path / "b6_edit_ordinal.docx"
    _apply(out, [{
        "op": "docx_set_table_cell",
        "table": "table:1",
        "row": 0,
        "col": 0,
        "content": "EDITED BY ORDINAL",
    }], out2)
    _validate_ok(out2)
    d2 = docx.Document(out2)
    nt2 = d2.tables[0].cell(1, 1).tables[0]
    assert nt2.cell(0, 0).text == "EDITED BY ORDINAL"
    assert d2.tables[0].cell(0, 0).text == "A", "outer cells must not move"

    # Round-trip edit #2: the reader's content-anchored id (the B6
    # reader-id coverage contract — the nested table has its own id-…).  The
    # ids surface covers cell contents (the B6 discoverability fix), so the
    # nested table is the `table` entry whose path sits under a `cell`; the
    # in-cell paragraph is discoverable through the same contract.
    ids = subprocess.run(
        [str(STICHOS), "inspect", str(out2), "--ids", "-j"],
        capture_output=True, text=True, timeout=120,
    )
    assert ids.returncode == 0, ids.stderr
    data = json.loads(ids.stdout)
    entries = data.get("element_ids", [])
    nested_ids = [e["id"] for e in entries
                  if e.get("kind") == "table" and "/table/cell/" in e.get("path", "")]
    assert nested_ids, f"the nested table must be indexed: {data}"
    assert len(nested_ids) == 1, nested_ids
    assert any(e.get("kind") == "paragraph" and "/table/cell/" in e.get("path", "")
               for e in entries), entries
    out3 = tmp_path / "b6_edit_id.docx"
    _apply(out2, [{
        "op": "docx_set_table_cell",
        "table": nested_ids[0],
        "row": 0,
        "col": 1,
        "content": "EDITED BY ID",
    }], out3)
    _validate_ok(out3)
    d3 = docx.Document(out3)
    nt3 = d3.tables[0].cell(1, 1).tables[0]
    assert nt3.cell(0, 1).text == "EDITED BY ID"
    assert nt3.cell(0, 0).text == "EDITED BY ORDINAL", "the first edit survives"


@requires
def test_b6_nested_table_refusals(tmp_path):
    """B6 honesty: a nested-in-nested target refuses OOX-E-106 (the
    supported class is ONE nesting level); an out-of-range cell refuses
    OOX-E-002 (the set_table_cell sibling wording); an unknown table
    refuses OOX-E-081.  All refuse pre-mutation (exit 1, no output)."""
    base = tmp_path / "b6r_base.docx"
    _base_docx_with_table(base)
    one = tmp_path / "b6r_one.docx"
    _apply(base, [{
        "op": "docx_add_nested_table",
        "table": "table:0",
        "row": 0,
        "col": 0,
        "rows": 1,
        "cols": 1,
        "data": [["in"]],
    }], one)

    # Nested-in-nested: the whole-tree ordinal of the nested table is 1.
    out = tmp_path / "b6r_depth.docx"
    _apply_expect_reject(one, [{
        "op": "docx_add_nested_table",
        "table": "table:1",
        "row": 0,
        "col": 0,
        "rows": 1,
        "cols": 1,
    }], out, "OOX-E-106")

    # Out-of-range cell.
    out = tmp_path / "b6r_cell.docx"
    _apply_expect_reject(base, [{
        "op": "docx_add_nested_table",
        "table": "table:0",
        "row": 9,
        "col": 9,
        "rows": 1,
        "cols": 1,
    }], out, "OOX-E-002")

    # Unknown table.
    out = tmp_path / "b6r_table.docx"
    _apply_expect_reject(base, [{
        "op": "docx_add_nested_table",
        "table": "table:5",
        "row": 0,
        "col": 0,
        "rows": 1,
        "cols": 1,
    }], out, "OOX-E-081")

    # The one-level insert survives untouched by the refusals.
    d = docx.Document(one)
    assert d.tables[0].cell(0, 0).tables[0].cell(0, 0).text == "in"


# ---------------------------------------------------------------------------
# B8 — rich comment content
# ---------------------------------------------------------------------------


@requires
def test_b8_comment_runs_readback(tmp_path):
    """B8: python-docx 1.2.0 reads the rich comment — `Comment.text` is the
    run concatenation (the library exposes plain text only, verified: no
    per-run formatting API on `Comment`), so the FORMATTING ground truth is
    the comments-part XML: one `w:r` per run, `w:b`/`w:i`/`w:color` in the
    ECMA CT_RPr child order.  The runs payload REPLACES `text` (the
    set_table_cell precedence rule)."""
    base = tmp_path / "b8_base.docx"
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    d.save(base)
    out = tmp_path / "b8_out.docx"
    _apply(base, [{
        "op": "docx_add_comment",
        "anchor": "para:0",
        "text": "IGNORED",
        "author": "B8 Author",
        "initials": "B8",
        "runs": [
            {"text": "bold ", "bold": True, "color": "FF0000"},
            {"text": "italic", "italic": True},
        ],
    }], out)
    _validate_ok(out)
    # python-docx read-back: the comment body is the run concatenation.
    d = docx.Document(out)
    comments = list(d.comments) if hasattr(d, "comments") else []
    assert comments, "the comment must surface through python-docx"
    c = comments[0]
    assert c.text == "bold italic", repr(c.text)
    assert c.author == "B8 Author"
    # The formatting ground truth: the comments-part XML.
    with zipfile.ZipFile(out) as z:
        cxml = z.read("word/comments.xml").decode()
    root = ET.fromstring(cxml)
    comment = root.find(f"{W_NS}comment")
    runs = comment.findall(f"{W_NS}p/{W_NS}r")
    assert len(runs) == 2, "one w:r per run"
    rpr1 = runs[0].find(f"{W_NS}rPr")
    assert rpr1 is not None and rpr1.find(f"{W_NS}b") is not None
    color = rpr1.find(f"{W_NS}color")
    assert color is not None and color.get(f"{W_NS}val") == "FF0000"
    rpr2 = runs[1].find(f"{W_NS}rPr")
    assert rpr2 is not None and rpr2.find(f"{W_NS}i") is not None
    # ECMA CT_RPr child order inside run 1: b < color.
    kids = [ch.tag for ch in rpr1]
    assert kids.index(f"{W_NS}b") < kids.index(f"{W_NS}color"), kids
    # The runs replaced the plain text (never duplicated).
    assert ">IGNORED<" not in cxml, "runs must replace text"


@requires
def test_b8_comment_empty_runs_refuses(tmp_path):
    """B8 honesty: an empty runs list refuses OOX-E-101 (the G5/D4
    docx_set_table_cell class), exit 1, accepted=false, no output file."""
    base = tmp_path / "b8r_base.docx"
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    d.save(base)
    out = tmp_path / "b8r_out.docx"
    _apply_expect_reject(base, [{
        "op": "docx_add_comment",
        "anchor": "para:0",
        "text": "plain",
        "runs": [],
    }], out, "OOX-E-101")
