//! The seeded, typed generator of graphs and statements for the query
//! oracles (rmp #467).
//!
//! Every statement is well typed but for the property `m`, whose values
//! have mixed types and are only compared. A statement is *risky* when it
//! may fail on some row (an overflow, a zero divisor). The reference
//! evaluator says which row fails and with which codes.

use std::collections::{BTreeMap, BTreeSet};

use rand::RngExt;
use rand::rngs::ChaCha8Rng;

use super::ast::{
    Agg, Clause, Cmp, Dir, Element, Expr, Form, Fun, Label, Math, NewEnd, Op, Page, Path, Quant,
    Query, RemoveItem, Return, Select, SetItem, SetOp, Side, Sort, Step, Truth, When,
};
use super::eval::{Edge, Graph, Node, list_by_form, pattern_variables};
use super::path::Rules;
use super::typed::{Kind, Type};
use super::value::decimal;
use crate::test_support::r#gen::values::{offset_zoned, point, zoned};
use crate::types::{IsoDuration, Srid, Value, ZonedTime, temporal};

/// The static type of an expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ty {
    Int,
    Float,
    Str,
    Bool,
    Date,
    Local,
    Zoned,
    Time,
    ZonedTime,
    Dur,
    Point,
    Bytes,
    /// A decimal of a small scale.
    Dec,
    /// An integer, of up to 256 bits.
    Big,
    Record(Vec<(String, Ty)>),
    /// The property `m`: a value of any scalar type.
    Mixed,
    List(Box<Ty>),
    Node,
    Edge,
    Path,
    /// A path of which only the length is determined.
    Length,
    /// An element or a path that an expression chose: no pattern can bind
    /// it again.
    Chosen,
}

use Ty::{
    Big, Bool, Bytes, Date, Dec, Dur, Float, Int, Local, Mixed, Point as Pt, Str, Time, Zoned,
};

/// The scalar types.
pub(crate) const SCALARS: [Ty; 13] = [
    Int,
    Float,
    Str,
    Bool,
    Date,
    Local,
    Zoned,
    Time,
    Ty::ZonedTime,
    Dur,
    Pt,
    Bytes,
    Dec,
];

/// The properties of the generated graph. Each is on about 70 % of the
/// elements; `uid` is on every one and unique.
pub(crate) const PROPS: [(&str, Ty, bool); 17] = [
    // name, type, whether its values may overflow or have no order
    ("i", Int, false),
    ("j", Int, true),
    ("f", Float, false),
    ("g", Float, true),
    ("s", Str, false),
    ("b", Bool, false),
    ("d", Date, false),
    ("dt", Local, false),
    ("z", Zoned, false),
    ("t", Time, false),
    ("zt", Ty::ZonedTime, false),
    ("du", Dur, false),
    ("pt", Pt, false),
    ("bs", Bytes, false),
    ("m", Mixed, false),
    ("w", Int, false),
    ("n", Dec, false),
];

pub(crate) const LABELS: [&str; 3] = ["A", "B", "C d`e"];
pub(crate) const TYPES: [&str; 2] = ["R", "S"];

fn pick<'a, T>(rng: &mut ChaCha8Rng, xs: &'a [T]) -> &'a T {
    &xs[rng.random_range(0..xs.len())]
}

fn percent(rng: &mut ChaCha8Rng, p: u32) -> bool {
    rng.random_range(0..100) < p
}

fn parsed(text: &str, date_time: bool) -> Value {
    if date_time {
        temporal::parse_datetime(text).unwrap()
    } else {
        temporal::parse_time(text).unwrap()
    }
}

/// A value of `ty`, of a small domain so that equal values are frequent.
/// `wild` adds the extremes.
pub(crate) fn value(rng: &mut ChaCha8Rng, ty: &Ty, wild: bool) -> Value {
    match ty {
        Int if wild => Value::Int(*pick(
            rng,
            &[
                i64::MIN,
                i64::MIN + 1,
                -1,
                0,
                1,
                2,
                9_007_199_254_740_992,
                9_007_199_254_740_993,
                i64::MAX - 1,
                i64::MAX,
            ],
        )),
        Int => Value::Int(rng.random_range(-3..=3)),
        Dec => {
            // Equal numbers of different scales among them.
            let scale = rng.random_range(0..=2u32);
            let n = *pick(rng, &[-15i128, -10, -1, 0, 1, 10, 15, 20, 100, 125]);
            decimal(&n.into(), scale).unwrap()
        }
        Big => {
            let near = rng.random_range(-1i128..=1);
            let base = *pick(
                rng,
                &[0, 1 << 53, 1 << 63, -1 << 63, 1 << 64, 1 << 100, -1 << 100],
            );
            (base + near).into()
        }
        Ty::Record(fields) => Value::Record(
            (fields.iter())
                .map(|(n, ty)| {
                    let null = percent(rng, 15);
                    let v = if null {
                        Value::Null
                    } else {
                        value(rng, ty, wild)
                    };
                    (n.as_str().into(), v)
                })
                .collect(),
        ),
        Float if wild => Value::Float(*pick(
            rng,
            &[
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                -0.0,
                0.0,
                1.0,
                0.1,
                1e300,
                -1e300,
                9_007_199_254_740_992.0,
                9_223_372_036_854_775_808.0,
                -9_223_372_036_854_775_808.0,
                f64::MIN_POSITIVE,
                5e-324,
            ],
        )),
        // Values that need all 53 bits, small enough that a statement that
        // is not `risky` cannot leave the range of the dates with them.
        Float if percent(rng, 15) => Value::Float(*pick(rng, &[0.1, -1.1, 1.0 / 3.0, 2.7])),
        Float => Value::Float(f64::from(rng.random_range(-6i32..=6)) / 2.0),
        Str => Value::string(pick(
            rng,
            &[
                "",
                "a",
                "b",
                "B",
                "ab",
                " a ",
                "\u{e9}",
                "e\u{301}",
                "\u{df}",
                "\u{212b}",
                "\u{fb01}",
                "\u{10400}",
                "'\\",
                "\u{ffff}",
                "\t\n",
            ],
        )),
        Bool => Value::Bool(rng.random()),
        Date => match parsed(
            pick(
                rng,
                &[
                    "2024-02-29T00:00",
                    "2024-01-31T00:00",
                    "2023-12-31T00:00",
                    "1969-12-31T00:00",
                    "0001-01-01T00:00",
                ],
            ),
            true,
        ) {
            Value::LocalDateTime(d) => Value::Date(d.date()),
            _ => unreachable!(),
        },
        Local => parsed(
            pick(
                rng,
                &[
                    "2024-02-29T23:59:59.999999999",
                    "2024-01-31T00:00:00",
                    "1969-12-31T23:59:59.5",
                    "1970-01-01T00:00:00",
                    "2024-01-31T12:30:15.25",
                ],
            ),
            true,
        ),
        Zoned => match rng.random_range(0..8) {
            0 => offset_zoned("2024-01-31T12:00:00", 3600),
            1 => offset_zoned("2024-01-31T11:00:00", 0),
            2 => zoned("2024-01-31T12:00:00+01:00[Europe/Berlin]"),
            3 => zoned("2024-01-31T11:00:00+00:00[Europe/Lisbon]"),
            // Two hours before clocks go forward, and the repeated hour.
            4 => zoned("2024-03-30T02:30:00+01:00[Europe/Berlin]"),
            5 => zoned("2024-10-27T02:30:00+02:00[Europe/Berlin]"),
            6 => zoned("2024-10-27T02:30:00+01:00[Europe/Berlin]"),
            _ => offset_zoned("1969-12-31T23:59:59.5", -5400),
        },
        Time => parsed(
            pick(
                rng,
                &["00:00", "12:30:15.25", "23:59:59.999999999", "01:00"],
            ),
            false,
        ),
        Ty::ZonedTime => {
            let Value::LocalTime(time) = value(rng, &Time, false) else {
                unreachable!()
            };
            Value::ZonedTime(ZonedTime {
                time,
                offset: *pick(rng, &[0, 3600, -5400]),
            })
        }
        Dur => {
            let (m, d, s, n) = *pick(
                rng,
                &[
                    (0, 0, 0, 0),
                    (1, 0, 0, 0),
                    (0, 30, 0, 0),
                    (0, 1, 0, 0),
                    (0, 0, 86_400, 0),
                    (0, 0, 1, 500_000_000),
                    (0, 0, -1, 500_000_000),
                    (13, -2, 3_600, 1),
                    (-1, 0, 0, 0),
                    (0, 0, 2_629_746, 0),
                ],
            );
            IsoDuration::new(m, d, s, n).unwrap().into()
        }
        Pt => {
            let srid = *pick(
                rng,
                &[
                    Srid::Cartesian2D,
                    Srid::Wgs84_2D,
                    Srid::Cartesian3D,
                    Srid::Wgs84_3D,
                ],
            );
            let n = if matches!(srid, Srid::Cartesian2D | Srid::Wgs84_2D) {
                2
            } else {
                3
            };
            let c: Vec<f64> = (0..n).map(|_| *pick(rng, &[0.0, 1.0, -1.0, 2.5])).collect();
            point(srid, &c)
        }
        Bytes => Value::Bytes(
            pick(rng, &[&b""[..], b"\0", b"\0\0", b"\x01", b"\xff"])
                .to_vec()
                .into(),
        ),
        Mixed => {
            let ty = pick(rng, &SCALARS[..11]).clone();
            value(rng, &ty, wild && matches!(ty, Int | Float))
        }
        Ty::List(ty) => {
            let n = rng.random_range(0..4);
            Value::List(
                (0..n)
                    .map(|_| value(rng, ty, wild))
                    .collect::<Vec<_>>()
                    .into(),
            )
        }
        Ty::Node | Ty::Edge | Ty::Path | Ty::Length | Ty::Chosen => unreachable!("no literal"),
    }
}

/// A graph of at most 8 nodes and 13 edges with self-loops, parallel and
/// opposite edges. Every node and edge has a unique `uid`, which is its
/// identifier here.
pub(crate) fn graph(rng: &mut ChaCha8Rng) -> Graph {
    let mut g = Graph::default();
    let props = |rng: &mut ChaCha8Rng, uid: u64| {
        let mut p = BTreeMap::from([("uid".to_owned(), Value::Int(uid as i64))]);
        for (k, ty, wild) in &PROPS {
            if percent(rng, 70) {
                p.insert((*k).to_owned(), value(rng, ty, *wild || *ty == Mixed));
            }
        }
        if percent(rng, 70) {
            let of = pick(rng, &[Int, Str, Float]).clone();
            p.insert("l".to_owned(), value(rng, &Ty::List(Box::new(of)), false));
        }
        p
    };
    let nodes = rng.random_range(1..=8);
    for id in 0..nodes {
        let labels: BTreeSet<String> = LABELS
            .iter()
            .filter(|_| percent(rng, 45))
            .map(|l| (*l).to_owned())
            .collect();
        let props = props(rng, id);
        g.nodes.insert(id, Node { labels, props });
    }
    for i in 0..rng.random_range(0..=13) {
        let from = rng.random_range(0..nodes);
        let to = if percent(rng, 12) {
            from
        } else {
            rng.random_range(0..nodes)
        };
        let label = (*pick(rng, &TYPES)).to_owned();
        // Above the nodes: one numbering for both.
        let id = 100 + i;
        let props = props(rng, id);
        g.edges.insert(
            id,
            Edge {
                label,
                from,
                to,
                directed: !percent(rng, 10),
                props,
            },
        );
    }
    g
}

/// The generator of one statement.
pub(crate) struct Gen<'a> {
    pub(crate) rng: &'a mut ChaCha8Rng,
    scope: Vec<(String, Ty)>,
    names: u32,
    risky: bool,
    /// How many subqueries deep.
    nested: u32,
    /// Only constructs that Cypher has too.
    shared: bool,
    /// The variables of each edge pattern and of its end nodes.
    links: Vec<[String; 3]>,
    /// The binding tables that the statement defines, with the type of a
    /// row, and its variables of the graph.
    tables: Vec<(String, Ty)>,
    graphs: Vec<String>,
}

/// A generated statement.
#[derive(Debug, Clone)]
pub(crate) struct Statement {
    pub(crate) query: Query,
    /// Whether it may fail on some row.
    pub(crate) risky: bool,
}

fn var(v: &str) -> Expr {
    Expr::Var(v.to_owned())
}

fn prop(v: &str, k: &str) -> Expr {
    Expr::Prop(Box::new(var(v)), k.to_owned())
}

/// The type of a variable defined as `e`.
fn kept(e: &Expr, ty: Ty) -> Ty {
    match ty {
        Ty::Node | Ty::Edge | Ty::Path if !matches!(e, Expr::Var(_)) => Ty::Chosen,
        // The list that a group variable gives is no group variable.
        Ty::List(t) if matches!(*t, Ty::Node | Ty::Edge) => Ty::List(Box::new(Ty::Chosen)),
        ty => ty,
    }
}

fn int(i: i64) -> Expr {
    Expr::Lit(Value::Int(i), false)
}

/// Whether `e` has values of the elements of a group variable.
fn each(e: &Expr) -> bool {
    let mut found = false;
    e.walk(&mut |e| found |= matches!(e, Expr::Each(..)));
    found
}

impl<'a> Gen<'a> {
    pub(crate) fn new(rng: &'a mut ChaCha8Rng) -> Gen<'a> {
        let risky = percent(rng, 12);
        Gen {
            rng,
            scope: Vec::new(),
            names: 0,
            risky,
            nested: 0,
            shared: false,
            links: Vec::new(),
            tables: Vec::new(),
            graphs: Vec::new(),
        }
    }

    /// A statement that reads.
    pub(crate) fn read(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        let query = g.query();
        Statement {
            query,
            risky: g.risky,
        }
    }

    /// [`Gen::read`] in the constructs that Neo4j has too, for the most
    /// part.
    pub(crate) fn read_shared(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        g.shared = true;
        let query = g.query();
        Statement {
            query,
            risky: g.risky,
        }
    }

    /// [`Gen::write`] in the same way.
    pub(crate) fn write_shared(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        g.shared = true;
        let query = g.writing();
        Statement { query, risky: true }
    }

    /// A statement that writes.
    pub(crate) fn write(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        let query = g.writing();
        Statement { query, risky: true }
    }

    /// A result over every three nodes, each row with a string of 600
    /// bytes, so that an operator that holds the rows of a graph of eight
    /// nodes holds more than the smallest quota.
    pub(crate) fn wide(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        g.risky = false;
        let paths = ["n1", "n2", "n3"].map(|v| {
            g.scope.push((v.to_owned(), Ty::Node));
            Path {
                var: None,
                select: None,
                start: Element {
                    var: Some(v.to_owned()),
                    ..Element::default()
                },
                steps: vec![],
                rich: None,
            }
        });
        g.names = 3;
        let mut r = g.result(false);
        // The last item reads `n1`.
        r.group = None;
        let own = Expr::Coalesce(vec![prop("n1", "s"), Expr::Lit(Value::string(""), false)]);
        let pad = Expr::Lit(Value::string(&"x".repeat(600)), true);
        let pad = Expr::Concat(Box::new(own), Box::new(pad));
        r.items.push((pad, "pad".to_owned()));
        Statement {
            query: Query {
                clauses: vec![
                    Clause::Match {
                        optional: false,
                        rules: Rules::default(),
                        paths: paths.into(),
                        cond: None,
                    },
                    Clause::Return(r),
                ],
            },
            risky: false,
        }
    }

    /// A statement over the elements of a list, some of which fail in an
    /// expression, a predicate, a subquery or a written value: the place of
    /// each row is defined, so the rows before the error are too (rmp #523,
    /// #524).
    pub(crate) fn failing(rng: &mut ChaCha8Rng) -> Statement {
        let mut g = Gen::new(rng);
        g.risky = true;
        let mut clauses = Vec::new();
        if g.chance(25) {
            // Every node in a defined order, with its list of numbers.
            let (n, k) = (g.fresh("n"), g.fresh("k"));
            let start = Element {
                var: Some(n.clone()),
                ..Element::default()
            };
            clauses.push(Clause::Match {
                optional: false,
                rules: Rules::default(),
                paths: vec![Path {
                    var: None,
                    select: None,
                    start,
                    steps: vec![],
                    rich: None,
                }],
                cond: None,
            });
            clauses.push(Clause::Let(vec![(k.clone(), prop(&n, "uid"))]));
            clauses.push(Clause::Order(Page {
                keys: vec![Sort::var(&k, g.rng.random())],
                offset: None,
                limit: None,
            }));
            g.scope.push((n, Ty::Node));
            g.scope.push((k, Int));
        }
        // One time in twenty the rows fill more than a batch of the engine
        // (1 024 rows, TS-20).
        let len = if g.chance(5) {
            g.rng.random_range(1_000..1_100)
        } else {
            g.rng.random_range(1..13)
        };
        // Few zeros, so that good rows come before the failing one.
        let zeros = *pick(g.rng, &[0, 5, 15, 40]);
        let mut list: Vec<Value> = (0..len)
            .map(|_| match g.rng.random_range(0..100) {
                x if x < zeros && len < 100 => Value::Int(0),
                98.. => Value::Null,
                _ => Value::Int(g.rng.random_range(1..4)),
            })
            .collect();
        if len >= 100 {
            let at = g.rng.random_range(0..len);
            list[at] = Value::Int(0);
        }
        let x = g.fresh("x");
        clauses.push(Clause::For(
            x.clone(),
            Expr::Lit(Value::List(list.into()), len >= 100 || g.rng.random()),
            None,
        ));
        g.scope.push((x.clone(), Int));
        let mut of = x;
        let parts = 1 + u32::from(g.chance(35));
        for part in 1..=parts {
            for _ in 0..*pick(g.rng, &[0, 0, 1, 1, 2]) {
                let e = g.fragile(&of);
                if g.rng.random() {
                    let v = g.fresh("x");
                    clauses.push(Clause::Let(vec![(v.clone(), e)]));
                    g.scope.push((v.clone(), Int));
                    if g.rng.random() {
                        of = v;
                    }
                } else {
                    let to = int(g.rng.random_range(-1..2));
                    clauses.push(Clause::Filter(Expr::Cmp(
                        g.cmp(),
                        Box::new(e),
                        Box::new(to),
                    )));
                }
            }
            if part == parts && g.chance(12) {
                // The written value fails.
                let (k, e) = ("i".to_owned(), g.fragile(&of));
                let labels = vec![(*pick(g.rng, &LABELS)).to_owned()];
                clauses.push(Clause::Insert(NewEnd::New(labels, vec![(k, e)]), None));
            }
            let (c, d) = (g.fresh("c"), g.fresh("c"));
            let mut items = vec![(g.fragile(&of), c.clone())];
            match g.rng.random_range(0..10) {
                0 => items.push((
                    Expr::Agg(Agg::CountStar, false, Box::new(int(1))),
                    d.clone(),
                )),
                1..=4 => items.push((var(&of), d.clone())),
                _ => {}
            }
            let mut keys = Vec::new();
            if g.chance(10) {
                keys.push(Sort::var(&items[0].1, g.rng.random()));
            }
            let limit = match (g.rng.random_range(0..10), len) {
                (0..4, _) => None,
                (4, 100..) => Some(g.rng.random_range(0..1_100)),
                _ => Some(g.rng.random_range(0..7)),
            };
            let page = Page {
                keys,
                offset: g.chance(12).then(|| g.rng.random_range(0..4)),
                limit,
            };
            g.scope = items.iter().map(|(_, a)| (a.clone(), Int)).collect();
            clauses.push(Clause::Return(Return {
                distinct: g.chance(15),
                items,
                group: None,
                having: None,
                select: false,
                page,
            }));
            of = c;
            if part < parts {
                clauses.push(Clause::Next(None));
            }
        }
        Statement {
            query: Query { clauses },
            risky: true,
        }
    }

    /// An `INT64` expression over the integer variable `x` that fails for
    /// some of its values, or one time in six for none.
    fn fragile(&mut self, x: &str) -> Expr {
        let x = || Box::new(var(x));
        let n = self.rng.random_range(1..4);
        let least = |by: Expr| Expr::Arith(Op::Sub, x(), Box::new(by));
        match self.rng.random_range(0..12) {
            // 22012 for 0, or for n.
            0..=4 => Expr::Arith(Op::Div, Box::new(int(n)), x()),
            5 | 6 => Expr::Arith(Op::Div, Box::new(int(n)), Box::new(least(int(n)))),
            // 22003 for every value of at least 2.
            7 => Expr::Arith(Op::Mul, x(), Box::new(int(i64::MAX / 2 + 1))),
            // 22011 for a value below n.
            8 => {
                let s = Box::new(Expr::Lit(Value::string("ab"), false));
                let left = Expr::Call(Fun::Left, vec![*s, least(int(n))]);
                Expr::Call(Fun::CharLength, vec![left])
            }
            // A subquery that stops at its first row, good or failing.
            9 => {
                let (y, c) = (self.fresh("y"), self.fresh("c"));
                let l = [(); 3].map(|()| int(self.rng.random_range(0..4)));
                let exists = Expr::Exists(Box::new(Query {
                    clauses: vec![
                        Clause::For(y.clone(), Expr::List(l.to_vec()), None),
                        Clause::Return(Return {
                            distinct: false,
                            items: vec![(Expr::Arith(Op::Div, x(), Box::new(var(&y))), c)],
                            group: None,
                            having: None,
                            select: false,
                            page: Page::default(),
                        }),
                    ],
                }));
                Expr::Case(vec![(exists, *x())], Some(Box::new(int(n))))
            }
            _ => Expr::Arith(Op::Add, x(), Box::new(int(n))),
        }
    }

    /// `MATCH` of the nodes of a label by the values that a node of `graph`
    /// has: equalities, which an index answers with a row, and ranges.
    pub(crate) fn seek(rng: &mut ChaCha8Rng, graph: &Graph) -> Statement {
        let mut g = Gen::new(rng);
        g.risky = false;
        let nodes: Vec<&Node> = graph.nodes.values().collect();
        let labelled: Vec<&Node> = (nodes.iter().copied())
            .filter(|n| !n.labels.is_empty())
            .collect();
        let of = *pick(
            g.rng,
            if labelled.is_empty() {
                &nodes
            } else {
                &labelled
            },
        );
        let labels: Vec<&String> = of.labels.iter().collect();
        let label = (!labels.is_empty()).then(|| Label::Is((*pick(g.rng, &labels)).clone()));
        let keys: Vec<&str> = match g.rng.random_range(0..4) {
            0 => vec!["s", "f"],
            1 => vec!["w", "i"],
            _ => vec![pick(g.rng, &PROPS).0],
        };
        let mut tests = Vec::new();
        for k in keys {
            let Some(v) = of.props.get(k) else { continue };
            let ops = [Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge];
            let mut test = |g: &mut Gen<'_>, op| {
                let v = Expr::Lit(v.clone(), g.rng.random());
                tests.push(Expr::Cmp(op, Box::new(prop("n1", k)), Box::new(v)));
            };
            if g.rng.random() {
                test(&mut g, Cmp::Eq);
            } else {
                for _ in 0..g.rng.random_range(1..=2) {
                    let op = *pick(g.rng, &ops);
                    test(&mut g, op);
                }
            }
        }
        let cond = (tests.into_iter()).reduce(|a, b| Expr::And(Box::new(a), Box::new(b)));
        let node = |v: &str, label| Element {
            var: Some(v.to_owned()),
            label,
            ..Element::default()
        };
        let mut items = vec![(prop("n1", "uid"), "c1".to_owned())];
        let mut steps = Vec::new();
        if g.chance(30) {
            let dir = *pick(g.rng, &[Dir::Right, Dir::Left, Dir::Any]);
            let edge = node("e1", None);
            steps.push(Step::Edge(edge, dir, None, node("n2", None)));
            items.push((prop("e1", "uid"), "c2".to_owned()));
        }
        Statement {
            query: Query {
                clauses: vec![
                    Clause::Match {
                        optional: false,
                        rules: Rules::default(),
                        paths: vec![Path {
                            var: None,
                            select: None,
                            start: node("n1", label),
                            steps,
                            rich: None,
                        }],
                        cond,
                    },
                    Clause::Return(Return {
                        distinct: false,
                        items,
                        group: None,
                        having: None,
                        select: false,
                        page: Page::default(),
                    }),
                ],
            },
            risky: false,
        }
    }

    /// `MATCH` of one or two patterns, a predicate over them apart, for the
    /// metamorphic oracles.
    pub(crate) fn pattern_and_predicate(rng: &mut ChaCha8Rng) -> (Clause, Expr, Vec<(String, Ty)>) {
        let mut g = Gen::new(rng);
        g.risky = false;
        let mut c = g.pattern(false);
        if let Clause::Match { cond, .. } = &mut c {
            *cond = None;
        }
        let p = g.expr(&Bool, 3);
        (c, p, g.scope)
    }

    fn chance(&mut self, p: u32) -> bool {
        percent(self.rng, p)
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.names += 1;
        format!("{prefix}{}", self.names)
    }

    fn vars(&self, ty: &Ty) -> Vec<String> {
        self.scope
            .iter()
            .filter(|(_, t)| t == ty)
            .map(|(v, _)| v.clone())
            .collect()
    }

    fn literal(&mut self, ty: &Ty) -> Expr {
        let mut of = ty;
        while let Ty::List(x) = of {
            of = x;
        }
        if matches!(of, Ty::Node | Ty::Edge | Ty::Path | Ty::Length | Ty::Chosen) {
            return Expr::Lit(Value::Null, false);
        }
        let wild = self.risky || self.nested == 100;
        let wild = wild && self.rng.random();
        let v = value(self.rng, ty, wild);
        Expr::Lit(v, percent(self.rng, 25))
    }

    /// An expression of type `ty` that reads a variable, when the scope has
    /// one, else a literal.
    fn leaf(&mut self, ty: &Ty) -> Expr {
        if self.chance(4) && !matches!(ty, Ty::Node | Ty::Edge | Ty::Path) {
            return Expr::Lit(Value::Null, false);
        }
        let mut choices: Vec<Expr> = self.vars(ty).iter().map(|v| var(v)).collect();
        let elements: Vec<String> = [self.vars(&Ty::Node), self.vars(&Ty::Edge)].concat();
        for (v, t) in &self.scope {
            if let Ty::Record(fields) = t {
                let of = fields.iter().filter(|(_, t)| t == ty);
                choices.extend(of.map(|(k, _)| prop(v, k)));
            }
        }
        for v in &elements {
            for (k, t, wild) in &PROPS {
                if t == ty && (!wild || self.risky) {
                    choices.push(prop(v, k));
                }
            }
            if *ty == Int {
                choices.push(prop(v, "uid"));
            }
        }
        if *ty == Ty::Path {
            let (nodes, edges) = (self.vars(&Ty::Node), self.vars(&Ty::Edge));
            let bound = |[a, e, b]: &&[String; 3]| {
                nodes.contains(a) && edges.contains(e) && nodes.contains(b)
            };
            choices
                .extend((self.links.iter().filter(bound)).map(|walk| Expr::PathOf(walk.to_vec())));
        }
        if choices.is_empty() || self.chance(25) {
            if matches!(ty, Ty::Node | Ty::Edge | Ty::Path) {
                return Expr::Lit(Value::Null, false);
            }
            return self.literal(ty);
        }
        pick(self.rng, &choices).clone()
    }

    /// An expression the grammar takes as an operand of a simple `CASE`
    /// (`nonParenthesizedValueExpressionPrimary`).
    fn primary(&mut self, ty: &Ty) -> Expr {
        match self.leaf(ty) {
            Expr::Lit(v @ (Value::Int(_) | Value::Float(_)), _) => Expr::Lit(v, true),
            x if self.chance(10) => Expr::Coalesce(vec![x, self.leaf(ty)]),
            x => x,
        }
    }

    fn sub(&mut self, ty: &Ty, depth: u32) -> Box<Expr> {
        Box::new(self.expr(ty, depth.saturating_sub(1)))
    }

    /// An expression of type `ty`.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn expr(&mut self, ty: &Ty, depth: u32) -> Expr {
        if depth == 0 || self.chance(20) {
            return self.leaf(ty);
        }
        // The forms every type has.
        if !self.shared
            && self.chance(7)
            && let Some(e) = self.cast(ty, depth)
        {
            return e;
        }
        match self.rng.random_range(0..24) {
            4 if !self.shared => return self.definitions(ty, depth),
            0 => {
                let n = self.rng.random_range(1..3);
                let ws = (0..n)
                    .map(|_| (*self.sub(&Bool, depth), *self.sub(ty, depth)))
                    .collect();
                let other = self.chance(70).then(|| self.sub(ty, depth));
                return Expr::Case(ws, other);
            }
            1 => {
                let of = pick(self.rng, &[Int, Str, Float, Date, Mixed]).clone();
                let x = Box::new(self.primary(&of));
                let mut ws = Vec::new();
                for _ in 0..self.rng.random_range(1..3) {
                    let mut tests = Vec::new();
                    for _ in 0..self.rng.random_range(1..3) {
                        tests.push(match self.rng.random_range(0..6) {
                            0 => When::IsNull(self.rng.random()),
                            1 | 2 => When::Cmp(self.cmp(), self.primary(&of)),
                            _ => When::Cmp(Cmp::Eq, self.primary(&of)),
                        });
                    }
                    ws.push((tests, *self.sub(ty, depth)));
                }
                let other = self.chance(70).then(|| self.sub(ty, depth));
                return Expr::Switch(x, ws, other);
            }
            2 => {
                let n = self.rng.random_range(2..4);
                return Expr::Coalesce((0..n).map(|_| *self.sub(ty, depth)).collect());
            }
            3 => return Expr::NullIf(self.sub(ty, depth), self.sub(ty, depth)),
            _ => {}
        }
        match ty {
            Int => self.int(depth),
            Dec => {
                let with = if self.chance(40) { Int } else { Dec };
                let turned = self.rng.random();
                let (a, b) = (self.sub(&Dec, depth), self.sub(&with, depth));
                let (a, b) = if turned { (b, a) } else { (a, b) };
                match self.rng.random_range(0..5) {
                    0 => Expr::Arith(Op::Add, a, b),
                    1 => Expr::Arith(Op::Sub, a, b),
                    2 => Expr::Arith(Op::Mul, a, b),
                    3 => {
                        let x = self.sub(&Dec, depth);
                        let by = self.divisor(&with, depth);
                        Expr::Arith(Op::Div, x, by)
                    }
                    _ => Expr::Neg(self.sub(&Dec, depth)),
                }
            }
            Ty::Record(fields) => {
                let mut out = Vec::new();
                for (n, ty) in fields.clone() {
                    out.push((n, *self.sub(&ty, depth)));
                }
                Expr::Record(out)
            }
            Float if !self.shared && self.chance(25) => self.math(depth),
            Bytes if self.chance(60) => {
                let byte = |g: &mut Self| {
                    let c = *pick(g.rng, &[&b"\0"[..], b"\x01", b"\xff"]);
                    let c = if g.risky && g.chance(10) { b"\0\0" } else { c };
                    Expr::Lit(Value::Bytes(c.to_vec().into()), g.chance(20))
                };
                let mut args = vec![self.leaf(&Bytes)];
                if self.chance(75) {
                    args.insert(0, byte(self));
                }
                Expr::Call(Fun::TrimOne(self.side()), args)
            }
            Float => {
                let with = if self.chance(40) { Int } else { Float };
                match self.rng.random_range(0..5) {
                    0 => Expr::Arith(Op::Add, self.sub(&Float, depth), self.sub(&with, depth)),
                    1 => Expr::Arith(Op::Sub, self.sub(&with, depth), self.sub(&Float, depth)),
                    2 => Expr::Arith(Op::Mul, self.sub(&Float, depth), self.sub(&with, depth)),
                    3 => {
                        let x = self.sub(&Float, depth);
                        Expr::Arith(Op::Div, x, self.divisor(&with, depth))
                    }
                    _ => Expr::Neg(self.sub(&Float, depth)),
                }
            }
            Str if !self.shared && self.chance(20) => {
                let s = *self.sub(&Str, depth);
                let mut set = pick(self.rng, &[" ", "a", "A", "\u{e9}", "b"]).to_string();
                if self.rng.random() {
                    if self.risky && self.chance(10) {
                        set = pick(self.rng, &["", "ab"]).to_string();
                    }
                    let mut args = vec![s];
                    if self.chance(75) {
                        args.insert(0, Expr::Lit(Value::string(&set), self.chance(20)));
                    }
                    return Expr::Call(Fun::TrimOne(self.side()), args);
                }
                let mut args = vec![s];
                if self.chance(75) {
                    set.push_str(pick(self.rng, &["", "b", " c", "aA"]));
                    args.push(Expr::Lit(Value::string(&set), self.chance(20)));
                }
                Expr::Call(Fun::TrimSet(self.side()), args)
            }
            Str => match self.rng.random_range(0..7) {
                0 => Expr::Concat(self.sub(&Str, depth), self.sub(&Str, depth)),
                1 => Expr::Call(Fun::Upper, vec![*self.sub(&Str, depth)]),
                2 => Expr::Call(Fun::Lower, vec![*self.sub(&Str, depth)]),
                3 => Expr::Call(Fun::Trim, vec![*self.sub(&Str, depth)]),
                4 => {
                    let f = self.form();
                    Expr::Call(Fun::Normalize(f), vec![*self.sub(&Str, depth)])
                }
                _ => {
                    let n = if self.risky {
                        *self.sub(&Int, depth)
                    } else {
                        int(self.rng.random_range(0..4))
                    };
                    let f = if self.rng.random() {
                        Fun::Left
                    } else {
                        Fun::Right
                    };
                    Expr::Call(f, vec![*self.sub(&Str, depth), n])
                }
            },
            Bool => self.predicate(depth),
            Date | Local | Zoned | Time | Ty::ZonedTime => {
                let d = Box::new(self.duration(depth));
                let op = if self.rng.random() { Op::Add } else { Op::Sub };
                Expr::Arith(op, self.sub(ty, depth), d)
            }
            Dur => self.duration(depth),
            Ty::List(of) if **of == Int && !self.groups().is_empty() && self.chance(25) => {
                self.each()
            }
            Ty::List(of) if **of == Str && !self.groups().is_empty() && self.chance(25) => {
                self.each_text(depth)
            }
            Ty::List(of) => match self.rng.random_range(0..4) {
                0 => {
                    let (a, mut b) = (self.sub(ty, depth), self.sub(ty, depth));
                    // `||` of the elements of a group takes one group (TS-20).
                    if (each(&a) || each(&b)) && !list_by_form(&a) && !list_by_form(&b) {
                        *b = Expr::List(vec![*self.sub(of, depth)]);
                    }
                    Expr::Concat(a, b)
                }
                1 => {
                    let n = if self.risky {
                        self.rng.random_range(-1..3)
                    } else {
                        0
                    };
                    Expr::Call(Fun::TrimList, vec![*self.sub(ty, depth), int(n)])
                }
                _ => {
                    let n = self.rng.random_range(0..4);
                    Expr::List((0..n).map(|_| *self.sub(of, depth)).collect())
                }
            },
            _ => self.leaf(ty),
        }
    }

    fn side(&mut self) -> Side {
        *pick(self.rng, &[Side::Leading, Side::Trailing, Side::Both])
    }

    /// A numeric function that gives a FLOAT64; one with an argument that it
    /// excludes only where the statement may fail.
    fn math(&mut self, depth: u32) -> Expr {
        use Math::{
            Abs, Acos, Asin, Atan, Ceil, Cos, Cosh, Cot, Degrees, Exp, Floor, Ln, Log, Log10, Mod,
            Power, Radians, Sin, Sinh, Sqrt, Tan, Tanh,
        };
        const ANY: [Math; 17] = [
            Abs, Floor, Ceil, Abs, Floor, Ceil, Exp, Sin, Cos, Tan, Cot, Sinh, Cosh, Tanh, Asin,
            Acos, Atan,
        ];
        let of = if self.chance(25) { Int } else { Float };
        let positive = |g: &mut Self| match g.risky && g.chance(50) {
            true => *g.sub(&of, depth),
            false => {
                let x = *pick(g.rng, &[0.5, 1.0, 2.0, 10.0, 1e10]);
                Expr::Lit(Value::Float(x), g.chance(20))
            }
        };
        let (m, args) = match self.rng.random_range(0..10) {
            0 => (*pick(self.rng, &[Ln, Log10, Sqrt]), vec![positive(self)]),
            1 => {
                let base = *pick(self.rng, &[2.0, 10.0, 0.5]);
                let base = Expr::Lit(Value::Float(base), false);
                (Log, vec![base, positive(self)])
            }
            2 => {
                let to = *pick(self.rng, &[2.0, 0.5, -1.0, 3.0]);
                (
                    Power,
                    vec![positive(self), Expr::Lit(Value::Float(to), false)],
                )
            }
            3 => {
                let x = *self.sub(&Float, depth);
                (Mod, vec![x, *self.divisor(&Float, depth)])
            }
            4 => {
                let m = *pick(self.rng, &[Degrees, Radians]);
                (m, vec![*self.sub(&of, depth)])
            }
            _ => (*pick(self.rng, &ANY), vec![*self.sub(&of, depth)]),
        };
        let x = Expr::Call(Fun::Math(m), args);
        // An integer stays one.
        match (m, of) {
            (Abs | Floor | Ceil, Int) => Expr::Arith(
                Op::Mul,
                Box::new(x),
                Box::new(Expr::Lit(Value::Float(1.0), false)),
            ),
            _ => x,
        }
    }

    /// A predicate over elements and paths, `None` without the variables.
    fn of_elements(&mut self) -> Option<Expr> {
        let (nodes, edges) = (self.vars(&Ty::Node), self.vars(&Ty::Edge));
        let one = |g: &mut Self, of: &[String]| (!of.is_empty()).then(|| var(pick(g.rng, of)));
        let of = if self.rng.random() { &nodes } else { &edges };
        let not = self.chance(30);
        Some(match self.rng.random_range(0..9) {
            0 => Expr::Call(Fun::Directed(not), vec![one(self, &edges)?]),
            1 | 2 => {
                let f = match self.rng.random() {
                    true => Fun::SourceOf(not),
                    false => Fun::DestinationOf(not),
                };
                Expr::Call(f, vec![one(self, &nodes)?, one(self, &edges)?])
            }
            3 | 4 => {
                let f = *pick(self.rng, &[Fun::AllDifferent, Fun::Same, Fun::SameId]);
                let n = match f {
                    Fun::SameId => 2,
                    _ => self.rng.random_range(2..4),
                };
                let args: Option<Vec<Expr>> = (0..n).map(|_| one(self, of)).collect();
                Expr::Call(f, args?)
            }
            5 | 6 => {
                let names: &[&str] = if *of == nodes { &LABELS } else { &TYPES };
                let x = one(self, of)?;
                Expr::IsLabeled(Box::new(x), not, self.label(names, 1))
            }
            7 => {
                let k = pick(self.rng, &PROPS).0;
                Expr::HasProperty(Box::new(one(self, of)?), k.to_owned())
            }
            _ => {
                let paths = self.vars(&Ty::Path);
                let op = if not { Cmp::Ne } else { Cmp::Eq };
                Expr::Cmp(
                    op,
                    Box::new(one(self, &paths)?),
                    Box::new(one(self, &paths)?),
                )
            }
        })
    }

    fn divisor(&mut self, ty: &Ty, depth: u32) -> Box<Expr> {
        if self.risky {
            return self.sub(ty, depth);
        }
        let i = *pick(self.rng, &[-2i64, 1, 2, 4]);
        Box::new(Expr::Lit(
            if *ty == Int {
                Value::Int(i)
            } else if *ty == Dec {
                decimal(&(i * 5).into(), 1).unwrap()
            } else {
                Value::Float(i as f64)
            },
            false,
        ))
    }

    /// `LET … IN … END`.
    fn definitions(&mut self, ty: &Ty, depth: u32) -> Expr {
        let mut defs = Vec::new();
        let mut new = Vec::new();
        for _ in 0..self.rng.random_range(1..3) {
            let of = self.any_type();
            let e = *self.sub(&of, depth);
            let v = self.fresh("l");
            new.push((v.clone(), kept(&e, of)));
            defs.push((v, e));
        }
        let scope = self.scope.clone();
        self.scope.extend(new);
        let x = self.sub(ty, depth);
        self.scope = scope;
        Expr::Let(defs, x)
    }

    /// A conversion to a value of `ty`; one that can fail only where the
    /// statement may.
    fn cast(&mut self, ty: &Ty, depth: u32) -> Option<Expr> {
        let risky = self.risky;
        let number = |g: &mut Self| {
            let text = *pick(
                g.rng,
                &[
                    "42",
                    " -7 ",
                    "1.5",
                    "-2.5",
                    "+3",
                    "1e2",
                    "12345678901234567890",
                    "x",
                    "",
                ],
            );
            Box::new(Expr::Lit(Value::string(text), g.rng.random()))
        };
        // A numeric function of a FLOAT64 may give NaN, which has no exact
        // value: an engine that casts a row the answer does not need fails.
        let float = |g: &mut Self| match risky {
            true => g.sub(&Float, depth),
            false => Box::new(g.literal(&Float)),
        };
        let (x, to) = match ty {
            Int => {
                let bits = *pick(self.rng, &[8, 16, 32, 64, 128, 256]);
                let to = match self.rng.random_range(0..4) {
                    0 if risky => Kind::Digits(1),
                    1 if risky => Kind::Int(false, bits),
                    _ => Kind::Int(true, if risky { bits } else { 64 }),
                };
                match self.rng.random_range(0..4) {
                    0 if risky => (number(self), to),
                    0 | 1 => (self.sub(&Int, depth), to),
                    2 => (float(self), to),
                    _ => (self.sub(&Dec, depth), to),
                }
            }
            Dec => {
                let of = pick(self.rng, &[Int, Dec, Float]).clone();
                let to = match self.rng.random_range(0..3) {
                    0 if risky => Kind::Decimal(3, 1),
                    1 => Kind::Decimal(38, 0),
                    _ => Kind::Decimal(30, 2),
                };
                match risky && self.chance(25) {
                    true => (number(self), to),
                    false if of == Float => (float(self), to),
                    false => (self.sub(&of, depth), to),
                }
            }
            Float => match risky && self.chance(25) {
                true => (number(self), Kind::Float(64)),
                false => {
                    let of = pick(self.rng, &[Int, Dec]).clone();
                    (self.sub(&of, depth), Kind::Float(64))
                }
            },
            Str => {
                let of = pick(self.rng, &[Int, Dec, Bool, Date, Local, Time, Str]).clone();
                let to = match self.rng.random_range(0..3) {
                    0 if risky => Kind::Str(0, Some(2)),
                    1 => Kind::Str(3, None),
                    _ => Kind::Str(0, None),
                };
                (self.sub(&of, depth), to)
            }
            Bool if risky => {
                let text = *pick(self.rng, &["true", " FALSE ", "True", "no"]);
                (Box::new(Expr::Lit(Value::string(text), false)), Kind::Bool)
            }
            Date => {
                let of = pick(self.rng, &[Local, Zoned]).clone();
                (self.sub(&of, depth), Kind::Date)
            }
            Local => {
                let of = pick(self.rng, &[Date, Zoned]).clone();
                (self.sub(&of, depth), Kind::LocalDateTime)
            }
            Time => {
                let of = pick(self.rng, &[Local, Zoned, Ty::ZonedTime]).clone();
                (self.sub(&of, depth), Kind::LocalTime)
            }
            Ty::List(of) if **of == Str => {
                let list = Ty::List(Box::new(Int));
                let to = Kind::List(Box::new(Kind::Str(0, None).into()), None);
                (self.sub(&list, depth), to)
            }
            Ty::Record(fields) => {
                let mut to = Vec::new();
                for (n, ty) in fields {
                    to.push((n.clone(), Self::declared(ty)?.into()));
                }
                (self.sub(ty, depth), Kind::Record(to))
            }
            _ => return None,
        };
        let not_null = risky && self.chance(20);
        Some(Expr::Cast(x, Type { kind: to, not_null }))
    }

    /// The type that `ty` is declared as.
    fn declared(ty: &Ty) -> Option<Kind> {
        Some(match ty {
            Int => Kind::Int(true, 64),
            Big => Kind::Int(true, 256),
            Float => Kind::Float(64),
            Dec => Kind::Decimal(38, 6),
            Str => Kind::Str(0, None),
            Bool => Kind::Bool,
            Date => Kind::Date,
            Local => Kind::LocalDateTime,
            Zoned => Kind::ZonedDateTime,
            Time => Kind::LocalTime,
            Ty::ZonedTime => Kind::ZonedTime,
            Dur => Kind::Duration,
            Ty::Node => Kind::Node,
            Ty::Edge => Kind::Edge,
            Ty::Path => Kind::Path,
            Ty::List(t) => Kind::List(Box::new(Self::declared(t)?.into()), None),
            Ty::Record(fs) => {
                let mut out = Vec::new();
                for (n, t) in fs {
                    out.push((n.clone(), Self::declared(t)?.into()));
                }
                Kind::Record(out)
            }
            Mixed => Kind::Any,
            _ => return None,
        })
    }

    /// `x IS [NOT] TYPED t`, where `t` is near the type of `x`.
    fn typed(&mut self, depth: u32) -> Expr {
        let ty = match self.rng.random_range(0..5) {
            0 => Mixed,
            // The integers have the most types.
            1 => Int,
            _ => self.any_type(),
        };
        let x = self.sub(&ty, depth);
        let bits = *pick(self.rng, &[8, 16, 32, 64, 128, 256, 256]);
        let near = |g: &mut Self| match (&ty, g.rng.random_range(0..4)) {
            (Int | Big, 0) => Kind::Int(g.rng.random(), bits),
            (Int | Big, 1) => Kind::Digits(g.rng.random_range(1..4)),
            (Int | Big | Dec, 2) => {
                Kind::Decimal(g.rng.random_range(2..5), g.rng.random_range(0..3))
            }
            (Float, 0 | 1) => Kind::Float(*pick(g.rng, &[16, 32, 64])),
            (Str, 0) => Kind::Str(0, Some(g.rng.random_range(1..3))),
            (Str, 1) => Kind::Str(1, Some(2)),
            (Ty::List(t), 0) => {
                let t = Self::declared(t).unwrap_or(Kind::Any);
                let not_null = g.rng.random();
                Kind::List(
                    Box::new(Type { kind: t, not_null }),
                    Some(g.rng.random_range(1..3)),
                )
            }
            (_, 3) => {
                let of = pick(g.rng, &SCALARS).clone();
                Self::declared(&of).unwrap_or(Kind::Any)
            }
            _ => Self::declared(&ty).unwrap_or(Kind::Any),
        };
        let mut kind = near(self);
        if self.chance(15) {
            kind = Kind::Union(vec![
                Kind::Bool.into(),
                Kind::Str(0, None).into(),
                Kind::Date.into(),
            ]);
        }
        let not_null = !matches!(kind, Kind::Union(_)) && self.chance(30);
        Expr::IsTyped(x, self.chance(30), Type { kind, not_null })
    }

    fn form(&mut self) -> Form {
        *pick(self.rng, &[Form::Nfc, Form::Nfd, Form::Nfkc, Form::Nfkd])
    }

    fn cmp(&mut self) -> Cmp {
        *pick(
            self.rng,
            &[Cmp::Eq, Cmp::Ne, Cmp::Lt, Cmp::Le, Cmp::Gt, Cmp::Ge],
        )
    }

    fn int(&mut self, depth: u32) -> Expr {
        match self.rng.random_range(0..12) {
            0 => Expr::Arith(Op::Add, self.sub(&Int, depth), self.sub(&Int, depth)),
            1 => Expr::Arith(Op::Sub, self.sub(&Int, depth), self.sub(&Int, depth)),
            2 => Expr::Arith(Op::Mul, self.sub(&Int, depth), self.sub(&Int, depth)),
            3 => {
                let x = self.sub(&Int, depth);
                Expr::Arith(Op::Div, x, self.divisor(&Int, depth))
            }
            4 => Expr::Neg(self.sub(&Int, depth)),
            5 => Expr::Call(Fun::CharLength, vec![*self.sub(&Str, depth)]),
            6 => {
                let paths = [self.vars(&Ty::Path), self.vars(&Ty::Length)].concat();
                if paths.is_empty() {
                    return self.leaf(&Int);
                }
                Expr::Call(Fun::PathLength, vec![var(pick(self.rng, &paths))])
            }
            8 if self.chance(50) && !self.groups().is_empty() => {
                self.fold().unwrap_or_else(|| self.leaf(&Int))
            }
            7 | 8 if self.chance(35) => self.cardinality(depth),
            7 | 8 => {
                let f = if self.rng.random() {
                    Fun::Size
                } else {
                    Fun::Cardinality
                };
                let mut groups = self.vars(&Ty::List(Box::new(Ty::Edge)));
                groups.extend(self.vars(&Ty::List(Box::new(Ty::Node))));
                let x = if !groups.is_empty() && self.chance(70) {
                    var(pick(self.rng, &groups))
                } else {
                    self.list(depth)
                };
                Expr::Call(f, vec![x])
            }
            9 | 10 => {
                let (ty, names): (Ty, &[&str]) = match self.rng.random_range(0..6) {
                    0 => (
                        Date,
                        &["year", "quarter", "month", "day", "ordinalDay", "dayOfWeek"],
                    ),
                    1 => (
                        Local,
                        &[
                            "year",
                            "month",
                            "day",
                            "hour",
                            "minute",
                            "second",
                            "nanosecond",
                        ],
                    ),
                    2 => (
                        Zoned,
                        &[
                            "year",
                            "day",
                            "hour",
                            "offsetSeconds",
                            "epochSeconds",
                            "millisecond",
                        ],
                    ),
                    3 => (
                        Time,
                        &["hour", "minute", "second", "millisecond", "nanosecond"],
                    ),
                    4 => (Ty::ZonedTime, &["hour", "offsetSeconds", "minute"]),
                    _ => (
                        Dur,
                        &[
                            "years",
                            "quarters",
                            "months",
                            "weeks",
                            "days",
                            "hours",
                            "minutes",
                            "seconds",
                            "monthsOfYear",
                            "daysOfWeek",
                            "minutesOfHour",
                            "secondsOfMinute",
                            "nanosecondsOfSecond",
                        ],
                    ),
                };
                // A component of a NULL literal has no type to read from.
                match self.leaf(&ty) {
                    Expr::Lit(..) => self.leaf(&Int),
                    x => Expr::Prop(Box::new(x), (*pick(self.rng, names)).to_owned()),
                }
            }
            _ => self.scalar_query(),
        }
    }

    /// The group variables in scope: no other variable holds a list of
    /// elements.
    fn groups(&self) -> Vec<String> {
        let mut out = self.vars(&Ty::List(Box::new(Ty::Edge)));
        out.extend(self.vars(&Ty::List(Box::new(Ty::Node))));
        out
    }

    /// An `INT64` aggregate over the elements of a group variable, if there
    /// is one.
    fn fold(&mut self) -> Option<Expr> {
        let groups = self.groups();
        if groups.is_empty() {
            return None;
        }
        let v = pick(self.rng, &groups).clone();
        let kind = *pick(self.rng, &[Agg::Sum, Agg::Count, Agg::Min, Agg::Max]);
        let mut x = prop(&v, pick(self.rng, &["i", "w", "uid"]));
        if self.chance(25) {
            x = Expr::Arith(Op::Add, Box::new(x), Box::new(prop(&v, "i")));
        }
        Some(Expr::Fold(kind, self.chance(25), vec![v], Box::new(x)))
    }

    /// The integers of the elements of a group variable (GQ17).
    fn each(&mut self) -> Expr {
        let groups = self.groups();
        let v = pick(self.rng, &groups).clone();
        let mut x = prop(&v, pick(self.rng, &["w", "uid"]));
        if self.chance(50) {
            let op = *pick(self.rng, &[Op::Add, Op::Sub, Op::Mul]);
            let other = match self.chance(50) {
                true => prop(&v, "uid"),
                false => int(self.rng.random_range(-3..=3)),
            };
            x = Expr::Arith(op, Box::new(x), Box::new(other));
        }
        Expr::Each(v, Box::new(x))
    }

    /// The strings of the elements of a group variable, joined with the same
    /// string for each or with another one of the element.
    fn each_text(&mut self, depth: u32) -> Expr {
        let groups = self.groups();
        let v = pick(self.rng, &groups).clone();
        let text = |v: &str| Box::new(Expr::Each(v.to_owned(), Box::new(prop(v, "s"))));
        let own = text(&v);
        match self.rng.random_range(0..4) {
            0 => *own,
            1 => Expr::Concat(own, text(&v)),
            2 => Expr::Concat(own, self.sub(&Str, depth)),
            _ => Expr::Concat(self.sub(&Str, depth), own),
        }
    }

    fn list(&mut self, depth: u32) -> Expr {
        let of = pick(self.rng, &[Int, Str, Float]).clone();
        let elements = [self.vars(&Ty::Node), self.vars(&Ty::Edge)].concat();
        if !elements.is_empty() && self.chance(30) {
            return prop(pick(self.rng, &elements), "l");
        }
        self.expr(&Ty::List(Box::new(of)), depth.saturating_sub(1).max(1))
    }

    fn duration(&mut self, depth: u32) -> Expr {
        if depth == 0 {
            return self.leaf(&Dur);
        }
        match self.rng.random_range(0..8) {
            0 => Expr::Arith(Op::Add, self.sub(&Dur, depth), self.sub(&Dur, depth)),
            1 => Expr::Arith(Op::Sub, self.sub(&Dur, depth), self.sub(&Dur, depth)),
            2 => Expr::Arith(Op::Mul, self.sub(&Dur, depth), Box::new(self.leaf(&Int))),
            3 => {
                let ty = if self.rng.random() { Int } else { Float };
                let x = self.sub(&Dur, depth);
                Expr::Arith(Op::Div, x, self.divisor(&ty, depth))
            }
            4 => {
                let ty = pick(self.rng, &[Date, Local, Zoned, Time, Ty::ZonedTime]).clone();
                let f = match self.rng.random_range(0..4) {
                    0 if !matches!(ty, Time | Ty::ZonedTime) => Fun::BetweenMonths,
                    1 => Fun::BetweenSeconds,
                    _ => Fun::Between,
                };
                Expr::Call(f, vec![*self.sub(&ty, depth), *self.sub(&ty, depth)])
            }
            5 => Expr::Call(Fun::AbsDuration, vec![*self.sub(&Dur, depth)]),
            6 => {
                // A variable may hold what `math` made, as large as 1e30,
                // and a planner may compute the product on a row that the
                // rest of the pattern drops (rmp #652).
                let by = match self.risky {
                    true => self.leaf(&Float),
                    false => self.literal(&Float),
                };
                Expr::Arith(Op::Mul, self.sub(&Dur, depth), Box::new(by))
            }
            _ => self.leaf(&Dur),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn predicate(&mut self, depth: u32) -> Expr {
        if !self.shared
            && self.chance(12)
            && let Some(e) = self.of_elements()
        {
            return e;
        }
        if !self.shared && self.chance(8) {
            return self.typed(depth);
        }
        if !self.shared && self.chance(5) {
            let ty = Self::record();
            let op = if self.rng.random() { Cmp::Eq } else { Cmp::Ne };
            return Expr::Cmp(op, self.sub(&ty, depth), self.sub(&ty, depth));
        }
        if !self.shared && self.chance(5) {
            // Numbers of every type and size against each other.
            let types = [Int, Float, Dec, Big, Big];
            let [a, b] = [(); 2].map(|()| pick(self.rng, &types).clone());
            return Expr::Cmp(self.cmp(), Box::new(self.leaf(&a)), Box::new(self.leaf(&b)));
        }
        match self.rng.random_range(0..21) {
            20 => Expr::Call(
                Fun::Xor,
                vec![*self.sub(&Bool, depth), *self.sub(&Bool, depth)],
            ),
            0 | 1 => Expr::And(self.sub(&Bool, depth), self.sub(&Bool, depth)),
            2 | 3 => Expr::Or(self.sub(&Bool, depth), self.sub(&Bool, depth)),
            4 => Expr::Not(self.sub(&Bool, depth)),
            5 => {
                let t = *pick(self.rng, &[Truth::True, Truth::False, Truth::Unknown]);
                Expr::IsTruth(self.sub(&Bool, depth), self.rng.random(), t)
            }
            6 => {
                let ty = self.scalar();
                Expr::IsNull(self.sub(&ty, depth), self.rng.random())
            }
            7 => {
                let f = self.form();
                Expr::IsNormalized(self.sub(&Str, depth), self.rng.random(), f)
            }
            8 if self.nested < 2 => self.exists(),
            9 => {
                // Elements compare by identity.
                let ty = if self.rng.random() {
                    Ty::Node
                } else {
                    Ty::Edge
                };
                let xs = self.vars(&ty);
                if xs.len() < 2 {
                    return self.leaf(&Bool);
                }
                let (a, b) = (pick(self.rng, &xs).clone(), pick(self.rng, &xs).clone());
                let op = if self.rng.random() { Cmp::Eq } else { Cmp::Ne };
                Expr::Cmp(op, Box::new(var(&a)), Box::new(var(&b)))
            }
            10 | 11 => {
                // Lists, with NULL elements and nested lists.
                let of = pick(self.rng, &[Int, Str, Float]).clone();
                let ty = Ty::List(Box::new(of));
                Expr::Cmp(self.cmp(), self.sub(&ty, depth), self.sub(&ty, depth))
            }
            12 => {
                // The values of `m`, `j` and `g` against each other and
                // against literals of every type, extremes included.
                let elements = [self.vars(&Ty::Node), self.vars(&Ty::Edge)].concat();
                if elements.is_empty() {
                    return self.leaf(&Bool);
                }
                let k = *pick(self.rng, &["m", "j", "g"]);
                let x = prop(pick(self.rng, &elements), k);
                let y = if self.rng.random() {
                    prop(
                        pick(self.rng, &elements),
                        pick(self.rng, &["m", "j", "g", "i", "f"]),
                    )
                } else {
                    let ty = pick(self.rng, &[Mixed, Int, Float]).clone();
                    let v = value(self.rng, &ty, true);
                    Expr::Lit(v, percent(self.rng, 50))
                };
                Expr::Cmp(self.cmp(), Box::new(x), Box::new(y))
            }
            _ => {
                let ty = self.scalar();
                // Mixed numeric comparisons.
                let with = match ty {
                    Int if self.chance(30) => Float,
                    Dec if self.chance(50) => pick(self.rng, &[Int, Float]).clone(),
                    _ => ty.clone(),
                };
                Expr::Cmp(self.cmp(), self.sub(&ty, depth), self.sub(&with, depth))
            }
        }
    }

    fn exists(&mut self) -> Expr {
        let scope = self.scope.clone();
        self.nested += 1;
        let mut clauses = vec![self.pattern(true)];
        if self.chance(25) {
            clauses.push(self.pattern(true));
        }
        self.nested -= 1;
        self.scope = scope;
        Expr::Exists(Box::new(Query { clauses }))
    }

    /// `CARDINALITY` of a path, a record or a binding table (rmp #496).
    fn cardinality(&mut self, depth: u32) -> Expr {
        let paths = [self.vars(&Ty::Path), self.vars(&Ty::Length)].concat();
        if !paths.is_empty() && self.chance(50) {
            let path = var(pick(self.rng, &paths));
            return Expr::Call(Fun::PathCardinality, vec![path]);
        }
        if self.nested >= 2 || self.rng.random() {
            let fields = (0..self.rng.random_range(1..5))
                .map(|i| (format!("f{i}"), pick(self.rng, &[Int, Str]).clone()));
            let ty = Ty::Record(fields.collect());
            return Expr::Call(Fun::Fields, vec![*self.sub(&ty, depth)]);
        }
        let scope = self.scope.clone();
        self.nested += 1;
        let c = self.pattern(true);
        let alias = self.fresh("c");
        let ty = pick(self.rng, &[Int, Str]).clone();
        let item = self.leaf(&ty);
        let distinct = self.rng.random();
        self.nested -= 1;
        self.scope = scope;
        Expr::Rows(Box::new(Query {
            clauses: vec![
                c,
                Clause::Return(Return {
                    distinct,
                    items: vec![(item, alias)],
                    group: None,
                    having: None,
                    select: false,
                    page: Page::default(),
                }),
            ],
        }))
    }

    /// `VALUE { … }` of at most one row.
    fn scalar_query(&mut self) -> Expr {
        if self.nested >= 2 {
            return self.leaf(&Int);
        }
        let scope = self.scope.clone();
        self.nested += 1;
        let c = self.pattern(true);
        let alias = self.fresh("c");
        let nodes: Vec<String> = self
            .vars(&Ty::Node)
            .into_iter()
            .filter(|v| !scope.iter().any(|(s, _)| s == v))
            .collect();
        let (item, page) = if nodes.is_empty() || self.rng.random() {
            let kind = *pick(self.rng, &[Agg::CountStar, Agg::Count, Agg::Max, Agg::Min]);
            let x = if kind == Agg::CountStar {
                int(1)
            } else {
                self.leaf(&Int)
            };
            (Expr::Agg(kind, false, Box::new(x)), Page::default())
        } else {
            (
                prop(pick(self.rng, &nodes), "uid"),
                Page {
                    keys: vec![Sort::var(&alias, self.rng.random())],
                    offset: None,
                    limit: Some(1),
                },
            )
        };
        self.nested -= 1;
        self.scope = scope;
        Expr::Scalar(Box::new(Query {
            clauses: vec![
                c,
                Clause::Return(Return {
                    distinct: false,
                    items: vec![(item, alias)],
                    group: None,
                    having: None,
                    select: false,
                    page,
                }),
            ],
        }))
    }

    // Patterns.

    fn label(&mut self, names: &[&str], depth: u32) -> Label {
        if depth == 0 || self.chance(55) {
            return match self.chance(8) {
                true => Label::Any,
                false => Label::Is((*pick(self.rng, names)).to_owned()),
            };
        }
        let mut sub = || Box::new(self.label(names, depth - 1));
        let (a, b) = (sub(), sub());
        match self.rng.random_range(0..3) {
            0 => Label::Not(a),
            1 => Label::And(a, b),
            _ => Label::Or(a, b),
        }
    }

    /// The label and the condition of an element with the variable `v` of
    /// type `ty`.
    fn element(&mut self, name: Option<String>, ty: &Ty, plain: bool) -> Element {
        let node = *ty == Ty::Node;
        let mut e = Element {
            var: name.clone(),
            ..Element::default()
        };
        if self.chance(if node { 40 } else { 45 }) {
            e.label = Some(if node {
                self.label(&LABELS, 2)
            } else {
                self.label(&TYPES, 1)
            });
        }
        if plain {
            return e;
        }
        if self.chance(15) {
            let n = self.rng.random_range(1..3);
            for _ in 0..n {
                let (k, ty) = pick(
                    self.rng,
                    &[
                        ("i", Int),
                        ("s", Str),
                        ("b", Bool),
                        ("f", Float),
                        ("uid", Int),
                    ],
                )
                .clone();
                if !e.props.iter().any(|(x, _)| x == k) {
                    let x = self.leaf(&ty);
                    e.props.push((k.to_owned(), x));
                }
            }
        } else if let Some(v) = name
            && self.chance(12)
        {
            // The element's own variable is in scope of its condition.
            let had = self.scope.clone();
            if !had.iter().any(|(s, _)| *s == v) {
                self.scope.push((v, ty.clone()));
            }
            let nested = std::mem::replace(&mut self.nested, 2);
            e.cond = Some(self.expr(&Bool, 1));
            self.nested = nested;
            self.scope = had;
        }
        e
    }

    /// The node of a pattern: a bound one, or a new one with or without a
    /// variable. `new` collects the variables the pattern binds: they are
    /// in scope only after it.
    fn node(&mut self, new: &mut Vec<(String, Ty)>, reuse: u32) -> Element {
        let mut bound = self.vars(&Ty::Node);
        bound.extend(
            new.iter()
                .filter(|(_, t)| *t == Ty::Node)
                .map(|(v, _)| v.clone()),
        );
        if !bound.is_empty() && self.chance(reuse) {
            let v = pick(self.rng, &bound).clone();
            let plain = self.chance(80);
            return self.element(Some(v), &Ty::Node, plain);
        }
        let name = self.chance(80).then(|| self.fresh("n"));
        let e = self.element(name.clone(), &Ty::Node, false);
        new.extend(name.map(|n| (n, Ty::Node)));
        e
    }

    fn dir(&mut self) -> Dir {
        *pick(
            self.rng,
            &[
                Dir::Right,
                Dir::Right,
                Dir::Right,
                Dir::Left,
                Dir::Left,
                Dir::Any,
                Dir::Either,
            ],
        )
    }

    fn quant(&mut self) -> Quant {
        let (min, max) = *pick(
            self.rng,
            &[
                (0, Some(1)),
                (0, Some(2)),
                (1, Some(2)),
                (2, Some(2)),
                (1, Some(3)),
                (2, Some(3)),
                (0, None),
                (1, None),
                (2, None),
            ],
        );
        Quant { min, max }
    }

    fn step(&mut self, new: &mut Vec<(String, Ty)>, quantified: bool, reuse: u32) -> Step {
        let list = |ty: Ty| Ty::List(Box::new(ty));
        if !quantified {
            let name = self.chance(60).then(|| self.fresh("e"));
            let e = self.element(name.clone(), &Ty::Edge, false);
            let d = self.dir();
            let n = self.node(new, reuse);
            new.extend(name.map(|n| (n, Ty::Edge)));
            return Step::Edge(e, d, None, n);
        }
        let q = self.quant();
        if self.chance(60) {
            let name = self.chance(60).then(|| self.fresh("g"));
            let e = self.element(name.clone(), &Ty::Edge, false);
            let d = self.dir();
            let n = self.node(new, reuse);
            new.extend(name.map(|n| (n, list(Ty::Edge))));
            return Step::Edge(e, d, Some(q), n);
        }
        let mut inside = |g: &mut Self, prefix: &str, ty: &Ty| {
            let name = g.chance(50).then(|| g.fresh(prefix));
            let e = g.element(name.clone(), ty, false);
            new.extend(name.map(|n| (n, list(ty.clone()))));
            e
        };
        let first = inside(self, "h", &Ty::Node);
        let mut hops = Vec::new();
        for _ in 0..self.rng.random_range(1..3) {
            let e = inside(self, "g", &Ty::Edge);
            let d = self.dir();
            hops.push((e, d, inside(self, "h", &Ty::Node)));
        }
        let n = self.node(new, reuse);
        Step::Group(first, hops, q, n)
    }

    /// A `MATCH` with path patterns of every form of the grammar.
    fn rich(&mut self, correlated: bool) -> Clause {
        let bound = if correlated || self.chance(25) {
            self.vars(&Ty::Node)
        } else {
            Vec::new()
        };
        let drawn = super::path_gen::draw(self.rng, &mut self.names, &bound);
        for (v, ty) in drawn.scope {
            if !self.scope.iter().any(|(s, _)| *s == v) {
                self.scope.push((v, ty));
            }
        }
        let cond = if self.chance(40) {
            Some(self.expr(&Bool, 2))
        } else {
            drawn.cond
        };
        Clause::Match {
            optional: false,
            rules: drawn.rules,
            paths: drawn.paths,
            cond,
        }
    }

    /// A `MATCH` and the variables it adds to the scope.
    fn pattern(&mut self, correlated: bool) -> Clause {
        let before = self.scope.clone();
        let mut c = if !self.shared && self.chance(20) {
            self.rich(correlated)
        } else {
            self.simple(correlated)
        };
        if !self.shared
            && self.chance(10)
            && let Clause::Match { rules, paths, .. } = &mut c
        {
            let mut new = pattern_variables(paths);
            new.sort();
            new.dedup();
            new.retain(|v| !before.iter().any(|(b, _)| b == v));
            let all = new.clone();
            if new.len() > 1 {
                new.retain(|_| percent(self.rng, 60));
            }
            if !new.is_empty() {
                self.scope
                    .retain(|(v, _)| !all.contains(v) || new.contains(v));
                rules.only = Some(new);
            }
        }
        c
    }

    /// A `MATCH` of the forms that Neo4j has too.
    fn simple(&mut self, correlated: bool) -> Clause {
        let mut new = Vec::new();
        let mut paths = Vec::new();
        let selective = self.chance(12);
        let count = if selective || self.chance(75) { 1 } else { 2 };
        for _ in 0..count {
            let reuse = if correlated { 60 } else { 25 };
            let start = self.node(&mut new, reuse);
            let steps = if selective {
                self.rng.random_range(1..=2)
            } else {
                *pick(self.rng, &[0, 1, 1, 1, 2, 2, 3])
            };
            let quantified = if selective {
                Some(self.rng.random_range(0..steps))
            } else {
                (steps > 0 && self.chance(18)).then(|| self.rng.random_range(0..steps))
            };
            let steps = (0..steps)
                .map(|i| {
                    self.step(
                        &mut new,
                        quantified == Some(i),
                        if selective { 0 } else { reuse / 2 },
                    )
                })
                .collect();
            paths.push(Path {
                var: None,
                select: None,
                start,
                steps,
                rich: None,
            });
        }
        if selective {
            let s = *pick(
                self.rng,
                &[
                    Select::All,
                    Select::Any(1),
                    Select::Any(2),
                    Select::AnyShortest,
                    Select::AllShortest,
                    Select::Shortest(1),
                    Select::Shortest(2),
                    Select::Groups(1),
                    Select::Groups(2),
                ],
            );
            let p = &mut paths[0];
            p.select = Some(s);
            let ends = {
                let last = match p.steps.last() {
                    Some(Step::Edge(_, _, _, n) | Step::Group(_, _, _, n)) => n.var.clone(),
                    None => None,
                };
                [p.start.var.clone(), last]
            };
            // Where the choice among paths is open, only the end nodes, and
            // the length for a shortest path, are determined.
            let path = match s {
                Select::All | Select::AllShortest | Select::Groups(_) => Some(Ty::Path),
                Select::AnyShortest | Select::Shortest(_) => Some(Ty::Length),
                Select::Any(_) => None,
            };
            if path != Some(Ty::Path) {
                new.retain(|(v, _)| ends.contains(&Some(v.clone())));
            }
            if let Some(ty) = path {
                let v = self.fresh("p");
                p.var = Some(v.clone());
                new.push((v, ty));
            }
        } else if self.chance(15) {
            let v = self.fresh("p");
            paths[0].var = Some(v.clone());
            new.push((v, Ty::Path));
        }
        for (v, ty) in new {
            if !self.scope.iter().any(|(s, _)| *s == v) {
                self.scope.push((v, ty));
            }
        }
        for p in &paths {
            let mut from = &p.start.var;
            for s in &p.steps {
                let to = match s {
                    Step::Edge(_, _, _, n) | Step::Group(_, _, _, n) => &n.var,
                };
                if let (Step::Edge(e, _, None, _), Some(a), Some(b)) = (s, from, to)
                    && let Some(e) = &e.var
                {
                    self.links.push([a.clone(), e.clone(), b.clone()]);
                }
                from = to;
            }
        }
        let cond = self.chance(55).then(|| self.expr(&Bool, 3));
        Clause::Match {
            optional: false,
            rules: Rules::default(),
            paths,
            cond,
        }
    }

    // Statements.

    /// The one record type of the statements, so that two records compare.
    fn record() -> Ty {
        let field = |n: &str, ty| (n.to_owned(), ty);
        Ty::Record(vec![field("a", Int), field("b", Str)])
    }

    fn scalar(&mut self) -> Ty {
        let types = &SCALARS[..SCALARS.len() - usize::from(self.shared)];
        pick(self.rng, types).clone()
    }

    fn any_type(&mut self) -> Ty {
        let mut types = SCALARS.to_vec();
        if self.shared {
            types.pop();
        } else {
            types.push(Self::record());
        }
        types.extend([Int, Str, Float, Bool, Mixed]);
        types.push(Ty::List(Box::new(
            pick(self.rng, &[Int, Str, Float]).clone(),
        )));
        for ty in [Ty::Node, Ty::Edge, Ty::Path] {
            if !self.vars(&ty).is_empty() || ty == Ty::Path && !self.links.is_empty() {
                types.extend([ty.clone(), ty]);
            }
        }
        pick(self.rng, &types).clone()
    }

    fn page(&mut self, keys: Vec<Sort>) -> Page {
        Page {
            offset: self.chance(30).then(|| self.rng.random_range(0..4)),
            limit: self.chance(45).then(|| self.rng.random_range(0..7)),
            keys,
        }
    }

    /// A sort key of an expression that is no variable.
    fn sort(&mut self) -> Sort {
        let ty = self.scalar();
        let nested = std::mem::replace(&mut self.nested, 9);
        let mut by = self.expr(&ty, 2);
        self.nested = nested;
        if matches!(by, Expr::Var(_) | Expr::Lit(..)) {
            by = Expr::Coalesce(vec![by, self.literal(&ty)]);
        }
        let mut sort = Sort::var("", self.chance(40));
        sort.by = by;
        sort
    }

    /// `NULLS FIRST` or `NULLS LAST` on some of `keys`.
    fn nulls(&mut self, keys: &mut [Sort]) {
        for k in keys {
            if self.chance(25) {
                k.way.nulls_first = Some(self.rng.random());
            }
        }
    }

    fn aggregate(&mut self) -> (Expr, Ty) {
        let distinct = self.chance(30);
        let kind = *pick(
            self.rng,
            &[
                Agg::CountStar,
                Agg::Count,
                Agg::Sum,
                Agg::Avg,
                Agg::Min,
                Agg::Max,
                Agg::StddevSamp,
                Agg::StddevPop,
                Agg::Collect,
                Agg::Percentile(true, 0),
            ],
        );
        // Quarters, of which Neo4j computes the row without rounding.
        let kind = match kind {
            Agg::Percentile(..) if !self.shared && self.rng.random() => {
                Agg::Percentile(self.rng.random(), self.rng.random_range(0..=100))
            }
            Agg::Percentile(..) => {
                Agg::Percentile(self.rng.random(), self.rng.random_range(0..=4) * 25)
            }
            kind => kind,
        };
        let number = pick(self.rng, &[Int, Float, Int, Dur]).clone();
        let (x, ty) = match kind {
            Agg::CountStar => (int(1), Int),
            Agg::Percentile(cont, _) => {
                let ty = pick(self.rng, &[Int, Float]).clone();
                (self.expr(&ty, 1), if cont { Float } else { ty })
            }
            Agg::Count => {
                let ty = self.any_type();
                (self.expr(&ty, 1), Int)
            }
            Agg::Min | Agg::Max | Agg::Collect => {
                let mut ty = self.scalar();
                if self.chance(15) {
                    ty = Mixed;
                }
                let x = self.expr(&ty, 1);
                (
                    x,
                    if kind == Agg::Collect {
                        Ty::List(Box::new(ty))
                    } else {
                        ty
                    },
                )
            }
            Agg::StddevSamp | Agg::StddevPop => {
                let ty = if number == Dur { Int } else { number };
                (self.expr(&ty, 1), Float)
            }
            Agg::Avg => (
                self.expr(&number, 1),
                if number == Dur { Dur } else { Float },
            ),
            Agg::Sum => (self.expr(&number, 1), number),
        };
        // Over a group variable it would be horizontal.
        let groups = self.groups();
        let x = if super::path_eval::reads(&x, |v| groups.iter().any(|g| g == v)) {
            Expr::Lit(Value::Null, false)
        } else {
            x
        };
        let e = Expr::Agg(kind, distinct && kind != Agg::CountStar, Box::new(x));
        match (kind, self.rng.random_range(0..5)) {
            (Agg::Collect, 0) => (Expr::Call(Fun::Size, vec![e]), Int),
            (Agg::CountStar | Agg::Count, 0) => {
                (Expr::Arith(Op::Mul, Box::new(e), Box::new(int(2))), Int)
            }
            _ => (e, ty),
        }
    }

    /// A result, after which only its columns are in scope.
    fn result(&mut self, select: bool) -> Return {
        let mut items: Vec<(Expr, String)> = Vec::new();
        let mut scope = Vec::new();
        let grouped = self.chance(35);
        // The variables that `GROUP BY` names; the others are read by
        // aggregates only.
        let group = (grouped && !self.shared && self.chance(35)).then(|| {
            let mut keys: Vec<String> = (self.scope.iter())
                .filter(|(_, ty)| !matches!(ty, Ty::Length))
                .map(|(v, _)| v.clone())
                .collect();
            while keys.len() > 2 {
                let at = self.rng.random_range(0..keys.len());
                keys.remove(at);
            }
            if self.chance(15) {
                keys.clear();
            }
            keys
        });
        let mut push = |g: &mut Self, e: Expr, ty: Ty| {
            let alias = g.fresh("c");
            scope.push((alias.clone(), kept(&e, ty)));
            items.push((e, alias));
        };
        let every = self.scope.clone();
        if grouped {
            if let Some(keys) = &group {
                self.scope.retain(|(v, _)| keys.contains(v));
            }
            for _ in 0..self.rng.random_range(0..3) {
                let ty = self.any_type();
                let e = self.expr(&ty, 1);
                push(self, e, ty);
            }
            self.scope.clone_from(&every);
            for _ in 0..self.rng.random_range(1..3) {
                let (e, ty) = self.aggregate();
                push(self, e, ty);
            }
        } else {
            for _ in 0..self.rng.random_range(1..4) {
                let ty = self.any_type();
                let depth = self.rng.random_range(0..4);
                let e = self.expr(&ty, depth);
                push(self, e, ty);
            }
            let lists = [
                self.vars(&Ty::List(Box::new(Ty::Edge))),
                self.vars(&Ty::List(Box::new(Ty::Node))),
            ]
            .concat();
            if !lists.is_empty() && self.chance(50) {
                let v = pick(self.rng, &lists).clone();
                let ty = self.scope.iter().find(|(s, _)| *s == v).unwrap().1.clone();
                push(self, var(&v), ty);
            }
            let paths = self.vars(&Ty::Path);
            if !paths.is_empty() && self.chance(30) {
                let v = pick(self.rng, &paths).clone();
                push(self, Expr::Call(Fun::Elements, vec![var(&v)]), Ty::Path);
            }
        }
        let having = (select && grouped && self.chance(50)).then(|| {
            let (kind, ty) = pick(
                self.rng,
                &[
                    (Agg::CountStar, Int),
                    (Agg::Max, Int),
                    (Agg::Min, Str),
                    (Agg::Count, Bool),
                ],
            )
            .clone();
            let x = self.leaf(&ty);
            let out = if kind == Agg::Count { Int } else { ty };
            let limit = self.literal(&out);
            let test = Expr::Cmp(
                self.cmp(),
                Box::new(Expr::Agg(kind, false, Box::new(x))),
                Box::new(limit),
            );
            if self.chance(30) {
                Expr::Not(Box::new(test))
            } else {
                test
            }
        });
        let mut keys = Vec::new();
        if self.chance(45) {
            for (_, alias) in &items {
                if percent(self.rng, 60) {
                    keys.push(Sort::var(alias, percent(self.rng, 40)));
                }
            }
        }
        let distinct = self.chance(25);
        if self.chance(15) {
            // A key over the columns, or over the variables before them.
            let before = std::mem::replace(&mut self.scope, scope.clone());
            if !distinct && !grouped && self.chance(60) {
                self.scope = before;
            }
            let at = self.rng.random_range(0..=keys.len());
            keys.insert(at, self.sort());
        }
        if grouped && !distinct && self.chance(15) {
            // An aggregate over the rows before the grouping (GF20).
            let mut key = Sort::var("", self.chance(40));
            self.scope = every;
            key.by = self.aggregate().0;
            let at = self.rng.random_range(0..=keys.len());
            keys.insert(at, key);
        }
        self.nulls(&mut keys);
        let page = self.page(keys);
        self.scope = scope;
        Return {
            distinct,
            items,
            group,
            having,
            select,
            page,
        }
    }

    fn query(&mut self) -> Query {
        if self.chance(12) {
            let c = self.pattern(false);
            let r = self.result(true);
            return Query {
                clauses: vec![c, Clause::Return(r)],
            };
        }
        let mut clauses = Vec::new();
        let mut defined = Vec::new();
        if !self.shared && self.chance(8) {
            // Whether an engine evaluates one that no row reads is open.
            let risky = std::mem::take(&mut self.risky);
            let mut defs = Vec::new();
            for _ in 0..self.rng.random_range(1..3) {
                let ty = self.any_type();
                let e = self.expr(&ty, 2);
                let v = self.fresh("v");
                self.scope.push((v.clone(), kept(&e, ty)));
                defs.push((v, e));
            }
            self.risky = risky;
            defined.clone_from(&self.scope);
            clauses.push(Clause::Define(defs));
        }
        if !self.shared && self.chance(8) {
            clauses.push(Clause::Define(self.objects()));
        }
        for part in 0..3 {
            self.statement(&mut clauses, part > 0);
            if !self.chance(20) || self.scope.is_empty() {
                break;
            }
            let mut names = None;
            if self.chance(40) {
                let mut scope = Vec::new();
                let mut kept = Vec::new();
                for (v, ty) in self.scope.clone() {
                    if kept.is_empty() || self.chance(60) {
                        let alias = if self.chance(50) {
                            self.fresh("y")
                        } else {
                            v.clone()
                        };
                        kept.push((v, alias.clone()));
                        scope.push((alias, ty));
                    }
                }
                self.scope = scope;
                names = Some(kept);
            }
            clauses.push(Clause::Next(names));
            for d in &defined {
                if !self.scope.contains(d) {
                    self.scope.push(d.clone());
                }
            }
        }
        self.tables.clear();
        self.graphs.clear();
        // The last clause is a result.
        while !matches!(clauses.last(), Some(Clause::Return(_) | Clause::Braces(_))) {
            self.statement(&mut clauses, true);
        }
        Query { clauses }
    }

    /// Definitions of binding tables and of the graph in use.
    fn objects(&mut self) -> Vec<(String, Expr)> {
        let mut defs = Vec::new();
        for _ in 0..self.rng.random_range(1..3) {
            if self.chance(40) {
                let g = self.fresh("g");
                let of = !self.graphs.is_empty() && self.rng.random();
                let of = of.then(|| self.graphs[0].clone());
                self.graphs.push(g.clone());
                defs.push((g, Expr::Object(true, of)));
                continue;
            }
            let t = self.fresh("t");
            if let Some((of, row)) = self.tables.first().cloned()
                && self.rng.random()
            {
                self.tables.push((t.clone(), row));
                defs.push((t, Expr::Object(false, Some(of))));
                continue;
            }
            let risky = std::mem::take(&mut self.risky);
            let scope = self.scope.clone();
            let c = self.pattern(true);
            let (mut items, mut row) = (Vec::new(), Vec::new());
            for _ in 0..self.rng.random_range(1..3) {
                let ty = pick(self.rng, &[Int, Str]).clone();
                let alias = self.fresh("c");
                items.push((self.leaf(&ty), alias.clone()));
                row.push((alias, ty));
            }
            let result = Return {
                distinct: self.chance(30),
                items,
                group: None,
                having: None,
                select: false,
                page: Page::default(),
            };
            self.scope = scope;
            self.risky = risky;
            self.tables.push((t.clone(), Ty::Record(row)));
            let q = Query {
                clauses: vec![c, Clause::Return(result)],
            };
            defs.push((t, Expr::Table(Box::new(q))));
        }
        defs
    }

    /// Clauses that read and their result, and the operands of set
    /// operators after it.
    fn statement(&mut self, clauses: &mut Vec<Clause>, bound: bool) {
        let before = self.scope.clone();
        let from = clauses.len();
        if !self.shared && self.chance(if self.graphs.is_empty() { 4 } else { 70 }) {
            let named = !self.graphs.is_empty() && self.chance(80);
            let g = named.then(|| pick(self.rng, &self.graphs).clone());
            clauses.push(Clause::Use(g));
        }
        self.reading(clauses, bound);
        let inside = self.scope.clone();
        clauses.push(Clause::Return(self.result(false)));
        let columns = self.scope.clone();
        if columns.iter().any(|(_, ty)| *ty == Ty::Length) || !self.chance(15) {
            return;
        }
        let left = clauses[from..].to_vec();
        // One composite query has one operator (TS-20): an operand with
        // another one is in braces.
        let mut op = self.set_operator();
        for n in 0..*pick(self.rng, &[1, 1, 2]) {
            if n > 0 && !self.shared && self.chance(50) {
                let inner = clauses.split_off(from);
                clauses.push(Clause::Braces(Box::new(Query { clauses: inner })));
                op = self.set_operator();
            }
            let second = clauses.len() + 1;
            clauses.push(Clause::Op(op));
            if self.chance(45) {
                // Some of the rows of the left operand.
                self.scope.clone_from(&inside);
                let p = self.expr(&Bool, 2);
                let mut same = left.clone();
                same.insert(left.len() - 1, Clause::Filter(p));
                clauses.extend(same);
                self.braces(clauses, second, &left);
                continue;
            }
            self.scope.clone_from(&before);
            self.reading(clauses, bound);
            let mut items = Vec::new();
            for (alias, ty) in &columns {
                items.push((self.expr(ty, 1), alias.clone()));
            }
            let keys = match self.chance(20) {
                true => vec![Sort::var(&columns[0].0, self.rng.random())],
                false => vec![],
            };
            clauses.push(Clause::Return(Return {
                distinct: self.chance(20),
                items,
                group: None,
                having: None,
                select: false,
                page: self.page(keys),
            }));
            self.braces(clauses, second, &left);
        }
        let chosen = |ty| match ty {
            Ty::Node | Ty::Edge | Ty::Path => Ty::Chosen,
            ty => ty,
        };
        self.scope = (columns.into_iter())
            .map(|(v, ty)| (v, chosen(ty)))
            .collect();
    }

    fn set_operator(&mut self) -> SetOp {
        let all = self.rng.random();
        match self.rng.random_range(0..4) {
            _ if self.shared => SetOp::Union(all),
            0 => SetOp::Union(all),
            1 => SetOp::Except(all),
            2 => SetOp::Intersect(all),
            _ => SetOp::Otherwise,
        }
    }

    /// Now and then, the operand from `at` on becomes a composite query of
    /// its own, in braces, whose second operand is `other`.
    fn braces(&mut self, clauses: &mut Vec<Clause>, at: usize, other: &[Clause]) {
        if self.shared || !self.chance(20) {
            return;
        }
        let mut inner = clauses.split_off(at);
        inner.push(Clause::Op(self.set_operator()));
        inner.extend_from_slice(other);
        clauses.push(Clause::Braces(Box::new(Query { clauses: inner })));
    }

    /// `CALL { … }`, with or without the list of its variables.
    fn call_body(&mut self) -> Clause {
        let before = self.scope.clone();
        let scope = self.chance(50).then(|| {
            self.scope.retain(|_| percent(self.rng, 60));
            self.scope.iter().map(|(v, _)| v.clone()).collect()
        });
        self.nested += 1;
        let mut clauses = Vec::new();
        self.statement(&mut clauses, true);
        self.nested -= 1;
        let columns = std::mem::replace(&mut self.scope, before);
        self.scope.extend(columns);
        Clause::Call {
            optional: self.chance(40),
            scope,
            body: Box::new(Query { clauses }),
        }
    }

    /// `OPTIONAL { … }` of two or three pattern statements.
    fn block(&mut self) -> Clause {
        let mut clauses = Vec::new();
        for i in 0..self.rng.random_range(2..4) {
            let mut c = self.pattern(true);
            if let Clause::Match { optional, .. } = &mut c {
                *optional = i > 0 && self.chance(40);
            }
            clauses.push(c);
        }
        Clause::Block(Box::new(Query { clauses }))
    }

    /// Clauses that read, after a `NEXT` or at the start.
    fn reading(&mut self, clauses: &mut Vec<Clause>, bound: bool) {
        if !bound || self.chance(60) {
            clauses.push(self.pattern(bound));
        }
        for _ in 0..*pick(self.rng, &[0, 0, 1, 1, 2, 3]) {
            let c = match self.rng.random_range(0..14) {
                12 if self.nested < 2 => self.call_body(),
                13 if !self.shared => self.block(),
                0 => self.pattern(true),
                1..=3 => {
                    let mut c = self.pattern(true);
                    if let Clause::Match { optional, .. } = &mut c {
                        *optional = true;
                    }
                    c
                }
                4..=6 => {
                    let mut defs = Vec::new();
                    let mut new = Vec::new();
                    for _ in 0..self.rng.random_range(1..3) {
                        let ty = self.any_type();
                        let e = self.expr(&ty, 2);
                        let v = self.fresh("x");
                        new.push((v.clone(), kept(&e, ty)));
                        defs.push((v, e));
                    }
                    self.scope.extend(new);
                    Clause::Let(defs)
                }
                7 | 8 => Clause::Filter(self.expr(&Bool, 3)),
                9 | 10 => {
                    let v = self.fresh("x");
                    if !self.tables.is_empty() {
                        let (t, row) = pick(self.rng, &self.tables).clone();
                        self.scope.push((v.clone(), row));
                        clauses.push(Clause::For(v, Expr::Object(false, Some(t)), None));
                        continue;
                    }
                    let groups = self.vars(&Ty::List(Box::new(Ty::Edge)));
                    let (e, ty) = if !groups.is_empty() && self.chance(60) {
                        (var(pick(self.rng, &groups)), Ty::Edge)
                    } else {
                        let ty = pick(self.rng, &[Int, Str, Float]).clone();
                        (self.expr(&Ty::List(Box::new(ty.clone())), 2), ty)
                    };
                    self.scope.push((v.clone(), ty));
                    let count = (!self.shared && self.chance(25)).then(|| {
                        let n = self.fresh("o");
                        self.scope.push((n.clone(), Int));
                        (self.rng.random(), n)
                    });
                    Clause::For(v, e, count)
                }
                _ => {
                    let mut keys = Vec::new();
                    for (v, ty) in &self.scope {
                        if !matches!(ty, Ty::Node | Ty::Edge | Ty::Length | Ty::Chosen)
                            && percent(self.rng, 60)
                        {
                            keys.push(Sort::var(v, percent(self.rng, 40)));
                        }
                    }
                    if self.chance(20) {
                        keys.push(self.sort());
                    }
                    self.nulls(&mut keys);
                    let page = self.page(keys);
                    if page == Page::default() {
                        continue;
                    }
                    Clause::Order(page)
                }
            };
            clauses.push(c);
        }
    }

    /// A value a property may hold.
    fn stored(&mut self) -> (String, Expr) {
        let (k, ty, _) = pick(self.rng, &PROPS[..13]).clone();
        (k.to_owned(), self.expr(&ty, 2))
    }

    /// `VALUE { … }` of the first node or edge of a pattern, by `uid`.
    fn one_element(&mut self, node: bool) -> Expr {
        let ty = if node { Ty::Node } else { Ty::Edge };
        let scope = self.scope.clone();
        self.nested += 1;
        let pattern = self.pattern(true);
        let mut found = self.vars(&ty);
        found.retain(|v| !scope.iter().any(|(s, _)| s == v));
        let (key, alias) = (self.fresh("k"), self.fresh("c"));
        self.nested -= 1;
        self.scope = scope;
        let Some(v) = found.first() else {
            return Expr::Lit(Value::Null, false);
        };
        Expr::Scalar(Box::new(Query {
            clauses: vec![
                pattern,
                Clause::Let(vec![(key.clone(), prop(v, "uid"))]),
                Clause::Order(Page {
                    keys: vec![Sort::var(&key, self.rng.random())],
                    offset: None,
                    limit: Some(1),
                }),
                Clause::Return(Return {
                    distinct: false,
                    items: vec![(var(v), alias)],
                    group: None,
                    having: None,
                    select: false,
                    page: Page::default(),
                }),
            ],
        }))
    }

    fn writing(&mut self) -> Query {
        let mut clauses = vec![self.pattern(false)];
        if self.chance(25) {
            clauses.push(Clause::Filter(self.expr(&Bool, 2)));
        }
        let nodes = self.vars(&Ty::Node);
        let edges = self.vars(&Ty::Edge);
        let elements = [nodes.clone(), edges.clone()].concat();
        let count = self.rng.random_range(1..3);
        for _ in 0..count {
            let kind = self.rng.random_range(0..10);
            let c = match kind {
                0..=3 if !elements.is_empty() => {
                    let mut items: Vec<SetItem> = Vec::new();
                    for _ in 0..self.rng.random_range(1..3) {
                        let v = pick(self.rng, &elements).clone();
                        items.push(match self.rng.random_range(0..8) {
                            0 => {
                                let mut fields: Vec<(String, Expr)> = Vec::new();
                                for _ in 0..self.rng.random_range(0..3) {
                                    let (k, e) = self.stored();
                                    if !fields.iter().any(|(x, _)| *x == k) {
                                        fields.push((k, e));
                                    }
                                }
                                SetItem::All(v, fields)
                            }
                            1 | 2 if nodes.contains(&v) => {
                                SetItem::Label(v, (*pick(self.rng, &LABELS)).to_owned())
                            }
                            _ => {
                                let (k, e) = self.stored();
                                SetItem::Prop(v, k, e)
                            }
                        });
                    }
                    Clause::Set(items)
                }
                4 if !elements.is_empty() => {
                    let v = pick(self.rng, &elements).clone();
                    Clause::Remove(vec![if nodes.contains(&v) && self.rng.random() {
                        RemoveItem::Label(v, (*pick(self.rng, &LABELS)).to_owned())
                    } else {
                        RemoveItem::Prop(v, pick(self.rng, &PROPS).0.to_owned())
                    }])
                }
                5 | 6 if !elements.is_empty() => {
                    let v = pick(self.rng, &elements).clone();
                    let detach = nodes.contains(&v) && self.chance(80);
                    let item = match self.rng.random_range(0..6) {
                        0 | 1 => Expr::Case(vec![(self.expr(&Bool, 2), var(&v))], None),
                        2 | 3 => self.one_element(detach),
                        _ => var(&v),
                    };
                    // Nothing reads a deleted element.
                    clauses.push(Clause::Delete(detach, vec![item]));
                    break;
                }
                _ => {
                    let end = |g: &mut Self, bound: u32| {
                        if !nodes.is_empty() && g.chance(bound) {
                            return NewEnd::Bound(pick(g.rng, &nodes).clone());
                        }
                        let labels = LABELS
                            .iter()
                            .filter(|_| percent(g.rng, 40))
                            .map(|l| (*l).to_owned())
                            .collect();
                        NewEnd::New(labels, vec![g.stored()])
                    };
                    if self.chance(35) {
                        Clause::Insert(end(self, 0), None)
                    } else {
                        let (a, b) = (end(self, 80), end(self, 80));
                        let ty = (*pick(self.rng, &TYPES)).to_owned();
                        Clause::Insert(a, Some((ty, vec![self.stored()], b)))
                    }
                }
            };
            clauses.push(c);
        }
        if !matches!(clauses.last(), Some(Clause::Delete(..))) && self.chance(40) {
            clauses.push(Clause::Return(self.result(false)));
        }
        Query { clauses }
    }
}
