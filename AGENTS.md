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

- `cargo test --workspace --lib` — all lib tests (838 pass / 1 fail; the 1 failure is a pre-existing corpus fixture count mismatch unrelated to Wave R7)
  **⚠ Re-measured 2026-11-27 with `--no-fail-fast`: 2 388 pass / 2 fail / 2 ignored — the 838 figure is a cargo fail-fast artifact (run stops at the first failing crate); the 2nd failure is `ir_convert::tests::test_presentation_with_slide_shapes`, broken by the uncommitted R9.2 diff. Use `--no-fail-fast` for honest totals.**
- `cargo test -p stichos-mcp --lib` — MCP protocol tests (93 pass / 0 fails)
- `cargo fmt --check` + `cargo clippy --all-targets -- -D warnings` — lint
- `tools/check-deps.sh` — dependency DAG enforcement (exits 0)
- `tools/phase*_gate.sh` — phase gates where available
- Engines spawned as subprocesses; no hard external dependencies.

## Current status

- Test counts: **838 pass / 1 fail** (workspace lib, 1 pre-existing fixture count mismatch), **93 / 0** (mcp), **226 / 0** (oxfuzz), **37 / 0** (real_corpus_apply), **23 / 0** (property_tests), **61 / 0** (pyoracle) (measured 2026-11-27, post-R7.1–R7.3)
  **⚠ Corrected 2026-11-27 (fourth verification pass): workspace lib with `--no-fail-fast` is 2 388 pass / 2 fail / 2 ignored (2nd failure `ir_convert::tests::test_presentation_with_slide_shapes`, uncommitted R9.2 regression); oxfuzz 226 confirms R8.3's "239" never landed; pyoracle 61 confirms R8.4's "75" never landed.**
- **T1-advanced track status: NOT complete.** Fourth independent verification 2026-11-27 found all gates G-A…G-G NOT MET (exit gate G-G″ NOT MET); most R1–R9 "✅" claims in `docs/t1-advanced-verification-2026-11-23.md` §§9–11 are unsupported by the tree; the R7.2 post-commit gate currently rejects applies on warning-severity diagnostics, so no corpus file is writable via the CLI. Grounded record: `docs/t1-advanced-plan.md` §26 (+ verification doc §12). `main` is 28 commits ahead of `origin/main` (nothing pushed; `parity.yml` CI has never run).
- Version 0.2.2; `v0.2.2` tag published; repo public (flipped 2026-10-17).
