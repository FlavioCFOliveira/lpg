//! The bound expression form and its evaluation (rmp #42; [TS-20]
//! "Predicates use three-valued logic"; [TS-21] implementation-defined
//! choices).
//!
//! The binder ([`super::binder`]) turns every value expression into an
//! [`Expr`] whose variables are slots of the statement's row and whose
//! parameters are indexes into its parameter table: no parameter becomes a
//! literal. [`eval`] evaluates an expression over one row of a batch
//! ([`Row`]); what it needs from the graph and the statement (properties,
//! labels, `EXISTS` subqueries, the statement clock) comes through
//! [`Env`].
//!
//! * **Three-valued logic.** A boolean is `Value::Bool` or `Value::Null`
//!   (UNKNOWN). `AND`, `OR`, `NOT` and `IS [NOT] TRUE | FALSE | UNKNOWN`
//!   follow the truth tables of ISO/IEC 39075 (and SQL); filters and `CASE`
//!   branches take only TRUE, and refuse a value that is not a truth value
//!   ([`condition`]).
//! * **Comparison** (IV002, IV010; user decision 2026-10-07): values of
//!   different type groups ([`crate::types::Group`]) are not comparable,
//!   so `=` is FALSE and `<`, `<=`, `>`, `>=` are NULL; integers and floats
//!   are one group and compare exactly. Within a group the order is
//!   [`crate::types::total_cmp`], except that nodes, edges, graphs and
//!   tables have none, nor have two durations or two points unless they are equal (TS-21, "Order comparison within a group"; rmp #474). NaN
//!   equals nothing and orders with nothing (Neo4j: `NaN = NaN` is false).
//! * **Arithmetic** (IA010, IA011, IA025, ID063–ID067): exact `INT64`; an
//!   overflow and `INT64` minimum ÷ −1 raise 22003; a zero divisor of an
//!   exact number raises 22012; integer division truncates toward zero; an
//!   exact number meets a float as a float, and floats follow IEEE 754
//!   (GA01): an overflow is an infinity, 0/0 is NaN. Wider numbers and
//!   decimals: [`crate::types::numeric`]. A value of the wrong type raises
//!   22G03.
//!
//! The evaluator's shape (one recursive `match` over a bound tree that
//! reads a row and an environment, errors as values) follows Oxigraph @
//! `fda6793` `lib/spareval/src/expression.rs` and Grafeo @ `3c23dbe`
//! `crates/grafeo-core/src/execution/operators/filter.rs`, studied only.
//!
//! [TS-20]: ../../../docs/technical-spec/query-engine.md
//! [TS-21]: ../../../docs/technical-spec/values-and-types.md

use std::cmp::Ordering;

pub(crate) mod graph;
pub(crate) mod typed;

use self::graph::GraphOp;
use self::typed::{Conversion, convert, typed};
use super::aggregate::{Accumulator, AggKind};
use super::ast::NormalForm;
use super::functions::{self, Func};
use crate::catalog::TokenKind;
use crate::error::Error;
use crate::gqlstatus::{GqlStatus, codes};
use crate::sync::Arc;
use crate::types::temporal::Zone;
use crate::types::value_type::ValueType;
use crate::types::{Group, Table, Value, limits, numeric, sorted_fields, total_cmp};

/// A slot of the statement's row.
pub(crate) type Slot = usize;

/// The bytes of a value in a list.
const SLOT: u64 = size_of::<Value>() as u64;

/// A comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// An arithmetic operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// A truth value of `IS [NOT] TRUE | FALSE | UNKNOWN`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Truth {
    True,
    False,
    Unknown,
}

/// A label, edge type or property key: its name, and its token if the
/// token table held the name when the statement was bound. A missing token
/// is looked up again when the expression is evaluated, since an earlier
/// statement of the same transaction, or an `INSERT` of the same
/// statement, may have created it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tok {
    /// What the name names.
    pub(crate) kind: TokenKind,
    /// The name.
    pub(crate) name: Arc<str>,
    /// The token, if known at bind time.
    pub(crate) token: Option<u64>,
}

impl Tok {
    /// The token: the bound one, else the current one from `env`.
    pub(crate) fn resolve(&self, env: &dyn Env) -> Option<u64> {
        self.token.or_else(|| env.token(self.kind, &self.name))
    }
}

/// A label expression over an element's tokens: its labels, or an edge's
/// type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LabelTest {
    Label(Tok),
    And(Box<LabelTest>, Box<LabelTest>),
    Or(Box<LabelTest>, Box<LabelTest>),
    Not(Box<LabelTest>),
    /// `%`: any label (G074).
    Any,
}

impl LabelTest {
    /// Whether an element with `tokens` satisfies the expression.
    pub(crate) fn matches(&self, tokens: &[u64], env: &dyn Env) -> bool {
        match self {
            LabelTest::Label(t) => t.resolve(env).is_some_and(|t| tokens.contains(&t)),
            LabelTest::And(a, b) => a.matches(tokens, env) && b.matches(tokens, env),
            LabelTest::Or(a, b) => a.matches(tokens, env) || b.matches(tokens, env),
            LabelTest::Not(a) => !a.matches(tokens, env),
            LabelTest::Any => !tokens.is_empty(),
        }
    }

    /// The test that remains for an element known to have label `label`
    /// (rmp #188: the nodes a label scan of `label` yields): `None` when
    /// every such element satisfies it; a conjunction loses the conjuncts
    /// `label` satisfies; a disjunction is satisfied when one side is; any
    /// other test is kept whole.
    pub(crate) fn given(&self, label: u64) -> Option<LabelTest> {
        match self {
            LabelTest::Any => None,
            LabelTest::Label(t) if t.token == Some(label) => None,
            LabelTest::And(a, b) => match (a.given(label), b.given(label)) {
                (None, None) => None,
                (None, Some(r)) | (Some(r), None) => Some(r),
                (Some(x), Some(y)) => Some(LabelTest::And(Box::new(x), Box::new(y))),
            },
            LabelTest::Or(a, b) if a.given(label).is_none() || b.given(label).is_none() => None,
            _ => Some(self.clone()),
        }
    }

    /// The labels every matching element has: the conjuncts that are
    /// plain labels (for label scans and estimates).
    pub(crate) fn required(&self) -> Vec<Option<u64>> {
        match self {
            LabelTest::Label(t) => vec![t.token],
            LabelTest::And(a, b) => {
                let mut v = a.required();
                v.extend(b.required());
                v
            }
            _ => Vec::new(),
        }
    }
}

/// A bound value expression.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    /// A literal or a folded constant.
    Lit(Value),
    /// Parameter `i` of the statement's parameter table.
    Param(usize),
    /// The value of a slot.
    Slot(Slot),
    /// A property of an element.
    Prop(Box<Expr>, Tok),
    /// Whether an element satisfies a label expression.
    Labels(Box<Expr>, LabelTest),
    /// `NOT`.
    Not(Box<Expr>),
    /// `AND`.
    And(Box<Expr>, Box<Expr>),
    /// `OR`.
    Or(Box<Expr>, Box<Expr>),
    /// `XOR` (GE07).
    Xor(Box<Expr>, Box<Expr>),
    /// An operator over graph elements ([`graph`]).
    Graph(GraphOp, Vec<Expr>),
    /// `IS [NOT] TRUE | FALSE | UNKNOWN`.
    IsTruth(Box<Expr>, bool, Truth),
    /// `IS [NOT] NULL`.
    IsNull(Box<Expr>, bool),
    /// `IS [NOT] [form] NORMALIZED`.
    IsNormalized(Box<Expr>, bool, NormalForm),
    /// `IS [NOT] TYPED type` (GA06): never NULL.
    IsTyped(Box<Expr>, bool, Arc<ValueType>),
    /// The value converted to a declared type: `CAST` (GA05), or an
    /// assignment.
    Convert(Box<Expr>, Conversion, Arc<ValueType>),
    /// A comparison.
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    /// An arithmetic operation.
    Arith(ArithOp, Box<Expr>, Box<Expr>),
    /// Unary minus.
    Neg(Box<Expr>),
    /// Unary plus: the operand, which must be a number or a duration.
    Pos(Box<Expr>),
    /// `||` of character strings, of byte strings, of lists or of paths.
    Concat(Box<Expr>, Box<Expr>),
    /// A function of the function table.
    Call(Func, Vec<Expr>),
    /// A searched `CASE`: the result of the first condition that is TRUE,
    /// else the `ELSE` result.
    Case(Vec<(Expr, Expr)>, Box<Expr>),
    /// `NULLIF(a, b)`: NULL if `a = b` is TRUE, else `a`, evaluated once.
    NullIf(Box<Expr>, Box<Expr>),
    /// A simple `CASE`: the operand, evaluated once; per `WHEN` its tests of
    /// the operand and its result; the `ELSE` result.
    Switch(Box<Expr>, Vec<(Vec<When>, Expr)>, Box<Expr>),
    /// `COALESCE`.
    Coalesce(Vec<Expr>),
    /// A record constructor (GV45); its fields have distinct names.
    Record(Vec<(Arc<str>, Expr)>),
    /// `LET … IN … END` (GE03): the value of the last expression over the row
    /// with each slot set to the value of its definition. No definition sees
    /// another one, and no slot is read outside.
    Let(Vec<(Slot, Expr)>, Box<Expr>),
    /// An expression over each element of group variables (GE09, GQ17): the
    /// slots hold the elements of the lists beside them, in step, and lists
    /// inside those lists are gone through too. The values are folded by the
    /// aggregate function, with or without `DISTINCT`, or make a list of the
    /// shape of the groups.
    Each(Vec<(Slot, Expr)>, Option<(AggKind, bool)>, Box<Expr>),
    /// `EXISTS` subquery `i` of the statement.
    Exists(usize),
    /// Value query expression `VALUE { … }` (GQ18): subquery `i` of the
    /// statement, whose one result column is slot `.1` of its rows.
    ValueQuery(usize, Slot),
    /// The value of the binding variable definition of a slot, which no row
    /// holds (GP17).
    Const(Slot),
    /// `TABLE { … }` (GE02): the binding table of the rows of a subquery, by
    /// index, with the names and the slots of its columns.
    TableQuery(usize, crate::query::exec::table::Columns),
    /// `SESSION_USER` (ID061: the session's principal, a `STRING`).
    SessionUser,
}

/// A `WHEN` operand of a simple `CASE`: a test of the case operand.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum When {
    /// A comparison with a value, the case operand on the left.
    Cmp(CmpOp, Expr),
    /// `IS [NOT] NULL`.
    IsNull(bool),
    /// `IS [NOT] [form] NORMALIZED`.
    IsNormalized(bool, NormalForm),
    /// `IS [NOT] TYPED type`.
    IsTyped(bool, Arc<ValueType>),
    /// `IS [NOT] LABELED` (G111).
    Labels(bool, LabelTest),
    /// `IS [NOT] DIRECTED` (G110).
    Directed(bool),
    /// `IS [NOT] SOURCE OF` an edge, or with `false` second `IS [NOT]
    /// DESTINATION OF` (G112).
    Endpoint(bool, bool, Expr),
}

impl When {
    /// The test with `f` applied to the value it compares with.
    pub(crate) fn map(self, f: impl FnOnce(Expr) -> Expr) -> When {
        match self {
            When::Cmp(op, x) => When::Cmp(op, f(x)),
            When::Endpoint(not, source, x) => When::Endpoint(not, source, f(x)),
            w @ (When::IsNull(_)
            | When::IsNormalized(..)
            | When::Labels(..)
            | When::Directed(_)
            | When::IsTyped(..)) => w,
        }
    }

    /// Whether the test reads the content of the case operand, an element.
    pub(crate) fn reads_content(&self) -> bool {
        match self {
            When::Labels(..) | When::Endpoint(..) | When::Directed(_) => true,
            When::IsTyped(_, t) => t.reads_content(),
            When::Cmp(..) | When::IsNull(_) | When::IsNormalized(..) => false,
        }
    }

    /// The expression the test evaluates besides the case operand.
    pub(crate) fn operand(&self) -> Option<&Expr> {
        match self {
            When::Cmp(_, x) | When::Endpoint(_, _, x) => Some(x),
            When::IsNull(_)
            | When::IsNormalized(..)
            | When::Labels(..)
            | When::Directed(_)
            | When::IsTyped(..) => None,
        }
    }
}

/// The change of one row of a table, one value per column.
pub(crate) type RowChange<'a> = dyn FnMut(&mut [Value], &mut dyn Env) -> Result<(), Error> + 'a;

/// What an expression reads beyond its row.
pub(crate) trait Env {
    /// Parameter `i`.
    fn param(&self, i: usize) -> Value;
    /// Property `key` of the node or edge `element`; NULL if absent.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn property(&mut self, element: &Value, key: u64) -> Result<Value, Error>;
    /// The tokens of the node or edge `element`: its labels, or its type.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn tokens(&mut self, element: &Value) -> Result<Vec<u64>, Error>;
    /// Whether the node or edge `element` satisfies `test`.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn has_labels(&mut self, element: &Value, test: &LabelTest) -> Result<bool, Error>;
    /// Whether `EXISTS` subquery `sub` has a row for `row`.
    ///
    /// # Errors
    ///
    /// The subquery's errors.
    fn exists(&mut self, sub: usize, row: &[Value]) -> Result<bool, Error>;
    /// The value of value query subquery `sub` for `row`: slot `column`
    /// of its one row, NULL if it has no row.
    ///
    /// # Errors
    ///
    /// 22000 if the subquery has more than one row; the subquery's
    /// errors.
    fn value_query(&mut self, sub: usize, column: Slot, row: &[Value]) -> Result<Value, Error>;
    /// The binding table of the rows of subquery `sub` for `row`.
    ///
    /// # Errors
    ///
    /// The subquery's errors; those of the memory and of the spill file.
    fn table_query(
        &mut self,
        sub: usize,
        columns: &crate::query::exec::table::Columns,
        row: &[Value],
    ) -> Result<Value, Error> {
        let _ = (sub, columns, row);
        Err(internal("a subquery without a graph"))
    }
    /// A table of the columns of `t` with its rows, in their order, each
    /// changed by `change`.
    ///
    /// # Errors
    ///
    /// Those of `change`, of the memory and of the spill file.
    fn change_table(
        &mut self,
        t: &Arc<Table>,
        change: &mut RowChange<'_>,
    ) -> Result<Arc<Table>, Error> {
        let _ = (t, change);
        Err(internal("a table converted without a statement"))
    }
    /// The value of the binding variable definition of `slot`.
    ///
    /// # Errors
    ///
    /// 50N00 before it is defined, which no statement can do.
    fn constant(&self, slot: Slot) -> Result<Value, Error> {
        let _ = slot;
        Err(internal("a binding variable read before its definition"))
    }
    /// The closed type of graph `id`; `None` for an open graph.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn graph_type(&mut self, id: u64) -> Result<Option<super::graph_type::GraphType>, Error> {
        let _ = id;
        Err(internal("a graph's type read without a catalog"))
    }
    /// The graph at `path` in the catalog.
    ///
    /// # Errors
    ///
    /// 42002 if there is none; storage errors.
    fn named_graph(&mut self, path: &[Box<str>]) -> Result<u64, Error> {
        let _ = path;
        Err(internal("a graph's name read without a catalog"))
    }
    /// The statement's clock: the instant every current-time function of
    /// one statement reads.
    fn now(&self) -> jiff::Timestamp;
    /// The session's time zone; `None` where no session runs the
    /// expression, which then must not depend on it.
    fn zone(&self) -> Option<&Zone> {
        None
    }
    /// Raises the warning `status` (class 01) for the statement's summary.
    fn warn(&mut self, status: GqlStatus) {
        let _ = status;
    }
    /// The session's principal (ID061).
    fn principal(&self) -> &str;
    /// The token of `name` of `kind`, if the token table holds it.
    fn token(&self, kind: TokenKind, name: &str) -> Option<u64>;
    /// The source and target nodes of the edge `edge`; `None` when no
    /// graph of the statement holds it (rmp #201: `PATH [ … ]`).
    ///
    /// # Errors
    ///
    /// Storage errors; an environment without a graph has none to read.
    fn endpoints(&mut self, edge: &Value) -> Result<Option<(u64, u64)>, Error> {
        let _ = edge;
        Err(internal("an edge read without a graph"))
    }
    /// Whether the edge `edge` has a source and a target node.
    ///
    /// # Errors
    ///
    /// Those of [`Env::endpoints`].
    fn is_directed(&mut self, edge: &Value) -> Result<bool, Error> {
        let _ = edge;
        Err(internal("an edge read without a graph"))
    }
    /// Whether the node or edge `element` is in the graph with index `graph`.
    ///
    /// # Errors
    ///
    /// Storage errors.
    fn is_in(&mut self, element: &Value, graph: usize) -> Result<bool, Error> {
        let _ = (element, graph);
        Err(internal("an element read without a graph"))
    }
    /// Fails when the transaction deleted `element` in a graph of the
    /// statement.
    ///
    /// # Errors
    ///
    /// 22G11; storage errors.
    fn live(&mut self, element: &Value) -> Result<(), Error> {
        let _ = element;
        Ok(())
    }
    /// Charges `bytes` that the evaluation is about to allocate for a
    /// value it builds (rmp #415): every operator and function whose result
    /// has no fixed size asks before it builds it.
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73 when the statement's memory refuses them. An
    /// environment without a statement grants them: a folded constant is
    /// built from the text's literals.
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        let _ = bytes;
        Ok(())
    }
    /// Gives back `bytes` charged that the value built does not keep.
    fn uncharge(&mut self, bytes: u64) {
        let _ = bytes;
    }
    /// Counts `bytes` that the evaluation is about to walk without building
    /// a value, for the statement's status check.
    ///
    /// # Errors
    ///
    /// The status check's: 25N14 once the statement is stopped.
    fn walk(&mut self, bytes: u64) -> Result<(), Error> {
        let _ = bytes;
        Ok(())
    }
    /// Fails when a value of `bytes`, shared parts counted at each
    /// occurrence, is larger than the memory of the statement: such a value
    /// could be neither encoded nor copied (rmp #411).
    ///
    /// # Errors
    ///
    /// 51N72 or 51N73.
    fn check_size(&self, bytes: u64) -> Result<(), Error> {
        let _ = bytes;
        Ok(())
    }
}

/// `v`, a list or a record just built, if it keeps to the limits of a
/// value ([`limits`]; rmp #411).
///
/// # Errors
///
/// 22N11 past the limits; those of [`Env::check_size`].
pub(crate) fn admit(v: Value, env: &dyn Env) -> Result<Value, Error> {
    let bytes = limits::measure(&v, limits::MAX_BYTES)
        .map_err(|r| super::exec::refused(&format!("a {}", type_name(&v)), r))?;
    env.check_size(bytes)?;
    Ok(v)
}

/// An environment without graph, parameters or subqueries: evaluation of
/// constant expressions (folding) and of the expression tests.
#[derive(Default)]
pub(crate) struct NoEnv {
    pub(crate) now: jiff::Timestamp,
    /// The session's zone; `None` when folding: a plan is kept for sessions
    /// of any zone, so a value that needs it is not a constant.
    pub(crate) zone: Option<Zone>,
    /// Whether the evaluation raised a warning. Such an expression is not
    /// folded, or later runs of the plan would not raise it.
    pub(crate) warned: bool,
}

/// The most bytes a constant expression charges at once to be folded.
const MAX_FOLDED: u64 = 16 << 20;

impl Env for NoEnv {
    fn param(&self, _: usize) -> Value {
        Value::Null
    }
    fn property(&mut self, _: &Value, _: u64) -> Result<Value, Error> {
        Err(internal("a property read without a graph"))
    }
    fn tokens(&mut self, _: &Value) -> Result<Vec<u64>, Error> {
        Err(internal("a label read without a graph"))
    }
    fn has_labels(&mut self, _: &Value, _: &LabelTest) -> Result<bool, Error> {
        Err(internal("a label read without a graph"))
    }
    fn exists(&mut self, _: usize, _: &[Value]) -> Result<bool, Error> {
        Err(internal("a subquery without a graph"))
    }
    fn value_query(&mut self, _: usize, _: Slot, _: &[Value]) -> Result<Value, Error> {
        Err(internal("a subquery without a graph"))
    }
    fn now(&self) -> jiff::Timestamp {
        self.now
    }
    /// Refuses a constant much larger than the text that states it, such as
    /// `CAST('a' AS CHAR(4000000000))`: the statement builds it, and is
    /// charged for it, when a row needs it.
    fn charge(&mut self, bytes: u64) -> Result<(), Error> {
        if bytes > MAX_FOLDED {
            return Err(internal("a constant too large to fold"));
        }
        Ok(())
    }
    fn zone(&self) -> Option<&Zone> {
        self.zone.as_ref()
    }
    fn warn(&mut self, _: GqlStatus) {
        self.warned = true;
    }
    fn principal(&self) -> &str {
        ""
    }
    fn token(&self, _: TokenKind, _: &str) -> Option<u64> {
        None
    }
}

/// An internal error (50N00).
pub(crate) fn internal(what: &str) -> Error {
    Error::new(codes::C50N00, format!("internal error: {what}"))
}

/// The 22G03 "invalid value type" error, with Neo4j's cause 22N27.
pub(crate) fn invalid_type(what: &str) -> Error {
    Error::new(codes::C22G03, format!("invalid value type: {what}")).caused_by(Error::new(
        codes::C22N27,
        format!("invalid entity type: {what}"),
    ))
}

/// The 22003 "numeric value out of range" error.
pub(crate) fn out_of_range(what: &str) -> Error {
    Error::new(codes::C22003, format!("numeric value out of range: {what}"))
}

/// The 22012 "division by zero" error, with Neo4j's cause 22N28.
pub(crate) fn division_by_zero() -> Error {
    let cause = "overflow error: the result of a division by zero";
    Error::new(codes::C22012, "division by zero").caused_by(Error::new(codes::C22N28, cause))
}

/// The type name of a value, for messages (IV008).
pub(crate) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NULL",
        Value::Bool(_) => "BOOLEAN",
        Value::Int(_) => "INTEGER",
        Value::Float(_) => "FLOAT",
        Value::Numeric(n) if n.is_integer() => "INTEGER",
        Value::Numeric(n) if n.is_float() => "FLOAT",
        Value::Numeric(_) => "DECIMAL",
        Value::Node(_) => "NODE",
        Value::Edge(_) => "RELATIONSHIP",
        Value::Date(_) => "DATE",
        Value::LocalTime(_) => "LOCAL TIME",
        Value::LocalDateTime(_) => "LOCAL DATETIME",
        Value::ZonedTime(_) => "ZONED TIME",
        Value::ZonedDateTime(_) => "ZONED DATETIME",
        Value::Duration(_) => "DURATION",
        Value::String(_) => "STRING",
        Value::Bytes(_) => "BYTES",
        Value::List(_) => "LIST",
        Value::Record(_) => "RECORD",
        Value::Path(_) => "PATH",
        Value::Point(_) => "POINT",
        Value::Graph(_) => "GRAPH",
        Value::Table(_) => "BINDING TABLE",
    }
}

/// Whether a comparison's result is TRUE. A value that a statement supplies
/// as a condition goes to [`condition`], which refuses one that is not a
/// truth value (rmp #438).
pub(crate) fn is_true(v: &Value) -> bool {
    matches!(v, Value::Bool(true))
}

/// The truth of a search condition's value: TRUE keeps the row, or takes
/// the branch of a `CASE`; FALSE and NULL (unknown) do not.
///
/// # Errors
///
/// 22G03, invalid value type, for a value that is not a boolean
/// (gql-compat `condition/22g03/non-boolean-search-condition`, ISO
/// subclauses 19.1 and 16.13).
pub(crate) fn condition(v: &Value) -> Result<bool, Error> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Null => Ok(false),
        other => Err(invalid_type(&format!(
            "a search condition of {}",
            type_name(other)
        ))),
    }
}

/// A truth value: `Some(b)`, or `None` for UNKNOWN (NULL).
fn truth(v: Value, op: &str) -> Result<Option<bool>, Error> {
    match v {
        Value::Bool(b) => Ok(Some(b)),
        Value::Null => Ok(None),
        other => Err(invalid_type(&format!(
            "{op} needs BOOLEAN operands, not {}",
            type_name(&other)
        ))),
    }
}

fn of_truth(t: Option<bool>) -> Value {
    t.map_or(Value::Null, Value::Bool)
}

/// `a AND b` in three-valued logic.
pub(crate) fn and3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// `a OR b` in three-valued logic.
pub(crate) fn or3(a: Option<bool>, b: Option<bool>) -> Option<bool> {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// `a = b`: `None` for UNKNOWN (IV002).
pub(crate) fn equals(a: &Value, b: &Value) -> Option<bool> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::Float(x), _) | (_, Value::Float(x)) if x.is_nan() => Some(false),
        _ if a.group() != b.group() => Some(false),
        (Value::List(x), Value::List(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut acc = Some(true);
            for (p, q) in x.iter().zip(y.iter()) {
                acc = and3(acc, equals(p, q));
                if acc == Some(false) {
                    break;
                }
            }
            acc
        }
        (Value::Record(x), Value::Record(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            let mut acc = Some(true);
            for (name, p) in x.iter() {
                match y.iter().find(|(n, _)| n == name) {
                    None => return Some(false),
                    Some((_, q)) => acc = and3(acc, equals(p, q)),
                }
            }
            acc
        }
        _ => Some(total_cmp(a, b) == Ordering::Equal),
    }
}

/// The order of `pairs`: the first pair that is not equal decides, `None`
/// when that pair is UNKNOWN; without one, the order is `rest`.
fn first_order<'v>(
    pairs: impl Iterator<Item = (&'v Value, &'v Value)>,
    rest: Ordering,
) -> Option<Ordering> {
    for (x, y) in pairs {
        match order(x, y)? {
            Ordering::Equal => {}
            decided => return Some(decided),
        }
    }
    Some(rest)
}

/// The order of `a` and `b` for `<`, `<=`, `>`, `>=`: `None` for UNKNOWN
/// (TS-21, "Order comparison within a group"; rmp #474).
fn order(a: &Value, b: &Value) -> Option<Ordering> {
    if a.is_null() || b.is_null() || a.group() != b.group() || is_nan(a) || is_nan(b) {
        return None;
    }
    match (a, b) {
        // Two durations or two points have no order, unless they are
        // equal: a month has no fixed length (rmp #451), a plane no order.
        (Value::Duration(_), _) | (Value::Point(_), _) => {
            (equals(a, b) == Some(true)).then_some(Ordering::Equal)
        }
        // A proper prefix is less (openCypher TCK @ `677cbaf`
        // `Comparison2.feature` [4]: `[1, null] >= [1]` is TRUE, `[1, 2]
        // >= [3, null]` FALSE, `[1, 2] >= [1, null]` NULL).
        (Value::List(x), Value::List(y)) => {
            first_order(x.iter().zip(y.iter()), x.len().cmp(&y.len()))
        }
        // The number of fields, then their names, then their values.
        (Value::Record(x), Value::Record(y)) => {
            let (x, y) = (sorted_fields(x), sorted_fields(y));
            let names = x.len().cmp(&y.len()).then_with(|| {
                x.iter()
                    .map(|f| f.0.as_bytes())
                    .cmp(y.iter().map(|f| f.0.as_bytes()))
            });
            if names.is_ne() {
                return Some(names);
            }
            first_order(x.iter().zip(&y).map(|(p, q)| (&p.1, &q.1)), Ordering::Equal)
        }
        // References have no order in a comparison (rmp #201). Two paths have
        // that of their elements (GA09), in `total_cmp`.
        (Value::Node(_) | Value::Edge(_) | Value::Graph(_) | Value::Table(_), _) => None,
        _ => Some(total_cmp(a, b)),
    }
}

fn is_nan(v: &Value) -> bool {
    matches!(v, Value::Float(f) if f.is_nan())
}

/// A comparison in three-valued logic.
pub(crate) fn compare(op: CmpOp, a: &Value, b: &Value) -> Value {
    let test = |t: fn(Ordering) -> bool| {
        // A NaN beside a number is FALSE; inside a list, UNKNOWN.
        if (is_nan(a) || is_nan(b)) && a.group() == b.group() {
            return Some(false);
        }
        order(a, b).map(t)
    };
    // UNKNOWN for equal values too, as openCypher and Neo4j have it.
    let strict = |t| match a.group() {
        Group::Duration | Group::Point => None,
        _ => test(t),
    };
    of_truth(match op {
        CmpOp::Eq => equals(a, b),
        CmpOp::Ne => equals(a, b).map(|e| !e),
        CmpOp::Lt => strict(Ordering::is_lt),
        CmpOp::Le => test(Ordering::is_le),
        CmpOp::Gt => strict(Ordering::is_gt),
        CmpOp::Ge => test(Ordering::is_ge),
    })
}

/// `a op b` (IA010, IA011, ID063–ID067; temporal arithmetic of GV39–GV41).
///
/// # Errors
///
/// 22003, 22012, 22G03, 22008 as described in the module documentation.
pub(crate) fn arith(op: ArithOp, a: &Value, b: &Value) -> Result<Value, Error> {
    use Value as V;
    if a.is_null() || b.is_null() {
        return Ok(V::Null);
    }
    match (a, b) {
        (V::Int(x), V::Int(y)) => {
            let (x, y) = (*x, *y);
            let r = match op {
                ArithOp::Add => x.checked_add(y),
                ArithOp::Sub => x.checked_sub(y),
                ArithOp::Mul => x.checked_mul(y),
                ArithOp::Div => {
                    if y == 0 {
                        return Err(division_by_zero());
                    }
                    x.checked_div(y)
                }
            };
            r.map(V::Int)
                .ok_or_else(|| out_of_range("an INT64 result outside its range"))
        }
        // GA01: IEEE 754, its infinities and NaN included.
        (V::Int(_) | V::Float(_), V::Int(_) | V::Float(_)) => {
            Ok(V::Float(numeric::ieee(op, as_f64(a), as_f64(b))))
        }
        (V::Int(_) | V::Float(_) | V::Numeric(_), V::Int(_) | V::Float(_) | V::Numeric(_)) => {
            numeric::arith(op, a, b)
        }
        _ => functions::temporal_arith(op, a, b),
    }
}

/// A number as `f64` (ID063: any other number is converted, round to
/// nearest, ties to even, IA005); NaN for any other value.
pub(crate) fn as_f64(v: &Value) -> f64 {
    numeric::to_f64(v)
}

/// Unary minus.
///
/// # Errors
///
/// 22003 for `−INT64` minimum; 22G03 for a value that is not a number or
/// a duration.
pub(crate) fn negate(v: &Value) -> Result<Value, Error> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::Int(i) => i
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| out_of_range("the negation of the INT64 minimum")),
        Value::Float(f) => Ok(Value::Float(-f)),
        Value::Numeric(n) => numeric::negate(n),
        Value::Duration(d) => functions::duration(d.checked_neg()),
        other => Err(invalid_type(&format!(
            "unary minus of {}",
            type_name(other)
        ))),
    }
}

/// `a || b` of character strings (IW017; IL009: longer than 2³² − 1 bytes
/// raises 22001), or of lists (GV50, rmp #202: the left list's elements,
/// then the right's; more than 2³² − 1 elements, the cardinality bound of
/// IL013, raises 22G0B).
///
/// # Errors
///
/// As above; 22G03 for operands that are not both character strings or
/// both lists; those of `env` for the memory of the result.
pub(crate) fn concat(a: &Value, b: &Value, env: &mut dyn Env) -> Result<Value, Error> {
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Ok(Value::Null),
        (Value::List(x), Value::List(y)) => {
            if x.len() + y.len() > u32::MAX as usize {
                return Err(Error::new(
                    codes::C22G0B,
                    "list data, right truncation: a concatenation of more than 4 294 967 295 elements",
                ));
            }
            env.charge(16 + SLOT * (x.len() + y.len()) as u64)?;
            admit(
                Value::List(x.iter().chain(y.iter()).cloned().collect()),
                env,
            )
        }
        (Value::Path(x), Value::Path(y)) => {
            // The identifiers, and the shared copy the value keeps.
            let bytes = 16 + 8 * (x.len() + y.len()) as u64;
            env.charge(2 * bytes)?;
            let v = functions::path::concat(x, y)?;
            env.uncharge(bytes);
            Ok(v)
        }
        (Value::Bytes(x), Value::Bytes(y)) => {
            if x.len() + y.len() > u32::MAX as usize {
                return Err(Error::new(
                    codes::C22001,
                    "string data, right truncation: a concatenation longer than 4 294 967 295 bytes",
                ));
            }
            env.charge(16 + (x.len() + y.len()) as u64)?;
            Ok(Value::Bytes(x.iter().chain(y.iter()).copied().collect()))
        }
        (Value::String(x), Value::String(y)) => {
            if x.len() + y.len() > u32::MAX as usize {
                return Err(Error::new(
                    codes::C22001,
                    "string data, right truncation: a concatenation longer than 4 294 967 295 bytes",
                ));
            }
            // The text, and the shared copy the value keeps.
            let bytes = 16 + (x.len() + y.len()) as u64;
            env.charge(2 * bytes)?;
            let mut s = String::with_capacity(x.len() + y.len());
            s.push_str(x);
            s.push_str(y);
            let v = Value::string(&s);
            env.uncharge(bytes);
            Ok(v)
        }
        _ => Err(invalid_type(&format!(
            "|| of {} and {}",
            type_name(a),
            type_name(b)
        ))),
    }
}

/// The bytes a comparison of `a` and `b` walks at most; 0 for values of a
/// fixed size.
fn compared_bytes(a: &Value, b: &Value) -> u64 {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x.len().min(y.len()) as u64,
        (Value::Bytes(x), Value::Bytes(y)) => x.len().min(y.len()) as u64,
        (Value::Path(x), Value::Path(y)) => 8 * x.len().min(y.len()) as u64,
        (Value::List(x), Value::List(y)) => x
            .iter()
            .zip(y.iter())
            .map(|(x, y)| SLOT + compared_bytes(x, y))
            .sum(),
        (Value::Record(x), Value::Record(y)) => x
            .iter()
            .zip(y.iter())
            .map(|((_, x), (_, y))| SLOT + compared_bytes(x, y))
            .sum(),
        _ => 0,
    }
}

/// [`compare`], its walk counted.
fn compare_in(op: CmpOp, a: &Value, b: &Value, env: &mut dyn Env) -> Result<Value, Error> {
    let bytes = compared_bytes(a, b);
    if bytes > 0 {
        env.walk(bytes)?;
    }
    Ok(compare(op, a, b))
}

/// `v IS [NOT] form NORMALIZED`.
fn normalized(v: &Value, not: bool, form: NormalForm, env: &mut dyn Env) -> Result<Value, Error> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::String(s) => {
            let bytes = super::unicode::normalize_bytes(s, form);
            env.charge(bytes)?;
            let is = super::unicode::is_normalized(s, form);
            env.uncharge(bytes);
            Ok(Value::Bool(is != not))
        }
        other => Err(invalid_type(&format!(
            "IS NORMALIZED of {}",
            type_name(other)
        ))),
    }
}

/// Whether the element `el` satisfies `test`; NULL for NULL.
fn labeled(el: &Value, test: &LabelTest, env: &mut dyn Env) -> Result<Value, Error> {
    match el {
        Value::Null => Ok(Value::Null),
        Value::Node(_) | Value::Edge(_) => Ok(Value::Bool(env.has_labels(el, test)?)),
        other => Err(invalid_type(&format!(
            "a label test of {}",
            type_name(other)
        ))),
    }
}

/// The truth value `v`, negated when `not` holds.
fn negated(v: Value, not: bool) -> Value {
    match v {
        Value::Bool(b) => Value::Bool(b != not),
        v => v,
    }
}

/// Evaluates a simple `CASE` ([`Expr::Switch`]), its operand once: the
/// tests run in the order of the text until one is TRUE.
#[inline(never)]
fn switch(
    operand: &Expr,
    whens: &[(Vec<When>, Expr)],
    otherwise: &Expr,
    row: &[Value],
    env: &mut dyn Env,
) -> Result<Value, Error> {
    let v = eval(operand, row, env)?;
    for (tests, result) in whens {
        for t in tests {
            let is = match t {
                When::Cmp(op, x) => {
                    let x = eval(x, row, env)?;
                    compare_in(*op, &v, &x, env)?
                }
                When::IsNull(not) => Value::Bool(v.is_null() != *not),
                When::IsNormalized(not, form) => normalized(&v, *not, *form, env)?,
                When::IsTyped(not, t) => typed(&v, *not, t, env)?,
                When::Labels(not, test) => negated(labeled(&v, test, env)?, *not),
                When::Directed(not) => negated(
                    graph::eval(&GraphOp::Directed, std::slice::from_ref(&v), env)?,
                    *not,
                ),
                When::Endpoint(not, source, x) => {
                    let args = [v.clone(), eval(x, row, env)?];
                    negated(graph::eval(&GraphOp::Endpoint(*source), &args, env)?, *not)
                }
            };
            if is_true(&is) {
                return eval(result, row, env);
            }
        }
    }
    eval(otherwise, row, env)
}

/// Evaluates `e` over `row`.
///
/// # Errors
///
/// The data exceptions of the operators and functions; the errors of
/// `env`.
pub(crate) fn eval(e: &Expr, row: &[Value], env: &mut dyn Env) -> Result<Value, Error> {
    Ok(match e {
        Expr::Lit(v) => v.clone(),
        Expr::Param(i) => env.param(*i),
        Expr::Slot(s) => row.get(*s).cloned().unwrap_or(Value::Null),
        Expr::Prop(src, key) => {
            let el = eval(src, row, env)?;
            if let Value::Record(fields) = &el {
                // A field reference (rmp #172): the ISO BNF insert makes a
                // record expression a `<property source>`; a missing field
                // reads NULL, as Neo4j's and Memgraph's map access.
                return Ok(fields
                    .iter()
                    .find(|(n, _)| **n == *key.name)
                    .map_or(Value::Null, |(_, v)| v.clone()));
            }
            // A component of a temporal value (rmp #205).
            if let Some(c) = functions::component(&el, &key.name) {
                return c;
            }
            match (&el, key.resolve(env)) {
                (Value::Null, _) => Value::Null,
                // A name without a token reads the record too: that nothing
                // is there takes part in isolation (rmp #625).
                (Value::Node(_) | Value::Edge(_), k) => {
                    env.property(&el, k.unwrap_or(crate::catalog::NO_TOKEN))?
                }
                (other, _) => {
                    return Err(invalid_type(&format!("a property of {}", type_name(other))));
                }
            }
        }
        Expr::Labels(src, test) => {
            let el = eval(src, row, env)?;
            labeled(&el, test, env)?
        }
        Expr::Not(x) => of_truth(truth(eval(x, row, env)?, "NOT")?.map(|b| !b)),
        Expr::And(a, b) => {
            let l = truth(eval(a, row, env)?, "AND")?;
            if l == Some(false) {
                return Ok(Value::Bool(false));
            }
            of_truth(and3(l, truth(eval(b, row, env)?, "AND")?))
        }
        Expr::Or(a, b) => {
            let l = truth(eval(a, row, env)?, "OR")?;
            if l == Some(true) {
                return Ok(Value::Bool(true));
            }
            of_truth(or3(l, truth(eval(b, row, env)?, "OR")?))
        }
        Expr::Xor(a, b) => {
            let l = truth(eval(a, row, env)?, "XOR")?;
            let r = truth(eval(b, row, env)?, "XOR")?;
            of_truth(l.zip(r).map(|(l, r)| l != r))
        }
        Expr::Graph(op, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, row, env)?);
            }
            graph::eval(op, &vals, env)?
        }
        Expr::IsTruth(x, not, t) => {
            let v = truth(eval(x, row, env)?, "IS")?;
            let is = match t {
                Truth::True => v == Some(true),
                Truth::False => v == Some(false),
                Truth::Unknown => v.is_none(),
            };
            Value::Bool(is != *not)
        }
        Expr::IsNull(x, not) => Value::Bool(eval(x, row, env)?.is_null() != *not),
        Expr::IsNormalized(x, not, form) => {
            let v = eval(x, row, env)?;
            normalized(&v, *not, *form, env)?
        }
        Expr::IsTyped(x, not, t) => typed(&eval(x, row, env)?, *not, t, env)?,
        Expr::Convert(x, how, t) => convert(eval(x, row, env)?, *how, t, env)?,
        Expr::Cmp(op, a, b) => {
            let (l, r) = (eval(a, row, env)?, eval(b, row, env)?);
            compare_in(*op, &l, &r, env)?
        }
        Expr::Arith(op, a, b) => {
            let (l, r) = (eval(a, row, env)?, eval(b, row, env)?);
            arith(*op, &l, &r)?
        }
        Expr::Neg(x) => negate(&eval(x, row, env)?)?,
        Expr::Pos(x) => match eval(x, row, env)? {
            v @ (Value::Null
            | Value::Int(_)
            | Value::Float(_)
            | Value::Numeric(_)
            | Value::Duration(_)) => v,
            other => {
                return Err(invalid_type(&format!(
                    "unary plus of {}",
                    type_name(&other)
                )));
            }
        },
        Expr::Concat(a, b) => {
            let (l, r) = (eval(a, row, env)?, eval(b, row, env)?);
            concat(&l, &r, env)?
        }
        Expr::Call(f, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval(a, row, env)?);
            }
            if *f == Func::PathValue {
                // Its edges' endpoints are read from the graph.
                env.charge(16 + 8 * vals.len() as u64)?;
                return functions::path::value(&vals, env);
            }
            functions::call_in(*f, &vals, env)?
        }
        Expr::Case(whens, otherwise) => {
            for (c, r) in whens {
                if condition(&eval(c, row, env)?)? {
                    return eval(r, row, env);
                }
            }
            eval(otherwise, row, env)?
        }
        Expr::NullIf(a, b) => {
            let (l, r) = (eval(a, row, env)?, eval(b, row, env)?);
            if is_true(&compare_in(CmpOp::Eq, &l, &r, env)?) {
                Value::Null
            } else {
                l
            }
        }
        Expr::Switch(operand, whens, otherwise) => {
            return switch(operand, whens, otherwise, row, env);
        }
        Expr::Coalesce(xs) => {
            for x in xs {
                let v = eval(x, row, env)?;
                if !v.is_null() {
                    return Ok(v);
                }
            }
            Value::Null
        }
        Expr::Record(fields) => {
            env.charge(16 + (SLOT + 16) * fields.len() as u64)?;
            let mut out = Vec::with_capacity(fields.len());
            for (n, x) in fields {
                out.push((n.clone(), eval(x, row, env)?));
            }
            admit(Value::Record(Arc::from(out)), env)?
        }
        Expr::Let(defs, x) => let_in(defs, x, row, env)?,
        Expr::Each(defs, fold, x) => each(defs, *fold, x, row, env)?,
        Expr::Exists(i) => Value::Bool(env.exists(*i, row)?),
        Expr::ValueQuery(i, column) => env.value_query(*i, *column, row)?,
        Expr::TableQuery(i, columns) => env.table_query(*i, columns, row)?,
        Expr::Const(s) => env.constant(*s)?,
        Expr::SessionUser => Value::string(env.principal()),
    })
}

/// The value of `x` over `row` with the slots of `defs` set
/// ([`Expr::Let`]).
#[inline(never)]
fn let_in(
    defs: &[(Slot, Expr)],
    x: &Expr,
    row: &[Value],
    env: &mut dyn Env,
) -> Result<Value, Error> {
    let bytes = size_of_val(row) as u64;
    if bytes >= LARGE_ROW {
        env.charge(bytes)?;
    }
    let mut over = row.to_vec();
    for (s, d) in defs {
        let v = eval(d, row, env)?;
        match over.get_mut(*s) {
            Some(at) => *at = v,
            None => return Err(internal("a LET variable past the row")),
        }
    }
    eval(x, &over, env)
}

/// The value of [`Expr::Each`] over `row`; NULL for a list of a group that
/// the row does not bind.
//
// The recursion over groups of groups is that of frogql @ e0ee354
// src/runtime/engine.rs `attr_of_pathvalue` (MIT).
#[inline(never)]
fn each(
    defs: &[(Slot, Expr)],
    fold: Option<(AggKind, bool)>,
    x: &Expr,
    row: &[Value],
    env: &mut dyn Env,
) -> Result<Value, Error> {
    let bytes = size_of_val(row) as u64;
    if bytes >= LARGE_ROW {
        env.charge(bytes)?;
    }
    let mut over = row.to_vec();
    let mut slots = Vec::with_capacity(defs.len());
    let mut lists = Vec::with_capacity(defs.len());
    for (s, d) in defs {
        slots.push(*s);
        lists.push(eval(d, row, env)?);
    }
    let Some((kind, distinct)) = fold else {
        if lists.iter().all(Value::is_null) {
            return Ok(Value::Null);
        }
        return each_of(&slots, &lists, None, x, &mut over, env);
    };
    let mut acc = Accumulator::new(kind, distinct);
    each_of(&slots, &lists, Some(&mut acc), x, &mut over, env)?;
    env.charge(acc.collected_bytes() + acc.ranking_bytes())?;
    admit(acc.finish()?, env)
}

/// Goes through `lists` in step for [`each`]: the list of the values of `x`,
/// or NULL when `acc` takes them.
fn each_of(
    slots: &[Slot],
    lists: &[Value],
    mut acc: Option<&mut Accumulator>,
    x: &Expr,
    over: &mut [Value],
    env: &mut dyn Env,
) -> Result<Value, Error> {
    let items = lists
        .iter()
        .map(|l| match l {
            Value::List(l) => Ok(&**l),
            Value::Null => Ok(&[][..]),
            _ => Err(internal("a group variable without a list")),
        })
        .collect::<Result<Vec<&[Value]>, Error>>()?;
    let n = items.first().map_or(0, |l| l.len());
    if items.iter().any(|l| l.len() != n) {
        return Err(internal(
            "group variables of one quantifier differ in length",
        ));
    }
    let mut out = Vec::new();
    if acc.is_none() {
        env.charge(16 + (n * size_of::<Value>()) as u64)?;
        out.reserve_exact(n);
    }
    for i in 0..n {
        env.walk(size_of::<Value>() as u64)?;
        let v = if items.iter().any(|l| matches!(l[i], Value::List(_))) {
            let inner: Vec<Value> = items.iter().map(|l| l[i].clone()).collect();
            each_of(slots, &inner, acc.as_deref_mut(), x, over, env)?
        } else {
            for (s, l) in slots.iter().zip(&items) {
                match over.get_mut(*s) {
                    Some(at) => *at = l[i].clone(),
                    None => return Err(internal("an element of a group past the row")),
                }
            }
            let v = eval(x, over, env)?;
            if let Some(acc) = &mut acc {
                let g = acc.growth(&v);
                env.charge(g.ask.saturating_sub(g.back))?;
                acc.update(&v)?;
            }
            v
        };
        if acc.is_none() {
            out.push(v);
        }
    }
    if acc.is_some() {
        return Ok(Value::Null);
    }
    admit(Value::List(out.into()), env)
}

/// The size of a row whose copy is charged.
const LARGE_ROW: u64 = 64 << 10;

impl Value {
    /// Whether the value is NULL.
    pub(crate) fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

impl Expr {
    /// Calls `f` on every sub-expression, this one first.
    pub(crate) fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Lit(_)
            | Expr::Param(_)
            | Expr::Slot(_)
            | Expr::Exists(_)
            | Expr::ValueQuery(..)
            | Expr::TableQuery(..)
            | Expr::Const(_)
            | Expr::SessionUser => {}
            Expr::Prop(x, _)
            | Expr::Labels(x, _)
            | Expr::Not(x)
            | Expr::IsTruth(x, _, _)
            | Expr::IsNull(x, _)
            | Expr::IsNormalized(x, _, _)
            | Expr::IsTyped(x, _, _)
            | Expr::Convert(x, _, _)
            | Expr::Neg(x)
            | Expr::Pos(x) => x.walk(f),
            Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Xor(a, b)
            | Expr::Cmp(_, a, b)
            | Expr::Arith(_, a, b)
            | Expr::Concat(a, b)
            | Expr::NullIf(a, b) => {
                a.walk(f);
                b.walk(f);
            }
            Expr::Call(_, xs) | Expr::Graph(_, xs) | Expr::Coalesce(xs) => {
                xs.iter().for_each(|x| x.walk(f))
            }
            Expr::Case(ws, e) => {
                for (c, r) in ws {
                    c.walk(f);
                    r.walk(f);
                }
                e.walk(f);
            }
            Expr::Switch(x, ws, e) => {
                x.walk(f);
                for (tests, r) in ws {
                    for t in tests {
                        if let Some(x) = t.operand() {
                            x.walk(f);
                        }
                    }
                    r.walk(f);
                }
                e.walk(f);
            }
            Expr::Record(fs) => fs.iter().for_each(|(_, x)| x.walk(f)),
            Expr::Let(defs, x) | Expr::Each(defs, _, x) => {
                defs.iter().for_each(|(_, d)| d.walk(f));
                x.walk(f);
            }
        }
    }

    /// Calls `f` on each expression directly under this one.
    fn operands_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        match self {
            Expr::Lit(_)
            | Expr::Param(_)
            | Expr::Slot(_)
            | Expr::Exists(_)
            | Expr::ValueQuery(..)
            | Expr::TableQuery(..)
            | Expr::Const(_)
            | Expr::SessionUser => {}
            Expr::Prop(x, _)
            | Expr::Labels(x, _)
            | Expr::Not(x)
            | Expr::IsTruth(x, _, _)
            | Expr::IsNull(x, _)
            | Expr::IsNormalized(x, _, _)
            | Expr::IsTyped(x, _, _)
            | Expr::Convert(x, _, _)
            | Expr::Neg(x)
            | Expr::Pos(x) => f(x),
            Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Xor(a, b)
            | Expr::Cmp(_, a, b)
            | Expr::Arith(_, a, b)
            | Expr::Concat(a, b)
            | Expr::NullIf(a, b) => {
                f(a);
                f(b);
            }
            Expr::Call(_, xs) | Expr::Graph(_, xs) | Expr::Coalesce(xs) => {
                xs.iter_mut().for_each(f);
            }
            Expr::Case(ws, e) => {
                for (c, r) in ws {
                    f(c);
                    f(r);
                }
                f(e);
            }
            Expr::Switch(x, ws, e) => {
                f(x);
                for (tests, r) in ws {
                    for t in tests {
                        if let When::Cmp(_, x) | When::Endpoint(_, _, x) = t {
                            f(x);
                        }
                    }
                    f(r);
                }
                f(e);
            }
            Expr::Record(fs) => fs.iter_mut().for_each(|(_, x)| f(x)),
            Expr::Let(defs, x) | Expr::Each(defs, _, x) => {
                defs.iter_mut().for_each(|(_, d)| f(d));
                f(x);
            }
        }
    }

    /// Replaces each slot of a row by `f` of it: those read, those the
    /// expression sets itself, and the columns of its subqueries.
    pub(crate) fn map_slots(&mut self, f: &mut dyn FnMut(Slot) -> Slot) {
        match self {
            Expr::Slot(s) | Expr::ValueQuery(_, s) => *s = f(*s),
            Expr::TableQuery(_, columns) => {
                *columns = columns.iter().map(|(n, s)| (n.clone(), f(*s))).collect();
            }
            Expr::Let(defs, _) | Expr::Each(defs, ..) => {
                defs.iter_mut().for_each(|(s, _)| *s = f(*s));
            }
            _ => {}
        }
        self.operands_mut(&mut |x| x.map_slots(f));
    }

    /// The slots that the expression sets itself: those of a `LET`, and the
    /// elements of groups.
    pub(crate) fn lets(&self) -> Vec<Slot> {
        let mut out = Vec::new();
        self.walk(&mut |e| {
            if let Expr::Let(defs, _) | Expr::Each(defs, ..) = e {
                out.extend(defs.iter().map(|(s, _)| *s));
            }
        });
        out
    }

    /// The slots the expression reads, those it sets itself aside.
    pub(crate) fn slots(&self) -> Vec<Slot> {
        let own = self.lets();
        let mut out = Vec::new();
        self.walk(&mut |e| {
            if let Expr::Slot(s) = e
                && !out.contains(s)
                && !own.contains(s)
            {
                out.push(*s);
            }
        });
        out
    }

    /// Whether the expression reads an `EXISTS` or value query subquery.
    pub(crate) fn has_subquery(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| {
            found |= matches!(
                e,
                Expr::Exists(_) | Expr::ValueQuery(..) | Expr::TableQuery(..)
            )
        });
        found
    }

    /// Whether the value depends only on the expression's literals:
    /// no slot, parameter, subquery, session or clock.
    pub(crate) fn is_constant(&self) -> bool {
        let mut constant = true;
        self.walk(&mut |e| match e {
            Expr::Param(_)
            | Expr::Slot(_)
            | Expr::Exists(_)
            | Expr::ValueQuery(..)
            | Expr::TableQuery(..)
            | Expr::Const(_)
            | Expr::SessionUser
            | Expr::Prop(..)
            | Expr::Graph(..)
            | Expr::Labels(..) => constant = false,
            Expr::Call(f, args) if !functions::deterministic(*f, args) => constant = false,
            _ => {}
        });
        constant
    }

    /// The conjuncts of an `AND` tree.
    pub(crate) fn conjuncts(self) -> Vec<Expr> {
        match self {
            Expr::And(a, b) => {
                let mut v = a.conjuncts();
                v.extend(b.conjuncts());
                v
            }
            e => vec![e],
        }
    }

    /// Folds constant sub-expressions into literals (rmp #44 "constant
    /// folding"). A sub-expression whose evaluation fails is kept, so the
    /// error is raised when, and only if, a row evaluates it. So is one
    /// that needs the session's time zone ([`NoEnv::zone`]).
    #[must_use]
    pub(crate) fn fold(self) -> Expr {
        if !matches!(self, Expr::Lit(_)) && self.is_constant() {
            let mut env = NoEnv::default();
            if let Ok(v) = eval(&self, &[], &mut env)
                && !env.warned
            {
                return Expr::Lit(v);
            }
            return self;
        }
        let b = |x: Box<Expr>| Box::new(x.fold());
        match self {
            Expr::Prop(x, k) => Expr::Prop(b(x), k),
            Expr::Labels(x, t) => Expr::Labels(b(x), t),
            Expr::Not(x) => Expr::Not(b(x)),
            Expr::And(x, y) => Expr::And(b(x), b(y)),
            Expr::Or(x, y) => Expr::Or(b(x), b(y)),
            Expr::Xor(x, y) => Expr::Xor(b(x), b(y)),
            Expr::Graph(o, xs) => Expr::Graph(o, xs.into_iter().map(Expr::fold).collect()),
            Expr::IsTruth(x, n, t) => Expr::IsTruth(b(x), n, t),
            Expr::IsNull(x, n) => Expr::IsNull(b(x), n),
            Expr::IsNormalized(x, n, f) => Expr::IsNormalized(b(x), n, f),
            Expr::IsTyped(x, n, t) => Expr::IsTyped(b(x), n, t),
            Expr::Convert(x, how, t) => Expr::Convert(b(x), how, t),
            Expr::Cmp(o, x, y) => Expr::Cmp(o, b(x), b(y)),
            Expr::Arith(o, x, y) => Expr::Arith(o, b(x), b(y)),
            Expr::Neg(x) => Expr::Neg(b(x)),
            Expr::Pos(x) => Expr::Pos(b(x)),
            Expr::Concat(x, y) => Expr::Concat(b(x), b(y)),
            Expr::Call(f, xs) => Expr::Call(f, xs.into_iter().map(Expr::fold).collect()),
            Expr::Coalesce(xs) => Expr::Coalesce(xs.into_iter().map(Expr::fold).collect()),
            Expr::Case(ws, e) => Expr::Case(
                ws.into_iter().map(|(c, r)| (c.fold(), r.fold())).collect(),
                b(e),
            ),
            Expr::NullIf(x, y) => Expr::NullIf(b(x), b(y)),
            Expr::Switch(x, ws, e) => Expr::Switch(
                b(x),
                ws.into_iter()
                    .map(|(tests, r)| {
                        let tests = tests.into_iter().map(|t| t.map(Expr::fold)).collect();
                        (tests, r.fold())
                    })
                    .collect(),
                b(e),
            ),
            Expr::Let(defs, x) => {
                Expr::Let(defs.into_iter().map(|(s, d)| (s, d.fold())).collect(), b(x))
            }
            Expr::Each(defs, fold, x) => Expr::Each(defs, fold, b(x)),
            Expr::Record(fs) => Expr::Record(fs.into_iter().map(|(n, x)| (n, x.fold())).collect()),
            e => e,
        }
    }
}

/// The rows' order of `ORDER BY` (IS001): the total order, NULL last
/// ascending; descending reverses it. The `Sort` operator orders by the
/// key encoding, whose byte order equals this one (`key::encode_order`);
/// this function is the reference of the tests.
#[cfg(test)]
pub(crate) fn sort_cmp(a: &Value, b: &Value, descending: bool) -> Ordering {
    let o = total_cmp(a, b);
    if descending { o.reverse() } else { o }
}

#[cfg(test)]
pub(crate) mod tests;
