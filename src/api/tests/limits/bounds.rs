//! The bounds of a plan and of a value, seen by the application (rmp #382,
//! #411; TS-20 Plan depth, TS-21 Limits of a value): every case calls the
//! public API from a thread with a stack of 2 MiB ([`CALLER_STACK`]), where
//! results, errors, descriptions and refused parameters are dropped too.
//!
//! A stack overflow ends the process, so each test runs its cases in a child
//! process ([`from_a_small_stack`]). The tests beside the engine
//! (`query::exec::bounds_tests`) run more shapes, on the stack of a request
//! thread.

use std::ffi::OsStr;
use std::fmt::Write;

use super::*;
use crate::obs::names::store_size::SPILL_BYTES;
use crate::storage::sort::MIN_MEMORY;
use crate::test_support::child;
use crate::types::limits::{MAX_BYTES, MAX_DEPTH};
use crate::types::total_cmp;

/// The stack of the application's thread: the default of a thread of `std`
/// and of tokio.
const CALLER_STACK: usize = 2 << 20;

/// What a statement may hold beyond the cap (TS-08 Allowance of a
/// statement).
const ALLOWANCE: u64 = 8 << 20;

/// Runs `f` on a thread with a stack of [`CALLER_STACK`] bytes in a child
/// process of the test `test` of this module, and fails with the child's
/// output if it fails. The child has one allocator arena, so that its
/// resident set follows the memory it holds (TS-08 Resident memory).
fn from_a_small_stack(test: &str, f: impl FnOnce() + Send + 'static) {
    if child::role().is_some() {
        std::thread::Builder::new()
            .stack_size(CALLER_STACK)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    let out = child::run(
        &child::test_path(module_path!(), test),
        "case",
        &[("MALLOC_ARENA_MAX", OsStr::new("1"))],
    );
    let (o, e) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{:?}\n{o}\n{e}", out.status);
    println!("{o}");
}

/// A database in `dir` with the cap `cap`, and its metrics.
async fn database(dir: &Path, cap: u64) -> (Database, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    (create_with(dir, &TestAuth::new(), &sink, cap).await, sink)
}

/// Turns off the tests' wrapper of the operators, which encodes every row it
/// checks, outside the engine's accounting.
fn without_wrapper(db: &Database) {
    db.engine_handle()
        .core()
        .asserting_ops
        .store(false, Ordering::Relaxed);
}

// Statements of any size (rmp #382).

/// A shape of statement: its name, the text of `n` repetitions and the rows
/// it returns on the graph of [`shapes_graph`].
type Shape = (
    &'static str,
    fn(usize) -> String,
    fn(usize) -> Vec<Vec<Value>>,
);

/// The repetitions of the acceptance criterion.
const REPETITIONS: [usize; 5] = [50, 64, 1_000, 3_000, 10_000];

/// The edges of the chain of [`shapes_graph`].
const EDGES: usize = 120;

fn ints(xs: &[usize]) -> Vec<Value> {
    xs.iter().map(|x| Value::Int(*x as i64)).collect()
}

/// `f(0)` to `f(n - 1)`, separated by `sep`.
fn each(n: usize, sep: &str, f: impl Fn(usize) -> String) -> String {
    (0..n).map(f).collect::<Vec<_>>().join(sep)
}

/// A chain of 121 nodes `:Z {i}` and 120 edges `:K {i}`, each named by its
/// source; one node `:One {i: 7}`; one edge `:L` between two nodes `:Step`.
async fn shapes_graph(s: &Session) {
    let is = Value::List((0..=EDGES as i64).map(Value::Int).collect());
    rows_with(s, "FOR i IN $is INSERT (:Z {i: i})", param("is", is))
        .await
        .unwrap();
    rows(
        s,
        "MATCH (a:Z), (b:Z) WHERE b.i = a.i + 1 INSERT (a)-[:K {i: a.i}]->(b)",
    )
    .await;
    rows(s, "INSERT (:One {i: 7})").await;
    rows(s, "INSERT (:Step {i: 0})-[:L]->(:Step {i: 1})").await;
}

/// Runs each shape of `shapes` at each of [`REPETITIONS`]: it returns its
/// rows or an error of a limit. Up to 64 repetitions always run; 1 000 are
/// never too complex when `long`, though the memory may not hold them. The
/// stream of a second run is dropped before it is read, and so is the
/// description of the plan, on this thread.
async fn shapes_run_or_are_refused(shapes: &[Shape], long: bool) {
    let d = graph_dir();
    // Room for the slots of a thousand operators over a thousand variables.
    let (db, _) = database(d.path(), 256 << 20).await;
    let s = session(&db, OWNER).await;
    shapes_graph(&s).await;
    for (name, text, want) in shapes {
        for n in REPETITIONS {
            let text = text(n);
            let t0 = Instant::now();
            // The first line of a case that ends the process.
            println!("{name} x{n}");
            match rows_with(&s, &text, Parameters::new()).await {
                Ok(got) => {
                    println!("  {} rows, {:?}", got.len(), t0.elapsed());
                    assert_eq!(got, want(n), "{name} x{n}");
                }
                Err(e) => {
                    println!("  {e}, {:?}", t0.elapsed());
                    assert!(
                        ["42001", "51N72", "51N73"].contains(&e.code()),
                        "{name} x{n}: {e}"
                    );
                    assert!(n > 64, "{name} x{n} is refused: {e}");
                    assert!(
                        !long || n > 1_000 || e.code() != "42001",
                        "{name} x{n} is refused: {e}"
                    );
                }
            }
            drop(s.execute(&text, Parameters::new()).await);
            drop(s.explain(&text, Parameters::new()).await);
        }
    }
    // The database goes on.
    assert_eq!(int(&s, "MATCH (a:Z) RETURN COUNT(*) AS c").await, 121);
    db.close().await.unwrap();
}

/// rmp #382, criterion 2, the five clause forms and the items of one `LET`:
/// each returns the right rows or a GQLSTATUS error.
#[test]
fn clauses_repeated_any_number_of_times_return_their_rows_or_an_error() {
    let shapes: [Shape; 6] = [
        (
            "MATCH",
            |n| {
                let last = n - 1;
                each(n, " ", |i| format!("MATCH (a{i}:One)"))
                    + &format!(" RETURN a0.i AS f, a{last}.i AS l, COUNT(*) AS c")
            },
            |_| vec![ints(&[7, 7, 1])],
        ),
        (
            "LET",
            |n| {
                "LET v0 = 0 ".to_string()
                    + &each(n - 1, " ", |i| format!("LET v{} = v{i} + 1", i + 1))
                    + &format!(" RETURN v0 AS f, v{} AS l", n - 1)
            },
            |n| vec![ints(&[0, n - 1])],
        ),
        (
            "FILTER",
            |n| {
                "MATCH (a:Z) ".to_string()
                    + &each(n, " ", |i| format!("FILTER a.i <> {}", i + 1))
                    + " RETURN a.i AS x ORDER BY x"
            },
            |n| {
                std::iter::once(0)
                    .chain(n + 1..=EDGES)
                    .map(|i| ints(&[i]))
                    .collect()
            },
        ),
        (
            // The last two nodes of the chain: one has a next node.
            "OPTIONAL MATCH",
            |n| {
                format!("MATCH (a:Z) FILTER a.i >= {} ", EDGES - 1)
                    + &each(n, " ", |i| format!("OPTIONAL MATCH (a)-[:K]->(b{i})"))
                    + &format!(" RETURN a.i AS x, b0.i AS f, b{}.i AS l ORDER BY x", n - 1)
            },
            |_| {
                vec![
                    ints(&[EDGES - 1, EDGES, EDGES]),
                    vec![Value::Int(EDGES as i64), Value::Null, Value::Null],
                ]
            },
        ),
        (
            "NEXT",
            |n| "RETURN 0 AS x".to_string() + &" NEXT RETURN x + 1 AS x".repeat(n - 1),
            |n| vec![ints(&[n - 1])],
        ),
        (
            "LET items",
            |n| {
                format!(
                    "LET {} RETURN v0 AS f, v{} AS l",
                    each(n, ", ", |i| format!("v{i} = {i}")),
                    n - 1
                )
            },
            |n| vec![ints(&[0, n - 1])],
        ),
    ];
    from_a_small_stack(
        "clauses_repeated_any_number_of_times_return_their_rows_or_an_error",
        move || current(shapes_run_or_are_refused(&shapes, true)),
    );
}

/// rmp #382, criterion 2, the path pattern and the two other shapes of one
/// pattern: each returns the right rows or a GQLSTATUS error.
#[test]
fn patterns_of_any_size_return_their_rows_or_an_error() {
    let shapes: [Shape; 4] = [
        (
            // A chain of 121 nodes has 121 - n walks of n hops.
            "hops",
            |n| format!("MATCH ({}) RETURN COUNT(*) AS c", ")-[:K]->(".repeat(n)),
            |n| vec![ints(&[(EDGES + 1).saturating_sub(n)])],
        ),
        (
            // Each part matches an edge of its own, if there is one.
            "disconnected parts",
            |n| {
                format!(
                    "MATCH {} RETURN e0.i AS f, e{}.i AS l",
                    each(n, ", ", |i| format!("()-[e{i}:K {{i: {i}}}]->()")),
                    n - 1
                )
            },
            |n| {
                if n <= EDGES {
                    vec![ints(&[0, n - 1])]
                } else {
                    Vec::new()
                }
            },
        ),
        (
            // The only edge is in the path, whichever step takes it, or not.
            "quantified steps between unnamed nodes",
            |n| {
                format!(
                    "MATCH (:Step {{i: 0}}){} RETURN COUNT(*) AS c",
                    "-[:L]->{0,2}()".repeat(n)
                )
            },
            |_| vec![ints(&[2])],
        ),
        (
            // The only edge is taken by one of the steps, or by none.
            "quantified steps",
            |n| {
                format!(
                    "MATCH (:Step {{i: 0}}){} RETURN COUNT(*) AS c",
                    each(n, "", |i| format!("-[:L]->{{0,2}}(m{i})"))
                )
            },
            |n| vec![ints(&[n + 1])],
        ),
    ];
    from_a_small_stack(
        "patterns_of_any_size_return_their_rows_or_an_error",
        move || current(shapes_run_or_are_refused(&shapes, false)),
    );
}

// Deep and shared values (rmp #411).

/// The uses of the value `{v}` that the acceptance criteria name.
const USES: [&str; 7] = [
    "RETURN {v} AS x",
    "RETURN {v} = {v} AS x",
    "RETURN DISTINCT {v} AS x",
    "RETURN {v} AS x ORDER BY x",
    "RETURN MAX({v}) AS x",
    "INSERT (:W {p: {v}})",
    "MATCH (a:Z) SET a.p = {v}",
];

/// `leaf` in `levels` lists, or in lists and records in turn.
fn nested(levels: usize, leaf: i64, records: bool) -> Value {
    let mut v = Value::Int(leaf);
    for i in 0..levels {
        v = if records && i % 2 == 1 {
            Value::Record(vec![(Arc::from("a"), v)].into())
        } else {
            Value::List(vec![v].into())
        };
    }
    v
}

/// Neither `INSERT` nor `SET` of a refused value wrote.
async fn assert_nothing_written(s: &Session) {
    assert_eq!(int(s, "MATCH (n:W) RETURN COUNT(*) AS c").await, 0);
    assert_eq!(
        rows(s, "MATCH (a:Z) RETURN a.p AS p").await,
        [[Value::Null]]
    );
}

/// rmp #411, criterion 2: a parameter nested 100 000 and 1 000 000 levels
/// deep is refused in each use, and dropped, by a caller with a small stack.
#[test]
fn a_deep_parameter_is_refused_in_every_use() {
    from_a_small_stack("a_deep_parameter_is_refused_in_every_use", || {
        current(async {
            let d = graph_dir();
            let (db, _) = database(d.path(), CAP).await;
            let s = session(&db, OWNER).await;
            rows(&s, "INSERT (:Z)").await;
            for levels in [100_000, 1_000_000] {
                for u in USES {
                    println!("{u}, {levels} levels");
                    let p = param("p", nested(levels, 1, false));
                    let e = rows_with(&s, &u.replace("{v}", "$p"), p).await.unwrap_err();
                    assert_eq!(e.code(), "22N11", "{u}: {e}");
                    assert!(e.message().contains("$p"), "{u}: {e}");
                }
            }
            assert_nothing_written(&s).await;
            db.close().await.unwrap();
        });
    });
}

/// `[1]` doubled `levels` times: a list that holds one list twice, and so
/// on, 2^`levels` parts in little memory.
fn shared(levels: usize) -> Value {
    let mut v = nested(1, 1, false);
    for _ in 0..levels {
        v = Value::List(vec![v.clone(), v].into());
    }
    v
}

/// The use `u` of a list that the statement itself builds as [`shared`].
fn built(levels: usize, u: &str) -> String {
    let mut t = "LET v0 = [1]".to_string();
    for i in 0..levels {
        write!(t, " LET v{} = [v{i}, v{i}]", i + 1).unwrap();
    }
    t + " " + &u.replace("{v}", &format!("v{levels}"))
}

/// The field `name` of `/proc/self/status` (proc(5)), in bytes.
fn memory(name: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .and_then(|v| v.split_whitespace().next())
        .unwrap_or_else(|| panic!("no {name}"));
    1024 * kib.parse::<u64>().unwrap()
}

/// rmp #411, criterion 3: a list of 2^40 parts fails in each use, built by
/// the statement or given as a parameter, under a time limit, which it does
/// not reach, and with the heap of the whole process within the cap and the
/// allowance of a statement.
///
/// The statement runs on a request thread, whose allocations the counter of
/// this thread does not see. The heap is bounded instead by the peak resident
/// set (`VmHWM`, restarted before each statement) without the pages of files
/// that were resident before it: that counts the heap, the stacks and every
/// page of the binary first used by the statement, so it is never less than
/// the heap in use.
#[test]
fn a_list_of_shared_parts_fails_within_the_time_and_the_memory() {
    const DB_CAP: u64 = 64 << 20;
    const TIME: Duration = Duration::from_secs(3);
    from_a_small_stack(
        "a_list_of_shared_parts_fails_within_the_time_and_the_memory",
        || {
            current(async {
                let d = graph_dir();
                let (db, _) = database(d.path(), DB_CAP).await;
                without_wrapper(&db);
                let s = session(&db, OWNER).await;
                rows(&s, "INSERT (:Z)").await;
                s.set_limits(Limits {
                    time: Some(TIME),
                    memory: Some(DB_CAP / 2),
                    ..Limits::default()
                });
                // Loads the pages of the code: values that fit, and values
                // refused for a size that would fit the process.
                for u in &USES[..5] {
                    rows(&s, &built(12, u)).await;
                    rows_with(&s, &u.replace("{v}", "$p"), param("p", shared(12)))
                        .await
                        .unwrap();
                    let e = error(&s, &built(20, u)).await;
                    assert_eq!(e.code(), "51N73", "{u}: {e}");
                }
                for u in USES {
                    let given = u.replace("{v}", "$p");
                    for (what, text, p, codes) in [
                        (
                            "built",
                            built(40, u),
                            Parameters::new(),
                            &["51N72", "51N73"][..],
                        ),
                        ("parameter", given, param("p", shared(40)), &["22N11"][..]),
                    ] {
                        println!("{u}, {what}");
                        let files = memory("RssFile");
                        std::fs::write("/proc/self/clear_refs", "5").unwrap();
                        let t0 = Instant::now();
                        let e = rows_with(&s, &text, p).await.unwrap_err();
                        let took = t0.elapsed();
                        let heap = memory("VmHWM").saturating_sub(files);
                        println!("  {e}; {took:?}, at most {heap} bytes of heap");
                        assert!(codes.contains(&e.code()), "{u}, {what}: {e}");
                        assert!(took < TIME, "{u}, {what}: {took:?}");
                        assert!(
                            heap <= DB_CAP + ALLOWANCE,
                            "{u}, {what}: {heap} bytes of heap"
                        );
                    }
                }
                let peak = db.engine_handle().accountant().peak();
                assert!(peak <= DB_CAP, "{peak} bytes accounted");
                s.set_limits(Limits::default());
                assert_nothing_written(&s).await;
                db.close().await.unwrap();
            });
        },
    );
}

/// The three operators that spill a value `x` and read it back: the sort,
/// the distinct, and the aggregation, whose groups hold it in their key and
/// in their state.
const SPILLED: [&str; 3] = [
    "RETURN x ORDER BY x",
    "RETURN DISTINCT x",
    "RETURN x, MAX(x) AS m, COUNT(*) AS c",
];

/// What [`SPILLED`]`[op]` returns for the distinct values `sorted`, each
/// given twice, in the order of the values.
fn spilled_rows(op: usize, sorted: &[Value]) -> Vec<Vec<Value>> {
    let rows = sorted.iter().map(|v| match op {
        0 => vec![vec![v.clone()], vec![v.clone()]],
        1 => vec![vec![v.clone()]],
        _ => vec![vec![v.clone(), v.clone(), Value::Int(2)]],
    });
    rows.flatten().collect()
}

/// Makes the operators of `db` spill past [`MIN_MEMORY`].
fn small_quota(db: &Database) {
    let e = db.engine_handle();
    *e.core().spill_quota_override.lock().unwrap() = Some(MIN_MEMORY);
}

/// Runs `text`, which ends with [`SPILLED`]`[op]`, and returns its rows, in
/// the order of the values unless the operator is the sort, whose own order
/// is kept. It must write a spill file.
async fn spill(
    s: &Session,
    sink: &RecordingSink,
    op: usize,
    text: &str,
    params: Parameters,
) -> Result<Vec<Vec<Value>>, Error> {
    let before = sink.snapshot();
    let mut got = rows_with(s, text, params).await?;
    let bytes = sink.snapshot().since(&before).counter(SPILL_BYTES);
    println!("  {bytes} bytes spilled");
    assert!(bytes > 0, "precondition: {} spills", SPILLED[op]);
    if op > 0 {
        got.sort_by(|a, b| total_cmp(&a[0], &b[0]));
    }
    Ok(got)
}

/// rmp #411, criterion 4: 1 000 values of the most levels a value may have,
/// of lists and of lists and records in turn, are spilled by the sort, the
/// distinct and the aggregation, and read back equal. The statement adds the
/// last level, so that it builds the values it spills.
#[test]
fn the_deepest_values_are_spilled_and_read_back() {
    const DISTINCT: i64 = 500;
    from_a_small_stack("the_deepest_values_are_spilled_and_read_back", || {
        current(async {
            let d = graph_dir();
            let (db, sink) = database(d.path(), 64 << 20).await;
            small_quota(&db);
            let s = session(&db, OWNER).await;
            for records in [false, true] {
                // Each leaf twice, out of order: 7 and 500 have no common
                // factor.
                let given = (0..2 * DISTINCT)
                    .map(|j| nested(MAX_DEPTH - 1, j * 7 % DISTINCT, records))
                    .collect();
                let p = param("ps", Value::List(given));
                let sorted: Vec<Value> = (0..DISTINCT)
                    .map(|leaf| Value::List(vec![nested(MAX_DEPTH - 1, leaf, records)].into()))
                    .collect();
                for (op, tail) in SPILLED.iter().enumerate() {
                    println!("{tail}, records: {records}");
                    let text = format!("FOR v IN $ps LET x = [v] {tail}");
                    let got = spill(&s, &sink, op, &text, p.clone()).await.unwrap();
                    // No `assert_eq`, which would print every value.
                    assert!(got == spilled_rows(op, &sorted), "{tail}: other rows");
                }
                // They are the deepest.
                let e = rows_with(&s, "FOR v IN $ps RETURN [[v]] AS x", p).await;
                assert_eq!(e.unwrap_err().code(), "22N11");
            }
            db.close().await.unwrap();
        });
    });
}

/// rmp #411, criterion 4: strings and lists of 1 MiB to 64 MiB under a cap
/// of 128 MiB. Each is spilled by the sort, the distinct and the aggregation
/// and read back equal, or refused for memory: no size is accepted and then
/// lost. Those of 1 and 2 MiB are accepted, and none of 64 MiB, whose
/// encoding buffer alone passes the cap.
#[test]
fn the_largest_values_that_fit_the_memory_are_spilled_and_read_back() {
    const DB_CAP: u64 = 128 << 20;
    /// The value of `size` bytes that ends with `last`.
    fn string(size: usize, last: &str) -> Value {
        Value::string(&("x".repeat(size) + last))
    }
    fn list(size: usize, last: Option<i64>) -> Value {
        let n = (size / 24) as i64;
        Value::List((0..n).chain(last).map(Value::Int).collect())
    }
    from_a_small_stack(
        "the_largest_values_that_fit_the_memory_are_spilled_and_read_back",
        || {
            current(async {
                let d = graph_dir();
                let (db, sink) = database(d.path(), DB_CAP).await;
                small_quota(&db);
                without_wrapper(&db);
                let s = session(&db, OWNER).await;
                for mib in [1, 2, 4, 8, 16, 32, 64] {
                    let size = mib << 20;
                    for (kind, p, ends, sorted) in [
                        (
                            "string",
                            string(size, ""),
                            ["b", "a", "b", "a"].map(Value::string),
                            [string(size, "a"), string(size, "b")],
                        ),
                        (
                            "list",
                            list(size, None),
                            [2, 1, 2, 1].map(|i| Value::List(vec![Value::Int(i)].into())),
                            [list(size, Some(1)), list(size, Some(2))],
                        ),
                    ] {
                        let mut params = param("p", p);
                        params.insert("ends".into(), Value::List(ends.to_vec().into()));
                        for (op, tail) in SPILLED.iter().enumerate() {
                            println!("{kind} of {mib} MiB, {tail}");
                            let text = format!("FOR c IN $ends LET x = $p || c {tail}");
                            match spill(&s, &sink, op, &text, params.clone()).await {
                                Ok(got) => {
                                    assert!(mib < 64, "{kind} of {mib} MiB, {tail}: accepted");
                                    assert!(
                                        got == spilled_rows(op, &sorted),
                                        "{kind} of {mib} MiB, {tail}: other rows"
                                    );
                                }
                                Err(e) => {
                                    println!("  {e}");
                                    assert_eq!(e.code(), "51N72", "{kind} of {mib} MiB, {tail}");
                                    assert!(mib > 2, "{kind} of {mib} MiB, {tail}: {e}");
                                }
                            }
                        }
                    }
                }
                db.close().await.unwrap();
            });
        },
    );
}

/// A list of exactly `MAX_BYTES + extra` bytes, every occurrence of a shared
/// part counted, in 2 MiB of memory: 1 023 times one string, and another.
fn largest(extra: usize) -> Value {
    const PARTS: usize = 1024;
    // A value takes 24 bytes; the list and each string 16 more.
    const HEAD: usize = 24 + 16;
    let part = MAX_BYTES as usize / PARTS;
    let mut parts = vec![Value::string(&"x".repeat(part - HEAD)); PARTS - 1];
    parts.push(Value::string(&"y".repeat(part - 2 * HEAD + extra)));
    Value::List(parts.into())
}

/// rmp #411, criterion 4: the largest value there is, 1 GiB in 2 MiB of shared
/// parts, is accepted, and returned within the cap and the allowance of a
/// statement: its size was measured by encoding it. One byte more is
/// refused. An operator that would spill it under a smaller cap fails for
/// memory.
#[test]
fn the_largest_value_is_accepted_and_spilled_only_within_the_cap() {
    const DB_CAP: u64 = 64 << 20;
    from_a_small_stack(
        "the_largest_value_is_accepted_and_spilled_only_within_the_cap",
        || {
            current(async {
                let d = graph_dir();
                let (db, _) = database(d.path(), DB_CAP).await;
                without_wrapper(&db);
                let s = session(&db, OWNER).await;
                let v = largest(0);
                let gql = "RETURN $p AS x";
                // Loads the pages of the code.
                rows_with(&s, gql, param("p", shared(4))).await.unwrap();
                let files = memory("RssFile");
                std::fs::write("/proc/self/clear_refs", "5").unwrap();
                let got = rows_with(&s, gql, param("p", v.clone())).await.unwrap();
                let heap = memory("VmHWM").saturating_sub(files);
                println!("returned with at most {heap} bytes of heap");
                assert!(heap <= DB_CAP + ALLOWANCE, "{heap} bytes of heap");
                let [Value::List(back)] = &got[0][..] else {
                    panic!("no list")
                };
                assert!(matches!(&v, Value::List(l) if Arc::ptr_eq(l, back)));
                let e = rows_with(&s, gql, param("p", largest(1))).await;
                assert_eq!(e.unwrap_err().code(), "22N11");
                for tail in SPILLED {
                    let text = format!("FOR i IN [1, 2] LET x = $p {tail}");
                    let e = rows_with(&s, &text, param("p", v.clone())).await;
                    assert_eq!(e.unwrap_err().code(), "51N72", "{tail}");
                }
                db.close().await.unwrap();
            });
        },
    );
}

/// rmp #411, criterion 4, at the full size: two rows of the largest value,
/// 1 GiB, are spilled by a sort and read back equal. It takes an estimated 5
/// GiB of memory and 2 GiB of disk, so it is a laboratory run, on its own, on
/// a file system that is not in memory:
///
/// ```text
/// LPG_LAB_EXT4=/data/tmp/lpg-lab cargo nextest run -p lpg --run-ignored only \
///     -E 'test(=api::tests::limits::bounds::the_largest_value_is_spilled_and_read_back)'
/// ```
///
/// The rows are ordered by another column: a key of 1 GiB beside a row of 1
/// GiB would double the memory and prove nothing more about the row.
#[test]
#[ignore = "laboratory run of 5 GiB of memory (rmp #411); needs LPG_LAB_EXT4"]
fn the_largest_value_is_spilled_and_read_back() {
    from_a_small_stack("the_largest_value_is_spilled_and_read_back", || {
        current(async {
            let lab = std::env::var_os("LPG_LAB_EXT4").expect("LPG_LAB_EXT4");
            let d = tempfile::tempdir_in(lab).unwrap();
            let (db, sink) = database(d.path(), 8 << 30).await;
            small_quota(&db);
            without_wrapper(&db);
            let s = session(&db, OWNER).await;
            let v = largest(0);
            let before = sink.snapshot();
            let text = "FOR i IN [2, 1] RETURN i AS k, $p AS x ORDER BY k";
            let mut st = s.execute(text, param("p", v.clone())).await.unwrap();
            for k in [1, 2] {
                let row = st.next().await.unwrap().expect("a row");
                assert_eq!(row[0], Value::Int(k));
                assert!(row[1] == v, "row {k}: another value");
            }
            assert!(st.next().await.unwrap().is_none());
            drop(st);
            let bytes = sink.snapshot().since(&before).counter(SPILL_BYTES);
            println!("{bytes} bytes spilled");
            assert!(bytes > 2 * (MAX_BYTES - (1 << 20)), "{bytes} bytes spilled");
            db.close().await.unwrap();
        });
    });
}
