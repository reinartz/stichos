// SPDX-License-Identifier: MIT OR Apache-2.0
//! Create minimal ODS/ODP packages from the stichos IR (W2.4).
//!
//! The output is a conforming ODF package:
//!   - `mimetype` (stored, first entry)
//!   - `META-INF/manifest.xml`
//!   - `content.xml`
//!   - `styles.xml`
//!   - `meta.xml`
//!   - `settings.xml`

use gp_core::diagnostics::Diagnostic;
use gp_core::ir::{Presentation, Properties, Spreadsheet};

use std::io::{Cursor, Write};

const NS_OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
const NS_STYLE: &str = "urn:oasis:names:tc:opendocument:xmlns:style:1.0";
const NS_TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
const NS_TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const NS_DRAW: &str = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0";
const NS_FO: &str = "urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0";
const NS_SVG: &str = "urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0";
const NS_META: &str = "urn:oasis:names:tc:opendocument:xmlns:meta:1.0";
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
const NS_MANIFEST: &str = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0";

/// Create a minimal ODS spreadsheet.
pub fn create_minimal_ods(spreadsheet: &Spreadsheet) -> Result<Vec<u8>, Vec<Diagnostic>> {
    create_minimal_ods_with_properties(spreadsheet, None)
}

/// Create a minimal ODS spreadsheet with optional metadata.
pub fn create_minimal_ods_with_properties(
    spreadsheet: &Spreadsheet,
    properties: Option<&Properties>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mime = "application/vnd.oasis.opendocument.spreadsheet";
    let content = build_ods_content(spreadsheet);
    Ok(pack_odf(mime, content, properties))
}

/// Create a minimal ODP presentation.
pub fn create_minimal_odp(presentation: &Presentation) -> Result<Vec<u8>, Vec<Diagnostic>> {
    create_minimal_odp_with_properties(presentation, None)
}

/// Create a minimal ODP presentation with optional metadata.
pub fn create_minimal_odp_with_properties(
    presentation: &Presentation,
    properties: Option<&Properties>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mime = "application/vnd.oasis.opendocument.presentation";
    let content = build_odp_content(presentation);
    Ok(pack_odf(mime, content, properties))
}

fn pack_odf(mime: &str, content: String, properties: Option<&Properties>) -> Vec<u8> {
    let parts: Vec<(String, Vec<u8>)> = vec![
        ("mimetype".to_string(), mime.as_bytes().to_vec()),
        ("META-INF/manifest.xml".to_string(), build_manifest(mime)),
        ("content.xml".to_string(), content.into_bytes()),
        ("styles.xml".to_string(), build_styles()),
        ("meta.xml".to_string(), build_meta(properties)),
        ("settings.xml".to_string(), build_settings()),
    ];

    let cursor = Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let stored: zip::write::FileOptions<'static, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in parts {
        let _ = writer.start_file(name, stored);
        let _ = writer.write_all(&data);
    }
    writer.finish().map(|c| c.into_inner()).unwrap_or_default()
}

fn build_manifest(mime: &str) -> Vec<u8> {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="{NS_MANIFEST}" manifest:version="1.2">
<manifest:file-entry manifest:full-path="/" manifest:media-type="{mime}"/>
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
<manifest:file-entry manifest:full-path="styles.xml" manifest:media-type="text/xml"/>
<manifest:file-entry manifest:full-path="meta.xml" manifest:media-type="text/xml"/>
<manifest:file-entry manifest:full-path="settings.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"#
    );
    xml.into_bytes()
}

fn build_styles() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-styles xmlns:office="{NS_OFFICE}" xmlns:style="{NS_STYLE}" xmlns:text="{NS_TEXT}" xmlns:fo="{NS_FO}" office:version="1.2">
<office:styles/>
<office:automatic-styles/>
<office:master-styles/>
</office:document-styles>"#
    )
    .into_bytes()
}

fn build_meta(properties: Option<&Properties>) -> Vec<u8> {
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="{NS_OFFICE}" xmlns:meta="{NS_META}" xmlns:dc="{NS_DC}" office:version="1.2">
<office:meta>"#
    );
    if let Some(p) = properties {
        if let Some(v) = &p.title {
            xml.push_str(&format!("<dc:title>{}</dc:title>", escape_xml(v)));
        }
        if let Some(v) = &p.creator {
            xml.push_str(&format!(
                "<meta:initial-creator>{}</meta:initial-creator>",
                escape_xml(v)
            ));
        }
        if let Some(v) = &p.subject {
            xml.push_str(&format!("<dc:subject>{}</dc:subject>", escape_xml(v)));
        }
        if let Some(v) = &p.description {
            xml.push_str(&format!(
                "<dc:description>{}</dc:description>",
                escape_xml(v)
            ));
        }
        if let Some(v) = &p.keywords {
            xml.push_str(&format!("<meta:keyword>{}</meta:keyword>", escape_xml(v)));
        }
        if let Some(v) = &p.created {
            xml.push_str(&format!(
                "<meta:creation-date>{}</meta:creation-date>",
                escape_xml(v)
            ));
        }
    }
    xml.push_str("</office:meta>\n</office:document-meta>");
    xml.into_bytes()
}

fn build_settings() -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-settings xmlns:office="{NS_OFFICE}" office:version="1.2">
<office:settings/>
</office:document-settings>"#
    )
    .into_bytes()
}

fn build_ods_content(spreadsheet: &Spreadsheet) -> String {
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="{NS_OFFICE}" xmlns:style="{NS_STYLE}" xmlns:text="{NS_TEXT}" xmlns:table="{NS_TABLE}" xmlns:fo="{NS_FO}" office:version="1.2">
<office:automatic-styles/>
<office:body>
<office:spreadsheet>"#
    );
    if spreadsheet.sheets.is_empty() {
        xml.push_str(&build_ods_table("Sheet1", &[]));
    } else {
        for sheet in &spreadsheet.sheets {
            xml.push_str(&build_ods_table(&sheet.name, &sheet.rows));
        }
    }
    xml.push_str("</office:spreadsheet>\n</office:body>\n</office:document-content>");
    xml
}

fn build_ods_table(name: &str, rows: &[gp_core::ir::SheetRow]) -> String {
    // One bare `table:table-column` per data column (widest row), WITHOUT
    // `number-columns-repeated`.  The reader mirrors a *repeated* column
    // declaration into a value-less pseudo-row (phantom cells with no DOM
    // node): they pollute the inspect surface, collide in kind with the real
    // cells, and make every id/coordinate at row 0 an honest `ODF-E-021`
    // refusal — the failure mode of the ods e2e edit leg before this fix.
    // A bare `table:table-column` declares the column without minting a
    // pseudo-row — the same shape the executor's `add_sheet` emits (see the
    // patch_executor module docstring).
    let columns = rows.iter().map(|r| r.cells.len()).max().unwrap_or(0);
    let mut xml = format!("<table:table table:name=\"{}\">", escape_xml(name));
    for _ in 0..columns {
        xml.push_str("<table:table-column/>");
    }
    for row in rows {
        xml.push_str("<table:table-row>");
        for cell in &row.cells {
            xml.push_str(&build_ods_cell(
                cell.value.as_deref(),
                cell.formula.as_deref(),
                cell.number_format.as_deref(),
            ));
        }
        xml.push_str("</table:table-row>");
    }
    xml.push_str("</table:table>");
    xml
}

fn build_ods_cell(
    value: Option<&str>,
    formula: Option<&str>,
    number_format: Option<&str>,
) -> String {
    let formula_attr = formula
        .map(|f| {
            format!(
                " table:formula=\"of:={}\"",
                escape_xml(f.trim_start_matches('='))
            )
        })
        .unwrap_or_default();
    let style_attr = number_format
        .map(|_| " table:style-name=\"ce1\"".to_string())
        .unwrap_or_default();

    let Some(value) = value else {
        return format!("<table:table-cell{formula_attr}/>");
    };

    if let Ok(num) = value.trim().parse::<f64>() {
        return format!(
            "<table:table-cell office:value-type=\"float\" office:value=\"{num}\"{formula_attr}{style_attr}><text:p>{}</text:p></table:table-cell>",
            escape_xml(value)
        );
    }
    if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("false") {
        return format!(
            "<table:table-cell office:value-type=\"boolean\" office:boolean-value=\"{}\"{formula_attr}{style_attr}><text:p>{}</text:p></table:table-cell>",
            value.to_lowercase(),
            escape_xml(value)
        );
    }
    format!(
        "<table:table-cell office:value-type=\"string\"{formula_attr}{style_attr}><text:p>{}</text:p></table:table-cell>",
        escape_xml(value)
    )
}

fn build_odp_content(presentation: &Presentation) -> String {
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="{NS_OFFICE}" xmlns:style="{NS_STYLE}" xmlns:text="{NS_TEXT}" xmlns:draw="{NS_DRAW}" xmlns:fo="{NS_FO}" xmlns:svg="{NS_SVG}" office:version="1.2">
<office:automatic-styles/>
<office:body>
<office:presentation>"#
    );
    if presentation.slides.is_empty() {
        xml.push_str("<draw:page draw:name=\"Slide 1\"/>");
    } else {
        for (idx, slide) in presentation.slides.iter().enumerate() {
            xml.push_str(&format!("<draw:page draw:name=\"Slide {}\">", idx + 1));
            for element in &slide.elements {
                let x = element.x_pt.unwrap_or(28.0);
                let y = element.y_pt.unwrap_or(28.0);
                let w = element.width_pt.unwrap_or(480.0);
                let h = element.height_pt.unwrap_or(60.0);
                xml.push_str(&format!(
                    "<draw:frame draw:name=\"{}\" svg:x=\"{x}pt\" svg:y=\"{y}pt\" svg:width=\"{w}pt\" svg:height=\"{h}pt\"><draw:text-box>",
                    escape_xml(element.id.as_str())
                ));
                if let Some(text) = &element.text {
                    for line in text.split('\n') {
                        xml.push_str(&format!("<text:p>{}</text:p>", escape_xml(line)));
                    }
                }
                xml.push_str("</draw:text-box></draw:frame>");
            }
            if let Some(notes) = &slide.notes {
                xml.push_str(&format!(
                    "<draw:frame draw:name=\"Notes {}\" svg:x=\"28pt\" svg:y=\"500pt\" svg:width=\"480pt\" svg:height=\"80pt\"><draw:text-box><text:p>{}</text:p></draw:text-box></draw:frame>",
                    idx + 1,
                    escape_xml(notes)
                ));
            }
            xml.push_str("</draw:page>");
        }
    }
    xml.push_str("</office:presentation>\n</office:body>\n</office:document-content>");
    xml
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn read_entry(bytes: &[u8], name: &str) -> String {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("valid zip");
        let mut entry = archive.by_name(name).expect("entry exists");
        let mut out = String::new();
        entry.read_to_string(&mut out).expect("utf8");
        out
    }

    #[test]
    fn ods_has_stored_mimetype_first() {
        let ss = Spreadsheet::default();
        let bytes = create_minimal_ods(&ss).unwrap();
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        let first = archive.by_index(0).unwrap();
        assert_eq!(first.name(), "mimetype");
        assert_eq!(first.compression(), zip::CompressionMethod::Stored);
        assert_eq!(first.name(), "mimetype");
    }

    #[test]
    fn ods_contains_values() {
        use gp_core::ir::{ElementId, Sheet, SheetCell, SheetRow};
        let mut ss = Spreadsheet::default();
        let mut sheet = Sheet {
            name: "Data".to_string(),
            ..Default::default()
        };
        let mut row = SheetRow::default();
        let cell = SheetCell {
            id: ElementId::from_str("id-000000000001"),
            row: 0,
            col: 0,
            value: Some("42".to_string()),
            formula: None,
            cached_value: None,
            style_name: None,
            number_format: None,
            rich: None,
            style: None,
            data_type: None,
            typed_value: None,
        };
        row.cells.push(cell);
        sheet.rows.push(row);
        ss.sheets.push(sheet);
        let bytes = create_minimal_ods(&ss).unwrap();
        let content = read_entry(&bytes, "content.xml");
        assert!(content.contains("office:value=\"42\""));
        assert!(content.contains("table:name=\"Data\""));
    }

    #[test]
    fn odp_contains_text() {
        let mut pres = Presentation::default();
        let mut slide = gp_core::ir::Slide::default();
        let element = gp_core::ir::SlideElement {
            text: Some("Hello".to_string()),
            ..Default::default()
        };
        slide.elements.push(element);
        pres.slides.push(slide);
        let bytes = create_minimal_odp(&pres).unwrap();
        let content = read_entry(&bytes, "content.xml");
        assert!(content.contains("Hello"));
        assert!(content.contains("draw:page"));
    }
}
