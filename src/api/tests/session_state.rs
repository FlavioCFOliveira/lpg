//! What a session keeps: its schema, graph, time zone (GS04 to GS07, GS15;
//! rmp #551) and parameters (GS01 to GS03, GS08, GS10 to GS14, GS16; rmp
//! #583).

use super::*;
use crate::obs::names::plan_cache;
use crate::storage::engine::Engine;
use crate::storage::page::PAGE_BYTES;
use crate::test_support::{graph_dir, lpg_test, wait_until};
use crate::{IndexKind, Limits};

const NONE: Parameters = Parameters::new();

/// The code of the error of `gql`, or `None`.
async fn fails(s: &Session, gql: &str) -> Option<&'static str> {
    rows_with(s, gql, NONE).await.err().map(|e| e.code())
}

async fn one(s: &Session, gql: &str) -> Value {
    rows(s, gql).await.remove(0).remove(0)
}

/// The offsets in seconds of the zoned current-time functions.
async fn offsets(s: &Session) -> (i64, i64) {
    let r = rows(s, "LET t = CURRENT_TIMESTAMP, c = CURRENT_TIME RETURN t.offsetSeconds AS a, c.offsetSeconds AS b").await;
    match r[0].as_slice() {
        [Value::Int(a), Value::Int(b)] => (*a, *b),
        other => panic!("{other:?}"),
    }
}

lpg_test! {
    /// The zone of the session decides the offset of the current-time
    /// functions, never their instant; a reset gives UTC back.
    async fn the_time_zone_of_a_session(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, utc) = (session(&db, OWNER).await, session(&db, OWNER).await);
        assert_eq!((s.time_zone().as_str(), offsets(&s).await), ("+00:00", (0, 0)));
        for (zone, name, seconds) in [
            ("+05:30", "+05:30", 19_800),
            ("-08:00", "-08:00", -28_800),
            ("Z", "+00:00", 0),
            ("Asia/Kolkata", "Asia/Kolkata", 19_800),
        ] {
            rows(&s, &format!("SESSION SET TIME ZONE '{zone}'")).await;
            assert_eq!(s.time_zone(), name);
            assert_eq!(offsets(&s).await, (seconds, seconds), "{zone}");
            // The local functions are the wall clock of the zone: in one
            // statement, that of the zoned ones.
            let same = "LET t = CURRENT_TIMESTAMP, l = LOCAL_TIMESTAMP, u = LOCAL_TIME, d = CURRENT_DATE, c = CURRENT_TIME \
                 RETURN t.\"hour\" = l.\"hour\" AND t.\"minute\" = l.\"minute\" AND t.\"day\" = l.\"day\" AND t.\"nanosecond\" = l.\"nanosecond\" \
                   AND u.\"hour\" = t.\"hour\" AND u.\"second\" = t.\"second\" AND d.\"ordinalDay\" = t.\"ordinalDay\" \
                   AND c.\"hour\" = t.\"hour\" AND c.\"minute\" = t.\"minute\" AS x";
            assert_eq!(one(&s, same).await, Value::Bool(true), "{zone}");
            // The same instant as another session's, a moment apart.
            let at = "LET t = CURRENT_TIMESTAMP RETURN t.epochMillis AS x";
            let (a, b, c) = (int(&utc, at).await, int(&s, at).await, int(&utc, at).await);
            assert!(a <= b && b <= c, "{zone}: {a} {b} {c}");
            assert_eq!(offsets(&utc).await, (0, 0), "the other session's zone");
            rows(&s, "SESSION RESET TIME ZONE").await;
            assert_eq!((s.time_zone().as_str(), offsets(&s).await), ("+00:00", (0, 0)));
        }
        // Any other text fails, and nothing of its request applies.
        s.set_time_zone("+02:00").unwrap();
        for bad in ["x", "", "+26:00", "+2", "Mars/Phobos", "localtime", "UTC+1", " +01:00"] {
            let q = format!("SESSION SET TIME ZONE '-03:00' SESSION SET TIME ZONE '{bad}'");
            assert_eq!(fails(&s, &q).await, Some("22007"), "{bad:?}");
            assert_eq!(s.set_time_zone(bad).unwrap_err().code(), "22007", "{bad:?}");
            assert_eq!(s.time_zone(), "+02:00", "{bad:?}");
        }
        db.close().await.unwrap();
    }
}

/// Values made from what states no zone.
const ZONELESS: [&str; 5] = [
    "ZONED_DATETIME('2020-07-01T10:00:00')",
    "CAST('2020-07-01T10:00:00' AS ZONED DATETIME)",
    "ZONED_DATETIME({\"year\": 2020, \"month\": 7, \"day\": 1, \"hour\": 10})",
    "CAST(LOCAL_DATETIME('2020-07-01T10:00:00') AS ZONED DATETIME)",
    "CAST($t AS ZONED DATETIME)",
];

/// One cached text gives each session the offset of its own zone, in a
/// constant, in a predicate that an index answers, and in a stored value.
#[test]
fn a_cached_plan_does_not_keep_a_zone() {
    both(|| async {
        let d = graph_dir();
        let sink = Arc::new(RecordingSink::default());
        let db = create_with(d.path(), &TestAuth::new(), &sink, CAP).await;
        let zones = [
            ("+00:00", 0),
            ("+05:30", 19_800),
            ("America/New_York", -14_400),
        ];
        let mut all = Vec::new();
        for (zone, off) in zones {
            let s = session(&db, OWNER).await;
            s.set_time_zone(zone).unwrap();
            all.push((s, off));
        }
        let s = &all[0].0;
        s.create_index(
            "/public/lpg",
            IndexKind::SingleProperty,
            crate::Entity::Node,
            "E",
            &["w"],
        )
        .await
        .unwrap();
        super::auth::wait_builds(&db);
        for (s, off) in &all {
            let q = format!("INSERT (:E {{off: {off}, w: ZONED_DATETIME('2020-07-01T10:00:00')}})");
            rows(s, &q).await;
        }
        rows(s, "FOR i IN [1, 2, 3, 4, 5, 6, 7, 8, 9] INSERT (:E {off: i, w: ZONED_DATETIME({\"epochMillis\": i})})").await;
        let p = || param("t", string("2020-07-01T10:00:00"));
        let hits = || sink.snapshot().counter(plan_cache::HITS);
        let start = hits();
        for _ in 0..2 {
            for (s, off) in &all {
                for x in ZONELESS {
                    let q = format!("LET z = {x} RETURN z.offsetSeconds AS o, z.\"hour\" AS h");
                    let r = rows_with(s, &q, p())
                        .await
                        .unwrap_or_else(|e| panic!("{q}: {e}"));
                    assert_eq!(r, [[Value::Int(*off), Value::Int(10)]], "{q}");
                }
                let q = "MATCH (e:E) WHERE e.w = ZONED_DATETIME('2020-07-01T10:00:00') RETURN e.off AS o";
                assert_eq!(int(s, q).await, *off, "{q}");
                let q = "MATCH (e:E {w: ZONED_DATETIME('2020-07-01T10:00:00')}) RETURN e.off AS o";
                assert_eq!(int(s, q).await, *off, "{q}");
            }
        }
        assert!(
            hits() > start + 20,
            "the plans are cached: {}",
            hits() - start
        );
        db.close().await.unwrap();
    });
}

lpg_test! {
    /// `SESSION SET SCHEMA` and `GRAPH`, in the order written, and each
    /// `SESSION RESET`, by text and through the API. A rollback changes none
    /// of it.
    async fn each_characteristic_is_reset_alone_and_all_together(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "CREATE SCHEMA /s CREATE GRAPH /s/g ANY CREATE GRAPH /public/g ANY").await;
        rows(&s, "INSERT (:Home)").await;
        rows(&s, "USE /s/g INSERT (:S), (:S)").await;
        rows(&s, "USE g INSERT (:P), (:P), (:P)").await;
        let count = "MATCH (n) RETURN COUNT(*) AS c";
        let by_name = "USE g MATCH (n) RETURN COUNT(*) AS c";
        // Nodes of the current graph, nodes of `g` in the current schema, the
        // offset of the zone, and the parameter.
        async fn state(s: &Session, count: &str, by_name: &str) -> (i64, i64, String, Option<i64>) {
            let p = match rows_with(s, "RETURN $p AS p", NONE).await {
                Ok(r) => match r[0][0] {
                    Value::Int(i) => Some(i),
                    ref v => panic!("{v:?}"),
                },
                Err(e) => {
                    assert_eq!(e.code(), "42002");
                    None
                }
            };
            (int(s, count).await, int(s, by_name).await, s.time_zone(), p)
        }
        let (home, away) = ((1, 3), (2, 2));
        let set = "SESSION SET SCHEMA /s SESSION SET GRAPH g SESSION SET TIME ZONE '+01:00' SESSION SET VALUE $p = 7";
        let (utc, one) = ("+00:00".to_string(), "+01:00".to_string());
        for api in [false, true] {
            for (reset, want) in [
                ("SCHEMA", (away.0, home.1, one.clone(), Some(7))),
                ("GRAPH", (home.0, away.1, one.clone(), Some(7))),
                ("PROPERTY GRAPH", (home.0, away.1, one.clone(), Some(7))),
                ("TIME ZONE", (away.0, away.1, utc.clone(), Some(7))),
                ("PARAMETERS", (away.0, away.1, one.clone(), None)),
                ("ALL PARAMETERS", (away.0, away.1, one.clone(), None)),
                ("$p", (away.0, away.1, one.clone(), None)),
                ("PARAMETER $p", (away.0, away.1, one.clone(), None)),
                ("$none", (away.0, away.1, one.clone(), Some(7))),
                ("CHARACTERISTICS", (home.0, home.1, utc.clone(), None)),
                ("ALL CHARACTERISTICS", (home.0, home.1, utc.clone(), None)),
                ("", (home.0, home.1, utc.clone(), None)),
            ] {
                rows(&s, "START TRANSACTION").await;
                rows(&s, set).await;
                rows(&s, "ROLLBACK").await;
                let all = (away.0, away.1, one.clone(), Some(7));
                assert_eq!(state(&s, count, by_name).await, all, "a rollback keeps it");
                match (api, reset) {
                    (true, "SCHEMA") => s.reset_schema(),
                    (true, "GRAPH") => s.reset_graph(),
                    (true, "TIME ZONE") => s.reset_time_zone(),
                    (true, "PARAMETERS") => s.reset_parameters(),
                    (true, "") => s.reset(),
                    _ => drop(rows(&s, &format!("SESSION RESET {reset}")).await),
                }
                assert_eq!(state(&s, count, by_name).await, want, "{reset} {api}");
            }
        }
        // In one program: set, then reset.
        rows(&s, &format!("{set} SESSION RESET GRAPH SESSION RESET $p")).await;
        assert_eq!(state(&s, count, by_name).await, (1, 2, one, None));
        // A failure of a later command leaves all as it was.
        let before = state(&s, count, by_name).await;
        for bad in ["SESSION SET GRAPH none", "SESSION SET SCHEMA /none", "SESSION SET SCHEMA /", "SESSION SET VALUE $q = 1 / 0", "SESSION SET VALUE $q = $none"] {
            let q = format!("SESSION SET SCHEMA /public SESSION SET TIME ZONE 'Z' SESSION SET VALUE $p = 1 {bad}");
            assert!(fails(&s, &q).await.is_some(), "{bad}");
            assert_eq!(state(&s, count, by_name).await, before, "{bad}");
        }
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// Each kind of parameter and of initialiser, with and without a declared
    /// type.
    async fn a_session_parameter_of_each_kind(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
        rows(&s, "CREATE GRAPH g ANY").await;
        rows(&s, "INSERT (:P {x: 1}), (:P {x: 2}), (:P {x: 3})").await;
        rows(&s, "USE g INSERT (:P {x: 9})").await;
        let count = "VALUE {MATCH (p:P) RETURN COUNT(*) AS c}";
        for (set, read, want) in [
            ("VALUE $a = 41", "RETURN $a + 1 AS x", vec![42]),
            ("VALUE $a :: INT8 = 41", "RETURN $a + 1 AS x", vec![42]),
            ("VALUE $a TYPED INT64 = '41'", "RETURN $a AS x", vec![]),
            (&format!("VALUE $a = {count}"), "RETURN $a AS x", vec![3]),
            (&format!("VALUE $a INT64 = {count}"), "RETURN $a AS x", vec![3]),
            ("VALUE $a = [1, 2, 3]", "FOR i IN $a RETURN i", vec![1, 2, 3]),
            ("GRAPH $a = g", "USE $a MATCH (p:P) RETURN p.x AS x", vec![9]),
            ("PROPERTY GRAPH $a = CURRENT_GRAPH", "USE $a MATCH (p:P) RETURN p.x AS x ORDER BY x", vec![1, 2, 3]),
            ("GRAPH $a :: ANY GRAPH = g", "USE $a MATCH (p:P) RETURN p.x AS x", vec![9]),
            ("GRAPH $a = /public/g", "USE $a MATCH (p:P) RETURN p.x AS x", vec![9]),
            ("TABLE $a = {MATCH (p:P) RETURN p.x AS x}", "FOR r IN $a RETURN r.x AS x ORDER BY x", vec![1, 2, 3]),
            ("BINDING TABLE $a :: TABLE {x INT64} = {MATCH (p:P) RETURN p.x AS x}", "FOR r IN $a RETURN r.x AS x ORDER BY x", vec![1, 2, 3]),
            ("TABLE $a = {MATCH (p:None) RETURN p.x AS x}", "FOR r IN $a RETURN r.x AS x", vec![]),
        ] {
            rows(&s, "SESSION RESET PARAMETERS").await;
            let r = rows_with(&s, &format!("SESSION SET {set}"), NONE).await;
            if set.contains("'41'") {
                assert_eq!(r.unwrap_err().code(), "22G03", "{set}");
                assert_eq!(fails(&s, read).await, Some("42002"), "{set}");
                continue;
            }
            assert_eq!(r.unwrap_or_else(|e| panic!("{set}: {e}")), Vec::<Vec<Value>>::new());
            let want: Vec<Vec<Value>> = want.into_iter().map(|i| vec![Value::Int(i)]).collect();
            for _ in 0..2 {
                assert_eq!(rows(&s, read).await, want, "{set}; {read}");
            }
            // No other session has it.
            assert_eq!(fails(&other, read).await, Some("42002"), "{set}; {read}");
        }
        // The value is that of the moment it was set.
        rows(&s, &format!("SESSION SET VALUE $n = {count}")).await;
        rows(&s, "INSERT (:P)").await;
        assert_eq!(int(&s, "RETURN $n AS x").await, 3);
        // A binding table parameter from another one, and from a name.
        rows(&s, "SESSION SET TABLE $t = {MATCH (p:P) WHERE p.x < 3 RETURN p.x AS x}").await;
        rows(&s, "SESSION SET TABLE $u = VARIABLE $t").await;
        assert_eq!(int(&s, "FOR r IN $u RETURN SUM(r.x) AS x").await, 3);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A value that does not fit its declared type, or an initialiser that
    /// fails or writes, changes no parameter.
    async fn a_failed_command_leaves_the_parameters(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "SESSION SET VALUE $x = 1").await;
        for (set, code) in [
            ("VALUE $x :: INT8 = 300", "22G03"),
            ("VALUE $x :: STRING = 3", "22G03"),
            ("VALUE $x :: INT64 NOT NULL = NULL", "22004"),
            ("VALUE $x = 1 / 0", "22012"),
            ("VALUE $x = y", "42002"),
            ("VALUE $x = $none", "42002"),
            ("VALUE $x = VALUE {INSERT (:P) RETURN 1 AS a}", "42000"),
            ("TABLE $x = {INSERT (:P) RETURN 1 AS a}", "42000"),
            ("GRAPH $x = none", "42002"),
            ("GRAPH $x = VARIABLE 3", "22G03"),
            ("TABLE $x = VARIABLE 3", "22G03"),
            ("VALUE $x = 2 SESSION SET VALUE $y = 1 / 0", "22012"),
            ("VALUE $x = VALUE {FOR i IN [1, 2] RETURN i}", "22G03"),
        ] {
            let q = format!("SESSION SET {set}");
            let e = error(&s, &q).await;
            if set.contains("FOR i") {
                assert!(e.code().starts_with("22") || e.code().starts_with("42"), "{q}: {e}");
            } else {
                assert_eq!(e.code(), code, "{q}: {e}");
            }
            assert_eq!(int(&s, "RETURN $x AS x").await, 1, "{q}");
            assert_eq!(fails(&s, "RETURN $y AS x").await, Some("42002"), "{q}");
        }
        assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 0);
        // In a transaction the failure aborts it; the session keeps what it had.
        rows(&s, "START TRANSACTION").await;
        rows(&s, "SESSION SET VALUE $x = 5").await;
        assert_eq!(fails(&s, "SESSION SET VALUE $x = 1 / 0").await, Some("22012"));
        assert_eq!(fails(&s, "RETURN $x AS x").await, Some("25N05"));
        rows(&s, "ROLLBACK").await;
        assert_eq!(int(&s, "RETURN $x AS x").await, 5);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// `IF NOT EXISTS`; what hides what; commands of one request that read
    /// each other; and a cached plan that serves every value.
    async fn which_value_a_parameter_has(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let (s, other) = (session(&db, OWNER).await, session(&db, OWNER).await);
        let x = "RETURN $x AS x";
        rows(&s, "SESSION SET VALUE IF NOT EXISTS $x = 1").await;
        assert_eq!(int(&s, x).await, 1);
        // Its value is not evaluated when the parameter is there.
        rows(&s, "SESSION SET VALUE IF NOT EXISTS $x = 1 / 0").await;
        assert_eq!(int(&s, x).await, 1);
        rows(&s, "SESSION SET VALUE $y = 1 SESSION SET VALUE IF NOT EXISTS $y = 2").await;
        assert_eq!(int(&s, "RETURN $y AS x").await, 1);
        // Another session has its own.
        rows(&other, "SESSION SET VALUE $x = 3").await;
        assert_eq!(int(&other, x).await, 3);
        // The request's parameter hides the session's, for its request.
        for _ in 0..2 {
            assert_eq!(rows_with(&s, x, param("x", Value::Int(8))).await.unwrap(), [[Value::Int(8)]]);
            assert_eq!(int(&s, x).await, 1);
            assert_eq!(int(&other, x).await, 3);
        }
        let q = "SESSION SET VALUE $x = $x + 1";
        rows_with(&s, q, param("x", Value::Int(10))).await.unwrap();
        assert_eq!(int(&s, x).await, 11);
        rows(&s, q).await;
        assert_eq!(int(&s, x).await, 12);
        // Each command sees the ones before it.
        rows(&s, "SESSION SET VALUE $x = 2 SESSION SET VALUE $z = $x * 10 SESSION SET VALUE $x = $x + $z SESSION SET VALUE $w = VALUE {RETURN $x + 1 AS a}").await;
        assert_eq!(rows(&s, "RETURN $x AS x, $z AS z, $w AS w").await, [[22, 20, 23].map(Value::Int)]);
        // 40 doublings are 40 steps, not 2^40.
        let doublings = "SESSION SET VALUE $x = $x + $x ".repeat(40);
        rows(&s, &format!("SESSION SET VALUE $x = 1 {doublings}")).await;
        assert_eq!(int(&s, x).await, 1 << 40);
        // A graph parameter chooses the graph of each session's plan.
        rows(&s, "CREATE GRAPH g ANY CREATE GRAPH h ANY").await;
        rows(&s, "USE g INSERT (:P)").await;
        rows(&s, "USE h INSERT (:P), (:P)").await;
        rows(&s, "SESSION SET GRAPH $g = g").await;
        rows(&other, "SESSION SET GRAPH $g = h").await;
        let read = "USE $g MATCH (n) RETURN COUNT(*) AS c";
        for _ in 0..3 {
            assert_eq!((int(&s, read).await, int(&other, read).await), (1, 2));
        }
        // One request sets a graph and works in it.
        rows(&s, "SESSION SET GRAPH $g = h SESSION SET GRAPH $g").await;
        assert_eq!(int(&s, "MATCH (n) RETURN COUNT(*) AS c").await, 2);
        // The graph goes: its reference does not.
        rows(&other, "DROP GRAPH h").await;
        let e = error(&other, read).await;
        assert_eq!(e.code(), "22G11", "{e}");
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A parameter in a point read: the plan made for one value serves the
    /// next one, set in the session.
    async fn a_plan_does_not_keep_the_value_of_a_session_parameter(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let s = session(&db, OWNER).await;
        rows(&s, "FOR i IN [0, 1, 2, 3, 4, 5, 6, 7] INSERT (:K {k: i, v: i * 100}), (:K {k: CAST(i AS STRING), v: -i})").await;
        s.create_index("/public/lpg", IndexKind::SingleProperty, crate::Entity::Node, "K", &["k"]).await.unwrap();
        super::auth::wait_builds(&db);
        let q = "MATCH (n:K) WHERE n.k = $k RETURN n.v AS v";
        for i in 0..8 {
            rows(&s, &format!("SESSION SET VALUE $k = {i}")).await;
            assert_eq!(int(&s, q).await, i * 100);
            rows(&s, &format!("SESSION SET VALUE $k = '{i}'")).await;
            assert_eq!(int(&s, q).await, -i);
        }
        rows(&s, "SESSION SET VALUE $k = NULL").await;
        assert_eq!(rows(&s, q).await, Vec::<Vec<Value>>::new());
        for (n, want) in [(0, 0), (3, 3), (20, 16)] {
            rows(&s, &format!("SESSION SET VALUE $n = {n}")).await;
            assert_eq!(rows(&s, "MATCH (n:K) RETURN n.v AS v LIMIT $n").await.len(), want);
        }
        db.close().await.unwrap();
    }
}

/// The accounted bytes besides the buffers of the pool above its floor (a page
/// read once stays in the pool) and the plan cache, which it empties: what the
/// database holds from its open on, and the parameters of its sessions.
fn accounted(e: &Engine) -> u64 {
    let core = e.core();
    while core.plans.evict_one() {}
    let above = |n: u64| n.saturating_sub(core.pool.floor_frames());
    core.accountant.used() - above(core.pool.buffer_frames()) * PAGE_BYTES
}

/// Ends the parameter `$p` of `s` in the way `end`. Returns the session, unless
/// it is dropped: its drop would release what the command left.
async fn end_parameter(s: Session, end: &str) -> Option<Session> {
    match end {
        "reset" => drop(rows(&s, "SESSION RESET").await),
        "one" => drop(rows(&s, "SESSION RESET $p").await),
        "replace" => {
            rows(&s, "SESSION SET VALUE $p = 1").await;
            rows(&s, "SESSION RESET $p").await;
        }
        "close" => drop(rows(&s, "SESSION CLOSE").await),
        "drop" => return None,
        _ => unreachable!("{end}"),
    }
    Some(s)
}

const ENDS: [&str; 5] = ["reset", "one", "replace", "close", "drop"];

lpg_test! {
    /// The memory of parameters counts against the cap from the time they are
    /// set, and comes back to the byte when they are replaced or reset and
    /// when the session is closed or dropped. One that the cap refuses changes
    /// nothing.
    async fn parameters_are_charged_and_given_back(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let e = db.engine_handle();
        let s = session(&db, OWNER).await;
        let set = "SESSION SET VALUE $p = $big";
        const BYTES: usize = 3 << 20;
        let text = string(&"a".repeat(BYTES));
        let charge = crate::query::exec::value_bytes(&text) as u64;
        assert!(charge >= BYTES as u64);
        let big = || param("big", text.clone());
        let start = accounted(&e);
        for end in ENDS {
            let s = session(&db, OWNER).await;
            rows_with(&s, set, NONE).await.unwrap_err();
            wait_until("no parameter is charged", || accounted(&e) == start);
            // The second value replaces the first.
            for _ in 0..2 {
                rows_with(&s, set, big()).await.unwrap();
                wait_until("one value is charged", || accounted(&e) == start + charge);
            }
            assert_eq!(int(&s, "RETURN CHAR_LENGTH($p) AS n").await, BYTES as i64);
            let ended = end_parameter(s, end).await;
            // The plan of the query above is all that is left besides.
            assert_eq!(e.core().plans.len(), 1, "{end}");
            wait_until(end, || accounted(&e) == start);
            drop(ended);
        }
        // More than the cap holds.
        let huge = || param("big", string(&"a".repeat(20 << 20)));
        rows(&s, "SESSION SET VALUE $p = 1").await;
        let e2 = {
            rows_with(&s, "SESSION SET VALUE $a = $big", huge()).await.unwrap_or_default();
            rows_with(&s, set, huge()).await.unwrap_err()
        };
        assert!(["51N72", "51N73"].contains(&e2.code()), "{e2}");
        assert_eq!(int(&s, "RETURN $p AS p").await, 1);
        drop(e);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// After each of 200 sessions with a parameter of 64 KiB, however it
    /// ends, the accounted memory is that of the start, to the byte.
    async fn sessions_in_a_row_leave_no_memory(ctx) {
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        let e = db.engine_handle();
        let text = string(&"a".repeat(64 << 10));
        let charge = crate::query::exec::value_bytes(&text) as u64;
        let start = accounted(&e);
        for i in 0..200 {
            let end = ENDS[i % ENDS.len()];
            let s = session(&db, OWNER).await;
            rows_with(&s, "SESSION SET VALUE $p = $big", param("big", text.clone())).await.unwrap();
            wait_until("the value is charged", || accounted(&e) == start + charge);
            let ended = end_parameter(s, end).await;
            wait_until(end, || accounted(&e) == start);
            drop(ended);
        }
        drop(e);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A binding table larger than the memory limit of the transaction that
    /// makes it: its file lives as long as the parameter, also when the
    /// database closes first.
    async fn a_spilled_table_parameter(ctx) {
        let auth = TestAuth::new();
        let db = create(ctx.temp_dir(), &auth).await;
        let s = session(&db, OWNER).await;
        let l = Value::List((0..60_000).map(Value::Int).collect());
        rows_with(&s, "FOR i IN $l INSERT (:N {i: i, s: 'a text of some bytes for each of the rows'})", param("l", l)).await.unwrap();
        s.set_limits(Limits { memory: Some(4 << 20), ..Limits::default() });
        rows(&s, "SESSION SET TABLE $t = {MATCH (n:N) RETURN n.i AS i, n.s AS s}").await;
        let sum = 60_000 * 59_999 / 2;
        for _ in 0..2 {
            assert_eq!(int(&s, "FOR r IN $t RETURN SUM(r.i) AS x").await, sum);
        }
        // A reset while a statement reads it: the statement goes on.
        let mut st = s.execute("FOR r IN $t RETURN r.i AS i", NONE).await.unwrap();
        assert!(st.next().await.unwrap().is_some());
        s.reset_parameters();
        let mut n = 1;
        while st.next().await.unwrap().is_some() {
            n += 1;
        }
        assert_eq!(n, 60_000);
        drop(st);
        assert_eq!(fails(&s, "FOR r IN $t RETURN r.i AS i").await, Some("42002"));
        rows(&s, "SESSION SET TABLE $t = {MATCH (n:N) RETURN n.i AS i, n.s AS s}").await;
        db.close().await.unwrap();
        let options = Options::new(auth);
        let db = Database::open(ctx.temp_dir(), no_flush(), CAP, options).await.unwrap();
        let again = session(&db, OWNER).await;
        assert_eq!(int(&again, "MATCH (n:N) RETURN SUM(n.i) AS x").await, sum);
        drop(s);
        db.close().await.unwrap();
    }
}

lpg_test! {
    /// A procedure's statements do not see the parameters of the caller's
    /// session, and run in its time zone.
    async fn a_nested_statement_and_the_session(ctx) {
        use crate::proc::{ReadContext, ReadProcedure, Rows, Signature};
        struct Runs(&'static str);
        impl ReadProcedure for Runs {
            fn call(&self, cx: &mut ReadContext<'_>, _: &[Value]) -> Result<Rows, Error> {
                let r = cx.query(self.0, &crate::query::exec::Params::new())?;
                Ok(Box::new(r.into_iter().map(Ok)))
            }
        }
        let db = create(ctx.temp_dir(), &TestAuth::new()).await;
        for (name, gql) in [
            ("t.p", "RETURN $p AS x"),
            ("t.zone", "LET t = CURRENT_TIMESTAMP RETURN t.offsetSeconds AS x"),
            ("t.sets", "SESSION SET VALUE $p = 2"),
            ("t.resets", "SESSION RESET"),
        ] {
            db.register_procedure(Signature::new(name, vec![], &["x"]), Arc::new(Runs(gql))).unwrap();
        }
        let s = session(&db, OWNER).await;
        rows(&s, "SESSION SET VALUE $p = 1 SESSION SET TIME ZONE '+03:00'").await;
        assert_eq!(fails(&s, "CALL t.p()").await, Some("42002"));
        assert_eq!(int(&s, "CALL t.zone()").await, 10_800);
        for q in ["CALL t.sets()", "CALL t.resets()"] {
            assert_eq!(fails(&s, q).await, Some("42000"), "{q}");
        }
        assert_eq!(int(&s, "RETURN $p AS p").await, 1);
        db.close().await.unwrap();
    }
}
