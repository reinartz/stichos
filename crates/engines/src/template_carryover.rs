// SPDX-License-Identifier: MIT OR Apache-2.0
//! V2 template carry-over for pptx creation (Wave A / A3).
//!
//! `create --template design.pptx` must produce a package whose slide master,
//! slide layouts, theme and everything they reference come from the template —
//! byte-identical, with their relationship parts carried over verbatim so the
//! template's internal wiring (master → N layouts → theme → fonts/media) stays
//! intact.  The previous implementation swapped three part bytes while leaving
//! the generated rels in place, which produced a package whose master
//! `sldLayoutIdLst` referenced relationship ids that did not resolve —
//! python-pptx crashed on master-layout iteration while `stichos validate`
//! (target-level only) stayed green.
//!
//! This module performs an honest closure carry-over:
//!
//! 1. Find the template's first slide master via `ppt/_rels/presentation.xml.rels`.
//! 2. BFS the relationship closure from that master (layouts, theme, embedded
//!    fonts, media and every `.rels` part on the way).  A dangling template
//!    relationship is refused — never silently dropped.
//! 3. Carry `ppt/tableStyles.xml` explicitly when the template presentation
//!    references one (G3/P4): table styles hang off the PRESENTATION part's
//!    rels — outside the master BFS closure — so they are picked up here,
//!    with their own `.rels` carried when present (internal targets are
//!    checked against the merged package; dangling ones refuse).
//! 4. Delete the generated master/layout/theme parts and add the closure.
//! 5. Rewire the generated `presentation.xml.rels` master target and each
//!    generated slide's layout target to the carried-over template parts
//!    (first layout resolved via the master's `sldLayoutIdLst`, falling back
//!    to the first slideLayout relationship), and add the tableStyles
//!    relationship to the merged presentation rels when carried.
//! 6. Rebuild `[Content_Types].xml` so every carried-over part is covered.
//! 7. Validate the merged package natively; refuse with ENG-E-034 on any error.
//!
//! Known limitation: the generated `sldSz` (slide canvas size) is kept, since
//! created slide geometry is computed from the IR; the template contributes
//! design (master/layouts/theme), not canvas dimensions.

use gp_core::diagnostics::Diagnostic;
use gp_core::diagnostics::Severity;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};

/// Apply the pptx template carry-over with full relationship closure.
///
/// See the module doc comment for the algorithm.  Refuses with ENG-E-034 when
/// the template cannot be carried over honestly (no master, master without
/// layouts, dangling template relationships, missing content types, or a
/// merged package that fails native validation).
pub fn apply_pptx_template_carryover(
    output: &[u8],
    template: &[u8],
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let tpl = read_zip_map(template, "template")?;
    let mut entries: Vec<(String, Vec<u8>)> = read_zip_map(output, "created package")?
        .into_iter()
        .collect();

    // 1. Template's first slide master, via the template presentation rels.
    let pres_rels_name = "ppt/_rels/presentation.xml.rels";
    let Some(tpl_pres_rels) = tpl.get(pres_rels_name) else {
        return Err(vec![eng_err(
            "template presentation has no relationships part (ppt/_rels/presentation.xml.rels)",
        )]);
    };
    let tpl_pres_rels_xml = String::from_utf8_lossy(tpl_pres_rels).to_string();
    let mut masters: Vec<String> = parse_rels_lenient(&tpl_pres_rels_xml)
        .iter()
        .filter(|r| !r.external && r.rel_type.ends_with("/slideMaster"))
        .map(|r| resolve_target("ppt/presentation.xml", &r.target))
        .collect();
    masters.sort();
    masters.dedup();
    let Some(master) = masters.first().cloned() else {
        return Err(vec![eng_err(
            "template presentation references no slideMaster part",
        )]);
    };
    if !tpl.contains_key(&master) {
        return Err(vec![eng_err(format!(
            "template slide master part {master} listed in the presentation relationships is missing"
        ))]);
    }

    // 1b. tableStyles (G3/P4): the template presentation may reference
    // ppt/tableStyles.xml — it hangs off the PRESENTATION part's rels, outside
    // the master BFS closure, so find it here and carry it explicitly (step
    // 2b).  A dangling tableStyles relationship refuses (same honesty policy
    // as the BFS); an EXTERNAL one is skipped — there is nothing to carry.
    let table_styles = find_table_styles_part(&tpl, &tpl_pres_rels_xml)?;

    // 2. BFS the relationship closure from the master.
    let mut closure: BTreeSet<String> = BTreeSet::new();
    let mut queue = vec![master.clone()];
    while let Some(part) = queue.pop() {
        if !closure.insert(part.clone()) {
            continue;
        }
        let rels_name = rels_name_for(&part);
        let Some(rels_bytes) = tpl.get(&rels_name) else {
            continue; // parts without rels (e.g. plain themes) are fine
        };
        closure.insert(rels_name);
        let rels_xml = String::from_utf8_lossy(rels_bytes).to_string();
        for r in parse_rels_lenient(&rels_xml) {
            if r.external {
                continue;
            }
            let resolved = resolve_target(&part, &r.target);
            if resolved.ends_with(".rels") {
                continue;
            }
            // Never pull in the template's own slides or presentation part —
            // the created package keeps its own.
            if resolved.starts_with("ppt/slides/") || resolved == "ppt/presentation.xml" {
                continue;
            }
            if !tpl.contains_key(&resolved) {
                return Err(vec![eng_err(format!(
                    "template relationship {} of {part} targets missing part {resolved}",
                    r.id
                ))]);
            }
            queue.push(resolved);
        }
    }

    // 2b. Add the carried tableStyles part (and its rels, when present) to
    // the closure so steps 4/6 treat it like any other carried part.
    if let Some(ts) = &table_styles {
        closure.insert(ts.clone());
        let ts_rels = rels_name_for(ts);
        if tpl.contains_key(&ts_rels) {
            closure.insert(ts_rels);
        }
    }

    // 3. First layout of the carried-over master (sldLayoutIdLst order first).
    let master_xml =
        String::from_utf8_lossy(tpl.get(&master).expect("master checked above")).to_string();
    let master_rels_xml = tpl
        .get(&rels_name_for(&master))
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    let master_rels = parse_rels_lenient(&master_rels_xml);
    let first_layout = first_sld_layout_id(&master_xml)
        .and_then(|rid| {
            master_rels
                .iter()
                .find(|r| r.id == rid)
                .map(|r| resolve_target(&master, &r.target))
        })
        .or_else(|| {
            master_rels
                .iter()
                .find(|r| !r.external && r.rel_type.ends_with("/slideLayout"))
                .map(|r| resolve_target(&master, &r.target))
        })
        .ok_or_else(|| {
            vec![eng_err(format!(
                "template slide master {master} references no slide layout — created slides would have nothing to attach to"
            ))]
        })?;

    // 4. Delete generated master/layout/theme parts; add the closure.
    let removed: Vec<String> = entries
        .iter()
        .map(|(n, _)| n.clone())
        .filter(|n| {
            n.starts_with("ppt/slideMasters/")
                || n.starts_with("ppt/slideLayouts/")
                || n == "ppt/theme/theme1.xml"
        })
        .collect();
    entries.retain(|(n, _)| !removed.contains(n));
    for part in &closure {
        let data = tpl
            .get(part)
            .expect("closure parts exist in template")
            .clone();
        entries.retain(|(n, _)| n != part);
        entries.push((part.clone(), data));
    }

    // 4b. The carried tableStyles' own rels must resolve inside the merged
    // package (same honesty policy as the BFS: refuse, never silently drop).
    if let Some(ts) = &table_styles {
        if let Some(rels_bytes) = tpl.get(&rels_name_for(ts)) {
            let rels_xml = String::from_utf8_lossy(rels_bytes).to_string();
            for r in parse_rels_lenient(&rels_xml) {
                if r.external || r.target.ends_with(".rels") {
                    continue;
                }
                let resolved = resolve_target(ts, &r.target);
                let present =
                    closure.contains(&resolved) || entries.iter().any(|(n, _)| n == &resolved);
                if !present {
                    return Err(vec![eng_err(format!(
                        "template tableStyles relationship {} of {ts} targets {resolved}, which the merged package does not carry",
                        r.id
                    ))]);
                }
            }
        }
    }

    // 5. Rewire generated presentation rels (master) and slide rels (layout).
    let pres_rels_target = relative_target("ppt/presentation.xml", &master);
    let slide_layout_target = relative_target("ppt/slides/slide1.xml", &first_layout);
    let mut saw_pres_rels = false;
    for (name, data) in entries.iter_mut() {
        if name == pres_rels_name {
            saw_pres_rels = true;
            let xml = String::from_utf8_lossy(data).to_string();
            let mut xml = replace_rel_target(&xml, "/slideMaster", &pres_rels_target);
            // The carried tableStyles gets a fresh relationship on the merged
            // presentation part (step 1b/2b) — the created package's rels were
            // rebuilt fresh and never carried a tableStyles rel.
            if let Some(ts) = &table_styles {
                let rid = next_rel_id(&xml);
                let target = relative_target("ppt/presentation.xml", ts);
                xml = xml.replacen(
                    "</Relationships>",
                    &format!(
                        "<Relationship Id=\"{rid}\" Type=\"{REL_TABLE_STYLES}\" Target=\"{target}\"/></Relationships>"
                    ),
                    1,
                );
            }
            *data = xml.into_bytes();
        } else if name.starts_with("ppt/slides/_rels/") && name.ends_with(".rels") {
            let xml = String::from_utf8_lossy(data).to_string();
            *data = replace_rel_target(&xml, "/slideLayout", &slide_layout_target).into_bytes();
        }
    }
    if !saw_pres_rels {
        return Err(vec![eng_err(
            "created package has no ppt/_rels/presentation.xml.rels part",
        )]);
    }

    // 6. Rebuild [Content_Types].xml over the merged part set.
    let tpl_ct_xml = tpl
        .get("[Content_Types].xml")
        .map(|b| String::from_utf8_lossy(b).to_string())
        .unwrap_or_default();
    let tpl_ct = parse_ct(&tpl_ct_xml);
    let Some(ct_idx) = entries.iter().position(|(n, _)| n == "[Content_Types].xml") else {
        return Err(vec![eng_err(
            "created package has no [Content_Types].xml part",
        )]);
    };
    let mut out_ct = parse_ct(&String::from_utf8_lossy(&entries[ct_idx].1));
    out_ct.overrides.retain(|(part, _)| !removed.contains(part));
    for part in &closure {
        if part.ends_with(".rels") {
            continue; // rels are covered by the Default extension entry
        }
        if out_ct.overrides.iter().any(|(p, _)| p == part) {
            continue;
        }
        let content_type = tpl_ct
            .overrides
            .iter()
            .find(|(p, _)| p == part)
            .map(|(_, c)| c.clone())
            .or_else(|| {
                let ext = part.rsplit('.').next()?;
                tpl_ct
                    .defaults
                    .iter()
                    .find(|(e, _)| e == ext)
                    .map(|(_, c)| c.clone())
            })
            .ok_or_else(|| {
                vec![eng_err(format!(
                    "template gives no content type for carried-over part {part}"
                ))]
            })?;
        out_ct.overrides.push((part.clone(), content_type));
    }
    let mut ct_xml = String::from(
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
    );
    for (ext, ct) in &out_ct.defaults {
        ct_xml.push_str(&format!(
            "<Default Extension=\"{ext}\" ContentType=\"{ct}\"/>"
        ));
    }
    for (part, ct) in &out_ct.overrides {
        ct_xml.push_str(&format!(
            "<Override PartName=\"/{part}\" ContentType=\"{ct}\"/>"
        ));
    }
    ct_xml.push_str("</Types>");
    entries[ct_idx].1 = ct_xml.into_bytes();

    // 7. Re-zip and validate the merged package natively.
    let merged = rebuild_zip(&entries)?;
    let diags = adapters_ooxml::opc_validate::validate_package_bytes(&merged);
    let errors: Vec<Diagnostic> = diags
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    if !errors.is_empty() {
        let summary = errors
            .iter()
            .map(|d| d.code.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let mut result = vec![eng_err(format!(
            "merged template package failed native validation ({summary})"
        ))];
        result.extend(errors);
        return Err(result);
    }
    Ok(merged)
}

fn eng_err(message: impl Into<String>) -> Diagnostic {
    Diagnostic::new("ENG-E-034", Severity::Error, message.into())
}

/// The tableStyles relationship type (officeDocument namespace).
const REL_TABLE_STYLES: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles";

/// The template's `tableStyles.xml` part URI, via the template presentation
/// rels (G3/P4).  `None` when the template references no tableStyles part.
/// A dangling tableStyles relationship is refused (never silently dropped);
/// external ones are skipped — there is nothing to carry.
fn find_table_styles_part(
    tpl: &BTreeMap<String, Vec<u8>>,
    pres_rels_xml: &str,
) -> Result<Option<String>, Vec<Diagnostic>> {
    let mut found: Option<String> = None;
    for r in parse_rels_lenient(pres_rels_xml) {
        if r.external || !r.rel_type.ends_with("/tableStyles") {
            continue;
        }
        let resolved = resolve_target("ppt/presentation.xml", &r.target);
        if !tpl.contains_key(&resolved) {
            return Err(vec![eng_err(format!(
                "template relationship {} of ppt/presentation.xml targets missing part {resolved}",
                r.id
            ))]);
        }
        if found.is_none() {
            found = Some(resolved);
        }
    }
    Ok(found)
}

/// The next free `rIdN` for a `.rels` document (max existing numeric suffix + 1).
fn next_rel_id(rels_xml: &str) -> String {
    let mut max_n = 0u32;
    for r in parse_rels_lenient(rels_xml) {
        if let Some(n) = r.id.strip_prefix("rId").and_then(|s| s.parse::<u32>().ok()) {
            max_n = max_n.max(n);
        }
    }
    format!("rId{}", max_n + 1)
}

/// Read every file entry of a ZIP/OPC package into a name → bytes map.
fn read_zip_map(bytes: &[u8], what: &str) -> Result<BTreeMap<String, Vec<u8>>, Vec<Diagnostic>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-009",
            Severity::Error,
            format!("{what} is not a valid ZIP/OPC package: {e}"),
        )]
    })?;
    let mut map = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("{what} ZIP entry error: {e}"),
            )]
        })?;
        let name = entry.name().to_string();
        if name.ends_with('/') {
            continue; // directory entries carry no content
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("{what} part read error ({name}): {e}"),
            )]
        })?;
        map.insert(name, data);
    }
    Ok(map)
}

fn rebuild_zip(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let mut zip_writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts: zip::write::FileOptions<'static, ()> =
        zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zip_writer.start_file(name.as_str(), opts).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("template merge write error: {e}"),
            )]
        })?;
        zip_writer.write_all(data).map_err(|e| {
            vec![Diagnostic::new(
                "ENG-E-009",
                Severity::Error,
                format!("template merge write error ({name}): {e}"),
            )]
        })?;
    }
    let cursor = zip_writer.finish().map_err(|e| {
        vec![Diagnostic::new(
            "ENG-E-009",
            Severity::Error,
            format!("template merge finish error: {e}"),
        )]
    })?;
    Ok(cursor.into_inner())
}

/// One `<Relationship>` entry from a `.rels` part (lenient parse).
#[derive(Debug, Clone)]
struct RelEntry {
    id: String,
    rel_type: String,
    target: String,
    external: bool,
}

/// Parse a `.rels` document leniently (attribute order and self-closing form
/// are not assumed).  Malformed entries without Id/Target are skipped.
fn parse_rels_lenient(xml: &str) -> Vec<RelEntry> {
    let mut out = Vec::new();
    for chunk in xml.split("<Relationship").skip(1) {
        let tag = chunk.split('>').next().unwrap_or(chunk);
        let (Some(id), Some(target)) = (attr_of(tag, "Id"), attr_of(tag, "Target")) else {
            continue;
        };
        let rel_type = attr_of(tag, "Type").unwrap_or_default();
        let target_mode = attr_of(tag, "TargetMode").unwrap_or_default();
        out.push(RelEntry {
            id,
            rel_type,
            target,
            external: target_mode.eq_ignore_ascii_case("External"),
        });
    }
    out
}

/// Extract the value of `name="..."` from the first occurrence in `chunk`.
fn attr_of(chunk: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let idx = chunk.find(&needle)?;
    let rest = &chunk[idx + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// The `.rels` part name for a given part (OPC part 2 §9.3 convention).
fn rels_name_for(part: &str) -> String {
    match part.rfind('/') {
        Some(i) => format!("{}/_rels/{}.rels", &part[..i], &part[i + 1..]),
        None => format!("_rels/{part}.rels"),
    }
}

/// Resolve a relationship target against the directory of `base_part`.
fn resolve_target(base_part: &str, target: &str) -> String {
    let mut comps: Vec<&str> = Vec::new();
    if let Some(i) = base_part.rfind('/') {
        comps.extend(base_part[..i].split('/'));
    }
    for c in target.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                comps.pop();
            }
            other => comps.push(other),
        }
    }
    comps.join("/")
}

/// Compute the relationship target for `to_part` as seen from `from_part`.
fn relative_target(from_part: &str, to_part: &str) -> String {
    let from_dir: Vec<&str> = match from_part.rfind('/') {
        Some(i) => from_part[..i].split('/').collect(),
        None => Vec::new(),
    };
    let to_comps: Vec<&str> = to_part.split('/').collect();
    let mut common = 0;
    while common < from_dir.len()
        && common + 1 < to_comps.len()
        && from_dir[common] == to_comps[common]
    {
        common += 1;
    }
    let mut out: Vec<String> = (common..from_dir.len()).map(|_| "..".to_string()).collect();
    out.extend(to_comps[common..].iter().map(|s| s.to_string()));
    out.join("/")
}

/// Rewrite the `Target` of every relationship whose `Type` ends with
/// `type_suffix`; all other relationships are copied through untouched.
fn replace_rel_target(xml: &str, type_suffix: &str, new_target: &str) -> String {
    let mut out = String::with_capacity(xml.len() + 32);
    let mut rest = xml;
    while let Some(pos) = rest.find("<Relationship") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "<Relationship".len()..];
        let tag_end = after
            .find('>')
            .map(|e| pos + "<Relationship".len() + e + 1)
            .unwrap_or(rest.len());
        let tag = &rest[pos..tag_end];
        let rel_type = attr_of(&tag["<Relationship".len()..], "Type").unwrap_or_default();
        let rewritten = if rel_type.ends_with(type_suffix) {
            match tag.find("Target=\"") {
                Some(tpos) => {
                    let after_t = &tag[tpos + "Target=\"".len()..];
                    match after_t.find('"') {
                        Some(q) => format!(
                            "{}Target=\"{}\"{}",
                            &tag[..tpos],
                            new_target,
                            &after_t[q + 1..]
                        ),
                        None => tag.to_string(),
                    }
                }
                None => {
                    let core = tag.trim_end();
                    if let Some(stripped) = core.strip_suffix("/>") {
                        format!("{stripped} Target=\"{new_target}\"/>")
                    } else if let Some(stripped) = core.strip_suffix('>') {
                        format!("{stripped} Target=\"{new_target}\">")
                    } else {
                        tag.to_string()
                    }
                }
            }
        } else {
            tag.to_string()
        };
        out.push_str(&rewritten);
        rest = if tag_end >= rest.len() {
            ""
        } else {
            &rest[tag_end..]
        };
    }
    out.push_str(rest);
    out
}

/// Parsed `[Content_Types].xml`: default entries by extension plus override
/// entries by part name (overrides stored without the leading slash).
#[derive(Debug, Default)]
struct ContentTypes {
    defaults: Vec<(String, String)>,
    overrides: Vec<(String, String)>,
}

fn parse_ct(xml: &str) -> ContentTypes {
    let mut ct = ContentTypes::default();
    for chunk in xml.split("<Default").skip(1) {
        let tag = chunk.split('>').next().unwrap_or(chunk);
        if let (Some(e), Some(c)) = (attr_of(tag, "Extension"), attr_of(tag, "ContentType")) {
            ct.defaults.push((e, c));
        }
    }
    for chunk in xml.split("<Override").skip(1) {
        let tag = chunk.split('>').next().unwrap_or(chunk);
        if let (Some(p), Some(c)) = (attr_of(tag, "PartName"), attr_of(tag, "ContentType")) {
            ct.overrides
                .push((p.trim_start_matches('/').to_string(), c));
        }
    }
    ct
}

/// The `r:id` of the first `<p:sldLayoutId>` in the master's layout list.
fn first_sld_layout_id(master_xml: &str) -> Option<String> {
    let start = master_xml.find("<p:sldLayoutIdLst")?;
    let section = &master_xml[start..];
    let end = section.find("</p:sldLayoutIdLst>")?;
    let section = &section[..end];
    for chunk in section.split("<p:sldLayoutId ").skip(1) {
        let tag = chunk.split('>').next().unwrap_or(chunk);
        if let Some(id) = attr_of(tag, "r:id") {
            return Some(id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gp_core::ir::{ElementId, Presentation, Slide, IR_VERSION};

    fn corpus_blob(name: &str) -> Vec<u8> {
        std::fs::read(format!("../../corpus/blobs/{name}")).expect("corpus blob must exist")
    }

    fn test_presentation() -> Presentation {
        let content = String::from("carry-over test slide");
        Presentation {
            ir_version: IR_VERSION.to_string(),
            slides: vec![Slide {
                id: ElementId::derive("slide", &["slide:0"], &content),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn created_pptx() -> Vec<u8> {
        adapters_ooxml::create_pptx::create_minimal_pptx_with_properties(&test_presentation(), None)
            .expect("test presentation must create")
    }

    fn fake_template(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip_writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts: zip::write::FileOptions<'static, ()> =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in parts {
            zip_writer.start_file(*name, opts).unwrap();
            zip_writer.write_all(data).unwrap();
        }
        zip_writer.finish().unwrap().into_inner()
    }

    const CT_MIN: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/></Types>"#;

    const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const PML_NS: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
    const ODF_REL_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

    fn first_target(xml: &str, type_suffix: &str) -> String {
        parse_rels_lenient(xml)
            .into_iter()
            .find(|r| !r.external && r.rel_type.ends_with(type_suffix))
            .map(|r| r.target)
            .unwrap_or_else(|| panic!("no {type_suffix} relationship in:\n{xml}"))
    }

    #[test]
    fn test_carryover_corpus_template_structure() {
        let tpl = corpus_blob("cjk-text-pptx-001.pptx");
        let tpl_map = read_zip_map(&tpl, "template").unwrap();
        let out = created_pptx();
        let out_map = read_zip_map(&out, "created").unwrap();

        let merged = apply_pptx_template_carryover(&out, &tpl).expect("carry-over must succeed");

        // Native validation: no errors.
        let diags = adapters_ooxml::opc_validate::validate_package_bytes(&merged);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "merged package must validate cleanly: {:?}",
            errors
                .iter()
                .map(|d| (&d.code, &d.message))
                .collect::<Vec<_>>()
        );

        let map = read_zip_map(&merged, "merged").unwrap();

        // Template master/theme/layouts are byte-identical carry-overs.
        for name in ["ppt/slideMasters/slideMaster1.xml", "ppt/theme/theme1.xml"] {
            assert_eq!(
                map.get(name),
                tpl_map.get(name),
                "{name} must be carried over byte-identically"
            );
        }
        for i in 1..=11 {
            let name = format!("ppt/slideLayouts/slideLayout{i}.xml");
            assert_eq!(
                map.get(&name),
                tpl_map.get(&name),
                "template layout {i} must be carried over"
            );
        }

        // Generated content is preserved.
        for name in [
            "ppt/presentation.xml",
            "ppt/slides/slide1.xml",
            "docProps/core.xml",
        ] {
            assert_eq!(
                map.get(name),
                out_map.get(name),
                "{name} must survive the merge untouched"
            );
        }

        // Presentation rels master target resolves inside the merged package.
        let pres_rels =
            String::from_utf8_lossy(map.get("ppt/_rels/presentation.xml.rels").unwrap());
        let master_target = first_target(&pres_rels, "/slideMaster");
        let master_part = resolve_target("ppt/presentation.xml", &master_target);
        assert!(
            map.contains_key(&master_part),
            "master target {master_part} must exist"
        );

        // The slide layout target resolves inside the merged package.
        let slide_rels = String::from_utf8_lossy(
            map.get("ppt/slides/_rels/slide1.xml.rels")
                .expect("slide1 rels"),
        );
        let layout_target = first_target(&slide_rels, "/slideLayout");
        let layout_part = resolve_target("ppt/slides/slide1.xml", &layout_target);
        assert!(
            map.contains_key(&layout_part),
            "slide layout target {layout_part} must exist"
        );

        // Every internal relationship of the carried-over master resolves.
        let master_rels_name = rels_name_for(&master_part);
        let master_rels = String::from_utf8_lossy(map.get(&master_rels_name).expect("master rels"));
        for r in parse_rels_lenient(&master_rels) {
            if r.external {
                continue;
            }
            let t = resolve_target(&master_part, &r.target);
            assert!(
                map.contains_key(&t),
                "master relationship {} targets dangling part {t}",
                r.id
            );
        }

        // Every non-rels part is covered by the rebuilt content types.
        let ct = String::from_utf8_lossy(map.get("[Content_Types].xml").unwrap());
        let out_ct = parse_ct(&ct);
        for name in map.keys() {
            if name.ends_with(".rels") || name == "[Content_Types].xml" {
                continue;
            }
            let covered = out_ct.overrides.iter().any(|(p, _)| p == name)
                || name
                    .rsplit('.')
                    .next()
                    .and_then(|ext| out_ct.defaults.iter().find(|(e, _)| e == ext))
                    .is_some();
            assert!(covered, "part {name} has no content type coverage");
        }
    }

    #[test]
    fn test_carryover_first_layout_follows_sld_layout_id_lst() {
        // The slide rels must point at the master's FIRST layout (sldLayoutIdLst
        // order), not at whatever layout1.xml happens to be.
        let tpl = corpus_blob("cjk-text-pptx-001.pptx");
        let merged = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap();
        let map = read_zip_map(&merged, "merged").unwrap();

        let master_xml =
            String::from_utf8_lossy(map.get("ppt/slideMasters/slideMaster1.xml").unwrap());
        let expected_rid = first_sld_layout_id(&master_xml).expect("template master lists layouts");
        let master_rels = String::from_utf8_lossy(
            map.get("ppt/slideMasters/_rels/slideMaster1.xml.rels")
                .unwrap(),
        );
        let expected_part = parse_rels_lenient(&master_rels)
            .into_iter()
            .find(|r| r.id == expected_rid)
            .map(|r| resolve_target("ppt/slideMasters/slideMaster1.xml", &r.target))
            .expect("sldLayoutIdLst r:id must resolve in master rels");

        let slide_rels =
            String::from_utf8_lossy(map.get("ppt/slides/_rels/slide1.xml.rels").unwrap());
        let layout_part = resolve_target(
            "ppt/slides/slide1.xml",
            &first_target(&slide_rels, "/slideLayout"),
        );
        assert_eq!(
            layout_part, expected_part,
            "slides must attach to the master's first layout"
        );
    }

    // =======================================================================
    // G3/P4: tableStyles carry-over
    // =======================================================================

    const TS_BYTES: &[u8] =
        b"<a:tblStyleLst xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"/>";

    /// A minimal template carrying master + layout + tableStyles.xml, with an
    /// optional `ppt/_rels/tableStyles.xml.rels` (internal targets as
    /// (Id, Target) pairs).  The tableStyles rel hangs off the PRESENTATION
    /// rels (outside the master BFS closure) — the carry-over must pick it up
    /// explicitly.
    fn fake_template_with_table_styles(ts_rels: Option<&[(&str, &str)]>) -> Vec<u8> {
        let mut pres_rels = format!(
            "<Relationships xmlns=\"{RELS_NS}\">\
             <Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/>\
             <Relationship Id=\"rId2\" Type=\"{REL_TABLE_STYLES}\" Target=\"tableStyles.xml\"/>"
        );
        pres_rels.push_str("</Relationships>");
        let mut parts: Vec<(&str, Vec<u8>)> = vec![
            ("[Content_Types].xml", CT_MIN.to_vec()),
            (
                "ppt/presentation.xml",
                format!("<p:presentation xmlns:p=\"{PML_NS}\"/>").into_bytes(),
            ),
            ("ppt/_rels/presentation.xml.rels", pres_rels.into_bytes()),
            (
                "ppt/slideMasters/slideMaster1.xml",
                format!("<p:sldMaster xmlns:p=\"{PML_NS}\" xmlns:r=\"{ODF_REL_NS}\"><p:cSld/><p:sldLayoutIdLst><p:sldLayoutId id=\"268435456\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>").into_bytes(),
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                format!("<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/></Relationships>").into_bytes(),
            ),
            (
                "ppt/slideLayouts/slideLayout1.xml",
                format!("<p:sldLayout xmlns:p=\"{PML_NS}\"/>").into_bytes(),
            ),
            ("ppt/tableStyles.xml", TS_BYTES.to_vec()),
        ];
        if let Some(rels) = ts_rels {
            let mut xml = format!("<Relationships xmlns=\"{RELS_NS}\">");
            for (id, target) in rels {
                xml.push_str(&format!(
                    "<Relationship Id=\"{id}\" Type=\"{ODF_REL_NS}/theme\" Target=\"{target}\"/>"
                ));
            }
            xml.push_str("</Relationships>");
            parts.push(("ppt/_rels/tableStyles.xml.rels", xml.into_bytes()));
        }
        fake_template(
            &parts
                .iter()
                .map(|(n, d)| (*n, d.as_slice()))
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn test_carryover_carries_table_styles() {
        let tpl = fake_template_with_table_styles(None);
        let merged = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap();
        let map = read_zip_map(&merged, "merged").unwrap();

        // The part is carried byte-identically.
        assert_eq!(
            map.get("ppt/tableStyles.xml"),
            Some(&TS_BYTES.to_vec()),
            "tableStyles.xml must be carried byte-identically"
        );

        // The merged presentation rels carry a tableStyles relationship that
        // resolves to the carried part.
        let pres_rels =
            String::from_utf8_lossy(map.get("ppt/_rels/presentation.xml.rels").unwrap());
        let ts_rel = parse_rels_lenient(&pres_rels)
            .into_iter()
            .find(|r| r.rel_type.ends_with("/tableStyles"))
            .expect("merged presentation rels must carry a tableStyles relationship");
        let ts_part = resolve_target("ppt/presentation.xml", &ts_rel.target);
        assert_eq!(ts_part, "ppt/tableStyles.xml");
        assert!(map.contains_key(&ts_part), "tableStyles target must exist");

        // Content types cover the carried part.
        let ct = String::from_utf8_lossy(map.get("[Content_Types].xml").unwrap());
        assert!(
            ct.contains("/ppt/tableStyles.xml"),
            "CT must cover tableStyles: {ct}"
        );

        // The merged package validates cleanly.
        let diags = adapters_ooxml::opc_validate::validate_package_bytes(&merged);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "merged package must validate: {:?}",
            errors
        );
    }

    #[test]
    fn test_carryover_rejects_dangling_table_styles_rel() {
        // Presentation rels reference a tableStyles part that is missing.
        let tpl = fake_template(&[
            ("[Content_Types].xml", CT_MIN),
            ("ppt/presentation.xml", format!("<p:presentation xmlns:p=\"{PML_NS}\"/>").as_bytes()),
            (
                "ppt/_rels/presentation.xml.rels",
                format!("<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/><Relationship Id=\"rId2\" Type=\"{REL_TABLE_STYLES}\" Target=\"tableStyles.xml\"/></Relationships>").as_bytes(),
            ),
            (
                "ppt/slideMasters/slideMaster1.xml",
                format!("<p:sldMaster xmlns:p=\"{PML_NS}\" xmlns:r=\"{ODF_REL_NS}\"><p:cSld/><p:sldLayoutIdLst><p:sldLayoutId id=\"268435456\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>").as_bytes(),
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                format!("<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/></Relationships>").as_bytes(),
            ),
            (
                "ppt/slideLayouts/slideLayout1.xml",
                format!("<p:sldLayout xmlns:p=\"{PML_NS}\"/>").as_bytes(),
            ),
        ]);
        let err = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap_err();
        assert!(
            err.iter().any(|d| d.code == "ENG-E-034"),
            "dangling tableStyles rel must be refused, got: {:?}",
            err.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
        assert!(
            err[0].message.contains("tableStyles.xml"),
            "refusal should name the dangling target: {}",
            err[0].message
        );
    }

    #[test]
    fn test_carryover_rejects_table_styles_rel_to_uncarried_part() {
        // tableStyles.xml carries a rel to a part outside the merged closure
        // (e.g. a notesMaster the master BFS never reaches) — refuse rather
        // than emit a dangling relationship.
        let tpl =
            fake_template_with_table_styles(Some(&[("rId1", "../notesMasters/notesMaster1.xml")]));
        let err = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap_err();
        assert!(
            err.iter().any(|d| d.code == "ENG-E-034"),
            "tableStyles rel to an uncarried part must be refused, got: {:?}",
            err.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
        assert!(
            err[0].message.contains("notesMaster1.xml"),
            "refusal should name the uncarried target: {}",
            err[0].message
        );
    }

    #[test]
    fn test_carryover_corpus_carries_table_styles() {
        // The corpus template references ppt/tableStyles.xml from its
        // presentation rels (N7/P4 ground truth) — the merged deck must carry
        // it byte-identically with a resolving relationship.
        let tpl = corpus_blob("cjk-text-pptx-001.pptx");
        let tpl_map = read_zip_map(&tpl, "template").unwrap();
        let merged = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap();
        let map = read_zip_map(&merged, "merged").unwrap();

        assert_eq!(
            map.get("ppt/tableStyles.xml"),
            tpl_map.get("ppt/tableStyles.xml"),
            "corpus template tableStyles.xml must be carried byte-identically"
        );
        let pres_rels =
            String::from_utf8_lossy(map.get("ppt/_rels/presentation.xml.rels").unwrap());
        let ts_rel = parse_rels_lenient(&pres_rels)
            .into_iter()
            .find(|r| r.rel_type.ends_with("/tableStyles"))
            .expect("merged presentation rels must carry a tableStyles relationship");
        let ts_part = resolve_target("ppt/presentation.xml", &ts_rel.target);
        assert!(
            map.contains_key(&ts_part),
            "tableStyles target {ts_part} must exist in the merged package"
        );
    }

    #[test]
    fn test_carryover_rejects_template_without_master() {
        let tpl = fake_template(&[
            ("[Content_Types].xml", CT_MIN),
            (
                "ppt/presentation.xml",
                format!("<p:presentation xmlns:p=\"{PML_NS}\"/>").as_bytes(),
            ),
            (
                "ppt/_rels/presentation.xml.rels",
                format!("<Relationships xmlns=\"{RELS_NS}\"></Relationships>").as_bytes(),
            ),
        ]);
        let err = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap_err();
        assert!(
            err.iter().any(|d| d.code == "ENG-E-034"),
            "expected honest ENG-E-034 refusal, got: {:?}",
            err.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_carryover_rejects_master_without_layouts() {
        let tpl = fake_template(&[
            ("[Content_Types].xml", CT_MIN),
            ("ppt/presentation.xml", format!("<p:presentation xmlns:p=\"{PML_NS}\"/>").as_bytes()),
            (
                "ppt/_rels/presentation.xml.rels",
                format!(
                    "<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/></Relationships>"
                )
                .as_bytes(),
            ),
            (
                "ppt/slideMasters/slideMaster1.xml",
                format!("<p:sldMaster xmlns:p=\"{PML_NS}\" xmlns:r=\"{ODF_REL_NS}\"><p:cSld/></p:sldMaster>").as_bytes(),
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                format!("<Relationships xmlns=\"{RELS_NS}\"></Relationships>").as_bytes(),
            ),
        ]);
        let err = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap_err();
        assert!(
            err.iter().any(|d| d.code == "ENG-E-034"),
            "master without layouts must be refused, got: {:?}",
            err.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
        assert!(
            err[0].message.contains("no slide layout"),
            "refusal message should explain the missing layout: {}",
            err[0].message
        );
    }

    #[test]
    fn test_carryover_rejects_dangling_template_rel() {
        let tpl = fake_template(&[
            ("[Content_Types].xml", CT_MIN),
            ("ppt/presentation.xml", format!("<p:presentation xmlns:p=\"{PML_NS}\"/>").as_bytes()),
            (
                "ppt/_rels/presentation.xml.rels",
                format!(
                    "<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/></Relationships>"
                )
                .as_bytes(),
            ),
            (
                "ppt/slideMasters/slideMaster1.xml",
                format!("<p:sldMaster xmlns:p=\"{PML_NS}\" xmlns:r=\"{ODF_REL_NS}\"><p:cSld/><p:sldLayoutIdLst><p:sldLayoutId id=\"268435456\" r:id=\"rId1\"/></p:sldLayoutIdLst></p:sldMaster>").as_bytes(),
            ),
            (
                "ppt/slideMasters/_rels/slideMaster1.xml.rels",
                format!(
                    "<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideLayout\" Target=\"../slideLayouts/slideLayout99.xml\"/></Relationships>"
                )
                .as_bytes(),
            ),
        ]);
        let err = apply_pptx_template_carryover(&created_pptx(), &tpl).unwrap_err();
        assert!(
            err.iter().any(|d| d.code == "ENG-E-034"),
            "dangling template rel must be refused, got: {:?}",
            err.iter().map(|d| &d.code).collect::<Vec<_>>()
        );
        assert!(
            err[0].message.contains("slideLayout99.xml"),
            "refusal should name the dangling target: {}",
            err[0].message
        );
    }

    #[test]
    fn test_resolve_target_paths() {
        assert_eq!(
            resolve_target(
                "ppt/slideMasters/slideMaster1.xml",
                "../slideLayouts/slideLayout1.xml"
            ),
            "ppt/slideLayouts/slideLayout1.xml"
        );
        assert_eq!(
            resolve_target("ppt/slideMasters/slideMaster1.xml", "../theme/theme1.xml"),
            "ppt/theme/theme1.xml"
        );
        assert_eq!(
            resolve_target("ppt/presentation.xml", "slideMasters/slideMaster1.xml"),
            "ppt/slideMasters/slideMaster1.xml"
        );
        assert_eq!(
            resolve_target("ppt/slides/slide1.xml", "../../docProps/core.xml"),
            "docProps/core.xml"
        );
        // Over-popping at the root is tolerated (never panics).
        assert_eq!(resolve_target("a.xml", "../x.xml"), "x.xml");
    }

    #[test]
    fn test_relative_target_paths() {
        assert_eq!(
            relative_target("ppt/slides/slide1.xml", "ppt/slideLayouts/slideLayout1.xml"),
            "../slideLayouts/slideLayout1.xml"
        );
        assert_eq!(
            relative_target("ppt/presentation.xml", "ppt/slideMasters/slideMaster2.xml"),
            "slideMasters/slideMaster2.xml"
        );
        assert_eq!(
            relative_target("ppt/slides/slide1.xml", "ppt/theme/theme1.xml"),
            "../theme/theme1.xml"
        );
        assert_eq!(relative_target("a.xml", "ppt/x.xml"), "ppt/x.xml");
        assert_eq!(
            relative_target("ppt/slides/slide1.xml", "ppt/slides/slide2.xml"),
            "slide2.xml"
        );
    }

    #[test]
    fn test_rels_name_for() {
        assert_eq!(
            rels_name_for("ppt/slides/slide1.xml"),
            "ppt/slides/_rels/slide1.xml.rels"
        );
        assert_eq!(
            rels_name_for("ppt/slideMasters/slideMaster1.xml"),
            "ppt/slideMasters/_rels/slideMaster1.xml.rels"
        );
        assert_eq!(
            rels_name_for("presentation.xml"),
            "_rels/presentation.xml.rels"
        );
    }

    #[test]
    fn test_parse_rels_lenient_handles_external_and_order() {
        let xml = format!(
            "<Relationships xmlns=\"{RELS_NS}\"><Relationship TargetMode=\"External\" Target=\"https://example.com/x\" Type=\"{ODF_REL_NS}/hyperlink\" Id=\"rId9\"/><Relationship Id=\"rId1\" Target=\"../slideLayouts/slideLayout1.xml\" Type=\"{ODF_REL_NS}/slideLayout\"/></Relationships>"
        );
        let rels = parse_rels_lenient(&xml);
        assert_eq!(rels.len(), 2);
        assert!(rels[0].external);
        assert_eq!(rels[0].id, "rId9");
        assert!(!rels[1].external);
        assert_eq!(rels[1].target, "../slideLayouts/slideLayout1.xml");
    }

    #[test]
    fn test_replace_rel_target_only_touches_matching_type() {
        let xml = format!(
            "<Relationships xmlns=\"{RELS_NS}\"><Relationship Id=\"rId1\" Type=\"{ODF_REL_NS}/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/><Relationship Id=\"rId2\" Type=\"{ODF_REL_NS}/image\" Target=\"../media/image1.png\"/></Relationships>"
        );
        let out = replace_rel_target(&xml, "/slideLayout", "../slideLayouts/slideLayout7.xml");
        assert!(out.contains("Target=\"../slideLayouts/slideLayout7.xml\""));
        assert!(
            out.contains("Target=\"../media/image1.png\""),
            "image rel must be untouched"
        );
        assert!(!out.contains("slideLayout1.xml"));
    }

    #[test]
    fn test_parse_ct_round_trip() {
        let xml = "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/></Types>";
        let ct = parse_ct(xml);
        assert_eq!(ct.defaults.len(), 1);
        assert_eq!(ct.defaults[0].0, "rels");
        assert_eq!(ct.overrides.len(), 1);
        assert_eq!(ct.overrides[0].0, "ppt/slideMasters/slideMaster1.xml");
    }

    #[test]
    fn test_first_sld_layout_id_extraction() {
        let xml = format!(
            "<p:sldMaster xmlns:p=\"{PML_NS}\" xmlns:r=\"{ODF_REL_NS}\"><p:cSld/><p:sldLayoutIdLst><p:sldLayoutId id=\"268435456\" r:id=\"rId4\"/><p:sldLayoutId id=\"268435457\" r:id=\"rId5\"/></p:sldLayoutIdLst></p:sldMaster>"
        );
        assert_eq!(first_sld_layout_id(&xml).as_deref(), Some("rId4"));
        assert_eq!(first_sld_layout_id("<p:sldMaster/>"), None);
    }
}
