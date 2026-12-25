//! The GDS functions of the similarity and link-prediction family (rmp
//! #65): ALG-107 `gds.similarity.*` and ALG-112 to ALG-117
//! `gds.linkprediction.*`.
//!
//! GQL has no function call in value expressions, so a function is a
//! routine with one result column called with `CALL` (FR-API-006,
//! TS-24). The column is named after what the function returns:
//! `similarity` for ALG-107, `distance` for `euclideanDistance`, `score`
//! for ALG-112 to ALG-117 (GDS's functions return a bare `FLOAT`; the
//! names are lpg's). The common keys do not apply (TS-25 Orientation).
//!
//! **Semantics: GDS 2026.09.0's** (GDS @ `417d7ecf973d`, GPL: studied, not
//! copied; `proc/common/.../functions/SimilaritiesFunc.java`,
//! `core/.../utils/Intersections.java`,
//! `alpha/alpha-proc/.../linkprediction/LinkPredictionFunc.java`,
//! `NeighborsFinder.java`):
//!
//! * `cosine`, `pearson`, `euclideanDistance`, `euclidean`: vectors of
//!   equal, non-zero length (22N11 otherwise); a null element counts as 0.
//!   `pearson` is 0 when undefined; `euclidean` is `1 / (1 + distance)`.
//! * `jaccard`: lists as multisets, nulls removed, compared by numeric
//!   value; 1 for two empty lists; 0 when an argument is null.
//! * `overlap`: the distinct values two lists share over the shorter
//!   list's length, values compared by type and value.
//! * Link prediction on the stored graph, in the caller's snapshot:
//!   `relationshipQuery` names one edge type (all types when absent);
//!   `direction` is `OUTGOING` (`OUT`, `O`, `>`), `INCOMING` (`IN`, `I`,
//!   `<`) or `BOTH` (`B`, `<>`), any case; another value fails with 22N11
//!   (GDS's parser falls back to `OUTGOING`), and so does a node that the
//!   working graph does not hold (rmp #480). Neighbours are the distinct other
//!   endpoints, the node itself excluded; a degree counts edges, a
//!   self-loop once under `BOTH`. An undirected edge is one of every
//!   direction. Common neighbours of a node and itself
//!   are none.
//! * `sameCommunity`: 1 when both nodes have the property and its values
//!   are equal by type and value, else 0.

use std::sync::Arc;

use crate::auth::Action;
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::proc::{Body, Parameter, ReadContext, Routine, Signature};
use crate::storage::graph::{IN, OUT, UND};
use crate::types::{Value, total_cmp};

/// What a function of the family computes from its arguments.
type Run = fn(&mut ReadContext<'_>, &[Value]) -> Result<Value, Error>;

/// A function of the family.
#[derive(Clone, Copy)]
pub(crate) struct Gds {
    run: Run,
    /// Whether it reads the working graph, or its arguments only.
    reads: bool,
}

impl Gds {
    /// The function's value for `args`.
    ///
    /// # Errors
    ///
    /// The function's errors.
    pub(crate) fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
        (self.run)(cx, args)
    }

    /// The actions a call performs (TS-23; rmp #381): `TRAVERSE` and
    /// `READ` of the working graph if the function reads it.
    pub(crate) fn requests(self) -> Vec<(Action, bool)> {
        if self.reads {
            vec![(Action::Traverse, false), (Action::Read, false)]
        } else {
            Vec::new()
        }
    }
}

/// The routines of the functions (module documentation).
pub(crate) fn routines() -> Vec<Routine> {
    let two = || vec![Parameter::new("vector1"), Parameter::new("vector2")];
    let nodes = || {
        vec![
            Parameter::new("node1"),
            Parameter::new("node2"),
            Parameter::with_default("config", Value::Record(Vec::new().into())),
        ]
    };
    let f = |name: &str, params: Vec<Parameter>, column: &str, reads: bool, run: Run| Routine {
        sig: Signature::new(name, params, &[column]),
        body: Body::Gds(Gds { run, reads }),
    };
    // The similarity functions read their arguments, the link-prediction
    // functions the graph.
    let similarity = |name: &str, column: &str, run: Run| f(name, two(), column, false, run);
    let link_prediction = |name: &str, run: Run| f(name, nodes(), "score", true, run);
    vec![
        similarity("gds.similarity.cosine", "similarity", |cx, a| {
            vectors(cx, a, cosine)
        }),
        similarity("gds.similarity.pearson", "similarity", |cx, a| {
            vectors(cx, a, pearson)
        }),
        similarity("gds.similarity.euclideanDistance", "distance", |cx, a| {
            vectors(cx, a, euclidean_distance)
        }),
        similarity("gds.similarity.euclidean", "similarity", |cx, a| {
            vectors(cx, a, |x, y| 1.0 / (1.0 + euclidean_distance(x, y)))
        }),
        similarity("gds.similarity.jaccard", "similarity", jaccard),
        similarity("gds.similarity.overlap", "similarity", overlap),
        link_prediction("gds.linkprediction.adamicAdar", |cx, a| {
            link(cx, a, Measure::AdamicAdar)
        }),
        link_prediction("gds.linkprediction.commonNeighbors", |cx, a| {
            link(cx, a, Measure::Common)
        }),
        link_prediction("gds.linkprediction.preferentialAttachment", |cx, a| {
            link(cx, a, Measure::Preferential)
        }),
        link_prediction("gds.linkprediction.resourceAllocation", |cx, a| {
            link(cx, a, Measure::Resource)
        }),
        link_prediction("gds.linkprediction.totalNeighbors", |cx, a| {
            link(cx, a, Measure::Total)
        }),
        f(
            "gds.linkprediction.sameCommunity",
            vec![
                Parameter::new("node1"),
                Parameter::new("node2"),
                Parameter::with_default("communityProperty", Value::string("community")),
            ],
            "score",
            true,
            same_community,
        ),
    ]
}

fn invalid(what: &str) -> Error {
    Error::new(codes::C22N11, format!("invalid argument: {what}"))
}

fn wrong(what: &str) -> Error {
    Error::new(codes::C22G03, format!("invalid value type: {what}"))
}

/// The elements of a list argument.
fn list(v: &Value) -> Result<&[Value], Error> {
    match v {
        Value::List(l) => Ok(l),
        _ => Err(wrong("a similarity function takes two lists of numbers")),
    }
}

/// A list element as a float: a null is 0 (GDS `getDoubleValue`).
fn element(v: &Value) -> Result<f64, Error> {
    match v {
        Value::Null => Ok(0.0),
        v => v
            .number()
            .ok_or_else(|| wrong("a similarity function takes lists of numbers")),
    }
}

/// What `f` gives for each element of a list argument, `None` left out: a
/// vector allocated once at the list's length, reserved first (rmp #416).
fn elements<T>(
    cx: &mut ReadContext<'_>,
    v: &Value,
    f: impl Fn(&Value) -> Result<Option<T>, Error>,
) -> Result<Vec<T>, Error> {
    let l = list(v)?;
    cx.reserve((l.len() * size_of::<T>()) as u64)?;
    let mut out = Vec::with_capacity(l.len());
    for x in l {
        out.extend(f(x)?);
    }
    Ok(out)
}

/// `f` of two vectors of equal, non-zero length.
fn vectors(
    cx: &mut ReadContext<'_>,
    args: &[Value],
    f: fn(&[f64], &[f64]) -> f64,
) -> Result<Value, Error> {
    let a = elements(cx, &args[0], |x| element(x).map(Some))?;
    let b = elements(cx, &args[1], |x| element(x).map(Some))?;
    if a.len() != b.len() || a.is_empty() {
        return Err(invalid("vectors must be non-empty and of the same size"));
    }
    Ok(Value::Float(f(&a, &b)))
}

/// Cosine similarity (GDS `Intersections.cosine`).
pub(crate) fn cosine(a: &[f64], b: &[f64]) -> f64 {
    let (mut dot, mut xx, mut yy) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        xx += x * x;
        yy += y * y;
    }
    dot / (xx * yy).sqrt()
}

/// Pearson similarity, 0 when undefined (GDS `Intersections.pearson`).
pub(crate) fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len() as f64;
    let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
    let (mut dot, mut xx, mut yy) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (dx, dy) = (x - ma, y - mb);
        dot += dx * dy;
        xx += dx * dx;
        yy += dy * dy;
    }
    let r = dot / (xx * yy).sqrt();
    if r.is_nan() { 0.0 } else { r }
}

/// Euclidean distance.
pub(crate) fn euclidean_distance(a: &[f64], b: &[f64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y) * (x - y))
        .sum::<f64>()
        .sqrt()
}

/// A number of a list, for `jaccard`: integers and floats by value.
#[derive(Debug, Clone)]
enum Num {
    Int(i64),
    Float(f64),
    /// A number that is neither.
    Wide(Value),
}

impl Num {
    fn of(v: &Value) -> Result<Option<Num>, Error> {
        match v {
            Value::Int(i) => Ok(Some(Num::Int(*i))),
            Value::Float(f) => Ok(Some(Num::Float(*f))),
            Value::Numeric(_) => Ok(Some(Num::Wide(v.clone()))),
            Value::Null => Ok(None),
            _ => Err(wrong("a similarity function takes lists of numbers")),
        }
    }

    fn value(&self) -> Value {
        match self {
            Num::Int(i) => Value::Int(*i),
            Num::Float(f) => Value::Float(*f),
            Num::Wide(v) => v.clone(),
        }
    }

    /// Numeric order, exact between the numeric types.
    fn cmp(&self, o: &Num) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let int_float = |i: i64, f: f64| -> Ordering {
            if f.is_nan() {
                return Ordering::Less;
            }
            // Compare exactly: `i64::MAX as f64` is 2^63, and every
            // float in [-2^63, 2^63) truncates to an `i64`.
            let t = f.trunc();
            let lim = i64::MAX as f64;
            if t < -lim {
                return Ordering::Greater;
            }
            if t >= lim {
                return Ordering::Less;
            }
            let ti = t as i64;
            i.cmp(&ti).then(if f > t {
                Ordering::Less
            } else if f < t {
                Ordering::Greater
            } else {
                Ordering::Equal
            })
        };
        match (self, o) {
            (Num::Int(a), Num::Int(b)) => a.cmp(b),
            (Num::Int(a), Num::Float(b)) => int_float(*a, *b),
            (Num::Float(a), Num::Int(b)) => int_float(*b, *a).reverse(),
            (Num::Float(a), Num::Float(b)) => a.total_cmp(b),
            (a, b) => total_cmp(&a.value(), &b.value()),
        }
    }
}

/// `jaccard` (module documentation).
fn jaccard(cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
    if args[0].is_null() || args[1].is_null() {
        return Ok(Value::Float(0.0));
    }
    let mut sorted = |v: &Value| -> Result<Vec<Num>, Error> {
        let mut out = elements(cx, v, Num::of)?;
        // In place; which of two equal numbers comes first changes nothing.
        out.sort_unstable_by(Num::cmp);
        Ok(out)
    };
    let (a, b) = (sorted(&args[0])?, sorted(&args[1])?);
    let (mut i, mut j, mut inter, mut union) = (0, 0, 0u64, 0u64);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                union += 1;
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => {
                union += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                union += 1;
                j += 1;
            }
        }
    }
    union += (a.len() - i + b.len() - j) as u64;
    Ok(Value::Float(if union == 0 {
        1.0
    } else {
        inter as f64 / union as f64
    }))
}

/// A member of a set of numbers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Member {
    Int(i64),
    Float(u64),
    Decimal(String),
    /// An integer or a float beyond 64 bits, and whether it is a float.
    Wide(bool, String),
}

/// A value as a set member for `overlap` and `sameCommunity`: type and
/// value (Java `equals` on `Long` and `Double`).
fn key(v: &Value) -> Option<Member> {
    match v {
        Value::Int(i) => Some(Member::Int(*i)),
        Value::Float(f) => Some(Member::Float(f.to_bits())),
        // Equal numbers of one kind have one text once a decimal has no
        // zeros at its end, and those of two kinds are different members.
        Value::Numeric(n) => Some(match n.as_decimal() {
            Some(d) => Member::Decimal(d.reduced().to_string()),
            None => Member::Wide(n.is_float(), n.to_string()),
        }),
        _ => None,
    }
}

/// `overlap` (module documentation).
fn overlap(cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
    // The distinct values of a list, sorted, and its length without nulls.
    let mut distinct = |v: &Value| -> Result<(Vec<Member>, usize), Error> {
        let mut out = elements(cx, v, |x| Ok(Num::of(x)?.and_then(|_| key(x))))?;
        let len = out.len();
        out.sort_unstable();
        out.dedup();
        Ok((out, len))
    };
    let ((a, a_len), (b, b_len)) = (distinct(&args[0])?, distinct(&args[1])?);
    let inter = a.iter().filter(|x| b.binary_search(x).is_ok()).count();
    let den = a_len.min(b_len);
    Ok(Value::Float(if den == 0 {
        0.0
    } else {
        inter as f64 / den as f64
    }))
}

/// A link-prediction measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Measure {
    AdamicAdar,
    Common,
    Preferential,
    Resource,
    Total,
}

/// The direction of a link-prediction call (module documentation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Out,
    In,
    Both,
}

/// The node element identifier of a node argument.
fn node_arg(v: &Value, name: &str) -> Result<u64, Error> {
    match v {
        Value::Node(id) => Ok(*id),
        Value::Null => Err(invalid("nodes must not be null")),
        _ => Err(wrong(&format!("the argument {name} must be a node"))),
    }
}

/// The labels and the properties of a node, by token.
type NodeParts = (Vec<u64>, Vec<(u64, Value)>);

/// The labels and properties of node `id` of the working graph.
///
/// # Errors
///
/// 22N11 when the graph does not hold it: a deleted node, or one of
/// another graph (rmp #480).
fn node_of(cx: &mut ReadContext<'_>, id: u64) -> Result<NodeParts, Error> {
    let g = cx.st.graphs[cx.graph];
    cx.tx
        .node(&g, id)?
        .ok_or_else(|| invalid("a node is not in the working graph"))
}

/// Adjacency entries read per chunk by a [`Stream`].
const STREAM_CHUNK: usize = 64;

/// The adjacency entries of one node in one direction, of one type or of
/// every type, read in tree order (`(node, dir, type, nbr, edge)`, TS-06)
/// one chunk at a time through [`crate::tx::Transaction::expand_chunk`]:
/// for one type, in ascending neighbour order.
struct Stream {
    node: u64,
    dir: u8,
    ty: Option<u64>,
    /// The key to resume from; `None` before the first chunk.
    from: Option<Vec<u8>>,
    done: bool,
    buf: Vec<crate::storage::graph::Adj>,
    at: usize,
}

impl Stream {
    fn new(node: u64, dir: u8, ty: Option<u64>) -> Stream {
        Stream {
            node,
            dir,
            ty,
            from: None,
            done: false,
            buf: Vec::with_capacity(STREAM_CHUNK),
            at: 0,
        }
    }

    /// The next entry, without taking it.
    fn peek(
        &mut self,
        cx: &mut ReadContext<'_>,
    ) -> Result<Option<crate::storage::graph::Adj>, Error> {
        while self.at == self.buf.len() {
            if self.done {
                return Ok(None);
            }
            // Every loop of the family reads its entries here (rmp #417).
            cx.st.tick()?;
            self.buf.clear();
            self.at = 0;
            let g = cx.st.graphs[cx.graph];
            let next = cx.tx.expand_chunk(
                &g,
                self.node,
                self.dir,
                self.ty,
                self.from.as_deref(),
                STREAM_CHUNK,
                &mut self.buf,
            )?;
            match next {
                Some(k) => self.from = Some(k),
                None => self.done = true,
            }
        }
        Ok(Some(self.buf[self.at]))
    }

    fn take(&mut self) {
        self.at += 1;
    }
}

/// The adjacency of a node in a direction of a link-prediction call as
/// streams each in ascending neighbour order (design Q5 §5.6, A\*): one
/// per direction and type. Without a type, the types of each direction
/// are found by one pass over its entries (their number is bounded by the
/// catalog's edge types, not by the degree).
fn streams(
    cx: &mut ReadContext<'_>,
    node: u64,
    dir: Direction,
    ty: Option<Option<u64>>,
) -> Result<Vec<Stream>, Error> {
    let ty = match ty {
        // A type no edge has: no edge.
        Some(None) => return Ok(Vec::new()),
        Some(Some(t)) => Some(t),
        None => None,
    };
    let dirs: &[u8] = match dir {
        Direction::Out => &[OUT, UND],
        Direction::In => &[IN, UND],
        Direction::Both => &[OUT, IN, UND],
    };
    let mut out = Vec::new();
    for d in dirs {
        match ty {
            Some(t) => out.push(Stream::new(node, *d, Some(t))),
            None => {
                let mut all = Stream::new(node, *d, None);
                let mut last = None;
                while let Some(a) = all.peek(cx)? {
                    all.take();
                    if last != Some(a.ty) {
                        out.push(Stream::new(node, *d, Some(a.ty)));
                        last = Some(a.ty);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// The degree of `node`: its edges in `dir` of type `ty`, a self-loop
/// once under `BOTH` (module documentation), counted while streaming.
fn degree(
    cx: &mut ReadContext<'_>,
    node: u64,
    dir: Direction,
    ty: Option<Option<u64>>,
) -> Result<usize, Error> {
    let mut n = 0;
    for mut s in streams(cx, node, dir, ty)? {
        while let Some(a) = s.peek(cx)? {
            s.take();
            // Under BOTH a self-loop has an OUT and an IN entry: one edge.
            if !(dir == Direction::Both && a.dir == IN && a.nbr == node) {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// The distinct neighbours of a node, itself excluded, in ascending
/// order: a k-way merge of its [`streams`].
struct Neighbours {
    node: u64,
    streams: Vec<Stream>,
    last: Option<u64>,
}

impl Neighbours {
    fn new(
        cx: &mut ReadContext<'_>,
        node: u64,
        dir: Direction,
        ty: Option<Option<u64>>,
    ) -> Result<Neighbours, Error> {
        Ok(Neighbours {
            node,
            streams: streams(cx, node, dir, ty)?,
            last: None,
        })
    }

    fn next(&mut self, cx: &mut ReadContext<'_>) -> Result<Option<u64>, Error> {
        loop {
            let mut best: Option<(u64, usize)> = None;
            for (i, s) in self.streams.iter_mut().enumerate() {
                if let Some(a) = s.peek(cx)?
                    && best.is_none_or(|(b, _)| a.nbr < b)
                {
                    best = Some((a.nbr, i));
                }
            }
            let Some((x, i)) = best else {
                return Ok(None);
            };
            self.streams[i].take();
            if x != self.node && self.last != Some(x) {
                self.last = Some(x);
                return Ok(Some(x));
            }
        }
    }
}

/// ALG-112 to ALG-115 and ALG-117 (module documentation). Memory: the
/// chunk buffers of the streams, independent of the degrees (design Q5
/// §5.6, A\*).
fn link(cx: &mut ReadContext<'_>, args: &[Value], m: Measure) -> Result<Value, Error> {
    let a = node_arg(&args[0], "node1")?;
    let b = node_arg(&args[1], "node2")?;
    let config: &[(Arc<str>, Value)] = match &args[2] {
        Value::Record(r) => r,
        Value::Null => &[],
        _ => return Err(wrong("the argument config must be a record")),
    };
    let mut ty = None;
    let mut dir = Direction::Both;
    for (k, v) in config {
        match (&**k, v) {
            ("relationshipQuery", Value::String(t)) => {
                ty = Some(cx.tx.engine().token_id(TokenKind::EdgeType, t));
            }
            ("direction", Value::String(d)) => {
                dir = match d.to_lowercase().as_str() {
                    "incoming" | "in" | "i" | "<" => Direction::In,
                    "both" | "b" | "<>" => Direction::Both,
                    "outgoing" | "out" | "o" | ">" => Direction::Out,
                    _ => return Err(invalid("direction must be OUTGOING, INCOMING or BOTH")),
                };
            }
            ("relationshipQuery" | "direction", Value::Null) => {}
            ("relationshipQuery" | "direction", _) => {
                return Err(wrong(&format!(
                    "the configuration key {k} must be a string"
                )));
            }
            _ => {
                return Err(invalid(
                    "unexpected configuration key; the keys are relationshipQuery and direction",
                ));
            }
        }
    }
    for id in [a, b] {
        node_of(cx, id)?;
    }
    let score = match m {
        Measure::Preferential => (degree(cx, a, dir, ty)? * degree(cx, b, dir, ty)?) as f64,
        Measure::Total | Measure::Common | Measure::AdamicAdar | Measure::Resource => {
            if a == b && m != Measure::Total {
                0.0
            } else {
                let mut na = Neighbours::new(cx, a, dir, ty)?;
                let mut nb = Neighbours::new(cx, b, dir, ty)?;
                let (mut x, mut y) = (na.next(cx)?, nb.next(cx)?);
                let (mut union, mut common, mut sum) = (0usize, 0usize, 0.0f64);
                loop {
                    match (x, y) {
                        (None, None) => break,
                        (Some(i), Some(j)) if i == j => {
                            union += 1;
                            common += 1;
                            if matches!(m, Measure::AdamicAdar | Measure::Resource) {
                                let d = degree(cx, i, dir, ty)? as f64;
                                sum += if m == Measure::AdamicAdar {
                                    1.0 / d.ln()
                                } else {
                                    1.0 / d
                                };
                            }
                            x = na.next(cx)?;
                            y = nb.next(cx)?;
                        }
                        (Some(i), Some(j)) if i < j => {
                            union += 1;
                            x = na.next(cx)?;
                        }
                        (Some(_), None) => {
                            union += 1;
                            x = na.next(cx)?;
                        }
                        _ => {
                            union += 1;
                            y = nb.next(cx)?;
                        }
                    }
                }
                match m {
                    Measure::Total => union as f64,
                    Measure::Common => common as f64,
                    _ => sum,
                }
            }
        }
    };
    Ok(Value::Float(score))
}

/// ALG-116 (module documentation).
fn same_community(cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error> {
    let a = node_arg(&args[0], "node1")?;
    let b = node_arg(&args[1], "node2")?;
    let Value::String(name) = &args[2] else {
        return Err(wrong("the argument communityProperty must be a string"));
    };
    let prop = cx.tx.engine().token_id(TokenKind::PropertyKey, name);
    let mut value = |id: u64| -> Result<Option<Value>, Error> {
        let props = node_of(cx, id)?.1;
        Ok(props
            .into_iter()
            .find(|(k, _)| Some(*k) == prop)
            .map(|(_, v)| v))
    };
    let (va, vb) = (value(a)?, value(b)?);
    let same = match (va, vb) {
        (Some(x), Some(y)) => match (key(&x), key(&y)) {
            (Some(kx), Some(ky)) => kx == ky,
            _ => x == y,
        },
        _ => false,
    };
    Ok(Value::Float(if same { 1.0 } else { 0.0 }))
}
