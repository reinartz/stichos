// SPDX-License-Identifier: MIT OR Apache-2.0
//! XLSX A1-reference parsing and the ref-shift engine (W4).
//!
//! Pure, unit-testable helpers used by [`crate::xlsx_writer`] for the row/col
//! structural ops (InsertRows / DeleteRows / InsertCols / DeleteCols):
//!
//! * A1 parsing with `$`-anchor awareness ([`parse_a1_cell`],
//!   [`parse_a1_range`]) plus column-letter <-> index helpers
//!   ([`col_letters_to_index`], [`col_index_to_letters`]).
//! * [`shift_formula_refs`] — scans formula text and shifts the A1 refs that
//!   target the current sheet (unqualified or qualified with the current
//!   sheet's name, case-insensitive). `$`-anchored components, cross-sheet
//!   refs, 3-D refs (`Sheet1:Sheet3!A1`) and double-quoted string literals
//!   are preserved; formula text outside refs is preserved byte-for-byte.
//! * [`shift_range_token`] — the geometric outcome (Shift / Expand / Remove /
//!   Unchanged) applied to range-typed attributes: mergeCell refs, CF/DV
//!   sqref tokens, hyperlink refs, autoFilter refs and table refs.
//!
//! ## v1 limitations (also documented on the PatchOp variants)
//!
//! * 3-D refs (`Sheet1:Sheet3!A1`) are never shifted.
//! * Whole-column / whole-row refs (`A:A`, `1:1`) and structured table refs
//!   (`Table1[Col]`) are not shifted.
//! * Workbook-level defined names are not shifted.
//! * On deletes, formula refs pointing INTO the deleted span are left
//!   textually unchanged (stale; Excel would show `#REF!` — stichos never
//!   evaluates, so it never rewrites to `#REF!`).

/// Maximum number of column letters in an A1 reference (Excel's limit is
/// XFD — three letters).
pub const MAX_COL_LETTERS: usize = 3;

/// Column letters -> 1-based column index (A=1, Z=26, AA=27, XFD=16384).
///
/// Accepts any non-empty run of ASCII letters; returns `None` for empty or
/// non-alphabetic input. Indices saturate at `u32::MAX` for absurd inputs.
pub fn col_letters_to_index(letters: &str) -> Option<u32> {
    if letters.is_empty() || !letters.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut idx: u32 = 0;
    for c in letters.chars() {
        idx = idx
            .saturating_mul(26)
            .saturating_add(c.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
    }
    if idx == 0 {
        None
    } else {
        Some(idx)
    }
}

/// 1-based column index -> column letters (1 -> "A", 26 -> "Z", 27 -> "AA",
/// 16384 -> "XFD"). Index 0 is not a valid column and yields an empty string
/// (callers must keep column indices >= 1).
pub fn col_index_to_letters(idx: u32) -> String {
    if idx == 0 {
        return String::new();
    }
    let mut n = idx;
    let mut out = Vec::new();
    while n > 0 {
        let rem = ((n - 1) % 26) as u8;
        out.push(b'A' + rem);
        n = (n - 1) / 26;
    }
    out.iter().rev().map(|&c| c as char).collect()
}

/// A parsed A1 cell reference with `$`-anchor flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct A1Cell {
    /// 1-based column index (A=1).
    pub col: u32,
    /// 1-based row number.
    pub row: u32,
    /// True when the column is `$`-anchored (`$A1`).
    pub col_abs: bool,
    /// True when the row is `$`-anchored (`A$1`).
    pub row_abs: bool,
}

/// Split an A1 cell token into (col_abs, letters, row_abs, digits).
///
/// Accepts `A1`, `$A1`, `A$1`, `$A$1`; letters 1..=3, digits 1+, row >= 1.
fn split_a1_token(s: &str) -> Option<(bool, &str, bool, &str)> {
    let b = s.as_bytes();
    let mut i = 0;
    let col_abs = b.first() == Some(&b'$');
    if col_abs {
        i = 1;
    }
    let letters_start = i;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    let letters = &s[letters_start..i];
    if letters.is_empty() || letters.len() > MAX_COL_LETTERS {
        return None;
    }
    let row_abs = b.get(i) == Some(&b'$');
    if row_abs {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let digits = &s[digits_start..i];
    if digits.is_empty() || i != s.len() {
        return None;
    }
    Some((col_abs, letters, row_abs, digits))
}

/// Parse a single A1 cell reference with optional `$` anchors.
///
/// Accepts `A1`, `$A1`, `A$1`, `$A$1`, `AA105`, `XFD16384`; rejects ranges,
/// sheet-qualified refs, row 0 and anything with trailing garbage.
pub fn parse_a1_cell(s: &str) -> Option<A1Cell> {
    let (col_abs, letters, row_abs, digits) = split_a1_token(s)?;
    let col = col_letters_to_index(letters)?;
    let row: u32 = digits.parse().ok()?;
    if row == 0 {
        return None;
    }
    Some(A1Cell {
        col,
        row,
        col_abs,
        row_abs,
    })
}

/// Parse an A1 range (`A1`, `A1:B2`, `$A$1:$B2`, `b2:a1`) into
/// `(col1, row1, col2, row2)` with the endpoints NORMALIZED so that
/// `(col1, row1)` is the min corner. Single-cell ranges are accepted (both
/// endpoints are the same cell). Returns `None` on any parse failure.
pub fn parse_a1_range(s: &str) -> Option<(u32, u32, u32, u32)> {
    let s = s.trim();
    let mut it = s.splitn(2, ':');
    let a = parse_a1_cell(it.next()?)?;
    let b = match it.next() {
        Some(rest) => parse_a1_cell(rest)?,
        None => a,
    };
    let (c1, r1) = (a.col.min(b.col), a.row.min(b.row));
    let (c2, r2) = (a.col.max(b.col), a.row.max(b.row));
    Some((c1, r1, c2, r2))
}

/// Format a normalized A1 range from 1-based coordinates. Single-cell ranges
/// collapse to the bare cell ref (Excel convention for sqref/merge refs).
pub fn format_a1_range(c1: u32, r1: u32, c2: u32, r2: u32) -> String {
    if c1 == c2 && r1 == r2 {
        return format!("{}{}", col_index_to_letters(c1), r1);
    }
    format!(
        "{}{}:{}{}",
        col_index_to_letters(c1),
        r1,
        col_index_to_letters(c2),
        r2
    )
}

/// The axis a [`Shift`] applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShiftAxis {
    /// Row numbers (InsertRows / DeleteRows).
    Rows,
    /// Column indices (InsertCols / DeleteCols).
    Cols,
}

/// A row/column shift to apply to references (one axis per shift).
///
/// `at` is the 1-based index of the insert/delete point; `count` is the
/// number of rows/columns inserted (or deleted when `delete` is true).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shift {
    /// The axis this shift acts on.
    pub axis: ShiftAxis,
    /// 1-based index of the insertion/deletion point.
    pub at: u32,
    /// Number of rows/columns inserted or deleted.
    pub count: u32,
    /// True when the shift deletes a span (false = inserts).
    pub delete: bool,
}

impl Shift {
    /// Insert `count` rows/cols at 1-based `at`.
    pub fn insert(axis: ShiftAxis, at: u32, count: u32) -> Self {
        Self {
            axis,
            at,
            count,
            delete: false,
        }
    }
    /// Delete `count` rows/cols starting at 1-based `at`.
    pub fn delete(axis: ShiftAxis, at: u32, count: u32) -> Self {
        Self {
            axis,
            at,
            count,
            delete: true,
        }
    }
    /// Last index of the deleted span (inclusive); insertions have no span.
    fn last(&self) -> u32 {
        self.at + self.count - 1
    }
}

/// Outcome of shifting one 1-based coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Coord {
    /// Coordinate stays where it is (insert: above the point; delete: above
    /// or INSIDE the deleted span — in-span refs go stale by design).
    Keep,
    /// Coordinate moves to the given 1-based index.
    New(u32),
}

/// Shift one 1-based coordinate on `shift`'s axis.
fn shift_coord(x: u32, shift: &Shift) -> Coord {
    if shift.delete {
        if x < shift.at {
            Coord::Keep
        } else if x <= shift.last() {
            // Inside the deleted span: refs here go stale (left unchanged).
            Coord::Keep
        } else {
            Coord::New(x - shift.count)
        }
    } else if x >= shift.at {
        Coord::New(x + shift.count)
    } else {
        Coord::Keep
    }
}

/// Outcome of applying a [`Shift`] to an A1 range token (mergeCell refs,
/// CF/DV sqref tokens, hyperlink refs, autoFilter refs, table refs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShiftOutcome {
    /// The whole range lies on one side of the shift point: it translates to
    /// the given range (delete: a partially-overlapping range shrinks to its
    /// remainder here too).
    Shift(String),
    /// The range spans an insertion point: its far edge expands by `count`
    /// (Excel behavior) — the given range is the expanded one.
    Expand(String),
    /// The range lies fully inside a deleted span (or shrinks to a single
    /// cell): drop the token.
    Remove,
    /// The range lies entirely above/left of the shift point: leave as-is.
    Unchanged,
}

/// Apply a [`Shift`] to an A1 range token with the merge/CF/DV/hyperlink/
/// autoFilter/table geometry:
///
/// * insert — entirely before the point: `Unchanged`; entirely at/after:
///   `Shift` (both endpoints translate); spanning: `Expand` (far edge grows
///   by `count`).
/// * delete — entirely before: `Unchanged`; fully inside the span: `Remove`;
///   entirely after: `Shift` (translate up/left); partial overlap: shrink to
///   the contiguous remainder, `Remove` when the remainder is a single cell
///   (a single-cell merge is invalid; the same rule is applied uniformly to
///   every token kind).
///
/// An unparseable token is left `Unchanged` (honest no-op, never corrupt).
pub fn shift_range_token(range: &str, shift: &Shift) -> ShiftOutcome {
    let (c1, r1, c2, r2) = match parse_a1_range(range) {
        Some(v) => v,
        None => return ShiftOutcome::Unchanged,
    };
    let (lo, hi) = if shift.axis == ShiftAxis::Rows {
        (r1, r2)
    } else {
        (c1, c2)
    };
    // Translate both endpoints by (dc, dr); saturating at u32 bounds.
    let translate = |dc: i64, dr: i64| -> Option<String> {
        let nc1 = u32::try_from(c1 as i64 + dc).ok()?;
        let nr1 = u32::try_from(r1 as i64 + dr).ok()?;
        let nc2 = u32::try_from(c2 as i64 + dc).ok()?;
        let nr2 = u32::try_from(r2 as i64 + dr).ok()?;
        Some(format_a1_range(nc1, nr1, nc2, nr2))
    };
    if !shift.delete {
        if hi < shift.at {
            return ShiftOutcome::Unchanged;
        }
        let d = shift.count as i64;
        if lo >= shift.at {
            // Entirely at/after the point: translate both endpoints.
            let (dc, dr) = if shift.axis == ShiftAxis::Cols {
                (d, 0)
            } else {
                (0, d)
            };
            return match translate(dc, dr) {
                Some(s) => ShiftOutcome::Shift(s),
                None => ShiftOutcome::Unchanged,
            };
        }
        // Spanning the insert point: expand the far edge by count.
        let (nc2, nr2) = if shift.axis == ShiftAxis::Cols {
            match c2.checked_add(shift.count) {
                Some(v) => (v, r2),
                None => return ShiftOutcome::Unchanged,
            }
        } else {
            match r2.checked_add(shift.count) {
                Some(v) => (c2, v),
                None => return ShiftOutcome::Unchanged,
            }
        };
        ShiftOutcome::Expand(format_a1_range(c1, r1, nc2, nr2))
    } else {
        // Delete.
        let last = shift.last();
        if hi < shift.at {
            return ShiftOutcome::Unchanged;
        }
        if lo >= shift.at && hi <= last {
            return ShiftOutcome::Remove;
        }
        let d = -(shift.count as i64);
        if lo > last {
            // Entirely after the span: translate up/left.
            let (dc, dr) = if shift.axis == ShiftAxis::Cols {
                (d, 0)
            } else {
                (0, d)
            };
            return match translate(dc, dr) {
                Some(s) => ShiftOutcome::Shift(s),
                None => ShiftOutcome::Unchanged,
            };
        }
        // Partial overlap: shrink to the contiguous remainder.
        let (nlo, nhi) = if lo < shift.at {
            if hi > last {
                // Deleted span strictly inside: remainder [lo, hi-count].
                (lo, hi - shift.count)
            } else {
                // Remainder [lo, at-1].
                (lo, shift.at - 1)
            }
        } else {
            // lo inside the span, hi beyond: remainder [at, hi-count].
            (shift.at, hi - shift.count)
        };
        if nlo == 0 || nhi == 0 || nhi < nlo {
            // Degenerate (empty / invalid) remainder: drop the token.
            return ShiftOutcome::Remove;
        }
        let (nc1, nr1, nc2, nr2) = if shift.axis == ShiftAxis::Cols {
            (nlo, r1, nhi, r2)
        } else {
            (c1, nlo, c2, nhi)
        };
        if nc1 == nc2 && nr1 == nr2 {
            // Single-cell remainder: an invalid merge; the token is removed
            // (the same rule applies uniformly to every token kind).
            return ShiftOutcome::Remove;
        }
        ShiftOutcome::Shift(format_a1_range(nc1, nr1, nc2, nr2))
    }
}

// ---------------------------------------------------------------------------
// Formula scanner
// ---------------------------------------------------------------------------

/// True when `c` may continue an unquoted sheet-name identifier.
fn ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

/// Match an unquoted identifier `[A-Za-z_][A-Za-z0-9_.]*` at `chars[i..]`;
/// returns its length in chars.
fn match_ident(chars: &[char], i: usize) -> Option<usize> {
    let c = *chars.get(i)?;
    if !(c.is_ascii_alphabetic() || c == '_') {
        return None;
    }
    let mut n = 1;
    while let Some(&nc) = chars.get(i + n) {
        if ident_char(nc) {
            n += 1;
        } else {
            break;
        }
    }
    Some(n)
}

/// Match a quoted sheet name `'...'!` at `chars[i..]` (the opening quote is
/// `chars[i]`). Returns the length INCLUDING the trailing `!`, plus the raw
/// (unescaped) inner text. `''` inside is an escaped quote.
fn match_quoted_qualifier(chars: &[char], i: usize) -> Option<(usize, String)> {
    debug_assert_eq!(chars.get(i), Some(&'\''));
    let mut j = i + 1;
    let mut inner = String::new();
    loop {
        match chars.get(j)? {
            '\'' => {
                if chars.get(j + 1) == Some(&'\'') {
                    inner.push('\'');
                    j += 2;
                } else {
                    break;
                }
            }
            &c => {
                inner.push(c);
                j += 1;
            }
        }
    }
    // j points at the closing quote; require '!' after it.
    if chars.get(j + 1) != Some(&'!') {
        return None;
    }
    Some((j + 2 - i, inner))
}

/// Match an unquoted 3-D prefix `Name:Name!` at `chars[i..]`; returns the
/// length including the trailing `!`.
fn match_3d_prefix(chars: &[char], i: usize) -> Option<usize> {
    let n1 = match_ident(chars, i)?;
    if chars.get(i + n1) != Some(&':') {
        return None;
    }
    let n2 = match_ident(chars, i + n1 + 1)?;
    if chars.get(i + n1 + 1 + n2) != Some(&'!') {
        return None;
    }
    Some(n1 + 1 + n2 + 1)
}

/// Match a cell ref (`$?L{1,3}$?D+`) at `chars[i..]`; returns its length.
fn match_cell_ref_raw(chars: &[char], i: usize) -> Option<usize> {
    let mut j = i;
    if chars.get(j) == Some(&'$') {
        j += 1;
    }
    let letters_start = j;
    while j < chars.len() && chars[j].is_ascii_alphabetic() && j - letters_start < MAX_COL_LETTERS {
        j += 1;
    }
    if j == letters_start {
        return None;
    }
    if chars.get(j) == Some(&'$') {
        j += 1;
    }
    let digits_start = j;
    while j < chars.len() && chars[j].is_ascii_digit() {
        j += 1;
    }
    if j == digits_start {
        return None;
    }
    Some(j - i)
}

/// True when a bare cell ref may start at `chars[i]`: the preceding char (if
/// any) must not continue an identifier or a number (guards `1.5E2`,
/// `ABCD1` sub-token matches, `T.A1`).
fn bare_ref_boundary_ok(chars: &[char], i: usize) -> bool {
    match i.checked_sub(1).and_then(|k| chars.get(k)) {
        Some(&c) => !(c.is_ascii_alphanumeric() || c == '_' || c == '.'),
        None => true,
    }
}

/// One endpoint of a matched ref expression: source span + parsed cell.
#[derive(Clone, Copy)]
struct RefEndpoint {
    start: usize,
    len: usize,
    cell: A1Cell,
}

/// A cell ref (plus optional `:cellref` range) matched at `chars[i..]`.
struct RefExpr {
    /// Total length consumed (ref or range).
    len: usize,
    first: RefEndpoint,
    /// The second endpoint, when a `:` range followed.
    second: Option<RefEndpoint>,
}

/// Parse the cell ref source text at endpoint `e`.
fn endpoint_source(chars: &[char], e: &RefEndpoint) -> String {
    chars[e.start..e.start + e.len].iter().collect()
}

/// Match `[cellref][:cellref]` at `chars[i..]` (no qualifier, no boundary
/// guard). Returns `None` when no cell ref matches or a match is directly
/// followed by `(` (a function name, not a cell ref).
fn match_ref_expr(chars: &[char], i: usize) -> Option<RefExpr> {
    let len = match_cell_ref_raw(chars, i)?;
    let end = i + len;
    if chars.get(end) == Some(&'(') {
        return None; // function name, not a cell ref
    }
    let src1: String = chars[i..end].iter().collect();
    let first = RefEndpoint {
        start: i,
        len,
        cell: parse_a1_cell(&src1)?,
    };
    let second = if chars.get(end) == Some(&':') {
        let len2 = match_cell_ref_raw(chars, end + 1)?;
        let end2 = end + 1 + len2;
        if chars.get(end2) == Some(&'(') {
            return None;
        }
        let src2: String = chars[end + 1..end2].iter().collect();
        Some(RefEndpoint {
            start: end + 1,
            len: len2,
            cell: parse_a1_cell(&src2)?,
        })
    } else {
        None
    };
    let total = second.as_ref().map(|s| s.start + s.len - i).unwrap_or(len);
    Some(RefExpr {
        len: total,
        first,
        second,
    })
}

/// Rebuild a (possibly shifted) cell ref, preserving `$` anchors; unchanged
/// refs keep their original text byte-for-byte, shifted refs render with
/// uppercase column letters. `$`-anchored components never shift.
fn render_cell(original: &str, cell: &A1Cell, shift: &Shift, allowed: bool) -> String {
    if !allowed {
        return original.to_string();
    }
    let (col, row) = if shift.axis == ShiftAxis::Rows {
        let r = if cell.row_abs {
            cell.row
        } else {
            match shift_coord(cell.row, shift) {
                Coord::Keep => cell.row,
                Coord::New(v) => v,
            }
        };
        (cell.col, r)
    } else {
        let c = if cell.col_abs {
            cell.col
        } else {
            match shift_coord(cell.col, shift) {
                Coord::Keep => cell.col,
                Coord::New(v) => v,
            }
        };
        (c, cell.row)
    };
    if col == cell.col && row == cell.row {
        return original.to_string();
    }
    format!(
        "{}{}{}{}",
        if cell.col_abs { "$" } else { "" },
        col_index_to_letters(col).to_uppercase(),
        if cell.row_abs { "$" } else { "" },
        row
    )
}

/// Emit the ref expression at `chars[i..]` (shifting per `allowed`), append
/// it to `out`, and return the new index.
fn emit_ref_at(chars: &[char], i: usize, allowed: bool, shift: &Shift, out: &mut String) -> usize {
    if let Some(expr) = match_ref_expr(chars, i) {
        out.push_str(&render_cell(
            &endpoint_source(chars, &expr.first),
            &expr.first.cell,
            shift,
            allowed,
        ));
        if let Some(second) = expr.second {
            out.push(':');
            out.push_str(&render_cell(
                &endpoint_source(chars, &second),
                &second.cell,
                shift,
                allowed,
            ));
        }
        return i + expr.len;
    }
    i
}

/// Shift the A1-style refs inside one formula string.
///
/// `current_sheet` is the worksheet's name (compared case-insensitively
/// against sheet qualifiers). Rules (ECMA-376 / Excel semantics):
///
/// * Unqualified refs and refs qualified with `current_sheet` shift; refs
///   qualified with another sheet do NOT.
/// * `$`-anchored components (`$1`, `$A`) do NOT shift.
/// * Ranges shift per endpoint (an endpoint inside a deleted span goes stale,
///   i.e. is left textually unchanged).
/// * 3-D refs (`Sheet1:Sheet3!A1`, `'S1:S2'!A1`) are NOT shifted.
/// * Double-quoted string literals (with `""` escapes) are never touched.
/// * Whole-column/row refs (`A:A`, `1:1`) and structured table refs are not
///   matched at all — they pass through unchanged.
/// * Everything outside refs is preserved byte-for-byte.
pub fn shift_formula_refs(formula: &str, current_sheet: &str, shift: &Shift) -> String {
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // String literal: copy verbatim ('' escape inside).
        if c == '"' {
            out.push(c);
            i += 1;
            while i < chars.len() {
                if chars[i] == '"' {
                    out.push('"');
                    i += 1;
                    if chars.get(i) == Some(&'"') {
                        out.push('"');
                        i += 1;
                        continue;
                    }
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        // 3-D prefix (unquoted): copy as-is plus the following ref expression.
        if let Some(n3) = match_3d_prefix(&chars, i) {
            for &ch in &chars[i..i + n3] {
                out.push(ch);
            }
            i = emit_ref_at(&chars, i + n3, false, shift, &mut out);
            continue;
        }
        // Quoted sheet qualifier.
        if c == '\'' {
            if let Some((qlen, inner)) = match_quoted_qualifier(&chars, i) {
                for &ch in &chars[i..i + qlen] {
                    out.push(ch);
                }
                // A colon inside the quotes makes it a 3-D sheet range.
                let allowed = !inner.contains(':') && inner.eq_ignore_ascii_case(current_sheet);
                i = emit_ref_at(&chars, i + qlen, allowed, shift, &mut out);
                continue;
            }
            // Not a qualifier — copy the quote and continue.
            out.push(c);
            i += 1;
            continue;
        }
        // Unquoted sheet qualifier: IDENT '!'
        if c.is_ascii_alphabetic() || c == '_' {
            if let Some(idlen) = match_ident(&chars, i) {
                if chars.get(i + idlen) == Some(&'!') {
                    let ident: String = chars[i..i + idlen].iter().collect();
                    for &ch in &chars[i..i + idlen + 1] {
                        out.push(ch);
                    }
                    let allowed = ident.eq_ignore_ascii_case(current_sheet);
                    i = emit_ref_at(&chars, i + idlen + 1, allowed, shift, &mut out);
                    continue;
                }
            }
        }
        // Bare cell ref (with the identifier/number boundary guard).
        if (c.is_ascii_alphabetic() || c == '$') && bare_ref_boundary_ok(&chars, i) {
            let next = emit_ref_at(&chars, i, true, shift, &mut out);
            if next > i {
                i = next;
                continue;
            }
        }
        // Anything else: copy one char.
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- column letter helpers ------------------------------------------------

    #[test]
    fn col_letters_roundtrip() {
        assert_eq!(col_letters_to_index("A"), Some(1));
        assert_eq!(col_letters_to_index("Z"), Some(26));
        assert_eq!(col_letters_to_index("AA"), Some(27));
        assert_eq!(col_letters_to_index("AB"), Some(28));
        assert_eq!(col_letters_to_index("XFD"), Some(16384));
        assert_eq!(col_index_to_letters(1), "A");
        assert_eq!(col_index_to_letters(26), "Z");
        assert_eq!(col_index_to_letters(27), "AA");
        assert_eq!(col_index_to_letters(28), "AB");
        assert_eq!(col_index_to_letters(16384), "XFD");
        for idx in [1u32, 26, 27, 52, 702, 703, 16383, 16384] {
            let letters = col_index_to_letters(idx);
            assert_eq!(
                col_letters_to_index(&letters),
                Some(idx),
                "roundtrip {}",
                idx
            );
        }
        assert_eq!(col_letters_to_index(""), None);
        assert_eq!(col_letters_to_index("A1"), None);
        assert_eq!(col_index_to_letters(0), "");
    }

    // -- A1 parsing -----------------------------------------------------------

    #[test]
    fn parse_a1_cell_basics() {
        let c = parse_a1_cell("A1").unwrap();
        assert_eq!((c.col, c.row, c.col_abs, c.row_abs), (1, 1, false, false));
        let c = parse_a1_cell("AA105").unwrap();
        assert_eq!((c.col, c.row), (27, 105));
        let c = parse_a1_cell("$A$1").unwrap();
        assert_eq!((c.col, c.row, c.col_abs, c.row_abs), (1, 1, true, true));
        let c = parse_a1_cell("B$2").unwrap();
        assert!(!c.col_abs && c.row_abs);
        let c = parse_a1_cell("$C3").unwrap();
        assert!(c.col_abs && !c.row_abs);
        assert_eq!(parse_a1_cell("A"), None);
        assert_eq!(parse_a1_cell("1"), None);
        assert_eq!(parse_a1_cell("A0"), None);
        assert_eq!(parse_a1_cell("A1B2"), None);
        assert_eq!(parse_a1_cell("Sheet1!A1"), None);
        assert_eq!(parse_a1_cell("A1:B2"), None);
        assert_eq!(parse_a1_cell(""), None);
    }

    #[test]
    fn parse_a1_range_normalizes() {
        assert_eq!(parse_a1_range("A1:B2"), Some((1, 1, 2, 2)));
        assert_eq!(parse_a1_range("B2:A1"), Some((1, 1, 2, 2)));
        assert_eq!(parse_a1_range("A1"), Some((1, 1, 1, 1)));
        assert_eq!(parse_a1_range("$A$1:$B$2"), Some((1, 1, 2, 2)));
        assert_eq!(parse_a1_range("AA1:XFD16384"), Some((27, 1, 16384, 16384)));
        assert_eq!(parse_a1_range("garbage"), None);
        assert_eq!(parse_a1_range("A1:"), None);
        assert_eq!(parse_a1_range(":A1"), None);
        assert_eq!(format_a1_range(27, 3, 28, 9), "AA3:AB9");
    }

    // -- shift_range_token ----------------------------------------------------

    #[test]
    fn range_token_insert_geometry() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 2);
        // entirely above -> unchanged
        assert_eq!(shift_range_token("A1:B2", &s), ShiftOutcome::Unchanged);
        // entirely at/after -> shift
        assert_eq!(
            shift_range_token("A3:B5", &s),
            ShiftOutcome::Shift("A5:B7".to_string())
        );
        // spanning -> expand far edge
        assert_eq!(
            shift_range_token("A1:B5", &s),
            ShiftOutcome::Expand("A1:B7".to_string())
        );
        // single cell at/after -> shift; above -> unchanged
        assert_eq!(
            shift_range_token("D4", &s),
            ShiftOutcome::Shift("D6".to_string())
        );
        assert_eq!(shift_range_token("D1", &s), ShiftOutcome::Unchanged);
        // columns axis
        let sc = Shift::insert(ShiftAxis::Cols, 2, 1);
        assert_eq!(shift_range_token("A1:A5", &sc), ShiftOutcome::Unchanged);
        assert_eq!(
            shift_range_token("B1:C3", &sc),
            ShiftOutcome::Shift("C1:D3".to_string())
        );
        assert_eq!(
            shift_range_token("A1:C3", &sc),
            ShiftOutcome::Expand("A1:D3".to_string())
        );
        // beyond-Z columns
        let sc2 = Shift::insert(ShiftAxis::Cols, 27, 1);
        assert_eq!(
            shift_range_token("AA1:AB2", &sc2),
            ShiftOutcome::Shift("AB1:AC2".to_string())
        );
        // unparseable -> unchanged
        assert_eq!(shift_range_token("nope", &s), ShiftOutcome::Unchanged);
    }

    #[test]
    fn range_token_delete_geometry() {
        let s = Shift::delete(ShiftAxis::Rows, 3, 2); // deletes rows 3-4
                                                      // entirely above -> unchanged
        assert_eq!(shift_range_token("A1:B2", &s), ShiftOutcome::Unchanged);
        // fully inside -> remove
        assert_eq!(shift_range_token("A3:B4", &s), ShiftOutcome::Remove);
        assert_eq!(shift_range_token("A3:B3", &s), ShiftOutcome::Remove);
        // entirely below -> shift up
        assert_eq!(
            shift_range_token("A5:B10", &s),
            ShiftOutcome::Shift("A3:B8".to_string())
        );
        // partial: top part kept [lo, at-1]
        assert_eq!(
            shift_range_token("A1:B4", &s),
            ShiftOutcome::Shift("A1:B2".to_string())
        );
        // partial: bottom part kept, shifted up [at, hi-count]
        assert_eq!(
            shift_range_token("A3:B10", &s),
            ShiftOutcome::Shift("A3:B8".to_string())
        );
        // partial: span strictly inside -> [lo, hi-count]
        assert_eq!(
            shift_range_token("A1:B10", &s),
            ShiftOutcome::Shift("A1:B8".to_string())
        );
        // single-row remainder is still a valid multi-column merge -> shift
        assert_eq!(
            shift_range_token("A2:B4", &s),
            ShiftOutcome::Shift("A2:B2".to_string())
        ); // [2,2] x cols A-B
        assert_eq!(
            shift_range_token("A3:B5", &s),
            ShiftOutcome::Shift("A3:B3".to_string())
        ); // [3,3] x cols A-B
           // true single-cell remainder (single col AND single row) -> removed
        assert_eq!(shift_range_token("A2:A4", &s), ShiftOutcome::Remove); // A2:A2
                                                                          // columns axis, beyond Z
        let sc = Shift::delete(ShiftAxis::Cols, 27, 1); // deletes column AA
        assert_eq!(shift_range_token("Y1:Z2", &sc), ShiftOutcome::Unchanged);
        assert_eq!(
            shift_range_token("AA1:AB2", &sc),
            ShiftOutcome::Shift("AA1:AA2".to_string())
        ); // single col x 2 rows -> valid merge
        assert_eq!(
            shift_range_token("AB1:AC2", &sc),
            ShiftOutcome::Shift("AA1:AB2".to_string())
        );
        assert_eq!(
            shift_range_token("Z1:AB2", &sc),
            ShiftOutcome::Shift("Z1:AA2".to_string())
        );
        // single-cell remainder on the columns axis too (single col AND row)
        assert_eq!(
            shift_range_token("Z1:AA1", &Shift::delete(ShiftAxis::Cols, 27, 1)),
            ShiftOutcome::Remove
        );
    }

    // -- formula scanner ------------------------------------------------------

    #[test]
    fn formula_unchanged_text_preserved() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 1);
        // no refs at all
        assert_eq!(shift_formula_refs("SUM(1,2,3)", "Sheet1", &s), "SUM(1,2,3)");
        // operators and function names with digits are untouched
        assert_eq!(
            shift_formula_refs("LOG10(2)+ATAN2(1,2)^2", "Sheet1", &s),
            "LOG10(2)+ATAN2(1,2)^2"
        );
        // scientific-notation literal is not a ref
        assert_eq!(shift_formula_refs("1.5E2+2", "Sheet1", &s), "1.5E2+2");
    }

    #[test]
    fn formula_string_literals_untouched() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 5);
        assert_eq!(
            shift_formula_refs("CONCAT(\"A1:B2\",A1)", "Sheet1", &s),
            "CONCAT(\"A1:B2\",A6)"
        );
        // escaped quote inside a string literal
        assert_eq!(
            shift_formula_refs("IF(A1=\"x\"\"y\",\"A9\",A1)", "Sheet1", &s),
            "IF(A6=\"x\"\"y\",\"A9\",A6)"
        );
    }

    #[test]
    fn formula_dollar_anchored_preserved() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 2);
        assert_eq!(
            shift_formula_refs("$A$1+$A3+A$1+A1", "Sheet1", &s),
            "$A$1+$A5+A$1+A3"
        );
        let sc = Shift::insert(ShiftAxis::Cols, 2, 1);
        assert_eq!(
            shift_formula_refs("$A1+A$1+B1+$B$1", "Sheet1", &sc),
            "$A1+A$1+C1+$B$1"
        );
    }

    #[test]
    fn formula_cross_sheet_untouched() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 5);
        assert_eq!(
            shift_formula_refs("Sheet2!A1+A1", "Sheet1", &s),
            "Sheet2!A1+A6"
        );
        assert_eq!(
            shift_formula_refs("SHEET2!A1+A1", "Sheet1", &s),
            "SHEET2!A1+A6"
        );
        // quoted current sheet name shifts; quoted other sheet does not
        assert_eq!(
            shift_formula_refs("'Sheet1'!A1+'Sheet 2'!B2+A1", "Sheet1", &s),
            "'Sheet1'!A6+'Sheet 2'!B2+A6"
        );
        // case-insensitive current-sheet match
        assert_eq!(
            shift_formula_refs("'SHEET1'!A1+A1", "sheet1", &s),
            "'SHEET1'!A6+A6"
        );
    }

    #[test]
    fn formula_ranges_shift_per_endpoint() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 1);
        assert_eq!(
            shift_formula_refs("SUM(A1:A5)+SUM(C3:C4)", "Sheet1", &s),
            "SUM(A1:A6)+SUM(C4:C5)"
        );
        // delete: endpoint inside the span goes stale (kept unchanged)
        let d = Shift::delete(ShiftAxis::Rows, 3, 1);
        assert_eq!(
            shift_formula_refs("SUM(A1:A5)+SUM(A3:A5)+A7", "Sheet1", &d),
            "SUM(A1:A4)+SUM(A3:A4)+A6"
        );
    }

    #[test]
    fn formula_3d_refs_untouched() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 5);
        assert_eq!(
            shift_formula_refs("Sheet1:Sheet3!A1+SUM(Sheet1:Sheet3!A1:B2)+A1", "Sheet1", &s),
            "Sheet1:Sheet3!A1+SUM(Sheet1:Sheet3!A1:B2)+A6"
        );
        // quoted 3-D (colon inside the quotes)
        assert_eq!(
            shift_formula_refs("'S1:S2'!A1+A1", "Sheet1", &s),
            "'S1:S2'!A1+A6"
        );
    }

    #[test]
    fn formula_whole_column_refs_untouched() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 1);
        assert_eq!(
            shift_formula_refs("SUM(A:A)+SUM(1:1)", "Sheet1", &s),
            "SUM(A:A)+SUM(1:1)"
        );
        let sc = Shift::insert(ShiftAxis::Cols, 2, 1);
        assert_eq!(shift_formula_refs("SUM(A:A)", "Sheet1", &sc), "SUM(A:A)");
    }

    #[test]
    fn formula_beyond_z_columns() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 1);
        assert_eq!(
            shift_formula_refs("AA1+AB2+XFD1048576", "Sheet1", &s),
            "AA2+AB3+XFD1048577"
        );
        let sc = Shift::insert(ShiftAxis::Cols, 26, 1); // insert at Z
        assert_eq!(shift_formula_refs("Y1+Z1+AA1", "Sheet1", &sc), "Y1+AA1+AB1");
    }

    #[test]
    fn formula_case_and_anchor_render() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 1);
        // unchanged refs keep their original text byte-for-byte (case too)
        assert_eq!(shift_formula_refs("a1+A1", "Sheet1", &s), "a1+A1");
        // shifted refs render with uppercase column letters
        let s1 = Shift::insert(ShiftAxis::Rows, 1, 1);
        assert_eq!(shift_formula_refs("a1", "Sheet1", &s1), "A2");
        // anchored components never shift
        let sc = Shift::insert(ShiftAxis::Cols, 1, 1);
        assert_eq!(shift_formula_refs("$a$1+a1", "Sheet1", &sc), "$a$1+B1");
    }

    #[test]
    fn formula_ref_after_error_token_untouched() {
        let s = Shift::insert(ShiftAxis::Rows, 1, 5);
        // "#REF!" acts as a qualifier-like token; nothing follows it, so it
        // passes through and the next real ref still shifts.
        assert_eq!(
            shift_formula_refs("SUM(#REF!)+A1", "Sheet1", &s),
            "SUM(#REF!)+A6"
        );
    }

    #[test]
    fn shift_coord_helpers() {
        let s = Shift::insert(ShiftAxis::Rows, 3, 2);
        assert_eq!(shift_coord(2, &s), Coord::Keep);
        assert_eq!(shift_coord(3, &s), Coord::New(5));
        let d = Shift::delete(ShiftAxis::Rows, 3, 2);
        assert_eq!(shift_coord(2, &d), Coord::Keep);
        assert_eq!(shift_coord(3, &d), Coord::Keep); // stale
        assert_eq!(shift_coord(5, &d), Coord::New(3));
    }
}
