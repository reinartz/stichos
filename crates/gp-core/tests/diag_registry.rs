// SPDX-License-Identifier: MIT OR Apache-2.0
//! R26.5-7: every diagnostic code emitted via `Diagnostic::new` anywhere in
//! the workspace must resolve in the global registry.
//!
//! The list below is a hard-coded extraction. Regenerate it with:
//!
//! ```text
//! grep -rhoP 'Diagnostic::new\(\s*"\K[A-Z]+-[A-Z]{1,3}-\d{3,}' crates/*/src --include='*.rs' \
//!   | grep -v '^XXX-Z-999$' | sort -u
//! ```
//!
//! (`XXX-Z-999` is excluded deliberately: it is a test-only ad-hoc code used
//! by `diagnostics.rs` and `lint/src/c3.rs`, the latter of which asserts it
//! stays *unregistered*.)

use stichos_core::diagnostics::{get_code, is_valid_code_pattern, DiagnosticRegistry};

/// Every code emitted by `Diagnostic::new` in `crates/*/src` (measured
/// 2026-11-28; regenerate command in the module doc comment).
const EMITTED_CODES: &[&str] = &[
    "CLI-E-001",
    "CLI-E-002",
    "CLI-R-001",
    "ENG-E-001",
    "ENG-E-002",
    "ENG-E-003",
    "ENG-E-004",
    "ENG-E-005",
    "ENG-E-006",
    "ENG-E-010",
    "ENG-E-011",
    "ENG-E-012",
    "ENG-E-030",
    "ENG-E-100",
    "ENG-E-101",
    "ENG-E-102",
    "ENG-E-103",
    "ENG-E-104",
    "ENG-E-110",
    "ENG-E-111",
    "ENG-E-112",
    "ENG-E-113",
    "ENG-E-114",
    "ENG-E-120",
    "ENG-E-121",
    "ENG-E-122",
    "ENG-E-123",
    "ENG-E-124",
    "ENG-E-130",
    "ENG-E-131",
    "ENG-E-132",
    "ENG-E-133",
    "ENG-E-134",
    "ENG-E-135",
    "ENG-E-140",
    "ENG-E-141",
    "ENG-E-142",
    "ENG-E-143",
    "ENG-E-144",
    "ENG-E-145",
    "ENG-E-146",
    "ENG-E-200",
    "ENG-E-201",
    "ENG-E-202",
    "ENG-E-203",
    "ENG-E-204",
    "ENG-W-011",
    "GP-A-003",
    "GP-A-004",
    "GP-A-005",
    "GP-E-001",
    "GP-E-002",
    "GP-E-003",
    "GP-E-010",
    "GP-E-011",
    "GP-F-030",
    "GP-F-031",
    "GP-F-040",
    "GP-F-050",
    "GP-I-001",
    "GP-I-002",
    "GP-R-001",
    "GP-R-002",
    "GP-R-003",
    "GP-R-004",
    "GP-S-001",
    "GP-S-002",
    "GP-S-003",
    "GP-S-010",
    "GP-S-011",
    "GP-S-014",
    "GP-S-016",
    "GP-S-020",
    "GP-S-021",
    "GP-S-024",
    "GP-S-025",
    "GP-W-001",
    "LIN-B-001",
    "LIN-B-002",
    "LIN-E-001",
    "LIN-E-003",
    "LIN-E-004",
    "LIN-E-005",
    "LIN-E-006",
    "LIN-I-001",
    "LIN-I-002",
    "LIN-W-001",
    "LIN-W-002",
    "LIN-W-004",
    "LIN-W-005",
    "LIN-W-006",
    "ODF-E-001",
    "ODF-E-002",
    "ODF-E-010",
    "ODF-E-020",
    "ODF-E-021",
    "ODF-E-022",
    "ODF-E-023",
    "OOX-E-001",
    "OOX-E-002",
    "OOX-E-003",
    "OOX-E-004",
    "OOX-E-005",
    "OOX-E-006",
    "OOX-E-007",
    "OOX-E-008",
    "OOX-E-010",
    "OOX-E-015",
    "OOX-E-016",
    "OOX-E-020",
    "OOX-E-021",
    "OOX-E-022",
    "OOX-E-023",
    "OOX-E-024",
    "OOX-E-025",
    "OOX-E-027",
    "OOX-E-029",
    "OOX-E-030",
    "OOX-E-031",
    "OOX-E-032",
    "OOX-E-033",
    "OOX-E-034",
    "OOX-E-035",
    "OOX-E-040",
    "OOX-E-041",
    "OOX-E-042",
    "OOX-E-043",
    "OOX-E-044",
    "OOX-E-057",
    "OOX-E-058",
    "OOX-E-059",
    "OOX-E-060",
    "OOX-E-061",
    "OOX-E-062",
    "OOX-E-063",
    "OOX-E-064",
    "OOX-E-065",
    "OOX-E-066",
    "OOX-E-067",
    "OOX-E-068",
    "OOX-E-069",
    "OOX-E-070",
    "OOX-E-071",
    "OOX-E-072",
    "OOX-E-073",
    "OOX-E-074",
    "OOX-E-075",
    "OOX-E-076",
    "OOX-E-077",
    "OOX-E-078",
    "OOX-E-079",
    "OOX-W-002",
    "OOX-W-010",
    "OOX-W-011",
    "OOX-W-012",
    "OOX-W-020",
    "OOX-W-021",
    "OOX-W-022",
    "OOX-W-023",
    "OOX-W-024",
    "OOX-W-027",
    "OOX-W-031",
    "OOX-W-032",
    "OOX-W-033",
    "OOX-W-042",
    "OOX-W-100",
    "OOX-W-101",
    "OOX-W-150",
    "OOX-W-151",
    "OOX-W-200",
    "OOX-W-201",
    "OOX-W-400",
    "PAT-E-001",
    "PDF-E-001",
    "PDF-E-003",
    "PDF-E-004",
    "PDF-E-005",
    "PDF-E-006",
    "PDF-E-007",
    "PDF-E-008",
    "PDF-E-009",
    "PDF-E-010",
    "PDF-E-011",
    "PDF-E-013",
    "PDF-I-001",
    "PDF-I-002",
    "PDF-I-003",
    "PDF-W-004",
    "PDF-W-005",
    "PDF-W-006",
    "PDF-W-008",
    "PDF-W-009",
    "PDF-W-010",
    "POL-I-001",
    "POTX-E-001",
    "POTX-E-002",
    "POTX-E-003",
    "POTX-E-004",
    "POTX-E-005",
    "POTX-E-006",
    "POTX-W-001",
    "RHI-E-001",
    "RHI-E-002",
    "RHI-E-003",
    "RHI-E-004",
    "RHI-E-005",
    "RHI-E-006",
    "RHI-E-007",
    "RHI-E-008",
    "SEC-E-001",
];

#[test]
fn every_emitted_code_resolves_in_registry() {
    let missing: Vec<&str> = EMITTED_CODES
        .iter()
        .copied()
        .filter(|c| get_code(c).is_none())
        .collect();
    assert!(
        missing.is_empty(),
        "emitted diagnostic codes missing from the registry: {:?}",
        missing
    );
}

#[test]
fn emitted_codes_match_c3_pattern() {
    let bad: Vec<&str> = EMITTED_CODES
        .iter()
        .copied()
        .filter(|c| !is_valid_code_pattern(c))
        .collect();
    assert!(
        bad.is_empty(),
        "emitted codes failing C3 pattern: {:?}",
        bad
    );
}

#[test]
fn registry_has_no_duplicates_and_test_fixture_stays_unregistered() {
    let registry = DiagnosticRegistry::instance();
    assert!(!registry.has_duplicates());
    assert!(
        registry.lookup("XXX-Z-999").is_none(),
        "XXX-Z-999 must remain unregistered (ad-hoc test fixture, see lint/src/c3.rs)"
    );
}
