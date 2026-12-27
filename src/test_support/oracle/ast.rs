//! The statements of the query oracles and their text in GQL and in Cypher
//! 25 (rmp #467, #468).
//!
//! A statement is a tree, as in SQLancer's `common/ast/newast` and
//! GDBMeter's `cypher/ast` (SQLancer @ `a513c87`, GDBMeter @ `1a743f7`,
//! both MIT, studied only), so that it can be evaluated, printed in two
//! languages and shrunk. The tree is the generator's own: it shares nothing
//! with `src/query/ast`.

use std::collections::BTreeSet;

use super::path::{Pat, Prefix, Rules};
use super::typed::Type;
use crate::api::Parameters;
use crate::test_support::r#gen::names::quote;
use crate::types::Value;

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn text(self) -> &'static str {
        match self {
            Cmp::Eq => "=",
            Cmp::Ne => "<>",
            Cmp::Lt => "<",
            Cmp::Le => "<=",
            Cmp::Gt => ">",
            Cmp::Ge => ">=",
        }
    }
}

/// An arithmetic operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

/// The truth value an `IS` predicate asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Truth {
    True,
    False,
    Unknown,
}

/// A Unicode normal form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

impl Form {
    fn text(self) -> &'static str {
        match self {
            Form::Nfc => "NFC",
            Form::Nfd => "NFD",
            Form::Nfkc => "NFKC",
            Form::Nfkd => "NFKD",
        }
    }
}

/// The ends of a value that `TRIM` takes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Leading,
    Trailing,
    Both,
}

/// A numeric function (GF01 to GF03).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Math {
    Abs,
    Mod,
    Floor,
    Ceil,
    Sqrt,
    Power,
    Exp,
    Ln,
    Log10,
    Log,
    Sin,
    Cos,
    Tan,
    Cot,
    Sinh,
    Cosh,
    Tanh,
    Asin,
    Acos,
    Atan,
    Degrees,
    Radians,
}

/// A built-in function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fun {
    CharLength,
    Upper,
    Lower,
    Trim,
    Left,
    Right,
    Normalize(Form),
    Size,
    Cardinality,
    /// `CARDINALITY` of a path: its nodes and edges.
    PathCardinality,
    /// `CARDINALITY` of a record: its fields.
    Fields,
    TrimList,
    PathLength,
    Elements,
    /// `DURATION_BETWEEN`.
    Between,
    /// `DURATION_BETWEEN … YEAR TO MONTH`.
    BetweenMonths,
    /// `DURATION_BETWEEN … DAY TO SECOND`.
    BetweenSeconds,
    AbsDuration,
    Math(Math),
    /// `TRIM([side] [character] FROM string)`; a byte string too.
    TrimOne(Side),
    /// `LTRIM`, `RTRIM` and `BTRIM`.
    TrimSet(Side),
    Xor,
    /// `IS [NOT] DIRECTED`.
    Directed(bool),
    /// `IS [NOT] SOURCE OF`.
    SourceOf(bool),
    /// `IS [NOT] DESTINATION OF`.
    DestinationOf(bool),
    AllDifferent,
    Same,
    /// `ELEMENT_ID(a) = ELEMENT_ID(b)`.
    SameId,
}

/// An aggregate function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Agg {
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    StddevSamp,
    StddevPop,
    Collect,
    /// `PERCENTILE_CONT` when the flag is set, else `PERCENTILE_DISC`, of a
    /// number of hundredths.
    Percentile(bool, u8),
}

/// A test of a simple `CASE`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum When {
    Cmp(Cmp, Expr),
    IsNull(bool),
}

/// A value expression.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    /// A value, written as a parameter when the flag is set or when it has
    /// no literal.
    Lit(Value, bool),
    Var(String),
    Prop(Box<Expr>, String),
    Not(Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    /// `x IS [NOT] truth`.
    IsTruth(Box<Expr>, bool, Truth),
    /// `x IS [NOT] NULL`.
    IsNull(Box<Expr>, bool),
    /// `x IS [NOT] form NORMALIZED`.
    IsNormalized(Box<Expr>, bool, Form),
    Cmp(Cmp, Box<Expr>, Box<Expr>),
    Arith(Op, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Concat(Box<Expr>, Box<Expr>),
    Call(Fun, Vec<Expr>),
    List(Vec<Expr>),
    /// A searched `CASE`; no `ELSE` is NULL.
    Case(Vec<(Expr, Expr)>, Option<Box<Expr>>),
    /// A simple `CASE`.
    Switch(Box<Expr>, Vec<(Vec<When>, Expr)>, Option<Box<Expr>>),
    Coalesce(Vec<Expr>),
    NullIf(Box<Expr>, Box<Expr>),
    Exists(Box<Query>),
    /// `VALUE { … }`.
    Scalar(Box<Query>),
    /// `CARDINALITY(TABLE { … })`: the number of rows.
    Rows(Box<Query>),
    /// `{ … }` as a binding table: a record for each row.
    Table(Box<Query>),
    /// What a definition gives: the graph in use, or the graph (with the
    /// flag) or the table of another variable.
    Object(bool, Option<String>),
    /// `x IS [NOT] LABELED label`.
    IsLabeled(Box<Expr>, bool, Label),
    HasProperty(Box<Expr>, String),
    /// `PATH [n, e, n, …]` of variables.
    PathOf(Vec<String>),
    /// An aggregate; only in the items and the `HAVING` of a result.
    Agg(Agg, bool, Box<Expr>),
    /// A horizontal aggregate (GE09): over the elements of the group
    /// variables, in step, that its operand reads.
    Fold(Agg, bool, Vec<String>, Box<Expr>),
    /// The list of the values of the expression over each element of a group
    /// variable (GQ17).
    Each(String, Box<Expr>),
    /// `LET v = e, … IN e END`.
    Let(Vec<(String, Expr)>, Box<Expr>),
    Cast(Box<Expr>, Type),
    /// `x IS [NOT] TYPED type`.
    IsTyped(Box<Expr>, bool, Type),
    /// `{name: e, …}`.
    Record(Vec<(String, Expr)>),
}

/// A label expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Label {
    Is(String),
    /// `%`, any label.
    Any,
    Not(Box<Label>),
    And(Box<Label>, Box<Label>),
    Or(Box<Label>, Box<Label>),
}

/// What a node and an edge pattern share.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Element {
    pub(crate) var: Option<String>,
    pub(crate) label: Option<Label>,
    pub(crate) props: Vec<(String, Expr)>,
    /// The inline `WHERE`; exclusive with `props` in the grammar.
    pub(crate) cond: Option<Expr>,
}

/// The direction of an edge pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dir {
    Right,
    Left,
    /// `<-[]->`.
    Either,
    /// `-[]-`.
    Any,
}

/// The bounds of a quantifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Quant {
    pub(crate) min: u32,
    pub(crate) max: Option<u32>,
}

/// One step of a path pattern after its start node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step {
    /// An edge, quantified or not, and the node after it.
    Edge(Element, Dir, Option<Quant>, Element),
    /// `((n)-[]->(m)…){q}` and the node after it.
    Group(Element, Vec<(Element, Dir, Element)>, Quant, Element),
}

/// A path search prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Select {
    All,
    Any(u32),
    AnyShortest,
    AllShortest,
    Shortest(u32),
    Groups(u32),
}

/// A path pattern.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Path {
    pub(crate) var: Option<String>,
    pub(crate) select: Option<Select>,
    pub(crate) start: Element,
    pub(crate) steps: Vec<Step>,
    /// A path pattern that `start` and `steps` cannot say, in their place,
    /// with the path mode of its prefix.
    pub(crate) rich: Option<Box<(Prefix, Pat)>>,
}

impl Path {
    /// The most edges of a match, with the iterations of [`Pat::length`].
    fn length(&self, open: &dyn Fn(&Quant) -> u32) -> u32 {
        let edges = |s: &Step| {
            let (each, quant) = match s {
                Step::Edge(_, _, q, _) => (1, q.as_ref()),
                Step::Group(_, inner, q, _) => (inner.len() as u32, Some(q)),
            };
            each.saturating_mul(quant.map_or(1, |q| q.max.unwrap_or_else(|| open(q))))
        };
        match &self.rich {
            Some(rich) => rich.1.length(open),
            None => self.steps.iter().map(edges).fold(0, u32::saturating_add),
        }
    }
}

/// The direction of a sort key, and where NULL goes: by default it is the
/// greatest value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Order {
    pub(crate) desc: bool,
    /// `NULLS FIRST` or `NULLS LAST`.
    pub(crate) nulls_first: Option<bool>,
}

/// A sort key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Sort {
    pub(crate) by: Expr,
    pub(crate) way: Order,
}

impl Sort {
    pub(crate) fn var(v: &str, desc: bool) -> Sort {
        Sort {
            by: Expr::Var(v.to_owned()),
            way: Order {
                desc,
                nulls_first: None,
            },
        }
    }

    /// The variable, when the key is one.
    pub(crate) fn name(&self) -> Option<&str> {
        match &self.by {
            Expr::Var(v) => Some(v),
            _ => None,
        }
    }
}

/// A set operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetOp {
    /// `UNION`, `EXCEPT` and `INTERSECT`, each with `ALL` or `DISTINCT`.
    Union(bool),
    Except(bool),
    Intersect(bool),
    Otherwise,
}

impl SetOp {
    pub(super) const ALL: [SetOp; 7] = [
        SetOp::Union(true),
        SetOp::Union(false),
        SetOp::Except(true),
        SetOp::Except(false),
        SetOp::Intersect(true),
        SetOp::Intersect(false),
        SetOp::Otherwise,
    ];

    /// The construct of an operand of `op` that is in braces and has the
    /// operator `inner`.
    pub(super) fn in_braces(inner: SetOp, op: SetOp) -> String {
        format!("{} in braces in {}", inner.text(), op.text())
    }

    fn text(self) -> &'static str {
        match self {
            SetOp::Union(true) => "UNION ALL",
            SetOp::Union(false) => "UNION",
            SetOp::Except(true) => "EXCEPT ALL",
            SetOp::Except(false) => "EXCEPT DISTINCT",
            SetOp::Intersect(true) => "INTERSECT ALL",
            SetOp::Intersect(false) => "INTERSECT",
            SetOp::Otherwise => "OTHERWISE",
        }
    }

    /// Its feature codes; `UNION` is GQ03 in both forms.
    fn code(self) -> &'static str {
        match self {
            SetOp::Union(true) => "GQ03 ALL",
            SetOp::Union(false) => "GQ03 DISTINCT",
            SetOp::Except(true) => "GQ05",
            SetOp::Except(false) => "GQ04",
            SetOp::Intersect(true) => "GQ07",
            SetOp::Intersect(false) => "GQ06",
            SetOp::Otherwise => "GQ02",
        }
    }
}

/// The order and the page of a result or of a statement.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Page {
    pub(crate) keys: Vec<Sort>,
    pub(crate) offset: Option<u64>,
    pub(crate) limit: Option<u64>,
}

/// A result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Return {
    pub(crate) distinct: bool,
    pub(crate) items: Vec<(Expr, String)>,
    /// `GROUP BY` these variables: only they are read outside an aggregate.
    pub(crate) group: Option<Vec<String>>,
    /// Only with `select`.
    pub(crate) having: Option<Expr>,
    /// Written as `SELECT … FROM CURRENT_GRAPH MATCH …`: the statement is
    /// then one `MATCH` and this result.
    pub(crate) select: bool,
    pub(crate) page: Page,
}

/// An item of `SET`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SetItem {
    Prop(String, String, Expr),
    All(String, Vec<(String, Expr)>),
    Label(String, String),
}

impl SetItem {
    /// The variable of the element it changes.
    pub(crate) fn variable(&self) -> &str {
        match self {
            SetItem::Prop(v, ..) | SetItem::All(v, _) | SetItem::Label(v, _) => v,
        }
    }
}

/// An item of `REMOVE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoveItem {
    Prop(String, String),
    Label(String, String),
}

/// A node of an `INSERT`: a bound variable, or a new node.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NewEnd {
    Bound(String),
    New(Vec<String>, Vec<(String, Expr)>),
}

/// The label and the properties of an inserted edge, and its other end.
pub(crate) type NewEdge = (String, Vec<(String, Expr)>, NewEnd);

/// A clause.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Clause {
    Match {
        optional: bool,
        /// The match mode and the `KEEP` clause.
        rules: Rules,
        paths: Vec<Path>,
        cond: Option<Expr>,
    },
    Let(Vec<(String, Expr)>),
    Filter(Expr),
    /// `USE` of the graph in use, or of a variable that holds it.
    Use(Option<String>),
    /// With `WITH ORDINALITY`, or `WITH OFFSET` when the flag is set.
    For(String, Expr, Option<(bool, String)>),
    Order(Page),
    Return(Return),
    /// `VALUE v = e …`, first in a statement: the variables are in scope in
    /// all of it.
    Define(Vec<(String, Expr)>),
    /// After a result: the result of another statement over the same
    /// incoming table follows.
    Op(SetOp),
    /// `[OPTIONAL] CALL [(v, …)] { … }`.
    Call {
        optional: bool,
        scope: Option<Vec<String>>,
        body: Box<Query>,
    },
    /// `OPTIONAL { … }` of pattern statements.
    Block(Box<Query>),
    /// `{ … }`: an operand of a set operator that has another operator.
    Braces(Box<Query>),
    /// `NEXT [YIELD name AS alias, …]`, after a result.
    Next(Option<Vec<(String, String)>>),
    /// A new node, or an edge between two ends: `(a)-[:T {…}]->(b)`.
    Insert(NewEnd, Option<NewEdge>),
    Set(Vec<SetItem>),
    Remove(Vec<RemoveItem>),
    /// `[DETACH] DELETE` of the elements that the expressions give.
    Delete(bool, Vec<Expr>),
}

/// A statement: clauses in order.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Query {
    pub(crate) clauses: Vec<Clause>,
}

/// A language to print in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    Gql,
    /// Cypher 25, as Neo4j 2026.09 reads it.
    Cypher,
}

/// The text of `q` in `d` with its parameters, or the construct of `q` that
/// `d` cannot express.
pub(crate) fn print(q: &Query, d: Dialect) -> Result<(String, Parameters), &'static str> {
    let mut p = Printer {
        cypher: d == Dialect::Cypher,
        params: Parameters::new(),
        bound: BTreeSet::new(),
        hidden: 0,
    };
    let text = p.query(q)?;
    Ok((text, p.params))
}

/// Whether `v` is or holds a number that Cypher does not have.
pub(super) fn holds_numeric(v: &Value) -> bool {
    match v {
        Value::Numeric(_) => true,
        Value::List(l) => l.iter().any(holds_numeric),
        Value::Record(r) => r.iter().any(|(_, v)| holds_numeric(v)),
        _ => false,
    }
}

/// A string literal both languages read back unchanged.
fn string_literal(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || matches!(c, '\u{FFFE}' | '\u{FFFF}') => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

pub(super) struct Printer {
    cypher: bool,
    params: Parameters,
    /// The variables in scope, for the translation of `OPTIONAL { … }`.
    bound: BTreeSet<String>,
    /// How many variables the translation has added.
    hidden: usize,
}

pub(super) type Text = Result<String, &'static str>;

impl Printer {
    fn param(&mut self, v: &Value) -> Text {
        if self.cypher && matches!(v, Value::Bytes(_)) {
            return Err("byte string");
        }
        if self.cypher && holds_numeric(v) {
            return Err("a decimal or a wide integer");
        }
        let name = format!("p{}", self.params.len());
        self.params.insert(name.clone(), v.clone());
        Ok(format!("${name}"))
    }

    /// The literal of `v`, `None` when it has none that both languages read
    /// alike.
    fn literal(&self, v: &Value) -> Option<String> {
        let temporal = |gql: &str, cypher: &str| {
            let t = crate::types::temporal::format(v)?;
            // A year outside 0 to 9999 has six digits in lpg's text.
            (!t.starts_with(['+', '-'])).then(|| {
                if self.cypher {
                    format!("{cypher}('{t}')")
                } else {
                    format!("{gql} '{t}'")
                }
            })
        };
        match v {
            // A decimal with a point; one without needs its suffix.
            Value::Numeric(_) if !self.cypher => {
                let Some(t) = super::value::digits(v) else {
                    let (n, _) =
                        (super::value::is_integer(v)).then(|| super::value::ratio(v))??;
                    let n = n.to_string();
                    return Some(if n.starts_with('-') {
                        format!("({n})")
                    } else {
                        n
                    });
                };
                let suffix = if t.contains('.') { "" } else { "M" };
                Some(if t.starts_with('-') {
                    format!("({t}{suffix})")
                } else {
                    format!("{t}{suffix}")
                })
            }
            Value::Null => Some("NULL".to_owned()),
            Value::Bool(b) => Some(if *b { "TRUE" } else { "FALSE" }.to_owned()),
            Value::Int(i) if *i < 0 => Some(format!("({i})")),
            Value::Int(i) => Some(i.to_string()),
            Value::Float(f) if f.is_finite() && f.is_sign_negative() => Some(format!("({f:e})")),
            Value::Float(f) if f.is_finite() => Some(format!("{f:e}")),
            Value::String(s) => Some(string_literal(s)),
            Value::Date(_) => temporal("DATE", "date"),
            Value::LocalTime(_) => temporal("TIME", "localtime"),
            Value::ZonedTime(_) => temporal("TIME", "time"),
            Value::LocalDateTime(_) => temporal("DATETIME", "localdatetime"),
            Value::ZonedDateTime(_) => temporal("DATETIME", "datetime"),
            Value::Duration(d) => {
                let t = d.text();
                Some(if self.cypher {
                    format!("duration('{t}')")
                } else {
                    format!("DURATION '{t}'")
                })
            }
            Value::List(l) => {
                let xs: Option<Vec<String>> = l.iter().map(|x| self.literal(x)).collect();
                Some(format!("[{}]", xs?.join(", ")))
            }
            _ => None,
        }
    }

    fn list(&mut self, xs: &[Expr]) -> Text {
        let xs: Result<Vec<String>, _> = xs.iter().map(|x| self.expr(x)).collect();
        Ok(xs?.join(", "))
    }

    fn else_branch(&mut self, e: Option<&Expr>) -> Text {
        Ok(match e {
            Some(e) => format!(" ELSE {}", self.expr(e)?),
            None => String::new(),
        })
    }

    /// The text of `e`, in parentheses unless it is atomic: the precedence
    /// of the two parsers is not what the oracles check here.
    #[allow(clippy::too_many_lines)]
    pub(super) fn expr(&mut self, e: &Expr) -> Text {
        Ok(match e {
            Expr::Lit(v, param) => match self.literal(v) {
                Some(t) if !*param => t,
                _ => self.param(v)?,
            },
            Expr::Var(v) => v.clone(),
            // Neo4j has no order of byte arrays: their place is a project
            // decision (TS-21), so they are not a shared construct.
            Expr::Prop(_, k) if self.cypher && k == "bs" => return Err("byte string"),
            Expr::Prop(_, k) if self.cypher && k == "n" => return Err("a decimal"),
            Expr::Prop(x, k) => format!("{}.{}", self.primary(x)?, quote_plain(k)),
            Expr::Not(x) => format!("(NOT {})", self.expr(x)?),
            Expr::And(a, b) => format!("({} AND {})", self.expr(a)?, self.expr(b)?),
            Expr::Or(a, b) => format!("({} OR {})", self.expr(a)?, self.expr(b)?),
            Expr::IsTruth(x, not, t) => {
                let x = self.primary(x)?;
                let is = if *not { "IS NOT" } else { "IS" };
                if self.cypher {
                    // Cypher has no truth-value predicate.
                    let test = match t {
                        Truth::True => format!("coalesce({x}, false)"),
                        Truth::False => format!("coalesce(NOT {x}, false)"),
                        Truth::Unknown => format!("({x} IS NULL)"),
                    };
                    if *not { format!("(NOT {test})") } else { test }
                } else {
                    let t = match t {
                        Truth::True => "TRUE",
                        Truth::False => "FALSE",
                        Truth::Unknown => "UNKNOWN",
                    };
                    format!("({x} {is} {t})")
                }
            }
            Expr::IsNull(x, not) => {
                format!(
                    "({} IS {}NULL)",
                    self.primary(x)?,
                    if *not { "NOT " } else { "" }
                )
            }
            Expr::IsNormalized(x, not, f) => format!(
                "({} IS {}{} NORMALIZED)",
                self.primary(x)?,
                if *not { "NOT " } else { "" },
                f.text()
            ),
            Expr::Cmp(op, a, b) => {
                format!("({} {} {})", self.expr(a)?, op.text(), self.expr(b)?)
            }
            Expr::Arith(op, a, b) => {
                let op = match op {
                    Op::Add => "+",
                    Op::Sub => "-",
                    Op::Mul => "*",
                    Op::Div => "/",
                };
                format!("({} {op} {})", self.expr(a)?, self.expr(b)?)
            }
            Expr::Neg(x) => format!("(-{})", self.expr(x)?),
            Expr::Concat(a, b) => match super::eval::per_element(e) {
                Some((v, x)) if self.cypher => self.expr(&Expr::Each(v, Box::new(x)))?,
                _ => format!("({} || {})", self.expr(a)?, self.expr(b)?),
            },
            Expr::Call(f, xs) => self.call(*f, xs)?,
            Expr::List(xs) => format!("[{}]", self.list(xs)?),
            Expr::Case(ws, other) => {
                let mut out = String::from("CASE");
                for (c, r) in ws {
                    out.push_str(&format!(" WHEN {} THEN {}", self.expr(c)?, self.expr(r)?));
                }
                format!("{out}{} END", self.else_branch(other.as_deref())?)
            }
            Expr::Switch(x, ws, other) => {
                let operand = self.unsigned(x)?;
                let mut out = format!("CASE {operand}");
                for (tests, r) in ws {
                    let mut texts = Vec::new();
                    for t in tests {
                        texts.push(match t {
                            When::Cmp(Cmp::Eq, x) => self.unsigned(x)?,
                            When::Cmp(op, x) => format!("{} {}", op.text(), self.expr(x)?),
                            When::IsNull(false) => "IS NULL".to_owned(),
                            When::IsNull(true) => "IS NOT NULL".to_owned(),
                        });
                    }
                    out.push_str(&format!(
                        " WHEN {} THEN {}",
                        texts.join(", "),
                        self.expr(r)?
                    ));
                }
                format!("{out}{} END", self.else_branch(other.as_deref())?)
            }
            Expr::Coalesce(xs) => format!("COALESCE({})", self.list(xs)?),
            Expr::NullIf(a, b) => format!("NULLIF({}, {})", self.expr(a)?, self.expr(b)?),
            Expr::Exists(q) => format!("EXISTS {{ {} }}", self.query(q)?),
            Expr::Scalar(q) => {
                let q = self.query(q)?;
                if self.cypher {
                    // The generator makes subqueries of at most one row.
                    format!("head(COLLECT {{ {q} }})")
                } else {
                    format!("VALUE {{ {q} }}")
                }
            }
            Expr::Rows(q) if self.cypher => format!("COUNT {{ {} }}", self.query(q)?),
            Expr::Rows(q) => format!("CARDINALITY(TABLE {{ {} }})", self.query(q)?),
            Expr::Table(_) | Expr::Object(..) | Expr::IsLabeled(..) | Expr::HasProperty(..)
                if self.cypher =>
            {
                return Err("a construct of GQL only");
            }
            Expr::Table(q) => format!("{{ {} }}", self.query(q)?),
            Expr::Object(_, v) => v.clone().unwrap_or_else(|| "CURRENT_GRAPH".to_owned()),
            Expr::IsLabeled(x, not, l) => format!(
                "({} IS {}LABELED {})",
                self.expr(x)?,
                if *not { "NOT " } else { "" },
                label(l)
            ),
            Expr::HasProperty(x, k) => {
                format!("PROPERTY_EXISTS({}, {})", self.expr(x)?, quote_plain(k))
            }
            Expr::PathOf(vars) => {
                if self.cypher {
                    return Err("path value constructor");
                }
                format!("PATH[{}]", vars.join(", "))
            }
            Expr::Cast(..) | Expr::IsTyped(..) if self.cypher => {
                return Err("CAST or IS TYPED");
            }
            Expr::Let(defs, x) if self.cypher => {
                if x.aggregates() || defs.iter().any(|(_, e)| e.aggregates()) {
                    return Err("an aggregate in LET … IN");
                }
                // One element of a list is a variable for the expression.
                let mut out = self.expr(x)?;
                for (v, e) in defs.iter().rev() {
                    out = format!("head([{v} IN [{}] | {out}])", self.expr(e)?);
                }
                out
            }
            Expr::Let(defs, x) => {
                let mut texts = Vec::new();
                for (v, e) in defs {
                    texts.push(format!("{v} = {}", self.expr(e)?));
                }
                format!("LET {} IN {} END", texts.join(", "), self.expr(x)?)
            }
            Expr::Cast(x, t) => format!("CAST({} AS {})", self.expr(x)?, t.text()),
            Expr::IsTyped(x, not, t) => format!(
                "({} IS {}TYPED {})",
                self.primary(x)?,
                if *not { "NOT " } else { "" },
                t.text()
            ),
            Expr::Record(fs) => format!("{{{}}}", self.fields(fs)?),
            Expr::Agg(Agg::CountStar, _, _) => "COUNT(*)".to_owned(),
            // A group variable of Cypher is the list of its elements.
            Expr::Each(v, x) if self.cypher => format!("[{v} IN {v} | {}]", self.expr(x)?),
            Expr::Fold(kind, false, vars, x) if self.cypher && vars.len() == 1 => {
                let (v, x) = (&vars[0], self.expr(x)?);
                let values = format!("[y__ IN [{v} IN {v} | {x}] WHERE y__ IS NOT NULL]");
                match kind {
                    Agg::CountStar => format!("size({v})"),
                    Agg::Count => format!("size({values})"),
                    Agg::Collect => values,
                    Agg::Sum => format!(
                        "CASE WHEN size({values}) = 0 THEN null \
                         ELSE reduce(s__ = 0, y__ IN {values} | s__ + y__) END"
                    ),
                    Agg::Min => format!("coll.min({values})"),
                    Agg::Max => format!("coll.max({values})"),
                    _ => return Err("a horizontal aggregate without a Cypher form"),
                }
            }
            Expr::Fold(..) if self.cypher => {
                return Err("a horizontal aggregate without a Cypher form");
            }
            Expr::Each(_, x) => self.expr(x)?,
            Expr::Fold(kind, distinct, _, x) => {
                self.expr(&Expr::Agg(*kind, *distinct, x.clone()))?
            }
            Expr::Agg(kind, distinct, x) => {
                let x = self.expr(x)?;
                let d = if *distinct { "DISTINCT " } else { "" };
                let (gql, cypher) = match kind {
                    Agg::CountStar | Agg::Count => ("COUNT", "count"),
                    Agg::Sum => ("SUM", "sum"),
                    Agg::Avg => ("AVG", "avg"),
                    Agg::Min => ("MIN", "min"),
                    Agg::Max => ("MAX", "max"),
                    Agg::StddevSamp => ("STDDEV_SAMP", "stDev"),
                    Agg::StddevPop => ("STDDEV_POP", "stDevP"),
                    Agg::Collect => ("COLLECT_LIST", "collect"),
                    Agg::Percentile(true, _) => ("PERCENTILE_CONT", "percentileCont"),
                    Agg::Percentile(false, _) => ("PERCENTILE_DISC", "percentileDisc"),
                };
                if let Agg::Percentile(_, p) = kind {
                    let name = if self.cypher { cypher } else { gql };
                    return Ok(format!("{name}({d}{x}, {}.{:02})", p / 100, p % 100));
                }
                if !self.cypher {
                    return Ok(format!("{gql}({d}{x})"));
                }
                // Neo4j's `sum` of nothing is 0 and its `stDev` of one value
                // 0.0; in GQL a set function other than COUNT of too few
                // values is NULL (TS-21, "SUM over no row is NULL").
                match kind {
                    Agg::Sum => format!("CASE WHEN count({x}) = 0 THEN null ELSE sum({d}{x}) END"),
                    Agg::StddevSamp => {
                        format!("CASE WHEN count({d}{x}) < 2 THEN null ELSE stDev({d}{x}) END")
                    }
                    _ => format!("{cypher}({d}{x})"),
                }
            }
        })
    }

    /// The text of `e` as a primary: a function call is not one.
    /// An operand of a simple `CASE`, where the grammar takes no
    /// parentheses and no sign: a literal that needs them is a parameter.
    fn unsigned(&mut self, e: &Expr) -> Text {
        let text = self.expr(e)?;
        match e {
            Expr::Lit(v, false) if text.starts_with(['(', '-']) => {
                self.expr(&Expr::Lit(v.clone(), true))
            }
            _ => Ok(text),
        }
    }

    fn primary(&mut self, e: &Expr) -> Text {
        let text = self.expr(e)?;
        Ok(match e {
            Expr::Var(_) | Expr::Prop(..) => text,
            _ => format!("({text})"),
        })
    }

    fn call(&mut self, f: Fun, xs: &[Expr]) -> Text {
        if self.cypher {
            let args = self.list(xs)?;
            return Ok(match f {
                Fun::Xor => format!("({} XOR {})", self.expr(&xs[0])?, self.expr(&xs[1])?),
                Fun::Math(_)
                | Fun::TrimOne(_)
                | Fun::TrimSet(_)
                | Fun::Directed(_)
                | Fun::SourceOf(_)
                | Fun::DestinationOf(_)
                | Fun::AllDifferent
                | Fun::Same
                | Fun::SameId => return Err("a function of GQL only"),
                Fun::CharLength => format!("char_length({args})"),
                Fun::Upper => format!("upper({args})"),
                Fun::Lower => format!("lower({args})"),
                Fun::Trim => format!("trim(BOTH ' ' FROM {args})"),
                Fun::Left => format!("left({args})"),
                Fun::Right => format!("right({args})"),
                Fun::Normalize(form) => format!("normalize({args}, {})", form.text()),
                Fun::Size | Fun::Cardinality => format!("size({args})"),
                Fun::PathLength => format!("length({args})"),
                Fun::PathCardinality => {
                    format!("(size(nodes({args})) + size(relationships({args})))")
                }
                Fun::Fields => format!("size(keys({args}))"),
                Fun::Between => format!("duration.between({args})"),
                Fun::BetweenMonths => format!("duration.inMonths({args})"),
                Fun::BetweenSeconds => format!("duration.inSeconds({args})"),
                Fun::TrimList => return Err("TRIM of a list"),
                Fun::Elements => return Err("ELEMENTS"),
                Fun::AbsDuration => return Err("ABS of a duration"),
            });
        }
        let args = self.list(xs)?;
        Ok(match f {
            Fun::CharLength => format!("CHAR_LENGTH({args})"),
            Fun::Upper => format!("UPPER({args})"),
            Fun::Lower => format!("LOWER({args})"),
            Fun::Trim | Fun::TrimList => format!("TRIM({args})"),
            Fun::Left => format!("LEFT({args})"),
            Fun::Right => format!("RIGHT({args})"),
            Fun::Normalize(form) => format!("NORMALIZE({args}, {})", form.text()),
            Fun::Size => format!("SIZE({args})"),
            Fun::Cardinality | Fun::PathCardinality | Fun::Fields => {
                format!("CARDINALITY({args})")
            }
            Fun::PathLength => format!("PATH_LENGTH({args})"),
            Fun::Elements => format!("ELEMENTS({args})"),
            Fun::Between => format!("DURATION_BETWEEN({args})"),
            Fun::BetweenMonths => format!("DURATION_BETWEEN({args}) YEAR TO MONTH"),
            Fun::BetweenSeconds => format!("DURATION_BETWEEN({args}) DAY TO SECOND"),
            Fun::AbsDuration => format!("ABS({args})"),
            Fun::Math(m) => format!("{}({args})", format!("{m:?}").to_uppercase()),
            Fun::TrimOne(side) => {
                let side = format!("{side:?}").to_uppercase();
                match xs {
                    [c, s] => format!("TRIM({side} {} FROM {})", self.expr(c)?, self.expr(s)?),
                    _ => format!("TRIM({side} FROM {args})"),
                }
            }
            Fun::TrimSet(Side::Leading) => format!("LTRIM({args})"),
            Fun::TrimSet(Side::Trailing) => format!("RTRIM({args})"),
            Fun::TrimSet(Side::Both) => format!("BTRIM({args})"),
            Fun::Xor => format!("({} XOR {})", self.expr(&xs[0])?, self.expr(&xs[1])?),
            Fun::Directed(not) => format!("({args} IS {}DIRECTED)", if not { "NOT " } else { "" }),
            Fun::SourceOf(not) | Fun::DestinationOf(not) => format!(
                "({} IS {}{} OF {})",
                self.expr(&xs[0])?,
                if not { "NOT " } else { "" },
                match f {
                    Fun::SourceOf(_) => "SOURCE",
                    _ => "DESTINATION",
                },
                self.expr(&xs[1])?
            ),
            Fun::AllDifferent => format!("ALL_DIFFERENT({args})"),
            Fun::Same => format!("SAME({args})"),
            Fun::SameId => format!(
                "(ELEMENT_ID({}) = ELEMENT_ID({}))",
                self.expr(&xs[0])?,
                self.expr(&xs[1])?
            ),
        })
    }

    pub(super) fn element(&mut self, e: &Element) -> Text {
        let mut out = e.var.clone().unwrap_or_default();
        if let Some(l) = &e.label {
            out.push(':');
            out.push_str(&label(l));
        }
        if !e.props.is_empty() {
            out.push_str(&format!(" {{{}}}", self.fields(&e.props)?));
        } else if let Some(c) = &e.cond {
            out.push_str(&format!(" WHERE {}", self.expr(c)?));
        }
        Ok(out)
    }

    fn fields(&mut self, fields: &[(String, Expr)]) -> Text {
        let mut out = Vec::new();
        for (k, x) in fields {
            out.push(format!("{}: {}", quote_plain(k), self.expr(x)?));
        }
        Ok(out.join(", "))
    }

    fn edge(&mut self, e: &Element, d: Dir) -> Text {
        let x = self.element(e)?;
        Ok(match d {
            Dir::Right => format!("-[{x}]->"),
            Dir::Left => format!("<-[{x}]-"),
            // Cypher writes both with one form.
            Dir::Either if !self.cypher => format!("<-[{x}]->"),
            Dir::Either | Dir::Any => format!("-[{x}]-"),
        })
    }

    fn path(&mut self, p: &Path) -> Text {
        let mut out = String::new();
        if let Some(v) = &p.var {
            out.push_str(&format!("{v} = "));
        }
        if let Some(rich) = &p.rich {
            if self.cypher {
                return Err("a path pattern without a Cypher form");
            }
            out.push_str(&rich.0.text());
            out.push_str(&self.pat(&rich.1, false)?);
            return Ok(out);
        }
        if let Some(s) = p.select {
            out.push_str(&match s {
                Select::All => "ALL ".to_owned(),
                Select::Any(1) => "ANY ".to_owned(),
                Select::Any(k) => format!("ANY {k} "),
                Select::AnyShortest => "ANY SHORTEST ".to_owned(),
                Select::AllShortest => "ALL SHORTEST ".to_owned(),
                Select::Shortest(k) => format!("SHORTEST {k} "),
                Select::Groups(k) => format!("SHORTEST {k} GROUPS "),
            });
        }
        out.push_str(&format!("({})", self.element(&p.start)?));
        for s in &p.steps {
            match s {
                Step::Edge(e, d, q, n) => {
                    out.push_str(&self.edge(e, *d)?);
                    out.push_str(&q.map(quantifier).unwrap_or_default());
                    out.push_str(&format!("({})", self.element(n)?));
                }
                Step::Group(first, steps, q, n) => {
                    out.push_str(&format!(" (({})", self.element(first)?));
                    for (e, d, m) in steps {
                        out.push_str(&self.edge(e, *d)?);
                        out.push_str(&format!("({})", self.element(m)?));
                    }
                    out.push_str(&format!("){} ({})", quantifier(*q), self.element(n)?));
                }
            }
        }
        Ok(out)
    }

    fn matches(&mut self, rules: &Rules, paths: &[Path], cond: Option<&Expr>) -> Text {
        if self.cypher && paths.len() > 1 && paths.iter().any(|p| p.select.is_some()) {
            // Neo4j refuses a selective path pattern beside another one.
            return Err("a selective path pattern beside another");
        }
        let texts: Result<Vec<String>, _> = paths.iter().map(|p| self.path(p)).collect();
        if self.cypher && (rules.keep.is_some() || rules.only.is_some()) {
            return Err("KEEP or YIELD of a graph pattern");
        }
        let (mut mode, keep) = rules.text();
        if self.cypher && rules.repeatable == Some(false) {
            mode = "DIFFERENT RELATIONSHIPS ";
        }
        let mut out = format!("MATCH {mode}{}{keep}", texts?.join(", "));
        if let Some(c) = cond {
            out.push_str(&format!(" WHERE {}", self.expr(c)?));
        }
        if let Some(only) = &rules.only {
            out.push_str(&format!(" YIELD {}", only.join(", ")));
        }
        Ok(out)
    }

    fn page(&mut self, p: &Page) -> Text {
        let mut out = String::new();
        if !p.keys.is_empty() {
            let mut keys = Vec::new();
            for k in &p.keys {
                let nulls = match k.way.nulls_first {
                    // The equivalent key of Cypher, which has no `NULLS`.
                    Some(first) if self.cypher => {
                        let by = self.primary(&k.by)?;
                        let desc = if first { " DESC" } else { "" };
                        keys.push(format!("({by} IS NULL){desc}"));
                        ""
                    }
                    Some(true) => " NULLS FIRST",
                    Some(false) => " NULLS LAST",
                    None => "",
                };
                let desc = if k.way.desc { " DESC" } else { "" };
                keys.push(format!("{}{desc}{nulls}", self.expr(&k.by)?));
            }
            out.push_str(&format!(" ORDER BY {}", keys.join(", ")));
        }
        if let Some(n) = p.offset {
            out.push_str(&format!(" OFFSET {n}"));
        }
        if let Some(n) = p.limit {
            out.push_str(&format!(" LIMIT {n}"));
        }
        Ok(out)
    }

    /// A result with `GROUP BY` in Cypher, which groups by the items: the
    /// groups first, then the items over them.
    fn grouped(&mut self, r: &Return, keys: &[String]) -> Text {
        let (mut groups, mut items) = (keys.to_vec(), Vec::new());
        // One group without a key, also of no row.
        groups.push("count(*) AS size__".to_owned());
        for (e, alias) in &r.items {
            let x = self.expr(e)?;
            if e.aggregates() {
                groups.push(format!("{x} AS {alias}__"));
                items.push(format!("{alias}__ AS {alias}"));
            } else {
                items.push(format!("{x} AS {alias}"));
            }
        }
        let having = match &r.having {
            Some(h) => {
                groups.push(format!("{} AS having__", self.expr(h)?));
                " WHERE having__"
            }
            None => "",
        };
        Ok(format!(
            "WITH {}{having} RETURN {}{}{}",
            groups.join(", "),
            if r.distinct { "DISTINCT " } else { "" },
            items.join(", "),
            self.page(&r.page)?
        ))
    }

    fn result(&mut self, r: &Return) -> Text {
        // Cypher sorts only by an aggregate that the result has.
        if self.cypher && r.page.keys.iter().any(|k| k.by.aggregates()) {
            return Err("an aggregate in a sort key");
        }
        if let (true, Some(keys)) = (self.cypher, &r.group) {
            return self.grouped(r, keys);
        }
        let mut items = Vec::new();
        for (e, alias) in &r.items {
            items.push(format!("{} AS {alias}", self.expr(e)?));
        }
        let distinct = if r.distinct { "DISTINCT " } else { "" };
        let group = match &r.group {
            Some(keys) if keys.is_empty() => " GROUP BY ()".to_owned(),
            Some(keys) => format!(" GROUP BY {}", keys.join(", ")),
            None => String::new(),
        };
        let page = self.page(&r.page)?;
        if let Some(h) = &r.having {
            let aliases: Vec<&str> = r.items.iter().map(|(_, a)| a.as_str()).collect();
            return Ok(format!(
                "WITH {distinct}{}, {} AS having__ WHERE having__ RETURN {}{page}",
                items.join(", "),
                self.expr(h)?,
                aliases.join(", ")
            ));
        }
        Ok(format!(
            "RETURN {distinct}{}{group}{page}",
            items.join(", ")
        ))
    }

    fn end(&mut self, e: &NewEnd) -> Text {
        Ok(match e {
            NewEnd::Bound(v) => format!("({v})"),
            NewEnd::New(labels, props) => {
                let labels: Vec<String> = labels.iter().map(|l| quote_plain(l)).collect();
                let labels = if labels.is_empty() {
                    String::new()
                } else {
                    format!(":{}", labels.join("&"))
                };
                format!("({labels} {{{}}})", self.fields(props)?)
            }
        })
    }

    pub(crate) fn query(&mut self, q: &Query) -> Text {
        if let [
            Clause::Match {
                rules,
                paths,
                cond,
                optional: false,
            },
            Clause::Return(r),
        ] = q.clauses.as_slice()
            && r.select
            && !self.cypher
        {
            let mut items = Vec::new();
            for (e, alias) in &r.items {
                items.push(format!("{} AS {alias}", self.expr(e)?));
            }
            let mut out = format!(
                "SELECT {}{} FROM CURRENT_GRAPH {}",
                if r.distinct { "DISTINCT " } else { "" },
                items.join(", "),
                self.matches(rules, paths, cond.as_ref())?
            );
            if let Some(keys) = &r.group {
                let keys = match keys.is_empty() {
                    true => "()".to_owned(),
                    false => keys.join(", "),
                };
                out.push_str(&format!(" GROUP BY {keys}"));
            }
            if let Some(h) = &r.having {
                out.push_str(&format!(" HAVING {}", self.expr(h)?));
            }
            out.push_str(&self.page(&r.page)?);
            return Ok(out);
        }
        if !self.cypher {
            return self.clauses(&q.clauses, &BTreeSet::new());
        }
        let outer = self.bound.clone();
        let text = self.composite(&q.clauses, &outer);
        self.bound = outer;
        text
    }

    /// The clauses of a statement in Cypher. A set operator that Cypher lacks
    /// is written with the number of times that each operand gives a row.
    fn composite(&mut self, clauses: &[Clause], outer: &BTreeSet<String>) -> Text {
        let end = (clauses.iter())
            .position(|c| matches!(c, Clause::Next(_)))
            .unwrap_or(clauses.len());
        let lacks = |c: &Clause| match c {
            Clause::Op(op) => !matches!(op, SetOp::Union(_)),
            c => matches!(c, Clause::Braces(_)),
        };
        if clauses[end..].iter().any(lacks) {
            // Its operands read a table of several rows.
            return Err("a set operator but UNION after NEXT");
        }
        if !clauses.iter().any(lacks) {
            return self.clauses(clauses, outer);
        }
        let (first, rest) = clauses.split_at(end);
        let Some(op) = first.iter().find_map(|c| match c {
            Clause::Op(op) => Some(*op),
            _ => None,
        }) else {
            return Err("a statement in braces");
        };
        // The definitions are in scope in every operand.
        let own = first.iter().take_while(|c| matches!(c, Clause::Define(_)));
        let (defs, first) = first.split_at(own.count());
        if !defs.is_empty() && (matches!(op, SetOp::Union(_)) || !rest.is_empty()) {
            return Err("a value definition of several results");
        }
        let defined = self.clauses(defs, outer)?;
        let inner = self.bound.clone();
        let mut names: Vec<String> = Vec::new();
        let mut operands = Vec::new();
        for operand in first.split(|c| matches!(c, Clause::Op(_))) {
            self.bound.clone_from(&inner);
            let text = match operand {
                [Clause::Braces(q)] => self.query(q)?,
                operand => self.clauses(operand, outer)?,
            };
            names = columns(operand);
            operands.push(text);
        }
        let list = |f: &dyn Fn(usize, &String) -> String| {
            let all: Vec<String> = names.iter().enumerate().map(|(i, n)| f(i, n)).collect();
            all.join(", ")
        };
        let kept = list(&|_, n| format!("{n} AS {n}"));
        let several = operands.len();
        let calls = operands.iter().enumerate().map(|(i, text)| match op {
            SetOp::Union(_) => format!("CALL (*) {{ {text} }} RETURN {kept}"),
            _ => format!("CALL (*) {{ {text} }} RETURN {kept}, {i} AS k__"),
        });
        let calls: Vec<String> = calls.collect();
        let count = |i: usize| format!("sum(CASE k__ WHEN {i} THEN 1 ELSE 0 END) AS n{i}__");
        let counts: Vec<String> = (0..several).map(count).collect();
        let counted = format!(
            "CALL (*) {{ {} }} WITH {}, {}",
            calls.join(" UNION ALL "),
            names.join(", "),
            counts.join(", ")
        );
        let others = |f: &dyn Fn(usize) -> String, by: &str| {
            let all: Vec<String> = (1..several).map(f).collect();
            all.join(by)
        };
        let mut out = match op {
            SetOp::Union(_) => calls.join(&format!(" {} ", op.text())),
            SetOp::Except(false) => {
                let none = others(&|i| format!("n{i}__ = 0"), " AND ");
                format!("{counted} WHERE n0__ > 0 AND {none} RETURN {kept}")
            }
            SetOp::Intersect(false) => {
                let each = others(&|i| format!("n{i}__ > 0"), " AND ");
                format!("{counted} WHERE n0__ > 0 AND {each} RETURN {kept}")
            }
            SetOp::Except(true) => {
                let left = others(&|i| format!("n{i}__"), " - ");
                format!("{counted} UNWIND range(1, n0__ - {left}) AS u__ RETURN {kept}")
            }
            SetOp::Intersect(true) => {
                let all = others(&|i| format!("n{i}__"), ", ");
                format!(
                    "{counted} UNWIND range(1, reduce(m__ = n0__, x__ IN [{all}] | \
                     CASE WHEN x__ < m__ THEN x__ ELSE m__ END)) AS u__ RETURN {kept}"
                )
            }
            SetOp::Otherwise => {
                let row = names.join(", ");
                let rows = |i| format!("collect(CASE k__ WHEN {i} THEN [{row}] END) AS n{i}__");
                let rows: Vec<String> = (0..several).map(rows).collect();
                let when = |i| format!("WHEN size(n{i}__) > 0 THEN n{i}__");
                let when: Vec<String> = (0..several).map(when).collect();
                format!(
                    "CALL (*) {{ {} }} WITH {} UNWIND CASE {} ELSE [] END AS u__ RETURN {}",
                    calls.join(" UNION ALL "),
                    rows.join(", "),
                    when.join(" "),
                    list(&|i, n| format!("u__[{i}] AS {n}"))
                )
            }
        };
        if !defs.is_empty() {
            out = format!("{defined} {out}");
        }
        self.bound.clone_from(outer);
        self.bound.extend(names);
        if !rest.is_empty() {
            out.push(' ');
            out.push_str(&self.clauses(rest, outer)?);
        }
        Ok(out)
    }

    /// The variables in scope after `c`; `outer` are those of the statement
    /// around, `start` those that each operand of a set operator starts with.
    fn follow(&mut self, c: &Clause, outer: &BTreeSet<String>, start: &mut BTreeSet<String>) {
        match c {
            Clause::Match { paths, .. } => self.bound.extend(super::eval::pattern_variables(paths)),
            Clause::Let(defs) | Clause::Define(defs) => {
                self.bound.extend(defs.iter().map(|(v, _)| v.clone()));
            }
            Clause::For(v, _, count) => {
                self.bound.insert(v.clone());
                self.bound.extend(count.iter().map(|(_, n)| n.clone()));
            }
            Clause::Return(_) => {
                self.bound.clone_from(outer);
                self.bound.extend(columns(std::slice::from_ref(c)));
            }
            Clause::Call { .. } => self.bound.extend(columns(std::slice::from_ref(c))),
            Clause::Block(q) => self.bound.extend(super::eval::query_variables(q)),
            Clause::Op(_) => self.bound.clone_from(start),
            Clause::Next(names) => {
                if let Some(names) = names {
                    self.bound.clone_from(outer);
                    self.bound.extend(names.iter().map(|(_, a)| a.clone()));
                }
                start.clone_from(&self.bound);
            }
            _ => {}
        }
    }

    /// The text of `clauses`, one after the other.
    #[allow(clippy::too_many_lines)]
    fn clauses(&mut self, clauses: &[Clause], outer: &BTreeSet<String>) -> Text {
        let mut start = self.bound.clone();
        // What each operand of the statement starts with: Cypher has no
        // YIELD after NEXT.
        let mut renamed = String::new();
        let mut out = Vec::new();
        for (at, c) in clauses.iter().enumerate() {
            out.push(match c {
                Clause::Match {
                    optional,
                    rules,
                    paths,
                    cond,
                } => format!(
                    "{}{}",
                    if *optional { "OPTIONAL " } else { "" },
                    self.matches(rules, paths, cond.as_ref())?
                ),
                Clause::Let(defs) => {
                    let mut texts = Vec::new();
                    for (v, e) in defs {
                        texts.push(format!("{v} = {}", self.expr(e)?));
                    }
                    format!("LET {}", texts.join(", "))
                }
                Clause::Filter(e) => format!("FILTER {}", self.expr(e)?),
                Clause::Use(_) if self.cypher => return Err("USE"),
                Clause::Use(g) => format!("USE {}", g.as_deref().unwrap_or("CURRENT_GRAPH")),
                Clause::For(v, e, Some((offset, n))) if self.cypher => {
                    self.hidden += 1;
                    let (h, e) = (self.hidden, self.expr(e)?);
                    let from = if *offset { "" } else { " + 1" };
                    format!(
                        "LET l{h}__ = {e} UNWIND CASE WHEN l{h}__ IS NULL THEN [] \
                         ELSE range(0, size(l{h}__) - 1) END AS i{h}__ \
                         LET {v} = l{h}__[i{h}__], {n} = i{h}__{from}"
                    )
                }
                Clause::For(v, e, _) if self.cypher => format!("UNWIND {} AS {v}", self.expr(e)?),
                Clause::For(v, e, count) => {
                    let count = match count {
                        Some((false, n)) => format!(" WITH ORDINALITY {n}"),
                        Some((true, n)) => format!(" WITH OFFSET {n}"),
                        None => String::new(),
                    };
                    format!("FOR {v} IN {}{count}", self.expr(e)?)
                }
                // The definitions are in scope after a result too.
                Clause::Define(_)
                    if self.cypher
                        && (at > 0
                            || (clauses.iter())
                                .any(|c| matches!(c, Clause::Next(_) | Clause::Op(_)))) =>
                {
                    return Err("a value definition of several results");
                }
                Clause::Define(defs) if self.cypher => {
                    let mut texts = Vec::new();
                    for (v, e) in defs {
                        texts.push(format!("LET {v} = {}", self.expr(e)?));
                    }
                    texts.join(" ")
                }
                Clause::Define(defs) => {
                    let mut texts = Vec::new();
                    for (v, e) in defs {
                        let kind = match e {
                            Expr::Object(true, _) => "GRAPH",
                            Expr::Table(_) | Expr::Object(false, _) => "TABLE",
                            _ => "VALUE",
                        };
                        texts.push(format!("{kind} {v} = {}", self.expr(e)?));
                    }
                    texts.join(" ")
                }
                Clause::Op(op) => format!("{}{renamed}", op.text()),
                Clause::Call {
                    optional,
                    scope,
                    body,
                } => {
                    let scope = match scope {
                        Some(vars) => format!("({}) ", vars.join(", ")),
                        None if self.cypher => "(*) ".to_owned(),
                        None => String::new(),
                    };
                    let optional = if *optional { "OPTIONAL " } else { "" };
                    format!("{optional}CALL {scope}{{ {} }}", self.query(body)?)
                }
                Clause::Block(q) if self.cypher => {
                    let mut new = super::eval::query_variables(q);
                    new.retain(|v| !self.bound.contains(v));
                    let mut new: Vec<String> = new.iter().map(|v| format!("{v} AS {v}")).collect();
                    if new.is_empty() {
                        self.hidden += 1;
                        new.push(format!("1 AS u{}__", self.hidden));
                    }
                    format!(
                        "OPTIONAL CALL (*) {{ {} RETURN {} }}",
                        self.query(q)?,
                        new.join(", ")
                    )
                }
                Clause::Block(q) => format!("OPTIONAL {{ {} }}", self.query(q)?),
                Clause::Braces(q) => format!("{{ {} }}", self.query(q)?),
                Clause::Order(p) if self.cypher => format!("WITH *{}", self.page(p)?),
                Clause::Order(p) => self.page(p)?.trim_start().to_owned(),
                Clause::Return(r) => {
                    if r.having.is_some() && !self.cypher {
                        return Err("HAVING outside SELECT");
                    }
                    self.result(r)?
                }
                Clause::Next(None) => {
                    renamed.clear();
                    "NEXT".to_owned()
                }
                Clause::Next(Some(names)) => {
                    let texts: Vec<String> =
                        names.iter().map(|(n, a)| format!("{n} AS {a}")).collect();
                    if self.cypher {
                        renamed = format!(" WITH {}", texts.join(", "));
                        format!("NEXT{renamed}")
                    } else {
                        format!("NEXT YIELD {}", texts.join(", "))
                    }
                }
                Clause::Insert(a, None) => format!("INSERT {}", self.end(a)?),
                Clause::Insert(a, Some((ty, props, b))) => {
                    let fields = self.fields(props)?;
                    format!(
                        "INSERT {}-[:{} {{{fields}}}]->{}",
                        self.end(a)?,
                        quote_plain(ty),
                        self.end(b)?
                    )
                }
                Clause::Set(items) => {
                    let mut texts = Vec::new();
                    for i in items {
                        texts.push(match i {
                            SetItem::Prop(v, k, e) => {
                                format!("{v}.{} = {}", quote_plain(k), self.expr(e)?)
                            }
                            SetItem::All(v, fs) => format!("{v} = {{{}}}", self.fields(fs)?),
                            SetItem::Label(v, l) => format!("{v}:{}", quote_plain(l)),
                        });
                    }
                    format!("SET {}", texts.join(", "))
                }
                Clause::Remove(items) => {
                    let texts: Vec<String> = items
                        .iter()
                        .map(|i| match i {
                            RemoveItem::Prop(v, k) => format!("{v}.{}", quote_plain(k)),
                            RemoveItem::Label(v, l) => format!("{v}:{}", quote_plain(l)),
                        })
                        .collect();
                    format!("REMOVE {}", texts.join(", "))
                }
                Clause::Delete(detach, items) => {
                    let texts: Result<Vec<String>, _> =
                        items.iter().map(|x| self.expr(x)).collect();
                    let detach = if *detach { "DETACH " } else { "" };
                    format!("{detach}DELETE {}", texts?.join(", "))
                }
            });
            if self.cypher {
                self.follow(c, outer, &mut start);
            }
        }
        Ok(out.join(" "))
    }
}

/// The names of the columns that `clauses` give in the end.
fn columns(clauses: &[Clause]) -> Vec<String> {
    match clauses.last() {
        Some(Clause::Return(r)) => r.items.iter().map(|(_, a)| a.clone()).collect(),
        Some(Clause::Braces(q) | Clause::Call { body: q, .. }) => columns(&q.clauses),
        _ => Vec::new(),
    }
}

pub(super) fn quantifier(q: Quant) -> String {
    match (q.min, q.max) {
        (0, None) => "*".to_owned(),
        (1, None) => "+".to_owned(),
        (a, Some(b)) if a == b => format!("{{{a}}}"),
        (a, Some(b)) => format!("{{{a},{b}}}"),
        (a, None) => format!("{{{a},}}"),
    }
}

/// `name` as it is when it is one of the plain names of this module's
/// schema, else delimited: `YEAR` and other component names are reserved
/// words of GQL.
pub(crate) fn quote_plain(name: &str) -> String {
    const PLAIN: [&str; 8] = ["uid", "dt", "zt", "du", "pt", "bs", "A", "B"];
    if PLAIN.contains(&name) || (name.len() == 1 && name.is_ascii()) {
        name.to_owned()
    } else {
        quote(name)
    }
}

pub(super) fn label(l: &Label) -> String {
    match l {
        Label::Is(n) => quote_plain(n),
        Label::Any => "%".to_owned(),
        Label::Not(x) => format!("!{}", label_atom(x)),
        Label::And(a, b) => format!("{}&{}", label_atom(a), label_atom(b)),
        Label::Or(a, b) => format!("{}|{}", label_atom(a), label_atom(b)),
    }
}

fn label_atom(l: &Label) -> String {
    match l {
        Label::Is(_) | Label::Any => label(l),
        _ => format!("({})", label(l)),
    }
}

impl Expr {
    /// The direct subexpressions that do not belong to a nested query.
    pub(crate) fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Lit(..)
            | Expr::Var(_)
            | Expr::Exists(_)
            | Expr::Scalar(_)
            | Expr::Rows(_)
            | Expr::Table(_)
            | Expr::Object(..)
            | Expr::PathOf(_) => {
                vec![]
            }
            Expr::Prop(x, _)
            | Expr::Not(x)
            | Expr::IsTruth(x, ..)
            | Expr::IsNull(x, _)
            | Expr::IsNormalized(x, ..)
            | Expr::IsLabeled(x, ..)
            | Expr::HasProperty(x, _)
            | Expr::Neg(x)
            | Expr::Agg(_, _, x)
            | Expr::Cast(x, _)
            | Expr::IsTyped(x, ..)
            | Expr::Each(_, x)
            | Expr::Fold(_, _, _, x) => vec![x],
            Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Cmp(_, a, b)
            | Expr::Arith(_, a, b)
            | Expr::Concat(a, b)
            | Expr::NullIf(a, b) => vec![a, b],
            Expr::Call(_, xs) | Expr::List(xs) | Expr::Coalesce(xs) => xs.iter().collect(),
            Expr::Let(ds, x) => ds.iter().map(|(_, e)| e).chain([&**x]).collect(),
            Expr::Record(fs) => fs.iter().map(|(_, e)| e).collect(),
            Expr::Case(ws, o) => ws
                .iter()
                .flat_map(|(c, r)| [c, r])
                .chain(o.as_deref())
                .collect(),
            Expr::Switch(x, ws, o) => std::iter::once(&**x)
                .chain(ws.iter().flat_map(|(ts, r)| {
                    ts.iter()
                        .filter_map(|t| match t {
                            When::Cmp(_, x) => Some(x),
                            When::IsNull(_) => None,
                        })
                        .chain(std::iter::once(r))
                }))
                .chain(o.as_deref())
                .collect(),
        }
    }

    pub(super) fn children_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Expr::Lit(..)
            | Expr::Var(_)
            | Expr::Exists(_)
            | Expr::Scalar(_)
            | Expr::Rows(_)
            | Expr::Table(_)
            | Expr::Object(..)
            | Expr::PathOf(_) => {
                vec![]
            }
            Expr::Prop(x, _)
            | Expr::Not(x)
            | Expr::IsTruth(x, ..)
            | Expr::IsNull(x, _)
            | Expr::IsNormalized(x, ..)
            | Expr::IsLabeled(x, ..)
            | Expr::HasProperty(x, _)
            | Expr::Neg(x)
            | Expr::Agg(_, _, x)
            | Expr::Cast(x, _)
            | Expr::IsTyped(x, ..)
            | Expr::Each(_, x)
            | Expr::Fold(_, _, _, x) => vec![x],
            Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Cmp(_, a, b)
            | Expr::Arith(_, a, b)
            | Expr::Concat(a, b)
            | Expr::NullIf(a, b) => vec![a, b],
            Expr::Call(_, xs) | Expr::List(xs) | Expr::Coalesce(xs) => xs.iter_mut().collect(),
            Expr::Let(ds, x) => ds.iter_mut().map(|(_, e)| e).chain([&mut **x]).collect(),
            Expr::Record(fs) => fs.iter_mut().map(|(_, e)| e).collect(),
            Expr::Case(ws, o) => ws
                .iter_mut()
                .flat_map(|(c, r)| [c, r])
                .chain(o.as_deref_mut())
                .collect(),
            Expr::Switch(x, ws, o) => std::iter::once(&mut **x)
                .chain(ws.iter_mut().flat_map(|(ts, r)| {
                    ts.iter_mut()
                        .filter_map(|t| match t {
                            When::Cmp(_, x) => Some(x),
                            When::IsNull(_) => None,
                        })
                        .chain(std::iter::once(r))
                }))
                .chain(o.as_deref_mut())
                .collect(),
        }
    }

    /// Calls `f` on this expression and every one inside it, nested queries
    /// included.
    pub(crate) fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) => q.walk(f),
            _ => self.children().into_iter().for_each(|x| x.walk(f)),
        }
    }

    pub(crate) fn walk_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        f(self);
        match self {
            Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) => q.walk_mut(f),
            _ => self.children_mut().into_iter().for_each(|x| x.walk_mut(f)),
        }
    }

    /// Whether an aggregate is in the expression.
    pub(crate) fn aggregates(&self) -> bool {
        matches!(self, Expr::Agg(..)) || self.children().into_iter().any(Expr::aggregates)
    }
}

/// The optional features of GQL that a construct of [`Query::features`] with
/// another name is.
const CODES: &[(&str, &str)] = &[
    ("path variable", "G004"),
    ("GQ16", "GA07"),
    ("GQ03 ALL", "GQ03"),
    ("GQ03 DISTINCT", "GQ03"),
    ("INSERT", "GD01"),
    ("SET", "GD01"),
    ("REMOVE", "GD01"),
    ("DELETE", "GD01"),
    ("DETACH DELETE", "GD01"),
    ("fold Count", "GE09"),
    ("fold Max", "GE09"),
    ("fold Min", "GE09"),
    ("fold Sum", "GE09"),
    ("DELETE VALUE", "GD03"),
    ("PATH", "GE06"),
    ("function PathLength", "GF04"),
    ("function Elements", "GF04"),
    ("aggregate Collect", "GF10"),
    ("aggregate Collect DISTINCT", "GF10"),
    ("aggregate StddevPop", "GF10"),
    ("aggregate StddevPop DISTINCT", "GF10"),
    ("aggregate StddevSamp", "GF10"),
    ("aggregate StddevSamp DISTINCT", "GF10"),
    ("function Cardinality", "GF12"),
    ("function PathCardinality", "GF12"),
    ("function Fields", "GF12"),
    ("function Rows", "GF12"),
    ("function Size", "GF13"),
    ("GP02", "GP01"),
    ("GP03", "GP01"),
    ("FILTER", "GQ08"),
    ("LET", "GQ09"),
    ("FOR", "GQ10"),
    ("GQ11", "GQ10"),
    ("GQ24", "GQ10"),
    ("OFFSET", "GQ12"),
    ("LIMIT", "GQ13"),
    ("VALUE", "GQ18"),
    ("NEXT", "GQ20"),
    ("NEXT YIELD", "GQ20"),
];

impl Element {
    pub(super) fn exprs_mut(&mut self) -> Vec<&mut Expr> {
        self.props
            .iter_mut()
            .map(|(_, e)| e)
            .chain(&mut self.cond)
            .collect()
    }
}

impl Path {
    /// The elements of the pattern, in order.
    pub(crate) fn elements_mut(&mut self) -> Vec<&mut Element> {
        if let Some(rich) = &mut self.rich {
            return rich.1.elements_mut();
        }
        let mut out = vec![&mut self.start];
        for s in &mut self.steps {
            match s {
                Step::Edge(e, _, _, n) => out.extend([e, n]),
                Step::Group(a, steps, _, n) => {
                    out.push(a);
                    for (e, _, m) in steps {
                        out.extend([e, m]);
                    }
                    out.push(n);
                }
            }
        }
        out
    }
}

impl Path {
    /// The expressions of the pattern.
    pub(super) fn exprs_mut(&mut self) -> Vec<&mut Expr> {
        if self.rich.is_none() {
            let elements = self.elements_mut().into_iter();
            return elements.flat_map(Element::exprs_mut).collect();
        }
        (self.rich.iter_mut())
            .flat_map(|rich| rich.1.exprs_mut())
            .collect()
    }
}

impl Clause {
    /// The expressions of the clause.
    pub(crate) fn exprs_mut(&mut self) -> Vec<&mut Expr> {
        match self {
            Clause::Match { paths, cond, .. } => paths
                .iter_mut()
                .flat_map(Path::exprs_mut)
                .chain(cond)
                .collect(),
            Clause::Let(ds) | Clause::Define(ds) => ds.iter_mut().map(|(_, e)| e).collect(),
            Clause::Use(_) => vec![],
            Clause::Filter(e) | Clause::For(_, e, _) => vec![e],
            Clause::Return(r) => r
                .items
                .iter_mut()
                .map(|(e, _)| e)
                .chain(&mut r.having)
                .chain(r.page.keys.iter_mut().map(|k| &mut k.by))
                .collect(),
            Clause::Order(p) => p.keys.iter_mut().map(|k| &mut k.by).collect(),
            Clause::Call { body: q, .. } | Clause::Block(q) | Clause::Braces(q) => {
                q.clauses.iter_mut().flat_map(Clause::exprs_mut).collect()
            }
            Clause::Insert(a, rest) => {
                let mut out = Vec::new();
                if let NewEnd::New(_, fs) = a {
                    out.extend(fs.iter_mut().map(|(_, e)| e));
                }
                if let Some((_, fs, b)) = rest {
                    out.extend(fs.iter_mut().map(|(_, e)| e));
                    if let NewEnd::New(_, fs) = b {
                        out.extend(fs.iter_mut().map(|(_, e)| e));
                    }
                }
                out
            }
            Clause::Set(items) => items
                .iter_mut()
                .flat_map(|i| match i {
                    SetItem::Prop(_, _, e) => vec![e],
                    SetItem::All(_, fs) => fs.iter_mut().map(|(_, e)| e).collect(),
                    SetItem::Label(..) => vec![],
                })
                .collect(),
            Clause::Delete(_, items) => items.iter_mut().collect(),
            Clause::Op(_) | Clause::Next(_) | Clause::Remove(_) => vec![],
        }
    }

    /// Whether the clause changes the graph.
    pub(crate) fn writes(&self) -> bool {
        matches!(
            self,
            Clause::Insert(..) | Clause::Set(_) | Clause::Remove(_) | Clause::Delete(..)
        )
    }
}

impl Query {
    pub(crate) fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        let mut q = self.clone();
        for c in &mut q.clauses {
            for e in c.exprs_mut() {
                e.walk(f);
            }
        }
    }

    pub(crate) fn walk_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        for c in &mut self.clauses {
            for e in c.exprs_mut() {
                e.walk_mut(f);
            }
        }
    }

    /// Whether a value of the statement may be a decimal or an integer
    /// beyond 64 bits.
    #[cfg(feature = "bolt")]
    pub(crate) fn numeric(&self) -> bool {
        let mut out = false;
        self.walk(&mut |e| {
            out |= match e {
                Expr::Lit(v, _) => holds_numeric(v),
                Expr::Prop(_, k) => k == "n",
                Expr::Cast(_, t) => t.numeric(),
                _ => false,
            }
        });
        out
    }

    /// The constructs the statement uses, as the coverage tests count them.
    pub(crate) fn features(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        self.clause_features(&mut out);
        self.walk(&mut |e| {
            let several = |q: &Query| {
                let all = q.clauses.iter();
                all.filter(|c| matches!(c, Clause::Match { .. })).count()
            };
            if matches!(e, Expr::Exists(q) if several(q) > 1) {
                out.insert("GQ22".to_owned());
            }
            // A comparison of the property `m`, which holds a value of any type,
            // or of two paths; an operation on a float.
            let of = |x: &Expr, keys: &[&str]| matches!(x, Expr::Prop(_, k) if keys.contains(&k.as_str()));
            let path = |x: &Expr| matches!(x, Expr::Var(v) if v.starts_with('p'));
            match e {
                Expr::Cmp(_, a, b) if of(a, &["m"]) || of(b, &["m"]) => {
                    out.insert("GA04".to_owned());
                }
                Expr::Cmp(_, a, b) if path(a) && path(b) => {
                    out.insert("GA09".to_owned());
                }
                Expr::Arith(_, a, b) if of(a, &["f", "g"]) || of(b, &["f", "g"]) => {
                    out.insert("GA01".to_owned());
                }
                _ => {}
            }
            match e {
                Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) => q.clause_features(&mut out),
                Expr::Cast(_, t) | Expr::IsTyped(_, _, t) => t.features(&mut |s| {
                    out.insert(s.to_owned());
                }),
                _ => {}
            }
            let name = match e {
                Expr::Lit(_, true) => "parameter".to_owned(),
                Expr::Lit(..) => "literal".to_owned(),
                Expr::Var(_) => "variable".to_owned(),
                Expr::Prop(x, _) if matches!(**x, Expr::Var(_)) => "property".to_owned(),
                Expr::Prop(..) => "component".to_owned(),
                Expr::Not(_) => "NOT".to_owned(),
                Expr::And(..) => "AND".to_owned(),
                Expr::Or(..) => "OR".to_owned(),
                Expr::IsTruth(_, _, t) => format!("IS {t:?}"),
                Expr::IsNull(..) => "IS NULL".to_owned(),
                Expr::IsNormalized(..) => "IS NORMALIZED".to_owned(),
                Expr::Table(_) => "GP10".to_owned(),
                Expr::Object(true, _) => "GP12".to_owned(),
                Expr::Object(false, _) => "GP09".to_owned(),
                Expr::IsLabeled(..) => "G111".to_owned(),
                Expr::HasProperty(..) => "G115".to_owned(),
                Expr::Call(Fun::Math(m), _) => {
                    out.insert(format!("function {m:?}"));
                    use Math::{Abs, Ceil, Exp, Floor, Ln, Log, Log10, Mod, Power, Sqrt};
                    match m {
                        Abs | Mod | Floor | Ceil | Sqrt | Power | Exp => "GF01",
                        Ln | Log10 | Log => "GF03",
                        _ => "GF02",
                    }
                    .to_owned()
                }
                Expr::Call(Fun::TrimOne(_), xs)
                    if matches!(xs.last(), Some(Expr::Lit(Value::Bytes(_), _)))
                        || matches!(xs.last(), Some(Expr::Prop(_, k)) if k == "bs") =>
                {
                    "GF07".to_owned()
                }
                Expr::Call(Fun::TrimOne(_), _) => "GF06".to_owned(),
                Expr::Call(Fun::TrimSet(_), _) => "GF05".to_owned(),
                Expr::Call(Fun::Xor, _) => "GE07".to_owned(),
                Expr::Call(Fun::Directed(_), _) => "G110".to_owned(),
                Expr::Call(Fun::SourceOf(_) | Fun::DestinationOf(_), _) => "G112".to_owned(),
                Expr::Call(Fun::AllDifferent, _) => "G113".to_owned(),
                Expr::Call(Fun::Same, _) => "G114".to_owned(),
                Expr::Call(Fun::SameId, _) => "G100".to_owned(),
                Expr::Agg(Agg::Percentile(..), ..) => "GF11".to_owned(),
                Expr::Cmp(op, ..) => format!("compare {op:?}"),
                Expr::Arith(op, ..) => format!("arithmetic {op:?}"),
                Expr::Neg(_) => "unary minus".to_owned(),
                Expr::Concat(..) if super::eval::per_element(e).is_some() => "GQ17 ||".to_owned(),
                Expr::Concat(..) => "concatenation".to_owned(),
                Expr::Call(Fun::Normalize(_), _) => "function Normalize".to_owned(),
                Expr::Call(f, _) => format!("function {f:?}"),
                Expr::List(_) => "list".to_owned(),
                Expr::Case(..) => "searched CASE".to_owned(),
                Expr::Switch(..) => "simple CASE".to_owned(),
                Expr::Coalesce(_) => "COALESCE".to_owned(),
                Expr::NullIf(..) => "NULLIF".to_owned(),
                Expr::Exists(_) => "EXISTS".to_owned(),
                Expr::Scalar(_) => "VALUE".to_owned(),
                Expr::Rows(_) => "function Rows".to_owned(),
                Expr::PathOf(_) => "PATH".to_owned(),
                Expr::Agg(k, true, _) => format!("aggregate {k:?} DISTINCT"),
                Expr::Agg(k, false, _) => format!("aggregate {k:?}"),
                Expr::Fold(k, ..) => format!("fold {k:?}"),
                Expr::Each(..) => "GQ17".to_owned(),
                Expr::Let(..) => "GE03".to_owned(),
                Expr::Cast(..) => "GA05".to_owned(),
                Expr::IsTyped(..) => "GA06".to_owned(),
                Expr::Record(_) => "record".to_owned(),
            };
            out.insert(name);
        });
        let codes = CODES.iter().filter(|(name, _)| out.contains(*name));
        let codes: Vec<String> = codes.map(|(_, code)| (*code).to_owned()).collect();
        out.extend(codes);
        out
    }

    /// The path patterns of each `MATCH`, those of nested blocks included.
    pub(super) fn patterns<'a>(&'a self, out: &mut Vec<&'a Vec<Path>>) {
        for c in &self.clauses {
            match c {
                Clause::Match { paths, .. } => out.push(paths),
                Clause::Call { body: q, .. } | Clause::Block(q) | Clause::Braces(q) => {
                    q.patterns(out);
                }
                _ => {}
            }
        }
    }

    /// The most edges that a path of a pattern may have, subqueries
    /// included; a quantifier without a maximum counts as `u32::MAX`.
    pub(crate) fn longest_path(&self) -> u32 {
        self.path_length(&|_| u32::MAX)
    }

    /// The most edges of the paths that a search over walks visits before
    /// every state is one it has seen: one more iteration than the minimum
    /// of a quantifier without a maximum.
    pub(crate) fn reach(&self) -> u32 {
        self.path_length(&|q| q.min.saturating_add(1))
    }

    /// Whether a pattern has the match mode REPEATABLE ELEMENTS.
    pub(crate) fn repeats(&self) -> bool {
        self.features().contains("G003")
    }

    /// The path patterns that are joined with each other in the statement or
    /// in one of its subqueries, those of consecutive `MATCH`es included. Of
    /// each, the most edges that a search visits, and whether it may repeat
    /// them. A subquery may run for each row of the statement around it, so
    /// the patterns of the statement count with its own (rmp #657).
    pub(super) fn joins(&self) -> Vec<Vec<(u32, bool)>> {
        fn block(q: &Query, out: &mut Vec<(u32, bool)>) {
            for c in &q.clauses {
                match c {
                    Clause::Match { rules, paths, .. } => out.extend(paths.iter().map(|p| {
                        match rules.repeats() && rules.prefix(p).walk() {
                            true => (p.length(&|q| q.min.saturating_add(1)), true),
                            false => (p.length(&|_| u32::MAX), false),
                        }
                    })),
                    Clause::Call { body: q, .. } | Clause::Block(q) | Clause::Braces(q) => {
                        block(q, out);
                    }
                    _ => {}
                }
            }
        }
        let of = |q: &Query| {
            let mut out = Vec::new();
            block(q, &mut out);
            out
        };
        let around = of(self);
        let mut all = vec![around.clone()];
        self.walk(&mut |e| {
            if let Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) = e {
                all.push([&around[..], &of(q)].concat());
            }
        });
        all
    }

    fn path_length(&self, open: &dyn Fn(&Quant) -> u32) -> u32 {
        let of = |q: &Query| {
            let mut all = Vec::new();
            q.patterns(&mut all);
            let paths = all.into_iter().flatten();
            paths.map(|p| p.length(open)).max().unwrap_or(0)
        };
        let mut longest = of(self);
        self.walk(&mut |e| {
            if let Expr::Exists(q) | Expr::Scalar(q) | Expr::Rows(q) | Expr::Table(q) = e {
                longest = longest.max(of(q));
            }
        });
        longest
    }

    fn clause_features(&self, out: &mut BTreeSet<String>) {
        let page = |p: &Page, add: &mut dyn FnMut(&str)| {
            if !p.keys.is_empty() {
                add("ORDER BY");
            }
            if p.keys.iter().any(|k| k.way.desc) {
                add("ORDER BY DESC");
            }
            if p.keys.iter().any(|k| k.way.nulls_first.is_some()) {
                add("GA03");
            }
            if p.keys.iter().any(|k| k.name().is_none()) {
                add("GQ14");
            }
            if p.offset.is_some() {
                add("OFFSET");
            }
            if p.limit.is_some() {
                add("LIMIT");
            }
        };
        for c in &self.clauses {
            let mut add = |s: &str| {
                out.insert(s.to_owned());
            };
            match c {
                Clause::Match {
                    optional,
                    rules,
                    paths,
                    cond,
                } => {
                    rules.features(paths, &mut add);
                    add(if *optional { "OPTIONAL MATCH" } else { "MATCH" });
                    if cond.is_some() {
                        add("WHERE");
                    }
                    if paths.len() > 1 {
                        add("several path patterns");
                    }
                    for p in paths {
                        if p.var.is_some() {
                            add("path variable");
                        }
                        if let Some(s) = p.select {
                            add(match s {
                                Select::All => "ALL paths",
                                Select::Any(_) => "ANY k",
                                Select::AnyShortest => "ANY SHORTEST",
                                Select::AllShortest => "ALL SHORTEST",
                                Select::Shortest(_) => "SHORTEST k",
                                Select::Groups(_) => "SHORTEST k GROUPS",
                            });
                        }
                        for s in &p.steps {
                            match s {
                                Step::Edge(_, d, q, _) => {
                                    add(match d {
                                        Dir::Right => "edge right",
                                        Dir::Left => "edge left",
                                        Dir::Either => "edge left or right",
                                        Dir::Any => "edge any direction",
                                    });
                                    match q {
                                        Some(Quant { max: None, .. }) => add("unbounded edge"),
                                        Some(_) => add("bounded edge"),
                                        None => {}
                                    }
                                }
                                Step::Group(_, _, q, _) => {
                                    add("quantified path");
                                    if q.max.is_none() {
                                        add("unbounded path");
                                    }
                                }
                            }
                        }
                        for e in p.clone().elements_mut() {
                            match &e.label {
                                Some(Label::Is(_)) => add("label"),
                                Some(Label::Any) => add("G074"),
                                Some(Label::Not(_)) => add("label NOT"),
                                Some(Label::And(..)) => add("label AND"),
                                Some(Label::Or(..)) => add("label OR"),
                                None => {}
                            }
                            if !e.props.is_empty() {
                                add("element properties");
                            }
                            if e.cond.is_some() {
                                add("element WHERE");
                            }
                        }
                    }
                }
                Clause::Let(_) => add("LET"),
                Clause::Filter(_) => add("FILTER"),
                Clause::Use(_) => add("GQ01"),
                Clause::For(_, Expr::Object(..), _) => add("GQ23"),
                Clause::For(_, _, count) => add(match count {
                    None => "FOR",
                    Some((false, _)) => "GQ11",
                    Some((true, _)) => "GQ24",
                }),
                Clause::Define(defs) => {
                    add("GP17");
                    for (_, e) in defs {
                        match e {
                            Expr::Object(true, _) => {
                                add("GP11");
                                continue;
                            }
                            Expr::Object(false, _) | Expr::Table(_) => {
                                add("GP08");
                                continue;
                            }
                            _ => add("GP05"),
                        }
                        let mut subquery = false;
                        e.walk(&mut |e| {
                            subquery |=
                                matches!(e, Expr::Exists(_) | Expr::Scalar(_) | Expr::Rows(_));
                        });
                        add(if subquery { "GP07" } else { "GP06" });
                    }
                }
                Clause::Op(op) => add(op.code()),
                Clause::Call {
                    optional,
                    scope,
                    body,
                } => {
                    add(if scope.is_some() { "GP03" } else { "GP02" });
                    if *optional {
                        add("OPTIONAL CALL");
                    }
                    body.clause_features(out);
                    continue;
                }
                Clause::Block(q) => {
                    add("GQ21");
                    q.clause_features(out);
                    continue;
                }
                Clause::Braces(q) => {
                    add("operand in braces");
                    let operator = |q: &Query| {
                        q.clauses.iter().find_map(|c| match c {
                            Clause::Op(op) => Some(*op),
                            _ => None,
                        })
                    };
                    if let (Some(inner), Some(op)) = (operator(q), operator(self)) {
                        add(&SetOp::in_braces(inner, op));
                    }
                    q.clause_features(out);
                    continue;
                }
                Clause::Order(p) => {
                    add("ORDER BY statement");
                    page(p, &mut add);
                }
                Clause::Return(r) => {
                    add(if r.select { "SELECT" } else { "RETURN" });
                    if r.distinct {
                        add("DISTINCT");
                    }
                    if r.having.is_some() {
                        add("HAVING");
                    }
                    if r.group.is_some() {
                        add("GQ15");
                    }
                    let grouped = r.items.iter().any(|(e, _)| e.aggregates());
                    if grouped && r.items.iter().any(|(e, _)| !e.aggregates()) {
                        add("grouping");
                    }
                    page(&r.page, &mut add);
                    let mut before = false;
                    for k in &r.page.keys {
                        k.by.walk(&mut |e| {
                            before |= matches!(e, Expr::Var(v)
                                if r.items.iter().all(|(_, alias)| alias != v));
                        });
                    }
                    if before {
                        add("GQ16");
                    }
                    if r.page.keys.iter().any(|k| k.by.aggregates()) {
                        add("GF20");
                    }
                }
                Clause::Next(None) => add("NEXT"),
                Clause::Next(Some(_)) => add("NEXT YIELD"),
                Clause::Insert(..) => add("INSERT"),
                Clause::Set(items) => {
                    add("SET");
                    if items.iter().any(|i| matches!(i, SetItem::Label(..))) {
                        add("GD02");
                    }
                }
                Clause::Remove(items) => {
                    add("REMOVE");
                    if items.iter().any(|i| matches!(i, RemoveItem::Label(..))) {
                        add("GD02");
                    }
                }
                Clause::Delete(detach, items) => {
                    add(if *detach { "DETACH DELETE" } else { "DELETE" });
                    if items.iter().any(|x| matches!(x, Expr::Scalar(_))) {
                        add("DELETE VALUE");
                    }
                    if (items.iter()).any(|x| !matches!(x, Expr::Scalar(_) | Expr::Var(_))) {
                        add("GD04");
                    }
                }
            }
        }
    }
}
