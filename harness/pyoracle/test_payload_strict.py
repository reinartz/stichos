# SPDX-License-Identifier: MIT OR Apache-2.0
"""Wave E1-b payload-strictness oracle: one probe per format family (docx /
xlsx / pptx) through the real `stichos apply` CLI — the recorded
misspelled-key refusals (reports 04 §5.1, 05 §4.2, 06 N3) plus a valid-op
regression proving the unaffected path still applies and lands (python-lib
read-back).

The CLI `apply` verb and the MCP `apply_patch` tool share the single
strict-parse site (`apply_tool::apply_patch` → `parse_ops_strict`), so this
oracle covers both surfaces' payload validation.

NOTE: exit codes are task E3's scope — these tests never assert them.
"""

import json
import os
import pathlib
import subprocess

import pytest

try:
    import docx
except ImportError:  # pragma: no cover
    docx = None

try:
    import openpyxl
except ImportError:  # pragma: no cover
    openpyxl = None

try:
    import pptx
    from pptx import Presentation
    from pptx.util import Emu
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


def _apply(src, ops, out):
    """Run `stichos apply --json`; return the parsed envelope (never asserts
    the exit code — E3's scope)."""
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True, text=True,
    )
    envelope = json.loads(proc.stdout)
    return envelope, proc


def _assert_refusal(envelope, op_variant, bad_keys, out):
    assert envelope["accepted"] is False, envelope
    assert envelope["success"] is False, envelope
    assert envelope["output_path"] is None, envelope
    messages = [d["message"] for d in envelope["diagnostics"]
                if d["code"] == "GP-E-012"]
    assert messages, f"a GP-E-012 diagnostic must exist: {envelope}"
    for key in bad_keys:
        assert any(key in m and op_variant in m for m in messages), \
            f"GP-E-012 must name both '{key}' and '{op_variant}': {messages}"
    assert not pathlib.Path(out).exists(), "a refused batch must not write output"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_payload_strict_docx_probe_and_regression(tmp_path):
    # Report 04 §5.1 probe: an unknown key on `docx_add_table` refuses.  The
    # original probe key was `style` — G5/D3 made `style` a REAL field of
    # docx_add_table (→ <w:tblStyle>), so the probe moves to `table_style`,
    # which stays genuinely unknown.
    src = tmp_path / "in.docx"
    d = docx.Document()
    d.add_paragraph("Base paragraph")
    d.save(src)

    out = tmp_path / "out.docx"
    envelope, _ = _apply(src, [
        {"op": "docx_add_table", "anchor": "para:0", "rows": 2, "cols": 2,
         "table_style": "Table Grid"},
    ], out)
    _assert_refusal(envelope, "docx_add_table", ["table_style"], out)

    # Regression: the valid path is unaffected — docx_add_paragraph with the
    # REAL fields applies and python-docx reads the change back.
    out2 = tmp_path / "out2.docx"
    envelope, _ = _apply(src, [
        {"op": "docx_add_paragraph", "anchor": "para:0",
         "content": "E1 payload-strict paragraph"},
    ], out2)
    assert envelope["accepted"] is True, envelope
    read_back = docx.Document(str(out2))
    assert any(p.text == "E1 payload-strict paragraph"
               for p in read_back.paragraphs)


@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_payload_strict_xlsx_probe_and_regression(tmp_path):
    # Report 05 §4.2 probe: `numfmt` is not a field of `set_cell_style`
    # (the correct field is `number_format`).
    src = tmp_path / "in.xlsx"
    wb = openpyxl.Workbook()
    wb.active["A1"] = "base"
    wb.save(src)

    out = tmp_path / "out.xlsx"
    envelope, _ = _apply(src, [
        {"op": "set_cell_style", "cell_ref": "B2", "numfmt": "0.00"},
    ], out)
    _assert_refusal(envelope, "set_cell_style", ["numfmt"], out)

    # Regression: the valid path is unaffected — set_cell_value applies and
    # openpyxl reads the change back.
    out2 = tmp_path / "out2.xlsx"
    envelope, _ = _apply(src, [
        {"op": "set_cell_value", "cell": "A1", "value": "E1-OK"},
    ], out2)
    assert envelope["accepted"] is True, envelope
    read_back = openpyxl.load_workbook(str(out2))
    assert read_back.active["A1"].value == "E1-OK"


@pytest.mark.skipif(pptx is None, reason="python-pptx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_payload_strict_pptx_probe_and_regression(tmp_path):
    # Report 06 N3 probe: `widht_pt` is not a field of `pptx_add_shape`
    # (the correct field is `width_pt`).
    src = tmp_path / "in.pptx"
    prs = Presentation()
    prs.slides.add_slide(prs.slide_layouts[5])
    prs.save(src)

    out = tmp_path / "out.pptx"
    envelope, _ = _apply(src, [
        {"op": "pptx_add_shape", "slide_id": "0", "kind": "textbox",
         "text": "T", "widht_pt": 200},
    ], out)
    _assert_refusal(envelope, "pptx_add_shape", ["widht_pt"], out)

    # Regression: the valid path is unaffected — pptx_add_shape with the
    # REAL `width_pt` applies; python-pptx reads the shape AND the geometry
    # back (the typo'd key is gone, the correct one lands).
    out2 = tmp_path / "out2.pptx"
    envelope, _ = _apply(src, [
        {"op": "pptx_add_shape", "slide_id": "0", "kind": "textbox",
         "text": "E1 shape", "width_pt": 200, "height_pt": 40},
    ], out2)
    assert envelope["accepted"] is True, envelope
    read_back = Presentation(str(out2))
    shapes = [sh for sh in read_back.slides[0].shapes
              if getattr(getattr(sh, "text_frame", None), "text", None) == "E1 shape"]
    assert shapes, "the added shape must be readable"
    assert shapes[0].width == Emu(200 * 12700)
