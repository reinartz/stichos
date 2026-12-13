// SPDX-License-Identifier: MIT OR Apache-2.0
//! W4 part 2 — property tests for the XLSX A1 ref-shift engine
//! (`adapters_ooxml::xlsx_refshift`).
//!
//! These pin the geometric invariants the row/col structural ops rely on and
//! fuzz the scanners against arbitrary input to prove they never panic:
//!
//! * insert above a point leaves a range token `Unchanged`;
//! * insert at/after a point translates a token by `+count`;
//! * delete entirely after a span translates a token by `-count`;
//! * formula string literals and cross-sheet-qualified refs are never shifted;
//! * current-sheet-qualified refs shift;
//! * `shift_range_token` / `shift_formula_refs` never panic on arbitrary input.

use proptest::prelude::*;

use adapters_ooxml::xlsx_refshift::{
    col_index_to_letters, shift_formula_refs, shift_range_token, Shift, ShiftAxis, ShiftOutcome,
};

/// A rows-axis insert at `at` with `count`.
fn ins_rows(at: u32, count: u32) -> Shift {
    Shift::insert(ShiftAxis::Rows, at, count)
}

proptest! {
    /// Insert entirely above the point: the token lies on the far (unchanged)
    /// side, so the outcome is `Unchanged`.
    #[test]
    fn insert_above_point_is_unchanged(
        lo_r in 1u32..30,
        span in 0u32..10,
        at in 40u32..80,
        count in 1u32..10,
    ) {
        let hi_r = lo_r + span;
        prop_assume!(hi_r < at);
        let range = format!("A{}:B{}", lo_r, hi_r);
        prop_assert_eq!(
            shift_range_token(&range, &ins_rows(at, count)),
            ShiftOutcome::Unchanged
        );
    }

    /// Insert entirely at/after the point: both endpoints translate by +count.
    #[test]
    fn insert_at_or_after_shifts(
        at in 1u32..40,
        count in 1u32..10,
        off1 in 0u32..15,
        off2 in 0u32..15,
    ) {
        let lo_r = at + off1; // >= at
        let hi_r = lo_r + off2; // >= lo_r >= at
        let range = format!("A{}:B{}", lo_r, hi_r);
        let expected = format!("A{}:B{}", lo_r + count, hi_r + count);
        prop_assert_eq!(
            shift_range_token(&range, &ins_rows(at, count)),
            ShiftOutcome::Shift(expected)
        );
    }

    /// Delete entirely after the span: both endpoints translate by -count.
    #[test]
    fn delete_after_span_shifts_up(
        at in 1u32..20,
        count in 1u32..10,
        off in 1u32..15,
        span in 0u32..10,
    ) {
        let last = at + count - 1;
        let lo_r = last + off; // > last: entirely after the deleted span
        let hi_r = lo_r + span;
        let range = format!("A{}:B{}", lo_r, hi_r);
        let expected = format!("A{}:B{}", lo_r - count, hi_r - count);
        prop_assert_eq!(
            shift_range_token(&range, &Shift::delete(ShiftAxis::Rows, at, count)),
            ShiftOutcome::Shift(expected)
        );
    }

    /// Delete fully inside the span: the token is removed.
    #[test]
    fn delete_inside_span_removes(
        at in 1u32..20,
        count in 1u32..10,
        lo_off in 0u32..5,
        hi_off in 0u32..5,
    ) {
        let last = at + count - 1;
        // Build a token strictly inside [at, last]; requires count >= 2 so a
        // single-cell span still leaves lo <= hi.
        prop_assume!(count >= 2 && lo_off <= hi_off && (at + hi_off) <= last);
        let lo_r = at + lo_off;
        let hi_r = at + hi_off;
        let range = format!("A{}:B{}", lo_r, hi_r);
        prop_assert_eq!(
            shift_range_token(&range, &Shift::delete(ShiftAxis::Rows, at, count)),
            ShiftOutcome::Remove
        );
    }

    /// Double-quoted string literals are copied verbatim — no ref inside a
    /// literal ever shifts, on any axis, insert or delete.
    #[test]
    fn formula_literals_never_shift(
        at in 1u32..20,
        count in 1u32..10,
        delete in any::<bool>(),
        axis_rows in any::<bool>(),
    ) {
        let formula = "CONCAT(\"A1:B2\",\"ZZ9\")".to_string();
        let axis = if axis_rows { ShiftAxis::Rows } else { ShiftAxis::Cols };
        let shift = if delete {
            Shift::delete(axis, at, count)
        } else {
            Shift::insert(axis, at, count)
        };
        prop_assert_eq!(shift_formula_refs(&formula, "Sheet1", &shift), formula);
    }

    /// A ref qualified with a DIFFERENT sheet name is never shifted.
    #[test]
    fn formula_cross_sheet_never_shifts(
        at in 1u32..20,
        count in 1u32..10,
    ) {
        let formula = "Other!A1+1".to_string();
        let shift = ins_rows(at, count);
        prop_assert_eq!(shift_formula_refs(&formula, "Sheet1", &shift), formula);
    }

    /// A ref qualified with the CURRENT sheet name shifts (row axis).
    #[test]
    fn current_sheet_qualified_shifts(
        at in 1u32..6,
        count in 1u32..10,
    ) {
        // A5 with row 5 >= at (at <= 5) -> shifts to 5 + count.
        let shift = ins_rows(at, count);
        let result = shift_formula_refs("Sheet1!A5", "Sheet1", &shift);
        let expected = format!("Sheet1!A{}", 5 + count);
        prop_assert_eq!(result, expected);
    }

    /// `$`-anchored components never shift, on either axis.
    #[test]
    fn formula_anchors_never_shift(
        at in 1u32..20,
        count in 1u32..10,
    ) {
        let shift = ins_rows(at, count);
        prop_assert_eq!(shift_formula_refs("$A$1", "Sheet1", &shift), "$A$1");
        let scols = Shift::insert(ShiftAxis::Cols, at, count);
        prop_assert_eq!(shift_formula_refs("$A$1", "Sheet1", &scols), "$A$1");
    }

    /// The range scanner never panics, even on arbitrary (malformed) input.
    #[test]
    fn shift_range_token_never_panics(
        range in any::<String>(),
        at in 1u32..100,
        count in 1u32..50,
        delete in any::<bool>(),
        axis_rows in any::<bool>(),
    ) {
        let axis = if axis_rows { ShiftAxis::Rows } else { ShiftAxis::Cols };
        let shift = if delete {
            Shift::delete(axis, at, count)
        } else {
            Shift::insert(axis, at, count)
        };
        let _ = shift_range_token(&range, &shift);
    }

    /// The formula scanner never panics, even on arbitrary input (quotes,
    /// escapes, unicode, function-name lookalikes).
    #[test]
    fn shift_formula_refs_never_panics(
        formula in any::<String>(),
        at in 1u32..100,
        count in 1u32..50,
        delete in any::<bool>(),
        axis_rows in any::<bool>(),
    ) {
        let axis = if axis_rows { ShiftAxis::Rows } else { ShiftAxis::Cols };
        let shift = if delete {
            Shift::delete(axis, at, count)
        } else {
            Shift::insert(axis, at, count)
        };
        let _ = shift_formula_refs(&formula, "Sheet1", &shift);
    }

    /// Column letters round-trip through the index helpers for the full
    /// beyond-Z range (Z, AA, AB, XFD).
    #[test]
    fn col_letters_round_trip(idx in 1u32..16384) {
        let letters = col_index_to_letters(idx);
        prop_assert!(!letters.is_empty());
        // Re-parsing the letters yields the same index.
        let back = adapters_ooxml::xlsx_refshift::col_letters_to_index(&letters);
        prop_assert_eq!(back, Some(idx));
    }
}
