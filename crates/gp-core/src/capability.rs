// SPDX-License-Identifier: MIT OR Apache-2.0
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FeatureState {
    Read,
    Write,
    /// Both directions verified: the feature is surfaced by the reader and a
    /// PatchOp route demonstrably changes output bytes.
    ReadWrite,
    None,
}

impl fmt::Display for FeatureState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeatureState::Read => write!(f, "read"),
            FeatureState::Write => write!(f, "write"),
            FeatureState::ReadWrite => write!(f, "read_write"),
            FeatureState::None => write!(f, "none"),
        }
    }
}

impl FeatureState {
    /// True when the state claims a working write route (Write or ReadWrite).
    pub fn claims_write(&self) -> bool {
        matches!(self, FeatureState::Write | FeatureState::ReadWrite)
    }

    /// True when the state claims a working read surface (Read or ReadWrite).
    pub fn claims_read(&self) -> bool {
        matches!(self, FeatureState::Read | FeatureState::ReadWrite)
    }
}

/// Measured capability matrix (R26.5-7 "truth surfaces").
///
/// Every row is backed by a guard test in
/// `crates/adapters-ooxml/tests/capability_guard.rs`:
/// * `Write` — the mapped PatchOp produces byte-different, OPC-valid output.
/// * `Read` — the feature reaches the reader output (tagged node/kind in the
///   IR tree, or first-class IR struct population) on the probe file named in
///   the guard table.
/// * `ReadWrite` — both of the above pass.
/// * `None` — no route/surface exists (e.g. theme/slide_size are parsed and
///   dropped by the pptx reader; charts surface only as an opaque
///   drawing/graphic frame, not as chart data).
pub const CAPABILITIES: &[(&str, &[(&str, FeatureState)])] = &[
    (
        "docx",
        &[
            ("styles", FeatureState::ReadWrite),
            ("hyperlinks", FeatureState::ReadWrite),
            ("drawings_media", FeatureState::ReadWrite),
            ("complex_fields", FeatureState::Read),
            ("images", FeatureState::ReadWrite),
        ],
    ),
    (
        "xlsx",
        &[
            ("cell_styles", FeatureState::Write),
            ("freeze_panes", FeatureState::ReadWrite),
            ("autofilter", FeatureState::ReadWrite),
            ("defined_names", FeatureState::ReadWrite),
            ("conditional_formatting", FeatureState::ReadWrite),
            ("data_validation", FeatureState::ReadWrite),
            ("tables", FeatureState::ReadWrite),
            ("protection", FeatureState::ReadWrite),
            ("page_setup", FeatureState::ReadWrite),
            ("hyperlinks", FeatureState::ReadWrite),
            ("number_formats", FeatureState::Write),
        ],
    ),
    (
        "pptx",
        &[
            ("shape_tree", FeatureState::ReadWrite),
            ("placeholders", FeatureState::ReadWrite),
            ("table_cells", FeatureState::ReadWrite),
            ("theme", FeatureState::None),
            ("notes", FeatureState::ReadWrite),
            ("slide_size", FeatureState::None),
            ("charts", FeatureState::Read),
        ],
    ),
    (
        "cross",
        &[
            ("capability_matrix", FeatureState::Read),
            ("inspect_flags", FeatureState::Read),
            ("csv_export", FeatureState::Read),
        ],
    ),
];

pub fn capabilities_json() -> String {
    let mut map = BTreeMap::new();
    for (format, features) in CAPABILITIES {
        let mut feat_map = BTreeMap::new();
        for (feature, state) in *features {
            feat_map.insert(feature.to_string(), format!("{}", state));
        }
        map.insert(format.to_string(), feat_map);
    }
    let output = serde_json::json!({"capabilities": map});
    serde_json::to_string_pretty(&output).unwrap_or_default()
}

/// Look up the advertised state for a (format, feature) pair.
pub fn capability_state(format: &str, feature: &str) -> Option<FeatureState> {
    CAPABILITIES
        .iter()
        .find(|(f, _)| *f == format)
        .and_then(|(_, features)| {
            features
                .iter()
                .find(|(name, _)| *name == feature)
                .map(|(_, state)| *state)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every advertised state must round-trip through Display/serde with
    /// lowercase names and be classified consistently by claims_read/write.
    #[test]
    fn test_state_names_lowercase_and_classified() {
        for (format, features) in CAPABILITIES {
            for (feature, state) in *features {
                let text = format!("{}", state);
                assert_eq!(
                    text,
                    text.to_lowercase(),
                    "{}.{} state text must be lowercase",
                    format,
                    feature
                );
                match state {
                    FeatureState::Read => {
                        assert!(state.claims_read());
                        assert!(!state.claims_write());
                        assert_eq!(text, "read");
                    }
                    FeatureState::Write => {
                        assert!(state.claims_write());
                        assert!(!state.claims_read());
                        assert_eq!(text, "write");
                    }
                    FeatureState::ReadWrite => {
                        assert!(state.claims_read());
                        assert!(state.claims_write());
                        assert_eq!(text, "read_write");
                    }
                    FeatureState::None => {
                        assert!(!state.claims_read());
                        assert!(!state.claims_write());
                        assert_eq!(text, "none");
                    }
                }
            }
        }
    }

    /// capabilities_json renders every format section and every state name
    /// actually used by the table.
    #[test]
    fn test_capabilities_json_valid() {
        let json = capabilities_json();
        let parsed: serde_json::Value =
            serde_json::from_str(&json).expect("capabilities_json must be valid JSON");
        let caps = parsed
            .get("capabilities")
            .and_then(|c| c.as_object())
            .expect("capabilities object");
        for (format, features) in CAPABILITIES {
            let section = caps
                .get(*format)
                .and_then(|s| s.as_object())
                .unwrap_or_else(|| panic!("missing section for {}", format));
            for (feature, state) in *features {
                assert_eq!(
                    section.get(*feature).and_then(|v| v.as_str()),
                    Some(format!("{}", state)).as_deref(),
                    "{}.{} misrendered",
                    format,
                    feature
                );
            }
        }
    }

    #[test]
    fn test_capability_state_lookup() {
        assert_eq!(
            capability_state("xlsx", "freeze_panes"),
            Some(FeatureState::ReadWrite)
        );
        assert_eq!(
            capability_state("docx", "styles"),
            Some(FeatureState::ReadWrite)
        );
        assert_eq!(capability_state("pptx", "theme"), Some(FeatureState::None));
        assert_eq!(capability_state("nope", "nope"), None);
        assert_eq!(capability_state("docx", "nope"), None);
    }
}
