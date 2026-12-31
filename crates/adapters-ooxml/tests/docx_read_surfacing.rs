// SPDX-License-Identifier: MIT OR Apache-2.0
//! R26.5-4: DOCX read-path feature surfacing.
//!
//! Verifies that `docx_feature_nodes` (the API the `inspect` command uses to
//! weave features into the tagged IR tree) surfaces, for the real corpus:
//!
//! * `comment:<w:id>` per `w:comment` (author in `alt_text`)
//! * `revision:insert:<w:id>` / `revision:delete:<w:id>` per `w:ins`/`w:del`,
//!   including empty-body and self-closing ones (author + date in `alt_text`)
//! * `drawing:<name-or-id>` per `w:drawing` with bbox from `wp:extent`, plus a
//!   `media:<part-uri>` child when a `pic:blip/@r:embed` resolves through rels
//! * `hyperlink:<target>` per `w:hyperlink` (external via rels, `#anchor`
//!   internal). No corpus docx actually contains `w:hyperlink` (verified with
//!   regex over every corpus package), so hyperlinks are covered with a
//!   synthetic package built below, and every corpus file additionally
//!   asserts the zero-hyperlink ground truth.
//!
//! A `--styles`-block unit check lives in the CLI binary crate
//! (`build_styles_block` is private to `crates/cli` and therefore NOT
//! reachable from this integration test); the closest reachable equivalent —
//! that the reader populates `Document.resolved_styles` for the custom-styles
//! corpus files — is asserted here instead.

use std::io::{Cursor, Write};
use std::path::PathBuf;

use adapters_ooxml::docx::{docx_feature_nodes, DocxReader};
use gp_core::diagnostics::Severity;
use gp_core::ir::{Document, SectionItem, TaggedNode};
use gp_core::traits::Codec;

/// Resolve the corpus blobs directory (same pattern as real_corpus_apply.rs).
fn corpus_blobs() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let candidate = crate_dir.join("../..").join("corpus").join("blobs");
    if candidate.is_dir() {
        return candidate;
    }
    let candidate2 = crate_dir.join("../../..").join("corpus").join("blobs");
    if candidate2.is_dir() {
        return candidate2;
    }
    crate_dir.join("../../../corpus/blobs")
}

fn read_blob(name: &str) -> Vec<u8> {
    let path = corpus_blobs().join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e))
}

/// Parse OPC bytes and collect the feature tagged nodes.
fn feature_nodes_from_bytes(bytes: &[u8]) -> Vec<TaggedNode> {
    let pkg = adapters_ooxml::opc::parse_opc(bytes).expect("parse_opc");
    docx_feature_nodes(&pkg)
}

fn feature_nodes(name: &str) -> Vec<TaggedNode> {
    feature_nodes_from_bytes(&read_blob(name))
}

/// Flat list of tags (root feature nodes only).
fn tags(nodes: &[TaggedNode]) -> Vec<String> {
    nodes.iter().map(|n| n.tag.clone()).collect()
}

/// Find a node by exact tag.
fn find<'a>(nodes: &'a [TaggedNode], tag: &str) -> Option<&'a TaggedNode> {
    nodes.iter().find(|n| n.tag == tag)
}

fn count_prefix(nodes: &[TaggedNode], prefix: &str) -> usize {
    nodes.iter().filter(|n| n.tag.starts_with(prefix)).count()
}

// ---------------------------------------------------------------------------
// Comments
// ---------------------------------------------------------------------------

#[test]
fn comments_surfaced_with_author() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let n001 = feature_nodes("comments-annotations-docx-001.docx");
    assert_eq!(
        count_prefix(&n001, "comment:"),
        3,
        "001 must surface 3 comment nodes, got {:?}",
        tags(&n001)
    );
    for cid in 0..3 {
        let node = find(&n001, &format!("comment:{cid}")).expect("comment node");
        let author = node.alt_text.clone().unwrap_or_default();
        assert!(
            author.starts_with("bot-"),
            "comment:{cid} alt_text must carry the author, got {author:?}"
        );
    }

    let n002 = feature_nodes("comments-annotations-docx-002.docx");
    assert_eq!(
        count_prefix(&n002, "comment:"),
        5,
        "002 must surface 5 comment nodes"
    );
}

/// B3 (workplan 2026-12-30): the reader IR carries footnotes — the data
/// behind the CLI `--detail full` `surface.docx.footnotes[]` block.  The
/// pre-B3 reader never parsed `word/footnotes.xml` (every section shipped
/// `footnotes: vec![]`).  Corpus-backed: footnotes-endnotes-docx-001 carries
/// the two Word machinery entries (separator id -1, continuationSeparator
/// id 0) plus three real footnotes (ids 2/3/4) whose bodies must surface.
#[test]
fn footnotes_ir_carries_id_type_text() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let bytes = read_blob("footnotes-endnotes-docx-001.docx");
    let result = DocxReader::new().read(&bytes).expect("read footnotes docx");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
    let footnotes: Vec<&gp_core::ir::Footnote> = doc
        .sections
        .iter()
        .flat_map(|s| s.footnotes.iter())
        .collect();
    assert_eq!(footnotes.len(), 5, "expected 5 w:footnote entries");
    let by_id: std::collections::BTreeMap<String, &gp_core::ir::Footnote> = footnotes
        .iter()
        .map(|f| (f.reference_id.clone().expect("numeric id"), *f))
        .collect();
    // The Word machinery entries keep their raw w:type.
    assert_eq!(
        by_id["-1"].note_type.as_deref(),
        Some("separator"),
        "separator entry must carry its raw w:type"
    );
    assert_eq!(
        by_id["0"].note_type.as_deref(),
        Some("continuationSeparator"),
        "continuationSeparator entry must carry its raw w:type"
    );
    // The three real footnotes: normal (no w:type), with body text.
    for (id, marker) in [("2", "alpha"), ("3", "beta"), ("4", "gamma")] {
        let f = by_id[id];
        assert!(
            f.note_type.is_none(),
            "footnote {id} has no w:type in the fixture"
        );
        let text = f
            .content
            .iter()
            .filter_map(|item| match item {
                SectionItem::Paragraph(p) => {
                    Some(p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(marker),
            "footnote {id} body must mention {marker}, got {text:?}"
        );
    }
}

/// F1 (D2): the reader IR carries comment author AND body text — the data
/// behind the CLI `--detail full` `surface.<fmt>.comments[]` block (the
/// feature nodes above carry the author only). Corpus-backed: every comment
/// of comments-annotations-docx-001 must surface a non-empty author and its
/// body text (plus date/initials, which the fixture carries).
#[test]
fn comments_ir_carries_author_and_text() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let bytes = read_blob("comments-annotations-docx-001.docx");
    let result = DocxReader::new().read(&bytes).expect("read comments docx");
    let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
    assert_eq!(doc.comments.len(), 3, "expected 3 IR comments");
    for c in &doc.comments {
        assert!(
            c.author.starts_with("bot-"),
            "comment {} must carry the fixture author, got {:?}",
            c.comment_id,
            c.author
        );
        assert!(
            c.date.is_some() && c.initials.is_some(),
            "comment {} must carry the fixture date/initials",
            c.comment_id
        );
        let text: String = c
            .content
            .iter()
            .filter_map(|item| match item {
                SectionItem::Paragraph(p) => {
                    Some(p.runs.iter().map(|r| r.text.as_str()).collect::<String>())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(&format!("Comment {}", c.comment_id)),
            "comment {} must carry its body text, got {:?}",
            c.comment_id,
            text
        );
    }
}

// ---------------------------------------------------------------------------
// Revisions (w:ins / w:del)
// ---------------------------------------------------------------------------

fn assert_revisions(name: &str, inserts: &[&str], deletes: &[&str]) {
    let nodes = feature_nodes(name);
    let got_inserts: Vec<&str> = nodes
        .iter()
        .filter(|n| n.tag.starts_with("revision:insert:"))
        .map(|n| n.tag.as_str())
        .collect();
    let got_deletes: Vec<&str> = nodes
        .iter()
        .filter(|n| n.tag.starts_with("revision:delete:"))
        .map(|n| n.tag.as_str())
        .collect();
    for id in inserts {
        let tag = format!("revision:insert:{id}");
        assert!(
            got_inserts.contains(&tag.as_str()),
            "{name}: missing {tag}, got {got_inserts:?} / {got_deletes:?}"
        );
    }
    for id in deletes {
        let tag = format!("revision:delete:{id}");
        assert!(
            got_deletes.contains(&tag.as_str()),
            "{name}: missing {tag}, got {got_inserts:?} / {got_deletes:?}"
        );
    }
    assert_eq!(got_inserts.len(), inserts.len(), "{name}: insert count");
    assert_eq!(got_deletes.len(), deletes.len(), "{name}: delete count");
    // author + date must be in alt_text
    for node in nodes.iter().filter(|n| n.tag.starts_with("revision:")) {
        let alt = node.alt_text.clone().unwrap_or_default();
        assert!(
            alt.contains("author="),
            "{}: revision alt_text {alt:?}",
            node.tag
        );
        assert!(
            alt.contains("date="),
            "{}: revision alt_text {alt:?}",
            node.tag
        );
    }
}

#[test]
fn revisions_surfaced_corpus() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Counts match `<w:ins`/`<w:del` regex over word/document.xml.
    assert_revisions("revision-insert-docx-001.docx", &["9001"], &[]);
    assert_revisions("revision-delete-docx-001.docx", &[], &["9001"]);
    assert_revisions("revision-mixed-docx-001.docx", &["9001", "9003"], &["9002"]);
    assert_revisions(
        "revision-multi-author-docx-001.docx",
        &["9001", "9003"],
        &["9002"],
    );
    assert_revisions("tracked-changes-docx-001.docx", &["9001"], &["9002"]);
    assert_revisions(
        "tracked-changes-docx-002.docx",
        &["9001", "9003"],
        &["9002", "9004"],
    );
    assert_revisions(
        "tracked-changes-docx-003.docx",
        &["9001", "9003"],
        &["9002"],
    );
}

#[test]
fn revisions_surfaced_even_with_empty_content() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // Regression: the old tracked-change extraction dropped w:ins/w:del whose
    // text content was empty. The empty-body insert and the self-closing
    // table-row insert must still surface.
    assert_revisions("revision-empty-body-docx-001.docx", &["9001"], &[]);
    assert_revisions("revision-table-row-docx-001.docx", &["9001"], &[]);
}

// ---------------------------------------------------------------------------
// Drawings + media
// ---------------------------------------------------------------------------

#[test]
fn drawings_with_bbox_and_media_child() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    for name in [
        "image-textwrap-docx-001.docx",
        "image-textwrap-docx-002.docx",
    ] {
        let nodes = feature_nodes(name);
        let drawing = find(&nodes, "drawing:Picture 1")
            .unwrap_or_else(|| panic!("{name}: missing drawing:Picture 1, got {:?}", tags(&nodes)));
        // wp:extent 1828800 x 1371600 EMU → 144 x 108 pt (1 pt = 12700 EMU)
        let bbox = drawing.bbox.expect("drawing must carry wp:extent bbox");
        assert_eq!(bbox, [0.0, 0.0, 144.0, 108.0], "{name}: bbox");
        assert_eq!(
            drawing.children.len(),
            1,
            "{name}: expected exactly one media child"
        );
        assert_eq!(drawing.children[0].tag, "media:word/media/image1.png");
        assert_eq!(
            drawing.children[0].alt_text.as_deref(),
            Some("image/png"),
            "media child carries the resolved mime"
        );
    }
}

#[test]
fn smartart_drawings_surfaced_without_media() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    // SmartArt / shape-group drawings have wp:extent + wp:docPr but no
    // pic:blip r:embed, so they surface as drawing nodes without media kids.
    let n001 = feature_nodes("smartart-drawing-docx-001.docx");
    assert!(find(&n001, "drawing:Drawing 1").is_some(), "001: Drawing 1");
    assert!(find(&n001, "drawing:Drawing 2").is_some(), "001: Drawing 2");
    assert_eq!(count_prefix(&n001, "drawing:"), 2, "001: drawing count");

    let n002 = feature_nodes("smartart-drawing-docx-002.docx");
    assert_eq!(count_prefix(&n002, "drawing:"), 1, "002: drawing count");

    let n003 = feature_nodes("smartart-drawing-docx-003.docx");
    assert_eq!(count_prefix(&n003, "drawing:"), 2, "003: drawing count");
    let d4 = find(&n003, "drawing:Drawing 4").expect("003: Drawing 4 (diagram)");
    // Diagram relIds are not pic:blip r:embed → no media child nodes.
    assert!(
        d4.children.iter().all(|c| !c.tag.starts_with("media:")),
        "003: diagram must not produce media nodes"
    );

    // No docx in the corpus may produce a media node without a resolvable
    // blip → part match; every media node's URI must exist in the package.
    for name in [
        "image-textwrap-docx-001.docx",
        "image-textwrap-docx-002.docx",
        "smartart-drawing-docx-001.docx",
        "smartart-drawing-docx-002.docx",
        "smartart-drawing-docx-003.docx",
    ] {
        let bytes = read_blob(name);
        let pkg = adapters_ooxml::opc::parse_opc(&bytes).unwrap();
        let nodes = docx_feature_nodes(&pkg);
        for d in nodes.iter().filter(|n| n.tag.starts_with("drawing:")) {
            for m in d.children.iter().filter(|c| c.tag.starts_with("media:")) {
                let uri = m.tag.strip_prefix("media:").unwrap();
                assert!(
                    pkg.parts.iter().any(|p| p.uri == uri),
                    "{name}: media node {uri} must name an existing part"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Hyperlinks
// ---------------------------------------------------------------------------

/// No corpus docx contains a real `w:hyperlink` element (only style tokens in
/// settings.xml). Ground truth via regex over every corpus package; the
/// feature itself is covered by the synthetic test below.
#[test]
fn corpus_has_no_hyperlinks_ground_truth() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    for path in corpus_docx_files() {
        let bytes = std::fs::read(&path).unwrap();
        let nodes = feature_nodes_from_bytes(&bytes);
        assert_eq!(
            count_prefix(&nodes, "hyperlink:"),
            0,
            "{}: unexpected hyperlink nodes",
            path.display()
        );
    }
}

#[test]
fn hyperlinks_surfaced_synthetic() {
    let bytes = build_hyperlink_docx();
    let nodes = feature_nodes_from_bytes(&bytes);
    // External target resolved through word/_rels/document.xml.rels.
    let ext = find(&nodes, "hyperlink:https://example.com/spec")
        .unwrap_or_else(|| panic!("missing external hyperlink node, got {:?}", tags(&nodes)));
    assert_eq!(
        ext.alt_text.as_deref(),
        Some("external spec"),
        "display text"
    );
    // Internal anchor surfaced as `hyperlink:#<anchor>`.
    assert!(
        find(&nodes, "hyperlink:#chapter-2").is_some(),
        "missing internal anchor node, got {:?}",
        tags(&nodes)
    );
    assert_eq!(nodes.len(), 2, "exactly the two hyperlinks");
}

// ---------------------------------------------------------------------------
// Resolved styles (reachable stand-in for the CLI --styles block)
// ---------------------------------------------------------------------------

/// The `--styles` block builder (`build_styles_block`) is private to the CLI
/// binary crate and cannot be reached from this integration test — skipped
/// there for that reason. This asserts the data it consumes: the reader
/// populates `Document.resolved_styles` with named paragraph/character
/// styles for the custom-styles corpus files.
#[test]
fn resolved_styles_populated_for_custom_styles() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    for name in ["custom-styles-docx-001.docx", "custom-styles-docx-002.docx"] {
        let bytes = read_blob(name);
        let result = DocxReader::new().read(&bytes).expect("read_docx_full");
        let doc: Document = serde_json::from_slice(&result.ir).expect("deserialize");
        let resolved = doc
            .resolved_styles
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: resolved_styles must be populated"));
        assert!(
            !resolved.para_styles.is_empty(),
            "{name}: resolved paragraph styles must be non-empty"
        );
        assert!(
            !resolved.char_styles.is_empty(),
            "{name}: resolved character styles must be non-empty"
        );
        // Named styles from word/styles.xml must be present (by styleId).
        assert!(
            resolved.para_styles.contains_key("Heading1"),
            "{name}: expected named style Heading1, got {:?}",
            resolved.para_styles.keys().take(8).collect::<Vec<_>>()
        );
    }
}

// ---------------------------------------------------------------------------
// Robustness across the whole corpus
// ---------------------------------------------------------------------------

fn corpus_docx_files() -> Vec<PathBuf> {
    let dir = corpus_blobs();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {}", dir.display(), e))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("-docx-") && n.ends_with(".docx"))
        })
        .collect();
    files.sort();
    files
}

#[test]
fn all_corpus_docx_read_without_errors_and_features_are_robust() {
    if !corpus_blobs().is_dir() {
        eprintln!("skip: corpus blobs are gitignored and not generated in this environment");
        return;
    }
    let files = corpus_docx_files();
    // 41 is the manifest-derived docx count (corpus/manifests/*-docx-*.json).
    assert!(
        files.len() >= 41,
        "expected >= 41 corpus docx (manifest count), got {}",
        files.len()
    );
    for path in &files {
        let bytes = std::fs::read(path).unwrap();
        let result = DocxReader::new()
            .read(&bytes)
            .unwrap_or_else(|e| panic!("{}: read failed: {:?}", path.display(), e));
        let errors: Vec<_> = result
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "{}: ERROR diagnostics: {:?}",
            path.display(),
            errors
        );
        // Feature collection must not panic on any corpus package.
        let pkg = adapters_ooxml::opc::parse_opc(&bytes).expect("parse_opc");
        let _nodes = docx_feature_nodes(&pkg);
    }
}

// ---------------------------------------------------------------------------
// Synthetic docx builder (external + internal hyperlink)
// ---------------------------------------------------------------------------

fn build_hyperlink_docx() -> Vec<u8> {
    let cursor = Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(cursor);
    let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();

    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
    zw.start_file("[Content_Types].xml", opts).unwrap();
    zw.write_all(content_types.as_bytes()).unwrap();

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    zw.start_file("_rels/.rels", opts).unwrap();
    zw.write_all(root_rels.as_bytes()).unwrap();

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId10" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/spec" TargetMode="External"/>
</Relationships>"#;
    zw.start_file("word/_rels/document.xml.rels", opts).unwrap();
    zw.write_all(doc_rels.as_bytes()).unwrap();

    let document = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<w:body>
<w:p><w:hyperlink r:id="rId10" w:tooltip="spec"><w:r><w:rPr><w:rStyle w:val="Hyperlink"/></w:rPr><w:t>external spec</w:t></w:r></w:hyperlink></w:p>
<w:p><w:hyperlink w:anchor="chapter-2"><w:r><w:t>jump to chapter 2</w:t></w:r></w:hyperlink></w:p>
</w:body>
</w:document>"#;
    zw.start_file("word/document.xml", opts).unwrap();
    zw.write_all(document.as_bytes()).unwrap();

    let out = zw.finish().unwrap().into_inner();

    // Sanity: the synthetic package also reads cleanly through the reader.
    let result = DocxReader::new().read(&out).expect("synthetic docx reads");
    let errors: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "synthetic: {errors:?}");
    out
}
