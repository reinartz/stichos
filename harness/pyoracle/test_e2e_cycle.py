# SPDX-License-Identifier: MIT OR Apache-2.0
"""Wave D3 e2e cycle oracle (audit §4 D3): the FULL lifecycle per format —
create → load in the python lib (or the stdlib structural gate for ODF) →
edit via `stichos apply` → reload + value assertion — for docx / xlsx / pptx
(the three formats the alignment audit's loadability doctrine names,
docs/alignment-audit-2026-12-13.md) plus the three ODF formats odt / ods /
odp (odt landed with D3; the ods/odp edit legs landed 2026-12-20 after the
csv→ods create-path fix — see the ods leg below).

Why this file exists: the write-parity oracles exercise single routes against
hand-built fixtures; the create-load oracles stop at the created package.
This loop is the check that a package stichos CREATES loads in the real
library, survives a real EDIT, and reloads with the edited VALUE visible —
the package-level regressions (broken rels / CT overrides / zip wiring, the
V1/V2 defect class) that no unit test sees.

Legs:

- docx:  markdown → docx (pandoc), python-docx load, `docx_add_paragraph`
         edit, reload + value assertion + `stichos validate` cross-check.
- xlsx:  csv → xlsx, openpyxl load, `set_cell_value` edit (the A2/V1
         shared-string route), reload + value assertion (neighbour cells
         untouched) + validate cross-check.
- pptx:  presentation IR → pptx, python-pptx DEEP WALK (the V2 lesson: a
         bare construct accepted broken packages), `set_slide_notes` edit
         (since G3/P3 the create route emits IR notes as notesSlide parts —
         the edit rewrites the existing part on demand), reload + deep walk
         again + notes value assertion + validate cross-check.
- odt:   markdown → odt (pandoc), stdlib structural load (odfpy is GPL-
         banned), `replace_text` edit addressed by the inspect-emitted
         element id (OD3-B doctrine), reload + structural + value check +
         `stichos validate` cross-check.  (History: `stichos validate` was
         once NOT wired for ODF — the OOXML package validator misread
         ODF's manifest-based layout with bogus orphan-part "errors".
         Fixed 2026-12-20: the CLI validate verb now routes odt/ods/odp
         bytes to `adapters_odf::validate`, so the ODF legs use the native
         validator cross-check alongside the stdlib structural gate.)
- ods:   csv → ods, stdlib structural load (odfpy is GPL-banned),
         `set_cell_value` edit addressed by the inspect-emitted FIRST cell
         id, reload + value assertion from content.xml (stdlib ElementTree;
         neighbour cells untouched) + `stichos validate` cross-check on the
         created AND edited packages.  (History: this leg stopped at
         create+structural-load until 2026-12-20 — the inspect-emitted first
         cell id was honestly refused ODF-E-021 "id present in IR but no
         matching DOM node" because the create path emitted
         `<table:table-column number-columns-repeated="1024"/>`, the reader
         mirrored a value-less pseudo-row of 1024 phantom cells ahead of the
         data, and the first id was a phantom.  Fixed Rust-side in
         `adapters-odf/src/create.rs`: the create path now emits bare
         `table:table-column` declarations (no pseudo-row), so the first
         inspect-emitted cell id is a real, resolvable cell.  Pseudo-cell ids
         on files that DO carry repeated column declarations — LibreOffice
         exports, corpus fixtures — stay honest ODF-E-021 refusals, pinned
         by `test_ods_pseudo_cell_honest_rejection`.)
- odp:   presentation IR → odp, stdlib structural load, `replace_text` edit
         addressed by the inspect-emitted shape id (shape ids are
         kind-degenerate: first-wins, so the first shape of the document —
         the title — is the addressable one), reload + value assertion
         (sibling slides preserved) + validate cross-check.

The CI job (.github/workflows/pr.yml `e2e-cycle`) runs this file on every PR
with a loud `pandoc --version` step so the docx/odt legs can never silently
skip in CI.  The file lives in harness/pyoracle/, so parity.yml's full
`pytest harness/pyoracle -q` picks it up on the scheduled job too (its
`_find_stichos` falls back to target/release — no change needed there).

PRESENTATION_IR is extracted from test_create_load.py with ast.literal_eval
(the lead's regex attempt truncated it; ast does not) so the two files can
never drift apart.
"""

import ast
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


def _extract_presentation_ir():
    """Pull the EXACT PRESENTATION_IR literal out of test_create_load.py."""
    src = (PYORACLE_DIR / "test_create_load.py").read_text(encoding="utf-8")
    for node in ast.parse(src).body:
        if isinstance(node, ast.Assign) and any(
            getattr(t, "id", None) == "PRESENTATION_IR" for t in node.targets
        ):
            return ast.literal_eval(node.value)
    raise ValueError(
        "PRESENTATION_IR not found as a module-level literal in "
        "test_create_load.py — the e2e pptx leg needs it"
    )


PRESENTATION_IR = _extract_presentation_ir()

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


def _apply_ops(src, ops, out):
    """The edit leg: `stichos apply --direct --output ... --json`.

    Success leg only — refusals exit 1 since Wave E3 (asserted below);
    the success checks are accepted=true + no error-severity
    diagnostics (INV-2)."""
    ops_path = pathlib.Path(str(out) + ".ops.json")
    ops_path.write_text(json.dumps(ops))
    proc = subprocess.run(
        [str(STICHOS), "apply", str(src), "--ops-file", str(ops_path),
         "--apply", "--direct", "--output", str(out), "--json"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, (
        f"apply failed (exit {proc.returncode}):\nstdout: {proc.stdout}\nstderr: {proc.stderr}"
    )
    result = json.loads(proc.stdout)
    assert result.get("accepted") is True, f"apply refused: {result.get('diagnostics')}"
    errors = [d for d in result.get("diagnostics") or [] if d.get("severity") == "error"]
    assert not errors, errors
    return result


def _validate_ok(path):
    """Cross-check the native gate on the EDITED package: `stichos validate`
    must report no errors (error_count variant — mirrors test_write_parity.py:
    template parts can carry pre-existing WARNINGS unrelated to the edit).
    Format-aware since 2026-12-20: odt/ods/odp route to the ODF validator
    (audit §11.4 item 2 fix), so the ODF legs can use this cross-check too
    (the stdlib structural gate in _check_odf still runs alongside).  The
    create self-gate already validated the CREATED package at creation time
    (A3), so only the edited output is re-validated here."""
    proc = subprocess.run(
        [str(STICHOS), "validate", str(path), "-j"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, (
        f"validate failed (exit {proc.returncode}):\nstdout: {proc.stdout}\nstderr: {proc.stderr}"
    )
    data = json.loads(proc.stdout)
    assert data.get("ok") is True, data
    assert data.get("error_count") == 0, data
    return data


def _check_odf(path, ext):
    """Stdlib-only ODF structural gate (mirrors test_create_load.py)."""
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
    """The V2 acceptance walk (mirrors test_create_load.py): slides→shapes
    AND masters→layouts — a bare Presentation() construct accepted the
    broken V2 package; the deep walk crashed on it."""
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


def _inspect_full(path):
    """`stichos inspect --detail full -j` — the B1/B2/B3 read surface."""
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(path), "--detail", "full", "-j"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, (
        f"inspect failed (exit {proc.returncode}):\nstdout: {proc.stdout}\nstderr: {proc.stderr}"
    )
    return json.loads(proc.stdout)


def _odt_paragraph_id(data, text):
    """The inspect-emitted id of the odt paragraph whose surfaced text
    equals `text` (surface.odt.sections[].paragraphs[] — B1 read surface;
    OD3-B id addressing, no positional guessing)."""
    odt = (data.get("surface") or {}).get("odt") or {}
    for section in odt.get("sections") or []:
        for para in section.get("paragraphs") or []:
            if para.get("text") == text:
                return para.get("id")
    return None


def _inspect_ids(path):
    """`stichos inspect <path> -j --ids` — the tagged (ir_convert-minted)
    element ids, in IR order.  ods/odp have no `--detail full` content
    surface yet (Wave B scoped it to docx/xlsx/pptx; odt's came with the
    e2e leg), so the ods/odp legs address elements through this walk."""
    proc = subprocess.run(
        [str(STICHOS), "inspect", str(path), "-j", "--ids"],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, (
        f"inspect failed (exit {proc.returncode}):\nstdout: {proc.stdout}\nstderr: {proc.stderr}"
    )
    return json.loads(proc.stdout)


def _first_element_of_kind(data, prefix):
    """The first inspect-emitted element whose kind starts with `prefix`
    (e.g. `cell:` / `shape:`), as an {id, kind, path} dict."""
    for e in data.get("element_ids") or []:
        if (e.get("kind") or "").startswith(prefix):
            return e
    return None


def _ods_grid(path):
    """Stdlib-only read of an ods content.xml grid (odfpy is GPL-banned —
    hand-rolled readers are the house doctrine): returns a list of rows,
    each a list of (office:string-value, office:value, visible-text) per
    `table:table-cell` in document order."""
    office = "urn:oasis:names:tc:opendocument:xmlns:office:1.0"
    table = "urn:oasis:names:tc:opendocument:xmlns:table:1.0"
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("content.xml"))
    grid = []
    for row in root.iter("{%s}table-row" % table):
        cells = []
        for cell in row.iter("{%s}table-cell" % table):
            cells.append(
                (
                    cell.get("{%s}string-value" % office),
                    cell.get("{%s}value" % office),
                    "".join(cell.itertext()),
                )
            )
        grid.append(cells)
    return grid


# ---------------------------------------------------------------------------
# docx — markdown → docx (pandoc) → python-docx → docx_add_paragraph → reload
# ---------------------------------------------------------------------------


@needs_binary
@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_e2e_docx_create_load_edit_reload(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n\nHello world\n")

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "docx"],
        tmp_path,
        ".docx",
    )

    # 2. load in the python lib
    doc = docx.Document(str(created))
    texts = [p.text for p in doc.paragraphs]
    assert any("Heading" in t for t in texts), texts
    assert any("Hello world" in t for t in texts), texts

    # 3. edit via stichos apply
    edited = tmp_path / "edited.docx"
    _apply_ops(
        created,
        [{"op": "docx_add_paragraph", "anchor": "para:0", "content": "E2E edit"}],
        edited,
    )
    _validate_ok(edited)

    # 4. reload + value assertion
    doc2 = docx.Document(str(edited))
    texts2 = [p.text for p in doc2.paragraphs]
    assert any("E2E edit" in t for t in texts2), texts2
    assert any("Hello world" in t for t in texts2), texts2  # sibling preserved


# ---------------------------------------------------------------------------
# xlsx — csv → xlsx → openpyxl → set_cell_value (A2/V1 shared-string route)
# ---------------------------------------------------------------------------


@needs_binary
@pytest.mark.skipif(openpyxl is None, reason="openpyxl not installed")
def test_e2e_xlsx_create_load_edit_reload(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,value\nalpha,1\nbeta,2\n")

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "xlsx"],
        tmp_path,
        ".xlsx",
    )

    # 2. load in the python lib
    wb = openpyxl.load_workbook(str(created))
    ws = wb.active
    assert str(ws["A1"].value) == "name"
    assert str(ws["A2"].value) == "alpha"
    assert str(ws["B1"].value) == "value"

    # 3. edit via stichos apply
    edited = tmp_path / "edited.xlsx"
    _apply_ops(
        created,
        [{"op": "set_cell_value", "cell": "A1", "value": "ALPHA-EDITED"}],
        edited,
    )
    _validate_ok(edited)

    # 4. reload + value assertion (neighbour cells untouched)
    wb2 = openpyxl.load_workbook(str(edited))
    ws2 = wb2.active
    assert ws2["A1"].value == "ALPHA-EDITED"
    assert str(ws2["A2"].value) == "alpha"
    assert str(ws2["B1"].value) == "value"
    assert str(ws2["B2"].value) == "1"


# ---------------------------------------------------------------------------
# pptx — presentation IR → pptx → python-pptx DEEP WALK → set_slide_notes
# ---------------------------------------------------------------------------


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_e2e_pptx_create_load_edit_reload(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )

    # 2. load in the python lib — the V2 deep walk
    p, texts, shape_count, layouts = _pptx_deep_walk(created)
    assert len(p.slides._sldIdLst) == 2
    assert shape_count >= 3
    assert layouts >= 1
    assert any("Created Title" in t for t in texts), texts
    # G3/P3: the IR notes survive create (the old route dropped them silently)
    assert p.slides[0].has_notes_slide, "created deck must expose the IR notes"
    assert p.slides[0].notes_slide.notes_text_frame.text == "created notes"

    # 3. edit via stichos apply (since G3/P3 the create route emits the IR
    # notes as a notesSlide part — the edit rewrites that existing part)
    edited = tmp_path / "edited.pptx"
    _apply_ops(
        created,
        [{"op": "set_slide_notes", "slide_id": "0", "notes": "E2E notes"}],
        edited,
    )
    _validate_ok(edited)

    # 4. reload + deep walk again + notes value assertion
    p2, texts2, shape_count2, layouts2 = _pptx_deep_walk(edited)
    assert len(p2.slides._sldIdLst) == 2
    assert shape_count2 == shape_count
    assert layouts2 == layouts
    assert any("Created Title" in t for t in texts2), texts2
    assert any("Second slide" in t for t in texts2), texts2  # sibling slide preserved
    notes = p2.slides[0].notes_slide.notes_text_frame.text
    assert notes == "E2E notes", f"set_slide_notes must replace the notes text, got {notes!r}"


# ---------------------------------------------------------------------------
# odt — markdown → odt (pandoc) → stdlib structural → replace_text (id-
# addressed, OD3-B) → reload + structural + value
# ---------------------------------------------------------------------------


@needs_binary
@pytest.mark.skipif(PANDOC is None, reason="pandoc not available")
def test_e2e_odt_create_load_edit_reload(tmp_path):
    src = tmp_path / "doc.md"
    src.write_text("# Heading\n\nHello world\n")

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "markdown", "--source", str(src), "--format", "odt"],
        tmp_path,
        ".odt",
    )

    # 2. structural load (odfpy is GPL-banned — stdlib gate, per precedent)
    _check_odf(created, "odt")

    # 3. edit via stichos apply — the inspect-emitted paragraph id (OD3-B)
    data = _inspect_full(created)
    para_id = _odt_paragraph_id(data, "Hello world")
    assert para_id, (
        f"no surface.odt paragraph with text 'Hello world': "
        f"{json.dumps((data.get('surface') or {}).get('odt'))[:400]}"
    )
    edited = tmp_path / "edited.odt"
    _apply_ops(
        created,
        [
            {
                "op": "replace_text",
                "elem": para_id,
                "old": "Hello world",
                "new": "ODF-E2E-EDITED",
            }
        ],
        edited,
    )

    # 4. reload + structural + value assertion + native validate cross-check
    _check_odf(edited, "odt")
    _validate_ok(edited)
    with zipfile.ZipFile(edited) as z:
        content = z.read("content.xml").decode()
    assert "ODF-E2E-EDITED" in content, "edited text missing from content.xml"
    assert "Hello world" not in content, "old text survived the replace"


# ---------------------------------------------------------------------------
# ods — csv → ods → stdlib structural → set_cell_value (id-addressed via the
# inspect-emitted FIRST cell id) → reload + value → validate
# ---------------------------------------------------------------------------


@needs_binary
def test_e2e_ods_create_load_edit_reload(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,value\nalpha,1\n")

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "ods"],
        tmp_path,
        ".ods",
    )

    # 2. structural load (odfpy is GPL-banned — stdlib gate) + native validate
    _check_odf(created, "ods")
    _validate_ok(created)

    # 3. edit via stichos apply — the inspect-emitted FIRST cell id.
    #    Pre-fix history: the create path emitted a repeated table-column,
    #    the reader mirrored a 1024-cell pseudo-row, and this first id was a
    #    phantom refused ODF-E-021.  Post-fix it must be the real (0,0)
    #    cell — the kind assertion below pins that no phantom row exists.
    data = _inspect_ids(created)
    first_cell = _first_element_of_kind(data, "cell:")
    assert first_cell, f"no cell ids emitted: {data.get('element_ids')}"
    assert first_cell["kind"] == "cell:0,0", (
        f"first cell must be the real (0,0) cell (no pseudo-row), got "
        f"{first_cell}"
    )
    edited = tmp_path / "edited.ods"
    _apply_ops(
        created,
        [{"op": "set_cell_value", "cell": first_cell["id"], "value": "E2E-EDITED"}],
        edited,
    )

    # 4. reload + structural + value assertion + native validate cross-check
    _check_odf(edited, "ods")
    _validate_ok(edited)
    grid = _ods_grid(edited)
    assert len(grid) == 2, f"expected 2 rows, got {grid}"
    sv, _float, text = grid[0][0]
    assert sv == "E2E-EDITED", f"edited value missing: {grid[0][0]}"
    assert text == "E2E-EDITED", f"visible text not synced: {grid[0][0]}"
    # neighbour cells untouched
    assert grid[0][1][2] == "value", f"B1 changed: {grid[0][1]}"
    assert grid[1][0][2] == "alpha", f"A2 changed: {grid[1][0]}"


# ---------------------------------------------------------------------------
# odp — presentation IR → odp → stdlib structural → replace_text (shape
# id-addressed) → reload + value → validate
# ---------------------------------------------------------------------------


@needs_binary
def test_e2e_odp_create_load_edit_reload(tmp_path):
    src = tmp_path / "pp-ir.json"
    src.write_text(json.dumps(PRESENTATION_IR))

    # 1. create
    created, _ = _create_and_copy(
        ["--source-type", "presentation", "--source", str(src), "--format", "odp"],
        tmp_path,
        ".odp",
    )

    # 2. structural load + native validate
    _check_odf(created, "odp")
    _validate_ok(created)

    # 3. edit via stichos apply — the inspect-emitted shape id.  Shape ids
    #    are kind-degenerate (first-wins), so this addresses the FIRST shape
    #    of the document: the slide-0 title.  replace_text refuses a no-match
    #    needle (ODF-E-021), so a misaddress would fail loudly, never pass.
    data = _inspect_ids(created)
    shape = _first_element_of_kind(data, "shape:")
    assert shape, f"no shape ids emitted: {data.get('element_ids')}"
    edited = tmp_path / "edited.odp"
    _apply_ops(
        created,
        [
            {
                "op": "replace_text",
                "elem": shape["id"],
                "old": "Created Title",
                "new": "ODP-E2E-EDITED",
            }
        ],
        edited,
    )

    # 4. reload + structural + value assertion + native validate cross-check
    _check_odf(edited, "odp")
    _validate_ok(edited)
    with zipfile.ZipFile(edited) as z:
        content = z.read("content.xml").decode()
    assert "ODP-E2E-EDITED" in content, "edited text missing from content.xml"
    assert "Created Title" not in content, "old text survived the replace"
    assert "Second slide" in content, "sibling slide not preserved"
    assert "Body text here" in content, "sibling shape not preserved"