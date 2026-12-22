// Copyright the zu authors. Licensed under the Apache License, Version 2.0
// (see `LICENSE-APACHE` at the repository root).
//
//! Unicode normalization (UAX #15) for GQL `NORMALIZE` and `IS NORMALIZED`
//! (rmp #42).
//!
//! Copied from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0),
//! `crates/zu-common/src/unicode.rs` (algorithm and tests) and
//! `crates/zu-common/src/unicode/generated.rs` (tables, Unicode 16.0.0,
//! machine-written by zu from the Unicode Character Database).
//! Adapted: the normal form is the AST's [`NormalForm`]; the canonical order
//! sorts each run of marks with the standard library; zu's identifier tables
//! and functions are not copied (lpg's lexer has its own, TS-19).

mod tables;

use crate::query::ast::NormalForm;
use tables::{CANONICAL, CCC, COMPATIBILITY, COMPOSITION, DECOMPOSED};

/// Whether the form composes after decomposing.
fn composes(form: NormalForm) -> bool {
    matches!(form, NormalForm::Nfc | NormalForm::Nfkc)
}

/// Whether the form decomposes by compatibility rather than only
/// canonically.
fn compatibility(form: NormalForm) -> bool {
    matches!(form, NormalForm::Nfkc | NormalForm::Nfkd)
}

/// The first Hangul syllable, the first leading jamo, the first vowel
/// jamo, and the trailing jamo base, which sits one below the first
/// trailing jamo so that a zero index means no trailing jamo at all.
const S_BASE: u32 = 0xAC00;
const L_BASE: u32 = 0x1100;
const V_BASE: u32 = 0x1161;
const T_BASE: u32 = 0x11A7;
const L_COUNT: u32 = 19;
const V_COUNT: u32 = 21;
const T_COUNT: u32 = 28;
const N_COUNT: u32 = V_COUNT * T_COUNT;
const S_COUNT: u32 = L_COUNT * N_COUNT;

/// The canonical combining class of a character, zero for a starter.
fn ccc(c: char) -> u8 {
    match CCC.binary_search_by_key(&c, |&(k, _)| k) {
        Ok(i) => CCC[i].1,
        Err(_) => 0,
    }
}

/// The fully expanded decomposition of a character, or `None` for a
/// character that is its own decomposition.
fn decomposition(c: char, compatibility: bool) -> Option<&'static [char]> {
    let table = if compatibility {
        COMPATIBILITY
    } else {
        CANONICAL
    };
    let i = table.binary_search_by_key(&c, |&(k, _, _)| k).ok()?;
    let (_, at, len) = table[i];
    Some(&DECOMPOSED[at as usize..at as usize + len as usize])
}

/// The primary composite of a starter and a following character, or
/// `None` when the pair does not compose. Hangul is arithmetic; the rest
/// is the table, which already has the composition exclusions taken out
/// of it, so a pair that is in it composes.
fn compose_pair(first: char, second: char) -> Option<char> {
    let (a, b) = (first as u32, second as u32);
    if (L_BASE..L_BASE + L_COUNT).contains(&a) && (V_BASE..V_BASE + V_COUNT).contains(&b) {
        let syllable = S_BASE + ((a - L_BASE) * V_COUNT + (b - V_BASE)) * T_COUNT;
        return char::from_u32(syllable);
    }
    if (S_BASE..S_BASE + S_COUNT).contains(&a)
        && (a - S_BASE).is_multiple_of(T_COUNT)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&b)
    {
        return char::from_u32(a + (b - T_BASE));
    }
    COMPOSITION
        .binary_search_by_key(&(first, second), |&(x, y, _)| (x, y))
        .ok()
        .map(|i| COMPOSITION[i].2)
}

/// Writes the decomposition of one character, Hangul by arithmetic and
/// everything else by table.
fn decompose_char(out: &mut Vec<char>, c: char, compatibility: bool) {
    let u = c as u32;
    if (S_BASE..S_BASE + S_COUNT).contains(&u) {
        let index = u - S_BASE;
        let (l, v, t) = (
            L_BASE + index / N_COUNT,
            V_BASE + (index % N_COUNT) / T_COUNT,
            index % T_COUNT,
        );
        out.extend(char::from_u32(l));
        out.extend(char::from_u32(v));
        if t != 0 {
            out.extend(char::from_u32(T_BASE + t));
        }
        return;
    }
    match decomposition(c, compatibility) {
        Some(chars) => out.extend_from_slice(chars),
        None => out.push(c),
    }
}

/// Sorts each run of combining marks by combining class, stably, which
/// is what makes two strings that differ only in the order they wrote
/// their marks in normalize to the same string. A starter ends a run,
/// and marks of equal class keep their order.
///
/// zu sorts by insertion, which is quadratic in a run, and a string may be
/// one run of any length (rmp #417): each run goes to the standard library's
/// stable sort, which also inserts when the run is short.
fn canonical_order(chars: &mut [char]) {
    for run in chars.split_mut(|c| ccc(*c) == 0) {
        if run.len() > 1 {
            run.sort_by_key(|c| ccc(*c));
        }
    }
}

/// The canonical composition algorithm of UAX 15. Each character is
/// tried against the last starter, and a character is blocked from that
/// starter when something already stands between them whose combining
/// class is not lower than its own. A character that composes is folded
/// into the starter and does not stand between anything.
fn compose(chars: Vec<char>) -> Vec<char> {
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut starter: Option<usize> = None;
    let mut previous = 0u8;
    let mut anything_since_starter = false;
    for c in chars {
        let class = ccc(c);
        if let Some(at) = starter
            && !(anything_since_starter && previous >= class)
            && let Some(composed) = compose_pair(out[at], c)
        {
            out[at] = composed;
            continue;
        }
        if class == 0 {
            starter = Some(out.len());
            anything_since_starter = false;
        } else {
            anything_since_starter = true;
        }
        previous = class;
        out.push(c);
    }
    out
}

/// The bytes [`normalize`] allocates for `s` at most, its answer included
/// (rmp #415).
///
/// A normal form may be 11 times as long as the string (Unicode Standard
/// Annex #15, "Maximum Expansion Factors"), so its characters are counted,
/// at the cost of decomposing twice; a string of ASCII is only copied.
pub(crate) fn normalize_bytes(s: &str, form: NormalForm) -> u64 {
    if s.is_ascii() {
        return s.len() as u64;
    }
    let (mut n, mut utf8, mut one) = (0, 0, Vec::new());
    for c in s.chars() {
        one.clear();
        decompose_char(&mut one, c, compatibility(form));
        n += one.len();
        utf8 += one.iter().map(|c| c.len_utf8()).sum::<usize>();
    }
    // The decomposed characters, in a vector that starts at the string's
    // bytes and doubles; the composed ones; the answer, which doubles.
    let chars = if n > s.len() { 2 * n } else { s.len() };
    (4 * (chars + n) + 2 * utf8) as u64
}

/// The string in the normal form asked for.
///
/// A string of ASCII is in every normal form already, and that is the
/// common case in a database, so it is the case that costs a scan and no
/// allocation beyond the answer.
pub(crate) fn normalize(s: &str, form: NormalForm) -> String {
    if s.is_ascii() {
        return s.to_string();
    }
    let mut chars = Vec::with_capacity(s.len());
    for c in s.chars() {
        decompose_char(&mut chars, c, compatibility(form));
    }
    canonical_order(&mut chars);
    if composes(form) {
        chars = compose(chars);
    }
    chars.into_iter().collect()
}

/// Whether the string is already in the normal form asked for.
///
/// The standard defines the predicate as the string being equal to its
/// own normalization, and that is how it is answered here rather than
/// through the quick-check properties. A quick check is a fourth table
/// and a second algorithm to be wrong in, and it answers `maybe` often
/// enough that the normalization runs anyway.
pub(crate) fn is_normalized(s: &str, form: NormalForm) -> bool {
    if s.is_ascii() {
        return true;
    }
    normalize(s, form) == s
}

#[cfg(test)]
mod framework_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_already_in_every_form() {
        for form in [
            NormalForm::Nfc,
            NormalForm::Nfd,
            NormalForm::Nfkc,
            NormalForm::Nfkd,
        ] {
            assert_eq!(normalize("ab", form), "ab");
            assert!(is_normalized("ab", form));
        }
    }

    #[test]
    fn a_letter_and_its_accent_are_one_character_composed_and_two_decomposed() {
        assert_eq!(normalize("e\u{301}", NormalForm::Nfc), "\u{e9}");
        assert_eq!(normalize("\u{e9}", NormalForm::Nfd), "e\u{301}");
        assert!(is_normalized("\u{e9}", NormalForm::Nfc));
        assert!(!is_normalized("\u{e9}", NormalForm::Nfd));
    }

    /// rmp #417: one run of a million marks, alternately above and below,
    /// is ordered by class, each class in the order of the text; sorting it
    /// by insertion took 2.5 * 10^11 exchanges.
    #[test]
    fn a_long_run_of_marks_is_ordered() {
        const N: usize = 250_000;
        // Classes 230, 220, 230 and 220.
        let marks = "\u{301}\u{323}\u{300}\u{331}".repeat(N);
        let want = format!(
            "e{}{}o{}{}",
            "\u{323}\u{331}".repeat(N),
            "\u{301}\u{300}".repeat(N),
            "\u{323}\u{331}".repeat(N),
            "\u{301}\u{300}".repeat(N),
        );
        assert!(normalize(&format!("e{marks}o{marks}"), NormalForm::Nfd) == want);
    }

    #[test]
    fn compatibility_is_the_only_form_that_loses_the_formatting() {
        // U+FB01 is the fi ligature and U+00BD is one half. Neither has
        // a canonical decomposition, because a ligature is not the same
        // character as the letters it draws.
        assert_eq!(normalize("\u{fb01}", NormalForm::Nfc), "\u{fb01}");
        assert_eq!(normalize("\u{fb01}", NormalForm::Nfkc), "fi");
        assert_eq!(normalize("\u{bd}", NormalForm::Nfkd), "1\u{2044}2");
    }

    #[test]
    fn marks_sort_by_combining_class_and_keep_their_order_inside_a_class() {
        // U+0328 is ogonek, class 202, and U+0301 is acute, class 230.
        // Written the other way round they normalize to the same string.
        assert_eq!(
            normalize("a\u{301}\u{328}", NormalForm::Nfd),
            "a\u{328}\u{301}"
        );
        assert_eq!(
            normalize("a\u{301}\u{328}", NormalForm::Nfc),
            normalize("a\u{328}\u{301}", NormalForm::Nfc)
        );
    }

    #[test]
    fn a_hangul_syllable_is_arithmetic_in_both_directions() {
        assert_eq!(normalize("\u{ac00}", NormalForm::Nfd), "\u{1100}\u{1161}");
        assert_eq!(normalize("\u{1100}\u{1161}", NormalForm::Nfc), "\u{ac00}");
        assert_eq!(
            normalize("\u{d4db}", NormalForm::Nfd),
            "\u{1111}\u{1171}\u{11b6}"
        );
        assert_eq!(
            normalize("\u{1111}\u{1171}\u{11b6}", NormalForm::Nfc),
            "\u{d4db}"
        );
    }

    #[test]
    fn an_excluded_composition_stays_apart() {
        // U+0958 is in the composition exclusion list, so NFC leaves the
        // decomposed pair alone rather than putting it back together.
        assert_eq!(normalize("\u{958}", NormalForm::Nfc), "\u{915}\u{93c}");
        assert_eq!(
            normalize("\u{915}\u{93c}", NormalForm::Nfc),
            "\u{915}\u{93c}"
        );
    }

    #[test]
    fn a_blocked_mark_does_not_reach_the_starter() {
        // U+0344 decomposes to two marks of the same class, and the
        // second cannot compose with the a because the first blocks it.
        assert_eq!(
            normalize("a\u{308}\u{301}", NormalForm::Nfc),
            "\u{e4}\u{301}"
        );
        assert_eq!(
            normalize("a\u{328}\u{301}", NormalForm::Nfc),
            "\u{105}\u{301}"
        );
    }
}
