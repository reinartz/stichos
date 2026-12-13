#!/usr/bin/env bash
# parity_gate.sh — lib-parity verification & release gate (W10)
#
# Defined in docs/lib-parity-plan.md §4 (W10 — Verification & release gate).
# Runs the four gate checks and reports an honest summary:
#
#   1. Capability matrix complete — the docs/support-matrix.md table is an
#      exact two-way projection of gp_core::capability::CAPABILITIES
#      (nothing in the product missing from the doc, nothing in the doc
#      absent from the product, no duplicate rows on either side).
#   2. Guards green — the three capability guards (adapters-ooxml,
#      adapters-odf, adapters-pdf) plus the two per-op coverage nets
#      (ooxml_op_coverage, odf_op_coverage in real_corpus_apply).
#   3. Pyoracle green — harness/pyoracle pytest suite (python-lib read-back
#      oracle) against a built stichos binary.
#   4. Duplicate-part check — no ZIP-based corpus blob (docx/xlsx/pptx/
#      odt/ods/odp) carries a duplicate entry name (the OPC corruption
#      class in the lib-parity-plan §5 risk register).
#
# Usage: bash tools/parity_gate.sh
#
# Environment:
#   STICHOS_BIN   Path to a prebuilt stichos binary for the pyoracle check.
#                 When unset, the gate builds the debug binary itself.
#
# Exit codes:
#   0 — gate passes (all four checks green)
#   1 — gate fails (any check failed; every check still runs, none is skipped
#       silently — KI-09 doctrine)

set -uo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

PASS=0
FAIL=0
FAILED_NAMES=()
LOG="$(mktemp)"
trap 'rm -f "$LOG"' EXIT

# run_check <name> <cmd...> — run a command, log output, tally pass/fail.
run_check() {
    local name="$1"; shift
    echo ""
    echo "── $name"
    if "$@" > "$LOG" 2>&1; then
        local summary
        summary="$(grep -E "test result:|passed|FAIL|scanned|rows|entries" "$LOG" | tail -3)"
        [ -n "$summary" ] && echo "$summary" | sed 's/^/   /'
        echo "   PASS"
        PASS=$((PASS + 1))
    else
        echo "   FAIL — last output lines:"
        tail -15 "$LOG" | sed 's/^/   /'
        echo "   (full log: $LOG)"
        cp "$LOG" "parity_gate_fail.log"
        echo "   failure log saved to parity_gate_fail.log"
        FAIL=$((FAIL + 1))
        FAILED_NAMES+=("$name")
    fi
}

echo "=== stichos parity gate (lib-parity W10) ==="
echo "repo: $ROOT"

# ---------------------------------------------------------------------------
# Check 1 — capability matrix complete (two-way projection, no build needed)
# ---------------------------------------------------------------------------
matrix_check() {
    python3 - <<'PYEOF'
import re, sys
from collections import Counter
from pathlib import Path

src = Path("crates/gp-core/src/capability.rs").read_text()
src = re.sub(r"//[^\n]*", "", src)  # strip line comments (they contain parens)
m = re.search(r"pub const CAPABILITIES[^=]*=\s*&\[(.*?)\n\];", src, re.S)
if not m:
    print("MATRIX: FAIL — could not locate the CAPABILITIES const")
    sys.exit(1)

caps = []
cur_fmt = None
for mm in re.finditer(
    r'\(\s*"([a-z]+)"\s*,\s*&\[|\("([a-z_]+)"\s*,\s*FeatureState::(\w+)\)',
    m.group(1),
):
    if mm.group(1):
        cur_fmt = mm.group(1)
    else:
        if cur_fmt is None:
            print("MATRIX: FAIL — tuple before any format block")
            sys.exit(1)
        caps.append((cur_fmt.upper(), mm.group(2), mm.group(3)))

doc = Path("docs/support-matrix.md").read_text()
rows = []
in_table = False
for line in doc.splitlines():
    s = line.strip()
    if s.startswith("| Format | Feature | State |"):
        in_table = True
        continue
    if not in_table:
        continue
    if set(s) <= set("|-: "):
        continue
    if not s.startswith("|"):
        break
    cells = [c.strip() for c in s.strip("|").split("|")]
    if len(cells) != 3:
        print(f"MATRIX: FAIL — malformed table row: {line}")
        sys.exit(1)
    rows.append((cells[0], cells[1].strip("`"), cells[2]))

const_c = Counter(caps)
doc_c = Counter(rows)
missing = sorted(const_c - doc_c)   # product truth absent from the doc
extra = sorted(doc_c - const_c)     # doc claims absent from the product

print(f"CAPABILITIES entries: {len(caps)}  doc table rows: {len(rows)}")
bad = False
for item, n in missing:
    print(f"MATRIX: FAIL — {item} in CAPABILITIES but missing from support-matrix.md")
    bad = True
for item, n in extra:
    print(f"MATRIX: FAIL — {item} in support-matrix.md but not in CAPABILITIES")
    bad = True
if bad:
    sys.exit(1)
print("capability matrix: exact two-way projection (no drift, no duplicates)")
PYEOF
}
run_check "capability matrix complete (CAPABILITIES ↔ support-matrix.md)" matrix_check

# ---------------------------------------------------------------------------
# Check 2 — guards green (capability guards + per-op coverage nets)
# ---------------------------------------------------------------------------
run_check "capability guard (adapters-ooxml)" \
    cargo test -p adapters-ooxml --test capability_guard
run_check "capability guard (adapters-odf)" \
    cargo test -p adapters-odf --test capability_guard
run_check "capability guard (adapters-pdf)" \
    cargo test -p adapters-pdf --test capability_guard
run_check "op coverage net (ooxml_op_coverage)" \
    cargo test -p adapters-ooxml --test real_corpus_apply ooxml_op_coverage
run_check "op coverage net (odf_op_coverage)" \
    cargo test -p adapters-odf --test real_corpus_apply odf_op_coverage

# ---------------------------------------------------------------------------
# Check 3 — pyoracle green (python-lib read-back oracle vs built binary)
# ---------------------------------------------------------------------------
if [ -n "${STICHOS_BIN:-}" ]; then
    echo ""
    echo "── build stichos binary (STICHOS_BIN override: $STICHOS_BIN — build skipped)"
else
    run_check "build stichos binary (debug)" cargo build -p stichos
    export STICHOS_BIN="$ROOT/target/debug/stichos"
fi

pyoracle_check() {
    python3 -m pytest harness/pyoracle -q
}
run_check "pyoracle (harness/pyoracle)" pyoracle_check

# ---------------------------------------------------------------------------
# Check 4 — duplicate-part check (no duplicate ZIP entries in corpus blobs)
# ---------------------------------------------------------------------------
dedup_check() {
    python3 - <<'PYEOF'
import sys, zipfile
from collections import Counter
from pathlib import Path

root = Path("corpus/blobs")
if not root.is_dir():
    print("DEDUP: FAIL — corpus/blobs not found")
    sys.exit(1)

exts = {".docx", ".xlsx", ".pptx", ".odt", ".ods", ".odp"}
scanned = 0
dupes = []
for p in sorted(root.iterdir()):
    if p.suffix.lower() not in exts:
        continue
    scanned += 1
    try:
        with zipfile.ZipFile(p) as z:
            names = z.namelist()
    except zipfile.BadZipFile as e:
        print(f"DEDUP: FAIL — {p.name}: not a readable ZIP: {e}")
        sys.exit(1)
    dups = sorted(n for n, c in Counter(names).items() if c > 1)
    if dups:
        dupes.append((p.name, dups))

print(f"zip blobs scanned: {scanned} (of {sum(1 for p in root.iterdir() if p.is_file())} corpus blobs; PDFs are not ZIP and are out of scope)")
if dupes:
    for name, d in dupes:
        print(f"DEDUP: FAIL — {name}: duplicate entries {d}")
    sys.exit(1)
print("duplicate-part check: clean (no duplicate ZIP entries)")
PYEOF
}
run_check "duplicate-part check (corpus blobs)" dedup_check

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
echo ""
echo "=== Parity gate summary ==="
echo "checks passed: $PASS"
echo "checks failed: $FAIL"
if [ "$FAIL" -gt 0 ]; then
    echo "failed: ${FAILED_NAMES[*]}"
    echo "RESULT: FAIL"
    exit 1
fi
echo "RESULT: PASS — lib-parity release gate green"
exit 0