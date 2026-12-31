// SPDX-License-Identifier: MIT OR Apache-2.0
//! ODF package structural validation (create self-gate, Wave A / A3).
//!
//! Pure-Rust structural gate mirroring `adapters_ooxml::opc_validate` for ODF
//! packages (.odt/.ods/.odp).  It catches the package-level defects that make
//! an ODF file unloadable by real consumers, without any external dependency
//! (no xmllint — see [`crate::rng_validate`] for the optional schema gate):
//!
//! 1. `mimetype` — present, the FIRST zip entry, STORED (uncompressed), and a
//!    valid `application/vnd.oasis.opendocument.*` value (ODF 1.3 §2.3).
//! 2. `META-INF/manifest.xml` — present and parseable.
//! 3. No dangling manifest entries — every `<manifest:file-entry full-path>`
//!    (other than the root `/`) resolves to a real part.
//! 4. No orphan parts — every part except `mimetype` and the manifest itself
//!    has a manifest file-entry.
//! 5. XML well-formedness — every `.xml` part parses with
//!    [`crate::xml::parse_xml`].
//!
//! Diagnostic codes (registered in gp-core):
//! - ODF-E-024: dangling manifest entry (full-path has no matching part)
//! - ODF-E-025: orphan part (no manifest file-entry)
//! - ODF-E-026: XML part is not well-formed
//! - ODF-E-027: mimetype missing / not first / not stored / invalid value

use gp_core::diagnostics::{Diagnostic, Severity};
use std::io::{Cursor, Read};
use zip::ZipArchive;

use crate::manifest::parse_manifest;
use crate::xml::parse_xml;

/// The ODF mimetype value prefix every ODF main document type starts with.
const ODF_MIMETYPE_PREFIX: &str = "application/vnd.oasis.opendocument.";

/// Validate an ODF package's bytes structurally.
///
/// Returns the diagnostics found (empty = clean).  This is the native create
/// self-gate for ODF targets; callers treat any `Severity::Error`/`Fatal` as a
/// hard failure.
pub fn validate_package_bytes(data: &[u8]) -> Vec<Diagnostic> {
    let mut diags: Vec<Diagnostic> = Vec::new();

    // --- 1. Open the ZIP archive. -------------------------------------------
    let mut archive = match ZipArchive::new(Cursor::new(data)) {
        Ok(a) => a,
        Err(e) => {
            diags.push(Diagnostic::new(
                "ODF-E-001",
                Severity::Error,
                format!("Failed to open ODF ZIP archive: {}", e),
            ));
            return diags;
        }
    };

    // Enumerate entry names in archive order (mimetype must be first).
    let mut entry_names: Vec<String> = Vec::new();
    for i in 0..archive.len() {
        match archive.by_index(i) {
            Ok(e) => {
                if !e.is_dir() {
                    entry_names.push(e.name().to_string());
                }
            }
            Err(_) => continue,
        }
    }

    // --- 2. mimetype checks. -------------------------------------------------
    check_mimetype(&mut archive, &entry_names, &mut diags);

    // --- 3. Manifest present + parseable. ------------------------------------
    let manifest_bytes = read_entry(&mut archive, "META-INF/manifest.xml");
    let manifest = match manifest_bytes {
        Some(bytes) if !bytes.is_empty() => match parse_manifest(&bytes) {
            Ok(m) => Some(m),
            Err(mut d) => {
                diags.append(&mut d);
                None
            }
        },
        _ => {
            diags.push(Diagnostic::new(
                "ODF-E-002",
                Severity::Error,
                "META-INF/manifest.xml is missing or empty",
            ));
            None
        }
    };

    // --- 4. Cross-check manifest entries <-> parts. --------------------------
    // Parts that are never listed in the manifest (per ODF spec): the
    // mimetype and the manifest itself.  The root "/" file-entry describes the
    // package, not a part, so it is skipped on both sides.
    let part_set: std::collections::BTreeSet<&str> =
        entry_names.iter().map(|s| s.as_str()).collect();

    if let Some(ref manifest) = manifest {
        // Dangling entries: a file-entry (other than "/") with no matching part.
        for entry in &manifest.parts {
            if entry.path == "/" {
                continue;
            }
            if !part_set.contains(entry.path.as_str()) {
                diags.push(Diagnostic::new(
                    "ODF-E-024",
                    Severity::Error,
                    format!(
                        "Dangling manifest entry: `{}` has no matching part in the package",
                        entry.path
                    ),
                ));
            }
        }

        // Orphan parts: a part (other than mimetype / the manifest) with no
        // manifest file-entry.
        let manifest_paths: std::collections::BTreeSet<&str> =
            manifest.parts.iter().map(|p| p.path.as_str()).collect();
        for name in &entry_names {
            if name == "mimetype" || name == "META-INF/manifest.xml" {
                continue;
            }
            if !manifest_paths.contains(name.as_str()) {
                diags.push(Diagnostic::new(
                    "ODF-E-025",
                    Severity::Error,
                    format!(
                        "Orphan part `{}` has no META-INF/manifest.xml file-entry",
                        name
                    ),
                ));
            }
        }
    }

    // --- 5. XML well-formedness. ---------------------------------------------
    for name in &entry_names {
        if !name.ends_with(".xml") {
            continue;
        }
        if let Some(bytes) = read_entry(&mut archive, name) {
            if bytes.is_empty() {
                continue;
            }
            if let Err(mut d) = parse_xml(&bytes) {
                // Re-tag each parse diagnostic with the offending part.
                for diag in d.drain(..) {
                    diags.push(Diagnostic::new(
                        "ODF-E-026",
                        Severity::Error,
                        format!("Part `{}` is not well-formed XML: {}", name, diag.message),
                    ));
                }
            }
        }
    }

    diags
}

/// Check the `mimetype` entry: present, first, stored, valid value.
fn check_mimetype(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    entry_names: &[String],
    diags: &mut Vec<Diagnostic>,
) {
    // Present?
    if !entry_names.iter().any(|n| n == "mimetype") {
        diags.push(Diagnostic::new(
            "ODF-E-027",
            Severity::Error,
            "ODF package is missing the `mimetype` entry",
        ));
        return;
    }

    // First entry?
    if entry_names.first().map(|s| s.as_str()) != Some("mimetype") {
        diags.push(Diagnostic::new(
            "ODF-E-027",
            Severity::Error,
            format!(
                "ODF `mimetype` entry must be the first zip entry, found `{}`",
                entry_names.first().map(|s| s.as_str()).unwrap_or("?")
            ),
        ));
    }

    // Stored (uncompressed) + valid value.
    match archive.by_name("mimetype") {
        Ok(mut entry) => {
            use zip::CompressionMethod;
            if entry.compression() != CompressionMethod::Stored {
                diags.push(Diagnostic::new(
                    "ODF-E-027",
                    Severity::Error,
                    "ODF `mimetype` entry must be STORED (uncompressed)",
                ));
            }

            let mut buf = Vec::new();
            if entry.read_to_end(&mut buf).is_ok() {
                let value = String::from_utf8_lossy(&buf);
                let value = value.trim();
                if !value.starts_with(ODF_MIMETYPE_PREFIX) {
                    diags.push(Diagnostic::new(
                        "ODF-E-027",
                        Severity::Error,
                        format!(
                            "ODF `mimetype` value `{}` is not a valid ODF media type",
                            value
                        ),
                    ));
                }
            }
        }
        Err(_) => {
            diags.push(Diagnostic::new(
                "ODF-E-027",
                Severity::Error,
                "ODF `mimetype` entry could not be read",
            ));
        }
    }
}

/// Read a zip entry's bytes by name (None if absent).
fn read_entry(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Option<Vec<u8>> {
    let mut entry = archive.by_name(name).ok()?;
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// A minimal but valid ODS package (mimetype first/stored, manifest with
    /// an entry per part, well-formed XML).
    fn valid_ods() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", opts).unwrap();
            w.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#,
            )
            .unwrap();
            w.start_file("content.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"/>
"#,
            )
            .unwrap();
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn valid_ods_passes() {
        let diags = validate_package_bytes(&valid_ods());
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| matches!(d.severity, Severity::Error | Severity::Fatal))
            .collect();
        assert!(
            errors.is_empty(),
            "valid ODS should produce no errors, got: {:?}",
            errors
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn missing_mimetype_is_caught() {
        // A package whose mimetype entry is absent.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>
"#,
            )
            .unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let diags = validate_package_bytes(&bytes);
        assert!(
            diags.iter().any(|d| d.code == "ODF-E-027"),
            "missing mimetype should raise ODF-E-027"
        );
    }

    #[test]
    fn dangling_manifest_entry_is_caught() {
        // Valid ods + a manifest entry for a part that does not exist.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let stored: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
<manifest:file-entry manifest:full-path="ghost.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#,
            )
            .unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let diags = validate_package_bytes(&bytes);
        assert!(
            diags.iter().any(|d| d.code == "ODF-E-024"),
            "dangling manifest entry should raise ODF-E-024"
        );
    }

    #[test]
    fn orphan_part_is_caught() {
        // A part with no manifest file-entry.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let stored: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"/>
"#,
            )
            .unwrap();
            w.start_file("content.xml", xml_opts).unwrap();
            w.write_all(b"<?xml version=\"1.0\"?><office:document-content/>")
                .unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let diags = validate_package_bytes(&bytes);
        assert!(
            diags.iter().any(|d| d.code == "ODF-E-025"),
            "orphan part should raise ODF-E-025"
        );
    }

    #[test]
    fn malformed_xml_is_caught() {
        // A .xml part that is not well-formed.
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let stored: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            w.start_file("mimetype", stored).unwrap();
            w.write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            let xml_opts: zip::write::FileOptions<'static, ()> = zip::write::FileOptions::default();
            w.start_file("META-INF/manifest.xml", xml_opts).unwrap();
            w.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0">
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#,
            )
            .unwrap();
            w.start_file("content.xml", xml_opts).unwrap();
            w.write_all(b"<office:document-content><unclosed>").unwrap();
            w.finish().unwrap();
        }
        let bytes = cursor.into_inner();
        let diags = validate_package_bytes(&bytes);
        assert!(
            diags.iter().any(|d| d.code == "ODF-E-026"),
            "malformed XML should raise ODF-E-026"
        );
    }
}
