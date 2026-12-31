# SPDX-License-Identifier: MIT OR Apache-2.0
"""G5 (Wave G) write-path oracle — the D3/D4 acceptance rows plus the
Wave-G-discovered carrier-guard defect, each read back through the parity
libraries (python-docx / python-pptx):

D3 (report 04 §4.3) — docx table styles:
- `docx_add_table{style}` writes `<w:tblStyle w:val="…"/>` (the python-docx
  `table.style=` wire form) and `table.style` reads the style back;
- `assign_style` on a TABLE target routes to the same `<w:tblStyle>` (the
  pre-G5 route wrote a paragraph-style attr onto the table);

G5b (2026-12-30) — the style VALUE now resolves against word/styles.xml at
write time: a `w:styleId` match is used verbatim, a style `w:name` match
(the python-docx NAME form, `"Table Grid"`) writes that style's styleId,
and anything else refuses OOX-E-103 (never a dangling reference —
python-docx silently reads a dangling id back as "Normal Table").  The
original D3 oracle only exercised the styleId form — the gap G5b closes.

D4 (report 04 §4.4) — rich cell sets + `replace_text.old` validation:
- `docx_set_table_cell{runs}` replaces the cell text with rich runs (the
  cell keeps its `tcPr`); an EMPTY `runs` list refuses OOX-E-101;
- `replace_text` validates a non-empty `old` for EQUALITY against the
  target's current text — a mismatch refuses GP-E-013 (exit 1, no output);
  a matching `old` applies; an empty `old` stays the unconditional-set
  form.  Covered for BOTH docx and pptx.

Wave-G defect — the non-text-carrier guard: a resolved target without a
text carrier (`w:commentRangeStart` matched by its physical `w:id`) refuses
OOX-E-100 instead of injecting schema-invalid raw text; the legitimate
empty-paragraph/run text-set branches keep working (positive control).

Fixtures are python-docx / python-pptx authored; the read-back ground truth
is the parity library's own parsed state.  stdlib-only plus the two libraries
(odfpy banned GPLv2; no new deps).
"""

import json
import os
import pathlib
import re
import subprocess
import zipfile

import pytest

try:
    import docx
except ImportError:  # pragma: no cover
    docx = None

try:
    import pptx
    from pptx import Presentation
    from pptx.util import Inches
except ImportError:  # pragma: no cover
    pptx = None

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


def requires(lib):
    """Stack the two skip conditions (library missing / stichos not built)."""
    def deco(fn):
        fn = pytest.mark.skipif(lib is None, reason="parity library not installed")(fn)
        fn = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)
        return fn
    return deco


def _base_docx(path, text="First paragraph", with_table=False):
    d = docx.Document()
    d.add_heading("Heading", 0)
    d.add_paragraph(text)
    if with_table:
        t = d.add_table(rows=2, cols=2)
        t.cell(0, 0).text = "A"
        t.cell(0, 1).text = "B"
        t.cell(1, 0).text = "1"
        t.cell(1, 1).text = "2"
    d.save(path)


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
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    assert data.get("ok") is True, data
    assert data.get("error_count") == 0, data
    errors = [d for d in data.get("diagnostics") or []
              if d.get("severity") == "error"]
    assert not errors, errors


def _document_xml(path):
    with zipfile.ZipFile(path) as z:
        return z.read("word/document.xml").decode()


# ---------------------------------------------------------------------------
# D3 — docx table styles
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_add_table_style_readback(tmp_path):
    """G5/D3: `docx_add_table{style}` writes `<w:tblStyle w:val="…"/>` — the
    python-docx `table.style=` wire form — and `table.style` reads the style
    back.  (Experiment-verified: python-docx resolves the built-in
    BabelFish name "TableGrid" → "Table Grid" even without a styles.xml
    definition.)"""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{
        "op": "docx_add_table", "anchor": "para:0", "rows": 2, "cols": 2,
        "style": "TableGrid",
    }], out)
    _validate_ok(out)
    # The wire form lands in the bytes, leading the tblPr (CT_TblPr order).
    dxml = _document_xml(out)
    pos = dxml.find('<w:tblStyle w:val="TableGrid"/>')
    assert pos != -1, f"tblStyle missing from document.xml: {dxml}"
    pr_open = dxml.rfind("<w:tblPr>", 0, pos)
    assert pr_open != -1 and pos - pr_open == len("<w:tblPr>"), \
        f"tblStyle must LEAD the tblPr: {dxml}"
    # python-docx reads the style back.
    d = docx.Document(out)
    assert len(d.tables) == 1
    assert d.tables[0].style is not None, "table.style must resolve"
    assert d.tables[0].style.name == "Table Grid"


@requires(docx)
def test_docx_add_table_style_name_readback(tmp_path):
    """G5b: the NAME wire form — python-docx's documented
    `table.style = "Table Grid"` form — resolves against the styles part:
    `docx_add_table{style}` writes the matching style's styleId (the pre-G5b
    writer copied the name verbatim, a dangling styleId python-docx silently
    read back as "Normal Table")."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    # The parity library's own styleId for the named style is the ground
    # truth the write must produce.
    expected_id = docx.Document(src).styles["Table Grid"].style_id
    _apply(src, [{
        "op": "docx_add_table", "anchor": "para:0", "rows": 2, "cols": 2,
        "style": "Table Grid",
    }], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert f'<w:tblStyle w:val="{expected_id}"/>' in dxml, \
        f"the name form must resolve to the style's styleId: {dxml}"
    d = docx.Document(out)
    assert len(d.tables) == 1
    assert d.tables[0].style is not None
    assert d.tables[0].style.name == "Table Grid"


@requires(docx)
def test_docx_assign_style_table_readback(tmp_path):
    """G5/D3: `assign_style` on a TABLE target routes to `<w:tblStyle>` (the
    pre-G5 route wrote a paragraph-style attr onto the table — python-docx
    never surfaced it as the table style)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{
        "op": "assign_style", "elem": "table:0", "style_id": "TableGrid",
    }], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert '<w:tblStyle w:val="TableGrid"/>' in dxml, \
        f"assign_style on a table must write tblStyle: {dxml}"
    d = docx.Document(out)
    assert d.tables[0].style is not None
    assert d.tables[0].style.name == "Table Grid"


# ---------------------------------------------------------------------------
# D4 — rich cell sets + replace_text old validation
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_set_table_cell_runs_readback(tmp_path):
    """G5/D4: `docx_set_table_cell{runs}` replaces the cell text with rich
    runs — python-docx reads the run texts and formatting back; the sibling
    cell is untouched."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply(src, [{
        "op": "docx_set_table_cell", "table": "table:0", "row": 0, "col": 0,
        "content": "ignored",
        "runs": [
            {"text": "Bold", "bold": True},
            {"text": " Plain"},
        ],
    }], out)
    _validate_ok(out)
    d = docx.Document(out)
    cell = d.tables[0].cell(0, 0)
    runs = cell.paragraphs[0].runs
    assert [r.text for r in runs] == ["Bold", " Plain"], \
        f"rich runs missing: {[r.text for r in runs]}"
    assert runs[0].bold is True
    assert not runs[1].bold
    # The sibling cell keeps its content.
    assert d.tables[0].cell(0, 1).text == "B"


@requires(docx)
def test_docx_set_table_cell_empty_runs_refuses(tmp_path):
    """G5/D4: an EMPTY `runs` list is a payload error — honest OOX-E-101
    refusal (exit 1, no output), never a silent fallback to `content`."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src, with_table=True)
    _apply_expect_reject(src, [{
        "op": "docx_set_table_cell", "table": "table:0", "row": 0, "col": 0,
        "content": "fallback", "runs": [],
    }], out, "OOX-E-101")


@requires(docx)
def test_docx_replace_text_old_validation(tmp_path):
    """G5/D4: `replace_text` validates a non-empty `old` for EQUALITY against
    the target's current text — a mismatch refuses GP-E-013 (exit 1, no
    output); a matching `old` applies; an empty `old` stays the
    unconditional-set form.  The pre-G5 route ignored `old` entirely, so a
    typo'd `old` silently destroyed the text."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)  # para:0 = the heading, para:1 = "First paragraph"

    # 1. Mismatch refuses — and writes nothing.
    _apply_expect_reject(src, [{
        "op": "replace_text", "elem": "para:1",
        "old": "First Paragraph",  # case typo — the actual text differs
        "new": "Destroyed",
    }], out, "GP-E-013")

    # 2. Matching old applies — python-docx reads the new text back.
    out2 = tmp_path / "match.docx"
    _apply(src, [{
        "op": "replace_text", "elem": "para:1",
        "old": "First paragraph",
        "new": "Replaced",
    }], out2)
    _validate_ok(out2)
    d = docx.Document(out2)
    assert d.paragraphs[1].text == "Replaced"
    assert d.paragraphs[0].text == "Heading"  # sibling untouched

    # 3. Empty old sets unconditionally (the documented form — the revision
    #    writer's diff-to-ops and the corpus sweeps rely on it).
    out3 = tmp_path / "empty.docx"
    _apply(src, [{
        "op": "replace_text", "elem": "para:1",
        "old": "",
        "new": "Unconditional",
    }], out3)
    d = docx.Document(out3)
    assert d.paragraphs[1].text == "Unconditional"


@requires(pptx)
def test_pptx_replace_text_old_validation(tmp_path):
    """G5/D4 (pptx): the same `old` validation on the pptx route — the
    current text is the reader's `a:t` concatenation for the resolved shape."""
    src, out = tmp_path / "in.pptx", tmp_path / "out.pptx"
    prs = Presentation()
    s0 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    tb = s0.shapes.add_textbox(Inches(1), Inches(1), Inches(2), Inches(0.5))
    tb.text_frame.text = "Base Box"
    prs.save(src)

    # The inspect-emitted surface id of the textbox (the workflow's own id
    # source — no hard-coded content hashes).
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(src), "--detail", "full", "--json"],
        capture_output=True, text=True, timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    shape_id = None
    for slide in data["surface"]["pptx"]["slides"]:
        if slide["index"] != 0:
            continue
        for sh in slide.get("shapes", []):
            if sh["id"].startswith("id-") and sh.get("kind", "").startswith("text"):
                shape_id = sh["id"]
                break
    assert shape_id, f"no textbox surface id emitted: {data.get('surface', {}).get('pptx')}"

    # 1. Mismatch refuses — exit 1, no output.
    _apply_expect_reject(src, [{
        "op": "replace_text", "elem": shape_id,
        "old": "Base Boo",  # typo — the actual text is "Base Box"
        "new": "Destroyed",
    }], out, "GP-E-013")

    # 2. Matching old applies — python-pptx reads the new text back.
    out2 = tmp_path / "match.pptx"
    _apply(src, [{
        "op": "replace_text", "elem": shape_id,
        "old": "Base Box",
        "new": "Replaced",
    }], out2)
    _validate_ok(out2)
    prs2 = Presentation(out2)
    assert prs2.slides[0].shapes[0].text_frame.text == "Replaced"

    # 3. Empty old sets unconditionally.
    out3 = tmp_path / "empty.pptx"
    _apply(src, [{
        "op": "replace_text", "elem": shape_id,
        "old": "",
        "new": "Unconditional",
    }], out3)
    prs3 = Presentation(out3)
    assert prs3.slides[0].shapes[0].text_frame.text == "Unconditional"


# ---------------------------------------------------------------------------
# Wave-G defect — the non-text-carrier guard
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_comment_range_start_refuses_no_raw_injection(tmp_path):
    """Wave-G defect: a resolved target WITHOUT a text carrier — a
    `w:commentRangeStart` matched by its physical `w:id` — must refuse
    OOX-E-100 (exit 1, no output) instead of injecting a schema-invalid raw
    text child.  The legitimate paragraph text-set still applies on the SAME
    document (positive control — the empty-paragraph/run-creation branches
    are preserved)."""
    src = tmp_path / "in.docx"
    d = docx.Document()
    p = d.add_paragraph("Commented paragraph")
    d.add_comment(p.runs[0], "a note", "Author", "AU")
    d.save(src)

    # The physical w:id of the commentRangeStart — the id shape inspect and
    # physical-id addressing resolve against.
    dxml = _document_xml(src)
    m = re.search(r'<w:commentRangeStart w:id="(\d+)"/>', dxml)
    assert m, f"no commentRangeStart in the fixture: {dxml}"
    crs_id = m.group(1)

    # REFUSAL: the carrier-less target refuses OOX-E-100, no output.
    _apply_expect_reject(src, [{
        "op": "replace_text", "elem": crs_id,
        "old": "",  # validation skipped — the CENTRAL guard is what fires
        "new": "CORRUPT",
    }], tmp_path / "refuse.docx", "OOX-E-100")

    # POSITIVE CONTROL: the paragraph text-set on the same document applies,
    # the output loads in python-docx, and the comment markers survive.
    out = tmp_path / "control.docx"
    _apply(src, [{
        "op": "replace_text", "elem": "para:0",
        "old": "",
        "new": "Clean",
    }], out)
    _validate_ok(out)
    d2 = docx.Document(out)
    assert d2.paragraphs[0].text == "Clean"
    out_dxml = _document_xml(out)
    assert "commentRangeStart" in out_dxml and "commentRangeEnd" in out_dxml, \
        f"the comment markers must survive: {out_dxml}"
    assert "CORRUPT" not in out_dxml