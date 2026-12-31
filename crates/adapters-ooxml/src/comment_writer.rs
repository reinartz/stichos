// SPDX-License-Identifier: MIT OR Apache-2.0
//! OOXML comment write-back — add comments to docx files.
//!
//! Wave A4 (audit V3): the write path delegates to the canonical W3 docx
//! writer machinery — a [`gp_core::patch::PatchOp::DocxAddComment`] op routed
//! through `DocxPatchWriter` (`apply_add_comment` in docx_writer.rs).  That
//! route appends the comment to `word/comments.xml` (creating the part, its
//! document relationship and the content-type override when missing) and
//! anchors it with `commentRangeStart`/`commentRangeEnd` +
//! `commentReference` inside the target paragraph — the same implementation
//! the `apply` route, the CLI `edit --kind comment` sugar and the MCP
//! `add_comment` tool all share, so the surfaces cannot drift.
//!
//! Limitation (inherited from the op contract): the comment body is a single
//! paragraph of plain text; newlines inside it are preserved inside that one
//! paragraph.

use gp_core::diagnostics::{Diagnostic, Severity};
use gp_core::ir::{Comment, ElementId};

/// Result of adding a comment to a docx.
#[derive(Debug)]
pub struct AddCommentResult {
    pub output: Vec<u8>,
    pub accepted: bool,
    pub diagnostics: Vec<Diagnostic>,
    pub changed_parts: Vec<String>,
    pub unchanged_parts: Vec<String>,
    pub changed_element_ids: Vec<String>,
    pub stale_cached_values: Vec<String>,
    pub byte_diffs: Vec<PartByteDiff>,
    pub format: String,
    pub journal_id: Option<String>,
    pub ir_diff: Option<String>,
    pub invalidated_signatures: Vec<String>,
    pub tainted_parts: Vec<String>,
    pub policy_violations: Vec<String>,
    pub comment_id: String,
}

/// A byte diff for a single part.
#[derive(Debug, Clone)]
pub struct PartByteDiff {
    pub part: String,
    pub before: u64,
    pub after: u64,
}

/// Add a comment into a docx OPC package.
///
/// Wave A4: delegates to the canonical `DocxAddComment` writer route (see the
/// module doc).  An unresolvable anchor or a package-level failure returns
/// `Err` with registry diagnostics — never a silent success on unchanged
/// bytes (INV-2).
///
/// Returns the updated package bytes or an error.
pub fn add_comment_to_docx(
    bytes: &[u8],
    comment: &Comment,
    element_id: &ElementId,
    dry_run: bool,
) -> Result<AddCommentResult, Vec<Diagnostic>> {
    use crate::opc::parse_opc;

    let pkg = parse_opc(bytes).map_err(|e| e.clone())?;

    // Determine next comment ID (reporting only — the writer assigns it).
    let comment_id_num = next_comment_id(&pkg);

    // For dry_run, just return preview without writing.
    if dry_run {
        let ir_diff = format!(
            "comment {} (author={}) added to docx",
            comment_id_num,
            escape_xml_attr(&comment.author)
        );
        return Ok(AddCommentResult {
            output: bytes.to_vec(),
            accepted: true,
            diagnostics: vec![Diagnostic::new(
                "OOX-I001",
                Severity::Info,
                format!(
                    "DRY RUN: comment {} would be added (id={})",
                    comment.comment_id, comment_id_num
                ),
            )],
            changed_parts: vec!["word/comments.xml".to_string()],
            unchanged_parts: pkg.parts.iter().map(|p| p.uri.clone()).collect(),
            changed_element_ids: vec![element_id.to_string()],
            stale_cached_values: vec![],
            byte_diffs: vec![],
            format: "docx".to_string(),
            journal_id: None,
            ir_diff: Some(ir_diff),
            invalidated_signatures: vec![],
            tainted_parts: vec!["word/comments.xml".to_string()],
            policy_violations: vec![],
            comment_id: comment_id_num,
        });
    }

    // The canonical route: one PatchOp through DocxPatchWriter — the same
    // implementation the `apply` verb uses, so package/rels/CT/anchoring
    // behaviour is identical on every surface.
    let op = gp_core::patch::PatchOp::DocxAddComment {
        anchor: element_id.clone(),
        text: comment_plain_text(comment),
        author: Some(comment.author.clone()),
        initials: comment.initials.clone(),
        // The edit-sugar add_comment side path keeps the deterministic
        // documented default date (B4: the op field is optional) and the
        // plain-text body (B8: the rich-runs payload is an `apply`-wire
        // field only — the sugar carries no run formatting).
        date: None,
        runs: None,
    };
    let mut result = crate::docx_writer::DocxPatchWriter::new(&pkg, vec![op]).write()?;

    // Op-level refusals (e.g. OOX-E-081 bad anchor) arrive as Error-severity
    // diagnostics on an Ok result — surface them as Err so callers refuse
    // instead of persisting unchanged-or-broken bytes.
    let hard_errors: Vec<Diagnostic> = result
        .diagnostics
        .iter()
        .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
        .cloned()
        .collect();
    if !hard_errors.is_empty() {
        let mut all = hard_errors;
        all.extend(
            result
                .diagnostics
                .iter()
                .filter(|d| !matches!(d.severity, Severity::Error | Severity::Fatal))
                .cloned(),
        );
        return Err(all);
    }

    let changed_parts = result.modified_parts.clone();
    let unchanged_parts: Vec<String> = pkg
        .parts
        .iter()
        .map(|p| p.uri.clone())
        .filter(|u| !changed_parts.contains(u))
        .collect();
    let comments_after = crate::opc::parse_opc(&result.output)
        .ok()
        .and_then(|out| {
            out.parts
                .iter()
                .find(|p| p.uri == "word/comments.xml")
                .map(|p| p.data.len() as u64)
        })
        .unwrap_or(0);
    let comments_before = pkg
        .parts
        .iter()
        .find(|p| p.uri == "word/comments.xml")
        .map(|p| p.data.len() as u64)
        .unwrap_or(0);

    Ok(AddCommentResult {
        output: result.output,
        accepted: true,
        diagnostics: std::mem::take(&mut result.diagnostics),
        changed_parts,
        unchanged_parts,
        changed_element_ids: vec![element_id.to_string()],
        stale_cached_values: vec![],
        byte_diffs: vec![PartByteDiff {
            part: "word/comments.xml".to_string(),
            before: comments_before,
            after: comments_after,
        }],
        format: "docx".to_string(),
        journal_id: None,
        ir_diff: Some(format!(
            "comment {} (author={}) added, id={}",
            comment.comment_id,
            escape_xml_attr(&comment.author),
            comment_id_num
        )),
        invalidated_signatures: vec![],
        tainted_parts: vec!["word/comments.xml".to_string()],
        policy_violations: vec![],
        comment_id: comment_id_num,
    })
}

/// Flatten a [`Comment`]'s IR content to plain text for the single-paragraph
/// `DocxAddComment` op: runs concatenate, paragraphs join with newlines.
fn comment_plain_text(comment: &Comment) -> String {
    let mut out = String::new();
    for item in &comment.content {
        if let gp_core::ir::SectionItem::Paragraph(p) = item {
            if !out.is_empty() {
                out.push('\n');
            }
            out.extend(p.runs.iter().map(|r| r.text.as_str()));
        }
    }
    if out.is_empty() {
        "Comment added".to_string()
    } else {
        out
    }
}

/// Get the next comment ID from existing comments.xml.
fn next_comment_id(pkg: &crate::opc::OpcPackage) -> String {
    let max_id = pkg
        .parts
        .iter()
        .filter(|p| p.uri == "word/comments.xml")
        .flat_map(|p| extract_comment_ids(&p.data))
        .filter_map(|s| s.parse::<i64>().ok())
        .max()
        .unwrap_or(-1);
    (max_id + 1).to_string()
}

/// Extract comment IDs from XML data.
fn extract_comment_ids(data: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(data);
    let mut ids = Vec::new();
    let mut search: &str = &s;
    while let Some(pos) = search.find(r#"w:id="#) {
        let rest = &search[pos + 6..];
        if let Some(end) = rest.find('"') {
            ids.push(rest[..end].to_string());
            search = &rest[end + 1..];
        } else {
            break;
        }
    }
    ids
}

// Wave A4 (audit V3): the pre-A1 string-mutation helpers
// (format_comment_xml / build_comment_content_xml / create_comments_xml /
// append_comment_to_xml / update_document_with_comment_anchor /
// update_content_types_for_comments / escape_xml) are REMOVED — the write
// path now delegates to `DocxPatchWriter`'s DOM machinery, and the old
// string surgery (a) never wrote the comments relationship python-docx needs
// to see the part, (b) produced malformed XML when appending a second
// comment (a whole `w:comments` document was nested inside the existing
// root), and (c) anchored via a `w:anchorId` attribute real documents never
// carry.  Their unit tests went with them; the delegation is covered by
// `test_add_comment_to_docx_*` below plus the pyoracle e2e loadability tests.

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_comment_ids() {
        let data = b"<w:comments xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\n<w:comment w:id=\"0\" w:author=\"A\">1</w:comment>\n<w:comment w:id=\"5\" w:author=\"B\">2</w:comment>\n<w:comment w:id=\"3\" w:author=\"C\">3</w:comment>\n</w:comments>";
        let ids = extract_comment_ids(data);
        assert_eq!(ids, vec!["0", "5", "3"]);
    }

    #[test]
    fn test_next_comment_id() {
        use crate::opc::OpcPackage;
        let pkg = OpcPackage {
            parts: vec![],
            content_types: Default::default(),
            relationships: Default::default(),
            diagnostics: vec![],
        };
        assert_eq!(next_comment_id(&pkg), "0");

        let pkg_with_comments = OpcPackage {
            parts: vec![crate::opc::Part {
                uri: "word/comments.xml".to_string(),
                content_type: "application/xml".to_string(),
                data: b"<w:comments xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:comment w:id=\"42\" w:author=\"X\">test</w:comment></w:comments>".to_vec(),
            }],
            content_types: Default::default(),
            relationships: Default::default(),
            diagnostics: vec![],
        };
        assert_eq!(next_comment_id(&pkg_with_comments), "43");
    }

    #[test]
    fn test_escape_xml_attr() {
        assert_eq!(escape_xml_attr("a\"b"), "a&quot;b");
    }

    #[test]
    fn test_comment_plain_text() {
        let para = |text: &str| {
            gp_core::ir::SectionItem::Paragraph(gp_core::ir::Paragraph {
                id: ElementId::from_str("p:0"),
                runs: vec![gp_core::ir::Run {
                    color: None,
                    id: ElementId::from_str("r:0"),
                    text: text.to_string(),
                    bold: None,
                    italic: None,
                    font_name: None,
                    font_size_pt: None,
                    underline: None,
                    strikethrough: None,
                    style_name: None,
                    drawings: Vec::new(),
                }],
                page_number: None,
                style_name: None,
                numbering_info: None,
                hyperlinks: vec![],
            })
        };
        let mut comment = Comment {
            id: ElementId::from_str("test-1"),
            comment_id: "test-1".to_string(),
            author: "Reviewer".to_string(),
            date: Some("2025-01-01T00:00:00Z".to_string()),
            initials: Some("RV".to_string()),
            content: vec![],
        };
        assert_eq!(comment_plain_text(&comment), "Comment added");
        comment.content = vec![para("hello "), para("world")];
        assert_eq!(comment_plain_text(&comment), "hello \nworld");
    }

    // ---------------------------------------------------------------------
    // Wave A4: delegation e2e — add_comment_to_docx must produce a package
    // with the comments part, the document relationship, the content-type
    // override and the range-markup anchor (the python-docx loadability
    // contract; the full load read-back lives in harness/pyoracle).
    // ---------------------------------------------------------------------

    fn minimal_docx() -> Vec<u8> {
        use std::io::{Cursor, Write};
        let content_types = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;
        let root_rels = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
        let document = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>anchor text</w:t></w:r></w:p><w:sectPr/></w:body></w:document>"#;
        let mut parts: Vec<(String, Vec<u8>)> = vec![
            ("[Content_Types].xml".to_string(), content_types.to_vec()),
            ("_rels/.rels".to_string(), root_rels.to_vec()),
            ("word/document.xml".to_string(), document.to_vec()),
        ];
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::FileOptions::<()>::default();
            for (uri, data) in parts.drain(..) {
                zip.start_file(uri, opts).unwrap();
                zip.write_all(&data).unwrap();
            }
            zip.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn sample_comment(text: &str) -> Comment {
        Comment {
            id: ElementId::from_str("cmt-1"),
            comment_id: "cmt-1".to_string(),
            author: "Reviewer".to_string(),
            date: Some("2025-01-01T00:00:00Z".to_string()),
            initials: Some("RV".to_string()),
            content: vec![gp_core::ir::SectionItem::Paragraph(
                gp_core::ir::Paragraph {
                    id: ElementId::from_str("p:0"),
                    runs: vec![gp_core::ir::Run {
                        color: None,
                        id: ElementId::from_str("r:0"),
                        text: text.to_string(),
                        bold: None,
                        italic: None,
                        font_name: None,
                        font_size_pt: None,
                        underline: None,
                        strikethrough: None,
                        style_name: None,
                        drawings: Vec::new(),
                    }],
                    page_number: None,
                    style_name: None,
                    numbering_info: None,
                    hyperlinks: vec![],
                },
            )],
        }
    }

    #[test]
    fn test_add_comment_to_docx_writes_part_rels_and_anchor() {
        let bytes = minimal_docx();
        let res = add_comment_to_docx(
            &bytes,
            &sample_comment("delegated comment"),
            &ElementId::from_str("para:0"),
            false,
        )
        .expect("comment add must succeed on a valid anchor");
        assert_ne!(res.output, bytes);
        assert_eq!(res.comment_id, "0");

        let pkg = crate::opc::parse_opc(&res.output).expect("output must be OPC");
        let comments = pkg
            .parts
            .iter()
            .find(|p| p.uri == "word/comments.xml")
            .expect("comments part must exist");
        let cxml = String::from_utf8_lossy(&comments.data);
        assert!(cxml.contains("delegated comment"));
        assert!(cxml.contains("w:author=\"Reviewer\""));
        // The relationship python-docx follows to find the comments part.
        let rels = pkg
            .parts
            .iter()
            .find(|p| p.uri == "word/_rels/document.xml.rels")
            .expect("document rels must exist");
        let rxml = String::from_utf8_lossy(&rels.data);
        assert!(rxml.contains("relationships/comments"));
        // The content-type override.
        let ct = pkg
            .parts
            .iter()
            .find(|p| p.uri == "[Content_Types].xml")
            .expect("CT part");
        let ctx = String::from_utf8_lossy(&ct.data);
        assert!(ctx.contains("wordprocessingml.comments+xml"));
        // The range markup in the body.
        let doc = pkg
            .parts
            .iter()
            .find(|p| p.uri == "word/document.xml")
            .expect("document part");
        let dxml = String::from_utf8_lossy(&doc.data);
        assert!(dxml.contains("commentRangeStart"));
        assert!(dxml.contains("commentRangeEnd"));
        assert!(dxml.contains("commentReference"));
    }

    #[test]
    fn test_add_comment_to_docx_bad_anchor_refused() {
        let bytes = minimal_docx();
        let diags = add_comment_to_docx(
            &bytes,
            &sample_comment("orphan"),
            &ElementId::from_str("para:99"),
            false,
        )
        .expect_err("an unresolvable anchor must refuse (INV-2)");
        assert!(
            diags.iter().any(|d| d.code == "OOX-E-081"),
            "expected OOX-E-081, got {:?}",
            diags
        );
    }

    #[test]
    fn test_add_comment_to_docx_dry_run_does_not_write() {
        let bytes = minimal_docx();
        let res = add_comment_to_docx(
            &bytes,
            &sample_comment("preview"),
            &ElementId::from_str("para:0"),
            true,
        )
        .expect("dry run must succeed");
        assert_eq!(res.output, bytes);
    }
}
