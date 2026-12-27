//! Procedures and functions ([TS-24]; rmp #50).
//!
//! * **Registry** ([`Registry`]): one per database handle, never
//!   persisted (FR-PROC-003). It holds the built-in routines
//!   ([`builtin`]) and the application's, in one namespace (FR-API-006):
//!   a name is looked up by its whole dotted text, such as `point.distance`.
//!   Each routine has a [`Signature`]: its name, its parameters with their
//!   defaults and its result columns. Its mode is the kind of
//!   implementation it is registered with: [`ReadProcedure`] (read-only),
//!   [`WriteProcedure`] (read-write) or [`Function`] (read-only, one row of
//!   one column).
//! * **Calling.** A `CALL` runs the routine on the statement's thread,
//!   once per input row, with a context ([`ReadContext`],
//!   [`WriteContext`]) that gives the caller's transaction and snapshot
//!   through nested GQL, the cancellation status and the memory tracker.
//!   The rows it returns are pulled one batch at a time, a batch of large
//!   values ending early, and charged to the memory cap while a batch
//!   shares them; memory the routine allocates on its own is not, unless it
//!   reserves it ([`ReadContext::reserve`]; FR-LIM-006).
//! * **Arguments** are values, binding tables and graphs ([`Parameter`],
//!   [`argument`]).
//! * **Read-only** is enforced three ways (TS-24): [`ReadContext`] has no
//!   write method; the binder rejects a read-write routine in a query,
//!   where only reads are allowed (42N02); and nested GQL run through a
//!   read-only context fails with 42N02 if it would modify data.
//! * **Authorisation** (TS-23; rmp #381, #429). A call asks the execute
//!   action of the routine's kind on its name ([`RoutineRef::execute`]) and
//!   the actions the routine declares ([`RoutineRef::requests`]). Every
//!   built-in routine declares the data it reads, so that its call is
//!   refused before its code is entered; an application's routine reaches
//!   data only through nested GQL, which is authorised when it runs.
//!
//! The descriptor table (a name, its parameters with defaults, its result
//! columns, its mode and its implementation, looked up by name) is ported
//! from zu @ `a821319` (<https://github.com/tamnd/zu>, Apache-2.0, see
//! `LICENSE-APACHE`), `crates/zu-query/src/procedures.rs`
//! (`ProcedureDescriptor`, the registry map and its lookup); adapted to
//! lpg's values, to typed contexts instead of zu's mode flag, and to row
//! iterators. Studied only: Neo4j `Mode`, `ProcedureCaller` (GPL) and
//! Memgraph `mg_procedure_impl.cpp` (BSL), which check the mode at run time
//! and pass read procedures an immutable graph.
//!
//! [TS-24]: ../../docs/technical-spec/interfaces.md

pub(crate) mod argument;
pub(crate) mod builtin;

pub use argument::TableRows;

use std::collections::BTreeMap;
use std::fmt;

use crate::auth::{Action, Request};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::exec::{Cx, Held, State};
use crate::sync::{Arc, PoisonError, RwLock};
use crate::tx::Transaction;
use crate::tx::status::Status;
use crate::types::Value;

/// What a parameter takes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    /// Any value but a graph and a binding table.
    Value,
    /// A binding table (GP14) with these columns, each with the text of its
    /// GQL type; with any columns when there are none here.
    Table(Vec<(String, String)>),
    /// A graph (GP15).
    Graph,
}

/// A parameter of a routine: its name, what it takes and, when an argument
/// may be left out, its default.
#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    pub(crate) default: Option<Value>,
}

impl Parameter {
    /// A parameter that every call must give.
    #[must_use]
    pub fn new(name: &str) -> Parameter {
        Parameter {
            name: name.to_string(),
            kind: Kind::Value,
            default: None,
        }
    }

    /// A parameter whose argument may be left out, taking `default`.
    #[must_use]
    pub fn with_default(name: &str, default: Value) -> Parameter {
        Parameter {
            name: name.to_string(),
            kind: Kind::Value,
            default: Some(default),
        }
    }

    /// A parameter that takes a binding table (GP14), which the routine gets
    /// as [`Value::Table`] and reads with [`ReadContext::rows`].
    ///
    /// `columns` are the names and the GQL types of its columns, such as
    /// `("id", "INT64 NOT NULL")`: a table with others is refused. Without
    /// any, the parameter takes every table.
    ///
    /// # Examples
    ///
    /// A procedure that adds up a column:
    ///
    /// ```
    /// use lpg::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
    /// use lpg::{Error, Value};
    ///
    /// struct Total;
    ///
    /// impl ReadProcedure for Total {
    ///     fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
    ///         let mut total = 0;
    ///         // The engine has checked the argument.
    ///         if let Value::Table(sales) = &args[0] {
    ///             for row in cx.rows(sales)? {
    ///                 if let Value::Int(amount) = row?[0] {
    ///                     total += amount;
    ///                 }
    ///             }
    ///         }
    ///         Ok(Box::new(std::iter::once(Ok(vec![Value::Int(total)]))))
    ///     }
    /// }
    ///
    /// // db.register_procedure(signature, Arc::new(Total))?;
    /// // CALL shop.total(TABLE { MATCH (s:Sale) RETURN s.amount AS amount })
    /// let sales = Parameter::table("sales", &[("amount", "INT64")]);
    /// let signature = Signature::new("shop.total", vec![sales], &["total"]);
    /// # let _ = signature;
    /// ```
    #[must_use]
    pub fn table(name: &str, columns: &[(&str, &str)]) -> Parameter {
        let column = |(c, t): &(&str, &str)| ((*c).to_string(), (*t).to_string());
        Parameter {
            name: name.to_string(),
            kind: Kind::Table(columns.iter().map(column).collect()),
            default: None,
        }
    }

    /// A parameter that takes a graph (GP15), which the routine gets as
    /// [`Value::Graph`] and reaches with [`ReadContext::query_on`] and
    /// [`WriteContext::execute_on`]. The caller's principal must have the
    /// action `READ` on it, or the routine is not called; the statements the
    /// routine runs on it are authorised as the caller's own.
    ///
    /// # Examples
    ///
    /// A procedure that counts the nodes of a graph:
    ///
    /// ```
    /// use lpg::proc::{Parameter, ReadContext, ReadProcedure, Rows, Signature};
    /// use lpg::{Error, Parameters, Value};
    ///
    /// struct Order;
    ///
    /// impl ReadProcedure for Order {
    ///     fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error> {
    ///         let gql = "MATCH (n) RETURN count(*) AS nodes";
    ///         let rows = cx.query_on(&args[0], gql, &Parameters::new())?;
    ///         Ok(Box::new(rows.into_iter().map(Ok)))
    ///     }
    /// }
    ///
    /// // db.register_procedure(signature, Arc::new(Order))?;
    /// // CALL graph.order(GRAPH /shop/sales)
    /// let signature = Signature::new("graph.order", vec![Parameter::graph("g")], &["nodes"]);
    /// # let _ = signature;
    /// ```
    #[must_use]
    pub fn graph(name: &str) -> Parameter {
        Parameter {
            name: name.to_string(),
            kind: Kind::Graph,
            default: None,
        }
    }

    /// The parameter, taking NULL too, and NULL when its argument is left
    /// out.
    #[must_use]
    pub fn or_null(self) -> Parameter {
        Parameter {
            default: Some(Value::Null),
            ..self
        }
    }
}

/// The signature of a routine: its name, parameters and result columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    pub(crate) name: String,
    pub(crate) params: Vec<Parameter>,
    pub(crate) columns: Vec<String>,
}

impl Signature {
    /// A signature. `name` may be dotted, such as `my.proc`; it is looked
    /// up by its whole text. A parameter with a default must not come
    /// before one without.
    #[must_use]
    pub fn new(name: &str, params: Vec<Parameter>, columns: &[&str]) -> Signature {
        Signature {
            name: name.to_string(),
            params,
            columns: columns.iter().map(|c| (*c).to_string()).collect(),
        }
    }
}

/// The mode of a routine (FR-PROC-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reads only.
    ReadOnly,
    /// May modify data, in the caller's transaction.
    ReadWrite,
}

/// The rows a procedure returns, each with one value per result column.
pub type Rows = Box<dyn Iterator<Item = Result<Vec<Value>, Error>> + Send>;

/// A read-only procedure, implemented by the application (ABS-005).
pub trait ReadProcedure: Send + Sync {
    /// Runs the procedure with `args`, one per parameter (defaults
    /// filled in), and returns its rows, whose values are no graphs and no
    /// binding tables.
    ///
    /// # Errors
    ///
    /// The procedure's errors; they fail the statement.
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Rows, Error>;
}

/// A read-write procedure, implemented by the application (ABS-005).
pub trait WriteProcedure: Send + Sync {
    /// As [`ReadProcedure::call`], with a context that may modify data.
    ///
    /// # Errors
    ///
    /// The procedure's errors; they fail the statement.
    fn call(&self, cx: &mut WriteContext<'_>, args: &[Value]) -> Result<Rows, Error>;
}

/// A function, implemented by the application (ABS-005): a read-only
/// routine that returns one row of one column (FR-API-006).
pub trait Function: Send + Sync {
    /// The function's value for `args`.
    ///
    /// # Errors
    ///
    /// The function's errors; they fail the statement.
    fn call(&self, cx: &mut ReadContext<'_>, args: &[Value]) -> Result<Value, Error>;
}

/// What a read-only routine runs with: the caller's transaction, through
/// nested read-only GQL, the cancellation status and the memory tracker.
pub struct ReadContext<'a> {
    pub(crate) tx: &'a mut Transaction,
    pub(crate) st: &'a mut State,
    pub(crate) held: &'a mut Held,
    /// The working graph's index in the statement's graphs.
    pub(crate) graph: usize,
}

impl ReadContext<'_> {
    /// Runs the read-only GQL statement `gql` with `params` in the caller's
    /// transaction and snapshot, under the caller's principal, and returns
    /// its rows.
    ///
    /// # Errors
    ///
    /// 42N02 if the statement would modify data; the statement's errors,
    /// which also fail the calling statement.
    pub fn query(
        &mut self,
        gql: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<Vec<Value>>, Error> {
        crate::query::exec::run_nested(gql, self.tx, self.st, params, None, true)
    }

    /// Fails once the statement is cancelled, terminated or timed out; a
    /// long routine calls it from time to time.
    ///
    /// # Errors
    ///
    /// 25N14 with the reason.
    pub fn check(&self) -> Result<(), Error> {
        match &self.st.check {
            Some(c) => c(self.st.iterations),
            None => Ok(()),
        }
    }

    /// Charges `bytes` of the routine's own memory to the memory cap until
    /// the rows of this call end: once their iterator has returned its last
    /// row or an error, or is dropped. Memory a routine does not charge is
    /// not counted (FR-LIM-006).
    ///
    /// The charges of one call add up, and none can be given back earlier: a
    /// routine reserves what it keeps for its rows, not each temporary
    /// buffer. The iterator cannot reserve, since the context ends with the
    /// call. The values of the rows it returns are charged apart, and need
    /// no reservation if the iterator makes them as it goes.
    ///
    /// # Errors
    ///
    /// 51N72 when the memory cap refuses; 51N73 beyond the transaction's
    /// memory limit.
    pub fn reserve(&mut self, bytes: u64) -> Result<(), Error> {
        let mut cx = Cx {
            tx: self.tx,
            st: self.st,
        };
        self.held.grow(&mut cx, bytes)
    }

    /// The caller's principal.
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.st.session.principal
    }
}

/// What a read-write routine runs with: [`ReadContext`] and statements
/// that modify data in the caller's transaction.
pub struct WriteContext<'a> {
    pub(crate) read: ReadContext<'a>,
}

impl<'a> std::ops::Deref for WriteContext<'a> {
    type Target = ReadContext<'a>;

    fn deref(&self) -> &ReadContext<'a> {
        &self.read
    }
}

impl std::ops::DerefMut for WriteContext<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.read
    }
}

impl WriteContext<'_> {
    /// Runs the GQL statement `gql` with `params` in the caller's
    /// transaction, under the caller's principal; it may modify data.
    ///
    /// # Errors
    ///
    /// The statement's errors, which also fail the calling statement.
    pub fn execute(
        &mut self,
        gql: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<Vec<Vec<Value>>, Error> {
        crate::query::exec::run_nested(gql, self.read.tx, self.read.st, params, None, false)
    }
}

/// The implementation of a routine.
#[derive(Clone)]
pub(crate) enum Body {
    Read(Arc<dyn ReadProcedure>),
    Write(Arc<dyn WriteProcedure>),
    Function(Arc<dyn Function>),
    Builtin(builtin::Builtin),
    /// A built-in function of the similarity and link-prediction family.
    Gds(crate::algo::functions::Gds),
    /// A graph algorithm in one of its modes ([`crate::algo`]).
    Algo(&'static crate::algo::Entry, crate::algo::AlgoMode),
}

/// A registered routine.
pub(crate) struct Routine {
    pub(crate) sig: Signature,
    pub(crate) body: Body,
}

impl Routine {
    /// The routine's mode.
    pub(crate) fn mode(&self) -> Mode {
        match self.body {
            Body::Write(_) | Body::Algo(_, crate::algo::AlgoMode::Write) => Mode::ReadWrite,
            _ => Mode::ReadOnly,
        }
    }

    /// Calls the routine with `args` (module documentation).
    ///
    /// # Errors
    ///
    /// The routine's errors.
    pub(crate) fn invoke(
        &self,
        cx: &mut Cx<'_>,
        held: &mut Held,
        graph: usize,
        args: &[Value],
    ) -> Result<Rows, Error> {
        let read = ReadContext {
            tx: cx.tx,
            st: cx.st,
            held,
            graph,
        };
        match &self.body {
            Body::Read(p) => p.call(&mut { read }, args),
            Body::Write(p) => p.call(&mut WriteContext { read }, args),
            Body::Function(f) => {
                let v = f.call(&mut { read }, args)?;
                Ok(Box::new(std::iter::once(Ok(vec![v]))))
            }
            Body::Builtin(b) => builtin::run(*b, &mut { read }, args),
            Body::Gds(g) => {
                let v = g.call(&mut { read }, args)?;
                Ok(Box::new(std::iter::once(Ok(vec![v]))))
            }
            Body::Algo(e, m) => crate::algo::invoke(e, *m, &mut { read }, args),
        }
    }
}

/// A routine as the bound form and the plan hold it: compared by identity,
/// shown by name.
#[derive(Clone)]
pub(crate) struct RoutineRef(pub(crate) Arc<Routine>);

impl RoutineRef {
    /// The routine.
    pub(crate) fn get(&self) -> &Routine {
        &self.0
    }

    /// The execute action a call asks on the routine's name (TS-23; rmp
    /// #429), by Neo4j's rule (Operations Manual, "DBMS EXECUTE
    /// privileges", read 2026-12-22): every procedure and every function
    /// but the built-in functions, "which are always executable".
    pub(crate) fn execute(&self) -> Option<Action> {
        match self.0.body {
            Body::Read(_) | Body::Write(_) | Body::Algo(..) => Some(Action::ExecuteProcedure),
            Body::Function(_) | Body::Gds(_) => Some(Action::ExecuteFunction),
            Body::Builtin(b) => builtin::execute(b),
        }
    }

    /// The actions on data a call can perform, asked before the statement
    /// runs (TS-23): each with whether it concerns every graph (`true`) or
    /// the working graph. An application's routine declares none: the
    /// statements it runs are asked about when they run.
    pub(crate) fn requests(&self) -> Vec<(Action, bool)> {
        match self.0.body {
            Body::Builtin(b) => builtin::requests(b),
            Body::Algo(e, m) => crate::algo::requests(e, m),
            Body::Gds(g) => g.requests(),
            Body::Read(_) | Body::Write(_) | Body::Function(_) => Vec::new(),
        }
    }

    /// Whether a value the routine returns can hold a node, an edge or a
    /// path, whose contents an expression could then read (TS-23, Elements
    /// that no scan gives). The functions of [`Body::Gds`] return numbers.
    pub(crate) fn yields_elements(&self) -> bool {
        match self.0.body {
            Body::Read(_) | Body::Write(_) | Body::Function(_) | Body::Algo(..) => true,
            Body::Gds(_) => false,
            Body::Builtin(b) => builtin::yields_elements(b),
        }
    }
}

impl PartialEq for RoutineRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for RoutineRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.sig.name)
    }
}

/// The routines of one database handle (module documentation).
pub(crate) struct Registry {
    map: BTreeMap<String, Arc<Routine>>,
}

impl Registry {
    /// A registry holding the built-in routines only.
    pub(crate) fn with_builtins() -> Registry {
        let mut map = BTreeMap::new();
        for r in builtin::all().into_iter().chain(crate::algo::routines()) {
            map.insert(r.sig.name.clone(), Arc::new(r));
        }
        Registry { map }
    }

    /// Registers `routine`.
    ///
    /// # Errors
    ///
    /// 22N11 if its name is taken, is empty or names a schema part (`/`),
    /// if a parameter with a default comes before one without, or if one has
    /// a type or a default that is none ([`argument::check`]).
    pub(crate) fn register(&mut self, routine: Routine) -> Result<(), Error> {
        let name = &routine.sig.name;
        if name.is_empty() || name.contains('/') {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: a routine name must be non-empty and have no schema part",
            ));
        }
        argument::check(&routine.sig)?;
        let mut defaults = false;
        for p in &routine.sig.params {
            if p.default.is_some() {
                defaults = true;
            } else if defaults {
                return Err(Error::new(
                    codes::C22N11,
                    "invalid argument: a parameter without a default follows one with a default",
                ));
            }
        }
        if self.map.contains_key(name) {
            return Err(Error::new(
                codes::C22N11,
                "invalid argument: a routine with this name is registered",
            ));
        }
        self.map.insert(name.clone(), Arc::new(routine));
        Ok(())
    }

    /// The routine named `name`.
    pub(crate) fn get(&self, name: &str) -> Option<RoutineRef> {
        self.map.get(name).cloned().map(RoutineRef)
    }

    /// The names of every routine, in order.
    pub(crate) fn names(&self) -> Vec<String> {
        self.map.keys().cloned().collect()
    }

    /// The number of routines: they are only added, so an unchanged count
    /// is an unchanged registry (the plan cache, rmp #220).
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

/// What the API layer provides to statements: authorisation of nested
/// statements and the transaction list of `show_transactions`.
pub(crate) trait Host: Send + Sync {
    /// Asks every request for `principal`, blocking the statement's thread
    /// until the authoriser answers or `status` is stopped.
    ///
    /// # Errors
    ///
    /// 42NFF for a refused request; 25N14 for a stop.
    fn authorise(
        &self,
        principal: &str,
        requests: &[Request],
        status: Option<&Arc<Status>>,
    ) -> Result<(), Error>;

    /// The text of the graph type that the external object reference `uri`
    /// means for `principal` (GH01), blocking the statement's thread until the
    /// application answers or `status` is stopped; `None` if it means none.
    ///
    /// # Errors
    ///
    /// The error of the application's resolver; 25N14 for a stop.
    fn graph_type(
        &self,
        principal: &str,
        uri: &str,
        status: Option<&Arc<Status>>,
    ) -> Result<Option<String>, Error>;

    /// The `show_transactions` rows `principal` may see (FR-OBS-003); a
    /// stop of `status` ends the wait for the authoriser.
    fn transactions(&self, principal: &str, status: Option<&Arc<Status>>) -> Vec<Vec<Value>>;
}

/// The registry and host of a session, as statements see them.
#[derive(Clone)]
pub(crate) struct Procs {
    pub(crate) registry: Arc<RwLock<Registry>>,
    pub(crate) host: Option<Arc<dyn Host>>,
}

impl Procs {
    /// A registry of the built-in routines, without a host.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn builtins() -> Procs {
        Procs {
            registry: Arc::new(RwLock::new(Registry::with_builtins())),
            host: None,
        }
    }

    /// The routine named `name`.
    pub(crate) fn get(&self, name: &str) -> Option<RoutineRef> {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
    }

    /// The number of routines of the registry ([`Registry::len`]).
    pub(crate) fn len(&self) -> usize {
        self.registry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl PartialEq for Procs {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.registry, &other.registry)
    }
}

impl Eq for Procs {}

impl fmt::Debug for Procs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Procs")
            .field("host", &self.host.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
