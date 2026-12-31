// SPDX-License-Identifier: MIT OR Apache-2.0
//! C8/F8: machine verification of the corpus formula-parity fixtures.
//!
//! Every JSON file under `corpus/fixtures/formula-parity/` is a record of
//! known-good `(formula, expected)` pairs for the C15 engine.  This module
//! loads them all and verifies the engine reproduces each expected value
//! within the fixture's tolerance (default: exact).  Fixtures may carry an
//! optional `"context"` section — cell/range ground-truth values the engine
//! resolves through the standard [`FormulaContext`] trait (the same contract
//! the production xlsx/ods readers implement).
//!
//! Format (existing files keep working — `"context"` is additive):
//!
//! ```json
//! {
//!   "id": "formula-parity-...",
//!   "description": "...",
//!   "context": { "A1:A5": [10, 20], "B1": 42 },
//!   "formulas": [
//!     { "formula": "COUNTIF(A1:A5,20)", "expected": 1, "tolerance": 0.01 }
//!   ]
//! }
//! ```
//!
//! Range context values are row-major over the referenced range.  This test
//! runs under `cargo test -p stichos-core --lib formula` — the same command
//! `tools/parity_formula.sh` gates on — so a fixture regression fails the
//! parity gate.

#[cfg(test)]
mod tests {
    use crate::formula::{evaluate, parse_formula, CachedCellValue, EvalResult, FormulaContext};
    use std::collections::HashMap;
    use std::path::PathBuf;

    /// Evaluation context built from a fixture's optional "context" section.
    #[derive(Default)]
    struct FixtureContext {
        cells: HashMap<String, CachedCellValue>,
        ranges: HashMap<String, Vec<CachedCellValue>>,
    }

    impl FormulaContext for FixtureContext {
        fn get_cell(&self, ref_name: &str) -> Option<CachedCellValue> {
            self.cells.get(ref_name).cloned()
        }

        fn get_range(&self, range: &str) -> Option<Vec<CachedCellValue>> {
            self.ranges.get(range).cloned()
        }
    }

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/fixtures/formula-parity")
    }

    fn json_to_cached(v: &serde_json::Value, where_: &str) -> CachedCellValue {
        if let Some(n) = v.as_f64() {
            CachedCellValue {
                numeric: Some(n),
                text: None,
                bool: None,
            }
        } else if let Some(b) = v.as_bool() {
            CachedCellValue {
                numeric: None,
                text: None,
                bool: Some(b),
            }
        } else if let Some(s) = v.as_str() {
            CachedCellValue {
                numeric: None,
                text: Some(s.to_string()),
                bool: None,
            }
        } else {
            panic!("context {}: unsupported value type {}", where_, v);
        }
    }

    /// Parse an A1-style reference into 0-based (col, row).
    fn parse_a1(s: &str) -> Option<(usize, usize)> {
        let s = s.trim();
        let letters: String = s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let digits: String = s.chars().skip(letters.len()).collect();
        if letters.is_empty() || digits.is_empty() || letters.len() + digits.len() != s.len() {
            return None;
        }
        let mut col = 0usize;
        for c in letters.chars() {
            col = col * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
        }
        let row: usize = digits.parse().ok()?;
        if col == 0 || row == 0 {
            return None;
        }
        Some((col - 1, row - 1))
    }

    fn build_context(context: &serde_json::Map<String, serde_json::Value>) -> FixtureContext {
        let mut ctx = FixtureContext::default();
        for (key, val) in context {
            let is_range = key.contains(':');
            match val {
                serde_json::Value::Array(items) if is_range => {
                    let mut cells = Vec::with_capacity(items.len());
                    for item in items {
                        cells.push(json_to_cached(item, &format!("context {}", key)));
                    }
                    ctx.ranges.insert(key.clone(), cells);
                }
                serde_json::Value::Array(_) => {
                    panic!("context {}: array value requires a range key (A1:B2)", key);
                }
                scalar if is_range => {
                    // A scalar under a range key: single-cell range (A1:A1).
                    let cell = json_to_cached(scalar, &format!("context {}", key));
                    ctx.ranges.insert(key.clone(), vec![cell]);
                }
                scalar => {
                    let cell = json_to_cached(scalar, &format!("context {}", key));
                    ctx.cells.insert(key.clone(), cell);
                }
            }
            // Range keys must be well-formed A1 refs (fail fast on typos).
            if is_range {
                let parts: Vec<&str> = key.split(':').collect();
                assert_eq!(parts.len(), 2, "context {}: malformed range key", key);
                assert!(
                    parse_a1(parts[0]).is_some() && parse_a1(parts[1]).is_some(),
                    "context {}: range endpoints must be A1-style refs",
                    key
                );
            } else {
                assert!(
                    parse_a1(key).is_some(),
                    "context {}: cell key must be an A1-style ref",
                    key
                );
            }
        }
        ctx
    }

    #[test]
    fn test_all_formula_parity_fixtures_verify() {
        let dir = fixture_dir();
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("formula-parity fixture dir {}: {e}", dir.display()))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
            .collect();
        paths.sort();
        assert!(
            paths.len() >= 6,
            "expected at least 6 formula-parity fixtures, found {}",
            paths.len()
        );

        let mut checked = 0usize;
        let mut failures: Vec<String> = Vec::new();
        for path in &paths {
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
            let value: serde_json::Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
            let id = value
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("unnamed-fixture");
            let formulas = value
                .get("formulas")
                .and_then(|v| v.as_array())
                .unwrap_or_else(|| panic!("fixture {id}: missing \"formulas\" array"));
            assert!(!formulas.is_empty(), "fixture {id}: empty formulas array");

            let ctx = match value.get("context") {
                Some(serde_json::Value::Object(map)) => build_context(map),
                None => FixtureContext::default(),
                Some(other) => panic!("fixture {id}: \"context\" must be an object, got {other}"),
            };

            for f in formulas {
                let formula = f
                    .get("formula")
                    .and_then(|v| v.as_str())
                    .unwrap_or_else(|| panic!("fixture {id}: formula entry without \"formula\""));
                let expected = f
                    .get("expected")
                    .unwrap_or_else(|| panic!("fixture {id} {formula}: missing \"expected\""));
                let tolerance = f.get("tolerance").and_then(|v| v.as_f64()).unwrap_or(0.0);

                let node = match parse_formula(formula) {
                    Ok(n) => n,
                    Err(e) => {
                        failures.push(format!(
                            "fixture {id} ({}): {formula}: parse error: {}",
                            path.display(),
                            e.message
                        ));
                        continue;
                    }
                };
                let result = match evaluate(&node, &ctx) {
                    Some(r) => r,
                    None => {
                        failures.push(format!(
                            "fixture {id} ({}): {formula}: evaluation returned None (context incomplete?)",
                            path.display()
                        ));
                        continue;
                    }
                };

                let ok = match expected {
                    serde_json::Value::Number(exp) => {
                        let exp: f64 = exp.as_f64().unwrap();
                        matches!(&result, EvalResult::Number(got) if (got - exp).abs() <= tolerance)
                    }
                    serde_json::Value::Bool(exp) => {
                        matches!(&result, EvalResult::Bool(got) if got == exp)
                    }
                    serde_json::Value::String(exp) => {
                        matches!(&result, EvalResult::Text(got) if got == exp)
                    }
                    other => panic!("fixture {id} {formula}: unsupported expected type {other}"),
                };
                if ok {
                    checked += 1;
                } else {
                    failures.push(format!(
                        "fixture {id} ({}): {formula}: expected {expected} (tolerance {tolerance}), got {result:?}",
                        path.display()
                    ));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} formula-parity fixture mismatch(es):\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert!(
            checked >= 25,
            "expected at least 25 verified fixture formulas, checked {checked}"
        );
    }
}
