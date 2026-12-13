// SPDX-License-Identifier: MIT OR Apache-2.0
//! adapters-odf: shared ODF `styles.xml` parsing (W6.3).
//!
//! Extracted from `odt.rs` so the odt/ods/odp readers share one parse path
//! (no duplication). Surfaces:
//!
//! * [`parse_styles`] — `styles.xml` bytes → name-keyed [`OdfStyle`] map
//!   (name, family, bold, italic, font name/size, underline, strikethrough,
//!   color);
//! * [`style_resolution`] — fold the map into a [`StyleResolution`]: ODF
//!   families `paragraph` land in `para_styles`, `text`/`character` in
//!   `char_styles`; other families (`table-cell`, `table-column`,
//!   `presentation`, `graphic`, …) carry no text-style resolution and are
//!   skipped (INV-2 honesty — never advertise what is not parsed);
//! * [`style_defs`] — map the same table onto [`StyleDef`] entries for
//!   `Document.styles`;
//! * [`package_style_resolution`] — best-effort whole-package convenience
//!   (find `styles.xml`, parse, fold); `None` when nothing resolves, so the
//!   CLI `--styles` gate stays quiet for documents without text styles.

use gp_core::ir::{ResolvedStyle, RunPropDef, StyleDef, StyleResolution};
use std::collections::BTreeMap;

use super::manifest::OdfPackage;
use super::xml::{parse_xml, TagName, XmlNode};

pub const NS_STYLE: &str = "urn:oasis:names:tc:opendocument:xmlns:style:1.0";

// ===========================================================================
// Style definitions
// ===========================================================================

/// A style definition parsed from ODF `styles.xml`.
#[derive(Debug, Clone, Default)]
pub struct OdfStyle {
    pub name: String,
    pub family: String,
    pub bold: bool,
    pub italic: bool,
    pub font_name: Option<String>,
    pub font_size_pt: Option<f64>,
    pub underline: bool,
    pub strikethrough: bool,
    /// `fo:color` normalized to uppercase hex without `#` (see
    /// [`normalize_color`]); `None` when absent or not parseable.
    pub color: Option<String>,
}

/// Parse `styles.xml` bytes into a name-keyed style map. Best-effort: parse
/// errors yield an empty map.
pub fn parse_styles(styles_data: &[u8]) -> BTreeMap<String, OdfStyle> {
    let mut map: BTreeMap<String, OdfStyle> = BTreeMap::new();
    let Ok(xml_doc) = parse_xml(styles_data) else {
        return map;
    };
    if let XmlNode::Element { children, .. } = &xml_doc.root {
        for child in children {
            walk_styles(child, &mut map);
        }
    }
    map
}

fn walk_styles(node: &XmlNode, map: &mut BTreeMap<String, OdfStyle>) {
    if let XmlNode::Element {
        name,
        attributes,
        children,
        ..
    } = node
    {
        if is_local(name, "style") {
            if let Some(style_name) = get_ns_attr(attributes, "name") {
                let mut style = OdfStyle {
                    name: style_name.to_string(),
                    family: "text".to_string(),
                    ..Default::default()
                };
                if let Some(family) = get_ns_attr(attributes, "family") {
                    style.family = family.to_string();
                }
                for sc in children {
                    if is_style_elem(sc, "text-properties") {
                        parse_text_properties(sc, &mut style);
                    }
                }
                map.insert(style_name.to_string(), style);
            }
        }
        if let XmlNode::Element { children: gc, .. } = node {
            for child in gc {
                walk_styles(child, map);
            }
        }
    }
}

fn parse_text_properties(node: &XmlNode, style: &mut OdfStyle) {
    if let XmlNode::Element {
        attributes,
        children,
        ..
    } = node
    {
        if let Some(val) = get_ns_attr(attributes, "font-weight") {
            style.bold = val == "bold" || val == "700" || val == "800" || val == "900";
        }
        if let Some(val) = get_ns_attr(attributes, "font-style") {
            style.italic = val == "italic" || val == "oblique";
        }
        if let Some(val) = get_ns_attr(attributes, "font-size") {
            style.font_size_pt = parse_font_size(val);
        }
        if let Some(val) = get_ns_attr(attributes, "font-name") {
            style.font_name = Some(val.to_string());
        }
        if let Some(val) = get_ns_attr(attributes, "color") {
            style.color = normalize_color(val);
        }
        for child in children {
            if is_style_elem(child, "text-properties") {
                parse_text_properties(child, style);
            }
        }
    }
}

/// Parse an XSL-FO font size into points.
pub fn parse_font_size(val: &str) -> Option<f64> {
    let val = val.trim();
    if let Some(s) = val.strip_suffix("pt") {
        return s.trim().parse().ok();
    }
    if let Some(s) = val.strip_suffix("mm") {
        if let Ok(mm) = s.trim().parse::<f64>() {
            return Some(mm / 25.4 * 72.0);
        }
    }
    if let Some(s) = val.strip_suffix("cm") {
        if let Ok(cm) = s.trim().parse::<f64>() {
            return Some(cm / 2.54 * 72.0);
        }
    }
    if let Some(s) = val.strip_suffix("in") {
        if let Ok(inches) = s.trim().parse::<f64>() {
            return Some(inches * 72.0);
        }
    }
    val.parse().ok()
}

/// Normalize an XSL-FO color value to uppercase hex without `#`.
///
/// Accepted forms:
/// * `#RGB` / `#RRGGBB` (case-insensitive; `#RGB` nibbles are doubled);
/// * a small set of CSS named colors: black, white, red, green, blue,
///   yellow, cyan, magenta, gray/grey, silver, orange, purple, brown, pink.
///
/// Everything else (`rgb(...)` functions, system colors, unknown names)
/// yields `None` — the style then carries no color (INV-2 honesty: never
/// advertise what is not parsed).
pub fn normalize_color(val: &str) -> Option<String> {
    let v = val.trim();
    if let Some(hex) = v.strip_prefix('#') {
        if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hex.to_ascii_uppercase());
        }
        if hex.len() == 3 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            let mut out = String::with_capacity(6);
            for c in hex.chars() {
                out.push(c);
                out.push(c);
            }
            return Some(out.to_ascii_uppercase());
        }
        return None;
    }
    let named = match v.to_ascii_lowercase().as_str() {
        "black" => "000000",
        "white" => "FFFFFF",
        "red" => "FF0000",
        "green" => "008000",
        "blue" => "0000FF",
        "yellow" => "FFFF00",
        "cyan" => "00FFFF",
        "magenta" => "FF00FF",
        "gray" | "grey" => "808080",
        "silver" => "C0C0C0",
        "orange" => "FFA500",
        "purple" => "800080",
        "brown" => "A52A2A",
        "pink" => "FFC0CB",
        _ => return None,
    };
    Some(named.to_string())
}

// ===========================================================================
// Folding into gp-core IR style types
// ===========================================================================

/// Fold a parsed ODF style table into a [`StyleResolution`].
///
/// Family mapping: `paragraph` → `para_styles`; `text` and `character` →
/// `char_styles`; any other family is skipped (it carries no text-style
/// resolution — see module docs). `bold`/`italic` are recorded as
/// `Some(bool)` per the style's own properties; `font_name` →
/// `font_family`; `font_size_pt` passes through; `color` carries the
/// normalized `fo:color`. `fill_color`/`line_color` stay `None` (ODF stores
/// those on `fo:background-color`/border properties, which this parser does
/// not read).
pub fn style_resolution(map: &BTreeMap<String, OdfStyle>) -> StyleResolution {
    let mut resolution = StyleResolution::default();
    for (name, style) in map {
        let resolved = ResolvedStyle {
            font_family: style.font_name.clone(),
            font_size_pt: style.font_size_pt,
            bold: Some(style.bold),
            italic: Some(style.italic),
            color: style.color.clone(),
            fill_color: None,
            line_color: None,
        };
        match style.family.as_str() {
            "paragraph" => {
                resolution.para_styles.insert(name.clone(), resolved);
            }
            "text" | "character" => {
                resolution.char_styles.insert(name.clone(), resolved);
            }
            _ => {}
        }
    }
    resolution
}

/// Map a parsed ODF style table onto [`StyleDef`] entries for
/// `Document.styles`.
///
/// `style_id`/`name` carry the ODF style name and `style_type` the raw ODF
/// family string. `run_props` is attached only when the style carries at
/// least one recognized text property, and `bold`/`italic`/`underline` are
/// recorded as `Some(true)` only when actually set: an absent `fo:font-weight`
/// does not prove non-bold once ODF inheritance is considered (INV-2
/// honesty). `para_props` stays `None` (this parser reads no paragraph-level
/// properties) and `strikethrough` has no `RunPropDef` counterpart (dropped).
pub fn style_defs(map: &BTreeMap<String, OdfStyle>) -> BTreeMap<String, StyleDef> {
    let mut defs: BTreeMap<String, StyleDef> = BTreeMap::new();
    for (name, style) in map {
        let run_props = RunPropDef {
            font: style.font_name.clone(),
            font_size: style.font_size_pt,
            bold: if style.bold { Some(true) } else { None },
            italic: if style.italic { Some(true) } else { None },
            underline: if style.underline { Some(true) } else { None },
            color: style.color.clone(),
            ..Default::default()
        };
        let has_any_text_prop = run_props.font.is_some()
            || run_props.font_size.is_some()
            || run_props.bold.is_some()
            || run_props.italic.is_some()
            || run_props.underline.is_some()
            || run_props.color.is_some();
        defs.insert(
            name.clone(),
            StyleDef {
                style_id: name.clone(),
                name: Some(name.clone()),
                style_type: Some(style.family.clone()),
                run_props: if has_any_text_prop {
                    Some(Box::new(run_props))
                } else {
                    None
                },
                ..Default::default()
            },
        );
    }
    defs
}

/// Best-effort package-level style resolution: find `styles.xml`, parse,
/// fold. Returns `None` when the part is missing or no style resolves into
/// `para_styles`/`char_styles` (the CLI `--styles` gate then stays quiet).
pub fn package_style_resolution(package: &OdfPackage) -> Option<StyleResolution> {
    let part = package.parts.iter().find(|p| p.path == "styles.xml")?;
    let map = parse_styles(&part.data);
    let resolution = style_resolution(&map);
    if resolution.para_styles.is_empty() && resolution.char_styles.is_empty() {
        return None;
    }
    Some(resolution)
}

// ===========================================================================
// Name/attribute helpers (crate convention: small per-module helpers)
// ===========================================================================

fn is_local(name: &TagName, local: &str) -> bool {
    name.local_name == local
}

fn is_style_elem(node: &XmlNode, local: &str) -> bool {
    matches!(node, XmlNode::Element { name, .. }
        if name.local_name == local && name.prefix.as_deref() == Some("style"))
}

fn get_ns_attr<'a>(attributes: &'a BTreeMap<TagName, String>, local: &str) -> Option<&'a str> {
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

    const STYLES_XML: &str = r##"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="GP Head" style:family="paragraph"><style:text-properties fo:font-weight="bold" fo:font-size="16pt" fo:font-name="Inter" fo:color="#ff0000"/></style:style><style:style style:name="GP Char" style:family="character"><style:text-properties fo:font-style="italic"/></style:style><style:style style:name="GP Text" style:family="text"><style:text-properties fo:font-size="12pt"/></style:style><style:style style:name="GP Cell" style:family="table-cell"><style:text-properties fo:font-weight="bold"/></style:style></office:styles></office:document-styles>"##;

    #[test]
    fn test_parse_styles_families_and_props() {
        let map = parse_styles(STYLES_XML.as_bytes());
        assert_eq!(map.len(), 4);
        let head = &map["GP Head"];
        assert_eq!(head.family, "paragraph");
        assert!(head.bold);
        assert_eq!(head.font_size_pt, Some(16.0));
        assert_eq!(head.font_name.as_deref(), Some("Inter"));
        assert_eq!(head.color.as_deref(), Some("FF0000"));
        assert!(map["GP Char"].italic);
        assert_eq!(map["GP Cell"].family, "table-cell");
    }

    #[test]
    fn test_style_resolution_family_mapping() {
        let map = parse_styles(STYLES_XML.as_bytes());
        let res = style_resolution(&map);
        assert_eq!(res.para_styles.len(), 1, "paragraph family only");
        assert!(res.para_styles.contains_key("GP Head"));
        assert_eq!(res.char_styles.len(), 2, "text + character families");
        assert!(res.char_styles.contains_key("GP Char"));
        assert!(res.char_styles.contains_key("GP Text"));
        assert!(
            !res.para_styles.contains_key("GP Cell"),
            "table-cell family must not resolve into para styles"
        );
        let head = &res.para_styles["GP Head"];
        assert_eq!(head.bold, Some(true));
        assert_eq!(head.font_size_pt, Some(16.0));
        assert_eq!(head.font_family.as_deref(), Some("Inter"));
        assert_eq!(head.color.as_deref(), Some("FF0000"));
        assert_eq!(head.fill_color, None);
    }

    #[test]
    fn test_style_defs_mapping() {
        let map = parse_styles(STYLES_XML.as_bytes());
        let defs = style_defs(&map);
        assert_eq!(defs.len(), 4);
        let head = &defs["GP Head"];
        assert_eq!(head.style_id, "GP Head");
        assert_eq!(head.name.as_deref(), Some("GP Head"));
        assert_eq!(head.style_type.as_deref(), Some("paragraph"));
        let rp = head.run_props.as_ref().expect("text props present");
        assert_eq!(rp.bold, Some(true));
        assert_eq!(rp.font_size, Some(16.0));
        assert_eq!(rp.font.as_deref(), Some("Inter"));
        assert_eq!(rp.color.as_deref(), Some("FF0000"));
        // A style with no text-properties at all gets no run_props.
        let empty = parse_styles(
            r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"><office:styles><style:style style:name="Bare" style:family="paragraph"/></office:styles></office:document-styles>"#.as_bytes(),
        );
        let bare = style_defs(&empty);
        assert!(bare["Bare"].run_props.is_none());
        // bold=false is recorded as None (absent fo:font-weight does not
        // prove non-bold under ODF inheritance).
        let txt = &defs["GP Text"];
        let rp = txt.run_props.as_ref().expect("font-size present");
        assert_eq!(rp.bold, None);
        assert_eq!(rp.font_size, Some(12.0));
    }

    #[test]
    fn test_normalize_color() {
        assert_eq!(normalize_color("#FF0000").as_deref(), Some("FF0000"));
        assert_eq!(normalize_color("#ff0000").as_deref(), Some("FF0000"));
        assert_eq!(normalize_color("#F00").as_deref(), Some("FF0000"));
        assert_eq!(normalize_color("red").as_deref(), Some("FF0000"));
        assert_eq!(normalize_color("  Grey ").as_deref(), Some("808080"));
        assert_eq!(normalize_color("rgb(1,2,3)"), None);
        assert_eq!(normalize_color("#GGGGGG"), None);
        assert_eq!(normalize_color("chartreuse"), None);
        assert_eq!(normalize_color(""), None);
    }

    #[test]
    fn test_parse_font_size() {
        assert_eq!(parse_font_size("12pt"), Some(12.0));
        assert_eq!(parse_font_size(" 14pt "), Some(14.0));
        assert_eq!(parse_font_size("1in"), Some(72.0));
        assert_eq!(parse_font_size("12"), Some(12.0));
        let mm_val = parse_font_size("25mm").unwrap();
        assert!(mm_val > 70.0 && mm_val < 72.0, "25mm = {}pt", mm_val);
    }

    #[test]
    fn test_package_style_resolution_missing_part() {
        let pkg = super::super::manifest::OdfPackage {
            parts: vec![],
            manifest: None,
            diagnostics: vec![],
        };
        assert!(package_style_resolution(&pkg).is_none());
    }

    #[test]
    fn test_package_style_resolution_none_when_no_text_styles() {
        let styles = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0"><office:styles><style:style style:name="GP Col" style:family="table-column"/></office:styles></office:document-styles>"#;
        let pkg = super::super::manifest::OdfPackage {
            parts: vec![super::super::manifest::OdfPart {
                path: "styles.xml".to_string(),
                content_type: "text/xml".to_string(),
                data: styles.as_bytes().to_vec(),
            }],
            manifest: None,
            diagnostics: vec![],
        };
        assert!(
            package_style_resolution(&pkg).is_none(),
            "non-text families must not produce a resolution"
        );
    }
}
