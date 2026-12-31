// SPDX-License-Identifier: MIT OR Apache-2.0
//! Formula refusal detection.
//!
//! Checks formula strings for patterns that indicate unsupported or hostile formulas.
//! Returns a GP-F0xx code if the formula should be refused.

/// GP-F0xx refusal codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpFCode {
    /// GP-F-001: External workbook reference (e.g., [workbook]sheet!cell).
    ExternalWorkbook,
    /// GP-F-002: Array/matrix function.
    ArrayMatrixFunction,
    /// GP-F-003: Macro/VBA reference.
    MacroReference,
    /// GP-F-004: DDE/OLE external reference.
    DdeOleReference,
    /// GP-F-010: Deep nesting (>32 levels).
    DeepNesting,
    /// GP-F-020: Unsupported function name.
    UnsupportedFunction,
    /// GP-F-021: Unknown named range.
    UnknownNamedRange,
    /// GP-F-022: 3-D reference not supported.
    Unsupported3DRef,
    /// GP-F-023: Structured table reference not supported.
    UnsupportedStructuredRef,
}

/// Check if a formula string matches any refusal criteria.
///
/// Returns `Some(GpFCode)` if the formula should be refused, `None` if it's potentially
/// evaluable.
pub fn check_refusal(formula: &str) -> Option<GpFCode> {
    // Check for external workbook references: [workbook], sheet!cell, DDE/OLE patterns
    if formula.contains('[') && formula.contains(']') {
        return Some(GpFCode::ExternalWorkbook);
    }
    check_refusal_no_external(formula)
}

/// C8/F7: refusal checks WITHOUT the external-workbook bracket rule.
///
/// A formula whose only refusal trigger is a `[`...`]` pair may still be a
/// structured table reference (`Table1[Col]`, `[Col]`, `[@Col]`) rather than
/// an external workbook reference (`[Book.xlsx]Sheet1!A1`).  Production
/// callers that want to evaluate structured refs call this first: when it
/// returns `None` and the formula parses cleanly, the brackets are a
/// structured reference, not an external link.  Real external references
/// fail to parse (the parser has no `]sheet!cell` production), so they stay
/// refused with GP-F-001 — the exemption is strictly narrower than the
/// status quo.
///
/// Returns `Some(GpFCode)` for the DDE/OLE, macro, array/matrix, and deep
/// nesting rules; `None` when none of them match.
pub fn check_refusal_no_external(formula: &str) -> Option<GpFCode> {
    // Check for DDE/OLE external references
    if formula.contains("DDE|") || formula.contains("OLE|") {
        return Some(GpFCode::DdeOleReference);
    }

    // Check for macro/VBA references
    let upper = formula.to_uppercase();
    if upper.contains("SUBPROCESS")
        || upper.contains("RUNMACRO")
        || upper.contains("!") && (upper.contains("VBA") || upper.contains("MACRO"))
    {
        return Some(GpFCode::MacroReference);
    }

    // Check for array/matrix functions
    let array_funcs = [
        "MMULT",
        "TRANSPOSE",
        "ARRAY",
        "MDETERM",
        "MINVERSE",
        "MMULT",
        "SERIES",
        "SUMPRODUCT",
        "SUMX2PY2",
        "SUMX2MY2",
        "SUMXMY2",
    ];
    for func in &array_funcs {
        if upper.contains(*func) {
            return Some(GpFCode::ArrayMatrixFunction);
        }
    }

    // Check for deep nesting (parentheses depth > 32)
    let mut depth = 0u32;
    for c in formula.chars() {
        if c == '(' {
            depth = depth.saturating_add(1);
        } else if c == ')' {
            depth = depth.saturating_sub(1);
        }
        if depth > 32 {
            return Some(GpFCode::DeepNesting);
        }
    }

    None
}

/// Return the list of all refusal codes — for conformance testing.
pub fn all_refuse_codes() -> &'static [GpFCode] {
    &[
        GpFCode::ExternalWorkbook,
        GpFCode::ArrayMatrixFunction,
        GpFCode::MacroReference,
        GpFCode::DdeOleReference,
        GpFCode::DeepNesting,
        GpFCode::UnsupportedFunction,
        GpFCode::UnknownNamedRange,
        GpFCode::Unsupported3DRef,
        GpFCode::UnsupportedStructuredRef,
    ]
}

/// Return the GP-F0xx code string for a refusal code.
pub fn gp_f_code_str(code: GpFCode) -> &'static str {
    match code {
        GpFCode::ExternalWorkbook => "GP-F-001",
        GpFCode::ArrayMatrixFunction => "GP-F-002",
        GpFCode::MacroReference => "GP-F-003",
        GpFCode::DdeOleReference => "GP-F-004",
        GpFCode::DeepNesting => "GP-F-010",
        GpFCode::UnsupportedFunction => "GP-F-020",
        GpFCode::UnknownNamedRange => "GP-F-021",
        GpFCode::Unsupported3DRef => "GP-F-022",
        GpFCode::UnsupportedStructuredRef => "GP-F-023",
    }
}

/// C8/F7: extract an embedded GP-F refusal code from an evaluator error
/// message.
///
/// The engine surfaces its own refusals as `EvalResult::Error` strings that
/// carry the code inline (e.g. `"GP-F-023: structured reference not
/// supported"`).  Production callers use this to turn such results into
/// honest diagnostics with the engine's code instead of a parity mismatch
/// against a nonsense computed string.  Returns the first `GP-F-0xx` token
/// found, or `None` when the message carries no refusal code (e.g.
/// `"divide by zero"`, which is a value-level error, not a refusal).
pub fn embedded_refusal_code(message: &str) -> Option<String> {
    let bytes = message.as_bytes();
    // "GP-F-" is 5 bytes; require 3 more digits after it.  Pure byte
    // comparison: a match at `i` implies `i` is a char boundary (ASCII
    // can't appear inside a multi-byte sequence), so the final slice is
    // panic-free even for messages containing non-ASCII text.
    if bytes.len() < 8 {
        return None;
    }
    for i in 0..=(bytes.len() - 8) {
        if bytes[i] == b'G'
            && bytes[i + 1] == b'P'
            && bytes[i + 2] == b'-'
            && bytes[i + 3] == b'F'
            && bytes[i + 4] == b'-'
            && bytes[i + 5].is_ascii_digit()
            && bytes[i + 6].is_ascii_digit()
            && bytes[i + 7].is_ascii_digit()
        {
            return Some(message[i..i + 8].to_string());
        }
    }
    None
}

/// Return the list of supported function names
/// (v1.0.0 + P7-3 Tranches A/B + F1–F4 + W4 formula-eval tranche).
pub fn supported_functions() -> &'static [&'static str] {
    &[
        "SUM",
        "AVERAGE",
        "AVG",
        "COUNT",
        "MIN",
        "MAX",
        "AND",
        "OR",
        "NOT",
        "IF",
        "CONCATENATE",
        "IFERROR",
        "CONCAT",
        // Date/Time (A4)
        "TODAY",
        "NOW",
        "YEAR",
        "MONTH",
        "DAY",
        "DATEDIF",
        "EOMONTH",
        // Statistical (A5)
        "COUNTA",
        "COUNTBLANK",
        "STDEV",
        "STDEV_S",
        "STDEVP",
        "STDEV_P",
        "VAR",
        "VAR_S",
        "VARP",
        "VAR_P",
        "RANK",
        "RANK_EQ",
        // Error handling / type checking (A6)
        "ISERROR",
        "ISNUMBER",
        "ISTEXT",
        "IFNA",
        // Math functions (P7-3 Tranche A)
        "ABS",
        "ROUND",
        "ROUNDUP",
        "ROUNDDOWN",
        "MOD",
        "INT",
        "POWER",
        // Text functions (P7-3 Tranche A)
        "LEN",
        "TRIM",
        "UPPER",
        "LOWER",
        "REPT",
        "SUBSTITUTE",
        "LEFT",
        "RIGHT",
        "MID",
        // Financial functions (F1)
        "NPV",
        "IRR",
        "PMT",
        "PV",
        "FV",
        "RATE",
        "NPER",
        // Advanced date/time functions (F2)
        "WORKDAY",
        "NETWORKDAYS",
        "WEEKNUM",
        "DATEVALUE",
        // Advanced text functions (F3)
        "TEXT",
        "TEXTJOIN",
        "SEARCH",
        "FIND",
        // Extended logical functions (F4)
        "XOR",
        "IFS",
        "SWITCH",
        // Lookup functions (P7-3 Tranche B)
        "VLOOKUP",
        "HLOOKUP",
        "MATCH",
        "INDEX",
        // W4 formula-eval tranche (0.3.0)
        "COUNTIF",
        "XIRR",
        "XNPV",
    ]
}

/// Check if a function name is in the supported set.
pub fn is_supported_function(name: &str) -> bool {
    let upper = name.to_uppercase();
    supported_functions().contains(&upper.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_no_refusal_simple() {
        assert_eq!(check_refusal("1+2"), None);
        assert_eq!(check_refusal("SUM(A1:A5)"), None);
        assert_eq!(check_refusal("IF(B1>0,1,0)"), None);
    }

    #[test]
    fn test_refuse_external_workbook() {
        assert_eq!(
            check_refusal("SUM([Book2.xlsx]Sheet1!A1)"),
            Some(GpFCode::ExternalWorkbook)
        );
    }

    #[test]
    fn test_refuse_array_matrix_function() {
        assert_eq!(
            check_refusal("MMULT(A1:B2,C1:D2)"),
            Some(GpFCode::ArrayMatrixFunction)
        );
        assert_eq!(
            check_refusal("TRANSPOSE(A1:B2)"),
            Some(GpFCode::ArrayMatrixFunction)
        );
        assert_eq!(
            check_refusal("MDETERM(A1:B2)"),
            Some(GpFCode::ArrayMatrixFunction)
        );
    }

    #[test]
    fn test_refuse_macro_reference() {
        assert_eq!(
            check_refusal("SUBPROCESS!RUN"),
            Some(GpFCode::MacroReference)
        );
        assert_eq!(check_refusal("RUNMACRO"), Some(GpFCode::MacroReference));
    }

    #[test]
    fn test_refuse_dde_ole() {
        assert_eq!(
            check_refusal("DDE|server|topic"),
            Some(GpFCode::DdeOleReference)
        );
        assert_eq!(
            check_refusal("OLE|object|data"),
            Some(GpFCode::DdeOleReference)
        );
    }

    #[test]
    fn test_refuse_deep_nesting() {
        let deep = format!("{}1{}", "(".repeat(33), ")".repeat(33));
        assert_eq!(check_refusal(&deep), Some(GpFCode::DeepNesting));
    }

    #[test]
    fn test_allowed_nesting() {
        let moderate = format!("{}1{}", "(".repeat(32), ")".repeat(32));
        assert_eq!(check_refusal(&moderate), None);
    }

    #[test]
    fn test_supported_functions() {
        for func in supported_functions() {
            assert!(is_supported_function(func));
            assert!(is_supported_function(&func.to_lowercase()));
            assert!(is_supported_function(&func.to_lowercase()));
        }
    }

    #[test]
    fn test_unsupported_function() {
        assert!(is_supported_function("VLOOKUP"));
        assert!(is_supported_function("INDEX"));
        assert!(is_supported_function("MATCH"));
        assert!(is_supported_function("HLOOKUP"));
        assert!(!is_supported_function("RANDBETWEEN"));
    }

    #[test]
    fn test_w4_tranche_functions_supported() {
        // W4 formula-eval tranche: COUNTIF, XIRR, XNPV
        assert!(is_supported_function("COUNTIF"));
        assert!(is_supported_function("countif"));
        assert!(is_supported_function("XIRR"));
        assert!(is_supported_function("xirr"));
        assert!(is_supported_function("XNPV"));
        assert!(is_supported_function("xnpv"));
        // near-misses stay unsupported (exact-name matching)
        assert!(!is_supported_function("COUNTIFS"));
        assert!(!is_supported_function("XIRR2"));
        assert!(!is_supported_function("XNPPV"));
    }

    #[test]
    fn test_all_refuse_codes() {
        let codes = all_refuse_codes();
        assert_eq!(codes.len(), 9);
        assert!(codes.contains(&GpFCode::ExternalWorkbook));
        assert!(codes.contains(&GpFCode::ArrayMatrixFunction));
        assert!(codes.contains(&GpFCode::MacroReference));
        assert!(codes.contains(&GpFCode::DdeOleReference));
        assert!(codes.contains(&GpFCode::DeepNesting));
        assert!(codes.contains(&GpFCode::UnsupportedFunction));
        assert!(codes.contains(&GpFCode::UnknownNamedRange));
        assert!(codes.contains(&GpFCode::Unsupported3DRef));
        assert!(codes.contains(&GpFCode::UnsupportedStructuredRef));
    }

    #[test]
    fn test_gp_f_code_str() {
        assert_eq!(gp_f_code_str(GpFCode::ExternalWorkbook), "GP-F-001");
        assert_eq!(gp_f_code_str(GpFCode::ArrayMatrixFunction), "GP-F-002");
        assert_eq!(gp_f_code_str(GpFCode::MacroReference), "GP-F-003");
        assert_eq!(gp_f_code_str(GpFCode::DdeOleReference), "GP-F-004");
        assert_eq!(gp_f_code_str(GpFCode::DeepNesting), "GP-F-010");
        assert_eq!(gp_f_code_str(GpFCode::UnsupportedFunction), "GP-F-020");
        assert_eq!(gp_f_code_str(GpFCode::UnknownNamedRange), "GP-F-021");
        assert_eq!(gp_f_code_str(GpFCode::Unsupported3DRef), "GP-F-022");
        assert_eq!(gp_f_code_str(GpFCode::UnsupportedStructuredRef), "GP-F-023");
    }

    // ========================================================================
    // C8/F7: check_refusal_no_external + embedded_refusal_code
    // ========================================================================

    #[test]
    fn test_no_external_brackets_are_not_refused() {
        // Structured table refs carry brackets but no other refusal trigger —
        // check_refusal_no_external must not refuse them (the caller applies
        // the parse-clean exemption on top).
        assert_eq!(check_refusal_no_external("Table1[Revenue]"), None);
        assert_eq!(check_refusal_no_external("[Revenue]"), None);
        assert_eq!(check_refusal_no_external("[@Revenue]"), None);
        assert_eq!(check_refusal_no_external("SUM(Table1[Revenue])*2"), None);
        // Real external refs also carry no other trigger — they stay
        // refused by the bracket rule in check_refusal (parse fails).
        assert_eq!(
            check_refusal_no_external("SUM([Book2.xlsx]Sheet1!A1)"),
            None
        );
    }

    #[test]
    fn test_no_external_other_rules_still_fire() {
        assert_eq!(
            check_refusal_no_external("MMULT(A1:B2,C1:D2)"),
            Some(GpFCode::ArrayMatrixFunction)
        );
        assert_eq!(
            check_refusal_no_external("DDE|server|topic"),
            Some(GpFCode::DdeOleReference)
        );
        assert_eq!(
            check_refusal_no_external("RUNMACRO"),
            Some(GpFCode::MacroReference)
        );
        let deep = format!("{}1{}", "(".repeat(33), ")".repeat(33));
        assert_eq!(check_refusal_no_external(&deep), Some(GpFCode::DeepNesting));
        assert_eq!(check_refusal_no_external("SUM(A1:A5)"), None);
    }

    #[test]
    fn test_check_refusal_unchanged_by_split() {
        // The bracket rule still fires first in check_refusal, and every
        // other rule behaves exactly as before the split.
        assert_eq!(
            check_refusal("SUM([Book2.xlsx]Sheet1!A1)"),
            Some(GpFCode::ExternalWorkbook)
        );
        // Brackets + another trigger: the bracket rule wins (status quo).
        assert_eq!(
            check_refusal("MMULT([A1],[B2])"),
            Some(GpFCode::ExternalWorkbook)
        );
        assert_eq!(check_refusal("1+2"), None);
        assert_eq!(check_refusal("SUM(A1:A5)"), None);
    }

    #[test]
    fn test_embedded_refusal_code() {
        assert_eq!(
            embedded_refusal_code("GP-F-023: structured reference not supported"),
            Some("GP-F-023".to_string())
        );
        assert_eq!(
            embedded_refusal_code("GP-F-022: 3-D reference not supported"),
            Some("GP-F-022".to_string())
        );
        // Value-level errors carry no refusal code — they keep the parity path.
        assert_eq!(embedded_refusal_code("divide by zero"), None);
        assert_eq!(embedded_refusal_code("#ERROR! divide by zero"), None);
        assert_eq!(embedded_refusal_code("COUNTIF: invalid criteria"), None);
        // Non-ASCII messages must not panic on byte slicing.
        assert_eq!(
            embedded_refusal_code("sheet '—Daten': GP-F-023: nope"),
            Some("GP-F-023".to_string())
        );
        assert_eq!(embedded_refusal_code("—"), None);
        assert_eq!(embedded_refusal_code(""), None);
    }
}
