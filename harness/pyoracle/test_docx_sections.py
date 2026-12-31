# SPDX-License-Identifier: MIT OR Apache-2.0
"""docx section-splitting read oracle (B1 remainder, audit §9.5).

Two ground truths are cross-checked against ``stichos inspect --detail full``
(``surface.docx``):

1. **Section splitting** — python-docx exposes every section of a document as
   ``document.sections`` (it reads the ECMA-376 §17.2 encoding: a ``w:sectPr``
   inside a paragraph's ``w:pPr`` terminates the section at that paragraph;
   the final ``w:sectPr`` is the last child of ``w:body``). ``Document.
   add_section()`` writes exactly that shape, so a python-docx-built
   multi-section fixture is the natural oracle: the stichos surface must emit
   ONE ``sections[]`` entry per python-docx section, with matching per-section
   page geometry (python-docx EMU ÷ 12700 = points) and the same total
   paragraph count.

2. **Column spacing** — ``w:cols/@w:space`` is in TWIPS (ECMA-376 §17.6.4);
   the surface must report it as ``space_between_pt`` (÷20) alongside
   ``count`` from ``@w:num``. python-docx exposes NO columns API, so the
   ground truth here is the fixture's own XML attributes (a raw stdlib-zip
   fixture), not python-docx. Pre-fix the reader never read the element at
   all and pinned every document at the 1-col / 12 pt defaults.

Known surface behavior pinned here (honest emit-what-is-set):
- a section break paragraph stays in the section it TERMINATES (its text is
  part of that section's ``paragraphs[]``);
- sections without ``w:cols`` emit no ``columns`` key;
- pagination is global across sections (``elements_total`` sums all sections).

stdlib-only plus python-docx (no new deps; skips when either is absent).
"""

import json
import os
import pathlib
import subprocess
import zipfile

import pytest

try:
    import docx
    from docx.enum.section import WD_SECTION
    from docx.shared import Inches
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


def requires(fn):
    """Stack the two skip conditions (python-docx missing / stichos not built)."""
    fn = pytest.mark.skipif(docx is None, reason="python-docx not installed")(fn)
    fn = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)
    return fn


def _inspect_full(path):
    cmd = [str(STICHOS), "inspect", str(path), "--json", "--detail", "full"]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


# ---------------------------------------------------------------------------
# 1. Section splitting — python-docx as the read-side ground truth
# ---------------------------------------------------------------------------


def _build_multisection_docx(path):
    """A 3-section docx via python-docx ``add_section`` (the ECMA-376
    paragraph-break shape), each section with a DISTINCT page size so the
    per-section attribution of page geometry is observable."""
    d = docx.Document()
    d.add_paragraph("s1 para")
    # s1 keeps the default template page (Letter 612x792 pt)
    s2 = d.add_section(WD_SECTION.NEW_PAGE)
    s2.page_width = Inches(11)
    s2.page_height = Inches(8.5)  # landscape-ish 792x612 pt
    d.add_paragraph("s2 para")
    s3 = d.add_section(WD_SECTION.NEW_PAGE)
    s3.page_width = Inches(6)
    s3.page_height = Inches(9)  # 432x648 pt
    d.add_paragraph("s3 para")
    d.save(str(path))
    return path


@requires
def test_section_count_matches_python_docx(tmp_path):
    """surface.docx sections[] length == python-docx len(document.sections)."""
    fixture = _build_multisection_docx(tmp_path / "multi.docx")

    oracle = docx.Document(str(fixture))
    result = _inspect_full(fixture)
    sections = result["surface"]["docx"]["sections"]

    assert len(sections) == len(oracle.sections), (
        f"stichos surfaced {len(sections)} sections, python-docx sees "
        f"{len(oracle.sections)}"
    )
    assert len(sections) == 3


@requires
def test_per_section_page_geometry_matches_python_docx(tmp_path):
    """Each surface section carries its OWN page geometry (python-docx EMU
    ÷ 12700 = pt), matched section-by-section in document order."""
    fixture = _build_multisection_docx(tmp_path / "multi.docx")

    oracle = docx.Document(str(fixture))
    sections = _inspect_full(fixture)["surface"]["docx"]["sections"]

    for i, (sec, osec) in enumerate(zip(sections, oracle.sections)):
        page = sec.get("page") or {}
        assert page.get("width_pt") == pytest.approx(osec.page_width / 12700.0), (
            f"section {i} width: surface {page.get('width_pt')} vs python-docx "
            f"{osec.page_width / 12700.0}"
        )
        assert page.get("height_pt") == pytest.approx(osec.page_height / 12700.0), (
            f"section {i} height: surface {page.get('height_pt')} vs python-docx "
            f"{osec.page_height / 12700.0}"
        )
    # the three fixtures really are distinct (the oracle is not vacuous)
    widths = {s["page"]["width_pt"] for s in sections}
    assert len(widths) == 3, widths


@requires
def test_paragraph_total_and_break_placement(tmp_path):
    """Pagination is global: the surface paragraph count across all sections
    equals python-docx's full paragraph list, and a break paragraph stays in
    the section it terminates (python-docx writes an empty break paragraph)."""
    fixture = _build_multisection_docx(tmp_path / "multi.docx")

    oracle = docx.Document(str(fixture))
    surface = _inspect_full(fixture)["surface"]["docx"]
    sections = surface["sections"]

    surfaced = [
        p.get("text") for sec in sections for p in sec.get("paragraphs") or []
    ]
    oracle_texts = [p.text for p in oracle.paragraphs]
    assert surfaced == oracle_texts, (surfaced, oracle_texts)

    pag = surface["pagination"]
    assert pag["elements_total"] == len(oracle_texts)
    assert pag["elements_emitted"] == len(oracle_texts)
    assert pag["truncated"] is False


@requires
def test_single_section_docx_unchanged(tmp_path):
    """A document WITHOUT paragraph-level breaks still surfaces exactly one
    section (no id/shape churn for the common case)."""
    d = docx.Document()
    d.add_paragraph("only section")
    path = tmp_path / "single.docx"
    d.save(str(path))

    oracle = docx.Document(str(path))
    sections = _inspect_full(path)["surface"]["docx"]["sections"]
    assert len(sections) == 1
    assert len(oracle.sections) == 1


# ---------------------------------------------------------------------------
# 2. Column spacing — XML-attribute ground truth (python-docx has no
#    columns API; the fixture's own @w:num / @w:space attrs are the oracle)
# ---------------------------------------------------------------------------

_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"


def _build_cols_docx(path, cols_xml):
    """Raw stdlib-zip docx with `<w:cols .../>` in the body-level sectPr."""
    document = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        f'<w:document xmlns:w="{_NS}"><w:body>'
        "<w:p><w:r><w:t>columns</w:t></w:r></w:p>"
        f"<w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/>{cols_xml}</w:sectPr>"
        "</w:body></w:document>"
    )
    with zipfile.ZipFile(path, "w") as z:
        z.writestr(
            "[Content_Types].xml",
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
            '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
            '<Default Extension="xml" ContentType="application/xml"/>'
            '<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>'
            "</Types>",
        )
        z.writestr(
            "_rels/.rels",
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>'
            "</Relationships>",
        )
        z.writestr("word/document.xml", document)
        z.writestr(
            "word/_rels/document.xml.rels",
            '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
            '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
            "</Relationships>",
        )
    return path


def test_cols_space_between_from_w_space_attr(tmp_path):
    """`w:cols/@w:space` (twips) → `space_between_pt` (÷20); `@w:num` → count.
    Audit §9.5 B1 regression pin: pre-fix both were stuck at 1 col / 12 pt."""
    if STICHOS is None:
        pytest.skip("stichos binary not built")
    fixture = _build_cols_docx(tmp_path / "cols.docx", '<w:cols w:num="2" w:space="720"/>')

    # ground truth: the fixture's own attributes (720 twips ÷ 20 = 36 pt)
    sections = _inspect_full(fixture)["surface"]["docx"]["sections"]
    assert len(sections) == 1
    cols = sections[0].get("columns") or {}
    assert cols.get("count") == 2
    assert cols.get("space_between_pt") == pytest.approx(36.0)


def test_cols_explicit_col_widths(tmp_path):
    """Explicit `w:col/@w:w` children surface as per-column `widths_pt`
    (twips ÷ 20), with the section spacing applied to all columns."""
    if STICHOS is None:
        pytest.skip("stichos binary not built")
    cols_xml = (
        '<w:cols w:num="2" w:space="480">'
        '<w:col w:w="4320"/><w:col w:w="4320"/>'
        "</w:cols>"
    )
    fixture = _build_cols_docx(tmp_path / "cols2.docx", cols_xml)
    sections = _inspect_full(fixture)["surface"]["docx"]["sections"]
    cols = sections[0].get("columns") or {}
    assert cols.get("count") == 2
    assert cols.get("space_between_pt") == pytest.approx(24.0)
    assert cols.get("widths_pt") == [pytest.approx(216.0), pytest.approx(216.0)]


def test_section_without_cols_emits_no_columns_key(tmp_path):
    """emit-what-is-set: a sectPr with no `w:cols` surfaces no `columns`."""
    if STICHOS is None:
        pytest.skip("stichos binary not built")
    fixture = _build_cols_docx(tmp_path / "nocols.docx", "")
    sections = _inspect_full(fixture)["surface"]["docx"]["sections"]
    assert "columns" not in sections[0]
