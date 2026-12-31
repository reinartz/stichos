# SPDX-License-Identifier: MIT OR Apache-2.0
"""F1 read-surface oracle (gap D2): docx comment author/text read-back.

python-docx authors a comment (author + text + initials + date);
``stichos inspect --detail full`` must surface it on
``surface.docx.comments[]`` with author + text (+ date/initials), and the
default summary path must NOT emit the ``surface`` block at all (C14
discipline — the comments block grows the detail surface only).

Ground truth for the authored comment is python-docx itself (read back via
``document.comments``), cross-checked against the raw ``word/comments.xml``
part for the date attribute (python-docx exposes the timestamp as a
datetime, the part carries the W3CDTF string the surface emits).

This is the probe for the D2 finding: before F1 the comment author/text
were absent from every shipped surface (only a count + ``comment:<id>``
kind node); the capability matrix docx ``comments`` row rationale claimed
otherwise.

stdlib-only plus python-docx (no new deps).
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
except ImportError:  # pragma: no cover
    docx = None

PYORACLE_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = PYORACLE_DIR.parent.parent

_W_NS = "http://schemas.openxmlformats.org/wordprocessingml/2006/main"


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


def _needs(deps_ok):
    """Stack the skip conditions (ground-truth lib missing / stichos not built)."""

    def deco(fn):
        fn = pytest.mark.skipif(not deps_ok, reason="ground-truth library not installed")(fn)
        return pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")(fn)

    return deco


requires_docx = _needs(docx is not None)


def _inspect(path, extra_args=()):
    cmd = [str(STICHOS), "inspect", str(path), "--json", "--detail", "full", *extra_args]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    result = json.loads(proc.stdout)
    errors = [
        d for d in result.get("diagnostics") or [] if d.get("severity") == "error"
    ]
    assert not errors, errors
    return result


def _raw_comment_attrs(path):
    """Ground truth for the surface's date/initials: the RAW attribute set of
    the first ``w:comment`` in ``word/comments.xml`` (python-docx exposes the
    date as a datetime object, the part carries the W3CDTF string)."""
    with zipfile.ZipFile(path) as z:
        root = ET.fromstring(z.read("word/comments.xml"))
    comment = root.find(f"{{{_W_NS}}}comment")
    assert comment is not None
    return {k.split("}")[-1]: v for k, v in comment.attrib.items()}


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_comment_author_text_readback(tmp_path):
    """The D2 journey: python-docx authors a comment → stichos inspect reads
    author + text (+ date/initials) back on ``surface.docx.comments[]``."""
    src = tmp_path / "commented.docx"
    d = docx.Document()
    p = d.add_paragraph("Commented paragraph")
    d.add_comment(p.runs[0], text="reviewer note body", author="F1 Probe", initials="FP")
    d.save(src)

    # Ground truth: python-docx reads the authored comment back.
    d2 = docx.Document(src)
    oracle_comments = list(d2.comments)
    assert len(oracle_comments) == 1
    oracle = oracle_comments[0]
    assert oracle.text == "reviewer note body"
    assert oracle.author == "F1 Probe"

    # The shipped read surface: detail=full emits the comments block.
    result = _inspect(src)
    surface_comments = result["surface"]["docx"].get("comments")
    assert surface_comments is not None, (
        "surface.docx.comments must be emitted for a docx with comments (D2)"
    )
    assert len(surface_comments) == len(oracle_comments)
    sc = surface_comments[0]
    assert sc["author"] == oracle.author
    assert sc["text"] == oracle.text
    assert sc["comment_id"] == "0"
    assert isinstance(sc["id"], str) and sc["id"], "stable element id"

    # date/initials: emit-what-is-set — the fixture carries both; the surface
    # must match the raw part attributes exactly.
    raw = _raw_comment_attrs(src)
    assert sc.get("initials") == raw.get("initials")
    assert sc.get("date") == raw.get("date")
    assert sc["date"], "python-docx writes w:date; the surface must surface it"

    # The summary path must NOT emit the surface block (C14 discipline —
    # comments grow the detail surface only).
    cmd = [str(STICHOS), "inspect", str(src), "--json"]
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    assert proc.returncode == 0, proc.stderr
    summary = json.loads(proc.stdout)
    assert "surface" not in summary, "summary detail must not emit the comments surface"


@pytest.mark.skipif(docx is None, reason="python-docx not installed")
@pytest.mark.skipif(STICHOS is None, reason="stichos binary not built")
def test_docx_comments_absent_omits_block(tmp_path):
    """Emit-what-is-set at the block level: a docx WITHOUT comments must not
    carry a ``comments`` key on ``surface.docx`` (no fabricated empty list)."""
    src = tmp_path / "plain.docx"
    d = docx.Document()
    d.add_paragraph("no comments here")
    d.save(src)

    result = _inspect(src)
    assert "comments" not in result["surface"]["docx"], (
        "a comment-free docx must not emit a comments block"
    )