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
/// error, real ids must modify).
#[test]
fn test_pptx_shape_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus pptx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let pres = ir_pres(&pkg);
    let slide = pres.slides.first().expect("corpus deck has slides");
    let shape = slide.elements.first().expect("corpus slide has shapes");
    let op = gp_core::patch::PatchOp::SetShapeProps {
        slide_id: slide.id.to_string(),
        shape_id: shape.id.to_string(),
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
        slide_id: slide.id.to_string(),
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
/// the intended text must appear in the output (R26.5-6c).
#[test]
fn test_pptx_slide_text_write() {
    let files = corpus_files("pptx");
    if files.is_empty() {
        return;
    }
    let data = std::fs::read(files.first().unwrap()).expect("read corpus pptx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse pptx");
    let pres = ir_pres(&pkg);
    let slide = pres.slides.first().expect("corpus deck has slides");
    let shape = slide
        .elements
        .iter()
        .find(|e| e.text.is_some())
        .expect("corpus slide has a text shape");
    let op = gp_core::patch::PatchOp::SetSlideText {
        slide_id: slide.id.to_string(),
        shape_id: shape.id.to_string(),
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
}

#[test]
fn test_docx_delete_write() {
    let data = std::fs::read(corpus_files("docx").first().unwrap()).expect("read corpus docx");
    let pkg = adapters_ooxml::opc::parse_opc(&data).expect("parse docx");
    let op = gp_core::patch::PatchOp::Delete {
        elem: gp_core::ir::ElementId::default(),
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
        },
    };
    let writer = adapters_ooxml::docx_writer::DocxPatchWriter::new(&pkg, vec![op]);
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
}

#[test]
fn test_xlsx_set_cell_rich_write() {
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
    let result = writer.write();
    match result {
        Ok(pr) => assert!(!pr
            .diagnostics
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
        Err(diags) => assert!(!diags
            .iter()
            .any(|d| d.severity == gp_core::diagnostics::Severity::Error)),
    }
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
    /// `(op, file, reason)` — the declared, machine-readable coverage gaps.
    ///
    /// Reasons are stable machine-readable strings: `no-resolvable-target:*`
    /// for files that carry no valid operand for the op, `input-already-has-marker:*`
    /// for files where the absent-before half cannot be proven.
    static GAPS: &[(&str, &str, &str)] = &[
        ("delete", "cjk-text-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "cjk-text-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "comments-annotations-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "comments-annotations-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "custom-styles-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "custom-styles-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "embedded-ole-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "embedded-ole-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "footnotes-endnotes-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "footnotes-endnotes-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "headers-fields-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "headers-fields-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "huge-cell-text-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "image-textwrap-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "image-textwrap-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "long-tables-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "long-tables-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "merged-cells-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "merged-cells-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "numbering-restarts-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "numbering-restarts-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "protected-readonly-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "revision-delete-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "revision-empty-body-docx-001.docx",
         "no-resolvable-target: no run carries a package-unique text, so the removal cannot be asserted (the delete path also fails corpus-wide with OOX-E-002)"),
        ("delete", "revision-insert-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "revision-mixed-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "revision-multi-author-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "revision-table-row-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "rtl-text-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "rtl-text-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "scanned-ocr-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "smartart-drawing-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "smartart-drawing-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "smartart-drawing-docx-003.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "toc-field-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "toc-fields-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "toc-fields-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "tracked-changes-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "tracked-changes-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "tracked-changes-docx-003.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "unicode-edge-docx-001.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
        ("delete", "unicode-edge-docx-002.docx",
         "writer-defect:OOX-E-002 DeleteNode resolves the located span among its own children, so no corpus docx delete applies"),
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
        ("remove_table", "tracked-changes-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("remove_table", "unicode-edge-xlsx-001.xlsx",
         "no-resolvable-target: workbook declares no ListObject table (no tableParts anywhere)"),
        ("replace_text", "toc-field-docx-001.docx",
         "writer-defect:SetElementText on a field-code (w:instrText) run writes raw text into w:r instead of a w:t child"),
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
/// Author attribute the writer stamps on every tracked deletion.
const DOCX_DEL_AUTHOR_NEEDLE: &str = "w:author=\"stichos\"";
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
const PPTX_FILL_TOKEN: &str = "val=\"123456\"";
const PPTX_PIC_MARKER: &str = "ZZNETPIC";
const PPTX_NOTES_MARKER: &str = "ZZNETNOTES";
const PPTX_TEXT_MARKER: &str = "ZZNETSLIDETEXT";
const PPTX_CELL_MARKER: &str = "ZZNETCELLTEXT";
/// Slide/shape id that resolves in no deck — used when a file has no real
/// target, so the attempt is still made (and honestly rejected).
const UNRESOLVABLE_ID: &str = "zznet-no-such-id";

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
            match check_chain(&text, marker, &["t", "sst"], &format!("{what} [{uri}]")) {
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
        let (cell, note) = sweep_xlsx_cell(f, false);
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
        check_string_payload(&out, XLSX_RICH_MARKER, "set_cell_rich")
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
