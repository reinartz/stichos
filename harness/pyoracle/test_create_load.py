# SPDX-License-Identifier: MIT OR Apache-2.0
"""A3 create-load oracle (Wave A): every `stichos create` route must produce a
document an INDEPENDENT reader can load — the create self-gate (engines
`create_gate`) refuses success otherwise, and these tests re-verify the gate's
promise with the real libraries:

- docx:  markdown → docx, read back with python-docx
- xlsx:  csv → xlsx, read back with openpyxl (the gate's first catch: orphan
  styles/sharedStrings parts made this route fail before the A3 fix)
- pptx:  presentation IR → pptx, python-pptx DEEP WALK (slides → shapes and
  masters → layouts).  The V2 defect: a bare `Presentation()` construct
  accepted the broken package, the deep walk crashed on it.
- pptx + --template: the corpus template's master/layouts/theme must survive
  the carry-over (closure merge), deep-walk verified.
- odt/ods/odp: stdlib-only checks (zipfile + ElementTree) — mimetype first
  and stored, manifest ↔ parts bidirectional, content.xml well-formed.
  odfpy is banned (GPLv2), so ODF gets the same structural treatment as the
  native ODF gate.

Plus honest-refusal negatives: unsupported combination (CLI-E-001) and a
broken template must never report `created`.
"""

import json
import os
import pathlib
import shutil
import subprocess
import zipfile
import xml.etree.ElementTree as ET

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
    from pptx import Presentation as PptxPresentation
except ImportError:  # pragma: no cover
    PptxPresentation = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent

PANDOC = shutil.which("pandoc")

# The V2 repro IR (2 slides: title text + shape, plus a bare second slide).
PRESENTATION_IR = {
    "ir_version": "1.1.0",
    "slides": [
        {
            "id": "slide-0",
            "elements": [
                {
                    "id": "elem-0",
                    "kind": "text",
                    "text": "Created Title",
                    "bold": True,
                    "font_name": "Calibri",
                    "font_size_pt": 36.0,
                    "alignment": "left",
                    "x_pt": 36.0,
                    "y_pt": 18.0,
                    "width_pt": 288.0,
                    "height_pt": 54.0,
                },
                {
                    "id": "elem-1",
                    "kind": "shape",
                    "text": "Body text here",
                    "x_pt": 36.0,
                    "y_pt": 90.0,
                    "width_pt": 288.0,
                    "height_pt": 100.0,
                },
            ],
            "notes": "created notes",
        },
        {
            "id": "slide-1",
            "elements": [{"id": "elem-2", "kind": "text", "text": "Second slide"}],
        },
    ],
    "layouts": [],
    "masters": [],
}

MANIFEST_NS = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"

ODF_MIME = {
    "odt": "application/vnd.oasis.opendocument.text",
    "ods": "application/vnd.oasis.opendocument.spreadsheet",
    "odp": "application/vnd.oasis.opendocument.presentation",
}


def _find_stichos():
    env = os.environ.get("STICHOS_BIN")
    if env and pathlib.Path(env).is_file():
        # Resolve to absolute: subprocesses run with cwd=tmp_path.
        return pathlib.Path(env).resolve()
    candidates = [REPO_ROOT / r for r in ("target/debug/stichos", "target/release/stichos")]
    existing = [p for p in candidates if p.is_file()]
    if existing:
        return max(existing, key=lambda p: p.stat().st_mtime)
    return None


STICHOS = _find_stichos()

needs_binary = pytest.mark.skipif(STICHOS is None, reason="stichos binary not found")


def _run_create(args, tmp_path):
    """Run `stichos create ... -j`; expect success; return (output_path, json)."""
    proc = subprocess.run(
        [str(STICHOS), "create", *args, "-j"],
        capture_output=True,
        text=True,
        cwd=str(tmp_path),
        timeout=180,
    )
    assert proc.returncode == 0, f"create failed (exit {proc.returncode}):\n{proc.stderr}"
    data = json.loads(proc.stdout)
    assert data.get("status") == "created", data
    store_root = data.get("store_root")
    assert store_root, f"create result carries no store_root: {data}"
    blobs = sorted(pathlib.Path(store_root, "blobs").glob("*/*"))
    assert len(blobs) == 1, f"fresh creation store must hold exactly one blob, got {blobs}"
    return blobs[0], data


def _create_and_copy(args, tmp_path, suffix):
    blob, data = _run_create(args, tmp_path)
    out = tmp_path / f"created{suffix}"
    shutil.copy(blob, out)
    return out, data


def _validate_ok(path):
    """Cross-check the native gate: `stichos validate` must be clean."""
    proc = subprocess.run(
        [str(STICHOS), "validate", str(path), "-j"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    assert data.get("ok") is True, data
    assert data.get("problem_count") == 0, data


def _check_odf(path, ext):
    """Stdlib-only ODF structural gate (mirrors adapters-odf validate)."""
    expected = ODF_MIME[ext]
    with zipfile.ZipFile(path) as z:
        names = z.namelist()
        assert names[0] == "mimetype", f"first entry must be mimetype, got {names[0]!r}"
        info = z.getinfo("mimetype")
        assert info.compress_type == zipfile.ZIP_STORED, "mimetype must be stored"
        assert z.read("mimetype").decode("ascii") == expected

        manifest = ET.fromstring(z.read("META-INF/manifest.xml"))
        entries = {
            el.get(f"{{{MANIFEST_NS}}}full-path")
            for el in manifest.iter()
            if el.tag == f"{{{MANIFEST_NS}}}file-entry"
        }
        entries.discard(None)
        entries.discard("/")
        parts = {n for n in names if n not in ("mimetype", "META-INF/manifest.xml")}
        for p in sorted(parts):
            assert p in entries, f"part {p} missing from META-INF/manifest.xml"
        for e in sorted(entries):
            assert e in parts, f"manifest entry {e} has no matching part"

        ET.fromstring(z.read("content.xml"))  # well-formedness


def _pptx_deep_walk(path):
    """The V2 acceptance walk: slides→shapes AND masters→layouts."""
    p = PptxPresentation(str(path))
    texts = []
    shape_count = 0
    for slide in p.slides:
        for shape in slide.shapes:
            _ = shape.shape_type
            shape_count += 1
            if shape.has_text_frame:
                texts.append(shape.text_frame.text)
    layouts = 0
    for master in p.slide_masters:
        for layout in master.slide_layouts:
            _ = layout.name
            layouts += 1
    return p, texts, shape_count, layouts


@needs_binary
@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_create_markdown_to_docx_loads_with_python_docx(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n\nHello world\n")
    out, _ = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "docx"],
        tmp_path,
        ".docx",
    )
    _validate_ok(out)
    doc = docx.Document(str(out))
    texts = [p.text for p in doc.paragraphs]
    assert any("Heading" in t for t in texts), texts
    assert any("Hello world" in t for t in texts), texts


@needs_binary
@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
def test_create_csv_to_xlsx_loads_with_openpyxl(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,value\nalpha,1\nbeta,2\n")
    out, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "xlsx"],
        tmp_path,
        ".xlsx",
    )
    _validate_ok(out)
    wb = openpyxl.load_workbook(str(out))
    ws = wb.active
    assert str(ws["A1"].value) == "name"
    assert str(ws["B1"].value) == "value"
    assert str(ws["A2"].value) == "alpha"
    assert str(ws["A3"].value) == "beta"
    assert str(ws["B2"].value) == "1"
    assert str(ws["B3"].value) == "2"


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_presentation_to_pptx_deep_walk(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)
    p, texts, shape_count, layouts = _pptx_deep_walk(out)
    assert len(p.slides._sldIdLst) == 2
    assert shape_count >= 3
    assert layouts >= 1
    assert any("Created Title" in t for t in texts), texts
    # Default 4:3 canvas (IR carries no size): 9144000 x 6858000 EMU.
    assert p.slide_width == 9144000
    assert p.slide_height == 6858000
    # A8: IR geometry is POINTS, emitted ×12700 → EMU. python-pptx reads the
    # EMU back verbatim: the title shape (x_pt=36, y_pt=18, 288×54 pt) must
    # land at 36*12700 / 18*12700 EMU with a 288*12700 × 54*12700 extent.
    title = next(
        sh
        for sh in p.slides[0].shapes
        if sh.has_text_frame and "Created Title" in sh.text_frame.text
    )
    assert title.left == pytest.approx(36 * 12700)
    assert title.top == pytest.approx(18 * 12700)
    assert title.width == pytest.approx(288 * 12700)
    assert title.height == pytest.approx(54 * 12700)


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_presentation_notes_survive_create(tmp_path):
    """G3/P3 (report 06 N6): `create` used to drop the IR slide `notes`
    silently.  The created deck must expose them: python-pptx
    `slide.notes_slide.notes_text_frame.text` reads the IR notes back, the
    notesSlide part + slide rel + content-type Override are all present, and
    a notes-less slide gets no part."""
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)

    p = PptxPresentation(str(out))
    slide0 = p.slides[0]
    assert slide0.has_notes_slide, "notes-bearing slide must expose a notes slide"
    notes = slide0.notes_slide.notes_text_frame.text
    assert notes == "created notes", f"notes text mismatch: {notes!r}"
    assert not p.slides[1].has_notes_slide, "notes-less slide must have no notes slide"

    # Part-level wiring (the same encoding the edit path synthesizes).
    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert "ppt/notesSlides/notesSlide1.xml" in names
        notes_xml = z.read("ppt/notesSlides/notesSlide1.xml").decode()
        assert 'type="body"' in notes_xml, "notes body placeholder required"
        slide_rels = z.read("ppt/slides/_rels/slide1.xml.rels").decode()
        assert "relationships/notesSlide" in slide_rels
        assert "../notesSlides/notesSlide1.xml" in slide_rels
        assert "ppt/notesSlides/notesSlide2.xml" not in "".join(names)
        ct = z.read("[Content_Types].xml").decode()
        assert "/ppt/notesSlides/notesSlide1.xml" in ct
        assert "presentationml.notesSlide+xml" in ct


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_presentation_multiline_notes(tmp_path):
    """G3/P3: multi-line IR notes round-trip exactly — the create route emits
    one paragraph per line and python-pptx joins paragraphs back with '\\n'."""
    ir = json.loads(json.dumps(PRESENTATION_IR))
    ir["slides"][0]["notes"] = "line one\nline two"
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(ir))
    out, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)
    p = PptxPresentation(str(out))
    notes = p.slides[0].notes_slide.notes_text_frame.text
    assert notes == "line one\nline two", f"multi-line notes mismatch: {notes!r}"


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_with_template_carries_table_styles(tmp_path):
    """G3/P4 (report 06 N7): `create --template` must carry the template's
    `ppt/tableStyles.xml` (the module doc claimed it did; it didn't).  The
    carried part must be byte-identical, related from the merged presentation
    rels, content-type covered, and the deck must still load + validate."""
    template = REPO_ROOT / "corpus" / "blobs" / "cjk-text-pptx-001.pptx"
    if not template.is_file():
        pytest.skip("corpus template blob not present")
    with zipfile.ZipFile(template) as z:
        assert "ppt/tableStyles.xml" in z.namelist(), "template must carry tableStyles"
        tpl_ts = z.read("ppt/tableStyles.xml")

    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        [
            "--source-type", "presentation", "--source", str(src),
            "--format", "pptx", "--template", str(template),
        ],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)

    with zipfile.ZipFile(out) as z:
        names = z.namelist()
        assert "ppt/tableStyles.xml" in names, "tableStyles.xml must be carried over"
        assert z.read("ppt/tableStyles.xml") == tpl_ts, "carry must be byte-identical"
        rels = z.read("ppt/_rels/presentation.xml.rels").decode()
        assert "relationships/tableStyles" in rels, "merged presentation rels must relate it"
        ct = z.read("[Content_Types].xml").decode()
        assert "/ppt/tableStyles.xml" in ct, "content types must cover the carried part"

    # The deep walk (the V2 acceptance) still loads the merged deck.
    _pptx_deep_walk(out)


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_presentation_with_template_deep_walk(tmp_path):
    template = REPO_ROOT / "corpus" / "blobs" / "cjk-text-pptx-001.pptx"
    if not template.is_file():
        pytest.skip("corpus template blob not present")
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        [
            "--source-type",
            "presentation",
            "--source",
            str(src),
            "--format",
            "pptx",
            "--template",
            str(template),
        ],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)

    # The template's own layout count is the carry-over ground truth: the old
    # defect kept only slideLayout1 while the master referenced them all.
    tpl = PptxPresentation(str(template))
    expected_layouts = sum(
        1 for m in tpl.slide_masters for _ in m.slide_layouts
    )
    assert expected_layouts >= 2, "corpus template must carry multiple layouts"

    p, texts, _shapes, layouts = _pptx_deep_walk(out)
    assert len(p.slides._sldIdLst) == 2
    assert layouts == expected_layouts, (
        f"template carry-over must preserve all {expected_layouts} master "
        f"layouts, deep walk resolved {layouts}"
    )
    assert any("Created Title" in t for t in texts), texts


@needs_binary
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_create_markdown_to_odt_manifest_ok(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n\nHello world\n")
    out, _ = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "odt"],
        tmp_path,
        ".odt",
    )
    _check_odf(out, "odt")


@needs_binary
def test_create_csv_to_ods_manifest_ok(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,value\nalpha,1\nbeta,2\n")
    out, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "ods"],
        tmp_path,
        ".ods",
    )
    _check_odf(out, "ods")


@needs_binary
def test_create_presentation_to_odp_manifest_ok(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "odp"],
        tmp_path,
        ".odp",
    )
    _check_odf(out, "odp")


@needs_binary
def test_create_rejects_unsupported_combination(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n")
    proc = subprocess.run(
        [
            str(STICHOS),
            "create",
            "--source-type",
            "markdown",
            "--source",
            str(src),
            "--format",
            "pptx",
            "-j",
        ],
        capture_output=True,
        text=True,
        cwd=str(tmp_path),
        timeout=120,
    )
    assert proc.returncode != 0
    data = json.loads(proc.stdout)
    assert data.get("status") == "error", data
    assert any(d.get("code") == "CLI-E-001" for d in data.get("diagnostics", [])), data


@needs_binary
def test_create_rejects_broken_template(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    broken = tmp_path / "broken.pptx"
    broken.write_bytes(b"this is not a zip package at all" * 16)
    proc = subprocess.run(
        [
            str(STICHOS),
            "create",
            "--source-type",
            "presentation",
            "--source",
            str(src),
            "--format",
            "pptx",
            "--template",
            str(broken),
            "-j",
        ],
        capture_output=True,
        text=True,
        cwd=str(tmp_path),
        timeout=120,
    )
    assert proc.returncode != 0, "broken template must never report success"
    assert "created" not in proc.stdout, proc.stdout

# ---------------------------------------------------------------------------
# Wave C2 (audit V14/C14): `create --creator/--title/...` must actually land
# in the created document — the pandoc docx route used to emit EMPTY
# dc:title/dc:creator elements and silently drop the metadata; the core_props
# surgery fills them (and --company/--manager go to docProps/app.xml).  The
# pandoc→odt route has no properties surface and must report ENG-W-012
# instead of dropping silently.
# ---------------------------------------------------------------------------


@needs_binary
@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_create_docx_metadata_applies(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n\nHello world\n")
    out, data = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "docx",
         "--creator", "Auditor", "--title", "Created Doc",
         "--subject", "Subj", "--keywords", "k1,k2", "--category", "Cat",
         "--company", "ACME", "--manager", "Boss"],
        tmp_path, ".docx",
    )
    _validate_ok(out)
    d = docx.Document(str(out))
    cp = d.core_properties
    assert cp.author == "Auditor"  # dc:creator
    assert cp.title == "Created Doc"
    assert cp.subject == "Subj"
    assert cp.keywords == "k1,k2"
    assert cp.category == "Cat"
    # company/manager are EXTENDED (app.xml) properties — python-docx has no
    # API for them; assert at the XML level.
    with zipfile.ZipFile(out) as z:
        app = z.read("docProps/app.xml").decode()
    assert "<Company>ACME</Company>" in app
    assert "<Manager>Boss</Manager>" in app
    # The surgery succeeded — no ENG-W-012 "not applied" warning.
    diags = data.get("diagnostics") or []
    assert not [x for x in diags if x.get("code") == "ENG-W-012"], diags
    # Content still loads (the surgery is package-level, not a rewrite).
    assert any("Hello world" in p.text for p in d.paragraphs)


@needs_binary
@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
def test_create_xlsx_metadata_applies(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,value\nalpha,1\n")
    out, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "xlsx",
         "--creator", "Auditor", "--title", "Created Sheet"],
        tmp_path, ".xlsx",
    )
    _validate_ok(out)
    wb = openpyxl.load_workbook(str(out))
    assert wb.properties.creator == "Auditor"
    assert wb.properties.title == "Created Sheet"


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_pptx_metadata_applies(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))
    out, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "pptx",
         "--creator", "Auditor", "--title", "Created Deck"],
        tmp_path, ".pptx",
    )
    _validate_ok(out)
    p = PptxPresentation(str(out))
    assert p.core_properties.author == "Auditor"
    assert p.core_properties.title == "Created Deck"


@needs_binary
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_create_odt_metadata_warns(tmp_path):
    """pandoc→odt has no document-properties surface: requesting properties
    must report ENG-W-012 on the result (honest warning, never a silent
    drop) — the creation itself still succeeds."""
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n")
    out, data = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "odt",
         "--creator", "Auditor"],
        tmp_path, ".odt",
    )
    _check_odf(out, "odt")
    diags = data.get("diagnostics") or []
    assert any(x.get("code") == "ENG-W-012" for x in diags), diags
