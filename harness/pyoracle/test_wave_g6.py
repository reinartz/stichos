# SPDX-License-Identifier: MIT OR Apache-2.0
"""G6 (Wave G) write-path oracle — the D4 run-prop extension, each group
read back through python-docx's own run API (the parity ground truth):

D4 (report 04 §4.4) — run-prop write coverage was 4/27 vs python-docx
`Font` ~30.  G6 lands four capability groups on the `set_run_props` op
(payload nested under `props`, top-level op keys unchanged):

- `strike`       → `<w:strike/>`            (`font.strike`)
- `highlight`    → `<w:highlight w:val="…"/>` (`font.highlight_color`;
                   the value is an ECMA ST_Highlight name — the
                   python-docx-compatible subset; an unknown value
                   refuses OOX-E-102)
- `vert_align`   → `<w:vertAlign w:val="superscript"|"subscript"/>`
                   (`font.superscript` / `font.subscript` — ONE field, the
                   CT_RPr schema choice; an unknown value refuses
                   OOX-E-102)
- `small_caps`   → `<w:smallCaps/>`         (`font.small_caps`)

Plus the rPr CHILD ORDER discipline (T8/G5 pattern): the written children
land at their CT_RPR schema slots (smallCaps < strike < highlight <
vertAlign), and the malformed-value refusals are honest (exit 1,
accepted=false, OOX-E-102, no output file — INV-2).

Fixtures are python-docx authored; the read-back ground truth is the
parity library's own parsed state.  stdlib-only plus python-docx (odfpy
banned GPLv2; no new deps).

FOLLOW-UP (the G6-reported rich-run ordering defect): the W3/G5 rich-run
emission path (`build_rich_run` — `docx_add_paragraph{runs}` and
`docx_set_table_cell{runs}`) and the legacy `set_style` op emitted their
rPr children in WRITE order (b, i, u, rFonts, sz, color / b, i, rFonts,
sz) — the C1 defect class.  The probes below pin the schema-ordered output
AND the python-docx read-back of every mapped property (the ordering fix
must not change WHAT is written, only WHERE).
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
    from docx.enum.text import WD_COLOR_INDEX
    from docx.shared import RGBColor
except ImportError:  # pragma: no cover
    docx = None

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


def _base_docx(path):
    d = docx.Document()
    d.add_heading("Heading", 0)
    d.add_paragraph("First paragraph")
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
        capture_output=True, text=True,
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


def _props(**over):
    """The `set_run_props` op payload — G6 fields nest under `props`
    (the top-level op keys stay `elem`/`props`; GP-E-012 is
    top-level-only by documented scope)."""
    props = {"bold": False, "italic": False}
    props.update(over)
    return {"op": "set_run_props", "elem": "run:1", "props": props}


# ---------------------------------------------------------------------------
# The four G6 capability groups — python-docx read-back
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_run_props_strike_readback(tmp_path):
    """G6/D4: `strike: true` writes `<w:strike/>`; python-docx reads
    `font.strike` back True (set-only semantics — like `bold`, an absent
    or false `strike` never writes an explicit `w:val="0"`)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(strike=True)], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert "<w:strike/>" in dxml, dxml
    d = docx.Document(out)  # D1: the output loads in python-docx
    run = d.paragraphs[1].runs[0]
    assert run.text == "First paragraph"
    assert run.font.strike is True
    # set-only: the pre-existing groups are untouched by a strike-only op
    assert run.font.bold is None


@requires(docx)
def test_docx_run_props_highlight_readback(tmp_path):
    """G6/D4: `highlight: "yellow"` writes `<w:highlight w:val="yellow"/>`
    (the ECMA ST_Highlight wire value python-docx itself emits);
    `font.highlight_color` reads it back as WD_COLOR_INDEX.YELLOW."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(highlight="yellow")], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert '<w:highlight w:val="yellow"/>' in dxml, dxml
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.highlight_color == WD_COLOR_INDEX.YELLOW


@requires(docx)
def test_docx_run_props_superscript_readback(tmp_path):
    """G6/D4: `vert_align: "superscript"` writes
    `<w:vertAlign w:val="superscript"/>`; python-docx reads
    `font.superscript` True / `font.subscript` False (ONE field — the
    CT_RPr schema choice; "both" is structurally unrepresentable)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(vert_align="superscript")], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert '<w:vertAlign w:val="superscript"/>' in dxml, dxml
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.superscript is True
    assert run.font.subscript is False


@requires(docx)
def test_docx_run_props_subscript_readback(tmp_path):
    """G6/D4: the other vertAlign member — `vert_align: "subscript"`
    reads back as `font.subscript` True."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(vert_align="subscript")], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert '<w:vertAlign w:val="subscript"/>' in dxml, dxml
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.subscript is True
    assert run.font.superscript is False


@requires(docx)
def test_docx_run_props_small_caps_readback(tmp_path):
    """G6/D4: `small_caps: true` writes `<w:smallCaps/>`; python-docx
    reads `font.small_caps` back True."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(small_caps=True)], out)
    _validate_ok(out)
    dxml = _document_xml(out)
    assert "<w:smallCaps/>" in dxml, dxml
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.small_caps is True


@requires(docx)
def test_docx_run_props_all_groups_combined_readback(tmp_path):
    """G6/D4: all four groups in ONE op — every python-docx read-back
    reflects the write, and the rPr children land at their CT_RPR schema
    slots (smallCaps < strike < highlight < vertAlign; the T8/G5
    schema-ordered-upsert discipline, applied to rPr)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(bold=True, strike=True, highlight="darkBlue",
                        vert_align="superscript", small_caps=True)], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.bold is True
    assert run.font.strike is True
    assert run.font.highlight_color == WD_COLOR_INDEX.DARK_BLUE
    assert run.font.superscript is True
    assert run.font.small_caps is True
    # The wire order inside the rPr follows the CT_RPr sequence.
    dxml = _document_xml(out)
    rpr = dxml[dxml.find("<w:rPr>"):dxml.find("</w:rPr>")]
    pos = {t: rpr.find(t) for t in
           ("<w:b/>", "<w:smallCaps/>", "<w:strike/>", "<w:highlight", "<w:vertAlign")}
    assert all(v != -1 for v in pos.values()), f"missing children: {pos}: {rpr}"
    assert pos["<w:b/>"] < pos["<w:smallCaps/>"] < pos["<w:strike/>"] \
        < pos["<w:highlight"] < pos["<w:vertAlign"], f"schema order violated: {rpr}"


# ---------------------------------------------------------------------------
# Malformed-value refusals — honest OOX-E-102, never a silent coercion
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_run_props_unknown_highlight_refuses(tmp_path):
    """G6/D4: an unknown highlight color (outside the ECMA ST_Highlight,
    python-docx-compatible set — note "none" is excluded because
    python-docx raises ValueError reading it back) refuses OOX-E-102:
    exit 1, accepted=false, no output file."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(src, [_props(highlight="puce")], out, "OOX-E-102")


@requires(docx)
def test_docx_run_props_unknown_vert_align_refuses(tmp_path):
    """G6/D4: an unknown vertAlign value (e.g. "super" — the python-docx
    attribute name, NOT an ECMA ST_VerticalAlignRun member) refuses
    OOX-E-102."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply_expect_reject(src, [_props(vert_align="super")], out, "OOX-E-102")


@requires(docx)
def test_docx_run_props_legacy_wire_unchanged(tmp_path):
    """G6 additivity guard: the pre-G6 four-field wire (bold/italic/
    font_name/font_size_pt) keeps working unchanged — the G6 fields are
    serde-defaulted and nest under `props` (the top-level op keys are
    unchanged, so the GP-E-012 whitelist is untouched)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "set_run_props", "elem": "run:1",
                  "props": {"bold": True, "italic": False,
                            "font_name": "Arial", "font_size_pt": 14}}], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.bold is True
    assert run.font.name == "Arial"
    from docx.shared import Pt
    assert run.font.size == Pt(14)
    # No G6 element leaked in.
    dxml = _document_xml(out)
    for frag in ("<w:strike", "<w:highlight", "<w:vertAlign", "<w:smallCaps"):
        assert frag not in dxml, f"legacy wire must not write {frag}: {dxml}"


# ---------------------------------------------------------------------------
# FOLLOW-UP — the rich-run ordering defect (G6 report observation): the
# W3/G5 emission path (docx_add_paragraph{runs} / docx_set_table_cell{runs})
# and the legacy set_style op wrote rPr children in WRITE order (the C1
# defect class).  Schema order now — AND every mapped property still reads
# back (the fix changes WHERE, never WHAT).
# ---------------------------------------------------------------------------

W_NS = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"

# A rich run carrying EVERY mapped RichRun property.
FULL_RICH_RUN = {
    "text": "All props",
    "bold": True,
    "italic": True,
    "underline": True,
    "font_name": "Inter",
    "font_size_pt": 14,
    "color": "112233",
}

# The ECMA CT_RPr schema order of the full property set (write order was
# b, i, u, rFonts, sz, color — schema-invalid).
FULL_RICH_RPR_ORDER = ["rFonts", "b", "i", "color", "sz", "u"]


def _rpr_child_order(out, part, container_finder):
    """The direct-child local names of the FIRST w:rPr found via the finder."""
    with zipfile.ZipFile(out) as z:
        root = ET.fromstring(z.read(part))
    rpr = container_finder(root)
    assert rpr is not None, f"no rPr in {part}"
    return [el.tag[len(W_NS):] for el in rpr]


def _assert_full_rich_run_readback(run):
    """python-docx reads EVERY mapped RichRun property back."""
    assert run.text == "All props"
    assert run.font.bold is True
    assert run.font.italic is True
    assert run.font.underline is True
    assert run.font.name == "Inter"
    from docx.shared import Pt
    assert run.font.size == Pt(14)
    assert run.font.color.rgb == RGBColor(0x11, 0x22, 0x33)


def _rich_run_rpr(root):
    """The w:rPr of the run whose text is "All props" (the first runs in
    these fixtures are unstyled heading/text runs)."""
    for r in root.iter(W_NS + "r"):
        t = r.find(W_NS + "t")
        if t is not None and t.text == "All props":
            return r.find(W_NS + "rPr")
    return None


@requires(docx)
def test_docx_add_paragraph_runs_schema_order_readback(tmp_path):
    """G6 follow-up: `docx_add_paragraph{runs}` (the W3 rich-run path) emits
    its rPr children in CT_RPR schema order — and python-docx still reads
    every mapped property back (ordering fix only, no property change)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "docx_add_paragraph", "anchor": "para:1",
                  "content": "", "runs": [FULL_RICH_RUN]}], out)
    _validate_ok(out)
    d = docx.Document(out)
    new_para = d.paragraphs[-1]
    assert [r.text for r in new_para.runs] == ["All props"]
    _assert_full_rich_run_readback(new_para.runs[0])
    # Raw XML: the rPr children follow the CT_RPR schema order.
    order = _rpr_child_order(out, "word/document.xml", _rich_run_rpr)
    assert order == FULL_RICH_RPR_ORDER, f"schema order violated: {order}"


@requires(docx)
def test_docx_set_table_cell_runs_schema_order_readback(tmp_path):
    """G6 follow-up: the G5 `docx_set_table_cell{runs}` path (same
    `build_rich_run` emission) — schema-ordered rPr + full python-docx
    read-back."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    d0 = docx.Document()
    d0.add_paragraph("First paragraph")
    t = d0.add_table(rows=1, cols=1)
    t.cell(0, 0).text = "old"
    d0.save(src)
    _apply(src, [{"op": "docx_set_table_cell", "table": "table:0",
                  "row": 0, "col": 0, "content": "ignored",
                  "runs": [FULL_RICH_RUN]}], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.tables[0].cell(0, 0).paragraphs[0].runs[0]
    _assert_full_rich_run_readback(run)
    order = _rpr_child_order(out, "word/document.xml", _rich_run_rpr)
    assert order == FULL_RICH_RPR_ORDER, f"schema order violated: {order}"


@requires(docx)
def test_docx_set_style_rpr_schema_order(tmp_path):
    """G6 follow-up: the legacy `set_style` op's style rPr had the same
    write-order defect C1 fixed for `set_style_ext` — the children now
    follow CT_RPR order (rFonts < b < i < sz) and python-docx still reads
    the style's font properties back."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "set_style", "style_id": "G6Style",
                  "name": "G6 Style", "style_type": "paragraph",
                  "bold": True, "italic": True, "font_name": "Inter",
                  "font_size_pt": 14}], out)
    _validate_ok(out)
    d = docx.Document(out)
    style = d.styles["G6 Style"]
    assert style.font.bold is True
    assert style.font.italic is True
    assert style.font.name == "Inter"
    from docx.shared import Pt
    assert style.font.size == Pt(14)
    def style_rpr(root):
        for el in root.iter(W_NS + "style"):
            if el.get(W_NS + "styleId") == "G6Style":
                return el.find(W_NS + "rPr")
        return None
    order = _rpr_child_order(out, "word/styles.xml", style_rpr)
    assert order == ["rFonts", "b", "i", "sz"], f"schema order violated: {order}"
