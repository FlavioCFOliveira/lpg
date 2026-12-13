//! Seeded names of labels, edge types and property keys (TS-30
//! Generators; rmp #103).
//!
//! As Lucene's `TestUtil.randomUnicodeString` and `randomRealisticUnicodeString`
//! draw from several classes of text so that rare code points are tested
//! (Lucene @ `3d903e3`, Apache-2.0,
//! `lucene/test-framework/src/java/org/apache/lucene/tests/util/TestUtil.java`),
//! a name is drawn from one of seven classes ([`NameClass`]), each a
//! shape a GQL delimited identifier accepts and the bulk formats carry:
//! plain identifiers, non-ASCII text (combining marks and astral code
//! points included), GQL reserved words in any case, names of one
//! character, names of spaces only, names holding the punctuation the
//! formats escape (`:`, `;`, `\`, the three quotes), and long names.
//! No name holds a control character, U+FFFE or U+FFFF (XML 1.0 excludes
//! most of them, so GraphML refuses them) or an empty string (GQL's
//! delimited identifier is not empty).

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

/// The class of a name: what makes it a test input of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NameClass {
    /// ASCII letters, digits and `_`, two to twelve characters, starting
    /// with a letter, not a reserved word.
    Plain,
    /// At least one non-ASCII character.
    Unicode,
    /// A GQL reserved word (`src/query/lexer/keywords.rs`), in some case.
    Reserved,
    /// One ASCII character: the shortest name.
    Short,
    /// Spaces only: the name next to the empty one.
    Space,
    /// ASCII text holding a character the formats or GQL escape.
    Punctuation,
    /// 200 to 255 ASCII bytes.
    Long,
}

impl NameClass {
    /// Every class.
    pub(crate) const ALL: [NameClass; 7] = [
        NameClass::Plain,
        NameClass::Unicode,
        NameClass::Reserved,
        NameClass::Short,
        NameClass::Space,
        NameClass::Punctuation,
        NameClass::Long,
    ];

    /// Its name, as the coverage tests count it.
    #[must_use]
    pub(crate) fn name(self) -> &'static str {
        match self {
            NameClass::Plain => "plain",
            NameClass::Unicode => "unicode",
            NameClass::Reserved => "reserved",
            NameClass::Short => "short",
            NameClass::Space => "space",
            NameClass::Punctuation => "punctuation",
            NameClass::Long => "long",
        }
    }
}

/// Reserved words of GQL (`src/query/lexer/keywords.rs`, generated from
/// `GQL.g4`), the ones a statement generator also writes.
const RESERVED: [&str; 16] = [
    "MATCH", "RETURN", "INSERT", "DELETE", "SET", "REMOVE", "WHERE", "NULL", "TRUE", "GRAPH",
    "NODE", "EDGE", "TYPE", "VALUE", "ANY", "SELECT",
];

/// Non-ASCII stems: Latin with diacritics, a combining mark, Greek,
/// CJK, an astral symbol, an emoji, right-to-left text.
const UNICODE: [&str; 9] = [
    "é",
    "Ünïcödé",
    "a\u{301}",
    "λόγος",
    "名前",
    "𝄞",
    "😀",
    "שלום",
    "Straße",
];

/// ASCII names holding a character a format or GQL escapes.
const PUNCTUATION: [&str; 10] = [
    "C:D", "E;F\\", "a`b", "it's", "a\"b", "x.y", "a&b", "a b", "-x", "{k}",
];

const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";

/// A name of a class drawn uniformly.
pub(crate) fn name(rng: &mut ChaCha8Rng) -> String {
    let c = NameClass::ALL[rng.random_range(0..NameClass::ALL.len())];
    name_of(rng, c)
}

/// A name of class `class`; [`classify`] gives `class` back.
pub(crate) fn name_of(rng: &mut ChaCha8Rng, class: NameClass) -> String {
    let alnum = |rng: &mut ChaCha8Rng| char::from(ALNUM[rng.random_range(0..ALNUM.len())]);
    match class {
        NameClass::Plain => loop {
            let n = rng.random_range(2..=12);
            let mut s = String::with_capacity(n);
            s.push(char::from(rng.random_range(b'a'..=b'z')));
            for _ in 1..n {
                s.push(alnum(rng));
            }
            if !is_reserved(&s) {
                return s;
            }
        },
        NameClass::Unicode => {
            let mut s = UNICODE[rng.random_range(0..UNICODE.len())].to_owned();
            if rng.random_bool(0.5) {
                s.push(alnum(rng));
            }
            s
        }
        NameClass::Reserved => {
            let w = RESERVED[rng.random_range(0..RESERVED.len())];
            match rng.random_range(0..3) {
                0 => w.to_owned(),
                1 => w.to_ascii_lowercase(),
                _ => {
                    let mut s = w.to_ascii_lowercase();
                    s[..1].make_ascii_uppercase();
                    s
                }
            }
        }
        NameClass::Short => alnum(rng).to_string(),
        NameClass::Space => " ".repeat(rng.random_range(1..=3)),
        NameClass::Punctuation => PUNCTUATION[rng.random_range(0..PUNCTUATION.len())].to_owned(),
        NameClass::Long => (0..rng.random_range(200..=255))
            .map(|_| alnum(rng))
            .collect(),
    }
}

fn is_reserved(s: &str) -> bool {
    RESERVED.iter().any(|w| w.eq_ignore_ascii_case(s))
}

/// The class of `name`: the first that applies of long, Unicode, space,
/// short, reserved, punctuation and plain.
#[must_use]
pub(crate) fn classify(name: &str) -> NameClass {
    if name.len() >= 200 {
        NameClass::Long
    } else if !name.is_ascii() {
        NameClass::Unicode
    } else if name.bytes().all(|b| b == b' ') {
        NameClass::Space
    } else if name.len() == 1 {
        NameClass::Short
    } else if is_reserved(name) {
        NameClass::Reserved
    } else if name
        .bytes()
        .any(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
    {
        NameClass::Punctuation
    } else {
        NameClass::Plain
    }
}

/// `name` as a GQL accent-quoted identifier: in backticks, a backtick
/// doubled and a backslash escaped (`src/query/lexer/mod.rs`, `quoted`).
#[must_use]
pub(crate) fn quote(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('`');
    for c in name.chars() {
        match c {
            '`' => out.push_str("``"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('`');
    out
}
