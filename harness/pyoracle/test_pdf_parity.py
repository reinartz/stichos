# SPDX-License-Identifier: MIT OR Apache-2.0
"""W7 PDF parity oracle: run stichos PDF routes (form fill, redaction,
annotation listing), then read the results back with pikepdf — an
independent PDF library — and cross-check counts against the corpus.

* G1 — form fill read-back: /V replaced in place, stale /AP dropped, input
  file hash unchanged (the route writes a NEW file; append-only semantics).
* G2 — redaction read-back: the /Redaction marker object is present in the
  output (pikepdf orphan scan; the marker is not spliced into /Annots), and
  the input file hash is unchanged.
* G3 — annotation count cross-check over every corpus PDF blob: stichos
  `annots list` vs a pikepdf page-/Annots walk.  All blobs agree except
  `pdf-annot-damaged-pdf-001.pdf`, where stichos picks up an orphan
  annotation (GP-A-004) that a page walk cannot see — the divergence is
  asserted as measured, not wished away.

pikepdf is an oracle-only dependency; tests skip when it is not installed.
"""

import hashlib
import json
import os
import pathlib
import subprocess

import pytest

try:
    import pikepdf
except ImportError:  # pragma: no cover
    pikepdf = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent
CORPUS = REPO_ROOT / "corpus" / "blobs"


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

skip_no_pikepdf = pytest.mark.skipif(pikepdf is None, reason="pikepdf not installed")
skip_no_stichos = pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")


def _run(args):
    proc = subprocess.run(
        [str(STICHOS)] + args,
        capture_output=True,
        text=True,
    )
    return proc


def _sha256(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


# ---------------------------------------------------------------------------
# G1 — form fill read-back
# ---------------------------------------------------------------------------


def _build_form_pdf(path, field_name="FullName", value="", with_ap=True):
    """Build a one-page PDF with one AcroForm text field using pikepdf.

    pikepdf's `Pdf.new()` saves with a classic xref table (no /XRef stream),
    which is exactly what stichos's append-only incremental writer requires.
    A stale /AP appearance reference is added so the fill route's /AP-drop
    is independently verifiable.
    """
    pdf = pikepdf.Pdf.new()
    pdf.add_blank_page(page_size=(612, 792))

    ap = pikepdf.Dictionary()
    ap_stream = pikepdf.Stream(pdf, b"")
    ap[pikepdf.Name("/N")] = pdf.make_indirect(ap_stream)
    ap_obj = pdf.make_indirect(ap)

    field = pikepdf.Dictionary()
    field[pikepdf.Name("/FT")] = pikepdf.Name("/Tx")
    field[pikepdf.Name("/T")] = pikepdf.String(field_name)
    field[pikepdf.Name("/V")] = pikepdf.String(value)
    field[pikepdf.Name("/Rect")] = pikepdf.Array(
        [
            pikepdf.Real(72),
            pikepdf.Real(700),
            pikepdf.Real(300),
            pikepdf.Real(720),
        ]
    )
    if with_ap:
        field[pikepdf.Name("/AP")] = ap_obj
    field_obj = pdf.make_indirect(field)

    acroform = pikepdf.Dictionary()
    acroform[pikepdf.Name("/Fields")] = pikepdf.Array([field_obj])
    pdf.Root[pikepdf.Name("/AcroForm")] = pdf.make_indirect(acroform)
    pdf.save(path)


@skip_no_pikepdf
@skip_no_stichos
def test_form_fill_readback(tmp_path):
    src = tmp_path / "form.pdf"
    out = tmp_path / "filled.pdf"
    _build_form_pdf(src, field_name="FullName", value="Old Value")
    src_hash = _sha256(src)

    proc = _run(
        [
            "form", "fill",
            "--path", str(src),
            "--name", "FullName",
            "--value", "Ada Lovelace",
            "--output", str(out),
        ]
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert result["tool"] == "fill_form_field"
    assert result["accepted"] is True
    # The appearance warning must ride along: the route drops /AP without
    # regenerating an appearance stream.
    assert any(d["code"] == "PDF-W-008" for d in result["diagnostics"]), result["diagnostics"]

    # Input untouched (the route writes a new file; append-only semantics).
    assert _sha256(src) == src_hash, "form fill must not modify the source file"

    # Independent read-back with pikepdf.
    pdf = pikepdf.Pdf.open(out)
    fields = [
        o
        for o in pdf.objects
        if isinstance(o, pikepdf.Dictionary) and pikepdf.Name("/FT") in o
    ]
    assert len(fields) == 1, "expected exactly one form field in the output"
    f = fields[0]
    assert f["/T"] == "FullName"
    assert bytes(f["/V"]) == b"Ada Lovelace", "value must be replaced in place"
    assert pikepdf.Name("/AP") not in f, "stale /AP must be dropped"
    assert f["/FT"] == pikepdf.Name("/Tx"), "field type preserved"
    assert f["/Rect"] is not None, "field geometry preserved"


@skip_no_pikepdf
@skip_no_stichos
def test_form_fill_list_roundtrip(tmp_path):
    """`form list` sees what pikepdf sees (field name + current value)."""
    src = tmp_path / "form.pdf"
    _build_form_pdf(src, field_name="City", value="Helsinki")

    proc = _run(["form", "list", "--path", str(src)])
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert result["tool"] == "list_form_fields"
    assert result["has_acroform"] is True
    assert result["field_count"] == 1
    f = result["fields"][0]
    assert f["name"] == "City"
    assert f["type"] == "text"
    assert f["value"] == "Helsinki"
    assert f["obj_num"] > 0

    # Cross-check the object number against pikepdf: the field dict must
    # live at exactly that object number.
    pdf = pikepdf.Pdf.open(src)
    root_fields = pdf.Root["/AcroForm"]["/Fields"]
    assert len(root_fields) == 1
    field_obj = root_fields[0]
    assert isinstance(field_obj, pikepdf.Dictionary)
    assert field_obj["/T"] == "City"
    assert field_obj.objgen == (f["obj_num"], 0), "obj_num must match pikepdf's objgen"


# ---------------------------------------------------------------------------
# G2 — redaction read-back
# ---------------------------------------------------------------------------


def _build_text_pdf(path, text="SECRET LINE"):
    """One-page PDF with a text content stream (pikepdf, classic xref)."""
    pdf = pikepdf.Pdf.new()
    page = pdf.add_blank_page(page_size=(612, 792))
    content = pikepdf.Stream(
        pdf,
        f"BT /F1 12 Tf 72 740 Td ({text}) Tj ET".encode("utf-8"),
    )
    content_obj = pdf.make_indirect(content)
    page[pikepdf.Name("/Contents")] = content_obj
    pdf.save(path)


@skip_no_pikepdf
@skip_no_stichos
def test_redact_readback(tmp_path):
    src = tmp_path / "redact-src.pdf"
    out = tmp_path / "redacted.pdf"
    _build_text_pdf(src)
    src_hash = _sha256(src)

    proc = _run(
        [
            "annots", "redact",
            "--path", str(src),
            "--page", "1",
            "--rect", "0,0,612,792",
            "--output", str(out),
        ]
    )
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    assert result["tool"] == "redact_region"
    assert result["accepted"] is True

    # Input untouched.
    assert _sha256(src) == src_hash, "redaction must not modify the source file"

    # Independent read-back: the /Redaction marker object exists in the
    # output.  It is an appended orphan (not spliced into /Annots), so a
    # pikepdf object scan is the honest check.
    pdf = pikepdf.Pdf.open(out)
    markers = [
        o
        for o in pdf.objects
        if isinstance(o, pikepdf.Dictionary) and o.get("/Subtype") == pikepdf.Name("/Redaction")
    ]
    assert len(markers) >= 1, "/Redaction marker missing from the output"


# ---------------------------------------------------------------------------
# G3 — annotation count cross-check over the corpus
# ---------------------------------------------------------------------------


def _pikepdf_annotation_count(path):
    """Count annotations by walking each page's /Annots array."""
    pdf = pikepdf.Pdf.open(path)
    count = 0
    for page in pdf.pages:
        annots = page.get("/Annots")
        if annots is not None:
            try:
                count += len(annots)
            except Exception:
                pass
    return count


@skip_no_pikepdf
@skip_no_stichos
def test_annotation_count_cross_check_corpus():
    """stichos `annots list` vs pikepdf page walk, every corpus PDF blob.

    Measured divergence: `pdf-annot-damaged-pdf-001.pdf` carries an orphan
    annotation that is not referenced by any page /Annots array.  stichos
    picks it up (GP-A-004 orphan pickup); a pikepdf page walk cannot see it.
    The divergence is asserted as measured — if a future change closes it,
    this test fails and the registry entry can shrink.
    """
    blobs = sorted(CORPUS.glob("pdf-*.pdf"))
    assert len(blobs) >= 10, f"expected the PDF corpus, found {len(blobs)} blobs"

    damaged = "pdf-annot-damaged-pdf-001.pdf"
    checked = 0
    for blob in blobs:
        proc = _run(["annots", "list", "--path", str(blob)])
        assert proc.returncode == 0, f"{blob.name}: {proc.stderr}"
        stichos_count = json.loads(proc.stdout)["annotation_count"]
        pike_count = _pikepdf_annotation_count(blob)
        checked += 1
        if blob.name == damaged:
            assert stichos_count > pike_count, (
                f"{damaged}: orphan-pickup divergence closed? "
                f"stichos={stichos_count} pikepdf={pike_count} — "
                "shrink the documented divergence"
            )
        else:
            assert stichos_count == pike_count, (
                f"{blob.name}: stichos={stichos_count} pikepdf={pike_count}"
            )
    assert checked == len(blobs)