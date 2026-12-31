# SPDX-License-Identifier: MIT OR Apache-2.0
"""B1 (workplan 2026-12-30) write-path oracle — the docx run-prop coverage
completion, every new property read back through python-docx's own Font API
(the parity ground truth):

D4 (report 04 §4.4) + the reverify record: run-prop write coverage was
4/27 → 9/27 after G6 (bold/italic/name/size/strike/highlight_color/
superscript/subscript/small_caps).  B1 lands the REMAINING 18 python-docx
1.2.0 `Font` data properties on the same `set_run_props` op — coverage
9/27 → 27/27 (python-docx `dir(Font)` minus the structural `element`/
`part` proxies is exactly 27 data props; 1.2.0 has no settable
`spacing`/`position`/`character_width`/`emphasis_mark` surface):

- `underline`      → `<w:u w:val="…"/>`         (`font.underline`; the
                     python-docx `WD_UNDERLINE` XML vocabulary — `True`/
                     `False` map to `"single"`/`"none"` exactly as
                     python-docx emits them; an unknown value refuses
                     OOX-E-102)
- `color`          → `<w:color w:val="…"/>`     (`font.color.rgb`; RRGGBB,
                     uppercased on write to the python-docx `RGBColor`
                     wire form; a non-hex value refuses OOX-E-102)
- `caps`           → `<w:caps/>`                (`font.all_caps`)
- `double_strike`  → `<w:dstrike/>`             (`font.double_strike`)
- `shadow`         → `<w:shadow/>`              (`font.shadow`)
- `outline`        → `<w:outline/>`             (`font.outline`)
- `emboss`         → `<w:emboss/>`              (`font.emboss`)
- `imprint`        → `<w:imprint/>`             (`font.imprint`)
- `vanish`         → `<w:vanish/>`              (`font.hidden`)
- `web_hidden`     → `<w:webHidden/>`           (`font.web_hidden`)
- `complex_script` → `<w:cs/>`                  (`font.complex_script`)
- `cs_bold`        → `<w:bCs/>`                 (`font.cs_bold`)
- `cs_italic`      → `<w:iCs/>`                 (`font.cs_italic`)
- `math`           → `<w:oMath/>`               (`font.math`)
- `no_proof`       → `<w:noProof/>`             (`font.no_proof`)
- `rtl`            → `<w:rtl/>`                 (`font.rtl`)
- `snap_to_grid`   → `<w:snapToGrid/>`          (`font.snap_to_grid`)
- `spec_vanish`    → `<w:specVanish/>`          (`font.spec_vanish`)

The B1 boolean fields are TRI-STATE `Option<bool>` per python-docx's own
`_set_bool_prop` model: `None` untouched, `Some(true)` writes the bare
element, `Some(false)` writes `w:val="0"` — both directions read back.
(The G6 groups keep their documented set-only `bool` contract.)

Value validation is honest (the OOX-E-102 pattern): an unknown
`ST_Underline` value — including the ECMA-only `wavyDoubleHeavy`, which
python-docx raises ValueError reading back — and any non-RRGGBB color
refuse pre-mutation: exit 1, accepted=false, no output file.

Fixtures are python-docx authored; the read-back ground truth is the
parity library's own parsed state.  stdlib-only plus python-docx (odfpy
banned GPLv2; no new deps).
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
    from docx.enum.text import WD_COLOR_INDEX, WD_UNDERLINE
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

needs_binary = pytest.mark.skipif(STICHOS is None, reason="stichos binary not found")

W_NS = "{http://schemas.openxmlformats.org/wordprocessingml/2006/main}"

# The 16 B1 tri-state boolean fields (wire name → python-docx Font read-back
# property) — every ECMA `w:rPr` boolean child the 27-prop Font surface has.
B1_BOOL_PROPS = [
    ("caps", "all_caps"),
    ("double_strike", "double_strike"),
    ("shadow", "shadow"),
    ("outline", "outline"),
    ("emboss", "emboss"),
    ("imprint", "imprint"),
    ("vanish", "hidden"),
    ("web_hidden", "web_hidden"),
    ("complex_script", "complex_script"),
    ("cs_bold", "cs_bold"),
    ("cs_italic", "cs_italic"),
    ("math", "math"),
    ("no_proof", "no_proof"),
    ("rtl", "rtl"),
    ("snap_to_grid", "snap_to_grid"),
    ("spec_vanish", "spec_vanish"),
]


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


def _first_body_run_rpr(path):
    """The rPr element of paragraphs[1].runs[0] (the "First paragraph" run)."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("word/document.xml"))
    for p in root.iter(W_NS + "p"):
        runs = p.findall(W_NS + "r")
        if not runs:
            continue
        texts = "".join(t.text or "" for t in runs[0].findall(W_NS + "t"))
        if texts == "First paragraph":
            return runs[0].find(W_NS + "rPr")
    return None


def _props(**over):
    """The `set_run_props` op payload — G6/B1 fields nest under `props`
    (the top-level op keys stay `elem`/`props`; GP-E-012 is top-level-only
    by documented scope)."""
    props = {"bold": False, "italic": False}
    props.update(over)
    return {"op": "set_run_props", "elem": "run:1", "props": props}


# ---------------------------------------------------------------------------
# The value-carrying B1 props — python-docx read-back
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_run_props_underline_readback(tmp_path):
    """B1: `underline` writes `<w:u w:val="…"/>`; python-docx reads
    WD_UNDERLINE members back.  `"double"` → `WD_UNDERLINE.DOUBLE`;
    `"single"` (the python-docx `underline=True` wire form) → `True`;
    `"none"` (the `underline=False` wire form) → `False`."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(underline="double")], out)
    _validate_ok(out)
    assert '<w:u w:val="double"/>' in _document_xml(out), _document_xml(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.underline == WD_UNDERLINE.DOUBLE

    src, out = tmp_path / "in2.docx", tmp_path / "out2.docx"
    _base_docx(src)
    _apply(src, [_props(underline="single")], out)
    d = docx.Document(out)
    assert d.paragraphs[1].runs[0].font.underline is True

    src, out = tmp_path / "in3.docx", tmp_path / "out3.docx"
    _base_docx(src)
    _apply(src, [_props(underline="none")], out)
    d = docx.Document(out)
    assert d.paragraphs[1].runs[0].font.underline is False


@requires(docx)
def test_docx_run_props_color_readback(tmp_path):
    """B1: `color` writes `<w:color w:val="…"/>` (RRGGBB, uppercased to the
    python-docx RGBColor wire form); `font.color.rgb` reads it back."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(color="e2483a")], out)
    _validate_ok(out)
    assert '<w:color w:val="E2483A"/>' in _document_xml(out), _document_xml(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.color.rgb == RGBColor(0xE2, 0x48, 0x3A)


# ---------------------------------------------------------------------------
# The tri-state boolean B1 props — BOTH directions read back
# (python-docx `_set_bool_prop`: Some(true) bare element, Some(false)
# w:val="0")
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_run_props_bool_batch_true_readback(tmp_path):
    """B1: ALL 16 tri-state boolean props set `Some(true)` in ONE op — the
    bare elements are written and every python-docx `font.<prop>` reads
    back True (per-prop read-back through the parity library)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    props = {wire: True for wire, _ in B1_BOOL_PROPS}
    _apply(src, [_props(**props)], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    for wire, pdx_prop in B1_BOOL_PROPS:
        assert getattr(run.font, pdx_prop) is True, f"font.{pdx_prop} ({wire})"
    # The wire: bare elements, never val="1".
    dxml = _document_xml(out)
    assert "<w:caps/>" in dxml and "<w:vanish/>" in dxml and "<w:oMath/>" in dxml
    assert 'w:val="1"' not in dxml, dxml
    # The rPr children carry every B1 local (schema slots pinned by the
    # combined test below).
    rpr = _first_body_run_rpr(out)
    locals_seen = {el.tag[len(W_NS):] for el in rpr}
    for wire, _ in B1_BOOL_PROPS:
        ecma = {"caps": "caps", "double_strike": "dstrike", "vanish": "vanish",
                "web_hidden": "webHidden", "complex_script": "cs",
                "cs_bold": "bCs", "cs_italic": "iCs", "math": "oMath",
                "no_proof": "noProof", "snap_to_grid": "snapToGrid",
                "spec_vanish": "specVanish"}.get(wire, wire)
        assert ecma in locals_seen, f"{wire} ({ecma}) missing: {locals_seen}"


@requires(docx)
def test_docx_run_props_bool_batch_false_readback(tmp_path):
    """B1: the other tri-state direction — ALL 16 props set `Some(false)`
    in ONE op → `w:val="0"` written and every python-docx `font.<prop>`
    reads back False (a real mutation, never a silent no-op)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    props = {wire: False for wire, _ in B1_BOOL_PROPS}
    _apply(src, [_props(**props)], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    for wire, pdx_prop in B1_BOOL_PROPS:
        assert getattr(run.font, pdx_prop) is False, f"font.{pdx_prop} ({wire})"
    dxml = _document_xml(out)
    assert '<w:caps w:val="0"/>' in dxml, dxml
    assert '<w:vanish w:val="0"/>' in dxml, dxml
    rpr = _first_body_run_rpr(out)
    zeroed = [el for el in rpr if el.get(W_NS + "val") == "0"]
    assert len(zeroed) == 16, [el.tag[len(W_NS):] for el in rpr]


@requires(docx)
def test_docx_run_props_caps_both_directions(tmp_path):
    """B1: `caps` both directions in sequence — `Some(true)` then
    `Some(false)` upserts the SAME child in place (no duplicate `w:caps`),
    and python-docx reads each state back (`font.all_caps`)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(caps=True)], out)
    d = docx.Document(out)
    assert d.paragraphs[1].runs[0].font.all_caps is True
    _apply(out, [_props(caps=False)], tmp_path / "out2.docx")
    d = docx.Document(tmp_path / "out2.docx")
    assert d.paragraphs[1].runs[0].font.all_caps is False
    dxml = _document_xml(tmp_path / "out2.docx")
    assert dxml.count("<w:caps") == 1, dxml
    assert '<w:caps w:val="0"/>' in dxml, dxml


# ---------------------------------------------------------------------------
# The full 27-prop combined op — every python-docx read-back + the exact
# CT_RPr child order (the G6/T8 schema-order discipline, complete set)
# ---------------------------------------------------------------------------

FULL_B1_RPR_ORDER = [
    "rFonts", "b", "bCs", "i", "iCs", "caps", "smallCaps", "strike",
    "dstrike", "outline", "shadow", "emboss", "imprint", "noProof",
    "snapToGrid", "vanish", "webHidden", "color", "sz", "highlight", "u",
    "vertAlign", "rtl", "cs", "specVanish", "oMath",
]


@requires(docx)
def test_docx_run_props_all_27_props_combined_readback(tmp_path):
    """B1: ONE op setting ALL 27 mapped python-docx Font properties — every
    python-docx read-back reflects the write, and the rPr children land in
    the exact ECMA CT_RPr sequence (the G6/T8 schema-ordered-upsert
    discipline over the complete surface)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [_props(
        bold=True, italic=True,
        font_name="Inter", font_size_pt=14,
        strike=True, highlight="yellow", vert_align="superscript",
        small_caps=True,
        underline="double", color="e2483a",
        caps=True, double_strike=True, shadow=True, outline=True,
        emboss=True, imprint=True, vanish=True, web_hidden=True,
        complex_script=True, cs_bold=True, cs_italic=True, math=True,
        no_proof=True, rtl=True, snap_to_grid=True, spec_vanish=True,
    )], out)
    _validate_ok(out)
    d = docx.Document(out)
    font = d.paragraphs[1].runs[0].font
    assert font.name == "Inter"
    from docx.shared import Pt
    assert font.size == Pt(14)
    assert font.bold is True
    assert font.italic is True
    assert font.strike is True
    assert font.highlight_color == WD_COLOR_INDEX.YELLOW
    assert font.superscript is True
    assert font.small_caps is True
    assert font.underline == WD_UNDERLINE.DOUBLE
    assert font.color.rgb == RGBColor(0xE2, 0x48, 0x3A)
    assert font.all_caps is True
    assert font.double_strike is True
    assert font.shadow is True
    assert font.outline is True
    assert font.emboss is True
    assert font.imprint is True
    assert font.hidden is True
    assert font.web_hidden is True
    assert font.complex_script is True
    assert font.cs_bold is True
    assert font.cs_italic is True
    assert font.math is True
    assert font.no_proof is True
    assert font.rtl is True
    assert font.snap_to_grid is True
    assert font.spec_vanish is True
    # The wire: the rPr children follow the CT_RPr sequence exactly.
    rpr = _first_body_run_rpr(out)
    order = [el.tag[len(W_NS):] for el in rpr]
    assert order == FULL_B1_RPR_ORDER, f"schema order violated: {order}"


# ---------------------------------------------------------------------------
# Malformed-value refusals — honest OOX-E-102, never a silent coercion
# ---------------------------------------------------------------------------


@requires(docx)
def test_docx_run_props_unknown_underline_refuses(tmp_path):
    """B1: an underline outside the python-docx `WD_UNDERLINE` vocabulary
    (and the ECMA-only `wavyDoubleHeavy`, which python-docx raises
    ValueError reading back — the G6 highlight "none" precedent) refuses
    OOX-E-102: exit 1, accepted=false, no output file."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    for bad in ("superduper", "wavyDoubleHeavy"):
        _apply_expect_reject(src, [_props(underline=bad)], out, "OOX-E-102")


@requires(docx)
def test_docx_run_props_bad_color_refuses(tmp_path):
    """B1: a color that is not an RRGGBB hex string (the python-docx
    RGBColor display form with '#', wrong length, non-hex) refuses
    OOX-E-102."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    for bad in ("#E2483A", "E248", "E2483AEE", "E2H83Z"):
        _apply_expect_reject(src, [_props(color=bad)], out, "OOX-E-102")


@requires(docx)
def test_docx_run_props_legacy_wire_unchanged(tmp_path):
    """B1 additivity guard: the pre-B1 wire (the four legacy fields plus the
    G6 groups) keeps working unchanged — the B1 fields are serde-defaulted
    and nest under `props` (the top-level op keys are unchanged, so the
    GP-E-012 whitelist is untouched)."""
    src, out = tmp_path / "in.docx", tmp_path / "out.docx"
    _base_docx(src)
    _apply(src, [{"op": "set_run_props", "elem": "run:1",
                  "props": {"bold": True, "italic": False,
                            "font_name": "Arial", "font_size_pt": 14,
                            "strike": True}}], out)
    _validate_ok(out)
    d = docx.Document(out)
    run = d.paragraphs[1].runs[0]
    assert run.font.bold is True
    assert run.font.name == "Arial"
    from docx.shared import Pt
    assert run.font.size == Pt(14)
    assert run.font.strike is True
    # No B1 element leaked in.
    dxml = _document_xml(out)
    for frag in ("<w:u ", "<w:color", "<w:caps", "<w:dstrike", "<w:shadow",
                 "<w:vanish", "<w:webHidden", "<w:noProof", "<w:rtl"):
        assert frag not in dxml, f"legacy wire must not write {frag}: {dxml}"
