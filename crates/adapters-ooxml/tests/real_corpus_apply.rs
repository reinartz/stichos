// SPDX-License-Identifier: MIT OR Apache-2.0
//! Corpus integration tests for the OOXML adapters.
//!
//! These tests verify that real corpus files can be read, written, and that
//! the patch operation actually modifies content.

use std::collections::BTreeMap;
use std::io::{Cursor, Write};
use std::path::PathBuf;

/// `[Content_Types].xml` never counts as a content change on its own (R2.1).
const CT_PART_URI: &str = "[Content_Types].xml";

/// Parse an OPC package into `uri -> raw bytes` (empty map when unparseable).
fn opc_part_map(data: &[u8]) -> BTreeMap<String, Vec<u8>> {
    match adapters_ooxml::opc::parse_opc(data) {
        Ok(pkg) => pkg.parts.into_iter().map(|p| (p.uri, p.data)).collect(),
        Err(_) => BTreeMap::new(),
    }
}

/// Per-part byte comparison of two OPC packages: URIs whose bytes differ, plus
/// URIs only present on one side (added/removed parts).  Sorted, deterministic.
fn per_part_changes(a: &[u8], b: &[u8]) -> Vec<String> {
    per_part_changes_maps(&opc_part_map(a), &opc_part_map(b))
}

/// [`per_part_changes`] against already-parsed part maps.
fn per_part_changes_maps(
    a: &BTreeMap<String, Vec<u8>>,
    b: &BTreeMap<String, Vec<u8>>,
) -> Vec<String> {
    let mut changed = Vec::new();
    for (uri, bytes) in a {
        match b.get(uri) {
            Some(other) if other == bytes => {}
            _ => changed.push(uri.clone()),
        }
    }
    for uri in b.keys() {
        if !a.contains_key(uri) {
            changed.push(uri.clone());
        }
    }
    changed.sort();
    changed
}

/// Changed parts excluding `[Content_Types].xml` — the (a) requirement's basis.
fn content_changes(changed: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|u| u.as_str() != CT_PART_URI)
        .cloned()
        .collect()
}

/// Decoded text of one OPC part, if present.
fn part_text(pkg_bytes: &[u8], uri: &str) -> Option<String> {
    opc_part_map(pkg_bytes)
        .get(uri)
        .map(|b| String::from_utf8_lossy(b).into_owned())
}

/// Concatenated decoded text of every part — the haystack for absent-before and
/// present-after marker checks.
fn parts_text(map: &BTreeMap<String, Vec<u8>>) -> String {
    let mut out = String::new();
    for bytes in map.values() {
        out.push_str(&String::from_utf8_lossy(bytes));
    }
    out
}

/// Strong corpus-apply verification, R26.5-3 / R2.1 doctrine: a corpus apply
/// assertion only means something if it can fail.  Every check returns its
/// reason instead of panicking so the sweep harness can reconcile failures with
/// the explicit gap registry.
///
/// 1. Output package is not empty (valid OPC).
/// 2. Output bytes differ from the original (patch made a change).
/// 3. No Error-severity diagnostics were emitted.
/// 4. Output re-parses as a valid OPC package.
/// 5. (a) At least one part OTHER than `[Content_Types].xml` differs byte-wise.
/// 6. (b) `marker` is absent from EVERY input part and present in the output
///    (absent-before / present-after — the absent half is new in R26.5-3).
/// 7. When `intended_text` is provided, the output contains that text in at
///    least one OPC part (inherited from the pre-R26.5-3 assertion).
/// 8. For removal ops, `removed` text is present before and absent after.
#[allow(clippy::too_many_arguments)]
fn check_apply_strong(
    original_data: &[u8],
    original_parts: &BTreeMap<String, Vec<u8>>,
    output_data: &[u8],
    diagnostics: &[gp_core::diagnostics::Diagnostic],
    test_name: &str,
    intended_text: Option<&str>,
    marker: Option<&str>,
    removed: Option<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    // 1. Output must not be empty
    if output_data.is_empty() {
        return Err(format!("{test_name}: output must not be empty"));
    }

    // 2. Output must differ from input — the patch made a real change
    if output_data == original_data {
        return Err(format!(
            "{test_name}: output is byte-identical to input — patch did not modify the document"
        ));
    }

    // 3. No Error-severity diagnostics
    let errors: Vec<String> = diagnostics
        .iter()
        .filter(|d| d.severity == gp_core::diagnostics::Severity::Error)
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect();
    if !errors.is_empty() {
        return Err(format!("{test_name}: Error diagnostics {errors:?}"));
    }

    // 4. Output must re-parse as valid OPC
    let out_map = opc_part_map(output_data);
    if out_map.is_empty() {
        return Err(format!("{test_name}: output must re-parse as valid OPC"));
    }

    // 5. (a) at least one non-CT part changed byte-wise
    let changed = per_part_changes_maps(original_parts, &out_map);
    let real_changes = content_changes(&changed);
    if real_changes.is_empty() {
        return Err(format!(
            "{test_name}: no content part changed (changed parts: {changed:?}; \
             [Content_Types].xml alone does not count)"
        ));
    }

    // 6. (b) intended marker: absent before, present after
    if let Some(mark) = marker {
        let before: Vec<&str> = original_parts
            .iter()
            .filter(|(_, bytes)| String::from_utf8_lossy(bytes).contains(mark))
            .map(|(uri, _)| uri.as_str())
            .collect();
        if !before.is_empty() {
            return Err(format!(
                "{test_name}: marker {mark:?} already present in INPUT parts {before:?} \
                 — absent-before cannot be proven"
            ));
        }
        if !out_map
            .values()
            .any(|b| String::from_utf8_lossy(b).contains(mark))
        {
            return Err(format!(
                "{test_name}: marker {mark:?} not found in any OPC part of output"
            ));
        }
    }

    // 7. Inherited present-after check for the op's intended text
    if let Some(text) = intended_text {
        let found = out_map
            .values()
            .any(|b| String::from_utf8_lossy(b).contains(text));
        if !found {
            return Err(format!(
                "{test_name}: intended text {text:?} not found in any OPC part of output"
            ));
        }
    }

    // 8. Removal ops: the payload disappears
    if let Some(gone) = removed {
        let present_before = original_parts
            .values()
            .any(|b| String::from_utf8_lossy(b).contains(gone));
        if !present_before {
            return Err(format!(
                "{test_name}: removal target {gone:?} not present in input — nothing to remove"
            ));
        }
        if out_map
            .values()
            .any(|b| String::from_utf8_lossy(b).contains(gone))
        {
            return Err(format!(
                "{test_name}: removed text {gone:?} still present in output"
            ));
        }
    }

    Ok(out_map)
}

/// Panicking wrapper over [`check_apply_strong`] for the single-file per-op
/// regression tests.  Replaces the pre-R26.5-3 `assert_patch_applied`, which
/// checked only (1)-(4)+(7) and therefore could not detect a silent no-op whose
/// zip container merely got re-compressed.
fn assert_apply_strong(
    original_data: &[u8],
    output_data: &[u8],
    diagnostics: &[gp_core::diagnostics::Diagnostic],
    test_name: &str,
    intended_text: Option<&str>,
    marker: Option<&str>,
) -> BTreeMap<String, Vec<u8>> {
    let original_parts = opc_part_map(original_data);
    check_apply_strong(
        original_data,
        &original_parts,
        output_data,
        diagnostics,
        test_name,
        intended_text,
        marker,
        None,
    )
    .unwrap_or_else(|reason| panic!("{reason}"))
}

// ---------------------------------------------------------------------------
// Byte-level XML structure checks (no parser dependency added; walks the
// serialized bytes with quote-aware tag scanning)
// ---------------------------------------------------------------------------

/// Local name of a possibly prefixed tag.
fn local_name(tag: &str) -> String {
    match tag.rsplit_once(':') {
        Some((_, local)) => local.to_string(),
        None => tag.to_string(),
    }
}

/// Ancestor element chain (innermost first, local names) of byte offset `pos`,
/// derived by scanning the serialized XML from the start.  Quote-aware, skips
/// comments / PIs / CDATA.  Elements whose opening tag starts at or after
/// `pos` are not counted.
fn ancestors_at(text: &str, pos: usize) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i >= pos {
            // everything from here on is at or after the needle
            break;
        }
        let rest = &text[i..];
        // comment
        if rest.starts_with("<!--") {
            let end = text[i..]
                .find("-->")
                .map(|e| i + e + 3)
                .unwrap_or(bytes.len());
            i = end;
            continue;
        }
        // processing instruction
        if rest.starts_with("<?") {
            let end = text[i..]
                .find("?>")
                .map(|e| i + e + 2)
                .unwrap_or(bytes.len());
            i = end;
            continue;
        }
        // CDATA / doctype
        if rest.starts_with("<![CDATA[") {
            let end = text[i..]
                .find("]]>")
                .map(|e| i + e + 3)
                .unwrap_or(bytes.len());
            i = end;
            continue;
        }
        if rest.starts_with("<!") {
            let end = text[i..]
                .find('>')
                .map(|e| i + e + 1)
                .unwrap_or(bytes.len());
            i = end;
            continue;
        }
        // find the tag's terminating '>' outside quoted attribute values
        let mut j = i + 1;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let c = bytes[j];
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == b'"' || c == b'\'' => quote = Some(c),
                None if c == b'>' => break,
                None => {}
            }
            j += 1;
        }
        let tag_body = &text[i + 1..j.min(bytes.len())];
        if let Some(closing) = tag_body.strip_prefix('/') {
            let name: String = closing
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '>')
                .collect();
            if stack
                .last()
                .map(|s| *s == local_name(&name))
                .unwrap_or(false)
            {
                stack.pop();
            } else {
                // malformed nesting: pop the matching ancestor if any
                if let Some(at) = stack.iter().rposition(|s| *s == local_name(&name)) {
                    stack.truncate(at);
                }
            }
        } else {
            let name: String = tag_body
                .chars()
                .take_while(|c| !(c.is_whitespace() || *c == '/' || *c == '>'))
                .collect();
            let self_closing = tag_body.ends_with('/');
            if name.is_empty() {
                // nothing to track
            } else if pos > i && pos < j {
                // `pos` is inside this start tag: the element itself counts as
                // the innermost enclosing element (attribute-value needles).
                stack.push(local_name(&name));
                break;
            } else if !self_closing && i < pos {
                stack.push(local_name(&name));
            }
        }
        i = j + 1;
        if i > pos {
            break;
        }
    }
    stack.reverse();
    stack
}

/// Verify that `needle` occurs in `part` and that its ancestor chain starts
/// exactly with `expected` (innermost first).  This is the correct-parent
/// assertion (c): a marker buried in the wrong element does not count.
fn check_chain(part: &str, needle: &str, expected: &[&str], what: &str) -> Result<(), String> {
    let pos = match part.find(needle) {
        Some(p) => p,
        None => return Err(format!("{what}: {needle:?} not found in part")),
    };
    let chain = ancestors_at(part, pos);
    let ctx = {
        let mut start = pos.saturating_sub(80);
        while !part.is_char_boundary(start) {
            start += 1;
        }
        let mut end = (pos + needle.len() + 40).min(part.len());
        while !part.is_char_boundary(end) {
            end += 1;
        }
        part[start..end].replace('\n', " ")
    };
    if chain.len() < expected.len() {
        return Err(format!(
            "{what}: {needle:?} ancestors are {chain:?}, expected prefix {expected:?} \
             (context: …{ctx}…)"
        ));
    }
    for (i, want) in expected.iter().enumerate() {
        if chain[i] != *want {
            return Err(format!(
                "{what}: {needle:?} ancestors are {chain:?}, expected prefix {expected:?} \
                 (context: …{ctx}…)"
            ));
        }
    }
    Ok(())
}

/// Read `attr="value"` from the opening tag that starts at `tag_start`.
fn attr_of_tag(tag_text: &str, attr: &str) -> Option<String> {
    let mut hay = tag_text;
    let pattern = format!("{attr}=\"");
    let at = hay.find(&pattern)?;
    hay = &hay[at + pattern.len()..];
    let end = hay.find('"')?;
    Some(hay[..end].to_string())
}

/// Resolve the corpus blobs directory.
///
/// Tries relative to CARGO_MANIFEST_DIR first, then falls back to
/// resolving from the workspace root (parent of crates/).
fn corpus_blobs() -> PathBuf {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Try: crates/adapters-ooxml/../../corpus/blobs
    let candidate1 = crate_dir.join("../..").join("corpus").join("blobs");
    if candidate1.is_dir() {
        return candidate1;
    }
    // Try: crates/adapters-ooxml/../../../corpus/blobs (nested)
    let candidate2 = crate_dir.join("../../..").join("corpus").join("blobs");
    if candidate2.is_dir() {
        return candidate2;
    }
    // Final fallback: absolute path from workspace root
    crate_dir.join("../../../corpus/blobs")
}

/// List corpus files matching the given extension, sorted for determinism.
fn corpus_files(ext: &str) -> Vec<PathBuf> {
    let blobs = corpus_blobs();
    let mut files: Vec<PathBuf> = if blobs.is_dir() {
        std::fs::read_dir(&blobs)
            .unwrap_or_else(|_| {
                panic!(
                    "corpus_blobs() should resolve to a directory: {}",
                    blobs.display()
                )
            })
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                if p.is_file() && p.extension().is_some_and(|e| e == ext) {
                    Some(p)
                } else {
                    None
                }
            })
            .collect()
    } else {
        vec![]
    };
    files.sort();
    files
}

/// Build a zip from a map of URI -> data bytes and return the raw bytes.
fn build_zip(uri_map: &std::collections::BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let inner = Vec::new();
    let cursor = Cursor::new(inner);
    let mut zip = zip::ZipWriter::new(cursor);
    let opts = zip::write::FileOptions::<()>::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o644);
    for (uri, data) in uri_map {
        zip.start_file(uri.as_str(), opts).expect("start zip file");
        zip.write_all(data).expect("write zip entry");
    }
    let cursor = zip.finish().expect("finish zip");
    cursor.into_inner()
}

// ---------------------------------------------------------------------------
// Docx tests
// ---------------------------------------------------------------------------

/// All corpus docx files are readable.
#[test]
fn corpus_docx_readable() {
    let files = corpus_files("docx");
    assert!(
        !files.is_empty(),
        "expected at least one docx in corpus/blobs"
    );
    for f in &files {
        let data = std::fs::read(f).expect("should be able to read corpus docx");
        // Verify it opens as a valid OPC package
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse docx");
        assert!(
            !pkg.parts.is_empty(),
            "docx should have parts: {:?}",
            f.file_name()
        );
    }
}

/// Docx round-trip: read a corpus file, write it back, verify output is valid.
#[test]
fn corpus_docx_roundtrip() {
    let files = corpus_files("docx");
    // Test the first docx file
    if let Some(ref f) = files.first() {
        let data = std::fs::read(f).expect("should be able to read corpus docx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse docx");
        let parts = pkg.parts;
        let uri_map: std::collections::BTreeMap<String, Vec<u8>> =
            parts.into_iter().map(|p| (p.uri.clone(), p.data)).collect();
        // Write it back
        let out_data = build_zip(&uri_map);
        // Verify the output is a valid zip
        let out_pkg =
            adapters_ooxml::opc::parse_opc(&out_data).expect("should parse round-trip docx");
        assert!(
            !out_pkg.parts.is_empty(),
            "round-trip docx should have parts"
        );
    }
}

/// After docx round-trip, _rels/.rels (if present) contains relationships.
#[test]
fn corpus_docx_rels_preserved() {
    let files = corpus_files("docx");
    if let Some(ref f) = files.first() {
        let data = std::fs::read(f).expect("should be able to read corpus docx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse docx");
        // Check original has _rels/.rels
        let has_rels = pkg.parts.iter().any(|p| p.uri == "_rels/.rels");
        if has_rels {
            let rels_part = pkg.parts.iter().find(|p| p.uri == "_rels/.rels").unwrap();
            let rels_content = String::from_utf8_lossy(&rels_part.data);
            // Should contain Relationship elements
            assert!(
                rels_content.contains("<Relationship"),
                "_rels/.rels should have relationships"
            );
        }
        // Round-trip
        let parts = pkg.parts;
        let uri_map: std::collections::BTreeMap<String, Vec<u8>> =
            parts.into_iter().map(|p| (p.uri.clone(), p.data)).collect();
        let out_data = build_zip(&uri_map);
        let out_pkg =
            adapters_ooxml::opc::parse_opc(&out_data).expect("should parse round-trip docx");
        let out_has_rels = out_pkg.parts.iter().any(|p| p.uri == "_rels/.rels");
        if has_rels {
            assert!(
                out_has_rels,
                "_rels/.rels should be preserved in round-trip"
            );
            let out_rels = out_pkg
                .parts
                .iter()
                .find(|p| p.uri == "_rels/.rels")
                .unwrap();
            let out_content = String::from_utf8_lossy(&out_rels.data);
            assert!(
                out_content.contains("<Relationship"),
                "round-trip _rels/.rels should have relationships"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Xlsx tests
// ---------------------------------------------------------------------------

/// All corpus xlsx files are readable.
#[test]
fn corpus_xlsx_readable() {
    let files = corpus_files("xlsx");
    assert!(
        !files.is_empty(),
        "expected at least one xlsx in corpus/blobs"
    );
    for f in &files {
        let data = std::fs::read(f).expect("should be able to read corpus xlsx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse xlsx");
        assert!(
            !pkg.parts.is_empty(),
            "xlsx should have parts: {:?}",
            f.file_name()
        );
    }
}

/// Xlsx round-trip: read, write back, verify valid output.
#[test]
fn corpus_xlsx_roundtrip() {
    let files = corpus_files("xlsx");
    if let Some(ref f) = files.first() {
        let data = std::fs::read(f).expect("should be able to read corpus xlsx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse xlsx");
        let parts = pkg.parts;
        let uri_map: std::collections::BTreeMap<String, Vec<u8>> =
            parts.into_iter().map(|p| (p.uri.clone(), p.data)).collect();
        let out_data = build_zip(&uri_map);
        let out_pkg =
            adapters_ooxml::opc::parse_opc(&out_data).expect("should parse round-trip xlsx");
        assert!(
            !out_pkg.parts.is_empty(),
            "round-trip xlsx should have parts"
        );
    }
}

// ---------------------------------------------------------------------------
// Pptx tests
// ---------------------------------------------------------------------------

/// All corpus pptx files are readable.
#[test]
fn corpus_pptx_readable() {
    let files = corpus_files("pptx");
    assert!(
        !files.is_empty(),
        "expected at least one pptx in corpus/blobs"
    );
    for f in &files {
        let data = std::fs::read(f).expect("should be able to read corpus pptx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse pptx");
        assert!(
            !pkg.parts.is_empty(),
            "pptx should have parts: {:?}",
            f.file_name()
        );
    }
}

/// Pptx round-trip: read, write back, verify valid output.
#[test]
fn corpus_pptx_roundtrip() {
    let files = corpus_files("pptx");
    if let Some(ref f) = files.first() {
        let data = std::fs::read(f).expect("should be able to read corpus pptx");
        let pkg = adapters_ooxml::opc::parse_opc(&data).expect("should parse pptx");
        let parts = pkg.parts;
        let uri_map: std::collections::BTreeMap<String, Vec<u8>> =
            parts.into_iter().map(|p| (p.uri.clone(), p.data)).collect();
        let out_data = build_zip(&uri_map);
        let out_pkg =
            adapters_ooxml::opc::parse_opc(&out_data).expect("should parse round-trip pptx");
        assert!(
            !out_pkg.parts.is_empty(),
            "round-trip pptx should have parts"
        );
    }
}

// ---------------------------------------------------------------------------
// DOCX semantic tests
// ---------------------------------------------------------------------------

/// test_docx_style_write — apply SetStyle PatchOp to a corpus docx, verify the
/// `<w:style>` element really lands inside `<w:styles>` (R26.5-3: strong net).
#[test]
fn test_docx_style_write() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    // Verify original has word/styles.xml
    let has_styles = pkg.parts.iter().any(|p| p.uri == "word/styles.xml");
    // Apply SetStyle PatchOp with a marker-unique style id
    let op = gp_core::patch::PatchOp::SetStyle {
        style_id: DOCX_STYLE_MARKER.into(),
        name: "ZZNET Style".into(),
        style_type: "paragraph".into(),
        based_on: Some("Normal".into()),
        bold: Some(true),
        italic: None,
        font_name: Some("Calibri".into()),
        font_size_pt: Some(14.0),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            let out = assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_docx_style_write",
                // The style element must now carry the marker style id.
                Some(DOCX_STYLE_MARKER),
                Some(DOCX_STYLE_MARKER),
            );
            // (c) correct parent: the marker lives on a w:style whose parent is
            // the w:styles root — not somewhere random.
            let styles = part_text_of(&out, "word/styles.xml").expect("word/styles.xml in output");
            check_chain(
                &styles,
                DOCX_STYLE_MARKER,
                &["style", "styles"],
                "test_docx_style_write",
            )
            .expect("SetStyle must land as <w:style> child of <w:styles>");
            // If the original had styles.xml, verify it still exists after patch
            if has_styles {
                assert!(
                    out.contains_key("word/styles.xml"),
                    "styles.xml should be preserved in patched docx"
                );
            }
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_docx_style_write: SetStyle should not produce errors: {:?} \
                 (and the Err arm means no output at all — the patch did not apply)",
                diags
            );
            panic!("test_docx_style_write: SetStyle must produce an output package");
        }
    }
}

/// test_docx_hyperlink_write — apply AddHyperlink PatchOp against a real
/// paragraph, verify the rel AND the `w:hyperlink` element (R26.5-3).
#[test]
fn test_docx_hyperlink_write() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    // A real paragraph target — ElementId::default() is a random id that matches
    // nothing, which is precisely the silent no-op the strong net must reject.
    let elem = docx_para_targets(&ir_doc(&pkg))
        .into_iter()
        .next()
        .expect("corpus docx has a targetable paragraph");
    // Apply AddHyperlink PatchOp
    let op = gp_core::patch::PatchOp::AddHyperlink {
        target: DOCX_LINK_TARGET.into(),
        elem: gp_core::ir::ElementId::from_str(&elem),
        tooltip: Some("ZZNET Tooltip".into()),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            let out = assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_docx_hyperlink_write",
                Some(DOCX_LINK_TARGET),
                Some(DOCX_LINK_MARKER),
            );
            // (c) correct parent: the rel exists and the w:hyperlink element in
            // document.xml points at exactly that rel id.
            let rels = part_text_of(&out, "word/_rels/document.xml.rels")
                .expect("document.xml.rels in output");
            check_chain(
                &rels,
                DOCX_LINK_MARKER,
                &["Relationship", "Relationships"],
                "test_docx_hyperlink_write",
            )
            .expect("hyperlink rel must be a <Relationship> child of <Relationships>");
            let rid = hyperlink_rel_id(&rels, DOCX_LINK_TARGET).expect("rel id for the marker");
            let doc = part_text_of(&out, "word/document.xml").expect("word/document.xml in output");
            let needle = format!("r:id=\"{rid}\"");
            check_chain(
                &doc,
                &needle,
                &["hyperlink", "p"],
                "test_docx_hyperlink_write",
            )
            .expect("w:hyperlink with the matching r:id must sit inside a w:p");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_docx_hyperlink_write: AddHyperlink should not produce errors: {:?}",
                diags
            );
            panic!("test_docx_hyperlink_write: AddHyperlink must produce an output package");
        }
    }
}

/// test_docx_read_styles — read corpus docx, verify styles are parsed.
#[test]
fn test_docx_read_styles() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    // Use the public read_docx_full function to verify styles are parsed
    let result = adapters_ooxml::docx::read_docx_full(&pkg);
    // Should succeed for valid docx
    assert!(
        result.is_ok(),
        "read_docx_full should succeed: {:?}",
        result.err()
    );
}

// ---------------------------------------------------------------------------
// XLSX semantic tests
// ---------------------------------------------------------------------------

/// test_xlsx_freeze_write — apply SetFreezePane PatchOp, verify the `<pane>`
/// element really sits as the first child of a `<sheetView>` (R26.5-3).
#[test]
fn test_xlsx_freeze_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    // Apply SetFreezePane PatchOp
    let op = gp_core::patch::PatchOp::SetFreezePane {
        sheet_name: sheet.clone(),
        row: 2,
        col: 1,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_freeze_write",
                Some("pane"),
                Some(XLSX_FREEZE_TOKEN),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_FREEZE_TOKEN,
                &["pane", "sheetView", "sheetViews", "worksheet"],
                "test_xlsx_freeze_write",
            )
            .expect("frozen pane must be inside sheetView inside sheetViews");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_freeze_write: SetFreezePane should not produce errors: {:?}",
                diags
            );
            panic!("test_xlsx_freeze_write: SetFreezePane must produce an output package");
        }
    }
}

/// test_xlsx_autofilter_write — apply SetAutoFilter PatchOp, verify the
/// `<autoFilter>` element is a direct child of the worksheet root (R26.5-3).
#[test]
fn test_xlsx_autofilter_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    // Apply SetAutoFilter PatchOp
    let op = gp_core::patch::PatchOp::SetAutoFilter {
        sheet_name: sheet.clone(),
        range: Some(XLSX_FILTER_RANGE.into()),
        filter_columns: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_autofilter_write",
                Some("autoFilter"),
                Some(XLSX_FILTER_TOKEN),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_FILTER_TOKEN,
                &["autoFilter", "worksheet"],
                "test_xlsx_autofilter_write",
            )
            .expect("autoFilter must be a worksheet child");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_autofilter_write: SetAutoFilter should not produce errors: {:?}",
                diags
            );
            panic!("test_xlsx_autofilter_write: SetAutoFilter must produce an output package");
        }
    }
}

/// test_xlsx_read_styles — read corpus xlsx, verify full style table parsed.
#[test]
fn test_xlsx_read_styles() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    // Use the public read_xlsx function to verify styles are parsed
    let result = adapters_ooxml::xlsx::read_xlsx(&pkg);
    // Should succeed for valid xlsx
    assert!(
        result.is_ok(),
        "read_xlsx should succeed: {:?}",
        result.err()
    );
}

// ---------------------------------------------------------------------------
/// Parse the corpus deck's Presentation IR (for real element ids).
fn ir_pres(pkg: &adapters_ooxml::opc::OpcPackage) -> gp_core::ir::Presentation {
    let rr = adapters_ooxml::pptx::read_pptx(pkg).expect("read corpus pptx IR");
    serde_json::from_slice(&rr.ir).expect("parse Presentation IR JSON")
}

/// 1x1 red PNG.
fn tiny_png() -> Vec<u8> {
    hex::decode(
        "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000000c4944415408d763f8cfc000000301010018dd8db00000000049454e44ae426082",
    )
    .expect("valid png hex")
}

// PPTX semantic tests
// ---------------------------------------------------------------------------

/// test_pptx_shape_write — apply SetShapeProps PatchOp against a real IR
/// shape id, verify the slide part actually changed (R26.5-6c: bogus ids must
/// error, real ids must modify). The target is the first corpus deck whose
/// slides carry an sp-based shape (`SlideElementKind::Other(_)` — the kind
/// every `a:sp` surfaces as); a chart-only deck's first slide carries only
/// the chart's Drawing frame, whose fill does not land in an `a:sp` chain, so
/// the deck is skipped (same find-the-first-deck pattern as
/// test_pptx_table_cell_text_write).
#[test]
fn test_pptx_shape_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let is_sp_based =
        |e: &gp_core::ir::SlideElement| matches!(e.kind, gp_core::ir::SlideElementKind::Other(_));
    let mut chosen: Option<(Vec<u8>, String, String)> = None;
    for file in &files {
        let data = std::fs::read(file).expect("read corpus pptx");
        let pkg = match adapters_ooxml::opc::parse_opc(&data) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let pres = ir_pres(&pkg);
        if let Some(slide) = pres
            .slides
            .iter()
            .find(|s| s.elements.iter().any(is_sp_based))
        {
            let shape = slide
                .elements
                .iter()
                .find(|e| is_sp_based(e))
                .expect("slide with an sp-based element yields one");
            chosen = Some((data, slide.id.to_string(), shape.id.to_string()));
            break;
        }
    }
    let (data, slide_id, shape_id) = match chosen {
        Some(c) => c,
        None => return, // no corpus deck with an sp-based shape
    };
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let op = gp_core::patch::PatchOp::SetShapeProps {
        slide_id: slide_id.clone(),
        shape_id,
        x_pt: Some(100.0),
        y_pt: Some(50.0),
        width_pt: Some(200.0),
        height_pt: Some(100.0),
        rotation: Some(45.0),
        fill_color: Some("#123456".into()),
        line_color: Some("#0F1E2D".into()),
        line_width_pt: None,
    };
    let patch_result = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op])
        .write()
        .expect("SetShapeProps on a real shape must succeed");
    assert_apply_strong(
        &data,
        &patch_result.output,
        &patch_result.diagnostics,
        "test_pptx_shape_write",
        None,
        Some(PPTX_FILL_TOKEN),
    );
    // (c) correct parent: the fill lands in a:solidFill inside a:spPr inside a:sp.
    check_chain_in_any(
        &opc_part_map(&patch_result.output),
        "ppt/slides/slide",
        PPTX_FILL_TOKEN,
        &["srgbClr", "solidFill", "spPr", "sp"],
        "test_pptx_shape_write",
    )
    .expect("shape fill must be solidFill inside spPr inside the target sp");
    // An unresolvable shape id must error, not silently no-op.
    let bad = gp_core::patch::PatchOp::SetShapeProps {
        slide_id: slide_id.clone(),
        shape_id: "no-such-shape".into(),
        x_pt: Some(1.0),
        y_pt: None,
        width_pt: None,
        height_pt: None,
        rotation: None,
        fill_color: None,
        line_color: None,
        line_width_pt: None,
    };
    assert!(
        adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![bad])
            .write()
            .is_err(),
        "unresolvable shape id must be rejected"
    );
}

/// test_pptx_notes_write — apply SetSlideNotes PatchOp against a real slide id
/// and verify the notes text lands in a notesSlide part's shape tree (R26.5-3).
#[test]
fn test_pptx_notes_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus pptx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let pres = ir_pres(&pkg);
    let slide = pres.slides.first().expect("corpus deck has slides");
    // Apply SetSlideNotes PatchOp
    let op = gp_core::patch::PatchOp::SetSlideNotes {
        slide_id: slide.id.to_string(),
        notes: "ZZNETNOTES speaker notes content for the slide.".into(),
    };
    let writer = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_pptx_notes_write",
                Some(PPTX_NOTES_MARKER),
                Some(PPTX_NOTES_MARKER),
            );
            // (c) correct parent: the notes text sits in a text run inside a
            // placeholder shape inside the notesSlide spTree.
            check_chain_in_any(
                &opc_part_map(&patch_result.output),
                "notesSlide",
                PPTX_NOTES_MARKER,
                &["t", "r", "p", "txBody", "sp", "spTree"],
                "test_pptx_notes_write",
            )
            .expect("notes text must be inside a notesSlide spTree shape");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_pptx_notes_write: SetSlideNotes should not produce errors: {:?}",
                diags
            );
            panic!("test_pptx_notes_write: SetSlideNotes must produce an output package");
        }
    }
}

// ---------------------------------------------------------------------------
// Remaining PatchOp coverage
// ---------------------------------------------------------------------------

/// test_docx_assign_style_write — apply AssignStyle PatchOp against a real
/// paragraph and verify `w:pStyle` sits in `w:pPr` inside `w:p` (R26.5-3).
#[test]
fn test_docx_assign_style_write() {
    let files = corpus_files("docx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let elem = docx_para_targets(&ir_doc(&pkg))
        .into_iter()
        .next()
        .expect("corpus docx has a targetable paragraph");
    let op = gp_core::patch::PatchOp::AssignStyle {
        elem: gp_core::ir::ElementId::from_str(&elem),
        style_id: DOCX_ASSIGN_MARKER.into(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_docx_assign_style_write",
                Some("Normal"),
                Some(DOCX_ASSIGN_MARKER),
            );
            // (c) correct parent: pStyle inside pPr inside p.
            let doc = part_text(&patch_result.output, "word/document.xml")
                .expect("word/document.xml in output");
            check_chain(
                &doc,
                DOCX_ASSIGN_MARKER,
                &["pStyle", "pPr", "p"],
                "test_docx_assign_style_write",
            )
            .expect("assigned w:pStyle must be inside w:pPr inside w:p");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_docx_assign_style_write: AssignStyle should not produce errors: {:?}",
                diags
            );
            panic!("test_docx_assign_style_write: AssignStyle must produce an output package");
        }
    }
}

// ---------------------------------------------------------------------------
// XLSX remaining PatchOps
// ---------------------------------------------------------------------------

/// test_xlsx_cell_style_write — apply SetCellStyle PatchOp and verify the
/// `xf` lands in `cellXfs` and the target cell carries the matching `s=`
/// attribute (R26.5-3).
#[test]
fn test_xlsx_cell_style_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    let cell = xlsx_cell_refs(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a cell to style");
    let op = gp_core::patch::PatchOp::SetCellStyle {
        cell_ref: cell.clone(),
        font_color: Some("#000000".into()),
        fill_color: Some("#FFFFFF".into()),
        bold: Some(true),
        italic: Some(false),
        number_format: Some(XLSX_CELL_STYLE_MARKER.into()),
        border: Some("thin".into()),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_cell_style_write",
                Some("xf"),
                Some(XLSX_CELL_STYLE_MARKER),
            );
            let styles =
                part_text(&patch_result.output, "xl/styles.xml").expect("xl/styles.xml in output");
            // (c) the custom numFmt with our format code sits in <numFmts>
            check_chain(
                &styles,
                XLSX_CELL_STYLE_MARKER,
                &["numFmt", "numFmts", "styleSheet"],
                "test_xlsx_cell_style_write",
            )
            .expect("custom numFmt must live inside numFmts");
            let numfmt_id =
                tag_attr_containing(&styles, "numFmt", XLSX_CELL_STYLE_MARKER, "numFmtId")
                    .expect("numFmtId on the marker numFmt");
            // the appended xf in <cellXfs> references it
            let xfs = element_block(&styles, "cellXfs").expect("cellXfs block");
            let xf_tags = tag_positions(xfs, "xf");
            let last = *xf_tags
                .last()
                .expect("cellXfs has at least one xf after the patch");
            let xf_open = &xfs[last..xfs[last..]
                .find('>')
                .map(|e| last + e + 1)
                .unwrap_or(xfs.len())];
            assert!(
                xf_open.contains(&format!("numFmtId=\"{numfmt_id}\"")),
                "the appended cellXfs xf must reference numFmtId {numfmt_id}: {xf_open}"
            );
            let xf_index = xf_tags.len() - 1;
            // and the target cell points at that xf through s=
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            let cell_open = open_tag_of(&sheet_xml, &format!("<c r=\"{cell}\""))
                .expect("target cell element still present");
            assert_eq!(
                attr_of_tag(&cell_open, "s").as_deref(),
                Some(xf_index.to_string().as_str()),
                "cell {cell} must carry s=\"{xf_index}\" (the new cellXfs entry); got {cell_open}"
            );
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_cell_style_write: SetCellStyle should not produce errors: {:?}",
                diags
            );
            panic!("test_xlsx_cell_style_write: SetCellStyle must produce an output package");
        }
    }
}

/// test_xlsx_rowcol_dim_write — apply SetRowColDim PatchOp and verify the
/// `<col>` lands inside `<cols>` (R26.5-3).
#[test]
fn test_xlsx_rowcol_dim_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    let op = gp_core::patch::PatchOp::SetRowColDim {
        sheet_name: sheet.clone(),
        col_index: Some(0),
        width: Some(31.27),
        row_index: None,
        height: None,
        hidden: None,
        outline_level: None,
        collapsed: None,
        index_basis: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_rowcol_dim_write",
                Some("dimension"),
                Some(XLSX_ROWCOL_TOKEN),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_ROWCOL_TOKEN,
                &["col", "cols", "worksheet"],
                "test_xlsx_rowcol_dim_write",
            )
            .expect("column width must be a <col> inside <cols>");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_rowcol_dim_write: SetRowColDim should not produce errors: {:?}",
                diags
            );
            panic!("test_xlsx_rowcol_dim_write: SetRowColDim must produce an output package");
        }
    }
}

/// test_xlsx_conditional_format_write — apply SetConditionalFormat PatchOp and
/// verify the rule nests cfRule → conditionalFormatting → worksheet (R26.5-3).
#[test]
fn test_xlsx_conditional_format_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    let op = gp_core::patch::PatchOp::SetConditionalFormat {
        sheet_name: sheet.clone(),
        sqref: "A1:A10".into(),
        cf_type: "cellIs".into(),
        formula: Some(XLSX_CF_MARKER.into()),
        priority: Some(1),
        rank: None,
        bottom: None,
        operator: None,
        text: None,
        color: None,
        min_type: None,
        min_value: None,
        mid_type: None,
        mid_value: None,
        max_type: None,
        max_value: None,
        icon_set: None,
        reverse: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_conditional_format_write",
                Some("cellIs"),
                Some(XLSX_CF_MARKER),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_CF_MARKER,
                &["formula", "cfRule", "conditionalFormatting", "worksheet"],
                "test_xlsx_conditional_format_write",
            )
            .expect("cf formula must be inside cfRule inside conditionalFormatting");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_conditional_format_write: SetConditionalFormat should not produce errors: {:?}",
                diags
            );
            panic!(
                "test_xlsx_conditional_format_write: SetConditionalFormat must produce an \
                    output package"
            );
        }
    }
}

/// test_xlsx_sheet_protection_write — apply SetSheetProtection PatchOp and
/// verify `<sheetProtection>` is a worksheet child (R26.5-3).
#[test]
fn test_xlsx_sheet_protection_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    let op = gp_core::patch::PatchOp::SetSheetProtection {
        sheet_name: sheet.clone(),
        password: Some(XLSX_PROTECT_MARKER.into()),
        protect_sheet: Some(true),
        protect_content: Some(true),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_sheet_protection_write",
                Some("sheetProtection"),
                Some(XLSX_PROTECT_MARKER),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_PROTECT_MARKER,
                &["sheetProtection", "worksheet"],
                "test_xlsx_sheet_protection_write",
            )
            .expect("sheetProtection must be a direct worksheet child");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_sheet_protection_write: SetSheetProtection should not produce errors: {:?}",
                diags
            );
            panic!(
                "test_xlsx_sheet_protection_write: SetSheetProtection must produce an output \
                    package"
            );
        }
    }
}

/// test_xlsx_page_setup_write — apply SetPageSetup PatchOp and verify
/// `<pageSetup>` is a worksheet child (R26.5-3).
#[test]
fn test_xlsx_page_setup_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let sheet = xlsx_sheet_names(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a named sheet");
    let op = gp_core::patch::PatchOp::SetPageSetup {
        sheet_name: sheet.clone(),
        orientation: Some("landscape".into()),
        paper_size: Some(9),
        margin_top: Some(1.0),
        margin_bottom: Some(1.0),
        margin_left: Some(0.75),
        margin_right: Some(0.75),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_page_setup_write",
                Some("pageMargins"),
                Some(XLSX_PAGESETUP_TOKEN),
            );
            let sheet_uri = xlsx_sheet_uri(&data, &sheet);
            let sheet_xml = part_text(&patch_result.output, &sheet_uri)
                .unwrap_or_else(|| panic!("{} present in output", sheet_uri));
            check_chain(
                &sheet_xml,
                XLSX_PAGESETUP_TOKEN,
                &["pageSetup", "worksheet"],
                "test_xlsx_page_setup_write",
            )
            .expect("pageSetup must be a direct worksheet child");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_page_setup_write: SetPageSetup should not produce errors: {:?}",
                diags
            );
            panic!("test_xlsx_page_setup_write: SetPageSetup must produce an output package");
        }
    }
}

/// test_xlsx_cell_hyperlink_write — apply SetCellHyperlink PatchOp and verify
/// the hyperlink element nests hyperlinks → worksheet AND its r:id resolves to
/// the new relationship in the sheet's rels part (R26.5-3).
#[test]
fn test_xlsx_cell_hyperlink_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let cell = xlsx_cell_refs(&ir_sheet(&pkg))
        .into_iter()
        .next()
        .expect("corpus xlsx has a cell to hyperlink");
    let op = gp_core::patch::PatchOp::SetCellHyperlink {
        cell_ref: cell.clone(),
        target_url: XLSX_LINK_TARGET.into(),
        tooltip: Some("ZZNET Tooltip".into()),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    // Verify the patch actually modified the document
    match result {
        Ok(patch_result) => {
            assert_apply_strong(
                &data,
                &patch_result.output,
                &patch_result.diagnostics,
                "test_xlsx_cell_hyperlink_write",
                Some("r:id"),
                Some(XLSX_LINK_MARKER),
            );
            // (c) the hyperlink element is inside <hyperlinks> in the worksheet,
            // and its r:id matches the relationship that carries the marker URL.
            let out = opc_part_map(&patch_result.output);
            let (sheet_uri, rels_uri) = xlsx_hyperlink_rels(&out, XLSX_LINK_MARKER)
                .expect("a rels part carrying the marker relationship");
            let rels = String::from_utf8_lossy(&out[&rels_uri]).into_owned();
            check_chain(
                &rels,
                XLSX_LINK_MARKER,
                &["Relationship", "Relationships"],
                "test_xlsx_cell_hyperlink_write",
            )
            .expect("hyperlink rel must be a <Relationship> child");
            let rid = hyperlink_rel_id(&rels, XLSX_LINK_TARGET).expect("relationship id");
            let sheet_xml = String::from_utf8_lossy(&out[&sheet_uri]).into_owned();
            let needle = format!("r:id=\"{rid}\"");
            check_chain(
                &sheet_xml,
                &needle,
                &["hyperlink", "hyperlinks", "worksheet"],
                "test_xlsx_cell_hyperlink_write",
            )
            .expect("hyperlink with the matching r:id must sit in <hyperlinks>");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "test_xlsx_cell_hyperlink_write: SetCellHyperlink should not produce errors: {:?}",
                diags
            );
            panic!(
                "test_xlsx_cell_hyperlink_write: SetCellHyperlink must produce an output \
                    package"
            );
        }
    }
}

/// test_xlsx_defined_name_write — apply SetDefinedName PatchOp.
#[test]
fn test_xlsx_defined_name_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::SetDefinedName {
        name: "TestName".into(),
        formula: "Sheet1!$A$1".into(),
        sheet_id: Some("1".into()),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(patch_result) => {
            let out_pkg = adapters_ooxml::opc::parse_opc(&patch_result.output)
                .expect("patch output should be valid opc");
            assert!(!out_pkg.parts.is_empty(), "output should have parts");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "SetDefinedName should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// test_xlsx_data_validation_write — apply SetDataValidation PatchOp.
#[test]
fn test_xlsx_data_validation_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::SetDataValidation {
        cell_ref: "A1".into(),
        validation_type: "list".into(),
        formula1: Some("1,2,3".into()),
        formula2: None,
        operator: Some("between".into()),
        allow_blank: Some(true),
        prompt: None,
        prompt_title: None,
        error: None,
        error_title: None,
        show_input_message: None,
        show_error_message: None,
        error_style: None,
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(patch_result) => {
            let out_pkg = adapters_ooxml::opc::parse_opc(&patch_result.output)
                .expect("patch output should be valid opc");
            assert!(!out_pkg.parts.is_empty(), "output should have parts");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "SetDataValidation should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// test_xlsx_add_table_write — apply AddTable PatchOp.
#[test]
fn test_xlsx_add_table_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::AddTable {
        sheet_name: "Sheet1".into(),
        range: "A1:C10".into(),
        table_name: "Table1".into(),
        display_name: Some("Table1".into()),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(patch_result) => {
            let out_pkg = adapters_ooxml::opc::parse_opc(&patch_result.output)
                .expect("patch output should be valid opc");
            assert!(!out_pkg.parts.is_empty(), "output should have parts");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "AddTable should not produce errors: {:?}",
                diags
            );
        }
    }
}

/// test_xlsx_remove_table_write — apply RemoveTable PatchOp.
#[test]
fn test_xlsx_remove_table_write() {
    let files = corpus_files("xlsx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::RemoveTable {
        sheet_name: "Sheet1".into(),
        table_name: "Table1".into(),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(patch_result) => {
            let out_pkg = adapters_ooxml::opc::parse_opc(&patch_result.output)
                .expect("patch output should be valid opc");
            assert!(!out_pkg.parts.is_empty(), "output should have parts");
        }
        Err(diags) => {
            let has_errors = diags
                .iter()
                .any(|d| d.severity == gp_core::diagnostics::Severity::Error);
            assert!(
                !has_errors,
                "RemoveTable should not produce errors: {:?}",
                diags
            );
        }
    }
}

// ---------------------------------------------------------------------------
// PPTX remaining PatchOps
// ---------------------------------------------------------------------------

/// test_pptx_insert_picture_write — apply InsertPicture with real bytes:
/// the output must gain a media part (R26.5-6c).
#[test]
fn test_pptx_insert_picture_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus pptx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let op = gp_core::patch::PatchOp::InsertPicture {
        slide_id: "0".into(),
        data: tiny_png(),
        mime_type: "image/png".into(),
        alt_text: Some(PPTX_PIC_MARKER.into()),
        x_pt: Some(100.0),
        y_pt: Some(50.0),
        width_pt: Some(200.0),
        height_pt: Some(100.0),
    };
    let patch_result = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op])
        .write()
        .expect("InsertPicture must succeed");
    let out = assert_apply_strong(
        &data,
        &patch_result.output,
        &patch_result.diagnostics,
        "test_pptx_insert_picture_write",
        Some(PPTX_PIC_MARKER),
        Some(PPTX_PIC_MARKER),
    );
    let out_names: Vec<String> = out.keys().cloned().collect();
    assert!(
        out_names.iter().any(|n| n.starts_with("ppt/media/image")),
        "a media part must be added: {:?}",
        out_names
    );
    // (c) correct parent: the alt text sits on the pic's cNvPr inside the slide
    // shape tree, and the slide rels point at the new media part.
    check_chain_in_any(
        &out,
        "ppt/slides/slide",
        PPTX_PIC_MARKER,
        &["cNvPr", "nvPicPr", "pic", "spTree"],
        "test_pptx_insert_picture_write",
    )
    .expect("picture alt text must be inside p:pic inside the slide spTree");
    let media = out_names
        .iter()
        .find(|n| n.starts_with("ppt/media/image"))
        .expect("media part");
    let media_name = media.rsplit('/').next().unwrap().to_string();
    let rels_text = out
        .iter()
        .find(|(uri, bytes)| {
            uri.starts_with("ppt/slides/_rels/")
                && String::from_utf8_lossy(bytes).contains(&media_name)
        })
        .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_else(|| panic!("a slide rels part must reference {media}: {out_names:?}"));
    check_chain(
        &rels_text,
        &media_name,
        &["Relationship", "Relationships"],
        "test_pptx_insert_picture_write",
    )
    .expect("media relationship must be a <Relationship> child");
    // Empty picture data must be rejected, not silently accepted.
    let bad = gp_core::patch::PatchOp::InsertPicture {
        slide_id: "0".into(),
        data: vec![],
        mime_type: "image/png".into(),
        alt_text: None,
        x_pt: None,
        y_pt: None,
        width_pt: None,
        height_pt: None,
    };
    assert!(
        adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![bad])
            .write()
            .is_err(),
        "empty picture data must be rejected"
    );
}

/// test_pptx_slide_text_write — apply SetSlideText against a real IR shape:
/// the intended text must appear in the output (R26.5-6c). The target deck is
/// the first corpus deck carrying a text shape (a chart-only deck carries
/// none — same find-the-first-deck pattern as test_pptx_table_cell_text_write).
#[test]
fn test_pptx_slide_text_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let mut chosen: Option<(Vec<u8>, String, String)> = None;
    for file in &files {
        let data = std::fs::read(file).expect("read corpus pptx");
        let pkg = match adapters_ooxml::opc::parse_opc(&data) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let pres = ir_pres(&pkg);
        if let Some(slide) = pres
            .slides
            .iter()
            .find(|s| s.elements.iter().any(|e| e.text.is_some()))
        {
            let shape = slide
                .elements
                .iter()
                .find(|e| e.text.is_some())
                .expect("slide with text carries a text shape");
            chosen = Some((data, slide.id.to_string(), shape.id.to_string()));
            break;
        }
    }
    let (data, slide_id, shape_id) = match chosen {
        Some(c) => c,
        None => return, // no corpus deck with a text shape
    };
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let op = gp_core::patch::PatchOp::SetSlideText {
        slide_id,
        shape_id,
        text: "New Title".into(),
    };
    let patch_result = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op])
        .write()
        .expect("SetSlideText on a real shape must succeed");
    assert_apply_strong(
        &data,
        &patch_result.output,
        &patch_result.diagnostics,
        "test_pptx_slide_text_write",
        Some("New Title"),
        Some("New Title"),
    );
    // (c) correct parent: the text is a run inside the shape's text body.
    check_chain_in_any(
        &opc_part_map(&patch_result.output),
        "ppt/slides/slide",
        "New Title",
        &["t", "r", "p", "txBody", "sp", "spTree"],
        "test_pptx_slide_text_write",
    )
    .expect("slide text must be inside a:txBody inside the target a:sp");
}

/// test_pptx_table_cell_text_write — find the first corpus deck that has a
/// table, set a cell, and verify the text lands in the output (R26.5-6c).
#[test]
fn test_pptx_table_cell_text_write() {
    let files = corpus_files("pptx");
    let mut chosen: Option<(Vec<u8>, String)> = None;
    for file in &files {
        let data = std::fs::read(file).expect("read corpus pptx");
        let pkg = match adapters_ooxml::opc::parse_opc(&data) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let pres = ir_pres(&pkg);
        if let Some(slide) = pres.slides.iter().find(|s| {
            s.elements
                .iter()
                .any(|e| e.kind == gp_core::ir::SlideElementKind::Table)
        }) {
            chosen = Some((data, slide.id.to_string()));
            break;
        }
    }
    let (data, slide_id) = match chosen {
        Some(c) => c,
        None => return, // no corpus deck with a table
    };
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let op = gp_core::patch::PatchOp::SetTableCellText {
        slide_id,
        table_row: 1,
        table_col: 1,
        text: "CellPatch".into(),
        bold: Some(true),
        italic: Some(false),
    };
    let patch_result = adapters_ooxml::pptx_writer::PptxPatchWriter::new(&pkg, vec![op])
        .write()
        .expect("SetTableCellText on a real cell must succeed");
    assert_apply_strong(
        &data,
        &patch_result.output,
        &patch_result.diagnostics,
        "test_pptx_table_cell_text_write",
        Some("CellPatch"),
        Some("CellPatch"),
    );
    // (c) correct parent: the text is a run inside a table cell of a table.
    check_chain_in_any(
        &opc_part_map(&patch_result.output),
        "ppt/slides/slide",
        "CellPatch",
        &["t", "r", "p", "txBody", "tc", "tr", "tbl"],
        "test_pptx_table_cell_text_write",
    )
    .expect("table cell text must be inside a:tc inside a:tr inside a:tbl");
}

// ---------------------------------------------------------------------------
// R26.5-2 regression: warning-severity post-commit diagnostics must not block
// ---------------------------------------------------------------------------

/// A corpus apply must be accepted and produce output even when the post-commit
/// validator emits warning-severity diagnostics (e.g. OOX-W-027 fallback
/// content types, present in 41/42 corpus docx and effectively all corpus pptx).
/// Before the fix, any non-empty `validate_post_commit` result flipped
/// `accepted` to false and the CLI wrote no output file at all.
#[test]
fn test_warnings_do_not_block_corpus_apply() {
    let executor = adapters_ooxml::executor::OoxmlExecutor::default();
    let cases: Vec<(&str, gp_core::executor::FormatType)> = vec![
        ("docx", gp_core::executor::FormatType::Docx),
        ("xlsx", gp_core::executor::FormatType::Xlsx),
        ("pptx", gp_core::executor::FormatType::Pptx),
    ];
    for (ext, fmt) in cases {
        for file in corpus_files(ext) {
            let data = std::fs::read(&file).expect("read corpus file");
            let result = executor.execute(&data, fmt.clone(), &[]);
            assert!(
                result.accepted,
                "zero-patch apply on {} should be accepted; diagnostics: {:?}",
                file.display(),
                result.diagnostics
            );
            assert!(
                !result.output.is_empty(),
                "zero-patch apply on {} must produce output bytes",
                file.display()
            );
        }
    }
}

// R8.1: Tests for previously untested PatchOps
#[test]
fn test_docx_insert_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::Insert {
        anchor: gp_core::ir::ElementId::default(),
        kind: "inserted-node".to_string(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_docx_replace_text_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::ReplaceText {
        elem: gp_core::ir::ElementId::default(),
        old: "zzz_nonexistent_text_xyz".to_string(),
        new: "zzz_replacement_text_xyz".to_string(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_docx_delete_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::Delete {
        elem: gp_core::ir::ElementId::default(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_docx_set_run_props_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::SetRunProps {
        elem: gp_core::ir::ElementId::default(),
        props: gp_core::patch::RunProperties {
            bold: true,
            italic: false,
            font_name: Some("Arial".to_string()),
            font_size_pt: Some(14.0),
            ..Default::default()
        },
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_xlsx_set_cell_value_write() {
    let data = std::fs::read(corpus_files("xlsx").first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::SetCellValue {
        cell: gp_core::ir::ElementId::default(),
        value: "zzz_test_cell_value_xyz".to_string(),
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_xlsx_set_cell_rich_unmatched_id_refused() {
    let data = std::fs::read(corpus_files("xlsx").first().unwrap()).expect("read corpus xlsx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let op = gp_core::patch::PatchOp::SetCellRich {
        cell: gp_core::ir::ElementId::default(),
        runs: vec![gp_core::ir::CellRun {
            text: "zzz_rich_cell_xyz".to_string(),
            bold: Some(true),
            color: None,
            strikethrough: None,
            size: None,
        }],
    };
    let writer = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// A5 (audit V5): `set_cell_rich` on a real cell REPLACES the cell's content
/// with a single rich `<is>` — the exact defect the pre-A5 route had (it
/// appended a second `<is>` beside the old `<v>`/`<is>`; schema-invalid, and
/// openpyxl read the OLD value).  This uses the shared-strings fixture's A1
/// (`t="s"`), so the write must also CONVERT the cell to `t="inlineStr"` (no
/// SST append — the reader only surfaces inline runs, audit R11).
#[test]
fn test_xlsx_set_cell_rich_write() {
    let path = corpus_blobs().join("shared-strings-xlsx-001.xlsx");
    let data = std::fs::read(&path).expect("read shared-strings fixture");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let marker = "zzz_rich_write_marker";
    let op = gp_core::patch::PatchOp::SetCellRich {
        cell: gp_core::ir::ElementId::from_str("A1"),
        runs: vec![
            gp_core::ir::CellRun {
                text: "bold ".to_string(),
                bold: Some(true),
                color: None,
                strikethrough: None,
                size: None,
            },
            gp_core::ir::CellRun {
                text: marker.to_string(),
                bold: None,
                color: Some("FF0000".to_string()),
                strikethrough: None,
                size: None,
            },
        ],
    };
    let result = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]).write();
    let output = match result {
        Ok(r) => r.output,
        Err(d) => panic!(
            "set_cell_rich on a real cell must apply, got refusal: {:?}",
            d.iter().map(|x| (&x.code, &x.message)).collect::<Vec<_>>()
        ),
    };
    let parts = opc_part_map(&output);
    // A1 became t="inlineStr" carrying exactly ONE rich <is>; the old t="s"
    // <v> is gone (replacement, not append).
    check_rich_cell_replaced(&parts, "A1", None, marker, "set_cell_rich unit")
        .expect("A1 must be replaced by a single rich <is>");
    let sheet = String::from_utf8_lossy(
        parts
            .get("xl/worksheets/sheet1.xml")
            .expect("worksheet part survives"),
    )
    .into_owned();
    assert!(
        sheet.contains("<b/>"),
        "bold run property missing:\n{sheet}"
    );
    assert!(
        sheet.contains(r#"rgb="00FF0000""#),
        "run color not normalized to openpyxl ARGB:\n{sheet}"
    );
    // The shared-string cell's old <v> is gone from A1 (the SST itself is
    // untouched — the conversion is single-part).
    assert!(
        !sheet.contains(r#"<c r="A1" t="s"><v>0</v></c>"#),
        "A1 must not keep its old t=\"s\" <v>:\n{sheet}"
    );
}

/// A5 (audit V5): `set_cell_rich` on a formula cell refuses with OOX-E-086 —
/// the `set_cell_rich` mirror of `set_cell_value`'s OOX-E-084.  Rich content
/// would silently contradict the formula or corrupt its cached result, so the
/// route refuses instead (INV-2).
#[test]
fn test_xlsx_set_cell_rich_formula_cell_refused() {
    let path = corpus_blobs().join("formulas-cached-xlsx-001.xlsx");
    let data = std::fs::read(&path).expect("read formulas fixture");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    // B1 = <f>SUM(D1:D5)</f><v>30</v> — a formula cell.
    let op = gp_core::patch::PatchOp::SetCellRich {
        cell: gp_core::ir::ElementId::from_str("B1"),
        runs: vec![gp_core::ir::CellRun {
            text: "zzz_formula_refusal".to_string(),
            bold: None,
            color: None,
            strikethrough: None,
            size: None,
        }],
    };
    let result = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]).write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-086" && d.severity == gp_core::diagnostics::Severity::Error),
        "formula cell must refuse with OOX-E-086, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// A2 / audit V1: the shared-strings corpus fixture exercises the `t="s"` write
/// route end-to-end.  `set_cell_value` on A1 (a shared-string cell) must append
/// a new `<si>` to `xl/sharedStrings.xml`, bump `uniqueCount` (4→5), repoint
/// A1's `<v>` to the new index, and leave `count` (the number of `t="s"` cell
/// references) and every other cell untouched — never replace the index with
/// literal text (the corruption the pre-A2 route produced).
#[test]
fn test_xlsx_set_cell_value_shared_string_corpus() {
    let path = corpus_blobs().join("shared-strings-xlsx-001.xlsx");
    let data = std::fs::read(&path).expect("read shared-strings fixture");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let marker = "zzz_shared_string_marker_zzz";
    let op = gp_core::patch::PatchOp::SetCellValue {
        cell: gp_core::ir::ElementId::from_str("A1"),
        value: marker.to_string(),
    };
    let result = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]).write();
    let output = match result {
        Ok(r) => r.output,
        Err(d) => panic!(
            "set_cell_value on a t=\"s\" cell must apply, got refusal: {:?}",
            d.iter().map(|x| (&x.code, &x.message)).collect::<Vec<_>>()
        ),
    };
    let parts = opc_part_map(&output);
    let sst = String::from_utf8_lossy(
        parts
            .get("xl/sharedStrings.xml")
            .expect("sharedStrings part survives"),
    )
    .into_owned();
    let sheet = String::from_utf8_lossy(
        parts
            .get("xl/worksheets/sheet1.xml")
            .expect("worksheet part survives"),
    )
    .into_owned();

    // The table grew by exactly one <si> and uniqueCount was bumped to match;
    // count (the t="s" reference total) is unchanged by a repoint.
    assert_eq!(
        sst.matches("<si>").count(),
        5,
        "expected 5 <si> entries:\n{sst}"
    );
    assert!(
        sst.contains(r#"uniqueCount="5""#),
        "uniqueCount not bumped:\n{sst}"
    );
    assert!(sst.contains(r#"count="5""#), "count should stay 5:\n{sst}");
    // The new entry carries the marker; the four originals are preserved
    // (including the ampersand escape and the xml:space="preserve" entry).
    assert!(
        sst.contains(&format!("<si><t>{marker}</t></si>")),
        "appended <si> missing:\n{sst}"
    );
    assert!(sst.contains("<si><t>Alpha</t></si>"), "si[0] lost:\n{sst}");
    assert!(
        sst.contains("<si><t>Beta &amp; Co</t></si>"),
        "si[1] lost:\n{sst}"
    );
    assert!(
        sst.contains(r#"<si><t xml:space="preserve"> padded </t></si>"#),
        "si[2] (whitespace) lost:\n{sst}"
    );
    assert!(sst.contains("<si><t>Gamma</t></si>"), "si[3] lost:\n{sst}");
    // A1 keeps t="s" and its <v> is repointed to the new index 4; B3 still
    // reuses si[0] (index 0), proving the repoint did not disturb other cells.
    assert!(
        sheet.contains(r#"<c r="A1" t="s"><v>4</v></c>"#),
        "A1 not repointed to index 4:\n{sheet}"
    );
    assert!(
        sheet.contains(r#"<c r="B3" t="s"><v>0</v></c>"#),
        "B3 should still reuse si[0]:\n{sheet}"
    );
}

/// A3 / audit V1 follow-up: the shared-strings fixture's B2 is an untyped
/// (numeric-default) cell.  `set_cell_value` with a string value must convert
/// it to `t="inlineStr"` — never splice the literal into the numeric `<v>`
/// (which would leave an untyped `<v>` that Excel/openpyxl read as a number and
/// choke on).  The shared-string cells and the SST are untouched by the
/// conversion (it is single-part).
#[test]
fn test_xlsx_set_cell_value_numeric_to_string_corpus() {
    let path = corpus_blobs().join("shared-strings-xlsx-001.xlsx");
    let data = std::fs::read(&path).expect("read shared-strings fixture");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse xlsx");
    let value = "a & b <c>";
    let op = gp_core::patch::PatchOp::SetCellValue {
        cell: gp_core::ir::ElementId::from_str("B2"),
        value: value.to_string(),
    };
    let result = adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&pkg, vec![op]).write();
    let output = match result {
        Ok(r) => r.output,
        Err(d) => panic!(
            "set_cell_value(string) on a numeric cell must convert, got refusal: {:?}",
            d.iter().map(|x| (&x.code, &x.message)).collect::<Vec<_>>()
        ),
    };
    let parts = opc_part_map(&output);
    let sheet = String::from_utf8_lossy(
        parts
            .get("xl/worksheets/sheet1.xml")
            .expect("worksheet part survives"),
    )
    .into_owned();
    let sst = String::from_utf8_lossy(
        parts
            .get("xl/sharedStrings.xml")
            .expect("sharedStrings part survives"),
    )
    .into_owned();

    // B2 converted to a loadable, escaped inlineStr — the numeric <v> is gone.
    assert!(
        sheet.contains(r#"<c r="B2" t="inlineStr"><is><t>a &amp; b &lt;c&gt;</t></is></c>"#),
        "B2 must become a loadable inlineStr:\n{sheet}"
    );
    assert!(!sheet.contains("<v>42</v>"), "stale numeric <v>:\n{sheet}");
    // The shared-string cells are untouched (A1 still points at si[0]).
    assert!(
        sheet.contains(r#"<c r="A1" t="s"><v>0</v></c>"#),
        "A1 must be untouched:\n{sheet}"
    );
    // The conversion is single-part — the SST did not grow.
    assert_eq!(
        sst.matches("<si>").count(),
        4,
        "SST must be untouched:\n{sst}"
    );
    assert!(
        sst.contains(r#"uniqueCount="4""#),
        "uniqueCount must stay 4:\n{sst}"
    );
}

#[test]
fn test_docx_track_insert_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::TrackInsert {
        anchor: gp_core::ir::ElementId::default(),
        kind: "tracked-insert".to_string(),
        author: "test-author".to_string(),
        timestamp: "2026-11-26T00:00:00Z".to_string(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

#[test]
fn test_docx_track_delete_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::TrackDelete {
        elem: gp_core::ir::ElementId::default(),
        author: "test-author".to_string(),
        timestamp: "2026-11-26T00:00:00Z".to_string(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    // A1 (INV-2): an unmatched element id is an honest refusal (OOX-E-081),
    // never a silent no-op.
    let result = writer.write();
    let diags: Vec<gp_core::diagnostics::Diagnostic> = match result {
        Ok(pr) => pr.diagnostics,
        Err(diags) => diags,
    };
    assert!(
        diags
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "unmatched element id must refuse with OOX-E-081, got: {:?}",
        diags
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

// ===========================================================================
// A1 (INV-2) — silent-accept class regression tests
//
// Doctrine (docs/alignment-audit-2026-12-13.md V4): every failed or no-op
// route must report `accepted=false` plus a registry diagnostic.  These
// tests drive the FULL apply route (`OoxmlExecutor::execute`) with the
// audit's probe classes and assert honest refusal.  Each fails against the
// pre-A1 behaviour (silent `accepted=true`, diagnostics dropped).
// ===========================================================================

/// V15/V4 class through the apply route: an element id matching no cell is
/// an honest refusal (OOX-E-081), never a silent no-op.
#[test]
fn test_a1_executor_unmatched_cell_id_refused() {
    let data = std::fs::read(corpus_files("xlsx").first().unwrap()).expect("read corpus xlsx");
    let op = gp_core::patch::PatchOp::SetCellValue {
        cell: gp_core::ir::ElementId::from_str("ZZ99_NOT_A_CELL"),
        value: "a1-refusal-probe".to_string(),
    };
    let result = adapters_ooxml::executor::OoxmlExecutor::default().execute(
        &data,
        gp_core::executor::FormatType::Xlsx,
        &[op],
    );
    assert!(
        !result.accepted,
        "unmatched cell id must not be accepted; diagnostics: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "expected OOX-E-081 Error refusal, got: {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// V4 class: an op that is not routable to the target format (freeze panes
/// on a presentation) is refused with OOX-E-080 — the pptx route catch-all
/// must never drop ops silently.
#[test]
fn test_a1_executor_pptx_catchall_op_refused() {
    let data = std::fs::read(corpus_files("pptx").first().unwrap()).expect("read corpus pptx");
    let op = gp_core::patch::PatchOp::SetFreezePane {
        sheet_name: "Sheet1".to_string(),
        row: 1,
        col: 0,
    };
    let result = adapters_ooxml::executor::OoxmlExecutor::default().execute(
        &data,
        gp_core::executor::FormatType::Pptx,
        &[op],
    );
    assert!(
        !result.accepted,
        "unroutable op on pptx must not be accepted; diagnostics: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == "OOX-E-080" && d.severity == gp_core::diagnostics::Severity::Error),
        "expected OOX-E-080 Error refusal, got: {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// V4 class: a docx op with an unresolvable anchor is refused — the executor
/// must carry the writer's Error diagnostic and flip `accepted`.
#[test]
fn test_a1_executor_docx_bad_anchor_refused() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let op = gp_core::patch::PatchOp::DocxAddParagraph {
        anchor: gp_core::ir::ElementId::from_str("para:99999"),
        content: "a1-anchor-probe".to_string(),
        style: None,
        runs: None,
    };
    let result = adapters_ooxml::executor::OoxmlExecutor::default().execute(
        &data,
        gp_core::executor::FormatType::Docx,
        &[op],
    );
    assert!(
        !result.accepted,
        "bad anchor must not be accepted; diagnostics: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error),
        "expected an Error-severity refusal diagnostic, got: {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

/// V4 class (docx sub-case): replying to a comment id that does not exist is
/// an honest refusal (OOX-E-081) — never a fabricated success on an
/// unchanged file.  Uses the corpus blob whose comments are 0, 1, 2.
#[test]
fn test_a1_executor_docx_reply_nonexistent_comment_refused() {
    let blob = corpus_blobs().join("comments-annotations-docx-001.docx");
    let data = std::fs::read(&blob).expect("read comments-annotations-docx-001.docx");
    let op = gp_core::patch::PatchOp::DocxReplyComment {
        comment: gp_core::ir::ElementId::from_str("comment:999"),
        content: "a1-reply-probe".to_string(),
        author: None,
    };
    let result = adapters_ooxml::executor::OoxmlExecutor::default().execute(
        &data,
        gp_core::executor::FormatType::Docx,
        &[op],
    );
    assert!(
        !result.accepted,
        "reply to nonexistent comment must not be accepted; diagnostics: {:?}",
        result.diagnostics
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == "OOX-E-081" && d.severity == gp_core::diagnostics::Severity::Error),
        "expected OOX-E-081 Error refusal, got: {:?}",
        result
            .diagnostics
            .iter()
            .map(|d| (&d.code, &d.message))
            .collect::<Vec<_>>()
    );
}

// ===========================================================================
// R26.5-3 — gap registry + op × corpus sweeps
//
// Doctrine (docs/t1-advanced-plan.md §26.5-3, §21 W1.1): a corpus apply that
// cannot fail is not a net.  Every (op, corpus file) pair is attempted; pairs
// where the op genuinely has no target must be declared in the registry below
// with a machine-readable reason, and a registry entry whose apply now SUCCEEDS
// is a hard failure too (staleness in both directions, mirroring the
// `none_rows_have_no_verified_direction` guard in tests/capability_guard.rs).
// ===========================================================================

mod gap_registry {
    // W3 structural DOCX ops (docx_add_paragraph/add_table/table edits/sections/breaks/
    // headers-footers/notes/comments/lists/style-ext/cell-props) are not part of this
    // legacy op×corpus sweep. Their corpus-independent evidence lives in
    // `tests/capability_guard.rs` and `harness/pyoracle/test_write_parity.py`.
    /// `(op, file, reason)` — the declared, machine-readable coverage gaps.
    ///
    /// Reasons are stable machine-readable strings: `no-resolvable-target:*`
    /// for files that carry no valid operand for the op, `input-already-has-marker:*`
    /// for files where the absent-before half cannot be proven.
    static GAPS: &[(&str, &str, &str)] = &[
        // G8 (OD7): the ~30 "writer-defect:OOX-E-002 DeleteNode …" delete
        // entries are RETIRED — the DeleteNode route now resolves
        // parent-side and 40 of the 41 corpus docx files apply the sweep's
        // run delete.  The one remaining gap is the honest no-target file
        // below (its only run sits inside a w:ins, so the sweep's
        // package-unique-text resolver finds nothing to delete).
        ("delete", "revision-empty-body-docx-001.docx",
         "no-resolvable-target: no run with a package-unique text to delete"),
        ("remove_table", "cjk-text-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "comments-annotations-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "conditional-formatting-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "conditional-formatting-xlsx-002.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "custom-styles-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "embedded-ole-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "formulas-cached-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "formulas-cached-xlsx-002.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "formulas-cached-xlsx-003.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "huge-cell-text-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "huge-cell-text-xlsx-002.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "long-tables-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "long-tables-xlsx-002.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "merged-cells-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "merged-cells-xlsx-002.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "merged-cells-xlsx-003.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "protected-readonly-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "rtl-sheets-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
         ("remove_table", "rtl-sheets-xlsx-002.xlsx",
          "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
         ("remove_table", "shared-strings-xlsx-001.xlsx",
          "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
         ("remove_table", "shared-strings-xlsx-002.xlsx",
          "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
         ("remove_table", "tracked-changes-xlsx-001.xlsx",
          "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "unicode-edge-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("set_table_cell_text", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("set_table_cell_text", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape (OOX-E-040 unresolvable slide id)"),
        ("track_delete", "revision-delete-docx-001.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        ("track_delete", "revision-mixed-docx-001.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        ("track_delete", "revision-multi-author-docx-001.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        ("track_delete", "tracked-changes-docx-001.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        ("track_delete", "tracked-changes-docx-002.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        ("track_delete", "tracked-changes-docx-003.docx",
         "input-already-has-marker: input already carries a w:del wrapper, so absent-before of the delete token cannot be proven"),
        // W4 xlsx sweeps: sheet-level ops need >= 2 sheets; unmerge needs an
        // existing merge; CopySheet v1 refuses internal rels (OOX-E-047).
        ("delete_sheet", "cjk-text-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "comments-annotations-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "conditional-formatting-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "conditional-formatting-xlsx-002.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "custom-styles-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "embedded-ole-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "formulas-cached-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "formulas-cached-xlsx-003.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "huge-cell-text-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "huge-cell-text-xlsx-002.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "long-tables-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "long-tables-xlsx-002.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "merged-cells-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "merged-cells-xlsx-002.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "protected-readonly-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
         ("delete_sheet", "rtl-sheets-xlsx-001.xlsx",
          "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
         ("delete_sheet", "shared-strings-xlsx-001.xlsx",
          "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
         ("delete_sheet", "shared-strings-xlsx-002.xlsx",
          "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
         ("delete_sheet", "tracked-changes-xlsx-001.xlsx",
          "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("delete_sheet", "unicode-edge-xlsx-001.xlsx",
         "no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)"),
        ("unmerge_cells", "cjk-text-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "comments-annotations-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "conditional-formatting-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "conditional-formatting-xlsx-002.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "custom-styles-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "embedded-ole-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "formulas-cached-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "formulas-cached-xlsx-002.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "formulas-cached-xlsx-003.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "huge-cell-text-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "huge-cell-text-xlsx-002.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "long-tables-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "long-tables-xlsx-002.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "protected-readonly-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "rtl-sheets-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
         ("unmerge_cells", "rtl-sheets-xlsx-002.xlsx",
          "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
         ("unmerge_cells", "shared-strings-xlsx-001.xlsx",
          "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
         ("unmerge_cells", "shared-strings-xlsx-002.xlsx",
          "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
         ("unmerge_cells", "tracked-changes-xlsx-001.xlsx",
          "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("unmerge_cells", "unicode-edge-xlsx-001.xlsx",
         "no-resolvable-target: worksheet declares no mergeCell to unmerge"),
        ("copy_sheet", "comments-annotations-xlsx-001.xlsx",
         "no-resolvable-target: first sheet carries an internal relationship which v1 CopySheet refuses to clone (OOX-E-047)"),
        // W5 pptx structural ops — empirical applicability (26-file corpus):
        // add_slide/duplicate_slide/add_shape/delete_shape/add_table/add_run_text
        // apply corpus-wide (0 gaps). The gaps below are files the op has no valid
        // target for; the sweep body attempts anyway and the writer honestly
        // refuses (OOX-E-058) or the strong check catches the no-op.
        ("pptx_delete_slide", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "merged-cells-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "merged-cells-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_delete_slide", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"),
        ("pptx_move_slide", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "merged-cells-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "merged-cells-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_move_slide", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: single-slide deck has no slide order to move (identity move stays byte-identical)"),
        ("pptx_delete_table", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_delete_table", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_row", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_add_table_col", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "image-textwrap-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "image-textwrap-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "scanned-ocr-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "scanned-ocr-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_table_cell_props", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no table shape"),
        ("pptx_set_picture_crop", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "cjk-text-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "cjk-text-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "comments-annotations-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "comments-annotations-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "custom-styles-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "custom-styles-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "embedded-ole-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "embedded-ole-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "long-deck-300-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "long-deck-300-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "merged-cells-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "merged-cells-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "multi-master-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "numbering-restarts-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "numbering-restarts-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "protected-readonly-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "protected-readonly-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "rtl-text-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "rtl-text-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "smartart-drawing-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "smartart-drawing-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "unicode-edge-pptx-001.pptx",
         "no-resolvable-target: deck has no picture"),
        ("pptx_set_picture_crop", "unicode-edge-pptx-002.pptx",
         "no-resolvable-target: deck has no picture"),
        // B4: charts-pptx-001 is the first corpus deck whose slides carry no
        // text shape (chart graphic frames surface as Drawing, never as text),
        // so the three text-target ops honestly refuse it.
        // D2: charts-pptx-002 (five chart slides, no text shapes) refuses the
        // same three ops for the same reason.
        ("set_slide_text", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        ("set_slide_text", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        ("pptx_delete_shape", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        ("pptx_delete_shape", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        ("pptx_add_run_text", "charts-pptx-001.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        ("pptx_add_run_text", "charts-pptx-002.pptx",
         "no-resolvable-target: deck has no shape carrying text"),
        // A6 (audit V6): the workbook-protection sweep is flag-only now (a
        // password operand refuses OOX-E-087); this corpus file already
        // carries the marker attribute, so absent-before cannot be proven.
        ("set_workbook_protection", "protected-readonly-xlsx-001.xlsx",
         "input-already-has-marker: input workbookProtection already carries lockStructure=\"1\""),
    ];

    /// The declared reason for an `(op, file)` pair, if it is a declared gap.
    pub fn gap(op: &str, file: &str) -> Option<&'static str> {
        GAPS.iter()
            .find(|(o, f, _)| *o == op && *f == file)
            .map(|(_, _, r)| *r)
    }

    /// All declared files for one op.
    pub fn gaps_for(op: &str) -> Vec<(&'static str, &'static str)> {
        GAPS.iter()
            .filter(|(o, _, _)| *o == op)
            .map(|(_, f, r)| (*f, *r))
            .collect()
    }

    /// Ops that have at least one declared gap (used to catch typos in the
    /// sweep's op name: an unknown op must have no entries).
    pub fn ops() -> Vec<&'static str> {
        let mut out: Vec<&'static str> = GAPS.iter().map(|(o, _, _)| *o).collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

// ---------------------------------------------------------------------------
// Marker constants — unique tokens that no corpus fixture contains (verified:
// "ZZNET" occurs in 0 of the 89 corpus OOXML blobs), so "absent before,
// present after" is a real assertion rather than a tautology.
// ---------------------------------------------------------------------------

const DOCX_STYLE_MARKER: &str = "ZZNETSTYLE";
const DOCX_ASSIGN_MARKER: &str = "ZZNETASSIGN";
const DOCX_LINK_TARGET: &str = "https://zznet.example/ZZNETLINK";
const DOCX_LINK_MARKER: &str = "ZZNETLINK";
const DOCX_FONT_MARKER: &str = "ZZNETFONT";
const DOCX_REPLACE_MARKER: &str = "ZZNETREPLACETEXT";
const DOCX_INSERT_MARKER: &str = "ZZNETINSNODE";
const DOCX_TRACK_INSERT_MARKER: &str = "ZZNETTINSNODE";
/// Structural token for the tracked-delete ops (no free-text field exists).
/// Structural token for the tracked-delete ops (no free-text field exists; the
/// writer wraps the target in `<w:del …>`).
const DOCX_DEL_TOKEN: &str = "<w:del ";
/// Author attribute the writer stamps on every tracked deletion — the op's
/// `author` field, threaded through (A9 / audit V10; the pre-A9 wrapper
/// hardcoded "stichos"). Must match the author the sweeps pass below.
const DOCX_DEL_AUTHOR_NEEDLE: &str = "w:author=\"test-author\"";
const XLSX_FREEZE_TOKEN: &str = "state=\"frozen\"";
const XLSX_FILTER_RANGE: &str = "A1:D7";
const XLSX_FILTER_TOKEN: &str = "ref=\"A1:D7\"";
const XLSX_ROWCOL_TOKEN: &str = "width=\"31.27\"";
const XLSX_CF_MARKER: &str = "ZZNETCF";
const XLSX_PROTECT_MARKER: &str = "ZZNETPASS";
const XLSX_PAGESETUP_TOKEN: &str = "paperSize=\"9\"";
const XLSX_LINK_TARGET: &str = "https://zznet.example/ZZNETXLINK";
const XLSX_LINK_MARKER: &str = "ZZNETXLINK";
const XLSX_CELL_STYLE_MARKER: &str = "ZZNET0.00";
const XLSX_DEFNAME_MARKER: &str = "ZZNETDEFNAME";
const XLSX_DV_MARKER: &str = "ZZNETDVF";
const XLSX_TABLE_MARKER: &str = "ZZNETTABLE";
const XLSX_VALUE_MARKER: &str = "ZZNETCELLVALUE";
const XLSX_RICH_MARKER: &str = "ZZNETRICHCELL";
// W4 sheet-level / comment / formula / merge / shift / sort markers.
const XLSX_SHEET_MARKER: &str = "ZZNETNEWSHEET";
const XLSX_RENAME_MARKER: &str = "ZZNETRENAMED";
const XLSX_COPY_MARKER: &str = "ZZNETCOPY";
const XLSX_COMMENT_MARKER: &str = "ZZNETCOMMENT";
const XLSX_FORMULA_MARKER: &str = "ZZNETFORMULA";
const XLSX_MERGE_RANGE: &str = "ZZ100:ZZ102";
const PPTX_FILL_TOKEN: &str = "val=\"123456\"";
const PPTX_PIC_MARKER: &str = "ZZNETPIC";
const PPTX_NOTES_MARKER: &str = "ZZNETNOTES";
const PPTX_TEXT_MARKER: &str = "ZZNETSLIDETEXT";
const PPTX_CELL_MARKER: &str = "ZZNETCELLTEXT";
// W5 pptx structural-op sweep markers (ZZNET-prefixed: absent corpus-wide).
const PPTX_SHAPE_MARKER: &str = "ZZNETPPTXSHAPE";
const PPTX_ADDTABLE_MARKER: &str = "ZZNETPXTBCELL";
const PPTX_TBLROW_MARKER: &str = "ZZNETPXTROWCELL";
const PPTX_RUN_MARKER: &str = "ZZNETPXRUNTEXT";
/// `pptx_set_picture_crop` payload: 0.123 → DrawingML thousandths-of-percent
/// `l="12300"` (verified absent corpus-wide).
const PPTX_CROP_LEFT: f64 = 0.123;
const PPTX_CROP_MARKER: &str = "l=\"12300\"";
/// Slide/shape id that resolves in no deck — used when a file has no real
/// target, so the attempt is still made (and honestly rejected).
const UNRESOLVABLE_ID: &str = "zznet-no-such-id";
/// W8 xml_patch escape-hatch sweep marker (ZZNET-prefixed: absent corpus-wide).
const XML_PATCH_MARKER: &str = "ZZNETXMLPATCH";

// ---------------------------------------------------------------------------
// Extra byte-level structure helpers
// ---------------------------------------------------------------------------

/// Raw part text of an already-parsed part map.
fn part_text_of(map: &BTreeMap<String, Vec<u8>>, uri: &str) -> Option<String> {
    map.get(uri)
        .map(|b| String::from_utf8_lossy(b).into_owned())
}

/// `check_chain` against every output part whose URI contains `uri_hint` and
/// that carries `needle`; passes when at least one such occurrence has exactly
/// the expected ancestor prefix.
fn check_chain_in_any(
    out_parts: &BTreeMap<String, Vec<u8>>,
    uri_hint: &str,
    needle: &str,
    expected: &[&str],
    what: &str,
) -> Result<(), String> {
    let mut seen_needle = false;
    let mut last = String::new();
    for (uri, bytes) in out_parts {
        if !uri.contains(uri_hint) || uri.contains("_rels/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        if !text.contains(needle) {
            continue;
        }
        seen_needle = true;
        match check_chain(&text, needle, expected, &format!("{what} [{uri}]")) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    if !seen_needle {
        return Err(format!(
            "{what}: {needle:?} not found in any output part matching {uri_hint:?}"
        ));
    }
    Err(last)
}

/// Chain check where the ancestor chain must start exactly with `prefix` and
/// one of `tails` must appear further out — for payloads whose container is a
/// shape, a picture or a table cell depending on the operand.
fn check_chain_in_any_prefix_tail(
    out_parts: &BTreeMap<String, Vec<u8>>,
    uri_hint: &str,
    needle: &str,
    prefix: &[&str],
    tails: &[&str],
    what: &str,
) -> Result<(), String> {
    let mut seen_needle = false;
    let mut last = String::new();
    for (uri, bytes) in out_parts {
        if !uri.contains(uri_hint) || uri.contains("_rels/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        let pos = match text.find(needle) {
            Some(p) => p,
            None => continue,
        };
        seen_needle = true;
        let chain = ancestors_at(&text, pos);
        let prefix_ok = chain.len() >= prefix.len()
            && chain
                .iter()
                .zip(prefix.iter())
                .all(|(got, want)| got == want);
        let tail_ok = chain[prefix.len()..]
            .iter()
            .any(|n| tails.contains(&n.as_str()));
        if prefix_ok && tail_ok {
            return Ok(());
        }
        last = format!(
            "{what} [{uri}]: {needle:?} ancestors are {chain:?}, expected prefix {prefix:?} \
             with one of {tails:?} further out"
        );
    }
    if !seen_needle {
        return Err(format!(
            "{what}: {needle:?} not found in any output part matching {uri_hint:?}"
        ));
    }
    Err(last)
}

/// [`check_chain_in_any`] with subsequence (rather than exact prefix) matching,
/// for payloads whose intermediate ancestors legitimately vary by fixture
/// (e.g. a run sitting inside a `w:ins` wrapper).
fn check_chain_in_any_contains(
    out_parts: &BTreeMap<String, Vec<u8>>,
    uri_hint: &str,
    needle: &str,
    expected: &[&str],
    what: &str,
) -> Result<(), String> {
    let mut seen_needle = false;
    let mut last = String::new();
    for (uri, bytes) in out_parts {
        if !uri.contains(uri_hint) || uri.contains("_rels/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        if !text.contains(needle) {
            continue;
        }
        seen_needle = true;
        match check_chain_contains(&text, needle, expected, &format!("{what} [{uri}]")) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    if !seen_needle {
        return Err(format!(
            "{what}: {needle:?} not found in any output part matching {uri_hint:?}"
        ));
    }
    Err(last)
}

/// `check_chain`, but the expected names only have to appear in order as a
/// subsequence of the ancestor chain (for payloads whose exact depth the
/// writers vary by fixture).
fn check_chain_contains(
    part: &str,
    needle: &str,
    expected: &[&str],
    what: &str,
) -> Result<(), String> {
    let pos = match part.find(needle) {
        Some(p) => p,
        None => return Err(format!("{what}: {needle:?} not found in part")),
    };
    let chain = ancestors_at(part, pos);
    let mut at = 0usize;
    for name in &chain {
        if at < expected.len() && name == expected[at] {
            at += 1;
        }
    }
    if at != expected.len() {
        return Err(format!(
            "{what}: {needle:?} ancestors {chain:?} do not contain the chain {expected:?}"
        ));
    }
    Ok(())
}

/// The opening tag that `prefix` (e.g. `<c r="A1"`) starts, up to and including
/// its `>`.
fn open_tag_of(part: &str, prefix: &str) -> Option<String> {
    let at = part.find(prefix)?;
    let rest = &part[at..];
    let end = rest.find(">")?;
    Some(rest[..=end].to_string())
}

/// The inner content of the first `<tag>...</tag>` element (tag matched on its
/// local name, any prefix).
fn element_block<'a>(part: &'a str, tag: &str) -> Option<&'a str> {
    let mut from = 0usize;
    while let Some(rel) = part[from..].find('<') {
        let start = from + rel;
        let rest = &part[start + 1..];
        let name: String = rest
            .chars()
            .take_while(|c| !(c.is_whitespace() || *c == '/' || *c == '>' || *c == '!'))
            .collect();
        if local_name(&name) != tag {
            from = start + 1;
            continue;
        }
        let open_end = part[start..].find('>')?;
        let close_needle = format!("</{}", name);
        let close = part[start + open_end + 1..].find(&close_needle)?;
        return Some(&part[start + open_end + 1..start + open_end + 1 + close]);
    }
    None
}

/// Byte offsets (relative to `block`) of every opening `<tag` (local name
/// match, any prefix).
fn tag_positions(block: &str, tag: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = block[from..].find('<') {
        let start = from + rel;
        let rest = &block[start + 1..];
        let name: String = rest
            .chars()
            .take_while(|c| !(c.is_whitespace() || *c == '/' || *c == '>'))
            .collect();
        if local_name(&name) == tag {
            out.push(start);
        }
        from = start + 1;
    }
    out
}

/// Attribute value of the `<tag ...>` element whose opening tag contains
/// `contains` (used to read e.g. the numFmtId of the numFmt carrying a marker).
fn tag_attr_containing(part: &str, tag: &str, contains: &str, attr: &str) -> Option<String> {
    let at = part.find(contains)?;
    // walk backwards to the '<' of the element that carries it
    let head = &part[..at];
    let open = head.rfind('<')?;
    let rest = &part[open..];
    let end = rest.find('>')?;
    let open_tag = &rest[..=end];
    let name: String = open_tag[1..]
        .chars()
        .take_while(|c| !(c.is_whitespace() || *c == '/' || *c == '>'))
        .collect();
    if local_name(&name) != tag {
        return None;
    }
    attr_of_tag(open_tag, attr)
}

/// The `Id` of the `<Relationship>` whose `Target` is (or contains) `target`.
fn hyperlink_rel_id(rels_text: &str, target: &str) -> Option<String> {
    let mut from = 0usize;
    while let Some(rel) = rels_text[from..].find("<Relationship") {
        let start = from + rel;
        let rest = &rels_text[start..];
        let end = rest.find(">")?;
        let tag = &rest[..=end];
        from = start + 1;
        if tag_attr_containing(tag, "Relationship", target, "Target").is_some() {
            if let Some(id) = attr_of_tag(tag, "Id") {
                return Some(id);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Target resolution (IR-driven; never hardcodes sheet/slide names or ids)
// ---------------------------------------------------------------------------

type OpcPkg = adapters_ooxml::opc::OpcPackage;

fn ir_doc(pkg: &OpcPkg) -> Option<gp_core::ir::Document> {
    adapters_ooxml::docx::read_docx_full(pkg)
        .ok()
        .and_then(|r| serde_json::from_slice(&r.ir).ok())
}

fn ir_sheet(pkg: &OpcPkg) -> Option<gp_core::ir::Spreadsheet> {
    adapters_ooxml::xlsx::read_xlsx(pkg)
        .ok()
        .and_then(|r| serde_json::from_slice(&r.ir).ok())
}

/// Element ids of paragraphs carrying text (the writer resolves those through
/// its IR index; empty paragraphs are not addressable).
fn docx_para_targets(doc: &Option<gp_core::ir::Document>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(doc) = doc {
        for section in &doc.sections {
            for item in &section.items {
                if let gp_core::ir::SectionItem::Paragraph(p) = item {
                    if p.runs.iter().any(|r| !r.text.trim().is_empty()) {
                        out.push(p.id.to_string());
                    }
                }
            }
        }
    }
    out
}

/// `(id, text)` of every run carrying text.
fn docx_run_targets(doc: &Option<gp_core::ir::Document>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(doc) = doc {
        for section in &doc.sections {
            for item in &section.items {
                if let gp_core::ir::SectionItem::Paragraph(p) = item {
                    for run in &p.runs {
                        if !run.text.trim().is_empty() {
                            out.push((run.id.to_string(), run.text.clone()));
                        }
                    }
                }
            }
        }
    }
    out
}

fn xlsx_sheet_names(sheet: &Option<gp_core::ir::Spreadsheet>) -> Vec<String> {
    sheet
        .as_ref()
        .map(|s| s.sheets.iter().map(|sh| sh.name.clone()).collect())
        .unwrap_or_default()
}

/// A1-style reference from 0-based row/col.
fn cell_ref_a1(row: usize, col: usize) -> String {
    let mut n = col + 1;
    let mut letters = String::new();
    while n > 0 {
        n -= 1;
        letters.insert(0, (b'A' + (n % 26) as u8) as char);
        n /= 26;
    }
    format!("{}{}", letters, row + 1)
}

/// Cell references of the first sheet, in document order.
fn xlsx_cell_refs(sheet: &Option<gp_core::ir::Spreadsheet>) -> Vec<String> {
    let Some(sh) = sheet.as_ref().and_then(|s| s.sheets.first()) else {
        return Vec::new();
    };
    sh.rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .map(|c| cell_ref_a1(c.row, c.col))
        .collect()
}

/// Cell references of the first sheet that actually carry a value.
fn xlsx_value_cell_refs(sheet: &Option<gp_core::ir::Spreadsheet>) -> Vec<String> {
    let Some(sh) = sheet.as_ref().and_then(|s| s.sheets.first()) else {
        return Vec::new();
    };
    sh.rows
        .iter()
        .flat_map(|r| r.cells.iter())
        .filter(|c| {
            c.value.as_deref().is_some_and(|v| !v.is_empty())
                || c.rich.as_ref().is_some_and(|r| !r.is_empty())
        })
        .map(|c| cell_ref_a1(c.row, c.col))
        .collect()
}

/// A5: the target cell for the `set_cell_rich` sweep — the first cell of the
/// workbook-order first sheet that carries content AND no formula.  The route
/// refuses formula cells (`OOX-E-086`) and empty cells (`OOX-E-081`), so the
/// target must be content-bearing and formula-free.  [`xlsx_value_cell_refs`]
/// is NOT safe here: the reader falls back to a formula's cached value, so a
/// formula cell looks like a value cell (e.g. `formulas-cached-xlsx-001` B1 =
/// `SUM(D1:D5)` cached `30`) and would be refused.
///
/// Also returns the cell's pre-apply plain text (for the old-value-absence
/// check) and a resolver note when no such cell exists (the writer then
/// honestly refuses, and the sweep reconciles the failure against the registry).
fn xlsx_rich_target_cell(f: &SweepFile) -> (String, Option<String>, Option<String>) {
    let sheet = ir_sheet(&f.pkg);
    let Some(sh) = sheet.as_ref().and_then(|s| s.sheets.first()) else {
        return (
            "ZZ999999".to_string(),
            None,
            Some("no-resolvable-target: workbook has no sheet".to_string()),
        );
    };
    for row in &sh.rows {
        for c in &row.cells {
            if c.formula.is_some() {
                continue;
            }
            let has_content = c.value.as_deref().is_some_and(|v| !v.is_empty())
                || c.rich.as_ref().is_some_and(|r| !r.is_empty());
            if !has_content {
                continue;
            }
            let old = c
                .value
                .clone()
                .or_else(|| {
                    c.rich
                        .as_ref()
                        .map(|runs| runs.iter().map(|r| r.text.as_str()).collect::<String>())
                })
                .filter(|s| !s.is_empty());
            return (cell_ref_a1(c.row, c.col), old, None);
        }
    }
    (
        "ZZ999999".to_string(),
        None,
        Some("no-resolvable-target: workbook has no content cell without a formula".to_string()),
    )
}

/// Table names declared on the first sheet.
fn xlsx_table_names(sheet: &Option<gp_core::ir::Spreadsheet>) -> Vec<String> {
    sheet
        .as_ref()
        .and_then(|s| s.sheets.first())
        .map(|sh| sh.tables.iter().map(|t| t.name.clone()).collect())
        .unwrap_or_default()
}

/// Map sheet names to worksheet part URIs via workbook.xml + workbook rels.
fn xlsx_sheet_uri(data: &[u8], name: &str) -> String {
    let parts = opc_part_map(data);
    let wb = part_text_of(&parts, "xl/workbook.xml").unwrap_or_default();
    let rels = part_text_of(&parts, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let mut from = 0usize;
    while let Some(rel) = wb[from..].find("<sheet") {
        let start = from + rel;
        let rest = &wb[start..];
        let end = match rest.find('>') {
            Some(e) => e,
            None => break,
        };
        let tag = &rest[..=end];
        from = start + 1;
        if attr_of_tag(tag, "name").as_deref() != Some(name) {
            continue;
        }
        if let Some(rid) = attr_of_tag(tag, "id").or_else(|| {
            // r:id attribute — attr_of_tag matches on the suffixed name too
            let needle = "r:id=\"";
            let at = tag.find(needle)?;
            let rest = &tag[at + needle.len()..];
            Some(rest[..rest.find('"')?].to_string())
        }) {
            if let Some(target) = rels
                .split("<Relationship")
                .find(|r| r.contains(&format!("Id=\"{rid}\"")))
                .and_then(|r| attr_of_tag(&r[r.find("Target=\"").unwrap_or(0)..], "Target"))
            {
                let trimmed = target.trim_start_matches('/').replace("./", "");
                let joined = if trimmed.starts_with("worksheets/") {
                    format!("xl/{trimmed}")
                } else {
                    trimmed
                };
                if parts.contains_key(&joined) {
                    return joined;
                }
            }
        }
        break;
    }
    // Fallback: the worksheet part whose bytes mention nothing better — the
    // first numbered worksheet.
    parts
        .keys()
        .find(|u| u.starts_with("xl/worksheets/sheet") && u.ends_with(".xml"))
        .cloned()
        .unwrap_or_else(|| "xl/worksheets/sheet1.xml".to_string())
}

/// The (worksheet URI, rels URI) pair where a hyperlink relationship carrying
/// `marker` was written.
fn xlsx_hyperlink_rels(out: &BTreeMap<String, Vec<u8>>, marker: &str) -> Option<(String, String)> {
    for (uri, bytes) in out {
        if !uri.starts_with("xl/worksheets/_rels/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes);
        if !text.contains(marker) {
            continue;
        }
        let sheet = uri
            .strip_prefix("xl/worksheets/_rels/")?
            .strip_suffix(".rels")?;
        return Some((format!("xl/worksheets/{sheet}"), uri.clone()));
    }
    None
}

/// A slide id that resolves in this deck.
fn pptx_slide_id(pkg: &OpcPkg) -> Option<String> {
    ir_pres(pkg).slides.first().map(|s| s.id.to_string())
}

/// `(slide id, shape id)` of the first shape of the first slide.
fn pptx_any_shape(pkg: &OpcPkg) -> Option<(String, String)> {
    let pres = ir_pres(pkg);
    let slide = pres.slides.first()?;
    let shape = slide.elements.first()?;
    Some((slide.id.to_string(), shape.id.to_string()))
}

/// `(slide id, shape id)` of the first shape carrying text.
fn pptx_text_shape(pkg: &OpcPkg) -> Option<(String, String)> {
    let pres = ir_pres(pkg);
    for slide in &pres.slides {
        for el in &slide.elements {
            if el.text.as_deref().is_some_and(|t| !t.is_empty()) {
                return Some((slide.id.to_string(), el.id.to_string()));
            }
        }
    }
    None
}

/// `(slide id, row, col)` of a real table cell in the deck.
fn pptx_table_cell(pkg: &OpcPkg) -> Option<(String, usize, usize)> {
    let pres = ir_pres(pkg);
    for slide in &pres.slides {
        for el in &slide.elements {
            if el.kind == gp_core::ir::SlideElementKind::Table {
                // The IR does not expose cell grids; (0, 0) always exists in a
                // table shape, (1, 1) is tried first by the sweep.
                return Some((slide.id.to_string(), 1, 1));
            }
        }
    }
    None
}

/// Like [`pptx_text_shape`] but also returns the slide's `sldIdLst` ordinal
/// (IR slide order IS the `sldIdLst` order).
fn pptx_text_shape_ord(pkg: &OpcPkg) -> Option<(String, String, usize)> {
    let pres = ir_pres(pkg);
    for (i, slide) in pres.slides.iter().enumerate() {
        for el in &slide.elements {
            if el.text.as_deref().is_some_and(|t| !t.is_empty()) {
                return Some((slide.id.to_string(), el.id.to_string(), i));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// W5 pptx structural helpers (byte-level, part-map based)
// ---------------------------------------------------------------------------

/// The `Target` of relationship `rid` within one `.rels` part's text.
fn rels_target(rels: &str, rid: &str) -> Option<String> {
    let at = rels.find(&format!("Id=\"{rid}\""))?;
    let rest = &rels[at..];
    let elem_end = rest.find('>')?;
    let elem = &rest[..elem_end];
    let tpos = elem.find("Target=\"")? + "Target=\"".len();
    let target = elem[tpos..].split('"').next()?;
    Some(target.to_string())
}

/// Slide part URIs in `sldIdLst` order — the deck's slide order.
fn pptx_sld_order(parts: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let (Some(pres), Some(rels)) = (
        part_text_of(parts, "ppt/presentation.xml"),
        part_text_of(parts, "ppt/_rels/presentation.xml.rels"),
    ) else {
        return Vec::new();
    };
    let Some(start) = pres.find("<p:sldIdLst>") else {
        return Vec::new();
    };
    let Some(end) = pres[start..].find("</p:sldIdLst>") else {
        return Vec::new();
    };
    let lst = &pres[start..start + end];
    let mut out = Vec::new();
    for chunk in lst.split("<p:sldId ").skip(1) {
        let Some(rid) = chunk
            .split("r:id=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
        else {
            continue;
        };
        let Some(target) = rels_target(&rels, rid) else {
            continue;
        };
        let uri = match target.strip_prefix('/') {
            Some(stripped) => stripped.to_string(),
            None => format!("ppt/{target}"),
        };
        out.push(uri);
    }
    out
}

/// Number of `<p:sldId>` entries the presentation part declares.
fn pptx_sld_id_count(parts: &BTreeMap<String, Vec<u8>>) -> usize {
    part_text_of(parts, "ppt/presentation.xml")
        .map(|t| t.matches("<p:sldId ").count())
        .unwrap_or(0)
}

/// `(sldIdLst ordinal, part URI)` of the first slide carrying an `<a:tbl>`.
fn pptx_table_slide(parts: &BTreeMap<String, Vec<u8>>) -> Option<(usize, String)> {
    pptx_sld_order(parts)
        .into_iter()
        .enumerate()
        .find_map(|(i, uri)| {
            let t = part_text_of(parts, &uri)?;
            t.contains("<a:tbl>").then_some((i, uri))
        })
}

/// `(sldIdLst ordinal, cNvPr id)` of the first `<p:pic>` in the deck.
fn pptx_first_pic(parts: &BTreeMap<String, Vec<u8>>) -> Option<(usize, String)> {
    for (i, uri) in pptx_sld_order(parts).iter().enumerate() {
        let Some(text) = part_text_of(parts, uri) else {
            continue;
        };
        let Some(pic_at) = text.find("<p:pic>") else {
            continue;
        };
        let rest = &text[pic_at..];
        let Some(id_at) = rest.find("cNvPr id=\"") else {
            continue;
        };
        let id: String = rest[id_at + "cNvPr id=\"".len()..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if id.is_empty() {
            continue;
        }
        return Some((i, id));
    }
    None
}

/// Count of `<name>` elements (boundary-checked: the character after the tag
/// name must be `>`, a space or `/`, so `a:tc` never matches `a:tcPr`).
fn count_elem(text: &str, name: &str) -> usize {
    let open = format!("<{name}");
    let mut n = 0;
    let mut from = 0;
    while let Some(rel) = text[from..].find(&open) {
        let at = from + rel;
        let after = &text[at + open.len()..];
        if after.starts_with('>') || after.starts_with(' ') || after.starts_with('/') {
            n += 1;
        }
        from = at + 1;
    }
    n
}

/// Raw text of every `<a:t>` element, in document order.
fn extract_a_t(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find("<a:t>") {
        let at = from + rel + "<a:t>".len();
        let Some(end) = text[at..].find("</a:t>") else {
            break;
        };
        out.push(text[at..at + end].to_string());
        from = at + end;
    }
    out
}

/// Occurrences of `needle` as a substring across every part of the package.
fn package_count(parts: &BTreeMap<String, Vec<u8>>, needle: &str) -> usize {
    parts
        .values()
        .map(|b| String::from_utf8_lossy(b).matches(needle).count())
        .sum()
}

/// The first non-whitespace `<a:t>` text of `slide_uri`, when it occurs
/// EXACTLY once package-wide — a removal payload only the deleted subtree
/// carries. Only the FIRST candidate is considered: later runs may belong to
/// shapes the op does not touch.
fn pptx_unique_a_t(parts: &BTreeMap<String, Vec<u8>>, slide_uri: &str) -> Option<String> {
    let text = part_text_of(parts, slide_uri)?;
    let cand = extract_a_t(&text)
        .into_iter()
        .find(|t| !t.trim().is_empty())?;
    (package_count(parts, &cand) == 1).then_some(cand)
}

/// First package-unique non-whitespace `<a:t>` inside the first `<a:tbl>`
/// subtree of `slide_uri` — the table-delete removal payload. Every candidate
/// here lies inside the deleted table, so scanning onward is safe.
fn pptx_tbl_unique_a_t(parts: &BTreeMap<String, Vec<u8>>, slide_uri: &str) -> Option<String> {
    let text = part_text_of(parts, slide_uri)?;
    let start = text.find("<a:tbl>")? + "<a:tbl>".len();
    let end = start + text[start..].find("</a:tbl>")?;
    for cand in extract_a_t(&text[start..end]) {
        if cand.trim().is_empty() {
            continue;
        }
        if package_count(parts, &cand) == 1 {
            return Some(cand);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Sweep harness
// ---------------------------------------------------------------------------

/// A corpus file prepared once per sweep body: bytes, OPC package, part map.
struct SweepFile {
    name: String,
    data: Vec<u8>,
    pkg: OpcPkg,
    parts: BTreeMap<String, Vec<u8>>,
}

fn sweep_files(ext: &str) -> Vec<SweepFile> {
    corpus_files(ext)
        .iter()
        .map(|p| {
            let data = std::fs::read(p).expect("read corpus file");
            let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse corpus file");
            let parts = opc_part_map(&data);
            SweepFile {
                name: p.file_name().unwrap().to_string_lossy().into_owned(),
                data,
                pkg,
                parts,
            }
        })
        .collect()
}

/// Apply `ops` with the writer for `family` and report rejection as a reason.
fn apply_ops(
    f: &SweepFile,
    family: &str,
    ops: Vec<gp_core::patch::PatchOp>,
) -> Result<(Vec<u8>, Vec<gp_core::diagnostics::Diagnostic>), String> {
    let reject = |diags: &Vec<gp_core::diagnostics::Diagnostic>| -> String {
        let codes: Vec<String> = diags
            .iter()
            .map(|d| format!("{}({:?}): {}", d.code, d.severity, d.message))
            .collect();
        format!("writer rejected the patch: {codes:?}")
    };
    match family {
        "docx" => match adapters_ooxml::docx_writer::DocxPatchWriter::new(&f.pkg, ops).write() {
            Ok(r) => Ok((r.output, r.diagnostics)),
            Err(d) => Err(reject(&d)),
        },
        "xlsx" => match adapters_ooxml::xlsx_writer::XlsxPatchWriter::new(&f.pkg, ops).write() {
            Ok(r) => Ok((r.output, r.diagnostics)),
            Err(d) => Err(reject(&d)),
        },
        _ => match adapters_ooxml::pptx_writer::PptxPatchWriter::new(&f.pkg, ops).write() {
            Ok(r) => Ok((r.output, r.diagnostics)),
            Err(d) => Err(reject(&d)),
        },
    }
}

/// Apply + strong verification + (optionally) a structural check, turning the
/// whole thing into a `Result` the sweep can reconcile against the registry.
fn sweep_apply(
    f: &SweepFile,
    family: &str,
    op_name: &str,
    ops: Vec<gp_core::patch::PatchOp>,
    marker: Option<&str>,
    removed: Option<&str>,
    target_note: Option<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let note = |err: String| match target_note {
        Some(n) => format!("{n}; {err}"),
        None => err,
    };
    let (output, diagnostics) = apply_ops(f, family, ops).map_err(note)?;
    check_apply_strong(
        &f.data,
        &f.parts,
        &output,
        &diagnostics,
        &format!("{op_name} × {}", f.name),
        None,
        marker,
        removed,
    )
    .map_err(note)
}

/// W8: apply ops through the FULL executor (`OoxmlExecutor::execute`).  The
/// legacy `apply_ops` path drives the format writers directly — they treat
/// `PatchOp::XmlPatch` as already applied by the executor's package
/// pre-pass, so the escape hatch can only be swept through this path.
fn apply_ops_executor(
    f: &SweepFile,
    format: gp_core::executor::FormatType,
    ops: Vec<gp_core::patch::PatchOp>,
) -> Result<(Vec<u8>, Vec<gp_core::diagnostics::Diagnostic>), String> {
    let result = adapters_ooxml::executor::OoxmlExecutor::default().execute(&f.data, format, &ops);
    if result.accepted {
        Ok((result.output, result.diagnostics))
    } else {
        let codes: Vec<String> = result
            .diagnostics
            .iter()
            .map(|d| format!("{}({:?}): {}", d.code, d.severity, d.message))
            .collect();
        Err(format!("executor rejected the batch: {codes:?}"))
    }
}

/// [`sweep_apply`] variant routing through the executor (W8 xml_patch).
fn sweep_apply_executor(
    f: &SweepFile,
    format: gp_core::executor::FormatType,
    op_name: &str,
    ops: Vec<gp_core::patch::PatchOp>,
    marker: Option<&str>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let (output, diagnostics) = apply_ops_executor(f, format, ops)?;
    check_apply_strong(
        &f.data,
        &f.parts,
        &output,
        &diagnostics,
        &format!("{op_name} × {}", f.name),
        None,
        marker,
        None,
    )
}

/// Fold a "no valid target" resolution into a fallback operand that the writer
/// must honestly reject, keeping the resolver's reason as the failure note.
fn target_or_fallback<T: Clone>(
    resolved: Option<T>,
    fallback: T,
    reason: &str,
) -> (T, Option<String>) {
    match resolved {
        Some(v) => (v, None),
        None => (fallback, Some(reason.to_string())),
    }
}

/// Run one op over its whole compatible corpus and reconcile the failure set
/// with the gap registry — both directions are hard failures.
fn run_sweep(op: &'static str, ext: &str, mut body: impl FnMut(&SweepFile) -> Result<(), String>) {
    let files = sweep_files(ext);
    assert!(!files.is_empty(), "sweep {op}: no corpus {ext} files found");
    let mut failures: BTreeMap<String, String> = BTreeMap::new();
    for file in &files {
        if let Err(reason) = body(file) {
            failures.insert(file.name.clone(), reason);
        }
    }
    let declared = gap_registry::gaps_for(op);
    let mut problems: Vec<String> = Vec::new();
    for (file, reason) in &failures {
        if gap_registry::gap(op, file).is_none() {
            problems.push(format!(
                "UNEXPECTED FAILURE — {op} × {file} fails but is not in the gap registry: {reason}"
            ));
        }
    }
    let present: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    for (file, why) in &declared {
        if !present.contains(file) {
            problems.push(format!(
                "REGISTRY STALE — {op} × {file} is registered ({why:?}) but the file is not in the corpus"
            ));
            continue;
        }
        if !failures.contains_key(*file) {
            problems.push(format!(
                "REGISTRY STALE — {op} × {file} is registered as a gap ({why:?}) but the apply now PASSES"
            ));
        }
    }
    println!(
        "[sweep {op}] files={} passed={} failed={} registered={}",
        files.len(),
        files.len() - failures.len(),
        failures.len(),
        declared.len()
    );
    assert!(
        problems.is_empty(),
        "sweep {op} found {} problem(s):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Shared structural verifications (used by the per-op tests and the sweeps)
// ---------------------------------------------------------------------------

/// Source part a `.rels` part belongs to: `word/_rels/document.xml.rels` →
/// `word/document.xml`.
fn rels_source_uri(rels_uri: &str) -> Option<String> {
    let at = rels_uri.find("/_rels/")?;
    let head = &rels_uri[..at];
    let tail = rels_uri[at + "/_rels/".len()..].strip_suffix(".rels")?;
    Some(format!("{head}/{tail}"))
}

/// A hyperlink/relationship op must produce BOTH sides of the wiring: the
/// `<Relationship>` carrying `target` (marker-bearing) in a rels part matching
/// `rels_hint`, and an element in the source part whose `r:id` matches that
/// relationship and whose parent chain is `ref_parents`.
fn check_rel_and_ref(
    out: &BTreeMap<String, Vec<u8>>,
    rels_hint: &str,
    target: &str,
    ref_parents: &[&str],
    what: &str,
) -> Result<(), String> {
    for (uri, bytes) in out {
        if !uri.contains("_rels/") || !uri.contains(rels_hint) {
            continue;
        }
        let rels = String::from_utf8_lossy(bytes).into_owned();
        if !rels.contains(target) {
            continue;
        }
        check_chain(
            &rels,
            target,
            &["Relationship", "Relationships"],
            &format!("{what} [{uri}]"),
        )?;
        let rid = match hyperlink_rel_id(&rels, target) {
            Some(id) => id,
            None => return Err(format!("{what} [{uri}]: no relationship Id for {target:?}")),
        };
        let source = match rels_source_uri(uri) {
            Some(s) => s,
            None => return Err(format!("{what}: cannot derive source of {uri}")),
        };
        let src_text = match part_text_of(out, &source) {
            Some(t) => t,
            None => return Err(format!("{what}: source part {source} missing from output")),
        };
        return check_chain(
            &src_text,
            &format!("r:id=\"{rid}\""),
            ref_parents,
            &format!("{what} [{source}]"),
        );
    }
    Err(format!(
        "{what}: no rels part matching {rels_hint:?} carries a relationship to {target:?}"
    ))
}

/// SetCellStyle structure: the marker numFmt lives in `<numFmts>`, the appended
/// `<xf>` in `<cellXfs>` references it, and the target cell points at that xf
/// through its `s=` attribute.
fn check_cell_style_structure(
    input: &[u8],
    out: &BTreeMap<String, Vec<u8>>,
    sheet_name: &str,
    cell: &str,
    marker: &str,
    what: &str,
) -> Result<(), String> {
    let styles = match part_text_of(out, "xl/styles.xml") {
        Some(s) => s,
        None => return Err(format!("{what}: xl/styles.xml missing from output")),
    };
    check_chain(&styles, marker, &["numFmt", "numFmts", "styleSheet"], what)?;
    let numfmt_id = match tag_attr_containing(&styles, "numFmt", marker, "numFmtId") {
        Some(v) => v,
        None => return Err(format!("{what}: no numFmtId on the marker numFmt")),
    };
    let xfs = match element_block(&styles, "cellXfs") {
        Some(b) => b,
        None => return Err(format!("{what}: no <cellXfs> block in styles.xml")),
    };
    let xf_tags = tag_positions(xfs, "xf");
    let Some((&last, _)) = xf_tags.split_last() else {
        return Err(format!("{what}: <cellXfs> has no xf entries"));
    };
    let rest = &xfs[last..];
    let end = rest.find('>').unwrap_or(rest.len() - 1);
    let xf_open = &rest[..=end];
    if !xf_open.contains(&format!("numFmtId=\"{numfmt_id}\"")) {
        return Err(format!(
            "{what}: last cellXfs xf does not reference numFmtId {numfmt_id}: {xf_open}"
        ));
    }
    let xf_index = xf_tags.len() - 1;
    let sheet_uri = xlsx_sheet_uri(input, sheet_name);
    let sheet_xml = match part_text_of(out, &sheet_uri) {
        Some(t) => t,
        None => return Err(format!("{what}: {sheet_uri} missing from output")),
    };
    let cell_open = match open_tag_of(&sheet_xml, &format!("<c r=\"{cell}\"")) {
        Some(t) => t,
        None => return Err(format!("{what}: cell {cell} not present in {sheet_uri}")),
    };
    match attr_of_tag(&cell_open, "s").as_deref() {
        Some(v) if v == xf_index.to_string() => Ok(()),
        other => Err(format!(
            "{what}: cell {cell} must carry s=\"{xf_index}\"; got {other:?} in {cell_open}"
        )),
    }
}

/// Where a string cell payload actually landed: either inline in a worksheet
/// cell (`<c>` inside `<row>`) or in the shared-string table (`<t>` in `<sst>`).
fn check_string_payload(
    out: &BTreeMap<String, Vec<u8>>,
    marker: &str,
    what: &str,
) -> Result<(), String> {
    let mut errs = Vec::new();
    for (uri, bytes) in out {
        if uri.contains("_rels/") {
            continue;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        if !text.contains(marker) {
            continue;
        }
        if uri.ends_with("sharedStrings.xml") {
            // A2 (audit V1): a `set_cell_value` on a `t="s"` cell appends a new
            // `<si><t>…</t></si>` to the shared-string table, so the marker's
            // ancestor chain is `t` → `si` → `sst` (innermost first).  The old
            // expectation `["t", "sst"]` was unsatisfiable for any valid SST —
            // CT_SST's only children are `<si>`, so no `<t>` is a direct child
            // of `<sst>` — and was never exercised because the corpus had zero
            // sharedStrings files before the shared-strings fixture landed.
            match check_chain(
                &text,
                marker,
                &["t", "si", "sst"],
                &format!("{what} [{uri}]"),
            ) {
                Ok(()) => return Ok(()),
                Err(e) => errs.push(e),
            }
        } else {
            match check_chain_contains(
                &text,
                marker,
                &["c", "row", "sheetData"],
                &format!("{what} [{uri}]"),
            ) {
                Ok(()) => return Ok(()),
                Err(e) => errs.push(e),
            }
        }
    }
    if errs.is_empty() {
        Err(format!(
            "{what}: payload {marker:?} landed in no content part"
        ))
    } else {
        Err(errs.join(" | "))
    }
}

/// Does the opening tag `<tag …>` carry attribute `name` with value `value`?
/// The attribute name must be delimited (the byte before it is whitespace or
/// the tag has no preceding attribute), so `r` does not match a longer name
/// ending in `r`, and `r="A1"` does not match `r="A10"` (the closing quote is
/// part of the needle).
fn open_tag_has_attr(tag: &str, name: &str, value: &str) -> bool {
    let rest = tag.trim_start_matches('<');
    let needle = format!("{name}=\"{value}\"");
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i + needle.len() <= rest.len() {
        if &rest[i..i + needle.len()] == needle.as_str()
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
        {
            return true;
        }
        i += 1;
    }
    false
}

/// The full `<c …>…</c>` block of the cell whose `r` attribute is `cell_ref`
/// (attribute-order agnostic — the writer sorts attributes, so `r`/`s`/`t`
/// order is not guaranteed to match the source).  Cells never nest, so the
/// first closing tag whose local name is `c` after the opening tag closes the
/// block; a self-closing cell yields just its opening tag.  `None` if no such
/// cell exists.
fn cell_block_by_ref(part: &str, cell_ref: &str) -> Option<String> {
    let bytes = part.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let name: String = part[i + 1..]
            .chars()
            .take_while(|c| !(c.is_whitespace() || *c == '/' || *c == '>' || *c == '!'))
            .collect();
        if local_name(&name) != "c" {
            i += 1;
            continue;
        }
        // End of the opening tag: the first '>' outside a quoted attribute.
        let mut j = i + 1;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let c = bytes[j];
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == b'"' || c == b'\'' => quote = Some(c),
                None if c == b'>' => break,
                None => {}
            }
            j += 1;
        }
        let open_end = j.min(bytes.len().saturating_sub(1));
        let open_tag = &part[i..=open_end];
        if open_tag_has_attr(open_tag, "r", cell_ref) {
            if open_tag.trim_end().ends_with("/>") {
                return Some(open_tag.to_string());
            }
            // First closing tag with local name `c` closes the cell (cells do
            // not nest; the inner <is>/<r>/<t>/<rPr> close with their own names).
            let mut k = open_end + 1;
            while k < bytes.len() {
                if part[k..].starts_with("</") {
                    let mut e = k + 2;
                    while e < bytes.len() && bytes[e] != b'>' {
                        e += 1;
                    }
                    let close_name: String = part[k + 2..e.min(bytes.len())]
                        .chars()
                        .take_while(|c| *c != '>' && !c.is_whitespace())
                        .collect();
                    if local_name(&close_name) == "c" {
                        let end = e.min(bytes.len().saturating_sub(1));
                        return Some(part[i..=end].to_string());
                    }
                }
                k += 1;
            }
            return None;
        }
        i = open_end + 1;
    }
    None
}

/// A5 (audit V5): verify a `set_cell_rich` write REPLACED the target cell's
/// content with a single rich `<is>` — the exact defect the pre-A5 route had
/// (it appended a second `<is>` beside the old `<v>`/`<is>`, producing
/// schema-invalid XML whose OLD value openpyxl still read).  The worksheet
/// part is located the same way the route resolves it: the first part in
/// BTreeMap (sorted-URI) order carrying a cell with `r = cell_ref` — for a
/// multi-sheet workbook that is not necessarily the workbook-order first sheet.
///
/// Cell-scoped invariants:
///   - the cell carries `t="inlineStr"`;
///   - exactly one `<is>` child (replacement, not append);
///   - no `<v>` child (any prior numeric/shared-string cache is gone);
///   - the marker's ancestor chain is `t → r → is → c`.
///
/// `old_value`, when `Some` and not a substring of `marker`, must be absent
/// from the cell's `<is>` content (proves the prior text was replaced).  The
/// absence check is scoped to the `<is>` content, not the whole cell block: a
/// short old value (e.g. a numeric `1`) would otherwise false-positive against
/// the cell reference `r="A1"`.
fn check_rich_cell_replaced(
    out: &BTreeMap<String, Vec<u8>>,
    cell_ref: &str,
    old_value: Option<&str>,
    marker: &str,
    what: &str,
) -> Result<(), String> {
    let mut uris: Vec<&String> = out
        .keys()
        .filter(|u| u.contains("worksheets/") && u.ends_with(".xml"))
        .collect();
    uris.sort();
    let (uri, text, cell) = uris
        .into_iter()
        .find_map(|u| {
            let t = String::from_utf8_lossy(&out[u]).into_owned();
            cell_block_by_ref(&t, cell_ref).map(|b| (u, t, b))
        })
        .ok_or_else(|| format!("{what}: no worksheet part carries cell {cell_ref:?}"))?;

    let open_end = cell.find('>').unwrap_or(cell.len());
    let open_tag = &cell[..open_end];
    if !open_tag_has_attr(open_tag, "t", "inlineStr") {
        return Err(format!(
            "{what} [{uri}]: cell {cell_ref} is not t=\"inlineStr\": {open_tag}"
        ));
    }
    let is_count = tag_positions(&cell, "is").len();
    if is_count != 1 {
        return Err(format!(
            "{what} [{uri}]: cell {cell_ref} must carry exactly one <is> (found {is_count}) — \
             the pre-A5 route appended a second <is> beside the old content: {cell}"
        ));
    }
    if !tag_positions(&cell, "v").is_empty() {
        return Err(format!(
            "{what} [{uri}]: cell {cell_ref} still carries a <v> after the rich write: {cell}"
        ));
    }
    // Marker ancestor chain t → r → is → c (innermost first).
    check_chain(
        &text,
        marker,
        &["t", "r", "is", "c"],
        &format!("{what} [{uri}]"),
    )?;
    // Old content replaced (scoped to the <is> content to avoid the cell-ref
    // false positive on short numeric old values).
    if let Some(old) = old_value {
        if !old.is_empty() && !marker.contains(old) {
            let is_content = element_block(&cell, "is").unwrap_or_default();
            if is_content.contains(old) {
                return Err(format!(
                    "{what} [{uri}]: old value {old:?} survived in cell {cell_ref} — content was \
                     not replaced: {cell}"
                ));
            }
        }
    }
    Ok(())
}

// ===========================================================================
// DOCX op × corpus sweeps (all corpus .docx files)
// ===========================================================================

use gp_core::patch::PatchOp;

/// First locatable paragraph, else an unlocatable positional id so the writer
/// honestly reports the no-op.
fn sweep_docx_para(f: &SweepFile) -> (String, Option<String>) {
    let doc = ir_doc(&f.pkg);
    target_or_fallback(
        docx_para_targets(&doc).into_iter().next(),
        "para:0".to_string(),
        "no-resolvable-target: docx exposes no paragraph carrying text (positional fallback para:0)",
    )
}

/// First locatable run `(id, text)`.
fn sweep_docx_run(f: &SweepFile) -> (String, String, Option<String>) {
    let doc = ir_doc(&f.pkg);
    match docx_run_targets(&doc).into_iter().next() {
        Some((id, text)) => (id, text, None),
        None => (
            "run:0".to_string(),
            String::new(),
            Some(
                "no-resolvable-target: docx exposes no run carrying text (positional fallback run:0)"
                    .to_string(),
            ),
        ),
    }
}

#[test]
fn sweep_docx_set_style() {
    run_sweep("set_style", "docx", |f| {
        let op = PatchOp::SetStyle {
            style_id: DOCX_STYLE_MARKER.into(),
            name: "ZZNET Style".into(),
            style_type: "paragraph".into(),
            based_on: Some("Normal".into()),
            bold: Some(true),
            italic: None,
            font_name: Some("Calibri".into()),
            font_size_pt: Some(14.0),
        };
        let out = sweep_apply(
            f,
            "docx",
            "set_style",
            vec![op],
            Some(DOCX_STYLE_MARKER),
            None,
            None,
        )?;
        let styles = part_text_of(&out, "word/styles.xml")
            .ok_or_else(|| "word/styles.xml missing from output".to_string())?;
        check_chain(
            &styles,
            DOCX_STYLE_MARKER,
            &["style", "styles"],
            "set_style",
        )
    });
}

#[test]
fn sweep_docx_assign_style() {
    run_sweep("assign_style", "docx", |f| {
        let (para, note) = sweep_docx_para(f);
        let op = PatchOp::AssignStyle {
            elem: gp_core::ir::ElementId::from_str(&para),
            style_id: DOCX_ASSIGN_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "docx",
            "assign_style",
            vec![op],
            Some(DOCX_ASSIGN_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "word/",
            DOCX_ASSIGN_MARKER,
            &["pStyle", "pPr", "p"],
            "assign_style",
        )
    });
}

#[test]
fn sweep_docx_add_hyperlink() {
    run_sweep("add_hyperlink", "docx", |f| {
        let (para, note) = sweep_docx_para(f);
        let op = PatchOp::AddHyperlink {
            target: DOCX_LINK_TARGET.into(),
            elem: gp_core::ir::ElementId::from_str(&para),
            tooltip: Some("ZZNET Tooltip".into()),
        };
        let out = sweep_apply(
            f,
            "docx",
            "add_hyperlink",
            vec![op],
            Some(DOCX_LINK_MARKER),
            None,
            note.as_deref(),
        )?;
        check_rel_and_ref(
            &out,
            "word/",
            DOCX_LINK_TARGET,
            &["hyperlink", "p"],
            "add_hyperlink",
        )
    });
}

#[test]
fn sweep_docx_replace_text() {
    run_sweep("replace_text", "docx", |f| {
        let (run, _text, note) = sweep_docx_run(f);
        let op = PatchOp::ReplaceText {
            elem: gp_core::ir::ElementId::from_str(&run),
            old: String::new(),
            new: DOCX_REPLACE_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "docx",
            "replace_text",
            vec![op],
            Some(DOCX_REPLACE_MARKER),
            None,
            note.as_deref(),
        )?;
        // The run's text must sit in a w:t inside a w:r inside a w:p — the run
        // may legitimately be wrapped (e.g. inside a w:ins in revision docs).
        check_chain_in_any_contains(
            &out,
            "word/",
            DOCX_REPLACE_MARKER,
            &["t", "r", "p"],
            "replace_text",
        )
    });
}

#[test]
fn sweep_docx_set_run_props() {
    run_sweep("set_run_props", "docx", |f| {
        let (run, _text, note) = sweep_docx_run(f);
        let op = PatchOp::SetRunProps {
            elem: gp_core::ir::ElementId::from_str(&run),
            props: gp_core::patch::RunProperties {
                bold: true,
                italic: false,
                font_name: Some(DOCX_FONT_MARKER.into()),
                font_size_pt: Some(14.0),
                ..Default::default()
            },
        };
        let out = sweep_apply(
            f,
            "docx",
            "set_run_props",
            vec![op],
            Some(DOCX_FONT_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "word/",
            DOCX_FONT_MARKER,
            &["rFonts", "rPr", "r"],
            "set_run_props",
        )
    });
}

#[test]
fn sweep_docx_insert() {
    run_sweep("insert", "docx", |f| {
        let (para, note) = sweep_docx_para(f);
        let op = PatchOp::Insert {
            anchor: gp_core::ir::ElementId::from_str(&para),
            kind: DOCX_INSERT_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "docx",
            "insert",
            vec![op],
            Some(DOCX_INSERT_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "word/",
            DOCX_INSERT_MARKER,
            &[DOCX_INSERT_MARKER, "p"],
            "insert",
        )
    });
}

#[test]
fn sweep_docx_track_insert() {
    run_sweep("track_insert", "docx", |f| {
        let (para, note) = sweep_docx_para(f);
        let op = PatchOp::TrackInsert {
            anchor: gp_core::ir::ElementId::from_str(&para),
            kind: DOCX_TRACK_INSERT_MARKER.into(),
            author: "test-author".into(),
            timestamp: "2026-11-26T00:00:00Z".into(),
        };
        let out = sweep_apply(
            f,
            "docx",
            "track_insert",
            vec![op],
            Some(DOCX_TRACK_INSERT_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "word/",
            DOCX_TRACK_INSERT_MARKER,
            &[DOCX_TRACK_INSERT_MARKER, "ins", "p"],
            "track_insert",
        )
    });
}

#[test]
fn sweep_docx_track_delete() {
    run_sweep("track_delete", "docx", |f| {
        let (run, _text, note) = sweep_docx_run(f);
        let op = PatchOp::TrackDelete {
            elem: gp_core::ir::ElementId::from_str(&run),
            author: "test-author".into(),
            timestamp: "2026-11-26T00:00:00Z".into(),
        };
        let out = sweep_apply(
            f,
            "docx",
            "track_delete",
            vec![op],
            Some(DOCX_DEL_TOKEN),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any_contains(
            &out,
            "word/",
            DOCX_DEL_AUTHOR_NEEDLE,
            &["del", "p"],
            "track_delete",
        )
    });
}

#[test]
fn sweep_docx_delete() {
    run_sweep("delete", "docx", |f| {
        // A run whose text occurs exactly once in the whole package, so that
        // "present before / absent after" is a meaningful assertion.
        let hay = parts_text(&f.parts);
        let doc = ir_doc(&f.pkg);
        let unique = docx_run_targets(&doc).into_iter().find(|(_id, text)| {
            text.chars().count() >= 4 && hay.matches(text.as_str()).count() == 1
        });
        let (run, text, note) = match unique {
            Some((id, text)) => (id, text, None),
            None => (
                "run:999999".to_string(),
                String::new(),
                Some(
                    "no-resolvable-target: no run with a package-unique text to delete".to_string(),
                ),
            ),
        };
        let op = PatchOp::Delete {
            elem: gp_core::ir::ElementId::from_str(&run),
        };
        let out = sweep_apply(
            f,
            "docx",
            "delete",
            vec![op],
            None,
            Some(text.as_str()),
            note.as_deref(),
        )?;
        // structural: the run count of the part that carried the text drops
        let carrier = f
            .parts
            .iter()
            .find(|(_, b)| String::from_utf8_lossy(b).contains(&text))
            .map(|(uri, _)| uri.clone())
            .ok_or_else(|| format!("delete: carrier part of {text:?} not found"))?;
        let before = part_text_of(&f.parts, &carrier).unwrap_or_default();
        let after = part_text_of(&out, &carrier)
            .ok_or_else(|| format!("delete: {carrier} missing from output"))?;
        let n_before = tag_positions(&before, "r").len();
        let n_after = tag_positions(&after, "r").len();
        if n_after >= n_before {
            return Err(format!(
                "delete: {carrier} still has {n_after} of {n_before} runs — nothing was deleted"
            ));
        }
        Ok(())
    });
}

// ===========================================================================
// XLSX op × corpus sweeps (all corpus .xlsx files)
// ===========================================================================

/// First resolvable sheet name, else an unknown name the writer must reject
/// (single-sheet workbooks fall back to their only sheet with OOX-W-032).
fn sweep_xlsx_sheet(f: &SweepFile) -> (String, Option<String>) {
    let sheet = ir_sheet(&f.pkg);
    target_or_fallback(
        xlsx_sheet_names(&sheet).into_iter().next(),
        "ZZNET-NO-SUCH-SHEET".to_string(),
        "no-resolvable-target: spreadsheet IR exposes no sheet",
    )
}

/// First resolvable cell reference of the first sheet.
fn sweep_xlsx_cell(f: &SweepFile, need_value: bool) -> (String, Option<String>) {
    let sheet = ir_sheet(&f.pkg);
    let refs = if need_value {
        xlsx_value_cell_refs(&sheet)
    } else {
        xlsx_cell_refs(&sheet)
    };
    target_or_fallback(
        refs.into_iter().next(),
        "ZZ999999".to_string(),
        if need_value {
            "no-resolvable-target: workbook has no cell carrying a value"
        } else {
            "no-resolvable-target: workbook has no cell at all"
        },
    )
}

#[test]
fn sweep_xlsx_set_cell_style() {
    run_sweep("set_cell_style", "xlsx", |f| {
        let (sheet, snote) = sweep_xlsx_sheet(f);
        let (cell, cnote) = sweep_xlsx_cell(f, false);
        let note = snote.or(cnote.clone());
        let op = PatchOp::SetCellStyle {
            cell_ref: cell.clone(),
            font_color: Some("#000000".into()),
            fill_color: Some("#FFFFFF".into()),
            bold: Some(true),
            italic: Some(false),
            number_format: Some(XLSX_CELL_STYLE_MARKER.into()),
            border: Some("thin".into()),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_cell_style",
            vec![op],
            Some(XLSX_CELL_STYLE_MARKER),
            None,
            note.as_deref(),
        )?;
        check_cell_style_structure(
            &f.data,
            &out,
            &sheet,
            &cell,
            XLSX_CELL_STYLE_MARKER,
            "set_cell_style",
        )
    });
}

#[test]
fn sweep_xlsx_set_freeze_pane() {
    run_sweep("set_freeze_pane", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetFreezePane {
            sheet_name: sheet.clone(),
            row: 2,
            col: 1,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_freeze_pane",
            vec![op],
            Some(XLSX_FREEZE_TOKEN),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_freeze_pane: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_FREEZE_TOKEN,
            &["pane", "sheetView", "sheetViews", "worksheet"],
            "set_freeze_pane",
        )
    });
}

#[test]
fn sweep_xlsx_set_auto_filter() {
    run_sweep("set_auto_filter", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetAutoFilter {
            sheet_name: sheet.clone(),
            range: Some(XLSX_FILTER_RANGE.into()),
            filter_columns: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_auto_filter",
            vec![op],
            Some(XLSX_FILTER_TOKEN),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_auto_filter: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_FILTER_TOKEN,
            &["autoFilter", "worksheet"],
            "set_auto_filter",
        )
    });
}

#[test]
fn sweep_xlsx_set_rowcol_dim() {
    run_sweep("set_rowcol_dim", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetRowColDim {
            sheet_name: sheet.clone(),
            col_index: Some(0),
            width: Some(31.27),
            row_index: Some(0),
            height: Some(28.31),
            hidden: Some(false),
            outline_level: None,
            collapsed: None,
            index_basis: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_rowcol_dim",
            vec![op],
            Some(XLSX_ROWCOL_TOKEN),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_rowcol_dim: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_ROWCOL_TOKEN,
            &["col", "cols", "worksheet"],
            "set_rowcol_dim",
        )
    });
}

#[test]
fn sweep_xlsx_set_conditional_format() {
    run_sweep("set_conditional_format", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetConditionalFormat {
            sheet_name: sheet.clone(),
            sqref: "A1:A10".into(),
            cf_type: "cellIs".into(),
            formula: Some(XLSX_CF_MARKER.into()),
            priority: Some(1),
            rank: None,
            bottom: None,
            operator: None,
            text: None,
            color: None,
            min_type: None,
            min_value: None,
            mid_type: None,
            mid_value: None,
            max_type: None,
            max_value: None,
            icon_set: None,
            reverse: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_conditional_format",
            vec![op],
            Some(XLSX_CF_MARKER),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_conditional_format: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_CF_MARKER,
            &["formula", "cfRule", "conditionalFormatting", "worksheet"],
            "set_conditional_format",
        )
    });
}

#[test]
fn sweep_xlsx_set_sheet_protection() {
    run_sweep("set_sheet_protection", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetSheetProtection {
            sheet_name: sheet.clone(),
            password: Some(XLSX_PROTECT_MARKER.into()),
            protect_sheet: Some(true),
            protect_content: Some(true),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_sheet_protection",
            vec![op],
            Some(XLSX_PROTECT_MARKER),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_sheet_protection: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_PROTECT_MARKER,
            &["sheetProtection", "worksheet"],
            "set_sheet_protection",
        )
    });
}

#[test]
fn sweep_xlsx_set_page_setup() {
    run_sweep("set_page_setup", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetPageSetup {
            sheet_name: sheet.clone(),
            orientation: Some("landscape".into()),
            paper_size: Some(9),
            margin_top: Some(1.0),
            margin_bottom: Some(1.0),
            margin_left: Some(0.75),
            margin_right: Some(0.75),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_page_setup",
            vec![op],
            Some(XLSX_PAGESETUP_TOKEN),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("set_page_setup: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_PAGESETUP_TOKEN,
            &["pageSetup", "worksheet"],
            "set_page_setup",
        )
    });
}

#[test]
fn sweep_xlsx_set_cell_hyperlink() {
    run_sweep("set_cell_hyperlink", "xlsx", |f| {
        let (cell, note) = sweep_xlsx_cell(f, false);
        let op = PatchOp::SetCellHyperlink {
            cell_ref: cell,
            target_url: XLSX_LINK_TARGET.into(),
            tooltip: Some("ZZNET Tooltip".into()),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_cell_hyperlink",
            vec![op],
            Some(XLSX_LINK_MARKER),
            None,
            note.as_deref(),
        )?;
        check_rel_and_ref(
            &out,
            "xl/worksheets/_rels/",
            XLSX_LINK_MARKER,
            &["hyperlink", "hyperlinks", "worksheet"],
            "set_cell_hyperlink",
        )
    });
}

#[test]
fn sweep_xlsx_set_defined_name() {
    run_sweep("set_defined_name", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::SetDefinedName {
            name: XLSX_DEFNAME_MARKER.into(),
            formula: format!("{sheet}!$A$1"),
            sheet_id: Some("1".into()),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_defined_name",
            vec![op],
            Some(XLSX_DEFNAME_MARKER),
            None,
            note.as_deref(),
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "set_defined_name: xl/workbook.xml missing".to_string())?;
        check_chain(
            &wb,
            XLSX_DEFNAME_MARKER,
            &["definedName", "definedNames", "workbook"],
            "set_defined_name",
        )
    });
}

#[test]
fn sweep_xlsx_set_data_validation() {
    run_sweep("set_data_validation", "xlsx", |f| {
        let (cell, note) = sweep_xlsx_cell(f, false);
        let op = PatchOp::SetDataValidation {
            cell_ref: cell,
            validation_type: "list".into(),
            formula1: Some(XLSX_DV_MARKER.into()),
            formula2: None,
            operator: Some("between".into()),
            allow_blank: Some(true),
            prompt: None,
            prompt_title: None,
            error: None,
            error_title: None,
            show_input_message: None,
            show_error_message: None,
            error_style: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_data_validation",
            vec![op],
            Some(XLSX_DV_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "xl/worksheets/sheet",
            XLSX_DV_MARKER,
            &["formula1", "dataValidation", "dataValidations", "worksheet"],
            "set_data_validation",
        )
    });
}

#[test]
fn sweep_xlsx_add_table() {
    run_sweep("add_table", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::AddTable {
            sheet_name: sheet.clone(),
            range: "A1:C10".into(),
            table_name: XLSX_TABLE_MARKER.into(),
            display_name: Some(XLSX_TABLE_MARKER.into()),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "add_table",
            vec![op],
            Some(XLSX_TABLE_MARKER),
            None,
            note.as_deref(),
        )?;
        // the table part itself: marker on the root <table> element
        let table_uri = out
            .keys()
            .find(|u| u.starts_with("xl/tables/table") && u.ends_with(".xml"))
            .cloned()
            .ok_or_else(|| "add_table: no xl/tables/tableN.xml part added".to_string())?;
        let table_xml = part_text_of(&out, &table_uri).unwrap_or_default();
        check_chain(&table_xml, XLSX_TABLE_MARKER, &["table"], "add_table")?;
        // the worksheet references it through <tableParts><tablePart r:id=…/>
        check_rel_and_ref(
            &out,
            "xl/worksheets/_rels/",
            &table_uri["xl/tables/".len()..],
            &["tablePart", "tableParts", "worksheet"],
            "add_table",
        )
    });
}

#[test]
fn sweep_xlsx_remove_table() {
    run_sweep("remove_table", "xlsx", |f| {
        let (sheet, snote) = sweep_xlsx_sheet(f);
        let sheet_ir = ir_sheet(&f.pkg);
        let (table, tnote) = target_or_fallback(
            xlsx_table_names(&sheet_ir).into_iter().next(),
            XLSX_TABLE_MARKER.to_string(),
            "no-resolvable-target: worksheet declares no ListObject table",
        );
        let note = snote.or(tnote);
        let op = PatchOp::RemoveTable {
            sheet_name: sheet,
            table_name: table.clone(),
        };
        // removal op: the table name must be present before, gone after
        sweep_apply(
            f,
            "xlsx",
            "remove_table",
            vec![op],
            None,
            Some(&table),
            note.as_deref(),
        )
        .map(|_| ())
    });
}

#[test]
fn sweep_xlsx_set_cell_value() {
    run_sweep("set_cell_value", "xlsx", |f| {
        let (cell, note) = sweep_xlsx_cell(f, true);
        let op = PatchOp::SetCellValue {
            cell: gp_core::ir::ElementId::from_str(&cell),
            value: XLSX_VALUE_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_cell_value",
            vec![op],
            Some(XLSX_VALUE_MARKER),
            None,
            note.as_deref(),
        )?;
        check_string_payload(&out, XLSX_VALUE_MARKER, "set_cell_value")
    });
}

#[test]
fn sweep_xlsx_set_cell_rich() {
    run_sweep("set_cell_rich", "xlsx", |f| {
        // A5: target a cell that carries content AND no formula — the route
        // refuses formula cells (OOX-E-086) and empty cells (OOX-E-081).
        let (cell, old_value, note) = xlsx_rich_target_cell(f);
        let op = PatchOp::SetCellRich {
            cell: gp_core::ir::ElementId::from_str(&cell),
            runs: vec![gp_core::ir::CellRun {
                text: XLSX_RICH_MARKER.into(),
                bold: Some(true),
                color: None,
                strikethrough: None,
                size: None,
            }],
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_cell_rich",
            vec![op],
            Some(XLSX_RICH_MARKER),
            None,
            note.as_deref(),
        )?;
        check_string_payload(&out, XLSX_RICH_MARKER, "set_cell_rich")?;
        // A5 (audit V5): the write REPLACED the cell's content with a single
        // rich <is> — the pre-A5 route appended a second <is> beside the old
        // content (schema-invalid; openpyxl read the old value).
        check_rich_cell_replaced(
            &out,
            &cell,
            old_value.as_deref(),
            XLSX_RICH_MARKER,
            "set_cell_rich",
        )
    });
}

// ===========================================================================
// W4 XLSX structural sweeps — sheet ops, comments, formulas, merges,
// row/col shifts, sort (all corpus .xlsx files)
// ===========================================================================

/// 0-based (row, col) parsed from an A1-style reference.
fn parse_a1_ref(r: &str) -> Option<(usize, usize)> {
    let col_end = r.find(|c: char| c.is_ascii_digit()).unwrap_or(r.len());
    let col_str = &r[..col_end];
    let row_str = &r[col_end..];
    if col_str.is_empty() || row_str.is_empty() {
        return None;
    }
    let row: usize = row_str.parse().ok()?;
    let mut col = 0usize;
    for b in col_str.bytes() {
        if !b.is_ascii_uppercase() {
            return None;
        }
        col = col * 26 + (b - b'A' + 1) as usize;
    }
    if row == 0 || col == 0 {
        return None;
    }
    Some((row - 1, col - 1))
}

/// The bounding box "A1:{maxcol}{maxrow}" of the first sheet's cells.
fn w4_data_box(sheet: &Option<gp_core::ir::Spreadsheet>) -> Option<String> {
    let sh = sheet.as_ref().and_then(|s| s.sheets.first())?;
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    for r in &sh.rows {
        for c in &r.cells {
            max_row = max_row.max(c.row);
            max_col = max_col.max(c.col);
        }
    }
    if max_row == 0 && max_col == 0 {
        return None;
    }
    Some(format!("A1:{}", cell_ref_a1(max_row, max_col)))
}

/// The A1 range of the first merged range of the first sheet.
fn w4_first_merge(sheet: &Option<gp_core::ir::Spreadsheet>) -> Option<String> {
    let sh = sheet.as_ref().and_then(|s| s.sheets.first())?;
    let m = sh.merged_ranges.first()?;
    Some(format!(
        "{}:{}",
        cell_ref_a1(m.start_row, m.start_col),
        cell_ref_a1(m.end_row, m.end_col)
    ))
}

/// Count of <row> elements in a worksheet part.
fn count_rows(xml: &str) -> usize {
    xml.matches("<row ").count() + xml.matches("<row>").count()
}

/// The <sheet name="..."> sequence of a workbook.xml.
fn sheet_name_order(wb: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = wb[from..].find("<sheet ") {
        let start = from + rel;
        let rest = &wb[start..];
        let end = match rest.find('>') {
            Some(e) => e,
            None => break,
        };
        let tag = &rest[..=end];
        from = start + 1;
        if let Some(name) = attr_of_tag(tag, "name") {
            out.push(name);
        }
    }
    out
}

#[test]
fn sweep_xlsx_add_sheet() {
    run_sweep("add_sheet", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let _ = sheet; // AddSheet appends a fresh sheet; no source needed
        let op = PatchOp::AddSheet {
            sheet_name: XLSX_SHEET_MARKER.into(),
            position: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "add_sheet",
            vec![op],
            Some(XLSX_SHEET_MARKER),
            None,
            note.as_deref(),
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "add_sheet: workbook.xml missing from output".to_string())?;
        check_chain(
            &wb,
            XLSX_SHEET_MARKER,
            &["sheet", "sheets", "workbook"],
            "add_sheet",
        )
    });
}

#[test]
fn sweep_xlsx_rename_sheet() {
    run_sweep("rename_sheet", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::RenameSheet {
            sheet_name: sheet.clone(),
            new_name: XLSX_RENAME_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "rename_sheet",
            vec![op],
            Some(XLSX_RENAME_MARKER),
            None,
            note.as_deref(),
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "rename_sheet: workbook.xml missing from output".to_string())?;
        check_chain(
            &wb,
            XLSX_RENAME_MARKER,
            &["sheet", "sheets", "workbook"],
            "rename_sheet",
        )
    });
}

#[test]
fn sweep_xlsx_copy_sheet() {
    run_sweep("copy_sheet", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        // v1 CopySheet clones EXTERNAL rels only: a first sheet carrying an
        // internal relationship (comments, drawings, oleObjects) has no valid
        // copy source (OOX-E-047).
        let sheet_uri = xlsx_sheet_uri(&f.data, &sheet);
        let rels_uri = format!(
            "xl/worksheets/_rels/{}.rels",
            sheet_uri.rsplit('/').next().unwrap_or("")
        );
        let internal_rels = f
            .parts
            .get(&rels_uri)
            .map(|b| {
                let t = String::from_utf8_lossy(b);
                t.split("<Relationship")
                    .skip(1)
                    .any(|r| !r.contains("TargetMode=\"External\""))
            })
            .unwrap_or(false);
        let (source, note) = if internal_rels {
            (
                "ZZNET-NO-SUCH-SHEET".to_string(),
                Some("no-resolvable-target: first sheet carries an internal relationship which v1 CopySheet refuses to clone (OOX-E-047)".to_string()),
            )
        } else {
            (sheet.clone(), note)
        };
        let op = PatchOp::CopySheet {
            sheet_name: source,
            new_name: XLSX_COPY_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "copy_sheet",
            vec![op],
            Some(XLSX_COPY_MARKER),
            None,
            note.as_deref(),
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "copy_sheet: workbook.xml missing from output".to_string())?;
        check_chain(
            &wb,
            XLSX_COPY_MARKER,
            &["sheet", "sheets", "workbook"],
            "copy_sheet",
        )
    });
}

#[test]
fn sweep_xlsx_delete_sheet() {
    run_sweep("delete_sheet", "xlsx", |f| {
        let sheet_ir = ir_sheet(&f.pkg);
        let names = xlsx_sheet_names(&sheet_ir);
        // Delete the LAST sheet (least likely to be referenced by formulas in
        // other sheets). Single-sheet workbooks refuse (OOX-E-045) — a gap.
        let (target, note) = match names.last() {
            Some(n) if names.len() >= 2 => (n.clone(), None),
            Some(n) => (
                n.clone(),
                Some("no-resolvable-target: workbook has a single sheet; deleting the only sheet is refused (OOX-E-045)".to_string()),
            ),
            None => (
                "ZZNET-NO-SUCH-SHEET".to_string(),
                Some("no-resolvable-target: spreadsheet IR exposes no sheet".to_string()),
            ),
        };
        let op = PatchOp::DeleteSheet {
            sheet_name: target.clone(),
        };
        sweep_apply(
            f,
            "xlsx",
            "delete_sheet",
            vec![op],
            None,
            Some(&target),
            note.as_deref(),
        )
        .map(|_| ())
    });
}

#[test]
fn sweep_xlsx_reorder_sheet() {
    run_sweep("reorder_sheet", "xlsx", |f| {
        let sheet_ir = ir_sheet(&f.pkg);
        let names = xlsx_sheet_names(&sheet_ir);
        // Move the LAST sheet to the front (a real move). Single-sheet
        // workbooks have no sheet order to reorder.
        let (target, note) = if names.len() >= 2 {
            (names.last().cloned().unwrap_or_default(), None)
        } else if let Some(only) = names.first() {
            (
                only.clone(),
                Some(
                    "no-resolvable-target: single-sheet workbook has no sheet order to reorder"
                        .to_string(),
                ),
            )
        } else {
            (
                "ZZNET-NO-SUCH-SHEET".to_string(),
                Some("no-resolvable-target: spreadsheet IR exposes no sheet".to_string()),
            )
        };
        let op = PatchOp::ReorderSheet {
            sheet_name: target.clone(),
            position: 0,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "reorder_sheet",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        if names.len() < 2 {
            return Ok(());
        }
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "reorder_sheet: workbook.xml missing from output".to_string())?;
        let order = sheet_name_order(&wb);
        if order.first().map(String::as_str) != Some(target.as_str()) {
            return Err(format!(
                "reorder_sheet: expected {target} first, got {order:?}"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_xlsx_set_workbook_protection() {
    // A6 (audit V6): flag-only write — a `password` operand now refuses
    // (OOX-E-087), so the sweep exercises the spec lockStructure path that
    // openpyxl loads (asserted via pyoracle `wb.security`).
    run_sweep("set_workbook_protection", "xlsx", |f| {
        let op = PatchOp::SetWorkbookProtection {
            password: None,
            protect_structure: Some(true),
            protect_windows: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_workbook_protection",
            vec![op],
            Some("lockStructure=\"1\""),
            None,
            None,
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "set_workbook_protection: workbook.xml missing".to_string())?;
        check_chain(
            &wb,
            "lockStructure=\"1\"",
            &["workbookProtection", "workbook"],
            "set_workbook_protection",
        )
    });
}

#[test]
fn sweep_xlsx_set_cell_comment() {
    run_sweep("set_cell_comment", "xlsx", |f| {
        let (sheet, snote) = sweep_xlsx_sheet(f);
        let (cell, cnote) = sweep_xlsx_cell(f, false);
        let note = snote.or(cnote);
        let op = PatchOp::SetCellComment {
            sheet_name: sheet,
            cell_ref: cell,
            text: XLSX_COMMENT_MARKER.into(),
            author: Some("ZZNETCAuthor".into()),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "set_cell_comment",
            vec![op],
            Some(XLSX_COMMENT_MARKER),
            None,
            note.as_deref(),
        )?;
        // The comment text lives in the sheet's comments part.
        let comments_uri = out
            .keys()
            .find(|u| u.contains("comments") && u.ends_with(".xml") && !u.contains("_rels/"))
            .cloned()
            .ok_or_else(|| "set_cell_comment: no comments part in output".to_string())?;
        let xml = part_text_of(&out, &comments_uri).unwrap_or_default();
        check_chain(
            &xml,
            XLSX_COMMENT_MARKER,
            &["t", "r", "text", "comment", "commentList", "comments"],
            "set_cell_comment",
        )
    });
}

#[test]
fn sweep_xlsx_write_formula() {
    run_sweep("write_formula", "xlsx", |f| {
        let (cell, note) = sweep_xlsx_cell(f, false);
        let op = PatchOp::WriteFormula {
            cell_ref: cell,
            formula: format!("{}+1", XLSX_FORMULA_MARKER),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "write_formula",
            vec![op],
            Some(XLSX_FORMULA_MARKER),
            None,
            note.as_deref(),
        )?;
        check_string_payload(&out, XLSX_FORMULA_MARKER, "write_formula")
    });
}

#[test]
fn sweep_xlsx_merge_cells() {
    run_sweep("merge_cells", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let op = PatchOp::MergeCells {
            sheet_name: sheet.clone(),
            range: XLSX_MERGE_RANGE.into(),
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "merge_cells",
            vec![op],
            Some(XLSX_MERGE_RANGE),
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("merge_cells: {uri} missing from output"))?;
        check_chain(
            &xml,
            XLSX_MERGE_RANGE,
            &["mergeCell", "mergeCells", "worksheet"],
            "merge_cells",
        )
    });
}

#[test]
fn sweep_xlsx_unmerge_cells() {
    run_sweep("unmerge_cells", "xlsx", |f| {
        let sheet_ir = ir_sheet(&f.pkg);
        let (range, note) = match w4_first_merge(&sheet_ir) {
            Some(r) => (r, None),
            None => (
                "ZZ900:ZZ901".to_string(),
                Some(
                    "no-resolvable-target: worksheet declares no mergeCell to unmerge".to_string(),
                ),
            ),
        };
        let (sheet, snote) = sweep_xlsx_sheet(f);
        let note = note.or(snote);
        let op = PatchOp::UnmergeCells {
            sheet_name: sheet,
            range: range.clone(),
        };
        // removal op: the mergeCell entry must be present before, gone after
        // (the full opening-tag prefix is specific to the mergeCell element).
        let gone = format!("<mergeCell ref=\"{}\"", range);
        sweep_apply(
            f,
            "xlsx",
            "unmerge_cells",
            vec![op],
            None,
            Some(&gone),
            note.as_deref(),
        )
        .map(|_| ())
    });
}

#[test]
fn sweep_xlsx_insert_rows() {
    run_sweep("insert_rows", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let before = part_text_of(&f.parts, &uri)
            .map(|x| count_rows(&x))
            .unwrap_or(0);
        let op = PatchOp::InsertRows {
            sheet_name: sheet,
            at: 1,
            count: 1,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "insert_rows",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let after_xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("insert_rows: {uri} missing from output"))?;
        let after = count_rows(&after_xml);
        if after != before + 1 {
            return Err(format!(
                "insert_rows: row count {before} -> {after}, expected +1"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_xlsx_delete_rows() {
    run_sweep("delete_rows", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let before = part_text_of(&f.parts, &uri)
            .map(|x| count_rows(&x))
            .unwrap_or(0);
        let op = PatchOp::DeleteRows {
            sheet_name: sheet,
            at: 1,
            count: 1,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "delete_rows",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let after_xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("delete_rows: {uri} missing from output"))?;
        let after = count_rows(&after_xml);
        if after != before.saturating_sub(1) {
            return Err(format!(
                "delete_rows: row count {before} -> {after}, expected -1"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_xlsx_insert_cols() {
    run_sweep("insert_cols", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        let (cell, cnote) = sweep_xlsx_cell(f, false);
        let note = note.or(cnote);
        let op = PatchOp::InsertCols {
            sheet_name: sheet.clone(),
            at: 1,
            count: 1,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "insert_cols",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        // The first cell shifted one column right.
        let (row, col) =
            parse_a1_ref(&cell).ok_or_else(|| format!("insert_cols: bad ref {cell}"))?;
        let shifted = cell_ref_a1(row, col + 1);
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("insert_cols: {uri} missing from output"))?;
        if !xml.contains(&format!("r=\"{shifted}\"")) {
            return Err(format!(
                "insert_cols: shifted cell {shifted} not found (orig {cell})"
            ));
        }
        Ok(())
    });
}

/// Count `<c>` elements in a worksheet part — all of them, or only those
/// whose reference lives in column A.
fn count_cells(xml: &str, column_a_only: bool) -> usize {
    let mut n = 0usize;
    let mut from = 0usize;
    while let Some(at) = xml[from..].find("<c ") {
        let start = from + at;
        let rest = &xml[start..];
        if let Some(ra) = rest.find("r=\"") {
            let vs = &rest[ra + 3..];
            if let Some(q) = vs.find('"') {
                let r = &vs[..q];
                let letters: String = r.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
                if !column_a_only || letters == "A" {
                    n += 1;
                }
            }
        }
        from = start + 1;
    }
    n
}

#[test]
fn sweep_xlsx_delete_cols() {
    run_sweep("delete_cols", "xlsx", |f| {
        let (sheet, note) = sweep_xlsx_sheet(f);
        // Cells that lived in column A are deleted; cells right of A shift
        // left into their place. Invariant: output cell count == input cell
        // count - input column-A cell count (a single-column sheet ends up
        // empty, which the invariant covers).
        let op = PatchOp::DeleteCols {
            sheet_name: sheet.clone(),
            at: 1,
            count: 1,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "delete_cols",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let uri = xlsx_sheet_uri(&f.data, &sheet);
        let in_xml = part_text_of(&f.parts, &uri)
            .ok_or_else(|| format!("delete_cols: {uri} missing from input"))?;
        let out_xml = part_text_of(&out, &uri)
            .ok_or_else(|| format!("delete_cols: {uri} missing from output"))?;
        let in_total = count_cells(&in_xml, false);
        let in_col_a = count_cells(&in_xml, true);
        let out_total = count_cells(&out_xml, false);
        if out_total != in_total - in_col_a {
            return Err(format!(
                "delete_cols: cell count {in_total} - colA {in_col_a} != output {out_total}"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_xlsx_sort_range() {
    run_sweep("sort_range", "xlsx", |f| {
        let sheet_ir = ir_sheet(&f.pkg);
        let (range, note) = match w4_data_box(&sheet_ir) {
            Some(b)
                if sheet_ir
                    .as_ref()
                    .and_then(|s| s.sheets.first())
                    .map(|sh| sh.rows.len())
                    .unwrap_or(0)
                    >= 2 =>
            {
                (b, None)
            }
            Some(_) => (
                "A1:A1".to_string(),
                Some("no-resolvable-target: sheet has a single row — nothing to sort".to_string()),
            ),
            None => (
                "ZZ900:ZZ901".to_string(),
                Some("no-resolvable-target: sheet has no cells — nothing to sort".to_string()),
            ),
        };
        let (sheet, snote) = sweep_xlsx_sheet(f);
        let note = note.or(snote);
        let op = PatchOp::SortRange {
            sheet_name: sheet,
            range,
            sort_col: Some(1),
            descending: None,
        };
        let out = sweep_apply(
            f,
            "xlsx",
            "sort_range",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        // Structural: the output's column-A values are non-decreasing under
        // the writer's comparison (numeric when all parse, else case-sensitive
        // string), with empties last.
        let rebuilt = build_zip(&out);
        let out_pkg = adapters_ooxml::opc::parse_opc(&rebuilt)
            .map_err(|_| "sort_range: output is not valid OPC".to_string())?;
        let out_sheet = ir_sheet(&out_pkg);
        let Some(sh) = out_sheet.as_ref().and_then(|s| s.sheets.first()) else {
            return Err("sort_range: output IR exposes no sheet".to_string());
        };
        // Column-A keys in row order (a cell with col == 0 is the key cell).
        let mut keys: Vec<(usize, Option<String>)> = sh
            .rows
            .iter()
            .flat_map(|r| r.cells.iter())
            .filter(|c| c.col == 0)
            .map(|c| (c.row, c.value.clone().filter(|v| !v.is_empty())))
            .collect();
        keys.sort_by_key(|(row, _)| *row);
        let nonempty: Vec<&str> = keys.iter().filter_map(|(_, v)| v.as_deref()).collect();
        let all_numeric = !nonempty.is_empty() && nonempty.iter().all(|v| v.parse::<f64>().is_ok());
        for w in nonempty.windows(2) {
            let ok = if all_numeric {
                let a: f64 = w[0].parse().unwrap_or(f64::NAN);
                let b: f64 = w[1].parse().unwrap_or(f64::NAN);
                a <= b
            } else {
                w[0] <= w[1]
            };
            if !ok {
                return Err(format!(
                    "sort_range: column-A keys not ascending: {:?} then {:?}",
                    w[0], w[1]
                ));
            }
        }
        Ok(())
    });
}

// ===========================================================================
// PPTX op × corpus sweeps (all corpus .pptx files)
// ===========================================================================

#[test]
fn sweep_pptx_set_slide_text() {
    run_sweep("set_slide_text", "pptx", |f| {
        let (slide, shape, note) = match pptx_text_shape(&f.pkg) {
            Some((s, sh)) => (s, sh, None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no shape carrying text".to_string()),
            ),
        };
        let op = PatchOp::SetSlideText {
            slide_id: slide,
            shape_id: shape,
            text: PPTX_TEXT_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "pptx",
            "set_slide_text",
            vec![op],
            Some(PPTX_TEXT_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any_prefix_tail(
            &out,
            "ppt/slides/slide",
            PPTX_TEXT_MARKER,
            &["t", "r", "p", "txBody"],
            &["sp", "tc", "graphicFrame"],
            "set_slide_text",
        )
    });
}

#[test]
fn sweep_pptx_set_shape_props() {
    run_sweep("set_shape_props", "pptx", |f| {
        let (slide, shape, note) = match pptx_any_shape(&f.pkg) {
            Some(pair) => (pair.0, pair.1, None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no shape".to_string()),
            ),
        };
        let op = PatchOp::SetShapeProps {
            slide_id: slide,
            shape_id: shape,
            x_pt: Some(100.0),
            y_pt: Some(50.0),
            width_pt: Some(200.0),
            height_pt: Some(100.0),
            rotation: Some(45.0),
            fill_color: Some("#123456".into()),
            line_color: Some("#0F1E2D".into()),
            line_width_pt: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "set_shape_props",
            vec![op],
            Some(PPTX_FILL_TOKEN),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any_prefix_tail(
            &out,
            "ppt/slides/slide",
            PPTX_FILL_TOKEN,
            &["srgbClr", "solidFill", "spPr"],
            &["sp", "pic", "graphicFrame"],
            "set_shape_props",
        )
    });
}

#[test]
fn sweep_pptx_insert_picture() {
    run_sweep("insert_picture", "pptx", |f| {
        let (slide, note) = target_or_fallback(
            pptx_slide_id(&f.pkg),
            UNRESOLVABLE_ID.to_string(),
            "no-resolvable-target: deck has no slide",
        );
        let op = PatchOp::InsertPicture {
            slide_id: slide,
            data: tiny_png(),
            mime_type: "image/png".into(),
            alt_text: Some(PPTX_PIC_MARKER.into()),
            x_pt: Some(100.0),
            y_pt: Some(50.0),
            width_pt: Some(200.0),
            height_pt: Some(100.0),
        };
        let out = sweep_apply(
            f,
            "pptx",
            "insert_picture",
            vec![op],
            Some(PPTX_PIC_MARKER),
            None,
            note.as_deref(),
        )?;
        // a media part must be new, and the slide must draw it
        let added = per_part_changes_maps(&f.parts, &out);
        if !added.iter().any(|u| u.starts_with("ppt/media/")) {
            return Err(format!("insert_picture: no new media part in {added:?}"));
        }
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_PIC_MARKER,
            &["cNvPr", "nvPicPr", "pic", "spTree"],
            "insert_picture",
        )
    });
}

#[test]
fn sweep_pptx_set_slide_notes() {
    run_sweep("set_slide_notes", "pptx", |f| {
        let (slide, note) = target_or_fallback(
            pptx_slide_id(&f.pkg),
            UNRESOLVABLE_ID.to_string(),
            "no-resolvable-target: deck has no slide",
        );
        let op = PatchOp::SetSlideNotes {
            slide_id: slide,
            notes: PPTX_NOTES_MARKER.into(),
        };
        let out = sweep_apply(
            f,
            "pptx",
            "set_slide_notes",
            vec![op],
            Some(PPTX_NOTES_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "notesSlide",
            PPTX_NOTES_MARKER,
            &["t", "r", "p", "txBody", "sp", "spTree"],
            "set_slide_notes",
        )
    });
}

#[test]
fn sweep_pptx_set_table_cell_text() {
    run_sweep("set_table_cell_text", "pptx", |f| {
        let found = pptx_table_cell(&f.pkg);
        let note = if found.is_none() {
            Some("no-resolvable-target: deck has no table shape".to_string())
        } else {
            None
        };
        let slide = found
            .as_ref()
            .map(|(s, _, _)| s.clone())
            .unwrap_or_else(|| UNRESOLVABLE_ID.to_string());
        let (want_row, want_col) = found.map(|(_, r, c)| (r, c)).unwrap_or((1, 1));
        let attempt = |row: usize, col: usize| {
            let op = PatchOp::SetTableCellText {
                slide_id: slide.clone(),
                table_row: row,
                table_col: col,
                text: PPTX_CELL_MARKER.into(),
                bold: Some(true),
                italic: Some(false),
            };
            sweep_apply(
                f,
                "pptx",
                "set_table_cell_text",
                vec![op],
                Some(PPTX_CELL_MARKER),
                None,
                note.as_deref(),
            )
        };
        let out = match attempt(want_row, want_col) {
            Ok(out) => out,
            // a table narrower/taller than (1, 1) cannot take that cell
            Err(first) => {
                attempt(0, 0).map_err(|second| format!("{first}; retry(0,0): {second}"))?
            }
        };
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_CELL_MARKER,
            &["t", "r", "p", "txBody", "tc", "tr", "tbl"],
            "set_table_cell_text",
        )
    });
}

// ---------------------------------------------------------------------------
// W5 pptx structural ops — slide lifecycle, shapes, tables, rich text, crops
// ---------------------------------------------------------------------------

#[test]
fn sweep_pptx_add_slide() {
    run_sweep("pptx_add_slide", "pptx", |f| {
        // layout_ref "0" = the first layout part in package order; every
        // corpus deck ships slide layouts.
        let has_layout = f
            .parts
            .keys()
            .any(|u| u.starts_with("ppt/slideLayouts/slideLayout"));
        let (layout_ref, note) = if has_layout {
            ("0".to_string(), None)
        } else {
            (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no slide layout".to_string()),
            )
        };
        let op = PatchOp::PptxAddSlide {
            layout_ref,
            position: None,
        };
        let before = pptx_sld_id_count(&f.parts);
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_slide",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let after = pptx_sld_id_count(&out);
        if after != before + 1 {
            return Err(format!(
                "pptx_add_slide: sldId count {before} -> {after}, expected +1"
            ));
        }
        let added = per_part_changes_maps(&f.parts, &out);
        if !added
            .iter()
            .any(|u| u.starts_with("ppt/slides/slide") && !u.contains("_rels/"))
        {
            return Err(format!("pptx_add_slide: no new slide part in {added:?}"));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_delete_slide() {
    run_sweep("pptx_delete_slide", "pptx", |f| {
        let order = pptx_sld_order(&f.parts);
        // Delete the LAST slide (cascade: notesSlide part, orphan media, the
        // presentation rel and the content-type override). Single-slide decks
        // refuse (OOX-E-058) — the attempt is still made and honestly rejected.
        let (slide, removed, note) = match order.last() {
            Some(last) if order.len() >= 2 => (
                (order.len() - 1).to_string(),
                Some(format!("slides/{}", last.rsplit('/').next().unwrap_or(last))),
                None,
            ),
            Some(_) => (
                "0".to_string(),
                None,
                Some(
                    "no-resolvable-target: deck has a single slide; deleting the only slide is refused (OOX-E-058)"
                        .to_string(),
                ),
            ),
            None => (
                UNRESOLVABLE_ID.to_string(),
                None,
                Some("no-resolvable-target: presentation declares no slide".to_string()),
            ),
        };
        let op = PatchOp::PptxDeleteSlide { slide_id: slide };
        let before = pptx_sld_id_count(&f.parts);
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_delete_slide",
            vec![op],
            None,
            removed.as_deref(),
            note.as_deref(),
        )?;
        let after = pptx_sld_id_count(&out);
        if after != before - 1 {
            return Err(format!(
                "pptx_delete_slide: sldId count {before} -> {after}, expected -1"
            ));
        }
        let out_order = pptx_sld_order(&out);
        if out_order != order[..order.len() - 1] {
            return Err(format!(
                "pptx_delete_slide: expected remaining order {:#?}, got {:#?}",
                &order[..order.len() - 1],
                out_order
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_duplicate_slide() {
    run_sweep("pptx_duplicate_slide", "pptx", |f| {
        let order = pptx_sld_order(&f.parts);
        // Duplicate the FIRST slide (every corpus deck has at least one).
        let (slide, note) = if order.is_empty() {
            (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: presentation declares no slide".to_string()),
            )
        } else {
            ("0".to_string(), None)
        };
        let op = PatchOp::PptxDuplicateSlide { slide_id: slide };
        let before = pptx_sld_id_count(&f.parts);
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_duplicate_slide",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let after = pptx_sld_id_count(&out);
        if after != before + 1 {
            return Err(format!(
                "pptx_duplicate_slide: sldId count {before} -> {after}, expected +1"
            ));
        }
        let added = per_part_changes_maps(&f.parts, &out);
        let new_slide = added
            .iter()
            .find(|u| u.starts_with("ppt/slides/slide") && !u.contains("_rels/"))
            .cloned()
            .ok_or_else(|| format!("pptx_duplicate_slide: no new slide part in {added:?}"))?;
        // The copy carries the source slide's bytes verbatim (media/layout
        // parts are shared, never copied).
        if out.get(&new_slide) != f.parts.get(&order[0]) {
            return Err(
                "pptx_duplicate_slide: new slide part bytes differ from the source slide"
                    .to_string(),
            );
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_move_slide() {
    run_sweep("pptx_move_slide", "pptx", |f| {
        let order = pptx_sld_order(&f.parts);
        // Move the LAST slide to position 0 (a real move). Single-slide decks
        // have no slide order to move — the no-op attempt is made anyway.
        let (slide, note) = if order.len() >= 2 {
            ((order.len() - 1).to_string(), None)
        } else if order.len() == 1 {
            (
                "0".to_string(),
                Some(
                    "no-resolvable-target: single-slide deck has no slide order to move (position 0 is already the only slot)"
                        .to_string(),
                ),
            )
        } else {
            (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: presentation declares no slide".to_string()),
            )
        };
        let op = PatchOp::PptxMoveSlide {
            slide_id: slide,
            position: 0,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_move_slide",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        if order.len() < 2 {
            return Ok(());
        }
        let out_order = pptx_sld_order(&out);
        let mut want = vec![order[order.len() - 1].clone()];
        want.extend_from_slice(&order[..order.len() - 1]);
        if out_order != want {
            return Err(format!(
                "pptx_move_slide: expected order {want:#?}, got {out_order:#?}"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_add_shape() {
    run_sweep("pptx_add_shape", "pptx", |f| {
        let (slide, note) = target_or_fallback(
            pptx_slide_id(&f.pkg),
            UNRESOLVABLE_ID.to_string(),
            "no-resolvable-target: deck has no slide",
        );
        let op = PatchOp::PptxAddShape {
            slide_id: slide,
            kind: "textbox".into(),
            preset: None,
            text: Some(PPTX_SHAPE_MARKER.into()),
            runs: None,
            name: None,
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
            fill_color: None,
            line_color: None,
            line_width_pt: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_shape",
            vec![op],
            Some(PPTX_SHAPE_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any_prefix_tail(
            &out,
            "ppt/slides/slide",
            PPTX_SHAPE_MARKER,
            &["t", "r", "p", "txBody"],
            &["sp"],
            "pptx_add_shape",
        )
    });
}

#[test]
fn sweep_pptx_delete_shape() {
    run_sweep("pptx_delete_shape", "pptx", |f| {
        let order = pptx_sld_order(&f.parts);
        let found = pptx_text_shape_ord(&f.pkg);
        let (slide, shape) = match &found {
            Some((s, sh, _)) => (s.clone(), sh.clone()),
            None => (UNRESOLVABLE_ID.to_string(), UNRESOLVABLE_ID.to_string()),
        };
        let note = found
            .is_none()
            .then(|| "no-resolvable-target: deck has no shape carrying text".to_string());
        // Removal payload: the target slide's first package-unique <a:t> (it
        // always lies inside the deleted shape — the first text shape owns the
        // first run text in document order). When every candidate collides
        // (300-slide decks, timestamp-like cell texts) the structural
        // shape-count check below carries the proof alone.
        let removed = found.as_ref().and_then(|(_, _, ord)| {
            order
                .get(*ord)
                .and_then(|part| pptx_unique_a_t(&f.parts, part))
        });
        let cnv_before: usize = order
            .iter()
            .filter_map(|u| part_text_of(&f.parts, u))
            .map(|t| count_elem(&t, "p:cNvPr"))
            .sum();
        let op = PatchOp::PptxDeleteShape {
            slide_id: slide,
            shape_id: shape,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_delete_shape",
            vec![op],
            None,
            removed.as_deref(),
            note.as_deref(),
        )?;
        let out_order = pptx_sld_order(&out);
        let cnv_after: usize = out_order
            .iter()
            .filter_map(|u| part_text_of(&out, u))
            .map(|t| count_elem(&t, "p:cNvPr"))
            .sum();
        if cnv_after != cnv_before - 1 {
            return Err(format!(
                "pptx_delete_shape: <p:cNvPr> count {cnv_before} -> {cnv_after}, expected -1"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_add_table() {
    run_sweep("pptx_add_table", "pptx", |f| {
        let (slide, note) = target_or_fallback(
            pptx_slide_id(&f.pkg),
            UNRESOLVABLE_ID.to_string(),
            "no-resolvable-target: deck has no slide",
        );
        let op = PatchOp::PptxAddTable {
            slide_id: slide,
            rows: 2,
            cols: 3,
            data: Some(vec![
                vec![PPTX_ADDTABLE_MARKER.into(), "b".into(), "c".into()],
                vec!["d".into(), "e".into(), "f".into()],
            ]),
            x_pt: None,
            y_pt: None,
            width_pt: None,
            height_pt: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_table",
            vec![op],
            Some(PPTX_ADDTABLE_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_ADDTABLE_MARKER,
            &["t", "r", "p", "txBody", "tc", "tr", "tbl"],
            "pptx_add_table",
        )
    });
}

#[test]
fn sweep_pptx_delete_table() {
    run_sweep("pptx_delete_table", "pptx", |f| {
        let found = pptx_table_slide(&f.parts);
        let (slide, note) = match &found {
            Some((ord, _)) => (ord.to_string(), None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no table shape".to_string()),
            ),
        };
        // Removal payload: a package-unique cell text of the deleted table.
        let removed = found
            .as_ref()
            .and_then(|(_, uri)| pptx_tbl_unique_a_t(&f.parts, uri));
        let tbl_before: usize = pptx_sld_order(&f.parts)
            .iter()
            .filter_map(|u| part_text_of(&f.parts, u))
            .map(|t| count_elem(&t, "a:tbl"))
            .sum();
        let op = PatchOp::PptxDeleteTable {
            slide_id: slide,
            shape_id: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_delete_table",
            vec![op],
            None,
            removed.as_deref(),
            note.as_deref(),
        )?;
        let tbl_after: usize = pptx_sld_order(&out)
            .iter()
            .filter_map(|u| part_text_of(&out, u))
            .map(|t| count_elem(&t, "a:tbl"))
            .sum();
        if tbl_after != tbl_before - 1 {
            return Err(format!(
                "pptx_delete_table: <a:tbl> count {tbl_before} -> {tbl_after}, expected -1"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_add_table_row() {
    run_sweep("pptx_add_table_row", "pptx", |f| {
        let found = pptx_table_slide(&f.parts);
        let (slide, note) = match &found {
            Some((ord, _)) => (ord.to_string(), None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no table shape".to_string()),
            ),
        };
        let part = found.as_ref().map(|(_, u)| u.clone()).unwrap_or_default();
        let tr_before = part_text_of(&f.parts, &part)
            .map(|t| count_elem(&t, "a:tr"))
            .unwrap_or(0);
        let op = PatchOp::PptxAddTableRow {
            slide_id: slide,
            shape_id: None,
            position: None,
            data: Some(vec![PPTX_TBLROW_MARKER.into()]),
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_table_row",
            vec![op],
            Some(PPTX_TBLROW_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_TBLROW_MARKER,
            &["t", "r", "p", "txBody", "tc", "tr", "tbl"],
            "pptx_add_table_row",
        )?;
        let tr_after = part_text_of(&out, &part)
            .map(|t| count_elem(&t, "a:tr"))
            .unwrap_or(0);
        if tr_after != tr_before + 1 {
            return Err(format!(
                "pptx_add_table_row: <a:tr> count {tr_before} -> {tr_after}, expected +1"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_add_table_col() {
    run_sweep("pptx_add_table_col", "pptx", |f| {
        let found = pptx_table_slide(&f.parts);
        let (slide, note) = match &found {
            Some((ord, _)) => (ord.to_string(), None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no table shape".to_string()),
            ),
        };
        let part = found.as_ref().map(|(_, u)| u.clone()).unwrap_or_default();
        let counts = |map: &BTreeMap<String, Vec<u8>>| {
            part_text_of(map, &part).map(|t| {
                (
                    count_elem(&t, "a:gridCol"),
                    count_elem(&t, "a:tc"),
                    count_elem(&t, "a:tr"),
                )
            })
        };
        let (gc_before, tc_before, tr_before) = counts(&f.parts).unwrap_or((0, 0, 0));
        let op = PatchOp::PptxAddTableCol {
            slide_id: slide,
            shape_id: None,
            position: None,
            width_pt: Some(50.0),
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_table_col",
            vec![op],
            None,
            None,
            note.as_deref(),
        )?;
        let (gc_after, tc_after, tr_after) = counts(&out).unwrap_or((0, 0, 0));
        if gc_after != gc_before + 1 {
            return Err(format!(
                "pptx_add_table_col: <a:gridCol> count {gc_before} -> {gc_after}, expected +1"
            ));
        }
        if tr_after != tr_before {
            return Err(format!(
                "pptx_add_table_col: row count changed {tr_before} -> {tr_after}"
            ));
        }
        // One <a:tc> appended per row.
        if tc_after != tc_before + tr_after {
            return Err(format!(
                "pptx_add_table_col: <a:tc> count {tc_before} -> {tc_after}, expected +{tr_after}"
            ));
        }
        Ok(())
    });
}

#[test]
fn sweep_pptx_set_table_cell_props() {
    run_sweep("pptx_set_table_cell_props", "pptx", |f| {
        let found = pptx_table_slide(&f.parts);
        let (slide, note) = match &found {
            Some((ord, _)) => (ord.to_string(), None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no table shape".to_string()),
            ),
        };
        let op = PatchOp::PptxSetTableCellProps {
            slide_id: slide,
            shape_id: None,
            row: 0,
            col: 0,
            fill_color: Some("123456".into()),
            bold: None,
            italic: None,
            font_size_pt: None,
            color: None,
            valign: Some("center".into()),
            margin_top_pt: None,
            margin_bottom_pt: None,
            margin_left_pt: None,
            margin_right_pt: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_set_table_cell_props",
            vec![op],
            Some(PPTX_FILL_TOKEN),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_FILL_TOKEN,
            &["srgbClr", "solidFill", "tcPr", "tc", "tr", "tbl"],
            "pptx_set_table_cell_props",
        )
    });
}

#[test]
fn sweep_pptx_add_run_text() {
    run_sweep("pptx_add_run_text", "pptx", |f| {
        let (slide, shape, note) = match pptx_text_shape(&f.pkg) {
            Some((s, sh)) => (s, sh, None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no shape carrying text".to_string()),
            ),
        };
        let op = PatchOp::PptxAddRunText {
            slide_id: slide,
            shape_id: shape,
            runs: vec![gp_core::patch::RichRun {
                text: PPTX_RUN_MARKER.into(),
                bold: true,
                italic: false,
                underline: None,
                font_name: Some("Inter".into()),
                font_size_pt: Some(18.0),
                color: Some("E2483A".into()),
            }],
            replace: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_add_run_text",
            vec![op],
            Some(PPTX_RUN_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any_prefix_tail(
            &out,
            "ppt/slides/slide",
            PPTX_RUN_MARKER,
            &["t", "r", "p", "txBody"],
            &["sp", "tc", "graphicFrame"],
            "pptx_add_run_text",
        )
    });
}

#[test]
fn sweep_pptx_set_picture_crop() {
    run_sweep("pptx_set_picture_crop", "pptx", |f| {
        let found = pptx_first_pic(&f.parts);
        let (slide, shape, note) = match found {
            Some((ord, pic_id)) => (ord.to_string(), pic_id, None),
            None => (
                UNRESOLVABLE_ID.to_string(),
                UNRESOLVABLE_ID.to_string(),
                Some("no-resolvable-target: deck has no picture".to_string()),
            ),
        };
        let op = PatchOp::PptxSetPictureCrop {
            slide_id: slide,
            shape_id: shape,
            crop_left: Some(PPTX_CROP_LEFT),
            crop_right: None,
            crop_top: None,
            crop_bottom: None,
        };
        let out = sweep_apply(
            f,
            "pptx",
            "pptx_set_picture_crop",
            vec![op],
            Some(PPTX_CROP_MARKER),
            None,
            note.as_deref(),
        )?;
        check_chain_in_any(
            &out,
            "ppt/slides/slide",
            PPTX_CROP_MARKER,
            &["srcRect", "blipFill", "pic"],
            "pptx_set_picture_crop",
        )
    });
}

// ---------------------------------------------------------------------------
// W8: xml_patch escape-hatch sweep — the executor pre-pass over the whole
// corpus.  Target: the main part's first stable element (docx body /
// workbook root / presentation root); attribute value = the ZZNET marker,
// so "absent before, present after" is a real assertion.
// ---------------------------------------------------------------------------

fn xml_patch_set_attr_op(part: &str, xpath: &str, attr: &str) -> gp_core::patch::PatchOp {
    let mut attrs = BTreeMap::new();
    attrs.insert(attr.to_string(), XML_PATCH_MARKER.to_string());
    gp_core::patch::PatchOp::XmlPatch {
        part: part.to_string(),
        xpath: xpath.to_string(),
        action: gp_core::patch::XmlPatchAction::SetAttr,
        xml: None,
        attrs: Some(attrs),
    }
}

#[test]
fn sweep_docx_xml_patch() {
    run_sweep("xml_patch", "docx", |f| {
        let out = sweep_apply_executor(
            f,
            gp_core::executor::FormatType::Docx,
            "xml_patch",
            vec![xml_patch_set_attr_op(
                "word/document.xml",
                "//w:body",
                "w:guard",
            )],
            Some(XML_PATCH_MARKER),
        )?;
        let doc = part_text_of(&out, "word/document.xml")
            .ok_or_else(|| "word/document.xml missing from output".to_string())?;
        assert!(
            doc.contains(XML_PATCH_MARKER),
            "marker not byte-visible in the output body"
        );
        Ok(())
    });
}

#[test]
fn sweep_xlsx_xml_patch() {
    run_sweep("xml_patch", "xlsx", |f| {
        let out = sweep_apply_executor(
            f,
            gp_core::executor::FormatType::Xlsx,
            "xml_patch",
            vec![xml_patch_set_attr_op("xl/workbook.xml", "/*", "zznetGuard")],
            Some(XML_PATCH_MARKER),
        )?;
        let wb = part_text_of(&out, "xl/workbook.xml")
            .ok_or_else(|| "xl/workbook.xml missing from output".to_string())?;
        assert!(
            wb.contains(XML_PATCH_MARKER),
            "marker not byte-visible in the output workbook"
        );
        Ok(())
    });
}

#[test]
fn sweep_pptx_xml_patch() {
    run_sweep("xml_patch", "pptx", |f| {
        let out = sweep_apply_executor(
            f,
            gp_core::executor::FormatType::Pptx,
            "xml_patch",
            vec![xml_patch_set_attr_op(
                "ppt/presentation.xml",
                "/*",
                "zznetGuard",
            )],
            Some(XML_PATCH_MARKER),
        )?;
        let pres = part_text_of(&out, "ppt/presentation.xml")
            .ok_or_else(|| "ppt/presentation.xml missing from output".to_string())?;
        assert!(
            pres.contains(XML_PATCH_MARKER),
            "marker not byte-visible in the output presentation"
        );
        Ok(())
    });
}

/// Registry hygiene: every declared gap must name a real sweep op, a corpus
/// file, and a machine-readable reason; no duplicate `(op, file)` rows.
#[test]
fn gap_registry_is_consistent() {
    let known_ops: Vec<&str> = vec![
        "set_style",
        "assign_style",
        "add_hyperlink",
        "replace_text",
        "set_run_props",
        "insert",
        "track_insert",
        "track_delete",
        "delete",
        "set_cell_style",
        "set_freeze_pane",
        "set_auto_filter",
        "set_rowcol_dim",
        "set_conditional_format",
        "set_sheet_protection",
        "set_page_setup",
        "set_cell_hyperlink",
        "set_defined_name",
        "set_data_validation",
        "add_table",
        "remove_table",
        "set_cell_value",
        "set_cell_rich",
        "set_slide_text",
        "set_shape_props",
        "insert_picture",
        "set_slide_notes",
        "set_table_cell_text",
        // W4 xlsx structural ops
        "add_sheet",
        "rename_sheet",
        "copy_sheet",
        "delete_sheet",
        "reorder_sheet",
        "set_workbook_protection",
        "set_cell_comment",
        "write_formula",
        "merge_cells",
        "unmerge_cells",
        "insert_rows",
        "delete_rows",
        "insert_cols",
        "delete_cols",
        "sort_range",
        // W5 pptx structural ops
        "pptx_add_slide",
        "pptx_delete_slide",
        "pptx_duplicate_slide",
        "pptx_move_slide",
        "pptx_add_shape",
        "pptx_delete_shape",
        "pptx_add_table",
        "pptx_delete_table",
        "pptx_add_table_row",
        "pptx_add_table_col",
        "pptx_set_table_cell_props",
        "pptx_add_run_text",
        "pptx_set_picture_crop",
        // W8 xml_patch escape hatch (executor-routed sweep; gaps would be
        // declared here if a corpus file ever refuses the route).
        "xml_patch",
    ];
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let corpus: Vec<String> = ["docx", "xlsx", "pptx"]
        .iter()
        .flat_map(|ext| corpus_files(ext))
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for op in gap_registry::ops() {
        assert!(
            known_ops.contains(&op),
            "gap registry names unknown op {op:?}; add it to gap_registry_is_consistent's op list"
        );
        for (file, reason) in gap_registry::gaps_for(op) {
            assert!(
                corpus.iter().any(|f| f == file),
                "gap registry entry ({op}, {file}) names a file that is not in corpus/blobs"
            );
            assert!(
                reason.starts_with("no-resolvable-target:")
                    || reason.starts_with("input-already-has-marker:")
                    || reason.starts_with("writer-defect:"),
                "gap registry entry ({op}, {file}) has a non-machine-readable reason {reason:?}"
            );
            assert!(
                seen.insert((op, file)),
                "duplicate gap registry row ({op}, {file})"
            );
        }
    }
    println!(
        "[gap registry] ops={} entries={}",
        gap_registry::ops().len(),
        seen.len()
    );
}

// ---------------------------------------------------------------------------
// Op coverage — every new (W3–W8) OOXML write op has at least one acceptance source
// ---------------------------------------------------------------------------

/// W9 enforcement net: every NEW (W3–W8) OOXML write op dispatched by the
/// patch executors must be covered by at least one of:
/// (a) a corpus sweep in THIS file (the op runs over the whole corpus),
/// (b) a synthetic probe in `tests/capability_guard.rs` (source-checked for
///     the real `PatchOp::` construction), or
/// (c) a test in `harness/pyoracle/test_write_parity.py` (source-checked for
///     the snake_case op name used in the ops JSON).
///
/// The W3 docx ops are deliberately OUTSIDE the corpus sweeps (see the
/// `gap_registry` module header); their corpus-independent evidence lives in
/// the guard and the pyoracle, and this test is what enforces that.
///
/// MAINTENANCE: a NEW write op must be added to `OP_ROUTES` below, or the
/// forward check will never see it; the variant-existence check pins both
/// lists to the `PatchOp` enum in `gp-core/src/patch.rs`.
// (wire name, Rust variant, format note)
// D1: moved from inside `ooxml_op_coverage` to module scope so the
// `ooxml_load_assertion_coverage` net enforces against the SAME list — one
// source of truth, no duplication drift.
const OP_ROUTES: &[(&str, &str, &str)] = &[
    // W3 docx structural ops — enforced via guard/pyoracle, NOT sweeps.
    ("docx_add_paragraph", "DocxAddParagraph", "docx"),
    ("docx_add_table", "DocxAddTable", "docx"),
    ("docx_set_table_cell", "DocxSetTableCell", "docx"),
    ("docx_merge_cells", "DocxMergeCells", "docx"),
    ("docx_split_cell", "DocxSplitCell", "docx"),
    ("docx_add_row", "DocxAddRow", "docx"),
    ("docx_add_col", "DocxAddCol", "docx"),
    ("docx_set_section_props", "DocxSetSectionProps", "docx"),
    ("docx_insert_break", "DocxInsertBreak", "docx"),
    ("docx_set_header_footer", "DocxSetHeaderFooter", "docx"),
    ("docx_add_note", "DocxAddNote", "docx"),
    ("docx_reply_comment", "DocxReplyComment", "docx"),
    ("docx_resolve_comment", "DocxResolveComment", "docx"),
    ("docx_add_comment", "DocxAddComment", "docx"),
    ("docx_set_list_props", "DocxSetListProps", "docx"),
    ("docx_set_style_ext", "DocxSetStyleExt", "docx"),
    ("docx_set_cell_props", "DocxSetCellProps", "docx"),
    // Wave C1 (audit C10 / ranked finding 5): paragraph-level direct
    // formatting.  Acceptance sources: capability-guard probe in
    // tests/capability_guard.rs (docx_write_paragraphs) + pyoracle
    // read-back in harness/pyoracle/test_write_parity.py.
    ("docx_set_para_props", "DocxSetParaProps", "docx"),
    // B5 (workplan 2026-12-30, 2026-12-31): table-level props — the
    // python-docx Table.alignment/autofit/table_direction surface.
    // Acceptance sources: capability-guard probe (docx_write_tables) +
    // pyoracle read-back in harness/pyoracle/test_wave_b_final.py.
    ("docx_set_table_props", "DocxSetTableProps", "docx"),
    // B6 (workplan 2026-12-30, 2026-12-31): nested tables — the python-docx
    // `_Cell.add_table` surface.  Acceptance sources: capability-guard
    // probe (docx_write_tables) + pyoracle read-back in
    // harness/pyoracle/test_wave_b_final.py.
    ("docx_add_nested_table", "DocxAddNestedTable", "docx"),
    // Wave C4 (audit C7/P19/C12/C18): section append, style delete, and
    // the vertical/rectangular merge extension.  Acceptance sources:
    // capability-guard probes (docx_write_sections / docx_write_styles)
    // AND pyoracle read-backs in harness/pyoracle/test_write_parity.py
    // (test_docx_add_section*, test_docx_delete_style*, test_docx_merge_
    // cells_*).  `docx_merge_cells` (above) is the same wire — C4 adds
    // the optional `row_end` field, not a new route.
    ("docx_add_section", "DocxAddSection", "docx"),
    ("docx_delete_style", "DocxDeleteStyle", "docx"),
    // W4 xlsx structural ops.
    ("add_sheet", "AddSheet", "xlsx"),
    ("delete_sheet", "DeleteSheet", "xlsx"),
    ("rename_sheet", "RenameSheet", "xlsx"),
    ("reorder_sheet", "ReorderSheet", "xlsx"),
    ("copy_sheet", "CopySheet", "xlsx"),
    ("set_workbook_protection", "SetWorkbookProtection", "xlsx"),
    ("set_cell_comment", "SetCellComment", "xlsx"),
    ("write_formula", "WriteFormula", "xlsx"),
    ("merge_cells", "MergeCells", "xlsx"),
    ("unmerge_cells", "UnmergeCells", "xlsx"),
    ("insert_rows", "InsertRows", "xlsx"),
    ("delete_rows", "DeleteRows", "xlsx"),
    ("insert_cols", "InsertCols", "xlsx"),
    ("delete_cols", "DeleteCols", "xlsx"),
    ("sort_range", "SortRange", "xlsx"),
    (
        "set_conditional_format",
        "SetConditionalFormat",
        "xlsx (W4-extended)",
    ),
    (
        "set_data_validation",
        "SetDataValidation",
        "xlsx (W4-extended)",
    ),
    // A5 (audit V5): legacy pre-W4 xlsx route.  Added to OP_ROUTES (not
    // LEGACY_WIRES) so the FORWARD check enforces its acceptance coverage —
    // satisfied by the corpus sweep `sweep_xlsx_set_cell_rich` (and the
    // capability guard probe).  Single source of truth: the reverse check
    // picks the wire up via `known_wires`, which is built from both lists.
    ("set_cell_rich", "SetCellRich", "xlsx (legacy, pre-W4; A5)"),
    // A6 (audit V6): legacy pre-W4 xlsx route, added to OP_ROUTES (not
    // LEGACY_WIRES) so the FORWARD check enforces its acceptance coverage —
    // satisfied by the corpus sweep `sweep_xlsx_set_sheet_protection`, the
    // capability guard probe, AND the new pyoracle openpyxl load assertion
    // (the sheet `password=` attribute is spec-legal on CT_SheetProtection).
    (
        "set_sheet_protection",
        "SetSheetProtection",
        "xlsx (legacy, pre-W4; A6)",
    ),
    // A10 (audit V7): legacy pre-W4 xlsx route, added to OP_ROUTES (not
    // LEGACY_WIRES) so the FORWARD check enforces its acceptance coverage —
    // satisfied by the corpus sweep `sweep_xlsx_set_cell_style`, the
    // capability guard probes (`xlsx_write_cell_styles` /
    // `xlsx_write_number_formats`), AND the new pyoracle openpyxl merge
    // read-back (probe M10: `set_cell_style` now MERGES instead of
    // destructively resetting unlisted style props).
    (
        "set_cell_style",
        "SetCellStyle",
        "xlsx (legacy, pre-W4; A10)",
    ),
    // C6 (audit G10/G15): legacy pre-W4 xlsx routes, added to OP_ROUTES
    // (not LEGACY_WIRES) so the FORWARD check enforces their acceptance
    // coverage — satisfied by the corpus sweeps
    // (`sweep_xlsx_set_auto_filter` / `sweep_xlsx_set_rowcol_dim`), the
    // capability-guard probes (`xlsx_write_autofilter` with the C6
    // criteria-preservation arm AND the C6-closure criteria-write /
    // replace / OOX-E-099-refusal arms / `xlsx_write_row_col_dims` with
    // the C6 outlineLevel+merge+refusal arms), AND the pyoracle openpyxl
    // read-backs (test_xlsx_auto_filter_preserves_criteria /
    // test_xlsx_auto_filter_criteria_write /
    // test_xlsx_row_col_dim_outline_level) in
    // harness/pyoracle/test_write_parity.py.
    (
        "set_auto_filter",
        "SetAutoFilter",
        "xlsx (legacy, pre-W4; C6)",
    ),
    (
        "set_row_col_dim",
        "SetRowColDim",
        "xlsx (legacy, pre-W4; C6)",
    ),
    // W5 pptx structural ops.
    ("pptx_add_slide", "PptxAddSlide", "pptx"),
    ("pptx_delete_slide", "PptxDeleteSlide", "pptx"),
    ("pptx_duplicate_slide", "PptxDuplicateSlide", "pptx"),
    ("pptx_move_slide", "PptxMoveSlide", "pptx"),
    ("pptx_add_shape", "PptxAddShape", "pptx"),
    ("pptx_delete_shape", "PptxDeleteShape", "pptx"),
    ("pptx_add_table", "PptxAddTable", "pptx"),
    ("pptx_delete_table", "PptxDeleteTable", "pptx"),
    ("pptx_add_table_row", "PptxAddTableRow", "pptx"),
    ("pptx_add_table_col", "PptxAddTableCol", "pptx"),
    ("pptx_set_table_cell_props", "PptxSetTableCellProps", "pptx"),
    ("pptx_add_run_text", "PptxAddRunText", "pptx"),
    ("pptx_set_picture_crop", "PptxSetPictureCrop", "pptx"),
    // Wave C5 (audit S5/R15/R17/G9): table-property and paragraph-
    // property parity.  Acceptance sources: capability-guard probes
    // (pptx_write_tables / pptx_write_rich_text — the C5 ops chained
    // onto the W5 writes) AND the pyoracle python-pptx read-backs
    // (test_pptx_set_table_props*, test_pptx_set_paragraph_props*) in
    // harness/pyoracle/test_write_parity.py.  No corpus sweep: the ops
    // need a table/textbox target with known geometry, which the guard
    // fixtures and the python-pptx-built oracle decks provide.
    ("pptx_set_table_props", "PptxSetTableProps", "pptx"),
    ("pptx_set_paragraph_props", "PptxSetParagraphProps", "pptx"),
    // Wave C7a (audit 03-python-pptx V11): chart creation. Acceptance
    // sources: the capability-guard probe (pptx_write_charts — byte-visible
    // chart part + CT override + rel + graphicFrame AND the B4-reader
    // round-trip of the written bytes) AND the pyoracle python-pptx
    // read-backs (test_pptx_add_chart*) in
    // harness/pyoracle/test_write_parity.py.  No corpus sweep: the corpus
    // chart deck (charts-pptx-001) is the READ fixture; the write route is
    // proven on the guard fixture and the python-pptx-built oracle decks
    // (same posture as the C5 ops above).
    ("pptx_add_chart", "PptxAddChart", "pptx"),
    // B5 (audit §3-6): three real pre-W5 routes the net always omitted.
    // Acceptance sources verified before adding: corpus sweeps
    // (`sweep_pptx_insert_picture` / `sweep_pptx_set_slide_notes` /
    // `sweep_pptx_set_table_cell_text`) AND capability-guard probes
    // (`PatchOp::InsertPicture` in docx_write_images/
    // docx_write_drawings_media, `PatchOp::SetSlideNotes` in
    // pptx_write_notes, `PatchOp::SetTableCellText` in
    // pptx_write_table_cells).  Listed so the FORWARD check enforces
    // that coverage mechanically from here on.  InsertPicture is
    // format-shared (the docx writer routes it too); the sweep is
    // pptx-side.
    (
        "insert_picture",
        "InsertPicture",
        "docx+pptx (legacy, pre-W5)",
    ),
    ("set_slide_notes", "SetSlideNotes", "pptx (legacy, pre-W5)"),
    (
        "set_table_cell_text",
        "SetTableCellText",
        "pptx (legacy, pre-W5)",
    ),
    // W8 escape hatch.
    ("xml_patch", "XmlPatch", "docx+xlsx+pptx"),
    // Wave C2 (audit V14/R34/W22/C14): core-properties merge edit.
    // Acceptance sources: capability-guard probes
    // (docx/xlsx/pptx `_write_core_properties` over the corpus cjk-text
    // files + `_read_core_properties` IR assertions) AND the pyoracle
    // read-back in harness/pyoracle/test_write_parity.py.  No corpus
    // sweep: the corpus files carry core.xml but the guard probes already
    // run the op over three real corpus packages (one per format).
    ("set_core_props", "SetCoreProps", "docx+xlsx+pptx"),
    // Wave C3 (audit W10/R22/G2): run hyperlink.  The DOCX route is
    // pre-existing (sweep_docx_add_hyperlink + the docx hyperlinks row);
    // C3 adds the PPTX route (a:hlinkClick + external rel on the target
    // shape's first run, guarded by pptx_write_hyperlinks).  Acceptance
    // sources: the docx corpus sweep, the capability-guard probes (docx +
    // pptx_write_hyperlinks), and the pyoracle read-backs (python-docx /
    // python-pptx) in harness/pyoracle/test_write_parity.py.
    (
        "add_hyperlink",
        "AddHyperlink",
        "docx+pptx (pptx route new in C3)",
    ),
    // Wave C3 (audit W10/R22/G2): xlsx cell hyperlink — the route is
    // pre-existing (W4, sweep_xlsx_set_cell_hyperlink + the
    // xlsx_write_hyperlinks guard probe); C3 adds the pyoracle openpyxl
    // read-back, which (via the reverse check) pins this wire here.
    ("set_cell_hyperlink", "SetCellHyperlink", "xlsx"),
];

// (wire name, Rust variant) — legacy routes the pyoracle ODF section also
// exercises; known wires for the reverse check, not new-op routes.
const LEGACY_WIRES: &[(&str, &str)] = &[
    ("replace_text", "ReplaceText"),
    ("delete", "Delete"),
    ("set_style", "SetStyle"),
    ("assign_style", "AssignStyle"),
    ("set_run_props", "SetRunProps"),
    ("set_cell_value", "SetCellValue"),
    ("set_shape_props", "SetShapeProps"),
    ("set_slide_text", "SetSlideText"),
];

// (wire name, Rust variant) — wires that are REAL PatchOp variants and appear
// in pyoracle ops-JSON, but are policy-denied before any writer route exists,
// so they belong in neither OP_ROUTES nor LEGACY_WIRES.  G8 (OD7): the
// element-scoped `delete` op was reclassified DeletePart → MacroPartWrite and
// now routes; its revision-family sibling `track_delete` STAYS
// DeniedAction::DeletePart (denied end-to-end in gp-core
// c10_contract_tests.rs; pinned at the CLI surface by the track_delete arm of
// test_docx_delete_readback in test_write_parity.py).  Listed here so the
// reverse check knows the name without pretending it is a route.
const POLICY_DENIED_WIRES: &[(&str, &str)] = &[("track_delete", "TrackDelete")];

/// D1 (loadability sweep, scope decision 4): wires EXEMPT from the
/// `ooxml_load_assertion_coverage` requirement, each with a written
/// justification.  The list is explicit — a wire is never silently skipped.
/// Every entry must name a wire in `OP_ROUTES` or `LEGACY_WIRES` (the net
/// checks for dead entries).
// G8 (OD7): the former `delete` exclusion is RETIRED — the element-scoped
// delete op now passes the default policy (DeletePart stays denied for
// package-level part removal), so the CLI surface reaches a successful
// delete and the wire carries a real python-docx load oracle
// (test_docx_delete_readback in test_write_parity.py).  The list stays
// explicit — a wire is never silently skipped.
const LOAD_ASSERTION_EXCLUSIONS: &[(&str, &str)] = &[];

#[test]
fn ooxml_op_coverage() {
    let sweep_src = include_str!("real_corpus_apply.rs");
    let guard_src = include_str!("capability_guard.rs");
    let py_src = include_str!("../../../harness/pyoracle/test_write_parity.py");
    let patch_src = include_str!("../../gp-core/src/patch.rs");

    // Hand-rolled extraction of the ops-JSON wire names from the pyoracle
    // source: at every `"op"` byte pattern, skip whitespace, expect `:`, skip
    // whitespace, expect `"`, read until the next `"`.  Deliberately NOT
    // substring matching: "merge_cells" is a substring of "docx_merge_cells"
    // and "pptx_add_table" of "pptx_add_table_row", so a `contains` on the
    // wire name would produce false positives.
    let bytes = py_src.as_bytes();
    let mut py_ops: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4] != *b"\"op\"" {
            i += 1;
            continue;
        }
        let mut j = i + 4;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            i += 1;
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'"' {
            i += 1;
            continue;
        }
        j += 1;
        let start = j;
        while j < bytes.len() && bytes[j] != b'"' {
            j += 1;
        }
        if j >= bytes.len() {
            break; // unterminated string literal — nothing more to extract
        }
        py_ops.insert(py_src[start..j].to_string());
        i = j + 1;
    }
    assert!(
        py_ops.len() >= 50,
        "pyoracle op-name extraction found only {} names — the scanner is broken",
        py_ops.len()
    );

    // FORWARD: every new route has at least one acceptance source.
    let mut uncovered: Vec<String> = Vec::new();
    for (wire, variant, _format) in OP_ROUTES {
        // (a) corpus sweep: the op is the body of a run_sweep call here.
        let in_sweep = sweep_src.contains(&format!("run_sweep(\"{wire}\""));
        // (b) synthetic guard probe: the real PatchOp construction appears.
        let in_guard = guard_src.contains(&format!("PatchOp::{variant}"));
        // (c) pyoracle: the snake_case op name appears in the ops JSON.
        let in_pyoracle = py_ops.contains(*wire);
        if !in_sweep && !in_guard && !in_pyoracle {
            uncovered.push(format!("{wire} ({variant})"));
        }
    }
    assert!(
        uncovered.is_empty(),
        "OOXML write routes with NO acceptance coverage (sweep, guard probe, \
         or pyoracle test): {}",
        uncovered.join(", ")
    );

    // REVERSE: no pyoracle op name outside the known wire lists (typo/dead-name
    // net), and every listed variant exists in the PatchOp enum so the lists
    // cannot drift from gp-core.
    let mut known_wires: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (wire, _, _) in OP_ROUTES {
        known_wires.insert(wire);
    }
    for (wire, _) in LEGACY_WIRES {
        known_wires.insert(wire);
    }
    for (wire, _) in POLICY_DENIED_WIRES {
        known_wires.insert(wire);
    }
    let mut unknown: Vec<&str> = py_ops
        .iter()
        .map(String::as_str)
        .filter(|wire| !known_wires.contains(wire))
        .collect();
    unknown.sort();
    assert!(
        unknown.is_empty(),
        "pyoracle ops-JSON uses op names absent from OP_ROUTES/LEGACY_WIRES \
         (typos or dead names): {}",
        unknown.join(", ")
    );
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    pairs.extend(OP_ROUTES.iter().map(|(wire, variant, _)| (*wire, *variant)));
    pairs.extend(LEGACY_WIRES.iter().map(|(wire, variant)| (*wire, *variant)));
    pairs.extend(
        POLICY_DENIED_WIRES
            .iter()
            .map(|(wire, variant)| (*wire, *variant)),
    );
    for (wire, variant) in &pairs {
        assert!(
            patch_src.contains(*variant),
            "coverage-list drift: variant {variant} (wire {wire}) is not a \
             PatchOp enum member in gp-core/src/patch.rs"
        );
    }

    println!(
        "[op-coverage] {} new OOXML routes all covered (sweep/guard/pyoracle); \
         {} pyoracle op names, all known",
        OP_ROUTES.len(),
        py_ops.len()
    );
}

// ---------------------------------------------------------------------------
// D1 enforcement net — every write-route wire needs a LOAD-ASSERTED oracle
// ---------------------------------------------------------------------------

/// Extract the ops-JSON wire names from a Python source slice.  Byte-level
/// scanner mirroring the one inside `ooxml_op_coverage` (at every `"op"`
/// pattern, skip whitespace, expect `:`, skip whitespace, expect `"`, read
/// until the next `"`) — deliberately NOT substring matching, so
/// "merge_cells" never picks up "docx_merge_cells" or "pptx_add_table".
fn py_extract_op_names(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut ops: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4] != *b"\"op\"" {
            i += 1;
            continue;
        }
        let mut j = i + 4;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            i += 1;
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'"' {
            i += 1;
            continue;
        }
        j += 1;
        let start = j;
        while j < bytes.len() && bytes[j] != b'"' {
            j += 1;
        }
        if j >= bytes.len() {
            break; // unterminated string literal — nothing more to extract
        }
        ops.push(body[start..j].to_string());
        i = j + 1;
    }
    ops
}

/// Byte positions of ARG-BEARING python-lib load calls in a source slice:
/// `docx.Document(`, `openpyxl.load_workbook(`, `Presentation(` (the last
/// covers both bare `Presentation(out)` and `pptx.Presentation(out)`).  An
/// occurrence counts only when at least one non-whitespace character sits
/// before the matching `)` — fixture-construction calls (`docx.Document()`,
/// `Presentation()`) must NOT read as loads, or every test would be
/// "covered" by its own fixture builder.
fn py_load_positions(body: &str) -> Vec<usize> {
    const PATTERNS: [&str; 3] = ["docx.Document(", "openpyxl.load_workbook(", "Presentation("];
    let bytes = body.as_bytes();
    let mut positions: Vec<usize> = Vec::new();
    for pat in PATTERNS {
        let pb = pat.as_bytes();
        let mut i = 0;
        while i + pb.len() <= bytes.len() {
            if bytes[i..i + pb.len()] == *pb {
                let mut j = i + pb.len();
                let mut depth = 1usize;
                let mut saw_arg = false;
                while j < bytes.len() && depth > 0 {
                    match bytes[j] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    if depth > 0 && !bytes[j].is_ascii_whitespace() {
                        saw_arg = true;
                    }
                    j += 1;
                }
                if depth == 0 && saw_arg {
                    positions.push(i);
                }
                i += 1;
            } else {
                i += 1;
            }
        }
    }
    positions.sort_unstable();
    positions
}

/// Byte position of the first stichos-CLI driver call in a test body —
/// the three apply drivers of test_write_parity.py (`_apply`,
/// `_apply_expect_reject`, `_script`).  A test without one does not run a
/// route through the CLI and never counts as a write oracle.
fn py_first_apply(body: &str) -> Option<usize> {
    const APPLY_DRIVERS: [&str; 3] = ["_apply(", "_apply_expect_reject(", "_script("];
    let bytes = body.as_bytes();
    let mut best: Option<usize> = None;
    for drv in APPLY_DRIVERS {
        let db = drv.as_bytes();
        let mut i = 0;
        while i + db.len() <= bytes.len() {
            if bytes[i..i + db.len()] == *db {
                best = Some(best.map_or(i, |b: usize| b.min(i)));
                break;
            }
            i += 1;
        }
    }
    best
}

/// Byte positions of every call site of `helper` (`helper(`) in a body.
fn py_call_positions(body: &str, helper: &str) -> Vec<usize> {
    let pat = format!("{helper}(");
    let pb = pat.as_bytes();
    let bytes = body.as_bytes();
    let mut positions: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + pb.len() <= bytes.len() {
        if bytes[i..i + pb.len()] == *pb {
            positions.push(i);
        }
        i += 1;
    }
    positions
}

/// D1 (loadability sweep) enforcement net: every wire in `OP_ROUTES` and
/// `LEGACY_WIRES` must have at least one pyoracle test that
/// (a) runs the route through the stichos CLI — one of the file's drivers
///     (`_apply` / `_apply_expect_reject` / `_script`),
/// (b) LOADS a file with the format's python lib — `docx.Document(X)`,
///     `openpyxl.load_workbook(X)` or `Presentation(X)` — with a REAL
///     argument (fixture-construction calls do not count), and
/// (c) does so AFTER the write (the load sits after the first driver call,
///     either directly or through a module-level helper whose body loads —
///     e.g. `_sheetnames`).
///
/// Wires that genuinely cannot be load-asserted must sit in
/// `LOAD_ASSERTION_EXCLUSIONS` with a written justification — explicit,
/// never a silent skip (D1 scope decision 4).  ODF-format routes are out of
/// scope for this requirement per the W6 doctrine (odfpy GPL-banned, no
/// python ODF lib exists — the ODF oracles are stdlib-only); every wire in
/// the two lists above is an OOXML route (docx/xlsx/pptx), whose python
/// libs exist.
///
/// Honesty notes on the mechanism (a SOURCE scan — the repo's net precedent,
/// `ooxml_op_coverage` does the same):
/// - It cannot prove the loaded file is the apply's OUTPUT (no dataflow);
///   the arg-bearing + after-the-write rules kill the two false-positive
///   classes that matter (fixture construction, input-only loads).
/// - The doctrine's third leg (value assertions) is human review — a net
///   that "checked" them would be theater.
/// - This net complements `ooxml_op_coverage` (which enforces that SOME
///   acceptance source exists); together they enforce that the pyoracle
///   source is a load+value oracle, not a byte-substring check.
#[test]
fn ooxml_load_assertion_coverage() {
    let py_src = include_str!("../../../harness/pyoracle/test_write_parity.py");

    // --- split into top-level function bodies ------------------------------
    // A function starts at a column-0 `def ` line and runs until the next
    // one; module-level constants/decorators in between ride along with the
    // PRECEDING function's tail (harmless: none of them carries a load
    // pattern or an ops-JSON key).
    let mut funcs: Vec<(String, String)> = Vec::new(); // (name, body)
    let mut cur: Option<(String, String)> = None;
    for line in py_src.lines() {
        if let Some(rest) = line.strip_prefix("def ") {
            if let Some(done) = cur.take() {
                funcs.push(done);
            }
            let name = rest
                .split('(')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            cur = Some((name, String::new()));
        }
        if let Some((_, body)) = cur.as_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(done) = cur.take() {
        funcs.push(done);
    }

    let test_funcs: Vec<&(String, String)> = funcs
        .iter()
        .filter(|(name, _)| name.starts_with("test_"))
        .collect();
    assert!(
        test_funcs.len() >= 100,
        "load-coverage scanner sanity: only {} test functions found — the \
         file split is broken",
        test_funcs.len()
    );

    // Scanner sanity: the op-name universe must stay as broad as the
    // ooxml_op_coverage net sees (>= 50 distinct wire names).
    let mut all_ops: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (_, body) in &funcs {
        for o in py_extract_op_names(body) {
            all_ops.insert(o);
        }
    }
    assert!(
        all_ops.len() >= 50,
        "load-coverage scanner sanity: only {} distinct op names found",
        all_ops.len()
    );

    // --- helpers that load (fixpoint, cycle-safe) --------------------------
    let helper_bodies: std::collections::BTreeMap<&str, &str> = funcs
        .iter()
        .filter(|(name, _)| name.starts_with('_'))
        .map(|(name, body)| (name.as_str(), body.as_str()))
        .collect();
    let mut loads_set: std::collections::HashSet<&str> = std::collections::HashSet::new();
    loop {
        let mut changed = false;
        for (name, body) in &helper_bodies {
            if loads_set.contains(name) {
                continue;
            }
            if !py_load_positions(body).is_empty() {
                loads_set.insert(name);
                changed = true;
                continue;
            }
            for other in helper_bodies.keys() {
                if body.contains(&format!("{other}(")) && loads_set.contains(other) {
                    loads_set.insert(name);
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // --- exclusion-list integrity (explicit, never a silent skip) ----------
    let mut all_wires: Vec<(&str, &str)> = Vec::new(); // (wire, list name)
    for (wire, _, _) in OP_ROUTES {
        all_wires.push((wire, "OP_ROUTES"));
    }
    for (wire, _) in LEGACY_WIRES {
        all_wires.push((wire, "LEGACY_WIRES"));
    }
    let known: std::collections::HashSet<&str> = all_wires.iter().map(|(w, _)| *w).collect();
    for (wire, reason) in LOAD_ASSERTION_EXCLUSIONS {
        assert!(
            known.contains(wire),
            "load-assertion exclusion names an unknown wire: {wire}"
        );
        assert!(
            !reason.trim().is_empty(),
            "load-assertion exclusion for {wire} needs a written justification"
        );
    }

    // --- per-wire coverage --------------------------------------------------
    let mut uncovered: Vec<String> = Vec::new();
    let mut covered_count = 0usize;
    for (wire, list) in &all_wires {
        if LOAD_ASSERTION_EXCLUSIONS.iter().any(|(w, _)| w == wire) {
            continue;
        }
        let covered = test_funcs.iter().any(|(_name, body)| {
            if !py_extract_op_names(body).iter().any(|o| o == wire) {
                return false;
            }
            let Some(apply_pos) = py_first_apply(body) else {
                return false; // does not run the route through the CLI
            };
            // (b)+(c): an arg-bearing load after the write, directly...
            if py_load_positions(body).iter().any(|&p| p > apply_pos) {
                return true;
            }
            // ...or through a loading helper called after the write.
            for hname in helper_bodies.keys() {
                if !loads_set.contains(hname) {
                    continue;
                }
                if py_call_positions(body, hname)
                    .iter()
                    .any(|&p| p > apply_pos)
                {
                    return true;
                }
            }
            false
        });
        if covered {
            covered_count += 1;
        } else {
            uncovered.push(format!("{wire} ({list})"));
        }
    }
    assert!(
        uncovered.is_empty(),
        "wires with NO load-asserted pyoracle oracle (a test that runs the \
         route via a CLI driver, then LOADS the result with \
         docx.Document/openpyxl.load_workbook/Presentation AFTER the write \
         — arg-bearing calls only; fixture construction does not count): \
         {}\nAdd the oracle to harness/pyoracle/test_write_parity.py, or \
         add the wire to LOAD_ASSERTION_EXCLUSIONS with a written \
         justification.",
        uncovered.join(", ")
    );

    println!(
        "[load-coverage] {} of {} wires load-asserted ({} explicit exclusion{}); \
         {} py test functions scanned",
        covered_count,
        all_wires.len(),
        LOAD_ASSERTION_EXCLUSIONS.len(),
        if LOAD_ASSERTION_EXCLUSIONS.len() == 1 {
            ""
        } else {
            "s"
        },
        test_funcs.len()
    );
}

/// The ruler itself: `per_part_changes` must see modified, added and removed
/// parts, and `content_changes` must not let `[Content_Types].xml` stand in for
/// a real content change (requirement (a)).
#[test]
fn per_part_changes_detects_every_change_kind() {
    let mut base: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    base.insert("[Content_Types].xml".to_string(), b"<Types/>".to_vec());
    base.insert("a.xml".to_string(), b"<A>one</A>".to_vec());
    base.insert("b.xml".to_string(), b"<B>keep</B>".to_vec());
    let a = build_zip(&base);

    // modified part
    let mut modified = base.clone();
    modified.insert("a.xml".to_string(), b"<A>two</A>".to_vec());
    assert_eq!(
        per_part_changes(&a, &build_zip(&modified)),
        vec!["a.xml".to_string()]
    );

    // added part
    let mut added = base.clone();
    added.insert("c.xml".to_string(), b"<C>new</C>".to_vec());
    assert_eq!(
        per_part_changes(&a, &build_zip(&added)),
        vec!["c.xml".to_string()]
    );

    // removed part
    let mut removed = base.clone();
    removed.remove("b.xml");
    assert_eq!(
        per_part_changes(&a, &build_zip(&removed)),
        vec!["b.xml".to_string()]
    );

    // content-types-only change: real, but not a CONTENT change
    let mut ct_only = base.clone();
    ct_only.insert(
        "[Content_Types].xml".to_string(),
        b"<Types><Default/></Types>".to_vec(),
    );
    let changed = per_part_changes(&a, &build_zip(&ct_only));
    assert_eq!(changed, vec!["[Content_Types].xml".to_string()]);
    assert!(
        content_changes(&changed).is_empty(),
        "[Content_Types].xml alone must never count as a content change"
    );

    // byte-identical rebuild is not a change either
    assert!(per_part_changes(&a, &build_zip(&base)).is_empty());
}
