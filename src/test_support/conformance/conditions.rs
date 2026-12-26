//! Every condition of ISO/IEC 39075 (rmp #593): the statement or the event
//! that raises it, or the rule that makes it unreachable in lpg.
//!
//! [`TABLE`] has one line per class and subclass of the conditions insert,
//! which [`crate::gqlstatus::iso_conditions`] holds. The tests check that no
//! code is missing, that each statement raises its code, and that the table
//! "ISO conditions" of `docs/technical-spec/interfaces.md` says the same. Run
//! `the_document_has_the_table` with `LPG_UPDATE_CONDITIONS=1` to write it.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::gqlstatus::iso_conditions;
use crate::storage::FsStorage;
use crate::storage::fault::{FaultStorage, Kind};
use crate::sync::Arc;
use crate::test_support::algo::AllowAll;
use crate::test_support::{OWNER, lpg_test, no_flush};
use crate::types::Value;
use crate::{Database, Error, Options, Parameters, Session};

const CAP: u64 = 32 << 20;

/// How lpg comes to a condition.
#[derive(Debug, Clone, Copy)]
enum How {
    /// The last text raises it, after the others in the same session, with
    /// `$n` = -1. The code is that of the error, of its cause, or of a status
    /// of the summary.
    By(&'static [&'static str]),
    /// An event that is no statement alone; the test
    /// `events_raise_their_conditions` makes it.
    Event(&'static str),
    /// It cannot be raised, for this reason.
    Never(&'static str),
}

use How::{By, Event, Never};

const SUBCLASS: &str = "lpg always raises a subclass, or a Neo4j code of the class";
const MEMORY: &str = "the maximum is 2^32 - 1 (IL001), which the memory cap precedes (51N72)";

/// Every condition, in the order of the insert.
const TABLE: &[(&str, How)] = &[
    ("00000", By(&["RETURN 1 AS x"])),
    ("00001", By(&["INSERT (:P)"])),
    ("01000", Never(SUBCLASS)),
    ("01004", By(&["RETURN CAST('abc   ' AS STRING(3)) AS x"])),
    ("01G03", By(&["DROP GRAPH IF EXISTS none"])),
    ("01G04", By(&["DROP GRAPH TYPE IF EXISTS none"])),
    (
        "01G11",
        By(&["INSERT (:P)", "MATCH (p:P) RETURN SUM(p.x) AS x"]),
    ),
    ("02000", By(&["MATCH (p:None) RETURN p"])),
    ("03000", Never("lpg has no informational condition")),
    ("08000", Event("a request on a closed session")),
    (
        "08007",
        Event("a commit whose record fails to reach stable storage"),
    ),
    (
        "22000",
        By(&["RETURN VALUE {FOR i IN [1, 2] RETURN i} AS x"]),
    ),
    ("22001", By(&["RETURN CAST('abcdef' AS STRING(3)) AS x"])),
    ("22003", By(&["RETURN CAST(1000 AS INT8) AS x"])),
    ("22004", By(&["RETURN CAST(NULL AS INT NOT NULL) AS x"])),
    ("22007", By(&["RETURN DATE '2024-13-45' AS x"])),
    (
        "22008",
        By(&["RETURN DATE '9999-12-31' + DURATION 'P1D' AS x"]),
    ),
    ("22011", By(&["RETURN LEFT('abc', -1) AS x"])),
    ("22012", By(&["RETURN 1 / 0 AS x"])),
    (
        "22015",
        By(&["RETURN DURATION 'P1Y' * 1000000000000000000 AS x"]),
    ),
    ("22018", By(&["RETURN CAST('a' AS INT) AS x"])),
    ("2201E", By(&["RETURN LN(0) AS x"])),
    ("2201F", By(&["RETURN POWER(0, -1) AS x"])),
    ("22027", By(&["RETURN TRIM(BOTH 'ab' FROM 'abcba') AS x"])),
    (
        "2202F",
        Never("GQL has no array type: a list that is too long raises 22G0B"),
    ),
    ("22G02", By(&["MATCH (p) RETURN p LIMIT $n"])),
    ("22G03", By(&["RETURN CAST(1 AS DATE) AS x"])),
    (
        "22G04",
        Never("values that are not comparable compare as false or null (IV002)"),
    ),
    ("22G05", By(&["RETURN DATE({\"yer\": 2024}) AS x"])),
    (
        "22G06",
        By(&["RETURN DATE({\"year\": 2024, \"month\": 13, \"day\": 1}) AS x"]),
    ),
    ("22G07", By(&["RETURN DURATION({\"yeas\": 1}) AS x"])),
    (
        "22G0B",
        By(&["RETURN CAST([1, 2, 3] AS LIST<INT>[2]) AS x"]),
    ),
    ("22G0C", By(&["RETURN CAST([1, 'a'] AS LIST<INT>) AS x"])),
    (
        "22G0F",
        By(&["MATCH SHORTEST 0 (a)-[:R]->{1,5}(b) RETURN a"]),
    ),
    ("22G0H", By(&["RETURN DURATION 'a' AS x"])),
    (
        "22G0M",
        By(&["INSERT (:P)", "MATCH (p:P) SET p.x = 1, p.x = 2"]),
    ),
    ("22G0N", Never("a node may have no label")),
    ("22G0P", Never(MEMORY)),
    (
        "22G0Q",
        Never("the statement is refused before it runs, with 42006"),
    ),
    (
        "22G0R",
        Never("the statement is refused before it runs, with 42007"),
    ),
    ("22G0S", Never(MEMORY)),
    ("22G0T", Never(MEMORY)),
    ("22G0U", By(&["RETURN {a: 1} = {b: 1} AS x"])),
    (
        "22G0V",
        By(&["INSERT (:P)", "MATCH (p:P) RETURN CAST(p AS ANY EDGE) AS x"]),
    ),
    (
        "22G0W",
        By(&["INSERT (:P)", "MATCH (p:P) RETURN CAST(p AS NODE :Q) AS x"]),
    ),
    (
        "22G0X",
        By(&["RETURN CAST({a: 'x'} AS RECORD {a :: INT}) AS x"]),
    ),
    (
        "22G0Y",
        By(&["RETURN CAST({a: 1} AS RECORD {a :: INT, b :: INT}) AS x"]),
    ),
    (
        "22G0Z",
        By(&[
            "INSERT (:P {i: 1})-[:R]->(:P {i: 2})-[:R]->(:P {i: 3})",
            "MATCH (a {i: 1})-[e]->(b)-[]->(c) RETURN PATH [b, e, c] AS x",
        ]),
    ),
    (
        "22G10",
        Never("a path has no maximum length; the memory cap precedes any (51N72)"),
    ),
    (
        "22G11",
        By(&[
            "INSERT (:P {x: 1})",
            "MATCH (p:P) DETACH DELETE p RETURN p.x AS x",
        ]),
    ),
    (
        "22G12",
        Never("the insert gives 22G03 the same name, and lpg raises 22G03, as Neo4j does"),
    ),
    (
        "22G13",
        By(&["MATCH (a)-[e]->{2,3}(b) FILTER e.x = 1 RETURN a"]),
    ),
    (
        "22G14",
        By(&["RETURN DURATION_BETWEEN(DATE '2024-01-01', TIME '10:00:00') AS x"]),
    ),
    ("25000", Never(SUBCLASS)),
    ("25G01", By(&["START TRANSACTION", "START TRANSACTION"])),
    (
        "25G02",
        Never("a transaction may mix catalog and data statements (GP18)"),
    ),
    ("25G03", By(&["START TRANSACTION READ ONLY", "INSERT (:P)"])),
    (
        "25G04",
        Never("a transaction may use several graphs (GT03)"),
    ),
    ("2D000", By(&["COMMIT"])),
    (
        "40000",
        Never("a transaction that must be retried fails with Neo4j's 25N11 or 50N05 (TS-15)"),
    ),
    (
        "40003",
        Never("a commit whose outcome is unknown fails with 08007 (TS-16)"),
    ),
    ("42000", By(&["RETURN 1 AS a, 2 AS a"])),
    ("42001", By(&["RETURN"])),
    ("42002", By(&["RETURN x"])),
    (
        "42004",
        Never("identifiers are confusable only if they are equal (IW014)"),
    ),
    ("42006", By(&["INSERT (:P)-[]->(:P)"])),
    ("42007", By(&["INSERT (:P)-[:A&B]->(:P)"])),
    ("42008", Never(MEMORY)),
    ("42009", Never("a node may have no label")),
    ("42010", Never(MEMORY)),
    ("42011", Never(MEMORY)),
    ("42012", By(&["CREATE GRAPH TYPE t {(=> :A)}"])),
    ("42013", By(&[KEYS])),
    ("42014", By(&["CREATE GRAPH TYPE t {(:A)-[=> :R]->(:A)}"])),
    (
        "42015",
        By(&["CREATE GRAPH TYPE t {(:A)-[:R&S => :T]->(:A)}"]),
    ),
    (
        "G1000",
        By(&[
            "CREATE GRAPH TYPE t {(:A)} CREATE GRAPH g :: t",
            "DROP GRAPH TYPE t",
        ]),
    ),
    (
        "G1001",
        By(&["INSERT (:P)-[:R]->(:P)", "MATCH (p:P) NODETACH DELETE p"]),
    ),
    (
        "G1002",
        By(&[
            "INSERT (:P), (:Q)",
            "MATCH (a:P), (b:Q) DETACH DELETE a INSERT (a)-[:R]->(b)",
        ]),
    ),
    (
        "G1003",
        By(&[
            "CREATE GRAPH g ANY",
            "USE g INSERT (:Q)",
            "INSERT (:P)",
            "MATCH (a:P) RETURN a NEXT USE g MATCH (b:Q) INSERT (a)-[:R]->(b)",
        ]),
    ),
    ("G2000", By(&["CREATE GRAPH g {(:A)}", "USE g INSERT (:B)"])),
];

/// A node type whose key label set has 64 labels, `L0&L1&…`.
const KEYS: &str = "CREATE GRAPH TYPE t {(:L0&L1&L2&L3&L4&L5&L6&L7&L8&L9&L10&L11&L12&L13&L14&L15&L16&L17&L18&L19&L20&L21&L22&L23&L24&L25&L26&L27&L28&L29&L30&L31&L32&L33&L34&L35&L36&L37&L38&L39&L40&L41&L42&L43&L44&L45&L46&L47&L48&L49&L50&L51&L52&L53&L54&L55&L56&L57&L58&L59&L60&L61&L62&L63 => :A)}";

/// The codes that `gql` ends with: those of its error and of the causes, or
/// those of the statuses of its summary.
async fn ends(s: &Session, gql: &str) -> Vec<&'static str> {
    let run = async {
        let params = Parameters::from([("n".to_string(), Value::Int(-1))]);
        let mut st = s.execute(gql, params).await?;
        while st.next().await?.is_some() {}
        let all = &st.summary().expect("the statement has ended").statuses;
        Ok::<_, Error>(all.iter().map(|o| o.status().code()).collect())
    };
    run.await.unwrap_or_else(|e| {
        std::iter::successors(Some(&e), |e| e.cause())
            .map(Error::code)
            .collect()
    })
}

#[test]
fn every_condition_has_a_line() {
    let known: Vec<_> = iso_conditions().iter().map(|c| c.code).collect();
    let listed: Vec<_> = TABLE.iter().map(|l| l.0).collect();
    assert_eq!(listed, known);
}

lpg_test! {
    /// Each statement of the table raises the condition of its line, in a
    /// schema and a graph of its own.
    async fn statements_raise_their_conditions(ctx) {
        let options = Options::new(Arc::new(AllowAll));
        let db = Database::create(ctx.temp_dir(), no_flush(), CAP, OWNER, options).await.unwrap();
        let mut wrong = Vec::new();
        for (i, (code, how)) in TABLE.iter().enumerate() {
            let By(all) = how else { continue };
            let s = db.session(OWNER, None, None).await.unwrap();
            let own = format!("CREATE SCHEMA /s{i} CREATE GRAPH /s{i}/own ANY");
            assert_eq!(ends(&s, &own).await, ["00001"]);
            let own = format!("SESSION SET SCHEMA /s{i} SESSION SET GRAPH own");
            assert_eq!(ends(&s, &own).await, ["00001"]);
            let (last, setup) = all.split_last().unwrap();
            for q in setup {
                let got = ends(&s, q).await;
                if !got[0].starts_with("00") {
                    wrong.push(format!("{code}: {q}: {got:?}"));
                }
            }
            let got = ends(&s, last).await;
            if !got.contains(code) {
                wrong.push(format!("{code}: {last}: {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// The conditions that no statement raises alone.
    async fn events_raise_their_conditions(ctx) {
        let storage = Arc::new(FaultStorage::new(Box::new(FsStorage)));
        storage.skip_device_sync();
        let options = Options::new(Arc::new(AllowAll));
        let db = Database::create(ctx.temp_dir(), storage.clone(), CAP, OWNER, options).await.unwrap();
        crate::tx::tests::pause_gc(&db.engine_handle());
        let s = db.session(OWNER, None, None).await.unwrap();
        let mut seen = Vec::new();
        assert_eq!(ends(&s, "SESSION CLOSE").await, ["00001"]);
        seen.push(ends(&s, "RETURN 1 AS x").await[0]);
        let s = db.session(OWNER, None, None).await.unwrap();
        // The token has a commit of its own.
        ends(&s, "INSERT (:P)").await;
        storage.fail_sync_data(storage.count(Kind::SyncData) + 1);
        seen.push(ends(&s, "INSERT (:P)").await[0]);
        let events = TABLE.iter().filter(|l| matches!(l.1, Event(_)));
        assert_eq!(seen, events.map(|l| l.0).collect::<Vec<_>>());
        drop(db.close().await);
    }
}

/// The lines of the table in `interfaces.md`.
fn document() -> String {
    let mut out = String::from(
        "| Code | Condition | Raised by, or the rule that makes it unreachable |\n|---|---|---|\n",
    );
    for ((code, how), c) in TABLE.iter().zip(iso_conditions()) {
        let name = match c.subclass {
            Some(s) => format!("{}: {s}", c.class),
            None => c.class.to_string(),
        };
        let how = match how {
            By([KEYS]) => "a node type with 64 key labels".to_string(),
            By(all) => {
                let all: Vec<_> = all
                    .iter()
                    .map(|q| format!("`{}`", q.replace('|', "\\|")))
                    .collect();
                all.join(", then ")
            }
            Event(e) => (*e).to_string(),
            Never(rule) => format!("Unreachable: {rule}"),
        };
        writeln!(out, "| {code} | {name} | {how} |").unwrap();
    }
    out
}

#[test]
fn the_document_has_the_table() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/technical-spec/interfaces.md");
    let text = std::fs::read_to_string(&path).unwrap();
    let head = "#### ISO conditions\n";
    let start = text.find(head).expect("the section \"ISO conditions\"");
    let table = start + text[start..].find("| Code |").expect("its table");
    let end = table + text[table..].find("\n\n").expect("its end") + 1;
    if std::env::var_os("LPG_UPDATE_CONDITIONS").is_some() {
        let new = format!("{}{}{}", &text[..table], document(), &text[end..]);
        std::fs::write(&path, new).unwrap();
    } else {
        assert_eq!(
            text[table..end],
            document(),
            "run with LPG_UPDATE_CONDITIONS=1"
        );
    }
}
