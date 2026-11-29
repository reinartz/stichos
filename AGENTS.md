# stichos

Stichos is a document fidelity tool: inspect, render, diff, and surgically edit Office and PDF
documents.  Feature-complete since version 0.2.0; current release 0.2.2; first public release
2026-10-17.  The Rust workspace lives in
`crates/`; `harness/`, `corpus/`, `docker/`, `baseline/`, `.github/` hold the Python fidelity
harness and supporting material.

## Source of truth

- `project_concept.md` — decisions D1–D29, architecture, verification log.  Claims there are
  marked measured/verified; do not add unverified claims.  If a decision changes, update the
  decision log (16) too.
- `brand.md` — identity rules; `assets/` holds the mark, wordmarks, lockups, generated rasters.
- Name is **always lowercase** `stichos`.  Never `Stichos`, never bold the wordmark (use ink vs
  paper).
- Voice: "proof", "render", "fidelity budget", "renderer provenance"; CLI verbs
  `inspect render diff apply doctor` (24 verbs incl. `verify`, `validate`, `finish`):
  `inspect region render diff doctor serve schema apply edit annotate revert journal perf create
  script update revisions annots review open sign verify validate finish`.

## Asset pipeline (run from `assets/`)

- `python3 wordmark.py` regenerates `wordmark*.svg` and `lockup*.svg` (needs PIL + fontconfig;
  picks Inter via fc-match). `*-outline.svg` files are generated: re-run the inkscape text-to-path
  loop in `wordmark.py`'s docstring after editing any wordmark/lockup SVG.
- `bash build-icons.sh` regenerates everything under `dist/icons/` (needs ImageMagick `magick`).
  Never hand-edit `dist/icons/`. `out/` is design-review scratch output — regenerable, not committed.
- `.icns` needs `iconutil` on macOS; not available on this Linux box.

## Brand rules agents break

- Exactly **one** vermilion (`#E2483A`) element per composition; vermilion on ink/paper only;
  never fill/gradient it.
- Never reintroduce Office blue or LibreOffice green.
- Palette: ink `#101A2E`, paper `#FBF7EE`, slate `#93A0B8`, surface `#F4F1EA`.
- Three icon tiers are measured, not decorative: Full ≥64px, Tight 16–48px, Glyph ≥20px
  (outline only).  Don't merge tiers or "simplify".
- Lockups must embed the Full-tier mark (Tight reads as a checkbox at lockup sizes).

## Workspace

9 Rust crates in the workspace (`crates/`):

| Crate | Purpose |
|-------|---------|
| `gp-core` | Core types, IR, diagnostics, traits, content-addressed store, PDF annotation model (C12), signature integrity (C13), context-budget envelope (C14), formula evaluator (C15), `ir_convert` |
| `adapters-ooxml` | OOXML (docx, xlsx, pptx), OPC, XML parsing, revision read/write (C11) |
| `adapters-odf` | ODF (odt, ods, odp), manifest, XML parsing, revision read/write |
| `adapters-pdf` | PDF parsing (parser, text, form, annot, outline, metadata, qpdf), incremental annot write-back |
| `engines` | Render engine abstraction (libreoffice, pandoc, chromium, typst live; ms-office COM on Windows host via logon-agent model) |
| `lint` | Fidelity linting (budget, ssim, contrast, font, diff, cropper) |
| `stichos-mcp` | MCP protocol (jsonrpc, dispatch, server, session/review incl. text-layer routes, tools, transport, http, spec) |
| `cli` | `stichos` binary — 24 verbs (inspect, region, render, diff, doctor, serve, schema, apply, edit, annotate, revert, journal, perf, create, script, update, revisions, annots, review, open, sign, verify, validate, finish) |
| `adapters-ooxfuzz` | Fuzzing harness for OOXML adapters (dev-only) |

Engines are spawned subprocesses, never linked; zero hard external deps.

## Development

- `cargo test --workspace --lib --no-fail-fast` — all lib tests (**2 393 pass / 0 fail / 2 ignored**, measured 2026-11-29; use `--no-fail-fast` — without it cargo stops at the first crate and undercounts)
- `cargo test -p stichos-mcp --lib` — MCP protocol tests (93 pass / 0 fails)
- `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` — lint
- `tools/check-deps.sh` — dependency DAG enforcement (exits 0)
- `tools/phase*_gate.sh` — phase gates where available
- Engines spawned as subprocesses; no hard external dependencies.

## Current status

- Test counts (measured 2026-11-29, post-§28): workspace lib **2 393 / 0 / 2 ignored** and
  workspace all-targets **2 700 / 0 / 4 ignored** (use `--no-fail-fast` — without it cargo stops
  at the first crate and undercounts), adapters-ooxml all-targets **547 / 0** (real_corpus_apply
  **68**, lib 390, property 23, pptx_write 15, xlsx_write 14, docx_read_surfacing 9,
  lossless_suite 17, docx_write 7, capability_guard 4), gp-core **680 / 0** all-targets
  (lib 677 + diag_registry 3), mcp **93 / 0**, cli **122 / 0** (package `stichos` is bin-only —
  its suite is invisible to `--lib` runs), oxfuzz **226 / 0**, pyoracle **61 / 0**, goldens
  `run_goldens.sh --check` **12 / 12**.
  Earlier "838/1" and the 2026-11-27 "2 388 / 2 fail" figures are superseded (see §§27–28).
- **T1-advanced track status:** §26.5 remediation items 1–7 landed and lead-verified 2026-11-29
  (commits `0035e44`…`e4a8f4c`): all writes byte-visible (openpyxl/python-docx/python-pptx probes),
  readers surface comments/revisions/drawings+media/hyperlinks/Sheet.*, capability matrix measured
  with both-direction guards, corpus net can fail (sweeps + bidirectional gap registry).
  **G-G (track exit) MET 2026-11-29**: the 37-commit batch landed on `main` via PR #19
  (rebase) plus follow-ups #20–#23, `parity.yml` ran green on a runner (46251927240;
  confirmation 46290640106), and the final independent re-verification (audit subagent +
  lead runtime probes, plan §28) found and fixed two real defects (cli fidelity-budget
  formula; golden bless leak). Grounded record: `docs/t1-advanced-plan.md` §§26–28.
- Version 0.2.2; `v0.2.2` tag published; repo public (flipped 2026-10-17).
