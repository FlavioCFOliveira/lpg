//! The naive reference evaluator (rmp #467): nested loops over the graph in
//! memory, no planner, no index, no shared code with `src/query`.
//!
//! The rules are those of TS-20 and TS-21; the differential runner (rmp
//! #468) compares its answers with Neo4j's, so that the evaluator is itself
//! validated by an engine that is not lpg.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ops::RangeInclusive;

use rand::SeedableRng;
use rand::rngs::ChaCha8Rng;
use rand::seq::SliceRandom;

use super::ast::{
    Agg, Clause, Cmp, Dir, Element, Expr, Fun, Label, NewEnd, Order, Page, Path, Quant, Query,
    RemoveItem, Return, Select, SetItem, SetOp, Step, Truth, When,
};
use super::path::Rules;
pub(crate) use super::value::Fault;
use super::value::{
    COLUMNS, Eval, ExactSum, TYPE, arithmetic, as_float, by_row, call, compare, component, concat,
    equal, list, negate, negated_order, neo4j, normal, not_distinct, open_in_neo4j, same, total,
};
use crate::types::{IsoDuration, Value};

/// A node of the model graph.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Node {
    pub(crate) labels: BTreeSet<String>,
    pub(crate) props: BTreeMap<String, Value>,
}

/// An edge of the model graph.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Edge {
    pub(crate) label: String,
    pub(crate) from: u64,
    pub(crate) to: u64,
    /// Whether it has a direction.
    pub(crate) directed: bool,
    pub(crate) props: BTreeMap<String, Value>,
}

/// The model graph, by element identifier.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Graph {
    pub(crate) nodes: BTreeMap<u64, Node>,
    pub(crate) edges: BTreeMap<u64, Edge>,
}

impl Graph {
    /// The graph without the property `key`.
    pub(crate) fn without(mut self, key: &str) -> Graph {
        let nodes = self.nodes.values_mut().map(|n| &mut n.props);
        for p in nodes.chain(self.edges.values_mut().map(|e| &mut e.props)) {
            p.remove(key);
        }
        self
    }
}

/// The variables in scope.
pub(crate) type Env = BTreeMap<String, Value>;

/// The GQLSTATUS codes with which something may fail: the operands of one
/// row have no order of evaluation, so any code of the row is right.
pub(crate) type Codes = BTreeSet<&'static str>;

/// A row of the statement, or the codes of the row that fails in its place.
/// A clause passes a failing row on, so that a page after it can stop
/// before it (rmp #523, #524).
pub(super) type Row<T> = Result<T, Codes>;

/// The entry of an [`Env`] that says that a predicate of the pattern failed
/// for this match: positions in [`CODES`]. No variable has this name.
const TAINT: &str = "\u{0}";
/// The entry of an [`Env`] with a place in [`Reference::late`].
const LATE: &str = "\u{1}";

/// Every code the reference gives.
const CODES: [&str; 23] = [
    "22001", "22004", "22018", "22G0B", "22G0V", "22G0X", "22G0Y", "22G0W", "22000", "22003",
    "22008", "22011", "22012", "22015", "22G03", "22G05", "22G07", "22G0C", "22G0M", "22G0Z",
    "22G11", "22G14", "G1001",
];

/// Marks the match `env` with the codes of a predicate that failed.
pub(super) fn taint(env: &mut Env, codes: &Codes) {
    let mut all: Vec<Value> = match env.remove(TAINT) {
        Some(Value::List(l)) => l.to_vec(),
        _ => vec![],
    };
    for c in codes {
        let at = CODES.iter().position(|x| x == c);
        all.push(Value::Int(at.expect("a code of CODES") as i64));
    }
    env.insert(TAINT.to_owned(), Value::List(all.into()));
}

/// The codes of [`taint`], none for a match whose predicates all hold.
pub(super) fn tainted(env: &Env) -> Codes {
    let Some(Value::List(l)) = env.get(TAINT) else {
        return Codes::new();
    };
    l.iter()
        .map(|v| match v {
            Value::Int(i) => CODES[*i as usize],
            _ => unreachable!("a taint is a position"),
        })
        .collect()
}

/// Every code of the failing rows of `rows`.
fn all_codes<T>(rows: &[Row<T>]) -> Codes {
    let failing = rows.iter().filter_map(|r| r.as_ref().err());
    failing.flatten().copied().collect()
}

/// What the result must be at one place.
#[derive(Debug, Clone)]
pub(crate) enum Cell {
    /// This value, bit for bit.
    Exact(Value),
    /// One of these: the specification makes them equal and does not say
    /// which one stands for them (`DISTINCT`, grouping, `MIN`, `MAX`).
    OneOf(Vec<Value>),
    /// A list of these elements in any order, each one of its alternatives
    /// (`COLLECT_LIST` without an order).
    Bag(Vec<Vec<Value>>),
    /// A float aggregate: the exact result, to one rounding, and the bound
    /// of the rounding errors of any order of evaluation. With an integer,
    /// that integer is right too (a `SUM` whose partial sums leave `INT64`
    /// in some orders only).
    Near(f64, f64, Option<i64>),
    /// The mean of numbers whose sum no order of addition rounds: this
    /// float, bit for bit, where the mean is the sum over the count; the
    /// bound is for an engine that updates a mean.
    Mean(f64, f64),
    /// The mean of durations: its average length in nanoseconds and the
    /// bound of the error.
    Length(f64, f64),
}

impl Cell {
    fn exact(&self) -> Option<&Value> {
        match self {
            Cell::Exact(v) => Some(v),
            _ => None,
        }
    }

    /// A value to sort and group by.
    pub(super) fn key(&self) -> &Value {
        match self {
            Cell::Exact(v) => v,
            Cell::OneOf(v) => &v[0],
            _ => &Value::Null,
        }
    }

    /// Whether `v` is right here. `slack` widens the bounds of the float
    /// aggregates, for an engine with another algorithm.
    pub(crate) fn accepts(&self, v: &Value, slack: f64) -> bool {
        match self {
            Cell::Exact(x) => same(x, v),
            Cell::OneOf(xs) => xs.iter().any(|x| same(x, v)),
            Cell::Bag(xs) => {
                let Value::List(l) = v else { return false };
                let mut left: Vec<&Vec<Value>> = xs.iter().collect();
                l.len() == left.len()
                    && l.iter().all(|v| {
                        left.iter()
                            .position(|xs| xs.iter().any(|x| same(x, v)))
                            .map(|i| left.swap_remove(i))
                            .is_some()
                    })
            }
            Cell::Near(x, bound, int) => match v {
                Value::Int(i) => *int == Some(*i),
                Value::Float(f) => (f - x).abs() <= bound * slack,
                _ => false,
            },
            Cell::Mean(x, bound) => match v {
                Value::Float(f) if slack <= 1.0 => f.to_bits() == x.to_bits(),
                Value::Float(f) => (f - x).abs() <= bound * slack,
                _ => false,
            },
            Cell::Length(x, bound) => match v {
                Value::Duration(d) => (length(d) - x).abs() <= bound * slack,
                _ => false,
            },
        }
    }
}

/// The average length of a duration in nanoseconds.
fn length(d: &IsoDuration) -> f64 {
    (d.months() as f64 * 2_629_746.0 + d.days() as f64 * 86_400.0 + d.seconds() as f64) * 1e9
        + f64::from(d.nanos())
}

/// The rows a statement must return.
#[derive(Debug, Clone, Default)]
pub(crate) struct Answer {
    pub(crate) columns: Vec<String>,
    /// The rows before `OFFSET` and `LIMIT`, in order when there are keys.
    pub(crate) rows: Vec<Vec<Cell>>,
    /// The columns of the final `ORDER BY`, with their directions.
    pub(crate) keys: Vec<(usize, Order)>,
    pub(crate) offset: usize,
    pub(crate) limit: Option<usize>,
    /// The rows that fail.
    pub(crate) faults: Vec<Bad>,
    /// The place of each row in the order of a sort key that is no column:
    /// equal for rows that tie. Then `rows` are in this order and `keys` is
    /// empty.
    pub(crate) ranks: Vec<usize>,
    /// Whether the statement defines the place of each row without the final
    /// `ORDER BY`: `FOR` gives the elements of a list in order, `ORDER BY`
    /// without different rows that tie defines the order, and the other
    /// clauses keep it (TS-20). The rows of a pattern have none.
    pub(crate) ordered: bool,
    /// Codes that an engine may give although no row that the answer needs
    /// fails: see [`Reference::hidden`].
    pub(crate) hidden: Codes,
}

/// A row that fails.
#[derive(Debug, Clone)]
pub(crate) struct Bad {
    /// The number of good rows before it: only when the rows are `ordered`.
    before: usize,
    codes: Codes,
    /// `None` when there is no such row: a clause before the result, an
    /// aggregate, the key of a sort or a `DISTINCT` fails, and every page that counts the row
    /// needs it. Otherwise only the values of the result fail, and the
    /// statement needs them only when the row is on its page: the columns
    /// that the sort reads, the others NULL.
    keys: Option<Vec<Value>>,
}

/// What an engine returned.
pub(crate) enum Got<'a> {
    Rows(&'a [Vec<Value>]),
    /// An error: its code when it is a GQLSTATUS, and the rows before it
    /// when the engine gives them.
    Error(Option<&'a str>, Option<&'a [Vec<Value>]>),
}

/// What [`Answer::judge`] says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ruling {
    /// The rows are right.
    Right,
    /// The error is that of a row that the answer needs, after the right
    /// rows.
    Failed,
    /// An error on a row that the answer may not need; why that is right.
    Free(&'static str),
    /// The class of the difference and its text.
    Wrong(String, String),
}

/// The freedom of an engine to choose the rows of a page.
pub(crate) const NO_ORDER: &str = "the page may hold the failing row: the rows have no order";
/// The freedom of an engine to evaluate more than the reference.
pub(crate) const EARLY: &str = "a predicate or an operand is evaluated earlier";
/// The freedom of an engine to order rows with the same sort keys.
pub(crate) const TIED: &str = "the page may hold the failing row: it ties with another";

/// Codes of each row and the columns to sort it by.
type Placed<'a> = (Vec<&'a Value>, Option<&'a Codes>);

impl Answer {
    /// The answer of a statement that fails before its first row.
    fn failed(codes: Codes) -> Answer {
        Answer {
            faults: vec![Bad {
                before: 0,
                codes,
                keys: None,
            }],
            ordered: true,
            ..Answer::default()
        }
    }

    /// Whether the statement fails without a row, as a write does.
    pub(crate) fn fails(&self) -> bool {
        self.rows.is_empty() && !self.faults.is_empty()
    }

    /// The page: its first place and its number of rows, failing ones
    /// included.
    fn window(&self) -> (usize, usize) {
        let all = self.rows.len() + self.faults.len();
        let from = self.offset.min(all);
        let left = all - from;
        (from, self.limit.map_or(left, |l| l.min(left)))
    }

    /// The rows in order, the failing ones in their places.
    fn stream(&self) -> Vec<Result<&Vec<Cell>, &Bad>> {
        let mut out = Vec::new();
        let mut faults = self.faults.iter().peekable();
        for (i, row) in self.rows.iter().enumerate() {
            while let Some(bad) = faults.next_if(|bad| bad.before <= i) {
                out.push(Err(bad));
            }
            out.push(Ok(row));
        }
        out.extend(faults.map(Err));
        out
    }

    /// The codes of the rows that a clause before the result fails.
    fn unmade(&self) -> Codes {
        let bad = self.faults.iter().filter(|b| b.keys.is_none());
        bad.flat_map(|b| b.codes.iter().copied()).collect()
    }

    /// The rows in the order of the sort keys, with the codes of those whose
    /// values fail. No row may be unmade.
    fn sorted(&self) -> Vec<Placed<'_>> {
        let good = self
            .rows
            .iter()
            .map(|r| (r.iter().map(Cell::key).collect(), None));
        let bad = self.faults.iter().map(|b| {
            let keys = b.keys.as_ref().expect("a made row");
            (keys.iter().collect(), Some(&b.codes))
        });
        let mut all: Vec<Placed> = good.chain(bad).collect();
        all.sort_by(|a, b| by_keys(&self.keys, |i| a.0[i], |i| b.0[i]));
        all
    }

    /// Whether each of `got` is another one of the rows.
    fn holds_all(&self, got: &[Vec<Value>], slack: f64) -> Option<String> {
        let mut left: Vec<&Vec<Cell>> = self.rows.iter().collect();
        for row in got {
            match left.iter().position(|want| accepts(want, row, slack)) {
                Some(at) => {
                    left.swap_remove(at);
                }
                None => return Some(format!("the row {row:?} is not expected")),
            }
        }
        None
    }

    /// Judges what an engine returned. `extra` holds the codes it may give
    /// for a predicate that it evaluates on more rows; `writes` says that
    /// the statement writes, so that lpg reads past the page.
    pub(crate) fn judge(&self, got: &Got, slack: f64, extra: &Codes, writes: bool) -> Ruling {
        let n = self.window().1;
        let sorted = !self.keys.is_empty();
        let placed = self.ordered && !sorted;
        let stream = self.stream();
        let wrong = |class: &str, text: String| {
            let want: Vec<String> = (stream.iter())
                .map(|r| match r {
                    Ok(row) => format!("{row:?}"),
                    Err(b) if b.keys.is_none() => format!("no row: {:?}", b.codes),
                    Err(b) => format!("no value: {:?}", b.codes),
                })
                .collect();
            let got = match got {
                Got::Rows(rows) => format!("{rows:?}"),
                Got::Error(code, before) => format!("{before:?}, then {code:?}"),
            };
            let page = format!("offset {}, limit {:?}", self.offset, self.limit);
            Ruling::Wrong(
                class.to_owned(),
                format!("{text}\n  got:  {got}\n  want: {want:?}, {page}"),
            )
        };
        match got {
            Got::Rows(rows) if self.faults.is_empty() => match self.wrong(rows, slack) {
                None => Ruling::Right,
                Some(why) => wrong("rows", why),
            },
            _ => {
                let before = match got {
                    Got::Rows(rows) => Some(*rows),
                    Got::Error(_, before) => *before,
                };
                let need = if placed {
                    self.need_in_order(&stream, writes)
                } else if sorted {
                    self.need_in_sort(before.map(<[_]>::len), writes)
                } else {
                    self.need_in_any_order(writes)
                };
                match got {
                    Got::Rows(_) if need.certain => {
                        let codes = &need.codes;
                        wrong("no error", format!("no error, but one of {codes:?}"))
                    }
                    Got::Rows(rows) if rows.len() != n => {
                        wrong("rows", format!("{} rows instead of {n}", rows.len()))
                    }
                    Got::Rows(rows) => match self.begins(&stream, rows, slack) {
                        None => Ruling::Right,
                        Some(why) => wrong("rows", why),
                    },
                    Got::Error(code, _) => {
                        let has =
                            |codes: &Codes| code.map_or(!codes.is_empty(), |c| codes.contains(c));
                        let rows = before.unwrap_or_default();
                        let every: Codes = (self.faults.iter())
                            .flat_map(|b| b.codes.iter().copied())
                            .collect();
                        let ruling = if has(&need.codes) {
                            let at = &need.before;
                            if before.is_some() && !at.contains(&rows.len()) {
                                let text =
                                    format!("{} rows before the error, not {at:?}", rows.len());
                                wrong("rows before the error", text)
                            } else if let Some(why) = self.begins(&stream, rows, slack) {
                                wrong("rows before the error", why)
                            } else if need.certain {
                                Ruling::Failed
                            } else {
                                Ruling::Free(if sorted { TIED } else { NO_ORDER })
                            }
                        } else if self.faults.is_empty() {
                            wrong("an error", "an error, but no row fails".to_owned())
                        } else if has(&every) && need.codes.is_empty() {
                            let text = "an error of a row or a value that is not needed";
                            wrong("a needless error", text.to_owned())
                        } else {
                            let text = format!("the error is none of {:?}", need.codes);
                            wrong("another error", text)
                        };
                        match ruling {
                            Ruling::Wrong(..) if has(&self.hidden) || has(extra) => {
                                match self.holds_all(rows, slack) {
                                    None => Ruling::Free(EARLY),
                                    Some(_) => ruling,
                                }
                            }
                            other => other,
                        }
                    }
                }
            }
        }
    }

    /// Whether `limit` needs no row at all. A write reads its whole input,
    /// whatever the page, as Neo4j does (its operator `ExhaustiveLimit`).
    fn idle(&self, writes: bool) -> bool {
        self.limit == Some(0) && !writes
    }

    /// The error of rows whose places are defined: that of the first one
    /// that the page needs.
    fn need_in_order(&self, stream: &[Result<&Vec<Cell>, &Bad>], writes: bool) -> Need {
        let (from, n) = self.window();
        let first = stream.iter().enumerate().find_map(|(p, row)| {
            let bad = row.as_ref().err()?;
            let needed = match bad.keys {
                None => !self.idle(writes) && (writes || p < from + n),
                Some(_) => (from..from + n).contains(&p),
            };
            needed.then_some((p, *bad))
        });
        match first {
            None => Need::default(),
            Some((p, bad)) => {
                let before = p.saturating_sub(from).min(n);
                Need {
                    certain: true,
                    codes: bad.codes.clone(),
                    before: before..=before,
                }
            }
        }
    }

    /// The error of rows in no order.
    fn need_in_any_order(&self, writes: bool) -> Need {
        let (from, n) = self.window();
        let (good, unmade) = (self.rows.len(), self.unmade());
        if self.idle(writes) {
            return Need::default();
        }
        let missing = self.faults.iter().filter(|b| b.keys.is_none()).count();
        let made = good + self.faults.len() - missing;
        let mut codes = unmade;
        if n > 0 {
            codes.extend(self.faults.iter().flat_map(|b| b.codes.iter().copied()));
        }
        Need {
            // No order gives a page of good rows before it reads a row that
            // cannot be made.
            certain: (writes && missing > 0) || from + n > made || n > good,
            codes,
            // An error after the last row of the page is not needed.
            before: 0..=if writes { n } else { n.saturating_sub(1) },
        }
    }

    /// The error of sorted rows: a row that cannot be made fails the sort
    /// before its first row; a value fails where the sort puts its row.
    /// `before` is the number of rows before the error, when it is known.
    fn need_in_sort(&self, before: Option<usize>, writes: bool) -> Need {
        let (from, n) = self.window();
        let unmade = self.unmade();
        if !unmade.is_empty() {
            return if self.idle(writes) {
                Need::default()
            } else {
                Need {
                    certain: true,
                    codes: unmade,
                    before: 0..=0,
                }
            };
        }
        let all = self.sorted();
        let mut need = Need::default();
        let (mut start, mut matched) = (0, false);
        for tied in all.chunk_by(|a, b| by_keys(&self.keys, |i| a.0[i], |i| b.0[i]).is_eq()) {
            let end = start + tied.len();
            let (lo, hi) = (start.max(from), end.min(from + n));
            start = end;
            let bad = tied.iter().filter(|r| r.1.is_some()).count();
            if lo >= hi || bad == 0 {
                continue;
            }
            // The good rows of the tie may come before the error.
            let last = (hi - 1).min(lo + tied.len() - bad) - from;
            let range = lo - from..=last;
            let here = before.is_none_or(|b| range.contains(&b));
            let codes = tied.iter().filter_map(|r| r.1).flatten().copied();
            if need.codes.is_empty() || (here && !matched) {
                (need.codes, need.before) = (codes.collect(), range);
                matched = here;
            } else if before.is_none() {
                need.codes.extend(codes);
            }
            if hi - lo > tied.len() - bad {
                // No row after this one is reached.
                need.certain = true;
                break;
            }
        }
        need
    }

    /// What is wrong with `got` as the first rows of the page.
    fn begins(
        &self,
        stream: &[Result<&Vec<Cell>, &Bad>],
        got: &[Vec<Value>],
        slack: f64,
    ) -> Option<String> {
        let from = self.window().0;
        if self.keys.is_empty() {
            return if self.ordered {
                misplaced(&stream[from..], got, slack)
            } else {
                self.holds_all(got, slack)
            };
        }
        if self.unmade().is_empty() {
            let all = self.sorted();
            for (i, (row, want)) in got.iter().zip(&all[from..]).enumerate() {
                if by_keys(&self.keys, |c| &row[c], |c| want.0[c]).is_ne() {
                    return Some(format!("row {i} is {row:?}, but its keys are {want:?}"));
                }
            }
        }
        self.holds_all(got, slack)
    }

    /// What is wrong with `got`, `None` when it is a right answer.
    pub(crate) fn wrong(&self, got: &[Vec<Value>], slack: f64) -> Option<String> {
        let all = self.rows.len().saturating_sub(self.offset);
        let want = self.limit.map_or(all, |l| l.min(all));
        if got.len() != want {
            return Some(format!("{} rows instead of {want}", got.len()));
        }
        if self.ordered && self.keys.is_empty() {
            let from = self.offset.min(self.rows.len());
            let page: Vec<_> = self.rows[from..from + want]
                .iter()
                .map(Ok::<_, ()>)
                .collect();
            return misplaced(&page, got, slack);
        }
        // The keys at each place are fixed even when the rows are not.
        for (i, row) in got.iter().enumerate() {
            for (c, _) in &self.keys {
                let key = self.rows[self.offset + i][*c].key();
                if total(key, &row[*c]).is_ne() {
                    return Some(format!("row {i} has the key {:?}, not {key:?}", row[*c]));
                }
            }
        }
        if !self.ranks.is_empty() {
            let places = &self.ranks[self.offset.min(self.ranks.len())..];
            let mut left: Vec<Option<&Vec<Cell>>> = self.rows.iter().map(Some).collect();
            for (i, (row, rank)) in got.iter().zip(places).enumerate() {
                let is = |at: &usize| {
                    self.ranks[*at] == *rank && left[*at].is_some_and(|w| accepts(w, row, slack))
                };
                match (0..self.rows.len()).find(is) {
                    Some(at) => left[at] = None,
                    None => return Some(format!("row {i} is {row:?}, not one of its place")),
                }
            }
            return None;
        }
        // Every row is one of the expected ones, each used once.
        self.holds_all(got, slack)
    }
}

/// The error that a page needs.
#[derive(Debug, Clone)]
struct Need {
    /// Whether every order of the rows that the statement allows gives it.
    certain: bool,
    /// Its codes: none when the page needs no row that fails.
    codes: Codes,
    /// The number of rows before it.
    before: RangeInclusive<usize>,
}

impl Default for Need {
    fn default() -> Need {
        Need {
            certain: false,
            codes: Codes::new(),
            before: 0..=0,
        }
    }
}

/// Whether `row` is right where `want` is expected.
fn accepts(want: &[Cell], row: &[Value], slack: f64) -> bool {
    want.len() == row.len() && want.iter().zip(row).all(|(c, v)| c.accepts(v, slack))
}

/// The first of `got` that is not the row at its place in `want`.
fn misplaced<E: std::fmt::Debug>(
    want: &[Result<&Vec<Cell>, E>],
    got: &[Vec<Value>],
    slack: f64,
) -> Option<String> {
    let at = want
        .iter()
        .zip(got)
        .position(|(want, row)| !want.as_ref().is_ok_and(|want| accepts(want, row, slack)))?;
    Some(format!("row {at} is {:?}, not {:?}", got[at], want[at]))
}

/// A statement with a variable that nothing binds: only a shrunk one.
pub(crate) const UNBOUND: Fault = Fault::Skip("an unbound variable");

fn get(env: &Env, v: &str) -> Eval<Value> {
    env.get(v).cloned().ok_or(UNBOUND)
}

/// What [`NewEnd`] stands for in one row.
enum End {
    Bound(Option<u64>),
    New(Node),
}

/// The steps after which the reference gives up on a statement.
pub(super) const FUEL: u32 = 400_000;

/// The state of an evaluation: the graph, and the work left before the
/// reference gives up.
pub(crate) struct Reference {
    pub(crate) graph: Graph,
    /// Whether `SET` takes its rows from the last to the first: a result
    /// that depends on it is not determined.
    pub(crate) reversed: bool,
    /// How many rows `SET` moves from the start to the end.
    pub(crate) rotated: usize,
    /// The seed by which `SET` shuffles its rows.
    pub(crate) shuffled: Option<u64>,
    /// The most rows a `SET` had.
    pub(crate) set_rows: usize,
    pub(super) fuel: u32,
    /// Whether a path search prefix chose among walks that its rule does not
    /// tell apart.
    pub(crate) open: bool,
    /// Whether every pattern goes to [`super::path_eval`].
    pub(crate) brute: bool,
    /// Whether every walk that such a choice may keep is kept.
    pub(crate) unselected: bool,
    /// The length up to which walks without a bound were looked at.
    pub(crate) most: usize,
    /// How many negations are around the expression.
    negations: u32,
    /// Identifiers for inserted elements, above those of the graph.
    next: u64,
    /// The elements this statement deleted.
    dead: BTreeSet<(bool, u64)>,
    /// The aggregates of the group an expression is evaluated for.
    group: Option<Vec<Env>>,
    /// The group variables in scope.
    pub(super) groups: BTreeSet<String>,
    /// The codes of errors that the reference met and did not need, where an
    /// engine may need them: the left operand of an `AND` that is FALSE or an
    /// `OR` that is TRUE by its right one (the standard's order of evaluation
    /// is open, and lpg goes from left to right); a failing row of an
    /// `EXISTS` whose rows have no order; an aggregate of a group that
    /// `HAVING` drops (an engine computes the aggregates of a group first); a
    /// row that the page of an operand of a set operator leaves out.
    /// The rows with a value that fails after the page: see
    /// [`Reference::unmade`].
    late: Vec<(Codes, BTreeSet<String>)>,
    pub(crate) hidden: Codes,
    /// More codes of the error that is being returned.
    met: Codes,
}

type Used = BTreeSet<u64>;
/// A partial match: the variables, the edges the graph pattern used, and
/// the elements of the current path.
type Partial = (Env, Used, Vec<u64>);

impl Reference {
    pub(crate) fn new(graph: Graph) -> Reference {
        Reference {
            graph,
            reversed: false,
            rotated: 0,
            shuffled: None,
            set_rows: 0,
            fuel: FUEL,
            open: false,
            brute: false,
            unselected: false,
            most: usize::MAX,
            negations: 0,
            next: 1 << 40,
            dead: BTreeSet::new(),
            group: None,
            groups: BTreeSet::new(),
            late: Vec::new(),
            hidden: Codes::new(),
            met: Codes::new(),
        }
    }

    /// The outcome of `f`, which computes one row: an error is that row's,
    /// with the codes of every other part of `parts` that fails for `env`,
    /// since the parts of a row have no order. Only a [`Fault::Skip`] ends
    /// the evaluation.
    pub(super) fn row<T>(
        &mut self,
        parts: &[&Expr],
        env: &Env,
        f: impl FnOnce(&mut Self) -> Eval<T>,
    ) -> Eval<Row<T>> {
        let outer = std::mem::take(&mut self.met);
        let r = f(self);
        let mut codes = std::mem::replace(&mut self.met, outer);
        match r {
            Ok(v) => Ok(Ok(v)),
            Err(Fault::Code(c)) => {
                codes.insert(c);
                codes.extend(self.others(parts, env)?);
                Ok(Err(codes))
            }
            Err(skip) => Err(skip),
        }
    }

    /// The codes of every subexpression of `parts` that fails for `env`.
    /// Refuses, as elsewhere, one that the reference cannot judge: whether an
    /// engine fails on it is not known.
    fn others(&mut self, parts: &[&Expr], env: &Env) -> Eval<Codes> {
        let (hidden, met) = (self.hidden.clone(), std::mem::take(&mut self.met));
        let mut codes = Codes::new();
        let mut left: Vec<&Expr> = parts.to_vec();
        while let Some(e) = left.pop() {
            match e {
                // Its last operand reads variables that `env` lacks.
                Expr::Let(defs, _) => left.extend(defs.iter().map(|(_, e)| e)),
                e => left.extend(e.children()),
            }
            if e.aggregates() && self.group.is_none() {
                continue;
            }
            // The result of an aggregate may be open.
            let done = match e {
                Expr::Agg(..) | Expr::Fold(..) => self.cell(e, env).map(drop),
                e => self.expr(e, env).map(drop),
            };
            match done {
                Ok(()) => {}
                Err(Fault::Code(c)) => {
                    codes.insert(c);
                }
                Err(skip) => return Err(skip),
            }
        }
        codes.append(&mut self.met);
        (self.hidden, self.met) = (hidden, met);
        Ok(codes)
    }

    /// The values that each of the `SET` items assigns.
    fn item_values(&mut self, items: &[SetItem], env: &Env) -> Eval<Vec<Vec<(String, Value)>>> {
        let mut value = |(k, e): (&String, &Expr)| Ok((k.clone(), self.expr(e, env)?));
        items
            .iter()
            .map(|i| match i {
                SetItem::Prop(_, k, e) => Ok(vec![value((k, e))?]),
                SetItem::All(_, fs) => fs.iter().map(|(k, e)| value((k, e))).collect(),
                SetItem::Label(..) => Ok(Vec::new()),
            })
            .collect()
    }

    pub(super) fn burn(&mut self) -> Eval<()> {
        self.burn_by(1)
    }

    pub(super) fn burn_by(&mut self, n: usize) -> Eval<()> {
        let left = usize::try_from(self.fuel)
            .ok()
            .and_then(|f| f.checked_sub(n));
        self.fuel = left.ok_or(Fault::Skip("too large"))? as u32;
        Ok(())
    }

    /// Runs `q` and returns its answer; writes change `self.graph`. An error
    /// is only a [`Fault::Skip`]: a statement that fails has an answer whose
    /// rows fail.
    pub(crate) fn run(&mut self, q: &Query) -> Eval<Answer> {
        let mut answer = match self.query(q, Env::new()) {
            Err(Fault::Code(c)) => {
                let mut codes = std::mem::take(&mut self.met);
                codes.insert(c);
                Answer::failed(codes)
            }
            answer => answer?,
        };
        answer.hidden = self.hidden.clone();
        Ok(answer)
    }

    fn query(&mut self, q: &Query, outer: Env) -> Eval<Answer> {
        let groups = self.groups.clone();
        let rows = vec![Ok(outer.clone())];
        let answer = self.clauses(q, outer, (rows, true), &groups);
        self.groups = groups;
        answer
    }

    /// Runs the clauses of `q` on the rows `table`, whose flag says whether
    /// the place of each is defined ([`Answer::ordered`]); `groups`: the
    /// group variables around it.
    fn clauses(
        &mut self,
        q: &Query,
        outer: Env,
        table: (Vec<Row<Env>>, bool),
        groups: &BTreeSet<String>,
    ) -> Eval<Answer> {
        let (mut rows, mut ordered) = table;
        let mut answer = Answer::default();
        // The incoming table of the operands of set operators, and the
        // result to the left of one.
        let mut outer = outer;
        let mut start = (rows.clone(), ordered);
        let mut left: Option<(Answer, SetOp)> = None;
        for (i, c) in q.clauses.iter().enumerate() {
            let mut out: Vec<Row<Env>> = Vec::new();
            match c {
                Clause::Match {
                    optional,
                    rules,
                    paths,
                    cond,
                } => {
                    self.groups.extend(super::path_eval::group_variables(paths));
                    for row in rows {
                        let mut env = match row {
                            Ok(env) => env,
                            failing => {
                                out.push(failing);
                                continue;
                            }
                        };
                        let found = self.matches(rules, paths, cond.as_ref(), &env)?;
                        let from = out.len();
                        if found.is_empty() && *optional {
                            unmatched(paths, &mut env);
                            out.push(Ok(env.clone()));
                        } else {
                            out.extend(found);
                        }
                        if let Some(only) = &rules.only {
                            for v in pattern_variables(paths) {
                                if !only.contains(&v) && !env.contains_key(&v) {
                                    (out[from..].iter_mut().flatten()).for_each(|new| {
                                        new.remove(&v);
                                    });
                                }
                            }
                        }
                    }
                    ordered = false;
                }
                Clause::Let(defs) => {
                    let parts: Vec<&Expr> = defs.iter().map(|(_, e)| e).collect();
                    let paged = matches!(q.clauses.get(i + 1), Some(Clause::Order(_)));
                    for row in rows {
                        let Ok(env) = row else {
                            out.push(row);
                            continue;
                        };
                        let made = self.row(&parts, &env, |me| {
                            let mut new = env.clone();
                            for (v, e) in defs {
                                new.insert(v.clone(), me.expr(e, &env)?);
                            }
                            Ok(new)
                        })?;
                        out.push(match made {
                            Err(codes) if paged => Ok(self.unmade(defs, env, codes)?),
                            made => made,
                        });
                    }
                }
                Clause::Filter(e) => {
                    for row in rows {
                        match row {
                            Ok(env) => match self.row(&[e], &env, |me| me.holds(e, &env))? {
                                Ok(true) => out.push(Ok(env)),
                                Ok(false) => {}
                                Err(codes) => out.push(Err(codes)),
                            },
                            failing => out.push(failing),
                        }
                    }
                }
                Clause::Use(_) => out = rows,
                Clause::For(v, e, count) => {
                    // The rows of a table have no order.
                    ordered &= !matches!(e, Expr::Object(..));
                    for row in rows {
                        let env = match row {
                            Ok(env) => env,
                            failing => {
                                out.push(failing);
                                continue;
                            }
                        };
                        let source = self.row(&[e], &env, |me| match me.expr(e, &env)? {
                            Value::Null => Ok(vec![]),
                            Value::List(l) => Ok(l.to_vec()),
                            _ => Err(TYPE),
                        })?;
                        match source {
                            Ok(l) => {
                                for (at, x) in l.into_iter().enumerate() {
                                    self.burn()?;
                                    let mut env = env.clone();
                                    env.insert(v.clone(), x);
                                    if let Some((zero, n)) = count {
                                        let at = at as i64 + i64::from(!zero);
                                        env.insert(n.clone(), Value::Int(at));
                                    }
                                    out.push(Ok(env));
                                }
                            }
                            Err(codes) => out.push(Err(codes)),
                        }
                    }
                }
                Clause::Order(p) => (out, ordered) = self.sorted(rows, p, ordered)?,
                Clause::Define(defs) => {
                    for (v, e) in defs {
                        let x = self.expr(e, &outer)?;
                        outer.insert(v.clone(), x);
                    }
                    out = vec![Ok(outer.clone())];
                    start = (out.clone(), true);
                }
                Clause::Call {
                    optional,
                    scope,
                    body,
                } => {
                    let mut kept = ordered;
                    for row in rows {
                        let env = match row {
                            Ok(env) => env,
                            failing => {
                                out.push(failing);
                                continue;
                            }
                        };
                        let (found, own) = self.called(*optional, scope.as_deref(), body, &env)?;
                        kept &= own;
                        out.extend(found);
                    }
                    ordered = kept;
                }
                Clause::Block(body) => {
                    let mut body = (**body).clone();
                    let vars = query_variables(&body);
                    let new: Vec<String> = (vars.into_iter())
                        .filter(|v| !rows.iter().flatten().any(|env| env.contains_key(v)))
                        .collect();
                    self.groups
                        .extend(body.clauses.iter().flat_map(|c| match c {
                            Clause::Match { paths, .. } => super::path_eval::group_variables(paths),
                            _ => Vec::new(),
                        }));
                    body.clauses.push(Clause::Return(Return {
                        distinct: false,
                        items: (new.iter())
                            .map(|v| (Expr::Var(v.clone()), v.clone()))
                            .collect(),
                        group: None,
                        having: None,
                        select: false,
                        page: Page::default(),
                    }));
                    for row in rows {
                        match row {
                            Ok(env) => out.extend(self.called(true, None, &body, &env)?.0),
                            failing => out.push(failing),
                        }
                    }
                    ordered = false;
                }
                Clause::Op(_) => out = rows,
                Clause::Return(_) | Clause::Braces(_) => {
                    answer = match c {
                        Clause::Braces(q) => {
                            self.clauses(q, outer.clone(), (rows, ordered), groups)?
                        }
                        Clause::Return(r) => self.result(r, rows, ordered)?,
                        _ => unreachable!("a result"),
                    };
                    if let Some((before, op)) = left.take() {
                        answer = self.combined(before, op, answer)?;
                    }
                    self.groups.clone_from(groups);
                    if let Some(Clause::Op(op)) = q.clauses.get(i + 1) {
                        // A page may leave a failing row of that table out;
                        // an engine that keeps it for the operands meets it.
                        self.hidden.extend(all_codes(&start.0));
                        left = Some((std::mem::take(&mut answer), *op));
                        (out, ordered) = start.clone();
                    } else if i + 1 < q.clauses.len() {
                        let settled = settled(&answer)?;
                        ordered = settled.1;
                        out.extend(settled.0.into_iter().map(|row| {
                            row.map(|row| {
                                let mut env = outer.clone();
                                env.extend(answer.columns.iter().cloned().zip(row));
                                env
                            })
                        }));
                    }
                }
                Clause::Next(None) => {
                    out = rows;
                    // A statement without a result, which only the shrinker
                    // makes, hands on one row without a column (TS-20,
                    // "Statement blocks with `NEXT`").
                    let before = i.checked_sub(1).map(|i| &q.clauses[i]);
                    if !matches!(before, Some(Clause::Return(_) | Clause::Braces(_))) {
                        if out.iter().any(Result::is_err) {
                            return Err(Fault::Skip("a failing statement without a result"));
                        }
                        out = vec![Ok(outer.clone())];
                    }
                    start = (out.clone(), ordered);
                }
                Clause::Next(Some(names)) => {
                    for row in rows {
                        out.push(match row {
                            Ok(env) => {
                                let mut new = outer.clone();
                                for (n, a) in names {
                                    new.insert(a.clone(), get(&env, n)?);
                                }
                                Ok(new)
                            }
                            failing => failing,
                        });
                    }
                    start = (out.clone(), ordered);
                }
                Clause::Insert(..) | Clause::Set(_) | Clause::Remove(_) | Clause::Delete(..) => {
                    out = self.written(c, rows)?;
                }
            }
            rows = out;
            ordered |= rows.len() < 2;
            if rows.len() > 20_000 {
                return Err(Fault::Skip("too large"));
            }
        }
        // A statement without a result reads all of its rows.
        if !matches!(
            q.clauses.last(),
            Some(Clause::Return(_) | Clause::Braces(_))
        ) && rows.iter().any(Result::is_err)
        {
            return Ok(Answer::failed(all_codes(&rows)));
        }
        Ok(answer)
    }

    /// The rows that the call of `body` for `env` gives, and whether their
    /// places are defined.
    fn called(
        &mut self,
        optional: bool,
        scope: Option<&[String]>,
        body: &Query,
        env: &Env,
    ) -> Eval<(Vec<Row<Env>>, bool)> {
        let mut own = env.clone();
        if let Some(scope) = scope {
            own.retain(|v, _| scope.contains(v));
        }
        let group = self.group.take();
        let answer = self.query(body, own);
        self.group = group;
        let answer = match answer {
            Err(Fault::Code(c)) => {
                let mut codes = std::mem::take(&mut self.met);
                codes.insert(c);
                Answer::failed(codes)
            }
            answer => answer?,
        };
        let (mut rows, ordered) = settled(&answer)?;
        if rows.is_empty() && optional {
            rows.push(Ok(vec![Value::Null; answer.columns.len()]));
        }
        let joined = |row: Vec<Value>| {
            let mut env = env.clone();
            env.extend(answer.columns.iter().cloned().zip(row));
            env
        };
        let rows = rows.into_iter().map(|r| r.map(joined)).collect();
        Ok((rows, ordered))
    }

    /// `left op right`.
    fn combined(&mut self, left: Answer, op: SetOp, right: Answer) -> Eval<Answer> {
        let columns = left.columns.clone();
        if columns != right.columns {
            return Err(Fault::Skip("set operands of different columns"));
        }
        let answer = |rows: Vec<Row<Vec<Cell>>>| {
            let (mut good, mut faults) = (Vec::new(), Vec::new());
            for row in rows {
                match row {
                    Ok(row) => good.push(row),
                    Err(codes) => faults.push(Bad {
                        before: 0,
                        codes,
                        keys: None,
                    }),
                }
            }
            Answer {
                columns: columns.clone(),
                rows: good,
                faults,
                ordered: false,
                ..Answer::default()
            }
        };
        let plain = |a: &Answer| {
            a.keys.is_empty() && a.ranks.is_empty() && a.offset == 0 && a.limit.is_none()
        };
        let cells = |a: &Answer| -> Eval<Vec<Row<Vec<Cell>>>> {
            if plain(a) {
                let bad = a.faults.iter().map(|b| Err(b.codes.clone()));
                return Ok(a.rows.iter().cloned().map(Ok).chain(bad).collect());
            }
            let exact = |row: Vec<Value>| row.into_iter().map(Cell::Exact).collect();
            Ok(settled(a)?.0.into_iter().map(|r| r.map(exact)).collect())
        };
        let (l, r) = (cells(&left)?, cells(&right)?);
        let (failing, other) = (all_codes(&l), all_codes(&r));
        // A page of an operand may leave a failing row out, which an engine
        // meets when it keeps the table that both operands read.
        for bad in left.faults.iter().chain(&right.faults) {
            let codes = bad.codes.iter();
            (self.hidden).extend(codes.filter(|c| !failing.contains(*c) && !other.contains(*c)));
        }
        match op {
            SetOp::Union(true) => Ok(answer(l.into_iter().chain(r).collect())),
            // The rows before the one that fails may be given.
            SetOp::Union(false) => Ok(answer(distinct(l.into_iter().chain(r).collect())?)),
            SetOp::Otherwise if l.is_empty() => Ok(answer(r)),
            SetOp::Otherwise => {
                self.hidden.extend(other);
                Ok(answer(l))
            }
            _ if !failing.is_empty() || !other.is_empty() => {
                let read = match op {
                    // An engine need not read the other side of an empty one.
                    SetOp::Except(_) => !l.is_empty() || !failing.is_empty(),
                    SetOp::Intersect(_) => !l.is_empty() && !r.is_empty(),
                    _ => true,
                };
                if !read {
                    return Err(Fault::Skip("a failing operand that may not be read"));
                }
                if !other.is_empty() {
                    return Ok(answer(vec![Err(&failing | &other)]));
                }
                // The right operand is read whole first; a row of the left
                // one may be given before the row that fails.
                let good = l.into_iter().filter(Result::is_ok).collect();
                let mut rows = kept(op, good, r)?;
                rows.push(Err(failing));
                Ok(answer(rows))
            }
            SetOp::Except(_) | SetOp::Intersect(_) => Ok(answer(kept(op, l, r)?)),
        }
    }

    /// The rows after the write `c`, which reads all of them before it writes
    /// (TS-20): the statement fails when one of them fails, whatever its page.
    fn written(&mut self, c: &Clause, rows: Vec<Row<Env>>) -> Eval<Vec<Row<Env>>> {
        let mut codes = all_codes(&rows);
        let envs: Vec<Env> = rows.into_iter().flatten().collect();
        if codes.is_empty() {
            match self.row(&[], &Env::new(), |me| me.write(c, &envs))? {
                Ok(()) => return Ok(envs.into_iter().map(Ok).collect()),
                Err(own) => codes = own,
            }
        }
        // It fails: which of its errors comes first is open.
        let mut c = c.clone();
        let parts: Vec<Expr> = c.exprs_mut().into_iter().map(|e| e.clone()).collect();
        for env in &envs {
            codes.extend(self.others(&parts.iter().collect::<Vec<_>>(), env)?);
        }
        match c {
            // An edge with a NULL end.
            Clause::Insert(a, Some((_, _, b))) => {
                let null = |e: &NewEnd, env: &Env| matches!(e, NewEnd::Bound(v) if env.get(v).is_some_and(Value::is_null));
                if envs.iter().any(|env| null(&a, env) || null(&b, env)) {
                    codes.insert("22004");
                }
            }
            Clause::Set(_) => codes.extend(["22G0M"]),
            Clause::Delete(detach, _) => {
                codes.extend(["22G11"]);
                if !detach {
                    codes.insert("G1001");
                }
            }
            _ => {}
        }
        Err(self.fault(codes))
    }

    /// Whether every conjunct of `e` is TRUE. The conjuncts have no order
    /// (TS-20, predicate pushdown): one that is not TRUE drops the row even
    /// when another one fails.
    pub(super) fn holds(&mut self, e: &Expr, env: &Env) -> Eval<bool> {
        if let Expr::And(a, b) = e {
            let a = self.holds(a, env);
            if a == Ok(false) {
                return a;
            }
            return match (a, self.holds(b, env)) {
                (_, Ok(false)) => Ok(false),
                (Err(Fault::Code(f)), Err(Fault::Code(g))) => {
                    self.met.insert(g);
                    Err(Fault::Code(f))
                }
                (Err(f), _) | (_, Err(f)) => Err(f),
                _ => Ok(true),
            };
        }
        match self.expr(e, env)? {
            Value::Bool(b) => Ok(b),
            Value::Null => Ok(false),
            _ => Err(TYPE),
        }
    }

    // Patterns.

    /// The matches of a graph pattern. A match for which a predicate fails,
    /// and that every other part of the pattern accepts, is a failing row.
    fn matches(
        &mut self,
        rules: &Rules,
        paths: &[Path],
        cond: Option<&Expr>,
        env: &Env,
    ) -> Eval<Vec<Row<Env>>> {
        // Several quantified parts may match one path in several ways, which
        // are one match except in Neo4j.
        let ways = |p: &Path| {
            let parts = (p.steps.iter())
                .filter(|s| matches!(s, Step::Edge(_, _, Some(_), _) | Step::Group(..)));
            parts.count() > 1 && !neo4j()
        };
        // A condition of a quantified part may read another path pattern, which
        // `graph_pattern` orders.
        let reads = |p: &Path| {
            let part = |s: &Step| matches!(s, Step::Edge(_, _, Some(_), _) | Step::Group(..));
            paths.len() > 1 && p.steps.iter().any(part) && !p.clone().exprs_mut().is_empty()
        };
        if self.brute
            || *rules != Rules::default()
            || paths
                .iter()
                .any(|p| p.rich.is_some() || ways(p) || reads(p))
        {
            return self.graph_pattern(rules, paths, cond, env);
        }
        let mut found: Vec<(Env, Used)> = vec![(env.clone(), Used::new())];
        for p in paths {
            let mut out = Vec::new();
            for (env, used) in found {
                let walks = match p.select {
                    // The selection sees its own path pattern alone; an
                    // edge of another one is refused after it.
                    Some(s) => {
                        // A walk whose predicate fails fails the selection.
                        let (good, failing): (Vec<Partial>, Vec<Partial>) =
                            (self.path(p, env, Used::new())?.into_iter())
                                .partition(|(env, ..)| tainted(env).is_empty());
                        let mut walks = select(good, s);
                        walks.extend(failing);
                        walks.retain(|(_, own, _)| own.is_disjoint(&used));
                        for (_, own, _) in &mut walks {
                            own.extend(&used);
                        }
                        walks
                    }
                    None => self.path(p, env, used)?,
                };
                for (mut env, used, walk) in walks {
                    if let Some(v) = &p.var {
                        env.insert(v.clone(), Value::Path(walk.into()));
                    }
                    out.push((env, used));
                }
            }
            found = out;
        }
        let mut out = Vec::new();
        for (env, _) in found {
            let mut codes = tainted(&env);
            if let Some(c) = cond {
                match self.row(&[c], &env, |me| me.holds(c, &env))? {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(more) => codes.extend(more),
                }
            }
            out.push(if codes.is_empty() {
                Ok(env)
            } else {
                Err(codes)
            });
        }
        Ok(out)
    }

    fn path(&mut self, p: &Path, env: Env, used: Used) -> Eval<Vec<Partial>> {
        let mut found = Vec::new();
        for id in self.graph.nodes.keys().copied().collect::<Vec<_>>() {
            if let Some(env) = self.node(&p.start, id, &env)? {
                found.push((env, used.clone(), vec![id]));
            }
        }
        for s in &p.steps {
            let mut out = Vec::new();
            for partial in found {
                match s {
                    Step::Edge(e, d, None, n) => {
                        for (env, used, walk) in self.hop(e, *d, partial)? {
                            if let Some(env) = self.node(n, walk[walk.len() - 1], &env)? {
                                out.push((env, used, walk));
                            }
                        }
                    }
                    Step::Edge(e, d, Some(q), n) => {
                        let any = Element::default();
                        let hops = [(e.clone(), *d, any.clone())];
                        self.repeat(&any, &hops, *q, n, partial, &mut out)?;
                    }
                    Step::Group(first, hops, q, n) => {
                        self.repeat(first, hops, *q, n, partial, &mut out)?;
                    }
                }
            }
            found = out;
        }
        Ok(found)
    }

    /// `env` with the node `id` bound to the element `e`, when it matches.
    fn node(&mut self, e: &Element, id: u64, env: &Env) -> Eval<Option<Env>> {
        self.burn()?;
        let labels = self.graph.nodes[&id].labels.clone();
        if !e.label.as_ref().is_none_or(|l| has(l, &labels)) {
            return Ok(None);
        }
        self.element(e, Value::Node(id), env)
    }

    fn element(&mut self, e: &Element, v: Value, env: &Env) -> Eval<Option<Env>> {
        let mut env = env.clone();
        if let Some(name) = &e.var {
            match env.get(name) {
                Some(bound) if !same(bound, &v) => return Ok(None),
                _ => env.insert(name.clone(), v.clone()),
            };
        }
        // The predicates have no order: one that is not TRUE drops the match
        // even when another one fails.
        let mut codes = Codes::new();
        for (k, x) in &e.props {
            let is = self.property(&v, k)?;
            match self.row(&[x], &env, |me| me.expr(x, &env))? {
                Ok(want) if equal(&is, &want) != Some(true) => return Ok(None),
                Ok(_) => {}
                Err(more) => codes.extend(more),
            }
        }
        if let Some(c) = &e.cond {
            match self.row(&[c], &env, |me| me.holds(c, &env))? {
                Ok(false) => return Ok(None),
                Ok(true) => {}
                Err(more) => codes.extend(more),
            }
        }
        if !codes.is_empty() {
            taint(&mut env, &codes);
        }
        Ok(Some(env))
    }

    /// The matches of one edge pattern from the end of a walk.
    fn hop(&mut self, e: &Element, d: Dir, (env, used, walk): Partial) -> Eval<Vec<Partial>> {
        let at = walk[walk.len() - 1];
        let mut out = Vec::new();
        for (id, edge) in self.graph.edges.clone() {
            self.burn()?;
            if used.contains(&id) || edge_label(e, &edge.label) {
                continue;
            }
            // A self-loop is one match in every direction.
            let to = match d {
                Dir::Any if !edge.directed && edge.from == at => edge.to,
                Dir::Any if !edge.directed && edge.to == at => edge.from,
                _ if !edge.directed => continue,
                Dir::Right if edge.from == at => edge.to,
                Dir::Left if edge.to == at => edge.from,
                Dir::Either | Dir::Any if edge.from == at => edge.to,
                Dir::Either | Dir::Any if edge.to == at => edge.from,
                _ => continue,
            };
            if let Some(env) = self.element(e, Value::Edge(id), &env)? {
                let mut used = used.clone();
                used.insert(id);
                let mut walk = walk.clone();
                walk.extend([id, to]);
                out.push((env, used, walk));
            }
        }
        Ok(out)
    }

    /// Every walk of `q` iterations of `(first) hops` from the end of
    /// `partial`, then the node `n`. The variables of the body become lists
    /// with one element per iteration.
    fn repeat(
        &mut self,
        first: &Element,
        hops: &[(Element, Dir, Element)],
        q: Quant,
        n: &Element,
        (outer, used, walk): Partial,
        out: &mut Vec<Partial>,
    ) -> Eval<()> {
        let mut vars: Vec<String> = Vec::new();
        for e in std::iter::once(first).chain(hops.iter().flat_map(|(e, _, m)| [e, m])) {
            if let Some(v) = &e.var
                && !vars.contains(v)
            {
                vars.push(v.clone());
            }
        }
        // (rows of group values, edges used, walk, what failed so far)
        let mut level = vec![(Vec::<Vec<Value>>::new(), used, walk, tainted(&outer))];
        let mut depth = 0;
        loop {
            if depth >= q.min {
                for (lists, used, walk, codes) in &level {
                    let mut env = outer.clone();
                    if !codes.is_empty() {
                        taint(&mut env, codes);
                    }
                    for (i, v) in vars.iter().enumerate() {
                        env.insert(
                            v.clone(),
                            list(lists.iter().map(|row| row[i].clone()).collect()),
                        );
                    }
                    if let Some(env) = self.node(n, walk[walk.len() - 1], &env)? {
                        out.push((env, used.clone(), walk.clone()));
                    }
                }
            }
            if q.max.is_some_and(|m| depth >= m) || level.is_empty() {
                return Ok(());
            }
            let mut next = Vec::new();
            for (lists, used, walk, codes) in level {
                let Some(env) = self.node(first, walk[walk.len() - 1], &outer)? else {
                    continue;
                };
                let mut found = vec![(env, used, walk)];
                for (e, d, m) in hops {
                    let mut stepped = Vec::new();
                    for p in found {
                        for (env, used, walk) in self.hop(e, *d, p)? {
                            if let Some(env) = self.node(m, walk[walk.len() - 1], &env)? {
                                stepped.push((env, used, walk));
                            }
                        }
                    }
                    found = stepped;
                }
                for (env, used, walk) in found {
                    let mut lists = lists.clone();
                    lists.push(vars.iter().map(|v| env[v].clone()).collect());
                    let codes = &codes | &tainted(&env);
                    next.push((lists, used, walk, codes));
                }
            }
            level = next;
            depth += 1;
        }
    }

    pub(super) fn property(&self, v: &Value, k: &str) -> Eval<Value> {
        let (node, id) = match v {
            Value::Node(id) => (true, *id),
            Value::Edge(id) => (false, *id),
            // A field that a record lacks is NULL.
            Value::Record(r) => {
                let field = r.iter().find(|(n, _)| **n == *k);
                return Ok(field.map_or(Value::Null, |(_, v)| v.clone()));
            }
            other => return component(other, k),
        };
        if self.dead.contains(&(node, id)) {
            return Err(Fault::Code("22G11"));
        }
        let props = if node {
            &self.graph.nodes[&id].props
        } else {
            &self.graph.edges[&id].props
        };
        Ok(props.get(k).cloned().unwrap_or(Value::Null))
    }

    /// The labels, or the label of an edge, and the properties of an element.
    #[allow(clippy::type_complexity)]
    fn stored(&self, v: &Value) -> Eval<(BTreeSet<String>, &BTreeMap<String, Value>)> {
        let gone = Fault::Skip("a predicate of a deleted element");
        match v {
            Value::Node(id) => {
                let n = self.graph.nodes.get(id).ok_or(gone)?;
                Ok((n.labels.clone(), &n.props))
            }
            Value::Edge(id) => {
                let e = self.graph.edges.get(id).ok_or(gone)?;
                Ok((BTreeSet::from([e.label.clone()]), &e.props))
            }
            _ => Err(TYPE),
        }
    }

    /// A call of a function, which a NULL argument makes NULL. An undirected
    /// edge has no source and no destination (rmp #578).
    fn of_elements(&self, f: Fun, xs: &[Value]) -> Eval<Value> {
        if xs.iter().any(|x| matches!(x, Value::Null)) {
            return Ok(Value::Null);
        }
        let edge = |v: &Value| match v {
            Value::Edge(id) => {
                (self.graph.edges.get(id)).ok_or(Fault::Skip("a predicate of a deleted element"))
            }
            _ => Err(TYPE),
        };
        Ok(Value::Bool(match f {
            Fun::Directed(not) => edge(&xs[0])?.directed != not,
            Fun::SourceOf(not) | Fun::DestinationOf(not) => {
                let (Value::Node(n), e) = (&xs[0], edge(&xs[1])?) else {
                    return Err(TYPE);
                };
                let end = match f {
                    Fun::SourceOf(_) => e.from,
                    _ => e.to,
                };
                (e.directed && end == *n) != not
            }
            Fun::AllDifferent => (0..xs.len()).all(|i| !xs[..i].iter().any(|x| same(x, &xs[i]))),
            Fun::Same | Fun::SameId => xs.iter().all(|x| same(x, &xs[0])),
            _ => return call(f, xs),
        }))
    }

    // Expressions.

    #[allow(clippy::too_many_lines)]
    pub(crate) fn expr(&mut self, e: &Expr, env: &Env) -> Eval<Value> {
        self.burn()?;
        Ok(match e {
            Expr::Lit(v, _) => v.clone(),
            Expr::Var(v) => get(env, v)?,
            Expr::Each(v, x) => {
                let read = super::path_eval::reads(x, |y| y == v);
                if !read || !self.groups.contains(v) {
                    return Err(Fault::Skip("a list that is not of a group"));
                }
                let l = get(env, v)?;
                self.each(v, &l, x, env)?
            }
            Expr::Prop(x, _)
                if matches!(&**x, Expr::Var(v) if self.groups.contains(v)
                    && matches!(env.get(v), Some(Value::List(_)))) =>
            {
                return Err(Fault::Skip("a property of a group"));
            }
            Expr::Prop(x, k) => {
                let x = self.expr(x, env)?;
                self.property(&x, k)?
            }
            Expr::Not(x) => {
                self.negations += 1;
                let b = self.boolean(x, env);
                self.negations -= 1;
                truth(b?.map(|b| !b))
            }
            Expr::And(a, b) => {
                let (a, b) = match self.operands(a, b, false, env)? {
                    Some(both) => both,
                    None => return Ok(Value::Bool(false)),
                };
                truth(match (a, b) {
                    (Some(_), Some(_)) => Some(true),
                    _ => None,
                })
            }
            Expr::Or(a, b) => {
                let (a, b) = match self.operands(a, b, true, env)? {
                    Some(both) => both,
                    None => return Ok(Value::Bool(true)),
                };
                truth(match (a, b) {
                    (Some(_), Some(_)) => Some(false),
                    _ => None,
                })
            }
            Expr::IsTruth(x, not, t) => {
                // Cypher writes `IS FALSE` with a `NOT`.
                let negations = u32::from(matches!(t, Truth::False));
                self.negations += negations;
                let b = self.boolean(x, env);
                self.negations -= negations;
                let is = b?
                    == match t {
                        Truth::True => Some(true),
                        Truth::False => Some(false),
                        Truth::Unknown => None,
                    };
                Value::Bool(is != *not)
            }
            Expr::IsNull(x, not) => Value::Bool(matches!(self.expr(x, env)?, Value::Null) != *not),
            Expr::IsNormalized(x, not, f) => match self.expr(x, env)? {
                Value::Null => Value::Null,
                Value::String(s) => Value::Bool((normal(&s, *f) == *s) != *not),
                _ => return Err(TYPE),
            },
            Expr::Cmp(op, a, b) => {
                let (a, b) = (self.expr(a, env)?, self.expr(b, env)?);
                if self.negations > 0 && !matches!(op, Cmp::Eq | Cmp::Ne) {
                    negated_order(&a, &b);
                }
                truth(compare(*op, &a, &b))
            }
            Expr::Arith(op, a, b) => {
                let (a, b) = (self.expr(a, env)?, self.expr(b, env)?);
                arithmetic(*op, &a, &b)?
            }
            Expr::Neg(x) => negate(&self.expr(x, env)?)?,
            Expr::Concat(a, b) => {
                if let Some((v, x)) = per_element(e) {
                    let mut whole = false;
                    x.walk(&mut |e| {
                        whole |= matches!(e, Expr::Fold(_, _, vars, _) if vars.contains(&v));
                    });
                    if whole {
                        return Err(Fault::Skip("an aggregate over the elements of its group"));
                    }
                    return self.expr(&Expr::Each(v, Box::new(x)), env);
                }
                let (a, b) = (self.expr(a, env)?, self.expr(b, env)?);
                concat(&a, &b)?
            }
            Expr::Call(Fun::Size | Fun::Cardinality, xs) if self.group.is_some() => {
                match self.cell(&xs[0], env)? {
                    Cell::Bag(l) => Value::Int(l.len() as i64),
                    Cell::Exact(v) => call(Fun::Size, &[v])?,
                    _ => return Err(TYPE),
                }
            }
            Expr::Call(f, xs) => {
                let mut args = Vec::new();
                for x in xs {
                    args.push(self.expr(x, env)?);
                }
                self.of_elements(*f, &args)?
            }
            Expr::List(xs) => {
                let mut out = Vec::new();
                for x in xs {
                    out.push(self.expr(x, env)?);
                }
                list(out)
            }
            Expr::Case(ws, other) => {
                for (c, r) in ws {
                    if self.boolean(c, env)? == Some(true) {
                        return self.expr(r, env);
                    }
                }
                match other {
                    Some(x) => self.expr(x, env)?,
                    None => Value::Null,
                }
            }
            Expr::Switch(x, ws, other) => {
                let x = self.expr(x, env)?;
                for (tests, r) in ws {
                    for t in tests {
                        let holds = match t {
                            When::IsNull(not) => matches!(x, Value::Null) != *not,
                            When::Cmp(op, y) => compare(*op, &x, &self.expr(y, env)?) == Some(true),
                        };
                        if holds {
                            return self.expr(r, env);
                        }
                    }
                }
                match other {
                    Some(x) => self.expr(x, env)?,
                    None => Value::Null,
                }
            }
            Expr::Coalesce(xs) => {
                for x in xs {
                    let v = self.expr(x, env)?;
                    if !matches!(v, Value::Null) {
                        return Ok(v);
                    }
                }
                Value::Null
            }
            Expr::NullIf(a, b) => {
                let (a, b) = (self.expr(a, env)?, self.expr(b, env)?);
                if equal(&a, &b) == Some(true) {
                    Value::Null
                } else {
                    a
                }
            }
            Expr::Exists(q) => {
                let group = self.group.take();
                let mut env = env.clone();
                env.remove(TAINT);
                let answer = self.query(&closed(q), env);
                self.group = group;
                self.exists(&answer?)?
            }
            Expr::Scalar(q) => {
                let group = self.group.take();
                let mut env = env.clone();
                env.remove(TAINT);
                let answer = self.query(q, env);
                self.group = group;
                let mut rows = settled(&answer?)?.0;
                let mut codes = all_codes(&rows);
                if rows.len() > 1 {
                    codes.insert("22000");
                }
                if !codes.is_empty() {
                    return Err(self.fault(codes));
                }
                rows.pop()
                    .and_then(Result::ok)
                    .map_or(Value::Null, |mut r| r.remove(0))
            }
            Expr::Rows(q) => {
                let group = self.group.take();
                let mut env = env.clone();
                env.remove(TAINT);
                let answer = self.query(q, env);
                self.group = group;
                let rows = settled(&answer?)?.0;
                let codes = all_codes(&rows);
                if !codes.is_empty() {
                    return Err(self.fault(codes));
                }
                Value::Int(rows.len() as i64)
            }
            Expr::Table(q) => {
                let group = self.group.take();
                let mut env = env.clone();
                env.remove(TAINT);
                let answer = self.query(q, env);
                self.group = group;
                let answer = answer?;
                let rows = settled(&answer)?.0;
                let codes = all_codes(&rows);
                if !codes.is_empty() {
                    return Err(self.fault(codes));
                }
                let names = || answer.columns.iter().map(|c| c.as_str().into());
                let record = |row: Vec<Value>| Value::Record(names().zip(row).collect());
                list(rows.into_iter().flatten().map(record).collect())
            }
            // No expression reads the variable of a graph.
            Expr::Object(true, _) | Expr::Object(false, None) => Value::Null,
            Expr::Object(false, Some(v)) => get(env, v)?,
            Expr::IsLabeled(x, not, l) => {
                let labels = match self.expr(x, env)? {
                    Value::Null => return Ok(Value::Null),
                    v => self.stored(&v)?.0,
                };
                Value::Bool(has(l, &labels) != *not)
            }
            Expr::HasProperty(x, k) => match self.expr(x, env)? {
                Value::Null => Value::Null,
                v => Value::Bool(self.stored(&v)?.1.contains_key(k)),
            },
            Expr::PathOf(vars) => {
                let mut walk = Vec::new();
                for v in vars {
                    match get(env, v)? {
                        Value::Node(id) | Value::Edge(id) => walk.push(id),
                        Value::Null => return Ok(Value::Null),
                        _ => return Err(TYPE),
                    }
                }
                Value::Path(walk.into())
            }
            Expr::Let(defs, x) => {
                let mut inside = env.clone();
                for (v, e) in defs {
                    inside.insert(v.clone(), self.expr(e, env)?);
                }
                self.expr(x, &inside)?
            }
            Expr::Cast(x, t) => t.cast(&self.expr(x, env)?)?,
            Expr::IsTyped(x, not, t) => Value::Bool(t.holds(&self.expr(x, env)?) != *not),
            Expr::Record(fs) => {
                let mut out = Vec::new();
                for (n, x) in fs {
                    out.push((n.as_str().into(), self.expr(x, env)?));
                }
                Value::Record(out.into())
            }
            Expr::Agg(..) | Expr::Fold(..) => match self.cell(e, env)? {
                Cell::Exact(v) => v,
                _ => return Err(Fault::Skip("an open aggregate inside an expression")),
            },
        })
    }

    /// An error with any of `codes`.
    fn fault(&mut self, codes: Codes) -> Fault {
        let first = *codes.first().expect("a code");
        self.met.extend(codes);
        Fault::Code(first)
    }

    /// Whether a subquery has a row. It stops at the first: a failing row
    /// counts where it comes first, or where no row is good.
    fn exists(&mut self, a: &Answer) -> Eval<Value> {
        let (from, n) = a.window();
        if a.limit == Some(0) || a.faults.is_empty() {
            return Ok(Value::Bool(n > 0));
        }
        open_in_neo4j(COLUMNS);
        let unmade = a.unmade();
        let every: Codes = (a.faults.iter())
            .flat_map(|b| b.codes.iter().copied())
            .collect();
        if !a.keys.is_empty() {
            // A sort reads every row before it gives one.
            if !unmade.is_empty() {
                return Err(self.fault(unmade));
            }
            let all = a.sorted();
            let Some(first) = all.get(from) else {
                return Ok(Value::Bool(false));
            };
            let tied = |r: &&Placed| by_keys(&a.keys, |i| r.0[i], |i| first.0[i]).is_eq();
            let tied: Vec<_> = all.iter().filter(tied).collect();
            let codes: Codes = tied.iter().filter_map(|r| r.1).flatten().copied().collect();
            return match tied.iter().filter(|r| r.1.is_some()).count() {
                0 => Ok(Value::Bool(true)),
                bad if bad == tied.len() => Err(self.fault(codes)),
                _ => Err(Fault::Skip(TIED)),
            };
        }
        if a.ordered {
            let stream = a.stream();
            for (p, row) in stream.iter().enumerate().take(from + 1) {
                if let Err(bad) = row
                    && (bad.keys.is_none() || p == from)
                {
                    return Err(self.fault(bad.codes.clone()));
                }
            }
            return Ok(Value::Bool(n > 0));
        }
        if n == 0 {
            return match unmade.is_empty() {
                true => Ok(Value::Bool(false)),
                false => Err(self.fault(unmade)),
            };
        }
        if a.rows.is_empty() {
            return Err(self.fault(every));
        }
        if from > 0 {
            return Err(Fault::Skip(NO_ORDER));
        }
        self.hidden.extend(every);
        Ok(Value::Bool(true))
    }

    /// The operands of an `AND` or an `OR`; `None` when one of them is
    /// `decides`, which decides the result whatever the other one is. The
    /// right one is not evaluated after a left one that decides, as in lpg.
    #[allow(clippy::type_complexity)]
    fn operands(
        &mut self,
        a: &Expr,
        b: &Expr,
        decides: bool,
        env: &Env,
    ) -> Eval<Option<(Option<bool>, Option<bool>)>> {
        let a = match self.boolean(a, env) {
            Ok(a) if a == Some(decides) => return Ok(None),
            Err(skip @ Fault::Skip(_)) => return Err(skip),
            a => a,
        };
        match (a, self.boolean(b, env)) {
            (Err(Fault::Code(c)), Ok(b)) if b == Some(decides) => {
                self.hidden.insert(c);
                Ok(None)
            }
            (_, Ok(b)) if b == Some(decides) => Ok(None),
            (Err(f), _) | (_, Err(f)) => Err(f),
            (Ok(a), Ok(b)) => Ok(Some((a, b))),
        }
    }

    fn boolean(&mut self, e: &Expr, env: &Env) -> Eval<Option<bool>> {
        match self.expr(e, env)? {
            Value::Bool(b) => Ok(Some(b)),
            Value::Null => Ok(None),
            _ => Err(TYPE),
        }
    }

    /// `x` over each element of the group `l` of the variable `v`: a list
    /// for each iteration of an outer quantifier, and NULL for no group.
    fn each(&mut self, v: &str, l: &Value, x: &Expr, env: &Env) -> Eval<Value> {
        match l {
            Value::Null => Ok(Value::Null),
            Value::List(l) => {
                let all: Eval<Vec<Value>> = l.iter().map(|l| self.each(v, l, x, env)).collect();
                Ok(list(all?))
            }
            one => {
                let mut inside = env.clone();
                inside.insert(v.to_owned(), one.clone());
                self.expr(x, &inside)
            }
        }
    }

    /// What an item of a grouped result must be.
    fn cell(&mut self, e: &Expr, env: &Env) -> Eval<Cell> {
        if let Expr::Fold(kind, distinct, vars, x) = e {
            if vars.iter().any(|v| !self.groups.contains(v)) {
                return Err(Fault::Skip("an aggregate that is not horizontal"));
            }
            let mut rows = Vec::new();
            let lists: Vec<Value> = vars.iter().map(|v| get(env, v)).collect::<Eval<_>>()?;
            elements(vars, &lists, env, &mut rows)?;
            return self.aggregate(*kind, *distinct, x, &rows);
        }
        let Expr::Agg(kind, distinct, x) = e else {
            return self.expr(e, env).map(Cell::Exact);
        };
        if super::path_eval::reads(x, |v| self.groups.contains(v)) {
            return Err(Fault::Skip("a horizontal aggregate"));
        }
        let rows = self.group.take().expect("an aggregate outside a group");
        let out = self.aggregate(*kind, *distinct, x, &rows);
        self.group = Some(rows);
        out
    }

    fn aggregate(&mut self, kind: Agg, distinct: bool, x: &Expr, rows: &[Env]) -> Eval<Cell> {
        if kind == Agg::CountStar {
            return Ok(Cell::Exact(Value::Int(rows.len() as i64)));
        }
        let mut values: Vec<Vec<Value>> = Vec::new();
        for (i, env) in rows.iter().enumerate() {
            let v = match self.expr(x, env) {
                Err(Fault::Code(c)) => {
                    // Any row of the group may be the first to fail.
                    for env in &rows[i..] {
                        let codes = self.others(&[x], env)?;
                        self.met.extend(codes);
                    }
                    return Err(Fault::Code(c));
                }
                v => v?,
            };
            if matches!(v, Value::Null) {
                continue;
            }
            match values
                .iter_mut()
                .find(|m| distinct && not_distinct([(&m[0], &v)]))
            {
                Some(m) => {
                    if !m.iter().any(|x| same(x, &v)) {
                        m.push(v);
                    }
                }
                None => values.push(vec![v]),
            }
        }
        let open = values.iter().any(|m| m.len() > 1);
        let all: Vec<Value> = values.iter().map(|m| m[0].clone()).collect();
        Ok(match kind {
            Agg::CountStar | Agg::Count => Cell::Exact(Value::Int(all.len() as i64)),
            Agg::Collect if all.len() < 2 && !open => Cell::Exact(list(all)),
            Agg::Collect => Cell::Bag(values),
            _ if all.is_empty() => Cell::Exact(Value::Null),
            _ if !matches!(kind, Agg::Min | Agg::Max)
                && values
                    .iter()
                    .flatten()
                    .any(|v| matches!(v, Value::Numeric(_))) =>
            {
                return Err(Fault::Skip("a computed aggregate of a wide number"));
            }
            Agg::Percentile(cont, p) => percentile(cont, p, values)?,
            Agg::Min | Agg::Max => {
                let better = |a: &Value, b: &Value| match kind {
                    Agg::Min => total(a, b).is_lt(),
                    _ => total(a, b).is_gt(),
                };
                let mut best: Vec<Value> = Vec::new();
                for v in values.into_iter().flatten() {
                    if best.first().is_none_or(|b| better(&v, b)) {
                        best = vec![v];
                    } else if total(&v, &best[0]).is_eq() && !best.iter().any(|b| same(b, &v)) {
                        best.push(v);
                    }
                }
                if best.len() == 1 {
                    Cell::Exact(best.remove(0))
                } else {
                    Cell::OneOf(best)
                }
            }
            // The numeric functions see equal numbers alike, but for the
            // type of an all-integer sum.
            _ if open && kind == Agg::Sum => {
                return Err(Fault::Skip("a sum over an open representative"));
            }
            _ => numeric(kind, &all)?,
        })
    }

    // Results.

    fn result(&mut self, r: &Return, rows: Vec<Row<Env>>, mut ordered: bool) -> Eval<Answer> {
        if r.page
            .keys
            .iter()
            .any(|k| !(k.name()).is_some_and(|v| r.items.iter().any(|(_, a)| a == v)))
        {
            return self.ranked(r, rows, ordered);
        }
        let grouped = r.group.is_some()
            || r.items.iter().any(|(e, _)| e.aggregates())
            || r.having.as_ref().is_some_and(Expr::aggregates);
        let parts: Vec<&Expr> = (r.items.iter().map(|(e, _)| e)).chain(&r.having).collect();
        let columns: Vec<String> = r.items.iter().map(|(_, a)| a.clone()).collect();
        let sort: Vec<(usize, Order)> = (r.page.keys.iter())
            .map(|k| {
                let at = columns.iter().position(|c| Some(c.as_str()) == k.name());
                Ok((at.ok_or(UNBOUND)?, k.way))
            })
            .collect::<Eval<_>>()?;
        let unmade = |codes| Bad {
            before: 0,
            codes,
            keys: None,
        };
        let mut out: Vec<Result<Vec<Cell>, Bad>> = Vec::new();
        if grouped {
            // The items without an aggregate are the grouping keys, unless
            // `GROUP BY` names them.
            let named: Vec<Expr>;
            let keys: Vec<&Expr> = match &r.group {
                Some(vars) => {
                    named = vars.iter().map(|v| Expr::Var(v.clone())).collect();
                    named.iter().collect()
                }
                None => (r.items.iter().map(|(e, _)| e))
                    .zip(&r.items)
                    .filter(|(e, (_, a))| !e.aggregates() && !a.starts_with('#'))
                    .map(|(e, _)| e)
                    .collect(),
            };
            let sorts = r.items.iter().any(|(_, a)| a.starts_with('#'));
            let mut groups: Vec<(Vec<Vec<Value>>, Vec<Env>)> = Vec::new();
            // The groups need every row: one that fails fails them all.
            let mut codes = all_codes(&rows);
            for env in rows.into_iter().flatten() {
                let key = self.row(&parts, &env, |me| {
                    keys.iter()
                        .map(|k| me.expr(k, &env))
                        .collect::<Eval<Vec<Value>>>()
                })?;
                let key = match key {
                    Ok(key) => key,
                    Err(more) => {
                        codes.extend(more);
                        continue;
                    }
                };
                match groups
                    .iter_mut()
                    .find(|(g, _)| not_distinct(g.iter().map(|a| &a[0]).zip(&key)))
                {
                    Some((g, members)) => {
                        for (alternatives, v) in g.iter_mut().zip(key) {
                            if !alternatives.iter().any(|a| same(a, &v)) {
                                alternatives.push(v);
                            }
                        }
                        members.push(env);
                    }
                    None => groups.push((key.into_iter().map(|v| vec![v]).collect(), vec![env])),
                }
            }
            if groups.is_empty() && keys.is_empty() {
                groups.push((Vec::new(), Vec::new()));
            }
            for (key, members) in groups {
                let env = members.first().cloned().unwrap_or_default();
                if (r.group.is_some() || sorts) && key.iter().any(|k| k.len() > 1) {
                    return Err(Fault::Skip("an open grouping key"));
                }
                let outer = self.group.replace(members);
                let row = self.made(r, &env, Some(key), &sort);
                self.group = outer;
                out.extend(row?);
            }
            if !codes.is_empty() {
                let all = out.iter().filter_map(|r| r.as_ref().err());
                codes.extend(all.flat_map(|b| b.codes.iter().copied()));
                out = vec![Err(unmade(codes))];
            }
            // The groups have no order of their own.
            ordered = false;
        } else {
            for row in rows {
                match row {
                    Ok(env) => out.extend(self.made(r, &env, None, &sort)?),
                    Err(codes) => out.push(Err(unmade(codes))),
                }
            }
        }
        if r.distinct {
            // It compares every value of a row.
            out = distinct(out)?;
            for bad in out.iter_mut().filter_map(|r| r.as_mut().err()) {
                bad.keys = None;
            }
        }
        ordered |= out.len() < 2;
        let keys = sort;
        let (mut rows, mut faults) = (Vec::new(), Vec::new());
        for row in out {
            match row {
                Ok(row) => rows.push(row),
                Err(bad) => faults.push(Bad {
                    before: rows.len(),
                    ..bad
                }),
            }
        }
        for (k, _) in &keys {
            if rows
                .iter()
                .any(|row| !matches!(row[*k], Cell::Exact(_) | Cell::OneOf(_)))
            {
                return Err(Fault::Skip("an order by an open aggregate"));
            }
        }
        rows.sort_by(|a, b| by_keys(&keys, |i| a[i].key(), |i| b[i].key()));
        Ok(Answer {
            columns,
            rows,
            keys,
            offset: r.page.offset.unwrap_or(0) as usize,
            limit: r.page.limit.map(|l| l as usize),
            faults,
            ranks: Vec::new(),
            ordered,
            hidden: Codes::new(),
        })
    }

    /// A result with a sort key that is no column of it.
    fn ranked(&mut self, r: &Return, rows: Vec<Row<Env>>, ordered: bool) -> Eval<Answer> {
        let mut plain = r.clone();
        plain.page = Page::default();
        let shown = r.items.len();
        let ways: Vec<(usize, Order)> = (r.page.keys.iter().enumerate())
            .map(|(i, k)| (shown + i, k.way))
            .collect();
        if !r.distinct {
            // The key is one more item, in which the name of a column stands
            // for its item.
            for (i, k) in r.page.keys.iter().enumerate() {
                let mut by = k.by.clone();
                named(&mut by, &r.items);
                plain.items.push((by, format!("#{i}")));
            }
        }
        let mut a = self.result(&plain, rows, ordered)?;
        if r.distinct {
            let mut good = Vec::new();
            for row in a.rows {
                let mut env = Env::new();
                for (c, name) in row.iter().zip(&a.columns) {
                    let v = c.exact().ok_or(Fault::Skip("an order by an open value"))?;
                    env.insert(name.clone(), v.clone());
                }
                let made = self.row(&[], &env, |me| {
                    let mut row = row.clone();
                    for k in &r.page.keys {
                        row.push(Cell::Exact(me.expr(&k.by, &env)?));
                    }
                    Ok(row)
                })?;
                match made {
                    Ok(row) => good.push(row),
                    Err(codes) => a.faults.push(Bad {
                        before: 0,
                        codes,
                        keys: None,
                    }),
                }
            }
            a.rows = good;
        }
        if !a.faults.is_empty() {
            if r.page.offset.is_some() || r.page.limit.is_some() {
                return Err(Fault::Skip(
                    "a failing row under the order of an expression",
                ));
            }
            // An engine may compute the values of a row after the sort, and
            // so give good rows before the error.
            a.faults.iter_mut().for_each(|b| b.keys = None);
            a.rows.iter_mut().for_each(|row| row.truncate(shown));
            a.columns.truncate(shown);
            a.ordered = false;
            return Ok(a);
        }
        for row in &a.rows {
            let open = |c: &Cell| !matches!(c, Cell::Exact(_) | Cell::OneOf(_));
            if row[shown..].iter().any(open) {
                return Err(Fault::Skip("an order by an open aggregate"));
            }
            if neo4j() && row[shown..].iter().any(|c| holds_element(c.key())) {
                return Err(Fault::Skip("a page in the order of the elements"));
            }
        }
        let order = |a: &Vec<Cell>, b: &Vec<Cell>| by_keys(&ways, |i| a[i].key(), |i| b[i].key());
        a.rows.sort_by(order);
        let mut rank = 0;
        let mut ranks = Vec::new();
        for (i, row) in a.rows.iter().enumerate() {
            rank += usize::from(i > 0 && order(&a.rows[i - 1], row).is_ne());
            ranks.push(rank);
        }
        a.rows.iter_mut().for_each(|row| row.truncate(shown));
        a.columns.truncate(shown);
        a.keys.clear();
        a.ordered = a.rows.len() < 2;
        a.ranks = ranks;
        a.offset = r.page.offset.unwrap_or(0) as usize;
        a.limit = r.page.limit.map(|l| l as usize);
        Ok(a)
    }

    /// The rows after an `ORDER BY` and page statement.
    /// `env` with the values of `defs`, some of which fail with `codes`: the
    /// page directly after them is taken first, so that a row outside it
    /// cannot fail the statement (TS-20, "Errors of a row"; rmp #523).
    fn unmade(&mut self, defs: &[(String, Expr)], mut env: Env, codes: Codes) -> Eval<Env> {
        let (before, mut failing) = (env.clone(), BTreeSet::new());
        for (v, e) in defs {
            let value = self.row(&[e], &before, |me| me.expr(e, &before))?;
            if value.is_err() {
                failing.insert(v.clone());
            }
            env.insert(v.clone(), value.unwrap_or(Value::Null));
        }
        env.insert(LATE.to_owned(), Value::Int(self.late.len() as i64));
        self.late.push((codes, failing));
        Ok(env)
    }

    /// The codes and the variables of the values of `env` that fail.
    fn late(&self, env: &Env) -> Option<&(Codes, BTreeSet<String>)> {
        match env.get(LATE) {
            Some(Value::Int(at)) => Some(&self.late[*at as usize]),
            _ => None,
        }
    }

    fn sorted(
        &mut self,
        rows: Vec<Row<Env>>,
        p: &Page,
        ordered: bool,
    ) -> Eval<(Vec<Row<Env>>, bool)> {
        let mut out = Vec::new();
        let parts: Vec<&Expr> = p.keys.iter().map(|k| &k.by).collect();
        for row in rows {
            let read = |names: &BTreeSet<String>| {
                (parts.iter()).any(|e| super::path_eval::reads(e, |v| names.contains(v)))
            };
            let late = row.as_ref().ok().and_then(|env| self.late(env));
            if let Some((codes, _)) = late.filter(|(_, names)| read(names)) {
                out.push(Err(codes.clone()));
                continue;
            }
            out.push(match row {
                Ok(env) => self.row(&parts, &env, |me| {
                    let mut with = env.clone();
                    for (i, k) in p.keys.iter().enumerate() {
                        with.insert(format!("#{i}"), me.expr(&k.by, &env)?);
                    }
                    Ok(with)
                })?,
                failing => failing,
            });
        }
        let (mut rows, ordered) = page(out, p, ordered)?;
        for env in rows.iter_mut().flatten() {
            for i in 0..p.keys.len() {
                env.remove(&format!("#{i}"));
            }
        }
        for row in &mut rows {
            let late = row.as_ref().ok().and_then(|env| self.late(env));
            if let Some((codes, _)) = late {
                *row = Err(codes.clone());
            }
        }
        Ok((rows, ordered))
    }

    /// The row of the result for `env`, or for the group whose keys are
    /// `group`; `None` when `HAVING` drops it.
    fn made(
        &mut self,
        r: &Return,
        env: &Env,
        group: Option<Vec<Vec<Value>>>,
        sort: &[(usize, Order)],
    ) -> Eval<Option<Result<Vec<Cell>, Bad>>> {
        let items: Vec<&Expr> = r.items.iter().map(|(e, _)| e).collect();
        let is_sort = |i: usize| r.items[i].1.starts_with('#');
        if let Some(h) = &r.having {
            match self.row(&[h], env, |me| me.holds(h, env))? {
                Ok(true) => {}
                Ok(false) => {
                    let codes = self.others(&items, env)?;
                    self.hidden.extend(codes);
                    return Ok(None);
                }
                Err(mut codes) => {
                    codes.extend(self.others(&items, env)?);
                    return Ok(Some(Err(Bad {
                        before: 0,
                        codes,
                        keys: None,
                    })));
                }
            }
        }
        let grouped = group.is_some() && r.group.is_none();
        let mut group = group.into_iter().flatten();
        let mut cells: Vec<Row<Cell>> = Vec::new();
        for (i, e) in items.into_iter().enumerate() {
            cells.push(if e.aggregates() {
                self.row(&[e], env, |me| me.cell(e, env))?
            } else if grouped && !is_sort(i) {
                let mut v = group.next().expect("a key");
                Ok(if v.len() == 1 {
                    Cell::Exact(v.remove(0))
                } else {
                    Cell::OneOf(v)
                })
            } else {
                self.row(&[e], env, |me| me.expr(e, env).map(Cell::Exact))?
            });
        }
        if cells.iter().all(Result::is_ok) {
            return Ok(Some(Ok(cells.into_iter().flatten().collect())));
        }
        let codes = all_codes(&cells);
        let mut keys = Some(Vec::new());
        // The aggregates of every group are computed before the first group
        // is given; what an item computes from them is a value of the row.
        let mut left: Vec<&Expr> = r.items.iter().map(|(e, _)| e).collect();
        while let Some(e) = left.pop() {
            if !matches!(e, Expr::Agg(..) | Expr::Fold(..)) {
                left.extend(e.children());
            } else if self.row(&[], env, |me| me.cell(e, env))?.is_err() {
                keys = None;
            }
        }
        for (i, cell) in cells.iter().enumerate() {
            let read = sort.iter().any(|(k, _)| *k == i);
            match cell {
                Err(_) if read => keys = None,
                Ok(Cell::Exact(_) | Cell::OneOf(_)) if read => {}
                Ok(_) if read => return Err(Fault::Skip("an order by an open aggregate")),
                _ => {}
            }
            if let Some(keys) = &mut keys {
                keys.push(match cell {
                    Ok(cell) if read => cell.key().clone(),
                    _ => Value::Null,
                });
            }
        }
        Ok(Some(Err(Bad {
            before: 0,
            codes,
            keys,
        })))
    }

    // Writes. The input is read whole before the first change (TS-20).

    fn write(&mut self, c: &Clause, rows: &[Env]) -> Eval<()> {
        match c {
            Clause::Insert(a, rest) => {
                // Every row reads the graph before the first insert (#486).
                let mut new = Vec::new();
                for env in rows {
                    let from = self.end(a, env)?;
                    let edge = match rest {
                        Some((ty, props, b)) => {
                            let to = self.end(b, env)?;
                            Some((ty, self.fields(props, env)?, to))
                        }
                        None => None,
                    };
                    new.push((from, edge));
                }
                for (from, edge) in new {
                    let from = self.insert(from);
                    if let Some((ty, props, to)) = edge {
                        let to = self.insert(to);
                        let (Some(from), Some(to)) = (from, to) else {
                            return Err(Fault::Code("22004"));
                        };
                        self.next += 1;
                        self.graph.edges.insert(
                            self.next,
                            Edge {
                                label: ty.clone(),
                                from,
                                to,
                                directed: true,
                                props,
                            },
                        );
                    }
                }
            }
            Clause::Set(items) => {
                // Every item of every row reads the graph before the `SET`
                // (TS-20, "Values of a `SET`"; #497); then the items are
                // written row by row. A second assignment to a property in
                // a row is an error, and `v = {…}` assigns all of them
                // (IA017).
                self.set_rows = self.set_rows.max(rows.len());
                let mut rows: Vec<&Env> = rows.iter().collect();
                if self.reversed {
                    rows.reverse();
                }
                if !rows.is_empty() {
                    let by = self.rotated % rows.len();
                    rows.rotate_left(by);
                }
                if let Some(seed) = self.shuffled {
                    rows.shuffle(&mut ChaCha8Rng::seed_from_u64(seed));
                }
                // Neo4j carries out consecutive items `v.k = …` of one variable for
                // every row before the items after them (an `Eager` between
                // them, when one reads what the other writes; without one,
                // each row carries out all items: `by_row`), and reads the
                // values of all of them before it writes the first. Any other
                // item stands alone.
                let groups: Vec<&[SetItem]> = if neo4j() {
                    items
                        .chunk_by(|a, b| {
                            let one = |i: &SetItem| matches!(i, SetItem::Prop(..));
                            a.variable() == b.variable() && one(a) && one(b)
                        })
                        .collect()
                } else {
                    vec![items.as_slice()]
                };
                let mut before = VecDeque::new();
                if !neo4j() {
                    for env in &rows {
                        before.push_back(self.item_values(items, env)?);
                    }
                }
                let mut turns: Vec<(&[SetItem], &Env)> = Vec::new();
                if by_row() {
                    turns.extend(
                        rows.iter()
                            .flat_map(|r| groups.iter().map(move |g| (*g, *r))),
                    );
                } else {
                    turns.extend(
                        groups
                            .iter()
                            .flat_map(|g| rows.iter().map(move |r| (*g, *r))),
                    );
                }
                for (items, env) in turns {
                    let mut assigned: Vec<(Value, Option<String>)> = Vec::new();
                    let values = match before.pop_front() {
                        Some(v) => v,
                        None => self.item_values(items, env)?,
                    };
                    for (i, fields) in items.iter().zip(values) {
                        let target = get(env, i.variable())?;
                        if matches!(target, Value::Null) {
                            continue;
                        }
                        let key = match i {
                            SetItem::Prop(_, k, _) => Some(k.clone()),
                            _ => None,
                        };
                        // IA017. Neo4j carries the items out one by one.
                        if !matches!(i, SetItem::Label(..)) && !neo4j() {
                            if assigned.iter().any(|(t, name)| {
                                same(t, &target)
                                    && (name.is_none() || key.is_none() || *name == key)
                            }) {
                                return Err(Fault::Code("22G0M"));
                            }
                            assigned.push((target.clone(), key));
                        }
                        self.set(&target, i, fields);
                    }
                }
            }
            Clause::Remove(items) => {
                for env in rows {
                    for i in items {
                        match i {
                            RemoveItem::Prop(v, k) => {
                                if let Some(p) = self.props(&get(env, v)?) {
                                    p.remove(k);
                                }
                            }
                            RemoveItem::Label(v, l) => {
                                if let Value::Node(id) = get(env, v)? {
                                    self.graph.nodes.get_mut(&id).unwrap().labels.remove(l);
                                }
                            }
                        }
                    }
                }
            }
            Clause::Delete(detach, items) => {
                // Every row reads the graph before the first delete (#486).
                let mut gone = Vec::new();
                for env in rows {
                    for x in items {
                        gone.push(self.expr(x, env)?);
                    }
                }
                let mut nodes = BTreeSet::new();
                for v in gone {
                    match v {
                        Value::Node(id) => {
                            nodes.insert(id);
                        }
                        Value::Edge(id) => {
                            self.graph.edges.remove(&id);
                            self.dead.insert((false, id));
                        }
                        Value::Null => {}
                        _ => return Err(Fault::Code("22G03")),
                    }
                }
                let attached: Vec<u64> = self
                    .graph
                    .edges
                    .iter()
                    .filter(|(_, e)| nodes.contains(&e.from) || nodes.contains(&e.to))
                    .map(|(id, _)| *id)
                    .collect();
                if !detach && !attached.is_empty() {
                    return Err(Fault::Code("G1001"));
                }
                for id in attached {
                    self.graph.edges.remove(&id);
                    self.dead.insert((false, id));
                }
                for id in nodes {
                    self.graph.nodes.remove(&id);
                    self.dead.insert((true, id));
                }
            }
            _ => unreachable!("a read clause"),
        }
        Ok(())
    }

    fn fields(&mut self, fs: &[(String, Expr)], env: &Env) -> Eval<BTreeMap<String, Value>> {
        let mut out = BTreeMap::new();
        for (k, e) in fs {
            let v = self.expr(e, env)?;
            if !matches!(v, Value::Null) {
                out.insert(k.clone(), v);
            }
        }
        Ok(out)
    }

    /// An end of an inserted edge: a bound node, or the content of a new
    /// one.
    fn end(&mut self, e: &NewEnd, env: &Env) -> Eval<End> {
        Ok(match e {
            NewEnd::Bound(v) => End::Bound(match get(env, v)? {
                Value::Node(id) => Some(id),
                _ => None,
            }),
            NewEnd::New(labels, props) => End::New(Node {
                labels: labels.iter().cloned().collect(),
                props: self.fields(props, env)?,
            }),
        })
    }

    fn insert(&mut self, end: End) -> Option<u64> {
        match end {
            End::Bound(id) => id,
            End::New(node) => {
                self.next += 1;
                self.graph.nodes.insert(self.next, node);
                Some(self.next)
            }
        }
    }

    fn props(&mut self, v: &Value) -> Option<&mut BTreeMap<String, Value>> {
        match v {
            Value::Node(id) => self.graph.nodes.get_mut(id).map(|n| &mut n.props),
            Value::Edge(id) => self.graph.edges.get_mut(id).map(|e| &mut e.props),
            _ => None,
        }
    }

    fn set(&mut self, target: &Value, item: &SetItem, fields: Vec<(String, Value)>) {
        if let (SetItem::Label(_, l), Value::Node(id)) = (item, target) {
            self.graph
                .nodes
                .get_mut(id)
                .unwrap()
                .labels
                .insert(l.clone());
            return;
        }
        let Some(props) = self.props(target) else {
            return;
        };
        if matches!(item, SetItem::All(..)) {
            props.clear();
        }
        for (k, v) in fields {
            if matches!(v, Value::Null) {
                props.remove(&k);
            } else {
                props.insert(k, v);
            }
        }
    }
}

/// `q` with a result, as `EXISTS { MATCH … }` has none.
fn closed(q: &Query) -> Query {
    let mut q = q.clone();
    if !matches!(
        q.clauses.last(),
        Some(Clause::Return(_) | Clause::Braces(_))
    ) {
        q.clauses.push(Clause::Return(Return {
            distinct: false,
            items: vec![(Expr::Lit(Value::Int(1), false), "one".to_owned())],
            group: None,
            having: None,
            select: false,
            page: Page::default(),
        }));
    }
    q
}

/// The row `env` with each element of the lists `lists`, in step, in the
/// place of the list; NULL has none.
fn elements(vars: &[String], lists: &[Value], env: &Env, out: &mut Vec<Env>) -> Eval<()> {
    let mut items = Vec::new();
    for l in lists {
        items.push(match l {
            Value::List(l) => l.to_vec(),
            Value::Null => vec![],
            _ => return Err(TYPE),
        });
    }
    let n = items.first().map_or(0, Vec::len);
    if items.iter().any(|l| l.len() != n) {
        return Err(Fault::Skip("groups that are not in step"));
    }
    for i in 0..n {
        let one: Vec<Value> = items.iter().map(|l| l[i].clone()).collect();
        if one.iter().any(|v| matches!(v, Value::List(_))) {
            elements(vars, &one, env, out)?;
        } else {
            let mut env = env.clone();
            env.extend(vars.iter().cloned().zip(one));
            out.push(env);
        }
    }
    Ok(())
}

/// Whether every value of `e` is a list whatever its parts are, or it has none.
pub(super) fn list_by_form(e: &Expr) -> bool {
    match e {
        Expr::List(_) | Expr::Lit(Value::List(_), false) => true,
        Expr::Call(f, _) => matches!(f, Fun::TrimList),
        Expr::Concat(a, b) => list_by_form(a) || list_by_form(b),
        _ => false,
    }
}

/// The group variable of `e` and what `e` is for one of its elements, when
/// it has a value for each: `||` too, unless an operand is a list by its form
/// (TS-20).
pub(super) fn per_element(e: &Expr) -> Option<(String, Expr)> {
    let (a, b) = match e {
        Expr::Each(v, x) => return Some((v.clone(), (**x).clone())),
        Expr::Concat(a, b) if !list_by_form(a) && !list_by_form(b) => (a, b),
        _ => return None,
    };
    let (v, a, b) = match (per_element(a), per_element(b)) {
        (Some((v, x)), Some((w, y))) if v == w => (v, x, y),
        (Some((v, x)), None) => (v, x, (**b).clone()),
        (None, Some((v, y))) => (v, (**a).clone(), y),
        _ => return None,
    };
    Some((v, Expr::Concat(Box::new(a), Box::new(b))))
}

fn truth(t: Option<bool>) -> Value {
    t.map_or(Value::Null, Value::Bool)
}

pub(super) fn has(l: &Label, labels: &BTreeSet<String>) -> bool {
    match l {
        Label::Is(n) => labels.contains(n),
        Label::Any => !labels.is_empty(),
        Label::Not(x) => !has(x, labels),
        Label::And(a, b) => has(a, labels) && has(b, labels),
        Label::Or(a, b) => has(a, labels) || has(b, labels),
    }
}

/// Whether the label expression of `e` refuses the edge type.
fn edge_label(e: &Element, ty: &str) -> bool {
    let labels = BTreeSet::from([ty.to_owned()]);
    !e.label.as_ref().is_none_or(|l| has(l, &labels))
}

/// The variables a graph pattern binds.
pub(crate) fn pattern_variables(paths: &[Path]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        out.extend(p.var.clone());
        if let Some(rich) = &p.rich {
            out.extend(rich.1.variables());
            continue;
        }
        for e in p.clone().elements_mut() {
            out.extend(e.var.clone());
        }
    }
    out
}

/// The variables that the patterns of `q` name.
pub(super) fn query_variables(q: &Query) -> Vec<String> {
    let paths = q.clauses.iter().filter_map(|c| match c {
        Clause::Match { rules, paths, .. } => {
            let mut vars = pattern_variables(paths);
            if let Some(only) = &rules.only {
                vars.retain(|v| only.contains(v));
            }
            Some(vars)
        }
        Clause::Block(q) => Some(query_variables(q)),
        _ => None,
    });
    let mut out: Vec<String> = Vec::new();
    for v in paths.flatten() {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// The walks `s` keeps of each pair of end nodes. Where any would do, the
/// first found are kept: the generator projects only what does not depend
/// on the choice.
fn select(walks: Vec<Partial>, s: Select) -> Vec<Partial> {
    let mut pairs: BTreeMap<(u64, u64), Vec<Partial>> = BTreeMap::new();
    for w in walks {
        let ends = (w.2[0], w.2[w.2.len() - 1]);
        pairs.entry(ends).or_default().push(w);
    }
    let mut out = Vec::new();
    for mut group in pairs.into_values() {
        if !matches!(s, Select::All | Select::Any(_)) {
            group.sort_by_key(|w| w.2.len());
        }
        let mut lengths = BTreeSet::new();
        for (i, w) in group.into_iter().enumerate() {
            lengths.insert(w.2.len());
            let keep = match s {
                Select::All => true,
                Select::Any(k) | Select::Shortest(k) => i < k as usize,
                Select::AnyShortest => i == 0,
                Select::AllShortest => lengths.len() == 1,
                Select::Groups(k) => lengths.len() <= k as usize,
            };
            if keep {
                out.push(w);
            }
        }
    }
    out
}

/// The order of two rows by `keys`, NULL last ascending and first
/// descending.
fn by_keys<'a>(
    keys: &[(usize, Order)],
    a: impl Fn(usize) -> &'a Value,
    b: impl Fn(usize) -> &'a Value,
) -> Ordering {
    keys.iter()
        .map(|(i, way)| {
            let (a, b) = (a(*i), b(*i));
            let null = |v: &Value| matches!(v, Value::Null);
            match way.nulls_first {
                Some(first) if null(a) != null(b) => {
                    if null(a) == first {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                }
                _ if way.desc => total(b, a),
                _ => total(a, b),
            }
        })
        .find(|o| o.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// Whether `v` is or holds an element or a path, whose order is that of the
/// engine's own identifiers.
pub(crate) fn holds_element(v: &Value) -> bool {
    match v {
        Value::Node(_) | Value::Edge(_) | Value::Path(_) => true,
        Value::List(l) => l.iter().any(holds_element),
        _ => false,
    }
}

/// Refuses the page `from..to` of the sorted `rows` when rows that are not
/// the same tie across one of its ends: which of them it holds is open.
fn cuts<R>(
    rows: &[R],
    (from, to): (usize, usize),
    by_elements: bool,
    ordered: bool,
    order: impl Fn(&R, &R) -> Ordering,
    same: impl Fn(&R, &R) -> bool,
) -> Eval<()> {
    for cut in [from, to] {
        if from == to || cut == 0 || cut == rows.len() {
            continue;
        }
        if neo4j() && by_elements {
            return Err(Fault::Skip("a page in the order of the elements"));
        }
        if ordered {
            continue;
        }
        let tied = |r: &&R| order(r, &rows[cut]).is_eq();
        if order(&rows[cut - 1], &rows[cut]).is_eq()
            && !rows.iter().filter(tied).all(|r| same(r, &rows[cut]))
        {
            return Err(Fault::Skip("a tie at the end of a page"));
        }
    }
    Ok(())
}

/// The page `offset`, `limit` of `rows`, sorted first by `order` when
/// `sorted`, and whether the place of each row of it is defined: `ordered`
/// says so for `rows`. Refuses a page that the statement does not define.
fn paged<R>(
    mut rows: Vec<Row<R>>,
    (offset, limit): (usize, Option<usize>),
    (sorted, by_elements, ordered): (bool, bool, bool),
    order: impl Fn(&R, &R) -> Ordering,
    same: impl Fn(&R, &R) -> bool,
) -> Eval<(Vec<Row<R>>, bool)> {
    if limit == Some(0) {
        return Ok((vec![], true));
    }
    let from = offset.min(rows.len());
    let to = limit.map_or(rows.len(), |l| (from + l).min(rows.len()));
    if rows.iter().any(Result::is_err) {
        if sorted {
            // A sort reads every row before it gives one.
            return Ok((vec![Err(all_codes(&rows))], true));
        }
        if from == 0 && to == rows.len() {
            return Ok((rows, ordered));
        }
        if !ordered {
            return Err(Fault::Skip(NO_ORDER));
        }
        // The page counts the rows before it, so that it needs them.
        if let Some(Err(codes)) = rows[..from].iter().find(|r| r.is_err()) {
            return Ok((vec![Err(codes.clone())], true));
        }
        return Ok((rows.drain(from..to).collect(), true));
    }
    let mut good: Vec<R> = rows.into_iter().flatten().collect();
    if sorted {
        good.sort_by(&order);
    }
    cuts(&good, (from, to), by_elements, ordered, &order, &same)?;
    let page: Vec<R> = good.drain(from..to).collect();
    let apart = |w: &[R]| order(&w[0], &w[1]).is_ne() || same(&w[0], &w[1]);
    let ordered = (ordered || page.windows(2).all(apart)) && !(neo4j() && by_elements);
    Ok((page.into_iter().map(Ok).collect(), ordered))
}

/// Replaces the names of the columns `items` in `e`, but not in the operand
/// of an aggregate, by the items.
fn named(e: &mut Expr, items: &[(Expr, String)]) {
    if let Expr::Var(v) = e
        && let Some((item, _)) = items.iter().find(|(_, a)| a == v)
    {
        *e = item.clone();
        return;
    }
    if !matches!(e, Expr::Agg(..) | Expr::Fold(..)) {
        (e.children_mut().into_iter()).for_each(|e| named(e, items));
    }
}

/// The page of `rows`, each with its sort keys under `#0`, `#1`, ….
fn page(rows: Vec<Row<Env>>, p: &Page, ordered: bool) -> Eval<(Vec<Row<Env>>, bool)> {
    let keys: Vec<(usize, Order)> = p.keys.iter().enumerate().map(|(i, k)| (i, k.way)).collect();
    let names: Vec<String> = (0..keys.len()).map(|i| format!("#{i}")).collect();
    let by_elements = (rows.iter().flatten()).any(|r| names.iter().any(|k| holds_element(&r[k])));
    paged(
        rows,
        (p.offset.unwrap_or(0) as usize, p.limit.map(|l| l as usize)),
        (!keys.is_empty(), by_elements, ordered),
        |a, b| by_keys(&keys, |i| &a[&names[i]], |i| &b[&names[i]]),
        |a, b| a.iter().zip(b).all(|(a, b)| same(a.1, b.1)),
    )
}

/// The rows of an answer that another clause reads, and whether their places
/// are defined: only when the rows are determined.
fn settled(a: &Answer) -> Eval<(Vec<Row<Vec<Value>>>, bool)> {
    if !a.ranks.is_empty() {
        let mut rows = Vec::new();
        for (row, rank) in a.rows.iter().zip(&a.ranks) {
            let row: Option<Vec<Value>> = row.iter().map(|c| c.exact().cloned()).collect();
            rows.push(Ok((
                *rank,
                row.ok_or(Fault::Skip("an open value inside a statement"))?,
            )));
        }
        let (rows, ordered) = paged(
            rows,
            (a.offset, a.limit),
            (true, false, a.ordered),
            |x, y| x.0.cmp(&y.0),
            |x, y| x.1.iter().zip(&y.1).all(|(x, y)| same(x, y)),
        )?;
        return Ok((rows.into_iter().map(|r| r.map(|r| r.1)).collect(), ordered));
    }
    // A row whose values fail has its place on the page like the others.
    type Made = (Vec<Value>, Row<Vec<Value>>);
    let mut rows: Vec<Row<Made>> = Vec::new();
    for row in a.stream() {
        rows.push(match row {
            Ok(row) => {
                let row: Option<Vec<Value>> = row.iter().map(|c| c.exact().cloned()).collect();
                let row = row.ok_or(Fault::Skip("an open value inside a statement"))?;
                Ok((row.clone(), Ok(row)))
            }
            Err(bad) => match &bad.keys {
                Some(keys) => Ok((keys.clone(), Err(bad.codes.clone()))),
                None => Err(bad.codes.clone()),
            },
        });
    }
    let by_elements =
        (rows.iter().flatten()).any(|r| a.keys.iter().any(|(k, _)| holds_element(&r.0[*k])));
    let (rows, ordered) = paged(
        rows,
        (a.offset, a.limit),
        (!a.keys.is_empty(), by_elements, a.ordered),
        |x, y| by_keys(&a.keys, |i| &x.0[i], |i| &y.0[i]),
        |x, y| match (&x.1, &y.1) {
            (Ok(x), Ok(y)) => x.iter().zip(y).all(|(x, y)| same(x, y)),
            _ => false,
        },
    )?;
    let rows = rows.into_iter().map(|r| r.and_then(|r| r.1)).collect();
    Ok((rows, ordered))
}

/// Binds the variables of an `OPTIONAL MATCH` that found nothing for `env`.
fn unmatched(paths: &[Path], env: &mut Env) {
    // Neo4j gives a path of one bound node also when its pattern fails
    // (observed: another variable of the pattern is NULL then), also when
    // only quantified paths of two or more edges follow the node.
    let short = |p: &&Path| {
        (p.steps.iter()).all(|s| matches!(s, Step::Group(_, inner, _, _) if inner.len() > 1))
    };
    for p in paths.iter().filter(|p| neo4j() && short(p)) {
        if let (Some(v), Some(n)) = (&p.var, &p.start.var)
            && let Some(Value::Node(id)) = env.get(n)
        {
            let path = Value::Path(vec![*id].into());
            env.insert(v.clone(), path);
        }
    }
    for v in pattern_variables(paths) {
        env.entry(v).or_insert(Value::Null);
    }
}

/// One row of each set of equal rows, where the first of them is; the
/// failing rows stay.
fn distinct<E>(rows: Vec<Result<Vec<Cell>, E>>) -> Eval<Vec<Result<Vec<Cell>, E>>> {
    if rows.len() < 2 {
        return Ok(rows);
    }
    let mut out: Vec<Result<Vec<Vec<Value>>, E>> = Vec::new();
    for row in rows {
        let row = match row {
            Ok(row) => row,
            Err(codes) => {
                out.push(Err(codes));
                continue;
            }
        };
        let mut alternatives = Vec::new();
        for c in row {
            alternatives.push(match c {
                Cell::Exact(v) => vec![v],
                Cell::OneOf(v) => v,
                _ => return Err(Fault::Skip("DISTINCT over an open aggregate")),
            });
        }
        match out
            .iter_mut()
            .flatten()
            .find(|r| not_distinct(r.iter().zip(&alternatives).map(|(a, b)| (&a[0], &b[0]))))
        {
            Some(r) => {
                for (a, b) in r.iter_mut().zip(alternatives) {
                    for v in b {
                        if !a.iter().any(|x| same(x, &v)) {
                            a.push(v);
                        }
                    }
                }
            }
            None => out.push(Ok(alternatives)),
        }
    }
    let cell = |mut a: Vec<Value>| {
        if a.len() == 1 {
            Cell::Exact(a.remove(0))
        } else {
            Cell::OneOf(a)
        }
    };
    Ok(out
        .into_iter()
        .map(|r| r.map(|r| r.into_iter().map(cell).collect()))
        .collect())
}

/// `SUM`, `AVG` and the standard deviations of non-null values.
/// The rows of `l EXCEPT r` or `l INTERSECT r`, no row of which fails.
fn kept(op: SetOp, l: Vec<Row<Vec<Cell>>>, r: Vec<Row<Vec<Cell>>>) -> Eval<Vec<Row<Vec<Cell>>>> {
    // The rows of each class of equal rows: those of the left
    // operand, and the number on the right.
    let mut classes: Vec<(Vec<Vec<Cell>>, usize)> = Vec::new();
    let sides = [(l, true), (r, false)];
    for (rows, is_left) in sides {
        for row in rows.into_iter().flatten() {
            if !row
                .iter()
                .all(|c| matches!(c, Cell::Exact(_) | Cell::OneOf(_)))
            {
                return Err(Fault::Skip("a set operator over an open aggregate"));
            }
            let keys = |r: &[Cell]| r.iter().map(|c| c.key().clone()).collect::<Vec<_>>();
            let own = keys(&row);
            let at = classes
                .iter()
                .position(|(c, _)| not_distinct(keys(&c[0]).iter().zip(&own)));
            match (at, is_left) {
                (Some(at), true) => classes[at].0.push(row),
                (Some(at), false) => classes[at].1 += 1,
                (None, true) => classes.push((vec![row], 0)),
                (None, false) => {}
            }
        }
    }
    let mut out = Vec::new();
    for (rows, right) in classes {
        let n = match op {
            SetOp::Except(true) => rows.len().saturating_sub(right),
            SetOp::Except(_) => usize::from(right == 0),
            SetOp::Intersect(true) => rows.len().min(right),
            _ => usize::from(right > 0),
        };
        // Which of the equal rows stay is open.
        let mut one: Vec<Vec<Value>> = vec![Vec::new(); rows[0].len()];
        for (at, c) in rows.iter().flat_map(|r| r.iter().enumerate()) {
            let more = match c {
                Cell::OneOf(v) => v.clone(),
                c => vec![c.key().clone()],
            };
            for v in more {
                if !one[at].iter().any(|x| same(x, &v)) {
                    one[at].push(v);
                }
            }
        }
        let row = |v: Vec<Value>| match v.len() {
            1 => Cell::Exact(v[0].clone()),
            _ => Cell::OneOf(v),
        };
        let one: Vec<Cell> = one.into_iter().map(row).collect();
        out.extend((0..n).map(|_| Ok(one.clone())));
    }
    Ok(out)
}

/// The percentile `p`, in hundredths, of numbers, the equal ones of a
/// `DISTINCT` together. ISO/IEC 9075-2 defines the two functions: the first
/// value whose share of the values up to it is at least `p`, and the number at
/// the row `p * (n - 1)` between two values.
fn percentile(cont: bool, p: u8, values: Vec<Vec<Value>>) -> Eval<Cell> {
    if values.iter().flatten().any(|v| as_float(v).is_none()) {
        return Err(TYPE);
    }
    let (n, p) = (values.len(), usize::from(p));
    let mut sorted = values;
    sorted.sort_by(|a, b| total(&a[0], &b[0]));
    // The values equal to the one at `at`, each as `of` gives it: which of
    // them stands there is open, such as a zero of either sign (rmp #652).
    let equal = |at: usize, of: &dyn Fn(&Value) -> Value| {
        let mut found: Vec<Value> = Vec::new();
        let ties = |v: &&Value| total(v, &sorted[at][0]).is_eq();
        for v in sorted.iter().flatten().filter(ties).map(of) {
            if !found.iter().any(|f| same(f, &v)) {
                found.push(v);
            }
        }
        match found.len() {
            1 => Cell::Exact(found.remove(0)),
            _ => Cell::OneOf(found),
        }
    };
    if !cont {
        return Ok(equal((p * n).div_ceil(100).max(1) - 1, &Value::clone));
    }
    let row = p * (n - 1);
    let float = |at: usize| as_float(&sorted[at][0]).unwrap();
    let (a, b) = (float(row / 100), float(row.div_ceil(100)));
    if !a.is_finite() || !b.is_finite() {
        return Err(Fault::Skip("a percentile of NaN or infinity"));
    }
    if row % 100 == 0 {
        if neo4j() {
            // It gives the value of the input, an integer too.
            return Ok(Cell::Exact(sorted[row / 100][0].clone()));
        }
        return Ok(equal(row / 100, &|v| Value::Float(as_float(v).unwrap())));
    }
    let share = (row % 100) as f64 / 100.0;
    // Each of the two products may also lose one step of the smallest float,
    // which the relative part does not see (rmp #658).
    let bound = 4.0 * f64::EPSILON * a.abs().max(b.abs()) + 2.0 * f64::from_bits(1);
    Ok(Cell::Near(a * (1.0 - share) + b * share, bound, None))
}

fn numeric(kind: Agg, all: &[Value]) -> Eval<Cell> {
    let n = all.len();
    if all.iter().any(|v| matches!(v, Value::Duration(_))) {
        return durations(kind, all);
    }
    let floats: Option<Vec<f64>> = all.iter().map(as_float).collect();
    let floats = floats.ok_or(TYPE)?;
    let ints: Option<Vec<i64>> = all
        .iter()
        .map(|v| match v {
            Value::Int(i) => Some(*i),
            _ => None,
        })
        .collect();
    if matches!(kind, Agg::StddevSamp) && n < 2 {
        return Ok(Cell::Exact(Value::Null));
    }
    if floats.iter().any(|f| !f.is_finite()) {
        if neo4j() {
            return Err(Fault::Skip("an aggregate of NaN or infinity"));
        }
        // They propagate in any order of the inputs; a deviation subtracts
        // an infinite mean from an infinity.
        return Ok(Cell::Exact(Value::Float(match kind {
            Agg::Sum | Agg::Avg => floats.iter().filter(|f| !f.is_finite()).sum(),
            _ => f64::NAN,
        })));
    }
    // Any order of adding n numbers is within (n - 1)·u·Σ|x| of the exact
    // sum, to first order (Higham, "The Accuracy of Floating Point
    // Summation", 1993, eq. 2.6); one more u per number for an integer that
    // a float does not hold.
    let size: f64 = floats.iter().map(|f| f.abs()).sum();
    if !size.is_finite() {
        return Err(Fault::Skip("a sum that overflows in some orders"));
    }
    let bound = n as f64 * f64::EPSILON / 2.0 * size * 1.01;
    let mut exact = ExactSum::default();
    match &ints {
        Some(v) => v.iter().for_each(|i| {
            // High and low halves are exact floats.
            exact.add((i >> 32) as f64 * 4_294_967_296.0);
            exact.add((i & 0xFFFF_FFFF) as f64);
        }),
        None => all.iter().for_each(|v| match v {
            Value::Int(i) => {
                exact.add((i >> 32) as f64 * 4_294_967_296.0);
                exact.add((i & 0xFFFF_FFFF) as f64);
            }
            _ => exact.add(as_float(v).unwrap()),
        }),
    }
    let exact = exact.value();
    // Multiples of 1/1024 below 2^40 in all: no partial sum rounds.
    let dyadic = size < 1_099_511_627_776.0 && floats.iter().all(|f| (f * 1024.0).fract() == 0.0);
    Ok(match kind {
        Agg::Sum => {
            if let Some(v) = ints {
                let sum: i128 = v.iter().map(|i| i128::from(*i)).sum();
                let up: i128 = v.iter().map(|i| i128::from(*i).max(0)).sum();
                let down: i128 = v.iter().map(|i| i128::from(*i).min(0)).sum();
                if up <= i64::MAX.into() && down >= i64::MIN.into() {
                    Cell::Exact(Value::Int(sum as i64))
                } else {
                    Cell::Near(exact, bound, i64::try_from(sum).ok())
                }
            } else if dyadic {
                Cell::Exact(Value::Float(if exact == 0.0 { 0.0 } else { exact }))
            } else {
                Cell::Near(exact, bound, None)
            }
        }
        Agg::Avg if dyadic => {
            let sum = if exact == 0.0 { 0.0 } else { exact };
            Cell::Mean(sum / n as f64, bound)
        }
        Agg::Avg => Cell::Near(
            exact / n as f64,
            (bound + f64::EPSILON * size) / n as f64,
            None,
        ),
        _ => {
            if !dyadic || floats.iter().any(|f| f.abs() > 1e6) {
                return Err(Fault::Skip("a deviation of wild numbers"));
            }
            // n·Σx² − (Σx)² is exact in integers of 1/1024.
            let scaled: Vec<i128> = floats.iter().map(|f| (f * 1024.0) as i128).collect();
            let sum: i128 = scaled.iter().sum();
            let squares: i128 = scaled.iter().map(|x| x * x).sum();
            let m = n as i128;
            let spread = m * squares - sum * sum;
            if spread == 0 {
                return Ok(Cell::Exact(Value::Float(0.0)));
            }
            let over = if matches!(kind, Agg::StddevSamp) {
                m - 1
            } else {
                m
            };
            let deviation = (spread as f64 / (m * over) as f64).sqrt() / 1024.0;
            // The relative error of an updating variance is n·u·κ (Chan,
            // Golub and LeVeque, "Algorithms for Computing the Sample
            // Variance", 1983, table 2), κ² = m·Σx² / spread.
            let kappa = (m as f64 * squares as f64 / spread as f64).sqrt();
            Cell::Near(
                deviation,
                deviation * (n as f64 + 4.0) * f64::EPSILON * kappa,
                None,
            )
        }
    })
}

fn durations(kind: Agg, all: &[Value]) -> Eval<Cell> {
    let ds: Option<Vec<&IsoDuration>> = all
        .iter()
        .map(|v| match v {
            Value::Duration(d) => Some(&**d),
            _ => None,
        })
        .collect();
    let ds = ds.ok_or(TYPE)?;
    match kind {
        Agg::Sum => {
            let mut sum = all[0].clone();
            for v in &all[1..] {
                sum = arithmetic(super::ast::Op::Add, &sum, v)?;
            }
            Ok(Cell::Exact(sum))
        }
        Agg::Avg => {
            let n = ds.len() as f64;
            let sum: f64 = ds.iter().map(|d| length(d)).sum();
            let size: f64 = ds
                .iter()
                .map(|d| {
                    (d.months().unsigned_abs() as f64 * 2_629_746.0
                        + d.days().unsigned_abs() as f64 * 86_400.0
                        + d.seconds().unsigned_abs() as f64
                        + 1.0)
                        * 1e9
                })
                .sum();
            // Each fraction carried down is cut at one nanosecond.
            Ok(Cell::Length(sum / n, 4.0 + 8.0 * f64::EPSILON * size))
        }
        _ => Err(TYPE),
    }
}

/// The codes with which the expression `e` can fail, whatever its values.
fn risks(e: &Expr, out: &mut Codes) {
    e.walk(&mut |e| {
        let codes: &[&'static str] = match e {
            Expr::Arith(super::ast::Op::Div, ..) => &["22003", "22015", "22008", "22G03", "22012"],
            Expr::Arith(..) => &["22003", "22015", "22008", "22G03"],
            Expr::Neg(_)
            | Expr::Agg(Agg::Sum | Agg::Avg | Agg::StddevSamp | Agg::StddevPop, ..)
            | Expr::Fold(Agg::Sum | Agg::Avg | Agg::StddevSamp | Agg::StddevPop, ..) => {
                &["22003", "22015", "22G03"]
            }
            Expr::Call(Fun::Left | Fun::Right, _) => &["22011"],
            Expr::Call(Fun::TrimList, _) => &["22G0C"],
            Expr::Call(Fun::TrimOne(_), _) => &["22027"],
            Expr::Call(Fun::Math(_), _) => &["22003", "22012", "2201E", "2201F"],
            Expr::Call(Fun::AbsDuration, _) => &["22015"],
            Expr::Call(Fun::Between | Fun::BetweenMonths | Fun::BetweenSeconds, _) => {
                &["22G14", "22008"]
            }
            Expr::Scalar(_) => &["22000"],
            Expr::Cast(..) => &[
                "22003", "22018", "22G03", "22001", "22004", "22G0B", "22G0C", "22G0X", "22G0Y",
            ],
            Expr::Concat(..) => &["22G0Z"],
            _ => &[],
        };
        out.extend(codes.iter().copied());
    });
}

/// The conjuncts of a predicate.
fn conjuncts<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::And(a, b) = e {
        conjuncts(a, out);
        conjuncts(b, out);
    } else {
        out.push(e);
    }
}

/// The codes of the predicates that an engine may evaluate on a row that
/// another predicate or the pattern drops, and the reference therefore never
/// sees: a planner may order the predicates of a pattern as it likes (TS-20,
/// "Rule rewrites"). A conjunct is not among them when it is the only one
/// that reads the variables of the last `FOR`: it then sees exactly the rows
/// of that `FOR`, and an error on a row that a page does not need is a
/// defect (rmp #523).
pub(crate) fn pushed(q: &Query) -> Codes {
    let mut out = Codes::new();
    // One part of the statement: up to a result.
    let mut late: BTreeSet<&str> = BTreeSet::new();
    let mut filters: Vec<&Expr> = Vec::new();
    let mut owned: Vec<Expr> = Vec::new();
    let close = |filters: &mut Vec<&Expr>, late: &mut BTreeSet<&str>, out: &mut Codes| {
        let reads = |e: &Expr| {
            let mut found = false;
            e.walk(&mut |e| found |= matches!(e, Expr::Var(v) if late.contains(v.as_str())));
            found
        };
        let (own, others): (Vec<&Expr>, Vec<&Expr>) = filters.drain(..).partition(|e| reads(e));
        let alone = own.len() == 1;
        for e in others.iter().chain(own.iter().filter(|_| !alone)) {
            risks(e, out);
        }
        late.clear();
    };
    for c in &q.clauses {
        match c {
            Clause::Match { .. } => {
                // What a pattern joins may be read before it.
                late.clear();
                owned.extend(c.clone().exprs_mut().into_iter().map(|e| e.clone()));
            }
            Clause::For(v, _, _) => {
                late.clear();
                late.insert(v);
            }
            Clause::Let(defs) if !late.is_empty() => {
                late.extend(defs.iter().map(|(v, _)| v.as_str()));
            }
            Clause::Filter(e) => conjuncts(e, &mut filters),
            Clause::Return(_) => close(&mut filters, &mut late, &mut out),
            Clause::Call { body, .. } | Clause::Block(body) | Clause::Braces(body) => {
                late.clear();
                out.extend(pushed(body));
                for c in &mut body.clone().clauses {
                    if let Clause::Filter(e) = c {
                        risks(e, &mut out);
                    }
                }
            }
            _ => {}
        }
    }
    close(&mut filters, &mut late, &mut out);
    for e in &owned {
        risks(e, &mut out);
    }
    // The predicates of the subqueries.
    q.walk(&mut |e| {
        if let Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) = e {
            out.extend(pushed(q));
        }
    });
    out
}

/// rmp #652: a zero that stands for zeros of both signs has either sign; a
/// zero alone has its own.
#[test]
fn a_percentile_takes_either_of_two_equal_zeros() {
    let zeros = [0.0, -0.0].map(Value::Float);
    let set = vec![zeros.to_vec()];
    for cont in [false, true] {
        let Ok(Cell::OneOf(v)) = percentile(cont, 45, set.clone()) else {
            panic!("one zero is asked for");
        };
        assert!(zeros.iter().all(|z| v.iter().any(|x| same(x, z))));
        for z in &zeros {
            let Ok(Cell::Exact(v)) = percentile(cont, 45, vec![vec![z.clone()]]) else {
                panic!("a zero alone is open");
            };
            assert!(same(&v, z));
        }
    }
}

/// rmp #658: between two values of the smallest float lies that float, and
/// nothing much larger.
#[test]
fn a_percentile_of_the_smallest_floats_is_near_them() {
    let least = Value::Float(f64::from_bits(1));
    let got = percentile(true, 10, vec![vec![least.clone()]; 6]).unwrap();
    assert!(matches!(got, Cell::Near(..)), "{got:?}");
    assert!(got.accepts(&least, 1.0));
    assert!(!got.accepts(&Value::Float(1e-300), 1.0));
}

/// rmp #663: the operands of a composite query share the rows before it, and
/// an engine that keeps those meets the error of one that no operand reads.
#[test]
fn an_error_before_a_composite_query_may_be_given() {
    use super::ast::Op;

    let int = |n| Expr::Lit(Value::Int(n), false);
    let result = |e, name: &str| {
        Clause::Return(Return {
            distinct: false,
            items: vec![(e, name.to_owned())],
            group: None,
            having: None,
            select: false,
            page: Page::default(),
        })
    };
    let none = Clause::Order(Page {
        limit: Some(0),
        ..Page::default()
    });
    // `RETURN 1 / by AS y NEXT LIMIT 0 RETURN 1 AS a [INTERSECT LIMIT 0 RETURN 1 AS a]`.
    let ruling = |by, composite| {
        let quotient = Expr::Arith(Op::Div, Box::new(int(1)), Box::new(int(by)));
        let operand = [none.clone(), result(int(1), "a")];
        let mut clauses = vec![result(quotient, "y"), Clause::Next(None)];
        clauses.extend(operand.clone());
        if composite {
            clauses.push(Clause::Op(SetOp::Intersect(false)));
            clauses.extend(operand);
        }
        let mut reference = Reference::new(Graph::default());
        let want = reference.run(&Query { clauses }).unwrap();
        let got = Got::Error(Some("22012"), None);
        want.judge(&got, 1.0, &Codes::new(), false)
    };
    assert!(matches!(ruling(0, true), Ruling::Free(EARLY)));
    assert!(matches!(ruling(1, true), Ruling::Wrong(..)));
    assert!(matches!(ruling(0, false), Ruling::Wrong(..)));
}
