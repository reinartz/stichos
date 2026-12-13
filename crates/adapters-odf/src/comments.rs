// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-odf: `office:annotation` (comment) surfacing for odt/ods/odp (W6.3).
//!
//! Mirrors the docx R26.5-4 feature-node pattern
//! (`adapters_ooxml::docx::docx_feature_nodes`): [`comment_feature_nodes`]
//! parses the package's `content.xml`, walks it in document order, and mints
//! one [`TaggedNode`] per `office:annotation` element:
//!
//! * tag `comment:<office:name>` when `office:name` is present and unique
//!   within the document;
//! * tag `comment:<n>` (0-based document-order index) for annotations
//!   without `office:name` and for every occurrence of a repeated name;
//!   in the pathological case where that index form would collide with an
//!   earlier name-derived tag, an occurrence suffix (`-2`, `-3`, …) is
//!   appended. Tags are therefore always unique.
//!
//! IDs are content-anchored ([`ElementId::derive`] over the annotation text
//! and its document-order index) — deterministic, never random. Element
//! matching is prefix-lenient (local name only): the crate's XML parser does
//! not resolve namespaces, and the `annotation` / `creator` / `date` / `p`
//! local names are unambiguous inside ODF `content.xml`.
//!
//! Best-effort: a missing or unparseable `content.xml` simply yields no
//! nodes; no diagnostics are produced.

use gp_core::ir::{ElementId, TaggedNode};
use std::collections::{BTreeMap, BTreeSet};

use super::manifest::OdfPackage;
use super::xml::{parse_xml, TagName, XmlNode};

/// A parsed `office:annotation` element from ODF `content.xml`.
#[derive(Debug, Clone, PartialEq)]
pub struct OdfAnnotation {
    /// 0-based document-order index of the annotation within `content.xml`.
    pub index: usize,
    /// `office:name` attribute value, when present.
    pub name: Option<String>,
    /// `dc:creator` text (local-name match, any prefix); empty when absent.
    pub author: String,
    /// `dc:date` text (local-name match, any prefix); `None` when absent.
    pub date: Option<String>,
    /// Concatenated text of the annotation's `text:p` descendants (any depth,
    /// except inside a nested `office:annotation`), joined with newlines.
    pub text: String,
}

impl OdfAnnotation {
    /// Content-anchored element ID derived from the annotation text and its
    /// document-order index (deterministic; never random). The odt IR
    /// `Comment.id` and the `comment:*` feature node share this recipe so
    /// both surfaces agree on one id per annotation.
    pub fn element_id(&self) -> ElementId {
        ElementId::derive("comment", &["comment", &self.index.to_string()], &self.text)
    }
}

/// Parse all `office:annotation` elements from the package's `content.xml`,
/// in document order. Best-effort: a missing or unparseable part yields an
/// empty vec.
pub fn collect_annotations(package: &OdfPackage) -> Vec<OdfAnnotation> {
    let Some(part) = package.parts.iter().find(|p| p.path == "content.xml") else {
        return Vec::new();
    };
    let Ok(xd) = parse_xml(&part.data) else {
        return Vec::new();
    };
    collect_annotations_from_root(&xd.root)
}

/// Walk an already-parsed `content.xml` root for `office:annotation` elements
/// in document order (used by the odt reader, which parses the part once and
/// reuses the tree).
pub fn collect_annotations_from_root(root: &XmlNode) -> Vec<OdfAnnotation> {
    let mut anns = Vec::new();
    let mut index = 0usize;
    walk_annotations(root, &mut anns, &mut index);
    anns
}

/// Resolve a unique identity string per annotation (parallel slice):
/// `office:name` when present and unique within the document, else the
/// 0-based document-order index. The feature-node tag is `comment:<identity>`
/// and the IR `Comment.comment_id` carries the same string. A pathological
/// collision (e.g. a unique `office:name` of `"3"` on a later annotation
/// versus the index-form tag of an earlier nameless one) gets an occurrence
/// suffix (`-2`, `-3`, …), so identities — and therefore tags — are always
/// unique.
pub fn annotation_idents(anns: &[OdfAnnotation]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for ann in anns {
        if let Some(name) = ann.name.as_deref() {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    let mut used: BTreeSet<String> = BTreeSet::new();
    anns.iter()
        .map(|ann| {
            let base = match ann.name.as_deref() {
                Some(name) if counts.get(name).copied() == Some(1) => name.to_string(),
                _ => ann.index.to_string(),
            };
            let mut ident = base.clone();
            let mut suffix = 2usize;
            while !used.insert(ident.clone()) {
                ident = format!("{base}-{suffix}");
                suffix += 1;
            }
            ident
        })
        .collect()
}

/// Mint one `comment:*` tagged node per `office:annotation` in the package's
/// `content.xml` (document order). `alt_text` carries the annotation text.
/// Best-effort: a missing or unparseable part yields zero nodes; no
/// diagnostics are produced.
pub fn comment_feature_nodes(package: &OdfPackage) -> Vec<TaggedNode> {
    let anns = collect_annotations(package);
    let idents = annotation_idents(&anns);
    anns.iter()
        .zip(idents)
        .map(|(ann, ident)| TaggedNode {
            id: ann.element_id(),
            tag: format!("comment:{ident}"),
            alt_text: Some(ann.text.clone()),
            bbox: None,
            children: vec![],
        })
        .collect()
}

// ---------------------------------------------------------------------------
// content.xml walking
// ---------------------------------------------------------------------------

fn walk_annotations(node: &XmlNode, anns: &mut Vec<OdfAnnotation>, index: &mut usize) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if name.local_name == "annotation" {
            anns.push(parse_annotation(*index, attributes, children));
            *index += 1;
        }
        for child in children {
            walk_annotations(child, anns, index);
        }
    }
}

fn parse_annotation(
    index: usize,
    attributes: &BTreeMap<TagName, String>,
    children: &[XmlNode],
) -> OdfAnnotation {
    let mut author = String::new();
    let mut date: Option<String> = None;
    for child in children {
        if let XmlNode::Element { name, .. } = child {
            let text = node_text(child);
            match name.local_name.as_str() {
                "creator" if author.is_empty() && !text.trim().is_empty() => author = text,
                "date" if date.is_none() && !text.trim().is_empty() => date = Some(text),
                _ => {}
            }
        }
    }
    let mut paras: Vec<String> = Vec::new();
    for child in children {
        collect_para_text(child, &mut paras);
    }
    OdfAnnotation {
        index,
        name: get_attr(attributes, "name").map(|s| s.to_string()),
        author,
        date,
        text: paras.join("\n"),
    }
}

/// Collect `text:p` text at any depth, stopping at nested `annotation`
/// elements (their text belongs to the nested annotation, not this one).
fn collect_para_text(node: &XmlNode, out: &mut Vec<String>) {
    if let XmlNode::Element { name, children, .. } = node {
        if name.local_name == "annotation" {
            return;
        }
        if name.local_name == "p" {
            let t = node_text(node);
            if !t.trim().is_empty() {
                out.push(t);
            }
            return;
        }
        for child in children {
            collect_para_text(child, out);
        }
    }
}

fn node_text(node: &XmlNode) -> String {
    let mut out = String::new();
    collect_text(node, &mut out);
    out
}

fn collect_text(node: &XmlNode, out: &mut String) {
    match node {
        XmlNode::Text { text, .. } => out.push_str(text),
        XmlNode::Element { children, .. } => {
            for child in children {
                collect_text(child, out);
            }
        }
        _ => {}
    }
}

fn get_attr<'a>(attributes: &'a BTreeMap<TagName, String>, local: &str) -> Option<&'a str> {
    for (key, val) in attributes {
        if key.local_name == local {
            return Some(val.as_str());
        }
    }
    None
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Build a minimal ODF (text) package around the given content.xml.
    fn build_odt(content: &str) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
        writer.start_file("content.xml", opts).unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        writer.start_file("META-INF/manifest.xml", opts).unwrap();
        writer
            .write_all(
                b"<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\"><manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.text\"/></manifest:manifest>",
            )
            .unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn parse_pkg(content: &str) -> OdfPackage {
        let data = build_odt(content);
        super::super::manifest::parse_odf(&data).expect("synthetic odf parses")
    }

    const NS_DECL: &str = concat!(
        "xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" ",
        "xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" ",
        "xmlns:dc=\"http://purl.org/dc/elements/1.1/\""
    );

    fn content_with_body(body: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?><office:document-content {ns}><office:body><office:text>{body}</office:text></office:body></office:document-content>",
            ns = NS_DECL
        )
    }

    /// Synthetic fixture exercising: unique office:name, missing office:name
    /// (index fallback), repeated office:name (index fallback for ALL
    /// occurrences), and a name/index tag collision (occurrence suffix).
    #[test]
    fn test_comment_feature_nodes_synthetic() {
        let body = concat!(
            "<text:p>Claim 1 <office:annotation office:name=\"alpha\">",
            "<dc:creator>bot-a</dc:creator><dc:date>2026-01-01T00:00:00</dc:date>",
            "<text:p>Comment A</text:p></office:annotation> tail</text:p>",
            "<text:p><office:annotation><dc:creator>bot-b</dc:creator>",
            "<text:p>Comment B</text:p></office:annotation></text:p>",
            "<text:p><office:annotation office:name=\"dup\"><text:p>Comment C1</text:p></office:annotation></text:p>",
            "<text:p><office:annotation office:name=\"dup\"><text:p>Comment C2</text:p></office:annotation></text:p>",
            "<text:p><office:annotation office:name=\"3\"><text:p>Collision</text:p></office:annotation></text:p>",
        );
        let pkg = parse_pkg(&content_with_body(body));
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 5, "all 5 annotations found in document order");
        assert_eq!(anns[0].name.as_deref(), Some("alpha"));
        assert_eq!(anns[0].author, "bot-a");
        assert_eq!(anns[0].date.as_deref(), Some("2026-01-01T00:00:00"));
        assert_eq!(anns[0].text, "Comment A");
        assert_eq!(anns[1].name, None, "annotation without office:name");
        assert_eq!(anns[1].author, "bot-b");
        assert_eq!(anns[2].text, "Comment C1");
        assert_eq!(anns[3].text, "Comment C2");

        let idents = annotation_idents(&anns);
        assert_eq!(idents[0], "alpha", "unique name used as identity");
        assert_eq!(idents[1], "1", "missing name falls back to index");
        assert_eq!(idents[2], "2", "repeated name falls back to index");
        assert_eq!(idents[3], "3", "repeated name falls back to index");
        assert_eq!(
            idents[4], "3-2",
            "name/index collision gets occurrence suffix"
        );

        let nodes = comment_feature_nodes(&pkg);
        assert_eq!(nodes.len(), 5);
        let tags: Vec<&str> = nodes.iter().map(|n| n.tag.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "comment:alpha",
                "comment:1",
                "comment:2",
                "comment:3",
                "comment:3-2"
            ]
        );
        // Uniqueness invariant.
        let mut unique = tags.clone();
        unique.sort_unstable();
        let before = unique.len();
        unique.dedup();
        assert_eq!(before, unique.len(), "tags must be unique");
        assert_eq!(nodes[0].alt_text.as_deref(), Some("Comment A"));
        assert!(nodes[0].children.is_empty());
        // IDs are content-anchored and stable across re-parses.
        let nodes2 = comment_feature_nodes(&pkg);
        assert_eq!(nodes[0].id, nodes2[0].id, "ids must be deterministic");
        assert_ne!(nodes[0].id, nodes[1].id, "distinct ids per annotation");
        for n in &nodes {
            assert!(n.id.as_str().starts_with("id-"));
        }
    }

    #[test]
    fn test_annotations_outside_body_and_lenient_dc_prefix() {
        // Annotation outside office:text (walk all of content.xml) and dc:
        // elements under a non-standard prefix (local-name matching).
        let content = format!(
            "<?xml version=\"1.0\"?><office:document-content {ns}><office:automatic-styles/><office:annotation office:name=\"loose\"><d:creator>carol</d:creator><text:p>Loose note</text:p></office:annotation><office:body><office:text><text:p>hi</text:p></office:text></office:body></office:document-content>",
            ns = NS_DECL
        );
        let pkg = parse_pkg(&content);
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].author, "carol", "dc: matched by local name");
        assert_eq!(anns[0].text, "Loose note");
        let nodes = comment_feature_nodes(&pkg);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].tag, "comment:loose");
    }

    #[test]
    fn test_multiple_text_paragraphs_joined() {
        let body = concat!(
            "<text:p><office:annotation office:name=\"multi\">",
            "<text:p>First para</text:p><text:p>Second para</text:p>",
            "</office:annotation></text:p>",
        );
        let pkg = parse_pkg(&content_with_body(body));
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 1);
        assert_eq!(anns[0].text, "First para\nSecond para");
    }

    #[test]
    fn test_no_annotations_yields_no_nodes() {
        let pkg = parse_pkg(&content_with_body("<text:p>No comments here</text:p>"));
        assert!(collect_annotations(&pkg).is_empty());
        assert!(comment_feature_nodes(&pkg).is_empty());
    }

    #[test]
    fn test_missing_or_broken_content_xml_is_best_effort() {
        // No content.xml at all.
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(cursor);
        let opts: zip::write::FileOptions<'_, ()> = zip::write::FileOptions::default();
        writer.start_file("META-INF/manifest.xml", opts).unwrap();
        writer.write_all(b"<manifest:manifest/>").unwrap();
        let data = writer.finish().unwrap().into_inner();
        let pkg = super::super::manifest::parse_odf(&data).expect("zip parses");
        assert!(collect_annotations(&pkg).is_empty());
        assert!(comment_feature_nodes(&pkg).is_empty());

        // Broken content.xml.
        let pkg = parse_pkg("<office:document-content><unclosed>");
        // Parse may succeed or fail; either way no panic and no nodes crash.
        let _ = collect_annotations(&pkg);
        let _ = comment_feature_nodes(&pkg);
    }

    fn get_corpus(name: &str) -> Option<Vec<u8>> {
        let path = format!("{}/../../corpus/blobs/{}", env!("CARGO_MANIFEST_DIR"), name);
        match std::fs::read(&path) {
            Ok(d) => Some(d),
            Err(_) => {
                eprintln!("SKIP: corpus fixture not found at {}", path);
                None
            }
        }
    }

    /// Corpus: comments-annotations-odt-001.odt carries 4 office:annotation
    /// elements (anno1..anno4).
    #[test]
    fn test_corpus_odt_comments_feature_nodes() {
        let Some(src) = get_corpus("comments-annotations-odt-001.odt") else {
            return;
        };
        let pkg = super::super::manifest::parse_odf(&src).expect("corpus odt parses");
        let anns = collect_annotations(&pkg);
        assert_eq!(anns.len(), 4, "corpus odt has 4 annotations");
        let nodes = comment_feature_nodes(&pkg);
        assert_eq!(nodes.len(), 4);
        let tags: Vec<&str> = nodes.iter().map(|n| n.tag.as_str()).collect();
        assert_eq!(
            tags,
            vec![
                "comment:anno1",
                "comment:anno2",
                "comment:anno3",
                "comment:anno4"
            ]
        );
        assert!(nodes[0]
            .alt_text
            .as_deref()
            .unwrap_or_default()
            .contains("Comment 1"));
        assert_eq!(anns[0].author, "bot-b");
    }

    /// Corpus: comments-annotations-ods-001.ods carries office:annotation
    /// elements (feature nodes are the uniform surfacing for ods).
    #[test]
    fn test_corpus_ods_comments_feature_nodes() {
        let Some(src) = get_corpus("comments-annotations-ods-001.ods") else {
            return;
        };
        let pkg = super::super::manifest::parse_odf(&src).expect("corpus ods parses");
        let nodes = comment_feature_nodes(&pkg);
        assert!(
            !nodes.is_empty(),
            "corpus ods should surface comment feature nodes"
        );
        assert!(nodes.iter().all(|n| n.tag.starts_with("comment:")));
    }

    /// Corpus: comments-annotations-odp-001.odp carries office:annotation
    /// elements (feature nodes are the uniform surfacing for odp).
    #[test]
    fn test_corpus_odp_comments_feature_nodes() {
        let Some(src) = get_corpus("comments-annotations-odp-001.odp") else {
            return;
        };
        let pkg = super::super::manifest::parse_odf(&src).expect("corpus odp parses");
        let nodes = comment_feature_nodes(&pkg);
        assert!(
            !nodes.is_empty(),
            "corpus odp should surface comment feature nodes"
        );
        assert!(nodes.iter().all(|n| n.tag.starts_with("comment:")));
    }
}
