//! Tests of the bounds that keep a statement inside its stack and its
//! memory (rmp #382, #384, #386, #411, #415, #422, #427; TS-20 Memory,
//! TS-21 Limits of a value): plans of any size, wide rows, large and deep
//! values.
//!
//! A statement that passes the stack or runs without end takes its process
//! with it, so every case runs in a child process ([`child`]), on a thread
//! with the stack of those that run statements in production
//! ([`REQUEST_STACK`]).

use std::fmt::Write;

use super::tests::support::{rows, session};
use super::{Params, run};
use crate::error::Error;
use crate::query::plan::{Description, MAX_PLAN_DEPTH, REQUEST_STACK};
use crate::storage::engine::Engine;
use crate::sync::Arc;
use crate::sync::atomic::Ordering;
use crate::test_support::child;
use crate::tx::tests::db_with_cap;
use crate::tx::{Isolation, Transaction};
use crate::types::{Value, limits, record};

/// The stack of a thread of the application that drops what it holds of a
/// statement: a level of a plan would have 64 bytes of it.
const SMALL_STACK: usize = 256 << 10;

/// The memory cap of the measured databases.
const CAP: u64 = 64 << 20;

/// The memory limit of the measured transactions.
const LIMIT: u64 = 32 << 20;

/// What a statement's thread may hold beyond the transaction's memory limit
/// (TS-08, "Outside the cap"): the plan, and the batch and the copies of one
/// value not charged yet.
const ALLOWANCE: u64 = 8 << 20;

/// Runs `f` on a thread with a stack of [`REQUEST_STACK`] bytes in a child process
/// of the test `test` (its full path), and fails with the child's output if it fails.
pub(crate) fn isolated(test: &str, f: impl FnOnce() + Send + 'static) {
    if child::role().is_some() {
        std::thread::Builder::new()
            .stack_size(REQUEST_STACK)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    let out = child::run(test, "case", &[]);
    let (o, e) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{:?}\n{o}\n{e}", out.status);
    println!("{o}");
}

/// Runs `text` in `tx` and returns its number of rows and its first row; the
/// other rows are dropped as they come, as a client reads them.
fn first(
    tx: &mut Transaction,
    text: &str,
    params: &Params,
) -> Result<(usize, Option<Vec<Value>>), Error> {
    let mut c = run(text, tx, &session(), params)?;
    let (mut n, mut head) = (0, None);
    while let Some(b) = c.next_batch(tx)? {
        n += b.len();
        head = head.or_else(|| b.rows().next().map(<[Value]>::to_vec));
    }
    Ok((n, head))
}

/// The single value of `text`, or the GQLSTATUS code of its error.
pub(crate) fn value(e: &Engine, text: &str, params: &Params) -> Result<Value, String> {
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    match first(&mut tx, text, params) {
        Ok((n, head)) => {
            assert_eq!(n, 1, "one row");
            Ok(head.unwrap().remove(0))
        }
        Err(err) => Err(err.code().to_string()),
    }
}

/// A database whose nodes `:Z {i}` form a chain of `n` edges `:K`.
pub(crate) fn chain(n: usize) -> (tempfile::TempDir, Engine) {
    let (d, e) = db_with_cap(CAP);
    rows(&e, "INSERT (:Z {i: 0})");
    if n > 0 {
        let p = Params::from([(
            "is".to_string(),
            Value::List((1..=n as i64).map(Value::Int).collect()),
        )]);
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        first(&mut tx, "FOR i IN $is INSERT (:Z {i: i})", &p).unwrap();
        first(
            &mut tx,
            "MATCH (a:Z), (b:Z) WHERE b.i = a.i + 1 INSERT (a)-[:K]->(b)",
            &Params::new(),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    (d, e)
}

/// A path pattern of `hops` hops.
fn hops(hops: usize) -> String {
    format!(
        "MATCH ({} RETURN COUNT(*) AS c",
        ")-[:K]->(".repeat(hops) + ")"
    )
}

/// rmp #384: a component of more than 64 nodes and more than 64 edges is
/// planned; the join order used 64-bit masks.
#[test]
fn a_pattern_of_any_number_of_hops_counts_its_walks() {
    isolated(
        "query::exec::bounds_tests::a_pattern_of_any_number_of_hops_counts_its_walks",
        || {
            for n in 1..=130 {
                let (_d, e) = chain(n);
                assert_eq!(
                    value(&e, &hops(n), &Params::new()),
                    Ok(Value::Int(1)),
                    "{n} hops on a chain of {n} edges"
                );
            }
            // A chain of 121 nodes has 121 - h walks of h hops.
            let (_d, e) = chain(120);
            for (h, want) in [(50, 71), (63, 58), (64, 57), (65, 56), (66, 55), (128, 0)] {
                let got = value(&e, &hops(h), &Params::new());
                assert_eq!(got, Ok(Value::Int(want)), "{h} hops");
            }
            assert_eq!(
                value(&e, &hops(1_000), &Params::new()),
                Err("42001".to_string())
            );
        },
    );
}

/// A shape of statement and the text of `n` repetitions of it.
type Shape = (&'static str, fn(usize) -> String);

/// Statements whose plan grows with their text.
fn shapes() -> Vec<Shape> {
    fn each(n: usize, sep: &str, f: impl Fn(usize) -> String) -> String {
        (0..n).map(f).collect::<Vec<_>>().join(sep)
    }
    vec![
        ("hops", hops),
        ("MATCH", |n| {
            each(n, " ", |i| format!("MATCH (a{i}:Z)")) + " RETURN COUNT(*) AS c"
        }),
        ("LET", |n| {
            each(n, " ", |i| format!("LET v{i} = {i}")) + " RETURN 1 AS x"
        }),
        ("FILTER", |n| {
            "MATCH (a:Z) ".to_string()
                + &each(n, " ", |i| format!("FILTER a.i <> {}", i + 1))
                + " RETURN 1 AS x"
        }),
        ("OPTIONAL MATCH", |n| {
            "MATCH (a:Z) ".to_string()
                + &each(n, " ", |i| format!("OPTIONAL MATCH (a)-[:K]->(b{i})"))
                + " RETURN 1 AS x"
        }),
        ("NEXT", |n| {
            each(n, " NEXT ", |i| format!("RETURN {i} AS x"))
        }),
        ("disconnected parts", |n| {
            format!(
                "MATCH {} RETURN 1 AS x",
                each(n, ", ", |_| "()-[]->()".into())
            )
        }),
        ("quantified steps", |n| {
            format!("MATCH (){} RETURN 1 AS x", "-[:K]->{0,2}()".repeat(n))
        }),
        ("LET items", |n| {
            format!(
                "LET {} RETURN 1 AS x",
                each(n, ", ", |i| format!("v{i} = {i}"))
            )
        }),
        ("RETURN items", |n| {
            format!("RETURN {}", each(n, ", ", |i| format!("{i} AS v{i}")))
        }),
        ("variables of one MATCH", |n| {
            format!(
                "MATCH {} RETURN 1 AS x",
                each(n, ", ", |i| format!("(n{i}:Z)"))
            )
        }),
        ("EXISTS in FILTER", |n| {
            "MATCH (a:Z) ".to_string()
                + &each(n, " ", |_| "FILTER EXISTS { MATCH (a) }".into())
                + " RETURN 1 AS x"
        }),
        ("grouped", |n| {
            "MATCH (a:Z) RETURN a.i AS x ".to_string() + &"NEXT RETURN x, COUNT(*) AS c ".repeat(n)
        }),
        ("sorted", |n| {
            "MATCH (a:Z) RETURN a.i AS x ".to_string() + &"NEXT RETURN x ORDER BY x ".repeat(n)
        }),
        ("top", |n| {
            "MATCH (a:Z) RETURN a.i AS x ".to_string()
                + &"NEXT RETURN x ORDER BY x LIMIT 3 ".repeat(n)
        }),
        ("distinct", |n| {
            "MATCH (a:Z) RETURN a.i AS x ".to_string() + &"NEXT RETURN DISTINCT x ".repeat(n)
        }),
        ("FOR", |n| {
            each(n, " ", |i| format!("FOR v{i} IN [1]")) + " RETURN 1 AS x"
        }),
        ("shortest paths", |n| {
            "MATCH (a:Z) ".to_string()
                + &each(n, " ", |_| "MATCH ANY SHORTEST (a)-[:K]->{0,3}(b)".into())
                + " RETURN 1 AS x"
        }),
        ("nested EXISTS", |n| {
            "MATCH (a:Z) FILTER EXISTS { ".repeat(n)
                + "RETURN 1 AS x"
                + &" } RETURN 1 AS x".repeat(n)
        }),
        ("nested expression", |n| {
            format!(
                "MATCH (a:Z) RETURN {}a.i{} AS x",
                "(1 + ".repeat(n),
                ")".repeat(n)
            )
        }),
        ("INSERT", |n| {
            each(n, " ", |i| format!("INSERT (:Y {{i: {i}}})")) + " RETURN 1 AS x"
        }),
    ]
}

/// The shapes whose pairs of edges or whose nesting of the text have a limit
/// of their own: 1 000 repetitions may be refused.
const COSTLY: [&str; 5] = [
    "hops",
    "nested EXISTS",
    "nested expression",
    "disconnected parts",
    "quantified steps",
];

/// Those that nest the text.
const NESTED: [&str; 2] = ["nested EXISTS", "nested expression"];

/// rmp #382: a statement of any size returns its rows or a GQLSTATUS
/// error; the operators recurse once per level of the plan. A thousand
/// clauses are never too complex: they ran before plans had a limit.
#[test]
fn a_plan_of_any_size_runs_or_is_refused() {
    isolated(
        "query::exec::bounds_tests::a_plan_of_any_size_runs_or_is_refused",
        || {
            let (_d, e) = chain(0);
            for (name, text) in shapes() {
                for n in [50, 64, 1_000, 3_000, 10_000] {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    tx.memory_limit = Some(LIMIT);
                    let text = text(n);
                    match first(&mut tx, &text, &Params::new()) {
                        Ok((rows, _)) => println!("{name} x{n}: {rows} rows"),
                        Err(err) => {
                            println!("{name} x{n}: {err}");
                            assert!(
                                ["42001", "51N72", "51N73"].contains(&err.code()),
                                "{name} x{n}: {err}"
                            );
                            // The parser limits the nesting of the text
                            // (`parser::MAX_DEPTH`): 50 repetitions fit.
                            if NESTED.contains(&name) && n > 50 {
                                assert!(err.to_string().contains("nests too deeply"), "{err}");
                                continue;
                            }
                            let few = if COSTLY.contains(&name) { 64 } else { 1_000 };
                            assert!(
                                n > few || (n > 64 && err.code() != "42001"),
                                "{name} x{n} is refused: {err}"
                            );
                        }
                    }
                }
            }
        },
    );
}

/// The bytes from this frame down to the deepest page that this thread's
/// stack has touched: in memory or in swap (`/proc/self/pagemap`, bits 63 and
/// 62, proc_pid_pagemap(5)). `Rss` of the mapping will not do: it leaves out
/// swapped pages, and the kernel may join the stack and its neighbour above
/// into one mapping. Below the stack is its guard, so the mapping starts with
/// the stack.
fn stack_depth() -> usize {
    use std::os::unix::fs::FileExt;
    let marker = 0u8;
    let here = std::ptr::from_ref(std::hint::black_box(&marker)).addr();
    let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut mapping = None;
    let mut page = 0;
    for line in smaps.lines() {
        let mut words = line.split_whitespace();
        let first = words.next().unwrap();
        if let Some((lo, hi)) = first.split_once('-') {
            let at = |s| usize::from_str_radix(s, 16).unwrap();
            if (at(lo)..at(hi)).contains(&here) {
                mapping = Some(at(lo));
            }
        } else if mapping.is_some() && first == "KernelPageSize:" {
            page = words.next().unwrap().parse::<usize>().unwrap() << 10;
            break;
        }
    }
    let low = mapping.expect("a mapping holds the stack") / page;
    let mut entries = vec![0; (here / page - low + 1) * 8];
    std::fs::File::open("/proc/self/pagemap")
        .unwrap()
        .read_exact_at(&mut entries, low as u64 * 8)
        .unwrap();
    let deepest = entries
        .as_chunks::<8>()
        .0
        .iter()
        .map(|e| u64::from_le_bytes(*e))
        // Bit 58: a guard page of a libc that installs it with madvise(2).
        .position(|e| e >> 62 != 0 && e >> 58 & 1 == 0)
        .expect("this frame's page is touched");
    here - (low + deepest) * page
}

/// Runs `f` on a new thread with a stack of [`REQUEST_STACK`] bytes and
/// returns the most bytes of it `f` used, by the pages it touched.
fn stack_used(f: impl FnOnce() + Send) -> usize {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(REQUEST_STACK)
            .spawn_scoped(s, || {
                // A stack used before would hide what `f` uses.
                let before = stack_depth();
                assert!(before < 1 << 20, "{before} bytes touched before the run");
                f();
                stack_depth()
            })
            .unwrap()
            .join()
            .unwrap()
    })
}

/// rmp #382: the measure of the other tests sees the depth that a thread has
/// reached and left.
#[test]
fn stack_used_is_the_depth_reached() {
    #[inline(never)]
    fn down(levels: usize) -> u8 {
        let frame = std::hint::black_box([levels as u8; 4096]);
        if levels == 0 {
            return frame[0];
        }
        down(levels - 1).wrapping_add(std::hint::black_box(&frame)[1])
    }
    for levels in [1_000, 4_000] {
        let used = stack_used(|| {
            std::hint::black_box(down(levels));
        });
        assert!(
            (levels * 4096..REQUEST_STACK).contains(&used),
            "{used} bytes for {levels} frames of 4 KiB"
        );
    }
}

/// Runs `f` on a thread with a stack of [`SMALL_STACK`] bytes.
fn on_a_small_stack(f: impl FnOnce() + Send) {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(SMALL_STACK)
            .spawn_scoped(s, f)
            .unwrap()
            .join()
            .unwrap();
    });
}

/// The most repetitions of a shape the planner accepts; 1 000 for a shape
/// whose plan does not grow with them.
fn largest(e: &Engine, name: &str, text: fn(usize) -> String) -> usize {
    let levels = |n| {
        let mut tx = e.begin(Isolation::Serializable).unwrap();
        let c = run(&text(n), &mut tx, &session(), &Params::new());
        c.map(|c| c.st.levels)
    };
    if COSTLY.contains(&name) {
        let (mut low, mut high) = (1, MAX_PLAN_DEPTH);
        while low < high {
            let mid = (low + high).div_ceil(2);
            match levels(mid) {
                Ok(_) => low = mid,
                Err(_) => high = mid - 1,
            }
        }
        return low;
    }
    // Every repetition adds the same number of levels.
    let (a, b) = (levels(10).unwrap(), levels(20).unwrap());
    if a == b {
        return 1_000;
    }
    let n = 10 + (MAX_PLAN_DEPTH - a) * 10 / (b - a);
    assert!(levels(n + 1).is_err(), "{name} x{} is accepted", n + 1);
    n
}

/// rmp #382: the deepest plan the planner accepts is planned, described,
/// run and profiled in three quarters of the stack of a request thread,
/// whatever its operators; the rest is for the text of a nested statement,
/// the expressions and an application's routine.
#[test]
fn the_deepest_plan_leaves_stack_free() {
    isolated(
        "query::exec::bounds_tests::the_deepest_plan_leaves_stack_free",
        || {
            let shown = |b: usize, levels: usize| format!("{} ({})", b >> 10, b / levels);
            let (_d, e) = chain(0);
            for (name, text) in shapes() {
                let low = largest(&e, name, text);
                let text = text(low);
                let mut levels = 0;
                let mut used = [0; 3];
                used[0] = stack_used(|| {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    super::explain(&text, &mut tx, &session(), &Params::new()).unwrap();
                });
                used[1] = stack_used(|| {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
                    levels = c.st.levels;
                    drop(c);
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let _ = first(&mut tx, &text, &Params::new());
                });
                used[2] = stack_used(|| {
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let mut c = super::profile(&text, &mut tx, &session(), &Params::new()).unwrap();
                    while let Ok(Some(_)) = c.next_batch(&mut tx) {}
                    c.profile().unwrap();
                });
                println!(
                    "{name} x{low}: {levels} levels; KiB of stack (bytes per level): explain {}, \
                     run {}, profile {}",
                    shown(used[0], levels),
                    shown(used[1], levels),
                    shown(used[2], levels)
                );
                let most = used.into_iter().max().unwrap();
                assert!(
                    most <= REQUEST_STACK / 4 * 3,
                    "{name}: {most} bytes of stack for {levels} levels"
                );
            }
        },
    );
}

/// rmp #382: what the application holds of a statement, its cursor, its
/// plan and the plan's description, is dropped, copied, compared and printed
/// on a thread of the application with a small stack.
#[test]
fn a_deep_plan_ends_on_a_small_stack() {
    isolated(
        "query::exec::bounds_tests::a_deep_plan_ends_on_a_small_stack",
        || {
            let (_d, e) = chain(0);
            let n = MAX_PLAN_DEPTH - 10;
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            let optional = "MATCH (a:Z) ".to_string()
                + &"OPTIONAL MATCH (a)-[:K]->() ".repeat(n)
                + "RETURN 1 AS x";
            let set = "MATCH (a:Z) ".to_string() + &"SET a.i = 0 ".repeat(n) + "RETURN 1 AS x";
            // Dropped before its first pull, and between two pulls.
            for (text, pulls) in [(optional, 0), (set, 1)] {
                let mut c = super::profile(&text, &mut tx, &session(), &Params::new()).unwrap();
                for _ in 0..pulls {
                    c.next_batch(&mut tx).unwrap().expect("a batch");
                }
                let d = c.profile().unwrap();
                on_a_small_stack(move || {
                    drop(c);
                    let copy: Description = d.clone();
                    assert!(copy == d);
                    let shown = format!("{d:?}");
                    assert_eq!(
                        shown.matches("Description { level: ").count(),
                        // Quotes inside the details are escaped.
                        shown.matches(", name: \"").count()
                    );
                    assert!(shown.contains(&format!("level: {}", MAX_PLAN_DEPTH / 2)));
                    drop(copy);
                });
            }
            drop(tx);
            // The plan cache holds the last references to the plans.
            on_a_small_stack(move || drop(e));
        },
    );
}

/// rmp #386: the pairs of edges are counted over the whole statement.
#[test]
fn the_edge_pairs_of_a_statement_are_bounded() {
    let (_d, e) = chain(0);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let one = |edges: usize| format!("MATCH ({}) ", ")-[:K]->(".repeat(edges));
    for (text, fits) in [
        (one(256), true),
        (one(257), false),
        (one(100).repeat(6), true),
        (one(100).repeat(7), false),
    ] {
        let r = crate::query::plan::MAX_EDGE_PAIRS;
        let got = run(
            &(text + "RETURN 1 AS x"),
            &mut tx,
            &session(),
            &Params::new(),
        );
        match got {
            Ok(_) => assert!(fits, "more than {r} pairs"),
            Err(err) => {
                assert_eq!((err.code(), fits), ("42001", false), "{err}");
                tx = e.begin(Isolation::Snapshot).unwrap();
            }
        }
    }
}

/// Runs `text` under the memory limit [`LIMIT`] and checks the peak heap
/// of the thread and the accountant: the statement returns, or fails with
/// 51N72 or 51N73, and the peak stays within the limit and [`ALLOWANCE`].
/// Returns the outcome.
pub(crate) fn bounded(e: &Engine, name: &str, text: &str, params: &Params) -> Result<usize, Error> {
    // The test's wrapper encodes every row it checks.
    e.core().asserting_ops.store(false, Ordering::Relaxed);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    tx.memory_limit = Some(LIMIT);
    let mut r = None;
    let heap = allocation_counter::measure(|| {
        r = Some(first(&mut tx, text, params).map(|(n, _)| n));
    });
    let r = r.unwrap();
    println!(
        "{name}: {r:?}, peak heap {:.1} MiB",
        heap.bytes_max as f64 / 1_048_576.0
    );
    assert!(
        heap.bytes_max <= LIMIT + ALLOWANCE,
        "{name}: peak heap {} B",
        heap.bytes_max
    );
    if let Err(err) = &r {
        assert!(["51N72", "51N73"].contains(&err.code()), "{name}: {err}");
    }
    r
}

/// `LET v0 = <seed> LET v1 = v0 || v0 …`: `n` doublings.
fn doubled(seed: &str, n: usize) -> String {
    let mut t = format!("LET v0 = {seed}");
    for i in 0..n {
        write!(t, " LET v{} = v{i} || v{i}", i + 1).unwrap();
    }
    t
}

fn ints(n: i64) -> Params {
    Params::from([(
        "p".to_string(),
        Value::List((0..n).map(Value::Int).collect()),
    )])
}

/// rmp #415: the values expressions build count against the memory limit.
#[test]
fn computed_values_stay_within_the_memory_limit() {
    isolated(
        "query::exec::bounds_tests::computed_values_stay_within_the_memory_limit",
        || {
            let (_d, e) = chain(0);
            let none = Params::new();
            for n in [16, 20, 25, 28] {
                for (kind, seed, size) in [
                    ("string", "'aaaaaaaa'", "CHAR_LENGTH"),
                    ("list", "[1]", "SIZE"),
                ] {
                    let text = format!("{} RETURN {size}(v{n}) AS x", doubled(seed, n));
                    let r = bounded(&e, &format!("{kind} doubled {n} times"), &text, &none);
                    assert_eq!(
                        r.is_ok(),
                        n <= 16 || (n == 20 && kind == "string"),
                        "{kind} {n}: {r:?}"
                    );
                }
            }
            // 24 bytes an element: 36 MB for the last.
            for n in [1_000, 100_000, 1_000_000, 1_500_000] {
                let r = bounded(
                    &e,
                    &format!("a list of {n} built per row"),
                    "FOR i IN $p LET l = $p || [i] RETURN CARDINALITY(l) AS x LIMIT 1",
                    &ints(n),
                );
                assert_eq!(r.is_ok(), n < 1_500_000, "{n}: {r:?}");
            }
            // Large values through the operators that hold, encode or copy rows.
            let big = doubled("'aaaaaaaa'", 17);
            for tail in [
                "FOR i IN [1, 2, 3, 4] RETURN DISTINCT v17 || 'a' AS x",
                "RETURN v17 || 'a' AS x ORDER BY x",
                "RETURN v17 || 'a' AS x ORDER BY x LIMIT 1",
                "RETURN MAX(v17 || 'a') AS x",
                "FOR i IN $p RETURN COLLECT_LIST(v17 || 'a') AS x",
                "FOR i IN $p RETURN v17 || 'a' AS x",
                "FOR i IN $p FILTER CHAR_LENGTH(v17 || 'a') = 0 RETURN 1 AS x",
                "FOR i IN $p RETURN UPPER(v17) AS x",
                "FOR i IN $p RETURN i, [v17 || 'a', i] AS x ORDER BY i DESC",
                "FOR i IN $p INSERT (:W {s: v17 || 'a'})",
            ] {
                let _ = bounded(&e, tail, &format!("{big} {tail}"), &ints(100));
            }
        },
    );
}

/// A list nested `n` levels deep.
fn nested(n: usize) -> Value {
    let mut v = Value::Int(1);
    for _ in 0..n {
        v = Value::List(Arc::from(vec![v]));
    }
    v
}

/// The uses of a value: comparing, hashing, ordering, storing.
const USES: [&str; 9] = [
    "RETURN {v} AS x",
    "RETURN {v} = {v} AS x",
    "RETURN DISTINCT {v} AS x",
    "RETURN {v} AS x ORDER BY x",
    "RETURN MAX({v}) AS x",
    "RETURN [{v}] AS x",
    "RETURN COLLECT_LIST({v}) AS x",
    "INSERT (:W {p: {v}})",
    "MATCH (a:Z) SET a.p = {v}",
];

/// rmp #411: a parameter nested deeper than a value may be is refused in
/// every use, and dropped, without passing the stack.
#[test]
fn a_deep_parameter_is_refused() {
    isolated(
        "query::exec::bounds_tests::a_deep_parameter_is_refused",
        || {
            let (_d, e) = chain(0);
            for n in [limits::MAX_DEPTH + 1, 100_000, 1_000_000] {
                for u in USES {
                    let given = limits::Given(Params::from([("p".to_string(), nested(n))]));
                    let mut tx = e.begin(Isolation::Serializable).unwrap();
                    let err = first(&mut tx, &u.replace("{v}", "$p"), &given).unwrap_err();
                    assert_eq!(err.code(), "22N11", "{u}: {err}");
                    assert!(err.message().contains("$p"), "{err}");
                }
            }
            // The deepest value that is accepted works, and an operator that
            // spills can write it and read it back.
            let v = nested(limits::MAX_DEPTH);
            let mut b = Vec::new();
            record::encode_row(std::slice::from_ref(&v), &mut b).unwrap();
            assert_eq!(record::decode_row(&b), Some(vec![v.clone()]));
            let p = Params::from([("p".to_string(), v.clone())]);
            for u in &USES[..5] {
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let (n, _) = first(&mut tx, &u.replace("{v}", "$p"), &p).unwrap();
                assert_eq!(n, 1, "{u}");
            }
            // One level more, built by the statement.
            for u in ["RETURN [$p] AS x", "RETURN COLLECT_LIST($p) AS x"] {
                assert_eq!(value(&e, u, &p), Err("22N11".to_string()), "{u}");
            }
        },
    );
}

/// rmp #411: a list of 2^40 parts in 2 KiB of shared lists is refused where
/// it is built, and as a parameter, before any walk over it.
#[test]
fn a_value_of_shared_parts_is_refused_by_its_size() {
    isolated(
        "query::exec::bounds_tests::a_value_of_shared_parts_is_refused_by_its_size",
        || {
            let (_d, e) = chain(0);
            let mut text = "LET v0 = [1]".to_string();
            for i in 0..40 {
                write!(text, " LET v{} = [v{i}, v{i}]", i + 1).unwrap();
            }
            let mut v = nested(1);
            for _ in 0..40 {
                v = Value::List(Arc::from(vec![v.clone(), v]));
            }
            let p = Params::from([("p".to_string(), v)]);
            for u in USES {
                let r = bounded(
                    &e,
                    u,
                    &format!("{text} {}", u.replace("{v}", "v40")),
                    &Params::new(),
                );
                assert!(r.is_err(), "{u}");
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let err = first(&mut tx, &u.replace("{v}", "$p"), &p).unwrap_err();
                assert_eq!(err.code(), "22N11", "{u}: {err}");
            }
        },
    );
}

/// rmp #422: a path parameter that does not alternate nodes and edges is
/// refused in every use, naming the parameter, also inside a list or a
/// record.
#[test]
fn a_malformed_path_parameter_is_refused() {
    let (_d, e) = db_with_cap(CAP);
    let path = |n: u64| Value::Path((0..n).collect::<Vec<_>>().into());
    for n in [0, 2, 4] {
        for v in [
            path(n),
            Value::List(Arc::from(vec![Value::Null, path(n)])),
            Value::Record(Arc::from(vec![(Arc::from("a"), path(n))])),
        ] {
            let p = Params::from([("p".to_string(), v)]);
            for u in [
                "RETURN $p AS x",
                "RETURN $p || $p AS x",
                "RETURN PATH_LENGTH($p) AS x",
                "RETURN ELEMENTS($p) AS x",
                "RETURN $p = $p AS x",
                "RETURN 1 AS x",
            ] {
                let mut tx = e.begin(Isolation::Serializable).unwrap();
                let err = first(&mut tx, u, &p).unwrap_err();
                assert_eq!(err.code(), "22N11", "{u} of {n}: {err}");
                assert!(err.message().contains("$p"), "{err}");
            }
        }
    }
}

/// rmp #422, TS-21: a node, an edge or a path parameter may name elements
/// that the graph does not hold; their properties read NULL.
#[test]
fn a_parameter_may_name_a_missing_element() {
    let (_d, e) = db_with_cap(CAP);
    let p = Params::from([
        ("n".to_string(), Value::Node(900)),
        ("e".to_string(), Value::Edge(901)),
        ("w".to_string(), Value::Path(Arc::from(vec![900, 901, 902]))),
    ]);
    for (text, want) in [
        ("RETURN $n.v AS x", Value::Null),
        ("RETURN $e.v AS x", Value::Null),
        ("RETURN PATH_LENGTH($w) AS x", Value::Int(1)),
    ] {
        assert_eq!(value(&e, text, &p), Ok(want), "{text}");
    }
}

/// rmp #427: an `Apply` that a `LIMIT` or an `EXISTS` stops before its end
/// leaves no argument row behind, and no later evaluation reads one.
#[test]
fn an_apply_stopped_early_leaves_no_argument_row() {
    let (_d, e) = chain(3);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    for (text, want) in [
        // The subquery stops at its first row, inside its `Apply`.
        (
            "MATCH (a:Z) FILTER EXISTS { MATCH (b:Z) OPTIONAL MATCH (b)-[:K]->(c) RETURN 1 AS y } RETURN a.i AS x",
            vec![0, 1, 2, 3],
        ),
        (
            "MATCH (a:Z) RETURN VALUE { MATCH (b:Z) WHERE b.i >= a.i OPTIONAL MATCH (b)-[:K]->(c) RETURN b.i AS y ORDER BY y LIMIT 1 } AS x",
            vec![0, 1, 2, 3],
        ),
        (
            "MATCH (a:Z) FILTER EXISTS { MATCH (b:Z), (c:Z) WHERE b.i = a.i OPTIONAL MATCH (b)-[:K]->(d) RETURN 1 AS y LIMIT 1 } RETURN a.i AS x",
            vec![0, 1, 2, 3],
        ),
    ] {
        let mut c = run(text, &mut tx, &session(), &Params::new()).unwrap();
        let mut got = Vec::new();
        while let Some(b) = c.next_batch(&mut tx).unwrap() {
            got.extend(b.rows().map(|r| r[0].clone()));
        }
        got.sort_by(crate::types::total_cmp);
        assert_eq!(
            got,
            want.into_iter().map(Value::Int).collect::<Vec<_>>(),
            "{text}"
        );
        assert_eq!(c.st.args.len(), 0, "{text}: argument rows left");
    }
}

/// rmp #427: as above with a subquery of more rows than a batch holds. An
/// `Apply` returns before its end only with a full batch, so a shorter one
/// always ended and popped its row: each evaluation left one here.
#[test]
fn an_apply_stopped_with_a_full_batch_leaves_no_argument_row() {
    let (_d, e) = chain(super::BATCH + 100);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    const OUTER: i64 = 20;
    let sub = "MATCH (b:Z) OPTIONAL MATCH (b)-[:K]->(c) RETURN 1 AS y";
    for (text, optional) in [
        (format!("FILTER EXISTS {{ {sub} }} RETURN a.i AS x"), false),
        (
            format!("FILTER EXISTS {{ {sub} LIMIT 1 }} RETURN a.i AS x"),
            false,
        ),
        // The outer `Apply` pops its row after the inner one was stopped.
        (
            format!(
                "OPTIONAL MATCH (a)-[:K]->(d) WHERE NOT EXISTS {{ {sub} }} \
                 RETURN a.i AS x, d.i AS z"
            ),
            true,
        ),
    ] {
        let text = format!("MATCH (a:Z) WHERE a.i < {OUTER} {text}");
        let mut c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
        let mut got = Vec::new();
        while let Some(b) = c.next_batch(&mut tx).unwrap() {
            got.extend(b.rows().map(<[Value]>::to_vec));
        }
        got.sort_by(|a, b| crate::types::total_cmp(&a[0], &b[0]));
        let want: Vec<Vec<Value>> = (0..OUTER)
            .map(|i| {
                let mut r = vec![Value::Int(i)];
                r.extend(optional.then_some(Value::Null));
                r
            })
            .collect();
        assert_eq!(got, want, "{text}");
        assert_eq!(c.st.args.len(), 0, "{text}: argument rows left");
    }
}

/// rmp #427: the iterations found from one node of high degree count
/// against the memory limit as they are found.
#[test]
fn the_iterations_of_a_high_degree_node_are_charged() {
    isolated(
        "query::exec::bounds_tests::the_iterations_of_a_high_degree_node_are_charged",
        || {
            let (_d, e) = chain(0);
            let mut tx = e.begin(Isolation::Serializable).unwrap();
            first(
                &mut tx,
                "MATCH (a:Z) FOR i IN $p INSERT (a)-[:K]->(:Y)",
                &ints(300_000),
            )
            .unwrap();
            tx.commit().unwrap();
            for text in [
                "MATCH (a:Z)-[:K]->{1,2}(b) RETURN COUNT(*) AS c",
                "MATCH ANY SHORTEST (a:Z)-[:K]->{1,2}(b) RETURN COUNT(*) AS c",
            ] {
                let _ = bounded(&e, text, text, &Params::new());
            }
        },
    );
}

/// The charges end with the rows: once a statement's cursor and its batches
/// are dropped nothing is charged, and its reservation is given back.
#[test]
fn a_dropped_statement_holds_no_charge() {
    let (_d, e) = chain(20);
    let mut tx = e.begin(Isolation::Snapshot).unwrap();
    let vars: Vec<String> = (0..60)
        .map(|i| format!("(n{i}:Z {{i: {}}})", i % 20))
        .collect();
    // Every variable is read at the end, so that the rows hold them all.
    let sum: Vec<String> = (0..60).map(|i| format!("n{i}.i")).collect();
    let before = tx.memory_held();
    for text in [
        format!("MATCH {} RETURN {} AS x", vars.join(", "), sum.join(" + ")),
        format!(
            "{} FOR i IN [1, 2, 3] RETURN v12 || 'a' AS x",
            doubled("'aaaaaaaa'", 12)
        ),
        "MATCH (a:Z) OPTIONAL MATCH (a)-[:K]->(b) RETURN COLLECT_LIST(b.i) AS x ORDER BY x"
            .to_string(),
    ] {
        let mut c = run(&text, &mut tx, &session(), &Params::new()).unwrap();
        let mut most = 0;
        while let Some(b) = c.next_batch(&mut tx).unwrap() {
            // While the batch and its values are held.
            most = most.max(c.st.ledger.charged());
            drop(b);
        }
        assert!(most > 0 || text.contains("COLLECT"), "{text}: no charge");
        // The operators, which hold the last batches, end with the cursor.
        let super::Cursor { root, st, .. } = c;
        drop(root);
        assert_eq!(st.ledger.charged(), 0, "{text}");
        drop(st);
        assert_eq!(tx.memory_held(), before, "{text}: reservation left");
    }
}

/// rmp #416: a sum of bytes past `u64` is refused, where a wrapped one was
/// granted.
#[test]
fn a_byte_sum_past_u64_is_refused() {
    let (_d, e) = db_with_cap(CAP);
    let mut tx = e.begin(Isolation::Serializable).unwrap();
    let mut st = super::spill_tests::state(None);
    let mut cx = super::Cx {
        tx: &mut tx,
        st: &mut st,
    };
    let mut held = super::Held::default();
    held.grow(&mut cx, 1 << 20).unwrap();
    let r = held.grow(&mut cx, u64::MAX - 1_000);
    assert_eq!(r.unwrap_err().code(), "51N72");
}

/// The operands of a set operator run one after the other, so the memory of
/// one is enough for any number of them: also below a `LIMIT`, which stops an
/// operand before its end, and below an operator that has read it whole (rmp
/// #656).
#[test]
fn an_operand_that_has_ended_holds_no_memory() {
    let (_d, e) = db_with_cap(4 << 20);
    rows(
        &e,
        "INSERT (a:A {i: 1}), (b:A {i: 2}), (a)-[:R]->(b), (b)-[:R]->(a), (a)-[:R]->(a)",
    );
    for one in [
        "MATCH ANY (a)-[]->{1,3}(b) RETURN a.i AS i",
        "MATCH SHORTEST 1 GROUPS (a)-[e]-{1,2}(b) RETURN a.i AS i LIMIT 1",
        "MATCH TRAIL (a)-[]->{1,3}(b) RETURN a.i AS i LIMIT 1",
        "MATCH ANY (a)-[]->{1,3}(b) RETURN SUM(a.i) AS i",
    ] {
        let n = rows(&e, one).len();
        assert!(n > 0, "{one}");
        for op in ["UNION ALL", "INTERSECT ALL", "EXCEPT ALL"] {
            let text = vec![format!("{{ {one} }}"); 60].join(&format!(" {op} "));
            let want = match op {
                "UNION ALL" => 60 * n,
                "INTERSECT ALL" => n,
                _ => 0,
            };
            assert_eq!(rows(&e, &text).len(), want, "{op}: {one}");
        }
    }
}
