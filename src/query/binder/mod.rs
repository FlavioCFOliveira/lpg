//! The binder (rmp #43; [TS-20] Binder): one pass from the AST of a
//! program to its bound form ([`super::bound`]).
//!
//! * **Scopes** follow GQL's linear composition: each statement of a
//!   linear statement sees the variables of the binding table the
//!   previous one produced; a projection (`RETURN`, `SELECT`, the result
//!   of a nested query) replaces them with its columns; `EXISTS`
//!   subqueries see the outer variables and add their own, which do not
//!   escape. Every variable is a slot ([`super::bound::SlotInfo`]).
//! * **Path patterns** are normalised and checked
//!   ([`pattern`]): degrees, the conditional-singleton join rule, edge
//!   uniqueness (ID086).
//! * **Catalog resolution**: labels, edge types and property keys to
//!   tokens (absent tokens stay names: no element has them, and an insert
//!   creates them when it runs); graphs and schemas by path; procedures
//!   are #50's registry (round C): until then a `CALL` fails with 42N08.
//! * **Feature gates**: each construct of an optional feature asks the gate
//!   of its code ([`super::features::gate`]).
//! * **Parameters** are [`super::expr::Expr::Param`] indexes, never values.
//!
//! The binder's layout (one `bind_*` function per AST rule over a
//! `Binder` that holds the current and home schema and graph) is ported
//! from miniGU @ `fc2ccf5` (<https://github.com/TuGraph-family/miniGU>,
//! Copyright 2022 AntGroup CO., Ltd., Apache-2.0, see `LICENSE-APACHE`),
//! `minigu/gql/planner/src/binder/{mod,query,procedure_spec,catalog,
//! object_ref}.rs`, matching the AST copied from miniGU in rmp #41;
//! miniGU leaves most constructs `not_implemented`, so their bodies are
//! lpg's. Studied: zu @ `a821319` `crates/zu-query/src/binder.rs` (scopes,
//! implicit grouping, projection checks); Kuzu @ `89f0263`
//! `src/binder/` (MIT; binder scopes and query-graph collection); frogql @
//! `b5dd0f0` `src/typing/checker.rs` (MIT; path-pattern typing).
//!
//! [TS-20]: ../../../../docs/technical-spec/query-engine.md

mod automaton;
mod catalog;
mod compose;
mod definitions;
mod expr;
mod graph_ops;
#[cfg(test)]
mod graph_type_tests;
mod group;
mod pattern;
mod projection;
mod reference;
mod simplified;
mod statements;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod type_tests;
mod types;

pub(crate) use catalog::invalid_reference;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::ast;
use super::bound::{
    Body, Degree, Part, Path, Program, Query, SessionCmd, SlotInfo, StatementKind, Ty, VarKind,
};
use super::exec::Params;
use super::expr::{Expr, Slot};
use super::features::gate;
use super::span::{Span, Spanned};
#[cfg(any(test, fuzzing))]
use crate::catalog::{DEFAULT_GRAPH_ID, DEFAULT_SCHEMA_ID};
use crate::error::{Error, Position};
use crate::gqlstatus::codes;
use crate::sync::Arc;
use crate::tx::{AccessMode, Transaction};
use crate::types::temporal::Zone;

/// The parameters of a session (GS01-GS03), shared with the requests that
/// read them: a command replaces the map.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionParams(pub(crate) crate::sync::Arc<Params>);

impl SessionParams {
    /// The value of parameter `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&crate::types::Value> {
        self.0.get(name)
    }
}

impl PartialEq for SessionParams {
    fn eq(&self, o: &SessionParams) -> bool {
        crate::sync::Arc::ptr_eq(&self.0, &o.0)
    }
}

impl Eq for SessionParams {}

/// What a statement runs against: the session's principal and its home
/// and current schema and graph (ID001, ID002, `interfaces.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionCtx {
    /// The principal (ID001).
    pub(crate) principal: String,
    /// The home schema's object identifier.
    pub(crate) home_schema: u64,
    /// The home graph's object identifier.
    pub(crate) home_graph: u64,
    /// The current schema's object identifier.
    pub(crate) current_schema: u64,
    /// The current graph's object identifier.
    pub(crate) current_graph: u64,
    /// The session's time zone. No plan depends on it: the plan cache does
    /// not tell sessions of different zones apart ([`super::cache::Scope`]).
    pub(crate) zone: Zone,
    /// The session's parameters. One of the request hides that of its name.
    pub(crate) params: SessionParams,
    /// The database handle's procedures and functions, and the API host
    /// (rmp #50).
    pub(crate) procs: crate::proc::Procs,
}

impl SessionCtx {
    /// A session of `principal` at the defaults of FR-DB-005: `/public` and
    /// `/public/lpg` (ID002).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn new(principal: &str) -> SessionCtx {
        SessionCtx {
            principal: principal.to_string(),
            home_schema: DEFAULT_SCHEMA_ID,
            home_graph: DEFAULT_GRAPH_ID,
            current_schema: DEFAULT_SCHEMA_ID,
            current_graph: DEFAULT_GRAPH_ID,
            zone: Zone::UTC,
            params: SessionParams::default(),
            procs: crate::proc::Procs::builtins(),
        }
    }
}

/// The time zone `text` of a session: an offset or an IANA zone name.
///
/// # Errors
///
/// 22007 for any other text.
pub(crate) fn session_zone(text: &str) -> Result<Zone, Error> {
    Zone::parse(text).ok_or_else(|| {
        Error::new(
            codes::C22007,
            "invalid date, time, or datetime format: the text is neither an offset nor the name \
             of a time zone",
        )
    })
}

/// Binds the parsed program `p` of `text` in `tx` for `session` and the
/// parameters `given`, which it reads only where a plan depends on their
/// values ([`Query::fixed`]).
///
/// # Errors
///
/// 42002 for a name that resolves to nothing;
/// 42000 for a rule of the bound form that the program breaks (a
/// duplicate binding, an implicit join on a conditional singleton, an
/// aggregate where none is allowed); the data exceptions of literals;
/// 42N08 for a procedure call; storage errors of catalog reads.
pub(crate) fn bind(
    text: &str,
    p: &ast::Program,
    tx: &mut Transaction,
    session: &SessionCtx,
    given: &Params,
) -> Result<Program, Error> {
    check_text(text, &p.invalid)?;
    let mut b = Binder::new(text, tx, session, given);
    let mut out = Program {
        session: Vec::new(),
        start: None,
        body: None,
        end: None,
        close: p.session_close,
        schema: None,
    };
    match &p.activity {
        None => {}
        Some(Spanned(ast::ProgramActivity::Session(s), _)) => {
            for Spanned(set, span) in &s.set {
                out.session
                    .extend(b.at(*span, |b| b.bind_session_set(set))?);
            }
            for Spanned(reset, span) in &s.reset {
                b.at(*span, |b| b.bind_session_reset(reset, &mut out.session))?;
            }
            if !b.session_values.is_empty() {
                b.bind_session_values();
                out.body = Some(Body::Query(b.finish()));
            }
        }
        Some(Spanned(ast::ProgramActivity::Transaction(t), _)) => {
            if let Some(Spanned(start, span)) = &t.start {
                b.at(*span, |_| gate("GT01"))?;
                if !start.0.is_empty() {
                    b.at(*span, |_| gate("GT02"))?;
                }
                let mode = access_mode(start);
                out.start = Some(b.at(*span, |_| mode)?);
            }
            if let Some(Spanned(proc_, span)) = &t.procedure {
                let (body, schema) = b.at(*span, |b| b.bind_procedure(proc_))?;
                out.body = Some(body);
                out.schema = schema;
            }
            if let Some(Spanned(end, span)) = &t.end {
                b.at(*span, |_| gate("GT01"))?;
                out.end = Some(*end);
            }
        }
    }
    Ok(out)
}

/// The access mode that `start` asks for: read write unless it says
/// otherwise (ID006). An access mode of our own (IE002) does not exist.
///
/// # Errors
///
/// 42000 if it names both modes.
pub(crate) fn access_mode(start: &ast::StartTransaction) -> Result<AccessMode, Error> {
    let mut mode = None;
    for Spanned(m, _) in &start.0 {
        let m = match m {
            ast::TransactionMode::ReadOnly => AccessMode::ReadOnly,
            ast::TransactionMode::ReadWrite => AccessMode::ReadWrite,
        };
        if *mode.get_or_insert(m) != m {
            return Err(statements::rule(
                "READ ONLY and READ WRITE in one START TRANSACTION",
            ));
        }
    }
    Ok(mode.unwrap_or_default())
}

/// The names and the slots of a query's result columns.
type ResultColumns = Vec<(Box<str>, Slot)>;

/// The binder's state for one program.
pub(crate) struct Binder<'a> {
    text: &'a str,
    tx: &'a mut Transaction,
    session: &'a SessionCtx,
    /// The request's parameters.
    given: &'a Params,
    /// The indexes of those whose values the bound form depends on.
    fixed: Vec<usize>,
    /// The slots that hold the same graph in every row.
    known_graphs: HashMap<Slot, u64>,
    /// The slots of values that hold no node and no edge in any row.
    plain: HashSet<Slot>,
    /// The paths that the catalog-modifying statements bound so far change,
    /// and whether each leaves an object there.
    touched: BTreeMap<Path, bool>,
    /// The late graphs ([`Query::late`]).
    late: Vec<Path>,
    /// The visible binding variable definitions, by name: the slot stands for
    /// the definition, and no row holds it.
    constants: Vec<(Box<str>, Slot)>,
    /// Those of the statement's own body.
    top_constants: Vec<Slot>,
    /// The values that this program's `SESSION SET` commands give to
    /// parameters.
    session_values: Vec<(Box<str>, Slot, Expr)>,
    current_schema: u64,
    current_graph: u64,
    slots: Vec<SlotInfo>,
    /// The slot that the next variable can take: the slots from it on belong
    /// to earlier operands of a chain of set operators
    /// ([`Binder::bind_composite`]), and are otherwise none.
    next: Slot,
    params: Vec<Box<str>>,
    graphs: Vec<u64>,
    subqueries: Vec<Vec<Part>>,
    /// Per subquery, the slots declared outside it that it reads.
    subquery_slots: Vec<Vec<Slot>>,
    /// The first slot of the subquery being bound: those below it hold the
    /// row the subquery is evaluated on.
    outer: Slot,
    /// Whether the statement bound last returned rows without a column
    /// (`RETURN NO BINDINGS`), and not no result.
    unit_result: bool,
    /// The variables of the `LET` expressions being bound.
    lets: Vec<Slot>,
    /// Whether only the presence of a row of the next graph pattern counts:
    /// that of an `EXISTS` predicate.
    tested: bool,
    /// The group variables bound so far ([`group::Group`]).
    groups: HashMap<Slot, group::Group>,
    /// While the argument of an aggregate is bound: the group variables it
    /// reads, whose elements it stands for, with the slots of the elements.
    each: Option<Vec<(Slot, Expr)>>,
    /// The pipeline of the statement being bound.
    parts: Vec<Part>,
    /// Whether the pipeline of an operand starts from the rows of the
    /// statement before the composite query, and not from one row.
    many: bool,
    /// Its result columns.
    columns: ResultColumns,
    /// The visible variables: name and slot.
    scope: Vec<(Box<str>, Slot)>,
    reads: bool,
    writes: bool,
    /// Binding a query, where only reads are allowed (rmp #50).
    reads_only: bool,
    /// The element predicates being bound, an outer one before those in its
    /// subqueries. A subquery does not list the slots it reads
    /// (`Expr::slots`), so [`Binder::lookup`] watches for them (rmp
    /// #472).
    watched: Vec<Watched>,
    /// Per path pattern with a path search prefix whose conditions are being
    /// bound ([`pattern`]), the variables that these name, with their slots:
    /// two names of one node have one slot.
    named: Vec<std::cell::RefCell<NamedSlots>>,
    /// The pairs of edges the patterns bound so far compare, at most
    /// [`crate::query::plan::MAX_EDGE_PAIRS`].
    edge_pairs: usize,
}

/// Variables with their slots.
type NamedSlots = BTreeSet<(Box<str>, Slot)>;

/// An element predicate being bound.
struct Watched {
    /// Its element.
    own: Slot,
    /// The first slot of its graph pattern, and the first after it.
    first: Slot,
    end: Slot,
    /// The slots of the graph pattern it read, its own element's aside.
    foreign: std::cell::RefCell<Vec<Slot>>,
}

/// Refuses a text that has an invalid literal or name.
fn check_text(text: &str, invalid: &[(ast::Invalid, Span)]) -> Result<(), Error> {
    if let Some((invalid, span)) = invalid.first() {
        let e = match invalid {
            ast::Invalid::Escape => Error::new(
                codes::C42001,
                "invalid syntax: an escape that names no Unicode scalar value",
            ),
            ast::Invalid::Name => statements::rule("a name that is empty or holds U+0000"),
            ast::Invalid::LeadingZero => Error::new(
                codes::C42001,
                "invalid syntax: an integer literal with a leading zero",
            ),
        };
        return Err(e.at(Position::of(text, span.start.offset as usize)));
    }
    Ok(())
}

/// The graph type that `text`, the text of an external object reference
/// (GH01), specifies.
///
/// # Errors
///
/// The errors of [`super::parser::parse_graph_type`] and of a graph type
/// specification in a statement. Their position is one of `text`.
pub(crate) fn bind_external(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
) -> Result<super::graph_type::GraphType, Error> {
    let (Spanned(spec, span), invalid) = super::parser::parse_graph_type(text, tx.status())?;
    check_text(text, &invalid)?;
    let given = Params::new();
    let mut b = Binder::new(text, tx, session, &given);
    b.at(span, |b| b.graph_type(&spec))
}

/// The value type that `text` writes, and nothing else.
///
/// # Errors
///
/// The errors of [`super::parser::parse_value_type`] and of a value type in a
/// statement.
pub(crate) fn bind_value_type(
    text: &str,
    tx: &mut Transaction,
    session: &SessionCtx,
) -> Result<crate::types::value_type::ValueType, Error> {
    let (Spanned(t, span), invalid) = super::parser::parse_value_type(text, tx.status())?;
    check_text(text, &invalid)?;
    let given = Params::new();
    let mut b = Binder::new(text, tx, session, &given);
    b.at(span, |b| b.value_type(&t))
}

impl<'a> Binder<'a> {
    fn new(
        text: &'a str,
        tx: &'a mut Transaction,
        session: &'a SessionCtx,
        given: &'a Params,
    ) -> Self {
        Binder {
            text,
            tx,
            session,
            given,
            fixed: Vec::new(),
            known_graphs: HashMap::new(),
            plain: HashSet::new(),
            touched: BTreeMap::new(),
            late: Vec::new(),
            constants: Vec::new(),
            many: false,
            top_constants: Vec::new(),
            session_values: Vec::new(),
            current_schema: session.current_schema,
            current_graph: session.current_graph,
            slots: Vec::new(),
            next: 0,
            params: Vec::new(),
            graphs: Vec::new(),
            subqueries: Vec::new(),
            subquery_slots: Vec::new(),
            outer: 0,
            unit_result: false,
            lets: Vec::new(),
            tested: false,
            parts: Vec::new(),
            columns: Vec::new(),
            scope: Vec::new(),
            reads: false,
            writes: false,
            reads_only: false,
            watched: Vec::new(),
            named: Vec::new(),
            groups: HashMap::new(),
            each: None,
            edge_pairs: 0,
        }
    }

    /// `e` with the position of `span`, if it has none.
    fn locate(&self, e: Error, span: Span) -> Error {
        if e.position().is_some() || span == Span::default() {
            e
        } else {
            e.at(Position::of(self.text, span.start.offset as usize))
        }
    }

    /// Runs `f`, giving its error the position of `span`.
    fn at<T>(
        &mut self,
        span: Span,
        f: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        f(self).map_err(|e| self.locate(e, span))
    }

    /// The source text of `span`.
    fn text_of(&self, span: Span) -> &str {
        self.text
            .get(span.start.offset as usize..span.end.offset as usize)
            .unwrap_or("")
    }

    /// A slot for a new variable: a new one, or that of a like variable of an
    /// earlier operand ([`Binder::next`]), of which nothing noted holds any
    /// more. The slots of a scope ascend in the order of its variables either
    /// way.
    fn slot(&mut self, name: &str, kind: VarKind, ty: Ty, graph: Option<usize>) -> Slot {
        let new = SlotInfo {
            name: name.into(),
            kind,
            degree: Degree::Singleton,
            ty,
            graph,
        };
        let like = |i: &SlotInfo| (i.kind, i.ty, i.graph) == (kind, ty, graph);
        let slot = match self.slots[self.next..].iter().position(like) {
            Some(i) => {
                let slot = self.next + i;
                self.slots[slot] = new;
                self.known_graphs.remove(&slot);
                self.plain.remove(&slot);
                self.groups.remove(&slot);
                slot
            }
            None => {
                self.slots.push(new);
                self.slots.len() - 1
            }
        };
        self.next = slot + 1;
        slot
    }

    /// A slot no name refers to.
    fn hidden(&mut self, kind: VarKind, graph: Option<usize>) -> Slot {
        let ty = match kind {
            VarKind::Node => Ty::Node,
            VarKind::Edge => Ty::Edge,
            VarKind::Value => Ty::Any,
        };
        let slot = self.slot("", kind, ty, graph);
        self.slots[slot].name = format!("${slot}").into();
        slot
    }

    /// The visible variable `name`.
    fn lookup(&self, name: &str) -> Option<Slot> {
        let slot = self
            .scope
            .iter()
            .rev()
            .find(|(n, _)| &**n == name)
            .map(|(_, s)| *s)?;
        for w in &self.watched {
            if slot != w.own && (w.first..w.end).contains(&slot) {
                w.foreign.borrow_mut().push(slot);
            }
        }
        for n in &self.named {
            n.borrow_mut().insert((name.into(), slot));
        }
        Some(slot)
    }

    /// Binds a predicate of the element `own` of the graph pattern whose
    /// slots start at `first`, and lists the slots of that pattern it reads,
    /// in a subquery too, its own element's aside.
    fn element_value(
        &mut self,
        own: Slot,
        first: Slot,
        e: &Spanned<ast::Expr>,
    ) -> Result<(Expr, Vec<Slot>), Error> {
        self.watched.push(Watched {
            own,
            first,
            end: self.next,
            foreign: std::cell::RefCell::default(),
        });
        let bound = self.bind_value(e);
        let foreign = self.watched.pop().map(|w| w.foreign.into_inner());
        Ok((bound?, foreign.unwrap_or_default()))
    }

    /// Runs `f` and lists the slots declared before it that it reads.
    fn watching<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<(T, Vec<Slot>), Error> {
        self.watched.push(Watched {
            own: Slot::MAX,
            first: 0,
            end: self.next,
            foreign: std::cell::RefCell::default(),
        });
        let r = f(self);
        let read = self.watched.pop().map(|w| w.foreign.into_inner());
        let mut read = read.unwrap_or_default();
        read.sort_unstable();
        read.dedup();
        Ok((r?, read))
    }

    /// Binds a subquery with `f` and gives its parts and result columns; the
    /// pipeline, the scope and the columns are then those of before. Records
    /// the slots declared outside it that it reads.
    fn subquery(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(usize, ResultColumns), Error> {
        let scope = self.scope.clone();
        let parts = std::mem::take(&mut self.parts);
        let many = std::mem::replace(&mut self.many, false);
        let columns = std::mem::take(&mut self.columns);
        let unit = self.unit_result;
        let graph = self.current_graph;
        let first = self.next;
        let outer = std::mem::replace(&mut self.outer, first);
        // A subquery reads a group variable as the list it is.
        let each = self.each.take();
        // Its aggregates read a variable of a `LET` around it as they read
        // any other outer variable.
        let lets = std::mem::take(&mut self.lets);
        let r = self.watching(f);
        self.lets = lets;
        self.each = each;
        self.many = many;
        self.outer = outer;
        self.current_graph = graph;
        self.unit_result = unit;
        let result = std::mem::replace(&mut self.columns, columns);
        let sub = std::mem::replace(&mut self.parts, parts);
        self.scope = scope;
        let ((), read) = r?;
        self.reads = true;
        self.subqueries.push(sub);
        self.subquery_slots
            .resize(self.subqueries.len() - 1, Vec::new());
        self.subquery_slots.push(read);
        Ok((self.subqueries.len() - 1, result))
    }

    /// The index of graph `id` in the statement's graph list.
    fn graph_index(&mut self, id: u64) -> usize {
        match self.graphs.iter().position(|g| *g == id) {
            Some(i) => i,
            None => {
                self.graphs.push(id);
                self.graphs.len() - 1
            }
        }
    }

    /// The index of parameter `name`.
    fn param(&mut self, name: &str) -> usize {
        match self.params.iter().position(|p| &**p == name) {
            Some(i) => i,
            None => {
                self.params.push(name.into());
                self.params.len() - 1
            }
        }
    }

    // ---------------------------------------------------------------
    // Sessions and procedures.

    fn bind_session_set(&mut self, set: &ast::SessionSet) -> Result<Option<SessionCmd>, Error> {
        Ok(Some(match set {
            ast::SessionSet::Schema(Spanned(r, span)) => {
                let id = self.at(*span, |b| b.resolve_schema(r))?;
                self.current_schema = id;
                SessionCmd::Schema(id)
            }
            ast::SessionSet::Graph(Spanned(g, span)) => {
                let id = self.at(*span, |b| b.resolve_graph_expr(g))?;
                self.current_graph = id;
                SessionCmd::Graph(id)
            }
            ast::SessionSet::TimeZone(Spanned(text, span)) => {
                gate("GS15")?;
                let zone = self.at(*span, |_| session_zone(&text.value))?;
                SessionCmd::TimeZone(zone)
            }
            ast::SessionSet::Parameter(p) => return self.bind_session_parameter(&p.0),
        }))
    }

    /// Adds the commands of a `SESSION RESET` to `out`: each names what a new
    /// session has.
    ///
    // Ported from tamnd/zu @ a821319 crates/zu/src/session.rs `reset`
    // (Apache-2.0).
    fn bind_session_reset(
        &mut self,
        reset: &ast::SessionReset,
        out: &mut Vec<SessionCmd>,
    ) -> Result<(), Error> {
        let schema = SessionCmd::Schema(self.session.home_schema);
        let graph = SessionCmd::Graph(self.session.home_graph);
        let zone = SessionCmd::TimeZone(Zone::UTC);
        match reset.0.as_ref().map(|Spanned(a, _)| a) {
            // Every characteristic.
            None | Some(ast::SessionResetArgs::Characteristics) => {
                gate("GS04")?;
                out.extend([schema, graph, zone, SessionCmd::ResetParameters]);
            }
            Some(ast::SessionResetArgs::Schema) => {
                gate("GS05")?;
                out.push(schema);
            }
            Some(ast::SessionResetArgs::Graph) => {
                gate("GS06")?;
                out.push(graph);
            }
            Some(ast::SessionResetArgs::TimeZone) => {
                gate("GS07")?;
                out.push(zone);
            }
            Some(ast::SessionResetArgs::Parameters) => {
                gate("GS08")?;
                out.push(SessionCmd::ResetParameters);
            }
            // The parameter need not exist, as in zu: it does not afterwards.
            Some(ast::SessionResetArgs::Parameter(name)) => {
                gate("GS16")?;
                out.push(SessionCmd::ResetParameter(name.0.clone()));
            }
        }
        Ok(())
    }

    /// The body of a program, and the path of the schema of its `AT` clause.
    fn bind_procedure(&mut self, p: &ast::Procedure) -> Result<(Body, Option<Arc<str>>), Error> {
        self.at_schema(p.at.as_ref(), |b| {
            let schema = p.at.as_ref().map(|_| b.schema_text()).transpose()?;
            Ok((b.bind_procedure_body(p)?, schema))
        })
    }

    fn bind_procedure_body(&mut self, p: &ast::Procedure) -> Result<Body, Error> {
        self.bind_definitions(&p.binding_variable_defs)?;
        self.top_constants = self.constants.iter().map(|(_, s)| *s).collect();
        if !p.next_statements.is_empty() {
            // A statement block with `NEXT` (GQ20, rmp #203): one query.
            self.bind_block(p, true)?;
            return Ok(Body::Query(self.finish()));
        }
        let Spanned(st, span) = &p.statement;
        self.at(*span, |b| b.bind_statement(st))
    }

    fn bind_statement(&mut self, st: &ast::Statement) -> Result<Body, Error> {
        match st {
            ast::Statement::Catalog(list) if statements::only_calls(list) => {
                // A lone `CALL`, which the oracle parses as a
                // catalog-modifying statement (TS-19 Ambiguities).
                self.bind_calls(list)?;
                Ok(Body::Query(self.finish()))
            }
            ast::Statement::Catalog(list) if statements::has_call(list) => {
                self.bind_catalog_list(list)?;
                Ok(Body::Query(self.finish()))
            }
            ast::Statement::Catalog(list) => {
                // A catalog statement reads nothing but the names of graphs.
                let known = |(_, s): &(Box<str>, Slot)| self.known_graphs.contains_key(s);
                if !self.constants.iter().all(known) {
                    return Err(statements::rule(
                        "a definition other than a graph known before the statement runs, in a \
                         procedure of catalog-modifying statements",
                    ));
                }
                let mut ops = Vec::new();
                for Spanned(c, span) in list {
                    ops.push(
                        self.at(*span, |b| b.bind_catalog(c))
                            .map_err(crate::query::bound::catalog_failure)?,
                    );
                }
                Ok(Body::Catalog(ops))
            }
            ast::Statement::Query(q) => {
                self.bind_composite(q)?;
                Ok(Body::Query(self.finish()))
            }
            ast::Statement::Data(d) => {
                self.bind_data(d)?;
                Ok(Body::Query(self.finish()))
            }
        }
    }

    /// The bound query of the parts bound so far.
    fn finish(&mut self) -> Query {
        let kind = match (self.reads, self.writes) {
            (_, false) => StatementKind::Read,
            (false, true) => StatementKind::Write,
            (true, true) => StatementKind::ReadWrite,
        };
        Query {
            slots: std::mem::take(&mut self.slots),
            params: std::mem::take(&mut self.params),
            fixed: std::mem::take(&mut self.fixed),
            constants: std::mem::take(&mut self.top_constants),
            graphs: std::mem::take(&mut self.graphs),
            late: std::mem::take(&mut self.late),
            parts: std::mem::take(&mut self.parts),
            columns: std::mem::take(&mut self.columns),
            subqueries: std::mem::take(&mut self.subqueries),
            kind,
        }
    }
}
