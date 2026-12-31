# SPDX-License-Identifier: MIT OR Apache-2.0
"""A3 (workplan 2026-12-30) create-path oracle — CSV/TSV → pptx slide table.

The A3 item: "CSV/TSV create for pptx silently produces 0 rows" (report 06
N9–N13 / F16 family).  Empirically the pre-A3 create path was NOT silent —
`create --format pptx --source-type csv` refused CLI-E-001 — and the fix
lands the workplan's PREFERRED route: the mapping.  The W2 table import
(`table_import`) parses the source into a Spreadsheet IR and the native pptx
writer renders it as a real DrawingML table:

- one slide per sheet (a markdown-table source with several pipe tables
  produces several slides — nothing the import parsed is silently dropped);
- the sheet's header row is the table's FIRST row and the table carries
  `firstRow="1"` (consistent with the xlsx/ods surface, where the header is
  data row 0);
- the field delimiter is sniffed from the first line (tabs and no commas →
  tab) — one sniff shared by the xlsx/ods/pptx routes;
- empty/whitespace input refuses ENG-E-021 — the csv/tsv→pptx path can never
  silently produce a 0-row deck;
- the ragged-row width is data: rows are padded with empty cells.

The read-back ground truth is python-pptx 1.0.2 itself: `GraphicFrame.table`
must expose the row/col counts and the cell texts, `Table.first_row` the
header flag.  Plus `stichos validate` must be clean on every created deck.
"""

import json
import os
import pathlib
import shutil
import subprocess

import pytest

try:
    from pptx import Presentation as PptxPresentation
except ImportError:  # pragma: no cover
    PptxPresentation = None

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


def _create_and_copy(args, tmp_path, suffix):
    """Run `stichos create ... -j`; expect success; copy the blob out."""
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
    out = tmp_path / f"created{suffix}"
    shutil.copy(blobs[0], out)
    return out, data


def _validate_ok(path):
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


def _deck_table(slide):
    """The first GraphicFrame table on a slide (or None)."""
    for shape in slide.shapes:
        if shape.has_table:
            return shape.table
    return None


def _grid(table):
    return [[table.cell(r, c).text for c in range(len(table.columns))]
            for r in range(len(table.rows))]


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_csv_to_pptx_table_python_pptx_readback(tmp_path):
    src = tmp_path / "data.csv"
    src.write_text("name,score\nalice,42\nbob,17\n")
    out, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)
    deck = PptxPresentation(str(out))
    assert len(deck.slides) == 1, f"one slide for a one-sheet CSV: {len(deck.slides)}"
    table = _deck_table(deck.slides[0])
    assert table is not None, "slide 0 must carry a table (python-pptx GraphicFrame.table)"
    # 3 rows (header first) × 2 cols, cell texts verbatim.
    assert len(table.rows) == 3, f"header + 2 data rows: {len(table.rows)}"
    assert len(table.columns) == 2, f"two columns: {len(table.columns)}"
    grid = _grid(table)
    assert grid == [
        ["name", "score"],
        ["alice", "42"],
        ["bob", "17"],
    ], grid
    # The header row is flagged (firstRow="1") — python-pptx reads it.
    assert table.first_row is True, f"first_row flag: {table.first_row}"


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_tsv_to_pptx_sniffs_tab_delimiter(tmp_path):
    # A tab-only file must split into columns — never collapse to one column
    # with embedded tabs (the silent mis-parse class A3 fixes).
    src = tmp_path / "data.tsv"
    src.write_text("name\tscore\nalice\t42\nbob\t17\n")
    out, _ = _create_and_copy(
        ["--source-type", "csv", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)
    deck = PptxPresentation(str(out))
    table = _deck_table(deck.slides[0])
    assert table is not None
    assert len(table.columns) == 2, f"tab delimiter must split columns: {len(table.columns)}"
    assert _grid(table) == [
        ["name", "score"],
        ["alice", "42"],
        ["bob", "17"],
    ], _grid(table)


@needs_binary
@pytest.mark.skipif(PptxPresentation is None, reason="python-pptx not installed")
def test_create_markdown_table_to_pptx_one_slide_per_table(tmp_path):
    src = tmp_path / "data.md"
    src.write_text("| a | b |\n|---|---|\n| 1 | 2 |\n\n| c | d |\n| - | - |\n| 3 | 4 |\n")
    out, _ = _create_and_copy(
        ["--source-type", "markdown-table", "--source", str(src), "--format", "pptx"],
        tmp_path,
        ".pptx",
    )
    _validate_ok(out)
    deck = PptxPresentation(str(out))
    assert len(deck.slides) == 2, f"two pipe tables → two slides: {len(deck.slides)}"
    grid0 = _grid(_deck_table(deck.slides[0]))
    grid1 = _grid(_deck_table(deck.slides[1]))
    assert grid0 == [["a", "b"], ["1", "2"]], grid0
    assert grid1 == [["c", "d"], ["3", "4"]], grid1


@needs_binary
def test_create_empty_csv_to_pptx_refuses_honestly(tmp_path):
    # The acceptance bar (workplan A3): the csv/tsv→pptx path never silently
    # produces a 0-row deck — an empty source refuses with a diagnostic.
    for content in ("", "   \n\n", ",,\n,,\n"):
        src = tmp_path / "empty.csv"
        src.write_text(content)
        proc = subprocess.run(
            [str(STICHOS), "create", "--source-type", "csv", "--source", str(src),
             "--format", "pptx", "-j"],
            capture_output=True,
            text=True,
            cwd=str(tmp_path),
            timeout=180,
        )
        assert proc.returncode == 1, f"empty CSV must exit 1: {proc.stdout}"
        data = json.loads(proc.stdout)
        assert data.get("status") == "error", data
        codes = [d.get("code") for d in data.get("diagnostics") or []]
        assert "ENG-E-021" in codes, f"expected ENG-E-021, got {codes}"
