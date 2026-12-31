# SPDX-License-Identifier: MIT OR Apache-2.0
"""pptx read-remainder oracle (the non-chart leftovers of the alignment audit),
cross-checked against python-pptx (the read-side ground truth):

- placeholder TYPE (B2 deferral, audit §9.5): a typed ``<p:ph>`` surfaces its
  raw ``@type`` as ``shapes[].placeholder_type`` (ground truth: the ``<p:ph>``
  element python-pptx proxies — ``placeholder_format.element`` — plus
  ``placeholder_format.type`` resolving to a ``PP_PLACEHOLDER`` member);
  ``placeholder_idx`` matches the raw ``@idx``.  GROUND TRUTH = the RAW package
  attributes: python-pptx's ``CT_Placeholder.type``/``.idx`` are
  ``OptionalAttribute``s with LIBRARY defaults (``OBJECT`` / ``0``) which the
  surface never fabricates (the ``Chart::legend_pos`` precedent) — a typeless
  ``<p:ph>`` honestly carries no ``placeholder_type``, a bare title honestly
  carries no ``placeholder_idx``.  The inherited type lives on the
  layout/master chain, which python-pptx ``placeholder_format.type`` does NOT
  consult either — so no ``Layout.placeholders`` population is needed for
  parity.
- ``<a:br>`` line breaks (B4 limit, audit §9.5): carried in the run stream at
  their exact position as a run with ``text: "\n"`` + ``line_break: true``;
  the paragraph ``text`` (run concatenation) keeps the break.  python-pptx
  renders the same break as ``"\v"`` inside ``paragraph.text`` (PowerPoint
  clipboard encoding) while its run list stays 1:1 with ``<a:r>`` — the
  documented mapping is ``stichos_text == python_text.replace("\\v", "\\n")``.
- multi-master surface (D2 nuance, audit §11.4 #5): ``surface.pptx.masters[]``
  carries the master count (array length) + per-master part URI + its layouts
  (``<p:cSld @name>``), ground truth ``len(prs.slide_masters)``,
  ``master.part.partname`` and ``master.slide_layouts`` on the D2 corpus
  fixture (two masters; the block was the D2 reader-level-only gap).
- single-master regression: a stock python-pptx deck still surfaces one
  master + its slides.
- run-level hyperlinks (C3 read side, audit §10.5): a run whose ``<a:rPr>``
  carries ``<a:hlinkClick r:id="…">`` surfaces ``hyperlink: {target,
  tooltip?, rid?}`` on the run.  Ground truth ``run.hyperlink.address``:
  EXTERNAL rels surface the URL verbatim (exact python-pptx parity);
  INTERNAL slide-jump rels surface the same target RESOLVED to its package
  part URI (the xlsx W7c / docx convention — python-pptx surfaces the raw
  rel target, e.g. ``slide2.xml``; the documented mapping is
  ``stichos_target == posixpath.join("ppt/slides", python_address)``).  A
  run without ``hlinkClick`` honestly carries NO ``hyperlink`` key
  (emit-what-is-set — never fabricated).

stdlib-only plus python-pptx (no new deps).
"""

import json
import os
import pathlib
import posixpath
import re
import subprocess
import zipfile

import pytest

try:
    from pptx import Presentation
    from pptx.oxml.ns import qn
    from pptx.util import Emu
except ImportError:  # pragma: no cover
    Presentation = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent
CORPUS_MULTI_MASTER = REPO_ROOT / "corpus" / "blobs" / "multi-master-pptx-001.pptx"


def _find_stichos():
    env = os.environ.get("STICHOS_BIN")
    if env and pathlib.Path(env).is_file():
        return env
    candidates = [REPO_ROOT / r for r in ("target/debug/stichos", "target/release/stichos")]
    existing = [p for p in candidates if p.is_file()]
    if existing:
        return str(max(existing, key=lambda p: p.stat().st_mtime))
    return None


STICHOS = _find_stichos()


def requires(fn):
    fn = pytest.mark.skipif(Presentation is None, reason="python-pptx not installed")(fn)
    return pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)


def _inspect(path, extra_args=()):
    cmd = [STICHOS, "inspect", str(path), "--json", "--detail", "full", *extra_args]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


# ---------------------------------------------------------------------------
# Fixture
# ---------------------------------------------------------------------------


def _build_deck(path):
    """A python-pptx deck exercising the remainder surface:

    - slide on "Title and Content": the title placeholder (python-pptx clones
      it WITH ``type="title"`` and NO ``@idx`` — the bare-title shape) and the
      body placeholder (cloned TYPELESS as ``<p:ph idx="1"/>`` — the B2
      deferral's exact shape);
    - a text box whose paragraph carries an injected ``<a:br/>`` between two
      runs (``line1 <a:br/> line2`` — python-pptx reads it back as
      ``"line1\\vline2"``).
    """
    prs = Presentation()
    slide = prs.slides.add_slide(prs.slide_layouts[1])  # Title and Content
    slide.shapes.title.text = "Remainder Title"
    slide.placeholders[1].text = "Remainder Body"

    tb = slide.shapes.add_textbox(Emu(0), Emu(0), Emu(3000000), Emu(1000000))
    para = tb.text_frame.paragraphs[0]
    r1 = para.add_run()
    r1.text = "line1"
    r2 = para.add_run()
    r2.text = "line2"
    # Inject the <a:br/> between the two runs (python-pptx has no public
    # br-injector between runs; add_line_break appends at the end).
    br = para._p.makeelement(qn("a:br"), {})
    r2._r.addprevious(br)

    prs.save(path)


# ---------------------------------------------------------------------------
# Item 1 — placeholder TYPE (B2 deferral)
# ---------------------------------------------------------------------------


@requires
def test_placeholder_type_and_idx(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    slide = result["surface"]["pptx"]["slides"][0]
    shapes = slide["shapes"]

    prs2 = Presentation(path)
    oracle_ph = {sh.name: sh for sh in prs2.slides[0].placeholders}
    surface_by_name = {s["name"]: s for s in shapes if s.get("name")}
    assert set(oracle_ph) <= set(surface_by_name), "every placeholder must surface"

    for name, osh in oracle_ph.items():
        ssh = surface_by_name[name]
        ph_el = osh.placeholder_format.element  # the proxied <p:ph> element
        # GROUND TRUTH = the RAW package attributes of the <p:ph> element
        # (python-pptx's CT_Placeholder.type/.idx are OptionalAttributes with
        # LIBRARY defaults — OBJECT / 0 — which the surface never fabricates,
        # the Chart::legend_pos precedent).
        raw_type = ph_el.get("type")
        raw_idx = ph_el.get("idx")

        if raw_idx is not None:
            # python-pptx placeholder_format.idx agrees with the raw attribute.
            assert osh.placeholder_format.idx == int(raw_idx)
            assert ssh["placeholder_idx"] == int(raw_idx)
        else:
            # Bare title placeholder: no @idx in the package — the surface
            # honestly carries no placeholder_idx (python-pptx reports its
            # idx default 0; a library default, not package data).
            assert "placeholder_idx" not in ssh, (
                f"{name}: no @idx in the package — must not fabricate one"
            )
            assert osh.placeholder_format.idx == 0, (
                "python-pptx ground truth: the implicit idx default is 0"
            )

        if raw_type is not None:
            # Typed <p:ph>: the surface carries the raw type verbatim, and
            # python-pptx resolves the same attribute to a PP_PLACEHOLDER
            # member (the enum is derived from the attribute).
            assert osh.placeholder_format.type is not None
            assert ssh["placeholder_type"] == raw_type, (
                f"{name}: surface type {ssh.get('placeholder_type')!r} "
                f"!= package @type {raw_type!r}"
            )
            assert ssh["kind"] == f"placeholder:{raw_type}"
        else:
            # TYPELESS <p:ph> (python-pptx clones layout placeholders without
            # the type attribute): the surface honestly carries NO
            # placeholder_type. python-pptx's CT_Placeholder.type defaults to
            # PP_PLACEHOLDER.OBJECT — a LIBRARY default, NOT package data;
            # the surface never fabricates it.
            assert "placeholder_type" not in ssh, (
                f"{name}: typeless <p:ph> must not fabricate a type"
            )
            assert ssh["kind"] == "shape"
            assert osh.placeholder_format.type.name == "OBJECT", (
                "python-pptx ground truth: the implicit type default is OBJECT"
            )


# ---------------------------------------------------------------------------
# Item 2 — <a:br> line breaks (B4 limit)
# ---------------------------------------------------------------------------


@requires
def test_line_break_surface(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    slide = result["surface"]["pptx"]["slides"][0]
    tb = next(s for s in slide["shapes"] if s["kind"] == "text")
    para = tb["paragraphs"][0]

    # Ground truth: python-pptx paragraph.text (the <a:br> as "\v").
    prs2 = Presentation(path)
    otb = next(
        sh
        for sh in prs2.slides[0].shapes
        if sh.has_text_frame and "line1" in sh.text_frame.text
    )
    opara = otb.text_frame.paragraphs[0]
    assert opara.text == "line1\vline2", "fixture must carry the break"

    # Documented mapping: stichos "\n" == python-pptx "\v".
    assert para["text"] == opara.text.replace("\v", "\n")
    assert para["text"] == "line1\nline2"

    # The surface invariant: text == run concatenation (break in position).
    runs = para["runs"]
    assert "".join(r["text"] for r in runs) == para["text"]

    # br entries: exactly as many as the paragraph's <a:br> elements
    # (ground truth: the paragraph XML), each text "\n" + line_break true.
    n_br = len(opara._p.findall(qn("a:br")))
    assert n_br == 1
    br_runs = [r for r in runs if r.get("line_break") is True]
    assert len(br_runs) == n_br
    assert br_runs[0]["text"] == "\n"
    # Position: the break sits between the two text runs.
    assert runs[0]["text"] == "line1" and "line_break" not in runs[0]
    assert runs[1].get("line_break") is True
    assert runs[2]["text"] == "line2" and "line_break" not in runs[2]

    # Non-br runs stay 1:1 with python-pptx's run list.
    surface_text_runs = [r["text"] for r in runs if r.get("line_break") is not True]
    assert surface_text_runs == [r.text for r in opara.runs]


# ---------------------------------------------------------------------------
# Item 3 — multi-master surface (D2 §11.4 #5) + single-master regression
# ---------------------------------------------------------------------------


@requires
@pytest.mark.skipif(not CORPUS_MULTI_MASTER.is_file(), reason="corpus blob absent (gitignored)")
def test_multi_master_corpus_fixture_surface():
    result = _inspect(CORPUS_MULTI_MASTER)
    surface = result["surface"]["pptx"]

    # Ground truth: python-pptx master count + per-master part/layout data.
    prs2 = Presentation(str(CORPUS_MULTI_MASTER))
    masters = list(prs2.slide_masters)

    surf_masters = surface["masters"]
    assert len(surf_masters) == len(masters) == 2, "master count must match"
    by_part = {m["part_uri"]: m for m in surf_masters}
    for m in masters:
        puri = str(m.part.partname).lstrip("/")
        sm = by_part.get(puri)
        assert sm is not None, f"master {puri} must surface"
        assert sm.get("name"), "master name must surface (@name or fallback)"
        assert [lay["part_uri"] for lay in sm["layouts"]] == [
            str(lay.part.partname).lstrip("/") for lay in m.slide_layouts
        ]
        for lay, slay in zip(m.slide_layouts, sm["layouts"]):
            assert slay.get("name") == lay.name


@requires
def test_single_master_regression(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_deck(path)

    result = _inspect(path)
    surface = result["surface"]["pptx"]

    prs2 = Presentation(path)
    assert len(surface["masters"]) == len(prs2.slide_masters) == 1
    m = surface["masters"][0]
    assert m["part_uri"] == str(prs2.slide_masters[0].part.partname).lstrip("/")
    assert [lay["part_uri"] for lay in m["layouts"]] == [
        str(lay.part.partname).lstrip("/") for lay in prs2.slide_masters[0].slide_layouts
    ]

    # The pre-existing surface still works (slides + layout link + shapes).
    assert len(surface["slides"]) == len(prs2.slides)
    slide = surface["slides"][0]
    assert slide["layout"]["part_uri"] == "ppt/slideLayouts/slideLayout2.xml"
    assert slide["layout"]["name"] == prs2.slides[0].slide_layout.name
    assert slide["shapes_total"] >= 3


# ---------------------------------------------------------------------------
# Item 4 — run-level hyperlinks (C3 read side, alignment-audit §10.5)
# ---------------------------------------------------------------------------

HL_URL = "https://example.com/hl"
HL_TOOLTIP = "HL Tip"
JUMP_RID = "rIdJ1"
JUMP_TARGET_RAW = "slide2.xml"  # the raw rel target python-pptx surfaces
JUMP_TARGET_URI = "ppt/slides/slide2.xml"  # stichos's resolved package URI


def _build_hyperlink_deck(path):
    """A python-pptx deck for the hyperlink read surface:

    - slide 1 (Blank): a textbox whose paragraph carries three runs —
      ``ext`` (an EXTERNAL hyperlink via the public ``run.hyperlink.address``
      API), ``plain`` (no link), and ``jump`` (no link yet);
    - slide 2 (Blank): the jump target.

    Then raw-OOXML surgery — the form PowerPoint itself writes (python-pptx
    has no public internal-jump or tooltip API):
    - an INTERNAL ``slide``-type rel ``rIdJ1`` → ``slide2.xml`` on slide 1's
      rels part, plus an ``<a:hlinkClick r:id="rIdJ1"/>`` injected into the
      ``jump`` run's ``<a:rPr>`` (created on demand);
    - a ``tooltip="HL Tip"`` attribute on the external run's hlinkClick.
    """
    prs = Presentation()
    s1 = prs.slides.add_slide(prs.slide_layouts[6])  # Blank
    tb = s1.shapes.add_textbox(Emu(0), Emu(0), Emu(3000000), Emu(1000000))
    para = tb.text_frame.paragraphs[0]
    r_ext = para.add_run()
    r_ext.text = "ext"
    r_ext.hyperlink.address = HL_URL
    r_plain = para.add_run()
    r_plain.text = "plain"
    r_jump = para.add_run()
    r_jump.text = "jump"
    prs.slides.add_slide(prs.slide_layouts[6])  # Blank — the jump target
    prs.save(path)

    with zipfile.ZipFile(path) as z:
        entries = {name: z.read(name) for name in z.namelist()}

    # The internal slide-jump rel (slide 1 → slide 2), the PowerPoint form:
    # a slide-type rel with NO TargetMode (internal).
    rels_key = "ppt/slides/_rels/slide1.xml.rels"
    rels, n = re.subn(
        "</Relationships>",
        '<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/'
        'officeDocument/2006/relationships/slide" Target="{target}"/>'
        "</Relationships>".format(rid=JUMP_RID, target=JUMP_TARGET_RAW),
        entries[rels_key].decode("utf-8"),
        count=1,
    )
    assert n == 1, "slide1 rels part not found — fixture template changed?"
    entries[rels_key] = rels.encode("utf-8")

    # The tooltip on the external hlinkClick + the hlinkClick on the jump run.
    slide_key = "ppt/slides/slide1.xml"
    slide, n = re.subn(
        r'(<a:hlinkClick r:id="rId\d+")',
        r'\1 tooltip="' + HL_TOOLTIP + '"',
        entries[slide_key].decode("utf-8"),
        count=1,
    )
    assert n == 1, "external hlinkClick not found — fixture template changed?"
    slide, n = re.subn(
        r"<a:r>(<a:t>jump</a:t>)",
        r'<a:r><a:rPr lang="en-US"><a:hlinkClick r:id="'
        + JUMP_RID
        + r'"/></a:rPr>\1',
        slide,
        count=1,
    )
    assert n == 1, "jump run not found — fixture template changed?"
    entries[slide_key] = slide.encode("utf-8")

    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)


@requires
def test_hyperlink_surface_external_internal_absent(tmp_path):
    path = tmp_path / "deck.pptx"
    _build_hyperlink_deck(path)

    result = _inspect(path)
    slide = result["surface"]["pptx"]["slides"][0]
    tb = next(s for s in slide["shapes"] if s["kind"] == "text")
    runs = tb["paragraphs"][0]["runs"]
    assert len(runs) == 3

    # Ground truth: python-pptx read-back of the same package.
    prs2 = Presentation(path)
    otb = next(
        sh
        for sh in prs2.slides[0].shapes
        if sh.has_text_frame and sh.text_frame.text == "extplainjump"
    )
    oruns = otb.text_frame.paragraphs[0].runs
    assert [r.text for r in oruns] == ["ext", "plain", "jump"]

    # Run 0 — EXTERNAL link: the surface target IS python-pptx's address
    # (URL verbatim — exact parity); tooltip + r:id match the raw hlinkClick
    # attributes.
    ohl0 = oruns[0].hyperlink
    assert ohl0.address == HL_URL, "fixture must carry the external link"
    assert ohl0._hlinkClick.get("tooltip") == HL_TOOLTIP
    raw_rid0 = ohl0._hlinkClick.get(qn("r:id"))
    h0 = runs[0]["hyperlink"]
    assert h0["target"] == ohl0.address
    assert h0["tooltip"] == HL_TOOLTIP
    assert h0["rid"] == raw_rid0

    # Run 1 — no hlinkClick: honest absence (emit-what-is-set — the surface
    # never fabricates a hyperlink; python-pptx's address is None too).
    assert oruns[1].hyperlink.address is None
    assert "hyperlink" not in runs[1], (
        "a run without hlinkClick must not carry a hyperlink"
    )

    # Run 2 — INTERNAL slide jump: python-pptx surfaces the RAW rel target;
    # stichos surfaces the SAME target resolved to its package part URI
    # (the xlsx W7c / docx convention — the documented mapping).
    assert oruns[2].hyperlink.address == JUMP_TARGET_RAW
    h2 = runs[2]["hyperlink"]
    assert h2["target"] == JUMP_TARGET_URI == posixpath.normpath(
        posixpath.join("ppt/slides", oruns[2].hyperlink.address)
    )
    assert h2["rid"] == oruns[2].hyperlink._hlinkClick.get(qn("r:id")) == JUMP_RID
    assert "tooltip" not in h2, "no tooltip attribute — honest absence"