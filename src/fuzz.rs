//! Entry points of the fuzz targets in `fuzz/` (`cargo +nightly fuzz run
//! <target>`). Compiled only under `cfg(fuzzing)`, which cargo-fuzz sets.

/// Decodes `data` as a record, and its labels alone; both must return
/// `None` on malformed bytes, never panic.
pub fn record_decode(data: &[u8]) {
    let _ = crate::types::record::decode(data);
    let _ = crate::types::record::decode_labels(data);
}

/// Tokenizes `data` (invalid UTF-8 replaced by U+FFFD) and checks that
/// the tokens tile the text in order, each on character boundaries, or
/// that the error points at a character of the text.
pub fn lexer(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    match crate::query::lexer::tokenize(&text) {
        Ok(tokens) => {
            let mut end = 0;
            for t in &tokens {
                let (start, stop) = (t.span.start.offset as usize, t.span.end.offset as usize);
                assert!(end <= start && start <= stop && stop <= text.len());
                assert!(text.is_char_boundary(start) && text.is_char_boundary(stop));
                end = stop;
            }
        }
        Err(e) => {
            let at = e.at.offset as usize;
            assert!(at < text.len() && text.is_char_boundary(at));
        }
    }
}

/// Parses `data` (invalid UTF-8 replaced by U+FFFD): the parser returns
/// a program or a 42001 error positioned in the text, never panics and
/// never overflows the stack.
pub fn parser(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    if let Err(e) = crate::query::parser::parse_program(&text) {
        assert_eq!(e.code(), "42001");
        let p = e.position().expect("a syntax error has a position");
        assert!(p.offset <= text.len() && text.is_char_boundary(p.offset));
    }
}

/// Parses `data` (invalid UTF-8 replaced by U+FFFD) and binds every
/// program the parser accepts, in a fresh transaction of one database
/// created at the first call (rmp #43): the binder returns a bound program
/// or an error, never panics. The database lives in `LPG_FUZZ_DIR/<pid>`,
/// one subdirectory per process, so that the concurrent children of
/// libFuzzer's fork mode do not share one database; `LPG_FUZZ_DIR` is a
/// directory under `/tmp/lpgram` that the caller creates and deletes.
pub fn binder(data: &[u8]) {
    use crate::storage::engine::Engine;
    use std::sync::OnceLock;
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    let text = String::from_utf8_lossy(data);
    let Ok(program) = crate::query::parser::parse_program(&text) else {
        return;
    };
    let e = ENGINE.get_or_init(|| {
        let dir = std::env::var("LPG_FUZZ_DIR").expect("LPG_FUZZ_DIR names a directory");
        let dir = std::path::Path::new(&dir).join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).expect("create the fuzz database directory");
        Engine::create(
            &dir,
            std::sync::Arc::new(crate::storage::FsStorage),
            64 << 20,
            "fuzz",
            std::sync::Arc::new(NoMetrics),
        )
        .expect("create the fuzz database")
    });
    let mut tx = e.begin(crate::tx::Isolation::Serializable).expect("begin");
    let session = crate::query::binder::SessionCtx::new("fuzz");
    let _ = crate::query::binder::bind(&text, &program, &mut tx, &session);
    tx.abort();
}

/// A metrics sink that keeps nothing.
struct NoMetrics;

impl crate::obs::MetricsSink for NoMetrics {
    fn counter(&self, _: &'static str, _: u64) {}
    fn gauge(&self, _: &'static str, _: u64) {}
    fn histogram(&self, _: &'static str, _: u64) {}
}

/// The type names the `lexical_parse` target picks from by its first
/// byte when its input holds no line feed.
const TYPE_NAMES: [&str; 23] = [
    "NULL",
    "BOOLEAN",
    "INTEGER",
    "FLOAT",
    "STRING",
    "BYTES",
    "DATE",
    "LOCAL TIME",
    "ZONED TIME",
    "LOCAL DATETIME",
    "ZONED DATETIME",
    "DURATION(YEAR TO MONTH)",
    "DURATION(DAY TO SECOND)",
    "POINT",
    "LIST<ANY>",
    "LIST<INTEGER>",
    "LIST<LIST<STRING>>",
    "RECORD",
    "NODE",
    "RELATIONSHIP",
    "PATH",
    "LIST<DATE>",
    "DURATION",
];

/// Reads `data` as a type name and a lexical form (rmp #56): the text
/// before the first line feed is the type name, the rest the form; without
/// a line feed the first byte picks a type name and the rest is the form.
/// The reader never panics, and a form it accepts is written again and
/// reads back to an equal value (bit equality, NaN for NaN).
pub fn lexical_parse(data: &[u8]) {
    use crate::types::lexical::{TypeName, bit_eq, lexical, parse};
    let (t, text) = match data.iter().position(|&b| b == b'\n') {
        Some(i) => (
            String::from_utf8_lossy(&data[..i]).into_owned(),
            String::from_utf8_lossy(&data[i + 1..]).into_owned(),
        ),
        None => match data.split_first() {
            Some((b, rest)) => (
                TYPE_NAMES[usize::from(*b) % TYPE_NAMES.len()].to_owned(),
                String::from_utf8_lossy(rest).into_owned(),
            ),
            None => return,
        },
    };
    let Some(t) = TypeName::parse(&t) else {
        return;
    };
    if let Some(v) = parse(&t, &text) {
        let again = lexical(&v);
        let back = parse(&t, &again).expect("a written form reads back");
        assert!(bit_eq(&v, &back), "{text:?} -> {again:?}");
    }
}

/// Reads `data` as a native dump (rmp #57): never panics; a damaged dump
/// fails with an error.
pub fn dump_read(data: &[u8]) {
    let _ = crate::ops::bulk::dump::read_all(data);
}

/// Reads `data` as a CSV node file and as an edge file (rmp #59): never
/// panics.
pub fn csv_read(data: &[u8]) {
    let _ = crate::ops::bulk::csv::read_all(data);
}

/// Reads `data` as a JSON Lines input (rmp #59): never panics.
pub fn jsonl_read(data: &[u8]) {
    let _ = crate::ops::bulk::jsonl::read_all(data);
}

/// Reads `data` as a GraphML document (rmp #59): never panics.
pub fn graphml_read(data: &[u8]) {
    let _ = crate::ops::bulk::graphml::read_all(data);
}

/// Reads `data` after its first byte, which picks the version and the
/// limits, as one message of PackStream: as a message of any structure and
/// as a parameter. A parameter that is read is written and read back
/// unchanged, and its size is within the limits of values.
#[cfg(feature = "bolt")]
pub fn bolt_packstream(data: &[u8]) {
    use crate::bolt::packstream::{Limits, Reader};
    use crate::bolt::{Version, value};
    let Some((&first, data)) = data.split_first() else {
        return;
    };
    let version = Version::SUPPORTED[usize::from(first & 0x7F) % Version::SUPPORTED.len()];
    let limits = if first & 0x80 == 0 {
        Limits::AUTHENTICATED
    } else {
        Limits::UNAUTHENTICATED
    };
    let mut message = Reader::new(data, version, limits);
    if let Ok((_, fields)) = message.message() {
        let _ = (0..fields).try_for_each(|_| message.data().map(drop));
    }
    let mut reader = Reader::new(data, version, limits);
    let Ok(v) = reader.parameter() else { return };
    let _ = reader.finish();
    crate::types::limits::enter(&v, crate::types::limits::MAX_BYTES).expect("within the limits");
    let mut bytes = Vec::new();
    value::encode(&mut bytes, &v, version, None, usize::MAX).expect("every parameter can be sent");
    let mut again = Reader::new(&bytes, version, Limits::AUTHENTICATED);
    let back = again.parameter().expect("the bytes just written");
    again.finish().expect("nothing after the value");
    let mut second = Vec::new();
    value::encode(&mut second, &back, version, None, usize::MAX).expect("as before");
    assert_eq!(bytes, second);
}

/// Splits `data` after its first byte into messages, whole and in pieces of
/// the size that the first byte gives: the same messages, or the same
/// error, and none over the limit.
#[cfg(feature = "bolt")]
pub fn bolt_framing(data: &[u8]) {
    use crate::bolt::framing::{Dechunker, frame};
    const LIMIT: usize = 1000;
    fn messages<'a>(pieces: impl Iterator<Item = &'a [u8]>) -> (Vec<Vec<u8>>, bool) {
        let mut d = Dechunker::new(LIMIT);
        let mut out = Vec::new();
        for mut piece in pieces {
            while !piece.is_empty() {
                match d.advance(piece) {
                    Ok((used, whole)) => {
                        assert!(used > 0 && (whole || used == piece.len()));
                        if whole {
                            out.push(d.message().to_vec());
                            d.release();
                        }
                        piece = &piece[used..];
                    }
                    Err(_) => return (out, true),
                }
            }
        }
        (out, false)
    }
    let Some((&size, data)) = data.split_first() else {
        return;
    };
    let whole = messages(std::iter::once(data));
    assert!(whole.0.iter().all(|m| (1..=LIMIT).contains(&m.len())));
    assert_eq!(whole, messages(data.chunks(usize::from(size).max(1))));
    let mut framed = Vec::new();
    whole.0.iter().for_each(|m| frame(m, &mut framed));
    assert_eq!((whole.0, false), messages(std::iter::once(&framed[..])));
}

/// Gives `data` to both roles of the handshake, whole and byte by byte: the
/// same answer and the same outcome, which is a supported version or none.
#[cfg(feature = "bolt")]
pub fn bolt_handshake(data: &[u8]) {
    use crate::bolt::Version;
    use crate::bolt::handshake::{Client, Server, Step};
    type Outcome = (Option<Step>, usize, Vec<u8>);
    fn run(
        data: &[u8],
        piece: usize,
        mut step: impl FnMut(&[u8], &mut Vec<u8>) -> Step,
    ) -> Outcome {
        let (mut out, mut taken, mut have) = (Vec::new(), 0, 0);
        loop {
            match step(&data[taken..have], &mut out) {
                Step::More(0) if have == data.len() => return (None, taken, out),
                Step::More(0) => have = (have + piece).min(data.len()),
                Step::More(n) => taken += n,
                Step::Refused => return (Some(Step::Refused), taken, out),
                Step::Agreed(n, v) => {
                    assert!(Version::SUPPORTED.contains(&v));
                    return (Some(Step::Agreed(0, v)), taken + n, out);
                }
            }
        }
    }
    let run_server = |piece| {
        let mut s = Server::default();
        run(data, piece, move |b, out| s.advance(b, out))
    };
    let run_client = |piece| {
        let mut c = Client::start(&mut Vec::new());
        run(data, piece, move |b, out| c.advance(b, out))
    };
    assert_eq!(run_server(1), run_server(data.len().max(1)));
    assert_eq!(run_client(1), run_client(data.len().max(1)));
}
