# SPDX-License-Identifier: MIT OR Apache-2.0
"""Tranche B smalls (workplan 2026-12-30 items B2/B3/B4/B7) — live oracles
against the parity libraries and the native gate:

B2 — tcPr child order.  `docx_set_cell_props` writes `tcW`, `shd`, `tcMar`,
   `vAlign` through the shared `tcpr_set_child` slot router, so a multi-prop
   write lands in the ECMA-376 CT_TcPrBase sequence (tcW < shd < tcMar <
   textDirection < tcFitText < vAlign) instead of append order.  The oracle
   asserts the byte-level child order of the first `w:tcPr` in the apply
   output, reads `cell.width` / `cell.vertical_alignment` back through
   python-docx 1.2.0, and cross-checks `stichos validate`.

B3 — docx footnote READ surfacing.  `inspect --detail full` carries a
   `surface.docx.footnotes[]` block (id/note_id/type/text, complete and
   unpaginated).  python-docx 1.2.0 has NO footnotes API (no
   `docx.footnotes` module, no `FootnotesPart`), so the parity ground truth
   for this surface IS the fixture's `word/footnotes.xml` — the oracle
   extracts every `w:footnote` entry with ElementTree and requires the
   surfaced (note_id, type, text) triples to match the XML exactly
   (`type` = raw `w:type`, defaulting to `"footnote"`).

B4 — comment `date` op field.  `docx_add_comment` accepts an ISO-8601
   `date`; python-docx 1.2.0 `Comment.timestamp` (CT_Comment.date) is the
   read-back ground truth.  The documented deterministic default is
   2026-01-01T00:00:00Z; an invalid value refuses OOX-E-089 pre-mutation.

B7 — `ParagraphFormat.tab_stops` + run tab text.  `docx_set_para_props`
   `tab_stops` writes `w:tabs/w:tab` (pos in POINTS ×20 → twips, ST_TabJc
   alignment, omitted → "left" per python-docx WD_TAB_ALIGNMENT.LEFT); a
   non-empty list REPLACES the paragraph's whole `w:tabs` (set-valued, the
   runs-payload precedent).  python-docx `TabStop.position`/`.alignment`
   are the read-back ground truth.  A literal '\t' in run text becomes a
   `<w:tab/>` element (never a raw tab byte in `w:t`) and python-docx
   `Run.text` maps it back to '\t'.  An alignment outside the ECMA
   ST_TabJc enumeration refuses OOX-E-089.

Fixtures are python-docx authored (except the B3 corpus fixture); the
read-back ground truth is the parity library's own parsed state.  stdlib
only plus python-docx (odfpy banned GPLv2; no new deps).
"""

import json
import os
import pathlib
import shutil
import subprocess
import xml.etree.ElementTree as ET
import zipfile

import pytest

try:
    import docx
    from docx.enum.text import WD_TAB_ALIGNMENT
    from docx.enum.table import WD_CELL_VERTICAL_ALIGNMENT
    from docx.shared import Inches
except ImportError:  # pragma: no cover
    docx = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent

FOOTNOTES_FIXTURE = REPO_ROOT / "corpus" / "blobs" / "footnotes-endnotes-docx-001.docx"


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

needs_binary = pytest.mark.skipif(STICHOS is None, reason="stichos binary not found")

W_NS = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"


def requires(lib):
    """Stack the two skip conditions (library missing / stichos not built)."""
    def deco(fn):
        fn = pytest.mark.skipif(lib is None, reason="parity library not installed")(fn)
        fn = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)
        return fn
    return deco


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


# ---------------------------------------------------------------------------
# B2 — tcPr child order
# ---------------------------------------------------------------------------


@requires(docx)
def test_b2_set_cell_props_tcpr_order_readback(tmp_path):
    """B2: a multi-prop `docx_set_cell_props` lands tcW/shd/tcMar/vAlign in
    ECMA CT_TcPrBase order (the pre-B2 bug appended vAlign before shd/tcMar);
    python-docx reads width + vertical_alignment back and `stichos validate`
    stays green."""
    base = tmp_path / "b2_base.docx"
    out = tmp_path / "b2_out.docx"
    _base_docx_with_table(base)
    _apply(base, [
        {"op": "docx_set_cell_props", "table": "table:0", "row": 0, "col": 0,
         "shading": "FFFF00", "valign": "center",
         "margin_top_pt": 4.0, "margin_bottom_pt": 4.0,
         "margin_left_pt": 6.0, "margin_right_pt": 6.0,
         "width_pt": 100.0},
    ], out)
    with zipfile.ZipFile(out) as z:
        root = ET.fromstring(z.read("word/document.xml"))
    tc = root.iter(W_NS + "tc").__next__()
    tcpr = tc.find(W_NS + "tcPr")
    assert tcpr is not None, "the op must write tcPr"
    got = [ch.tag.split("}")[1] for ch in tcpr]
    # ECMA-376 CT_TcPrBase (transitional) — tcW < shd < tcMar < vAlign.
    assert got == ["tcW", "shd", "tcMar", "vAlign"], got
    # python-docx read-back ground truth.
    d2 = docx.Document(out)
    cell = d2.tables[0].cell(0, 0)
    assert abs(cell.width.pt - 100.0) < 1e-3, cell.width.pt
    assert cell.vertical_alignment == WD_CELL_VERTICAL_ALIGNMENT.CENTER, (
        cell.vertical_alignment)
    _validate_ok(out)


# ---------------------------------------------------------------------------
# B3 — footnotes READ surfacing
# ---------------------------------------------------------------------------


@needs_binary
def test_b3_footnotes_surface_matches_fixture(tmp_path):
    """B3: the docx surface carries `footnotes[]`; the (note_id, type, text)
    triples match the fixture's word/footnotes.xml exactly.  python-docx
    1.2.0 has no footnotes API, so the fixture XML IS the parity ground
    truth for this oracle."""
    assert FOOTNOTES_FIXTURE.is_file(), FOOTNOTES_FIXTURE
    work = tmp_path / "footnotes-endnotes-docx-001.docx"
    shutil.copy(FOOTNOTES_FIXTURE, work)
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(work), "--detail", "full", "-j"],
        capture_output=True, text=True, timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    surfaced = data["surface"]["docx"]["footnotes"]
    # The fixture XML — every w:footnote entry, document order.
    with zipfile.ZipFile(FOOTNOTES_FIXTURE) as z:
        fx = ET.fromstring(z.read("word/footnotes.xml"))
    expect = []
    for fn in fx.findall(W_NS + "footnote"):
        expect.append((
            fn.get(W_NS + "id"),
            fn.get(W_NS + "type") or "footnote",
            "".join(t.text or "" for t in fn.iter(W_NS + "t")),
        ))
    got = [(e["note_id"], e["type"], e["text"]) for e in surfaced]
    assert got == expect, (got, expect)
    # The machinery rows are typed, the real notes are not.
    assert [e["type"] for e in surfaced] == [
        "separator", "continuationSeparator", "footnote", "footnote", "footnote",
    ]
    # Every entry carries its element id (the addressing key).
    assert all(e["id"] for e in surfaced), surfaced


# ---------------------------------------------------------------------------
# B4 — comment date
# ---------------------------------------------------------------------------


@requires(docx)
def test_b4_comment_date_readback_and_refusal(tmp_path):
    """B4: an explicit ISO-8601 `date` rides through to w:date (python-docx
    `Comment.timestamp` reads the datetime back); the omitted case keeps the
    documented deterministic default; an invalid value refuses OOX-E-089
    pre-mutation."""
    base = tmp_path / "b4_base.docx"
    out = tmp_path / "b4_out.docx"
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    d.save(base)
    _apply(base, [
        {"op": "docx_add_comment", "anchor": "para:0", "text": "dated",
         "author": "Oracle", "date": "2025-06-15T12:30:00Z"},
    ], out)
    c = list(docx.Document(out).comments)[0]
    ts = c.timestamp
    assert ts is not None, "python-docx must read the timestamp back"
    assert (ts.year, ts.month, ts.day, ts.hour, ts.minute) == (2025, 6, 15, 12, 30), ts
    # The default is the documented deterministic 2026-01-01T00:00:00Z.
    out2 = tmp_path / "b4_default.docx"
    _apply(base, [
        {"op": "docx_add_comment", "anchor": "para:0", "text": "default"},
    ], out2)
    ts = list(docx.Document(out2).comments)[0].timestamp
    assert ts is not None and (ts.year, ts.month, ts.day) == (2026, 1, 1), ts
    # Invalid value → honest refusal.
    _apply_expect_reject(base, [
        {"op": "docx_add_comment", "anchor": "para:0", "text": "bad",
         "date": "June 15"},
    ], tmp_path / "b4_bad.docx", "OOX-E-089")


# ---------------------------------------------------------------------------
# B7 — tab stops + run tab text
# ---------------------------------------------------------------------------


@requires(docx)
def test_b7_tab_stops_readback_and_refusal(tmp_path):
    """B7: supplied stops read back through python-docx
    `ParagraphFormat.tab_stops` (position.pt, WD_TAB_ALIGNMENT; omitted
    alignment → LEFT); a non-empty list REPLACES the paragraph's whole
    w:tabs; an alignment outside ECMA ST_TabJc refuses OOX-E-089."""
    base = tmp_path / "b7_base.docx"
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    d.save(base)
    out = tmp_path / "b7_tabs.docx"
    _apply(base, [
        {"op": "docx_set_para_props", "elem": "para:0",
         "tab_stops": [
             {"pos_pt": 72.0, "alignment": "center"},
             {"pos_pt": 144.5},
         ]},
    ], out)
    tabs = docx.Document(out).paragraphs[0].paragraph_format.tab_stops
    assert len(tabs) == 2, len(tabs)
    assert abs(tabs[0].position.pt - 72.0) < 1e-6, tabs[0].position.pt
    assert tabs[0].alignment == WD_TAB_ALIGNMENT.CENTER, tabs[0].alignment
    assert abs(tabs[1].position.pt - 144.5) < 1e-6, tabs[1].position.pt
    assert tabs[1].alignment == WD_TAB_ALIGNMENT.LEFT, tabs[1].alignment
    # Set-valued replacement: the paragraph's old stop goes away entirely.
    base2 = tmp_path / "b7_right_base.docx"
    d = docx.Document()
    p = d.add_paragraph("anchor paragraph")
    p.paragraph_format.tab_stops.add_tab_stop(Inches(0.5), WD_TAB_ALIGNMENT.RIGHT)
    d.save(base2)
    out2 = tmp_path / "b7_replaced.docx"
    _apply(base2, [
        {"op": "docx_set_para_props", "elem": "para:0",
         "tab_stops": [{"pos_pt": 36.0, "alignment": "decimal"}]},
    ], out2)
    tabs = docx.Document(out2).paragraphs[0].paragraph_format.tab_stops
    assert len(tabs) == 1, "the old stop must be replaced"
    assert abs(tabs[0].position.pt - 36.0) < 1e-6, tabs[0].position.pt
    assert tabs[0].alignment == WD_TAB_ALIGNMENT.DECIMAL, tabs[0].alignment
    # ECMA ST_TabJc is a closed enumeration — python-docx has no
    # `justified` tab alignment, and stichos must not coerce one either.
    _apply_expect_reject(base, [
        {"op": "docx_set_para_props", "elem": "para:0",
         "tab_stops": [{"pos_pt": 72.0, "alignment": "justified"}]},
    ], tmp_path / "b7_bad.docx", "OOX-E-089")


@requires(docx)
def test_b7_run_tab_roundtrip(tmp_path):
    """B7: a literal '\t' in run text becomes a `<w:tab/>` element (the
    ECMA CT_Run content wire form, python-docx `Run.add_tab` parity) —
    never a raw tab byte inside w:t — and python-docx maps it back to
    '\t' in Run.text."""
    base = tmp_path / "b7_rt_base.docx"
    out = tmp_path / "b7_rt_out.docx"
    d = docx.Document()
    d.add_paragraph("anchor paragraph")
    d.save(base)
    _apply(base, [
        {"op": "docx_add_paragraph", "anchor": "para:0", "content": "",
         "runs": [{"text": "a\tb\tc"}]},
    ], out)
    with zipfile.ZipFile(out) as z:
        xml = z.read("word/document.xml").decode()
    assert "\t" not in xml, "no raw tab byte may reach the wire"
    assert "<w:tab/>" in xml, "the tab must be a w:tab element"
    texts = [p.text for p in docx.Document(out).paragraphs]
    assert "a\tb\tc" in texts, texts
    _validate_ok(out)
