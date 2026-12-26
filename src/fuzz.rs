//! Entry points of the fuzz targets in `fuzz/` (`cargo +nightly fuzz run
//! <target>`). Compiled only under `cfg(fuzzing)`, which cargo-fuzz sets.

/// Decodes `data` as a record, its labels alone, a row and a value; each
/// must return `None` on malformed bytes, never panic. A value that is read
/// is measured as it is built, and is written and read back unchanged.
pub fn record_decode(data: &[u8]) {
    use crate::types::record;
    let _ = record::decode(data);
    let _ = record::decode_labels(data);
    let _ = (record::decode_row(data), record::row_built(data));
    if let Some((v, n)) = record::decode_value(data) {
        let (_, measured) = record::value_built(data).expect("the bytes of a value");
        assert_eq!(n, measured);
        stored(&v);
    }
}

/// Writes `v` in the record encoding and reads it back: an equal value (bit
/// equality, NaN for NaN).
fn stored(v: &crate::types::Value) {
    let mut bytes = Vec::new();
    crate::types::record::encode_value(v, &mut bytes).expect("a value that was read is written");
    let (back, n) = crate::types::record::decode_value(&bytes).expect("the bytes just written");
    assert_eq!(n, bytes.len());
    assert!(crate::types::lexical::bit_eq(v, &back), "{v:?} -> {back:?}");
}

/// Tokenizes `data` (invalid UTF-8 replaced by U+FFFD) and checks that
/// the tokens tile the text in order, each on character boundaries, or
/// that the error points at a character of the text.
pub fn lexer(data: &[u8]) {
    let text = String::from_utf8_lossy(data);
    use crate::query::lexer::LexError;
    match crate::query::lexer::tokenize(&text, None) {
        Ok(tokens) => {
            let mut end = 0;
            for t in &tokens {
                let (start, stop) = (t.span.start.offset as usize, t.span.end.offset as usize);
                assert!(end <= start && start <= stop && stop <= text.len());
                assert!(text.is_char_boundary(start) && text.is_char_boundary(stop));
                end = stop;
            }
        }
        Err(LexError::Stopped(_)) => unreachable!("no request is stopped"),
        Err(LexError::Character(at)) => {
            let at = at.offset as usize;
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
    let _ = crate::query::binder::bind(&text, &program, &mut tx, &session, &Default::default());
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
const TYPE_NAMES: [&str; 27] = [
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
    "DECIMAL",
    "FLOAT128",
    "FLOAT256",
    "LIST<DECIMAL>",
];

/// Reads `data` as a type name and a lexical form (rmp #56): the text
/// before the first line feed is the type name, the rest the form; without
/// a line feed the first byte picks a type name and the rest is the form.
/// The reader never panics, and a form it accepts is written again, in text
/// and in the record encoding, and reads back to an equal value (bit
/// equality, NaN for NaN).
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
        // A text of FLOAT256 may be a FLOAT: a form is read as its value's
        // own type, which is the one that is written beside it.
        let back = parse(&TypeName::of(&v), &again).expect("a written form reads back");
        assert!(bit_eq(&v, &back), "{text:?} -> {again:?}");
        stored(&v);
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

/// Sends a sequence of requests to a server endpoint and reads all it
/// answers (rmp #524): `data` picks the version and the sizes of the pieces,
/// then one request after another, whose fields are usually well formed. The
/// server never panics and always ends the connection; it answers the
/// requests in order, one summary each, and stops early only after a
/// `FAILURE`; and it leaves no transaction open. The database lives in
/// `LPG_FUZZ_DIR`, as that of [`binder`].
#[cfg(feature = "bolt")]
pub fn bolt_server(data: &[u8]) {
    server::run(data);
}

#[cfg(feature = "bolt")]
mod server {
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::runtime::Runtime;

    use crate::api::{Database, Limits, Options, Parameters, Session};
    use crate::auth::{Action, Authenticated, Authoriser, BoxFuture, Object};
    use crate::bolt::framing::{Dechunker, frame};
    use crate::bolt::packstream::{self as ps, Limits as Bounds, Reader};
    use crate::bolt::{Server, Version, tag, value};
    use crate::types::Value;

    const OWNER: &str = "fuzz";

    /// The statements of `RUN`. Each is short, also a hundred times in a row.
    const STATEMENTS: [&str; 16] = [
        "RETURN 1 AS x",
        "RETURN $x AS x",
        "FOR i IN [1, 2, 3, 4, 5, 6, 7, 8, 9] RETURN i",
        "FOR i IN [2, 1, 0, 1] RETURN 2 / i AS x",
        "FOR i IN [2, 1, 0, 1] RETURN 2 / i AS x LIMIT 2",
        "INSERT (:N {i: 1})",
        "INSERT (n:N {i: $x}) RETURN n",
        "INSERT (:N)-[:R {i: 1}]->(:M)",
        "MATCH (n) RETURN n",
        "MATCH p = (a)-[e]->(b) RETURN p, e",
        "MATCH (n:N) SET n.i = $x",
        "MATCH (n) DETACH DELETE n RETURN n",
        "MATCH (n) DELETE n",
        "START TRANSACTION",
        "this is no statement",
        "",
    ];

    /// Everything is allowed to a client that names the password.
    struct Open;

    impl Authoriser for Open {
        fn authenticate<'a>(
            &'a self,
            _: &'a str,
            credentials: &'a str,
        ) -> BoxFuture<'a, Option<Authenticated>> {
            let known = credentials.ends_with("yes").then(|| Authenticated {
                principal: OWNER.to_owned(),
                home_schema: None,
                home_graph: None,
            });
            Box::pin(async move { known })
        }

        fn impersonate<'a>(&'a self, _: &'a str, target: &'a str) -> BoxFuture<'a, Option<String>> {
            Box::pin(async move { (target != "nobody").then(|| target.to_owned()) })
        }

        fn authorise<'a>(
            &'a self,
            _: &'a str,
            _: Action,
            _: &'a Object,
            _: &'a str,
        ) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
    }

    struct World {
        rt: Runtime,
        server: Server,
        session: Session,
    }

    fn world() -> &'static World {
        static WORLD: OnceLock<World> = OnceLock::new();
        WORLD.get_or_init(|| {
            let dir = std::env::var("LPG_FUZZ_DIR").expect("LPG_FUZZ_DIR names a directory");
            let dir = std::path::Path::new(&dir).join(std::process::id().to_string());
            std::fs::create_dir_all(&dir).expect("create the fuzz database directory");
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("a runtime");
            let (server, session) = rt.block_on(async {
                let auth = Arc::new(Open);
                let storage = Arc::new(crate::storage::FsStorage);
                let db =
                    Database::create(&dir, storage, 64 << 20, OWNER, Options::new(auth.clone()))
                        .await
                        .expect("create the fuzz database");
                let session = db.session(OWNER, None, None).await.expect("a session");
                let limits = Limits {
                    time: Some(Duration::from_secs(2)),
                    ..Limits::default()
                };
                (Server::new(db, "fuzz:7687", limits, auth), session)
            });
            World {
                rt,
                server,
                session,
            }
        })
    }

    fn text(s: &str) -> Value {
        Value::string(s)
    }

    fn map(fields: &[(&str, Value)]) -> Value {
        let fields = fields.iter();
        Value::Record(fields.map(|(k, v)| (Arc::from(*k), v.clone())).collect())
    }

    /// The bytes of `data`, 0 after its end.
    struct Bytes<'a>(&'a [u8]);

    impl Bytes<'_> {
        fn next(&mut self) -> u8 {
            let Some((&first, rest)) = self.0.split_first() else {
                return 0;
            };
            self.0 = rest;
            first
        }

        /// `n` bytes, or those that are left.
        fn take(&mut self, n: usize) -> &[u8] {
            let (some, rest) = self.0.split_at(n.min(self.0.len()));
            self.0 = rest;
            some
        }

        fn int(&mut self) -> Value {
            let b = self.next();
            Value::Int(i64::from(b.cast_signed()))
        }
    }

    /// The next request, as a message.
    fn request(b: &mut Bytes<'_>, version: Version) -> Vec<u8> {
        let kind = b.next();
        let token = map(&[
            ("scheme", text("basic")),
            ("principal", text(OWNER)),
            ("credentials", text(if kind < 128 { "yes" } else { "no" })),
        ]);
        let (tag, fields) = match kind % 24 {
            0..=5 => {
                let gql = STATEMENTS[usize::from(b.next()) % STATEMENTS.len()];
                let mut extra = Vec::new();
                if kind >= 192 {
                    extra.push(("mode", text("r")));
                    extra.push(("tx_timeout", b.int()));
                }
                let x = [("x", b.int())];
                let x = if kind & 32 == 0 { &x[..] } else { &[] };
                (tag::RUN, vec![text(gql), map(x), map(&extra)])
            }
            i @ 6..=11 => {
                let mut extra = vec![("n", if i < 9 { Value::Int(-1) } else { b.int() })];
                if kind >= 192 {
                    extra.push(("qid", b.int()));
                }
                let tag = if i % 3 == 2 { tag::DISCARD } else { tag::PULL };
                (tag, vec![map(&extra)])
            }
            12 | 13 => (tag::BEGIN, vec![map(&[])]),
            14 => (tag::COMMIT, vec![]),
            15 => (tag::ROLLBACK, vec![]),
            16 | 17 => (tag::RESET, vec![]),
            18 => (tag::LOGOFF, vec![]),
            19 => (tag::LOGON, vec![token]),
            20 => (tag::TELEMETRY, vec![b.int()]),
            21 => {
                let none = Value::List(Vec::new().into());
                (tag::ROUTE, vec![map(&[]), none, map(&[])])
            }
            22 => (tag::GOODBYE, vec![]),
            // Any bytes, at least one: an empty message is a no-op.
            _ => {
                let n = usize::from(b.next() % 64);
                let mut raw = b.take(n).to_vec();
                if raw.is_empty() {
                    raw.push(kind);
                }
                return raw;
            }
        };
        message(tag, &fields, version)
    }

    /// Whether the connection ends at `request` without an answer: a
    /// `GOODBYE`, or a message that `version` does not have (TS-22 States).
    fn ends(request: &[u8], version: Version) -> bool {
        let mut r = Reader::new(request, version, Bounds::AUTHENTICATED);
        let Ok((tag, _)) = r.message() else {
            return false;
        };
        match tag {
            tag::HELLO | tag::RESET | tag::RUN | tag::BEGIN | tag::COMMIT => false,
            tag::ROLLBACK | tag::DISCARD | tag::PULL | tag::ROUTE => false,
            tag::LOGON | tag::LOGOFF => version < Version::new(5, 1),
            tag::TELEMETRY => version < Version::new(5, 4),
            _ => true,
        }
    }

    fn message(tag: u8, fields: &[Value], version: Version) -> Vec<u8> {
        let mut out = Vec::new();
        ps::structure(
            &mut out,
            tag,
            u8::try_from(fields.len()).expect("few fields"),
        );
        for f in fields {
            value::encode(&mut out, f, version, None, usize::MAX).expect("a plain value");
        }
        out
    }

    pub(super) fn run(data: &[u8]) {
        let mut b = Bytes(data);
        let first = b.next();
        let version = Version::SUPPORTED[usize::from(first & 0x3F) % Version::SUPPORTED.len()];
        let (pipe, piece) = (64 << (b.next() % 8), usize::from(b.next()) * 16 + 1);
        let mut requests = Vec::new();
        let old = version == Version::new(5, 0);
        let token = [
            ("scheme", text("basic")),
            ("principal", text(OWNER)),
            ("credentials", text("yes")),
        ];
        // One time in four the first request is any.
        if first & 0xC0 != 0 {
            let mut hello = vec![("user_agent", text("fuzz/1"))];
            if version >= Version::new(5, 3) {
                hello.push(("bolt_agent", map(&[("product", text("fuzz/1"))])));
            }
            if old {
                hello.extend(token.clone());
            }
            requests.push(message(tag::HELLO, &[map(&hello)], version));
            if !old {
                requests.push(message(tag::LOGON, &[map(&token)], version));
            }
        }
        while !b.0.is_empty() && requests.len() < 100 {
            requests.push(request(&mut b, version));
        }
        let goodbye = message(tag::GOODBYE, &[], version);
        let asked = requests.iter().position(|r| ends(r, version));
        let asked = asked.unwrap_or(requests.len());
        requests.push(goodbye);
        let mut bytes = vec![0x60, 0x60, 0xB0, 0x17, 0, 0, version.minor, version.major];
        bytes.extend_from_slice(&[0; 12]);
        requests.iter().for_each(|r| frame(r, &mut bytes));

        let w = world();
        w.rt.block_on(async {
            let answers = converse(&w.server, pipe, piece, bytes);
            let answers = tokio::time::timeout(Duration::from_secs(60), answers).await;
            check(
                &answers.expect("the server ends the connection"),
                version,
                asked,
            );
            let open = w.session.list_transactions().await.expect("a list");
            assert!(open.is_empty(), "transactions left open: {open:?}");
            // The next input starts from an empty graph.
            for gql in ["MATCH (n) RETURN n LIMIT 1", "MATCH (n) DETACH DELETE n"] {
                let mut rows = w.session.execute(gql, Parameters::new()).await.expect(gql);
                if rows.next().await.expect(gql).is_none() {
                    break;
                }
            }
        });
    }

    /// Sends `bytes` in pieces and returns all that the server sends.
    async fn converse(server: &Server, pipe: usize, piece: usize, bytes: Vec<u8>) -> Vec<u8> {
        let (ours, theirs) = tokio::io::duplex(pipe);
        let server = server.clone();
        let serving = tokio::spawn(async move { server.serve(theirs).await });
        let (mut read, mut write) = tokio::io::split(ours);
        let sending = tokio::spawn(async move {
            for p in bytes.chunks(piece) {
                if write.write_all(p).await.is_err() {
                    break;
                }
            }
            write
        });
        let mut answers = Vec::new();
        read.read_to_end(&mut answers).await.expect("a pipe");
        // The server has said all: it now waits for this side to close.
        sending.abort();
        drop((sending.await, read));
        serving.await.expect("no panic");
        answers
    }

    /// `answers` are the handshake and at most one summary for each of the
    /// `asked` requests; fewer only when the last one is a `FAILURE`.
    fn check(answers: &[u8], version: Version, asked: usize) {
        assert_eq!(answers[..4], [0, 0, version.minor, version.major]);
        let mut rest = &answers[4..];
        let mut chunks = Dechunker::new(Bounds::AUTHENTICATED.message);
        let (mut summaries, mut last) = (0, tag::SUCCESS);
        while !rest.is_empty() {
            if chunks.message().is_empty() && rest.starts_with(&[0, 0]) {
                rest = &rest[2..];
                continue;
            }
            let (taken, whole) = chunks.advance(rest).expect("chunks");
            rest = &rest[taken..];
            if !whole {
                assert!(rest.is_empty(), "a message goes on");
                break;
            }
            let mut r = Reader::new(chunks.message(), version, Bounds::AUTHENTICATED);
            let (tag, fields) = r.message().expect("a message");
            for _ in 0..fields {
                r.data().expect("a value");
            }
            r.finish().expect("nothing after the message");
            chunks.release();
            if tag != tag::RECORD {
                assert!(matches!(tag, tag::SUCCESS | tag::FAILURE | tag::IGNORED));
                (summaries, last) = (summaries + 1, tag);
            }
        }
        assert!(
            summaries <= asked,
            "{summaries} answers to {asked} requests"
        );
        assert!(
            summaries == asked || last == tag::FAILURE,
            "{summaries} answers to {asked} requests, the last {last:#x}"
        );
    }
}
