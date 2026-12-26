//! Authentication and authorisation ([TS-23]; rmp #48).
//!
//! The application implements [`Authoriser`]; the crate asks it before
//! every catalog and data action (FR-AUTH-001):
//!
//! * **Statements.** After planning and before execution, the crate
//!   collects every `(action, object)` pair the plan can perform
//!   ([`requests`]) and asks once per distinct pair, with the object's owner
//!   (FR-AUTH-002). A refusal fails the statement with 42NFF before any
//!   effect. A statement therefore fails if its plan could perform a
//!   refused action, even when the data would not have led it to. EXPLAIN
//!   asks the same pairs, from the same plan (rmp #428). The statements a
//!   procedure runs are asked about when they run.
//! * **Error messages.** A statement that breaks a closed graph type fails
//!   with G2000. Its message names the element's labels and properties only
//!   if `READ` on the graph is allowed, which is asked at that moment
//!   (rmp #431; `src/query/exec/write.rs`).
//! * **API calls** (index, constraint and directory management,
//!   transaction listing and termination) ask once per call. The methods of
//!   [`crate::Database`] ask nothing: the handle is an administrative
//!   capability (user decision of 2026-12-22, rmp #395).
//! * **Actions** are Neo4j's privilege names ([`Action`]; Neo4j Operations
//!   Manual "Read privileges", "Write privileges" and "DBMS EXECUTE
//!   privileges", read 2026-12-22):
//!   * `TRAVERSE` and `READ` for every graph a plan scans, seeks or
//!     expands;
//!   * `READ` for every graph from which an expression can read a property,
//!     label or endpoint of an element, however the statement got the
//!     element: also from a parameter or a procedure ([`Origins`]);
//!   * `CREATE` for an insert, `DELETE` for a delete;
//!   * `SET LABEL`, `REMOVE LABEL` and `SET PROPERTY` by the items of `SET`
//!     and `REMOVE`; `SET PROPERTY` also covers the removal of a property;
//!   * `CREATE` and `DROP` per catalog kind; `CREATE OR REPLACE` of an
//!     object that exists asks both;
//!   * `TRAVERSE` and `READ` for a graph type whose content a catalog
//!     statement takes: `COPY OF`, and the type a new graph names
//!     ([`type_requests`]);
//!   * `EXECUTE PROCEDURE` and `EXECUTE FUNCTION` for a call, beside the
//!     actions on data that the routine declares ([`crate::proc`]);
//!   * the index, constraint and transaction actions.
//! * **Objects** ([`Object`]): a catalog path for data, catalog, index and
//!   constraint actions, the object of a data action being its graph; a
//!   routine's registered name for the execute actions; a transaction
//!   identifier for `SHOW TRANSACTION` and `TERMINATE TRANSACTION`, whose
//!   owner is the transaction's principal.
//!
//! PostgreSQL (PostgreSQL Licence) has the same shape: it checks the
//! permissions of a plan's relations when the plan is initialised, also
//! for `EXPLAIN` (REL_18_0 `src/backend/executor/execMain.c:851`, `InitPlan`
//! calls `ExecCheckPermissions`), and `ACL_EXECUTE` before it enters a
//! routine (`src/backend/commands/functioncmds.c:2226`, `ExecuteCallStmt`).
//! `CREATE TABLE ... LIKE` needs `SELECT` on the table it copies
//! (`src/backend/parser/parse_utilcmd.c:1168`, `transformTableLikeClause`).
//!
//! The trait is dyn-compatible: its methods return boxed futures, as
//! `async fn` in a trait is not object-safe, so no `async-trait`
//! dependency is needed (TS-23 Crates). Nothing here is reusable from a
//! crate; GraphLite's model was rejected for its own grant syntax
//! (BR-AUTH-001; task #3 plan §4.15).
//!
//! [TS-23]: ../../docs/technical-spec/interfaces.md

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;

use crate::catalog::{Definition, Kind};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::query::bound::{
    CatalogOp, GraphTypeOf, GraphTypeSource, OnExisting, Path, RemoveItem, Selector, SetItem,
    late_index,
};
use crate::query::exec::write::inline_type_name;
use crate::query::expr::graph::GraphOp;
use crate::query::expr::{Expr, Slot, When};
use crate::query::functions::Func;
use crate::query::plan::{Node, Op, Plan, Seek};
use crate::tx::Transaction;
use crate::types::Value;

/// A boxed future, `Send`, as the [`Authoriser`] methods return.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// An action the crate asks to perform (TS-23; Neo4j privilege names).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    /// Find nodes and edges of a graph. On any catalog object: see it in
    /// `show_catalog`. Asked with [`Action::Read`] on a graph type that a
    /// catalog statement reads.
    Traverse,
    /// Read the properties, labels and endpoints of a graph's elements. On
    /// a graph type: take its content, to copy it or to create a graph of
    /// that type.
    Read,
    /// Create nodes and edges in a graph.
    Create,
    /// Delete nodes and edges of a graph.
    Delete,
    /// Add labels to nodes of a graph.
    SetLabel,
    /// Remove labels from nodes of a graph.
    RemoveLabel,
    /// Set or remove properties of a graph's elements.
    SetProperty,
    /// Create a catalog object of a kind.
    CreateDirectory,
    /// Drop a directory.
    DropDirectory,
    /// Create a schema.
    CreateSchema,
    /// Drop a schema.
    DropSchema,
    /// Create a graph type.
    CreateGraphType,
    /// Drop a graph type.
    DropGraphType,
    /// Create a graph.
    CreateGraph,
    /// Drop a graph.
    DropGraph,
    /// Create an index on a graph.
    CreateIndex,
    /// Drop an index of a graph.
    DropIndex,
    /// List the indexes of a graph.
    ShowIndex,
    /// Create a constraint on a graph.
    CreateConstraint,
    /// Drop a constraint of a graph.
    DropConstraint,
    /// List the constraints of a graph.
    ShowConstraint,
    /// See another principal's transaction.
    ShowTransaction,
    /// Terminate another principal's transaction.
    TerminateTransaction,
    /// Call a procedure: one the application registered, or a built-in one.
    /// Not asked for the `show_*` procedures, which stand for Neo4j's
    /// `SHOW` commands and have actions of their own.
    ExecuteProcedure,
    /// Call a function: one the application registered, or one of
    /// `gds.similarity` and `gds.linkprediction`. Not asked for `point` and
    /// `point.distance`, which are built-in functions in Neo4j, "always
    /// executable".
    ExecuteFunction,
}

impl Action {
    /// The privilege name: Neo4j's, such as `TRAVERSE` or `CREATE INDEX`,
    /// and `CREATE` or `DROP` followed by the catalog kind.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Action::Traverse => "TRAVERSE",
            Action::Read => "READ",
            Action::Create => "CREATE",
            Action::Delete => "DELETE",
            Action::SetLabel => "SET LABEL",
            Action::RemoveLabel => "REMOVE LABEL",
            Action::SetProperty => "SET PROPERTY",
            Action::CreateDirectory => "CREATE DIRECTORY",
            Action::DropDirectory => "DROP DIRECTORY",
            Action::CreateSchema => "CREATE SCHEMA",
            Action::DropSchema => "DROP SCHEMA",
            Action::CreateGraphType => "CREATE GRAPH TYPE",
            Action::DropGraphType => "DROP GRAPH TYPE",
            Action::CreateGraph => "CREATE GRAPH",
            Action::DropGraph => "DROP GRAPH",
            Action::CreateIndex => "CREATE INDEX",
            Action::DropIndex => "DROP INDEX",
            Action::ShowIndex => "SHOW INDEX",
            Action::CreateConstraint => "CREATE CONSTRAINT",
            Action::DropConstraint => "DROP CONSTRAINT",
            Action::ShowConstraint => "SHOW CONSTRAINT",
            Action::ShowTransaction => "SHOW TRANSACTION",
            Action::TerminateTransaction => "TERMINATE TRANSACTION",
            Action::ExecuteProcedure => "EXECUTE PROCEDURE",
            Action::ExecuteFunction => "EXECUTE FUNCTION",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The object of an action.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Object {
    /// A catalog object by its absolute path, such as `/public/lpg`: the
    /// graph of a data, index or constraint action, the object a catalog
    /// action creates or drops.
    Catalog(String),
    /// A transaction by its identifier (`show_transactions`).
    Transaction(u64),
    /// A procedure or function by its registered name, such as
    /// `gds.pageRank.stream`: the object of the execute actions. It has no
    /// owner: the owner passed with it is empty.
    Routine(String),
}

impl fmt::Display for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Object::Catalog(p) | Object::Routine(p) => f.write_str(p),
            Object::Transaction(id) => write!(f, "transaction {id}"),
        }
    }
}

/// A principal an [`Authoriser::authenticate`] accepts, with its optional
/// home schema and home graph (FR-SES-002).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authenticated {
    /// The principal.
    pub principal: String,
    /// Its home schema's path, if it has one.
    pub home_schema: Option<String>,
    /// Its home graph's path, if it has one.
    pub home_graph: Option<String>,
}

/// The authentication and authorisation abstraction (ABS-002, TS-23),
/// implemented by the application.
///
/// Rust API sessions receive their principal from the application and are
/// not authenticated (FR-SES-001): only [`Authoriser::authorise`] is
/// called through the Rust API. The Bolt server endpoint (`bolt::Server`,
/// Cargo feature `bolt`) calls `authenticate` and `impersonate`, whose
/// default implementations refuse.
///
/// # What is asked
///
/// Every statement and every operation of a [`crate::Session`] is asked
/// about, before it has any effect. A refused one fails with 42NFF, "access
/// denied", also when only [`crate::Session::explain`] was called. Two
/// calls leave out what is refused instead: `show_catalog` lists the
/// objects on which `TRAVERSE` is allowed, and the transaction list holds
/// the transactions of others on which `SHOW TRANSACTION` is allowed.
///
/// * Calling a procedure or function asks [`Action::ExecuteProcedure`] or
///   [`Action::ExecuteFunction`] on its name, before its code is entered.
///   It runs with the caller's own rights: the data it touches through its
///   context is asked about as well.
/// * `CREATE GRAPH TYPE ... COPY OF` and `CREATE GRAPH ... TYPED` with the
///   name of a graph type ask [`Action::Traverse`] and [`Action::Read`] on
///   that type, with its own owner; for the inline type of a graph, on the
///   graph too.
/// * A statement that breaks a closed graph type has failed when
///   [`Action::Read`] on the graph is asked for it. The answer only decides
///   whether the message of its G2000 error names the labels and properties
///   of the element.
/// * The methods of [`crate::Database`] ask nothing. Who holds the handle
///   administers the database: give it only to code that may take backups,
///   register routines and open sessions of any principal.
/// * A refused object and a missing one give different codes: 42NFF for a
///   refusal; 42002, 22N51 or 22N11 for an object that does not exist. A
///   principal can therefore learn that a name it may not access exists.
pub trait Authoriser: Send + Sync {
    /// The principal of `credentials` under `scheme`, or `None` for a
    /// refusal. The Bolt server endpoint asks it for each `HELLO` of Bolt
    /// 5.0 and each `LOGON` of the later versions (FR-BOLT-011).
    ///
    /// `scheme` is the client's text, such as `basic`, `bearer`, `kerberos`,
    /// `none` or a name of the application's own. `credentials` holds the
    /// two fields of a Bolt authentication token in one text:
    ///
    /// * for `basic`, `principal:credentials`, as in RFC 7617, which is the
    ///   user name, a colon and the password: split it at the first colon. A
    ///   user name with a colon is refused before this call;
    /// * for another scheme, the same if the token has a principal that is
    ///   not empty, and else the credentials alone: a token of `bearer`, an
    ///   empty text for `none`.
    ///
    /// The other fields of a token, such as `realm`, are not passed. The
    /// endpoint puts no part of the credentials in a message or an event;
    /// nor should the application. Compare a secret in constant time. The
    /// endpoint drops the future when its time limit for authentication
    /// passes or the client leaves.
    fn authenticate<'a>(
        &'a self,
        scheme: &'a str,
        credentials: &'a str,
    ) -> BoxFuture<'a, Option<Authenticated>> {
        let _ = (scheme, credentials);
        Box::pin(async { None })
    }

    /// The principal that `principal` acts as when it asks to impersonate
    /// `target`, or `None` for a refusal (FR-BOLT-012). The Bolt server
    /// endpoint asks it for each transaction whose `BEGIN` or auto-commit
    /// `RUN` has an `imp_user`, and for each `ROUTE` with one. The
    /// transaction then belongs to the principal returned, with the home
    /// schema and graph of `principal`.
    ///
    /// The endpoint drops the future when the client sends `RESET` or
    /// leaves.
    fn impersonate<'a>(
        &'a self,
        principal: &'a str,
        target: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        let _ = (principal, target);
        Box::pin(async { None })
    }

    /// Whether `principal` may perform `action` on `object`, whose owner
    /// is `owner` (FR-AUTH-002).
    fn authorise<'a>(
        &'a self,
        principal: &'a str,
        action: Action,
        object: &'a Object,
        owner: &'a str,
    ) -> BoxFuture<'a, bool>;
}

/// One authorisation request: an action, its object and the object's
/// owner.
pub(crate) type Request = (Action, Object, String);

/// The error of a refused request (42NFF, `interfaces.md`); the message
/// names the action and the object, never a value.
pub(crate) fn refused(action: Action, object: &Object) -> Error {
    Error::new(
        codes::C42NFF,
        format!("permission denied: {action} on {object}"),
    )
}

/// Asks `auth` every request of `requests` for `principal`, each once, in
/// order; the first refusal fails with 42NFF. Two requests are one only if
/// their owners are too: in a database that holds a catalog name with a
/// `/`, which can no longer be created, two objects can have one path.
///
/// # Errors
///
/// 42NFF for a refused request.
pub(crate) async fn ask_all(
    auth: &dyn Authoriser,
    principal: &str,
    requests: &[Request],
) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    for (action, object, owner) in requests {
        if !seen.insert((*action, object, owner)) {
            continue;
        }
        if !auth.authorise(principal, *action, object, owner).await {
            return Err(refused(*action, object));
        }
    }
    Ok(())
}

/// The absolute path of catalog object `id`, `/` joined.
///
/// # Errors
///
/// Storage errors of the catalog read.
pub(crate) fn path_of(tx: &mut Transaction, id: u64) -> Result<String, Error> {
    let p = tx.path(id)?.unwrap_or_default();
    Ok(format!("/{}", p.join("/")))
}

/// The owner of catalog object `id`; empty if it does not exist.
///
/// # Errors
///
/// Storage errors of the catalog read.
pub(crate) fn owner_of(tx: &mut Transaction, id: u64) -> Result<String, Error> {
    Ok(tx.object(id)?.map(|o| o.owner).unwrap_or_default())
}

/// The request about graph `id` for `action`.
///
/// # Errors
///
/// Storage errors of the catalog read.
pub(crate) fn on_graph(tx: &mut Transaction, action: Action, id: u64) -> Result<Request, Error> {
    Ok((action, Object::Catalog(path_of(tx, id)?), owner_of(tx, id)?))
}

/// Every request the plan `plan` can perform (module documentation), with
/// `graphs` the statement's graphs by index, `params` its parameter values
/// and `principal` the owner of what a catalog statement creates in a
/// parent the same statement creates.
///
/// # Errors
///
/// Storage errors of the catalog reads.
pub(crate) fn requests(
    plan: &Plan,
    graphs: &[u64],
    params: &[Value],
    tx: &mut Transaction,
    principal: &str,
) -> Result<Vec<Request>, Error> {
    let mut acts: BTreeSet<(Action, usize)> = BTreeSet::new();
    let mut out: Vec<Request> = Vec::new();
    let nodes = nodes(plan);
    let mut created = Created::default();
    for Placed { node: n, .. } in &nodes.list {
        match &n.op {
            Op::Catalog(ops) => {
                for (path, _) in ops.iter().map(CatalogOp::changes).filter(|c| c.1) {
                    *created.paths.entry(path).or_default() += 1;
                }
            }
            Op::ProcedureCall { routine, .. } => {
                created.anywhere |= routine.get().mode() == crate::proc::Mode::ReadWrite;
            }
            _ => {}
        }
    }
    for Placed { node: n, .. } in &nodes.list {
        // No wildcard arm: a new operator, or a new item of one, must state
        // what it asks (rmp #380).
        match &n.op {
            Op::AllNodesScan { graph, .. }
            | Op::LabelScan { graph, .. }
            | Op::IndexSeek { graph, .. }
            | Op::Expand { graph, .. } => {
                acts.insert((Action::Traverse, *graph));
                acts.insert((Action::Read, *graph));
            }
            Op::Repeat(r) => {
                acts.insert((Action::Traverse, r.graph));
                acts.insert((Action::Read, r.graph));
            }
            Op::Product(p) => {
                acts.insert((Action::Traverse, p.graph));
                acts.insert((Action::Read, p.graph));
            }
            Op::Insert { graph, .. } => {
                acts.insert((Action::Create, *graph));
            }
            Op::Set { graph, items } => {
                for i in items {
                    let action = match i {
                        SetItem::Prop(..) | SetItem::All(..) => Action::SetProperty,
                        SetItem::Label(..) => Action::SetLabel,
                    };
                    acts.insert((action, *graph));
                }
            }
            Op::Remove { graph, items } => {
                for i in items {
                    let action = match i {
                        RemoveItem::Prop(..) => Action::SetProperty,
                        RemoveItem::Label(..) => Action::RemoveLabel,
                    };
                    acts.insert((action, *graph));
                }
            }
            Op::Delete { graph, .. } => {
                acts.insert((Action::Delete, *graph));
            }
            Op::Catalog(ops) => out.extend(catalog_requests(tx, ops, principal, &created)?),
            Op::ProcedureCall { routine, graph, .. } => {
                if let Some(action) = routine.execute() {
                    let name = routine.get().sig.name.clone();
                    out.push((action, Object::Routine(name), String::new()));
                }
                for (action, all) in routine.requests() {
                    if all {
                        for g in tx.graph_ids()? {
                            out.push(on_graph(tx, action, g)?);
                        }
                    } else {
                        acts.insert((action, *graph));
                    }
                }
            }
            // A graph pattern that joins with a value (rmp #605): it shows
            // whether the graph has that element, as a scan does.
            Op::Project(items) => {
                for (_, x) in items {
                    if let Expr::Graph(GraphOp::Element { graph, .. }, _) = x {
                        acts.insert((Action::Traverse, *graph));
                        acts.insert((Action::Read, *graph));
                    }
                }
            }
            // They only transform rows; what their expressions read is
            // asked about below.
            Op::Argument
            | Op::Select { .. }
            | Op::Filter(_)
            | Op::Apply { .. }
            | Op::Eager
            | Op::Define(_)
            | Op::Table(_)
            | Op::Combine { .. }
            | Op::Aggregate { .. }
            | Op::Distinct(_)
            | Op::Sort(_)
            | Op::Top { .. }
            | Op::Unwind { .. }
            | Op::Limit { .. }
            | Op::Produce(_) => {}
        }
    }
    // PERF: a statement that already asks READ on each of its graphs, as
    // every plain query does, needs no analysis of its expressions.
    if (0..graphs.len()).any(|g| !acts.contains(&(Action::Read, g))) {
        let read = Origins::of_plan(&nodes, graphs.len(), params).reads();
        acts.extend(read.into_iter().map(|g| (Action::Read, g)));
    }
    for (action, g) in acts {
        let Some(&id) = graphs.get(g) else {
            continue;
        };
        let Some(path) = late_index(id).map(|i| &plan.late[i]) else {
            out.push(on_graph(tx, action, id)?);
            continue;
        };
        out.extend(on_late_graph(tx, action, path, principal)?);
    }
    Ok(out)
}

/// The requests for `action` on a late graph ([`Plan::late`]): with the
/// owner of the graph that is at `path` now, which the statement may leave
/// there, and with `principal`, who owns the graph that the statement, or a
/// procedure that it calls, creates there.
///
/// # Errors
///
/// Storage errors of the catalog reads.
pub(crate) fn on_late_graph(
    tx: &mut Transaction,
    action: Action,
    path: &[Box<str>],
    principal: &str,
) -> Result<Vec<Request>, Error> {
    let names: Vec<&str> = path.iter().map(|s| &**s).collect();
    let now = tx.resolve(&names)?.filter(|o| o.kind == Kind::Graph);
    let object = Object::Catalog(format!("/{}", names.join("/")));
    Ok(owners(now.as_ref().map(|o| &*o.owner), Some(principal))
        .map(|owner| (action, object.clone(), owner.to_string()))
        .collect())
}

/// The graphs that `plan` gives to a parameter of a routine that is a graph,
/// as far as they are known before it runs: a graph by name or of a
/// parameter, or a variable that is one in every row; then the paths of the
/// late ones. The call asks for
/// `READ` on them, and on those that depend on a row
/// ([`crate::proc::argument::accept`]).
pub(crate) fn graph_arguments(plan: &Plan, params: &[Value]) -> (BTreeSet<u64>, BTreeSet<Path>) {
    let nodes = nodes(plan);
    let mut late = BTreeSet::new();
    let mut out = BTreeSet::new();
    let mut given: Vec<(&Expr, usize)> = Vec::new();
    for Placed { node: n, place, .. } in &nodes.list {
        if let Op::ProcedureCall { routine, args, .. } = &n.op {
            let kinds = routine.get().sig.params.iter().map(|p| &p.kind);
            given.extend(
                args.iter()
                    .zip(kinds)
                    .filter(|(_, k)| **k == crate::proc::Kind::Graph)
                    .map(|(x, _)| (x, *place)),
            );
        }
    }
    // The variables followed so far.
    let mut seen = BTreeSet::new();
    while let Some((x, place)) = given.pop() {
        match x {
            Expr::Lit(Value::Graph(id)) => {
                out.insert(*id);
            }
            Expr::Param(i) => {
                if let Some(Value::Graph(id)) = params.get(*i) {
                    out.insert(*id);
                }
            }
            Expr::Graph(GraphOp::Named(path), _) => {
                late.insert(path.clone());
            }
            Expr::Call(Func::GraphRef, args) => given.extend(args.iter().map(|x| (x, place))),
            Expr::Convert(x, _, _) => given.push((x, place)),
            Expr::Slot(s) | Expr::Const(s) | Expr::ValueQuery(_, s) => {
                // The definition nearest to the place that reads it.
                for at in nodes.outwards(place) {
                    let before = given.len();
                    for n in nodes.list.iter().filter(|n| n.place == at) {
                        let items: &[_] = match &n.node.op {
                            Op::Project(items) => items,
                            Op::Define(items) => items,
                            _ => continue,
                        };
                        let of = items.iter().filter(|(t, _)| t == s);
                        given.extend(of.map(|(_, x)| (x, at)));
                    }
                    if given.len() > before {
                        if !seen.insert((at, *s)) {
                            given.truncate(before);
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    (out, late)
}

/// The nodes of a plan, and where each is.
///
/// The operands of a composite query use the same slots for their variables
/// (`Binder::slot`), so a slot stands for one variable only within a place:
/// the statement, or an operand, with the subplans that its operators evaluate
/// and without the operands of the composite queries in it. What a place reads
/// and does not bind is of the place around it, and no two of these bind one
/// slot.
struct Nodes<'p> {
    /// Each before its inputs.
    list: Vec<Placed<'p>>,
    /// The place around each place but the first, the statement.
    around: Vec<Option<usize>>,
}

struct Placed<'p> {
    node: &'p Node,
    place: usize,
    /// The place of its first operand, when it is an [`Op::Combine`]; those of
    /// the others follow.
    operands: usize,
}

impl Nodes<'_> {
    /// `place`, and the places around it.
    fn outwards(&self, place: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(place), |p| self.around[*p])
    }
}

/// Every node of `plan`, its subplans included.
fn nodes(plan: &Plan) -> Nodes<'_> {
    let mut out = Nodes {
        list: Vec::new(),
        around: vec![None],
    };
    let mut subs: Vec<Option<&Node>> = plan.subs.iter().map(Some).collect();
    let mut stack: Vec<(&Node, usize)> = vec![(&plan.root, 0)];
    loop {
        while let Some((node, place)) = stack.pop() {
            let operands = out.around.len();
            let own = match &node.op {
                Op::Combine { operands, .. } => operands.len(),
                _ => 0,
            };
            out.around.resize(operands + own, Some(place));
            let at = |i: usize| if i < own { operands + i } else { place };
            stack.extend(node.children.iter().enumerate().map(|(i, c)| (c, at(i))));
            for (i, _) in crate::query::plan::subs_of(&node.op) {
                stack.extend(subs[i].take().map(|s| (s, place)));
            }
            out.list.push(Placed {
                node,
                place,
                operands,
            });
        }
        // One that no operator evaluates.
        match subs.iter_mut().find_map(Option::take) {
            Some(s) => stack.push((s, 0)),
            None => return out,
        }
    }
}

/// Whether `v` is a node, an edge or a path, or holds one at any depth.
pub(crate) fn holds_element(v: &Value) -> bool {
    let mut stack = vec![v];
    while let Some(v) = stack.pop() {
        match v {
            Value::Node(_) | Value::Edge(_) | Value::Path(_) => return true,
            Value::Table(t) if t.has_elements() => return true,
            Value::List(l) => stack.extend(l.iter()),
            Value::Record(r) => stack.extend(r.iter().map(|(_, v)| v)),
            _ => {}
        }
    }
    false
}

/// The graphs of the statement that can hold the elements in each slot
/// (rmp #381).
///
/// An expression reads an element from whichever graph of the statement
/// holds it (`Cx::with_record`), and an element need not come from a scan:
/// a parameter, at any depth of its value, and a procedure can give one.
/// The elements a scan, an expansion or an insert gives are of its own
/// graph; those of a parameter or a procedure can be of any, but some built-ins
/// give none ([`crate::proc::RoutineRef::yields_elements`]). The analysis
/// ignores the order of the operators, so it can only name too many graphs.
/// It keeps apart the values without an element, so that `FOR r IN $rows
/// INSERT (:P {v: r.v})` still asks `CREATE` alone.
struct Origins<'p> {
    nodes: &'p Nodes<'p>,
    /// By place and slot ([`Nodes`]).
    slots: HashMap<(usize, Slot), BTreeSet<usize>>,
    /// By parameter: whether its value holds an element.
    params: Vec<bool>,
    /// The number of graphs of the statement.
    graphs: usize,
}

impl<'p> Origins<'p> {
    /// The origins of the slots of a plan with `nodes`.
    fn of_plan(nodes: &'p Nodes<'p>, graphs: usize, params: &[Value]) -> Origins<'p> {
        let mut o = Origins {
            nodes,
            slots: HashMap::new(),
            params: params.iter().map(holds_element).collect(),
            graphs,
        };
        // Up to the fixed point; inputs first, so that one pass, and one to
        // see that nothing changed, are the usual case.
        loop {
            let mut changed = false;
            for n in nodes.list.iter().rev() {
                changed |= o.bind(n);
            }
            if !changed {
                break;
            }
        }
        o
    }

    /// The origins of `slot`, read in `place`; none before it is bound.
    fn at(&self, place: usize, slot: Slot) -> impl Iterator<Item = usize> {
        let mut around = self.nodes.outwards(place);
        let found = around.find_map(|p| self.slots.get(&(p, slot)));
        found.into_iter().flatten().copied()
    }

    /// Adds `from` to the origins of `slot`, which `place` binds; whether that
    /// changed them.
    fn add(&mut self, place: usize, slot: Slot, from: BTreeSet<usize>) -> bool {
        let s = self.slots.entry((place, slot)).or_default();
        let before = s.len();
        s.extend(from);
        s.len() > before
    }

    /// Adds the origins of the slots `n` binds; whether any changed.
    fn bind(&mut self, n: &Placed<'_>) -> bool {
        let (op, place) = (&n.node.op, n.place);
        let one = |g: &usize| BTreeSet::from([*g]);
        let mut bound: Vec<(Slot, BTreeSet<usize>)> = Vec::new();
        match op {
            Op::AllNodesScan { graph, slot }
            | Op::LabelScan { graph, slot, .. }
            | Op::IndexSeek { graph, slot, .. } => bound.push((*slot, one(graph))),
            Op::Expand {
                graph, edge, to, ..
            } => bound.extend([(*edge, one(graph)), (*to, one(graph))]),
            Op::Repeat(r) => {
                bound.extend([r.walk, r.to, r.entry, r.exit].map(|s| (s, one(&r.graph))));
                for (a, b) in &r.groups {
                    bound.extend([(*a, one(&r.graph)), (*b, one(&r.graph))]);
                }
            }
            Op::Product(p) => {
                bound.extend(p.slots.iter().map(|s| (*s, one(&p.graph))));
                bound.extend([p.path, p.to].map(|s| (s, one(&p.graph))));
            }
            Op::Insert { graph, pattern } => {
                let new = pattern.nodes.iter().filter(|n| !n.existing);
                bound.extend(new.map(|n| (n.slot, one(graph))));
                bound.extend(pattern.edges.iter().map(|e| (e.slot, one(graph))));
            }
            Op::ProcedureCall {
                routine, yields, ..
            } => {
                if routine.yields_elements() {
                    bound.extend(yields.iter().map(|(_, s)| (*s, self.any())));
                }
            }
            Op::Project(items) => {
                bound.extend(items.iter().map(|(s, e)| (*s, self.of(place, e))));
            }
            Op::Define(items) => {
                bound.extend(items.iter().map(|(s, e)| (*s, self.of(place, e))));
            }
            Op::Aggregate {
                keys, aggs, post, ..
            } => {
                bound.extend(
                    keys.iter()
                        .chain(post)
                        .map(|(s, e)| (*s, self.of(place, e))),
                );
                bound.extend(aggs.iter().map(|(s, _, _, e)| (*s, self.of(place, e))));
            }
            Op::Combine {
                operands, columns, ..
            } => bound.extend(columns.iter().enumerate().map(|(i, s)| {
                let of = operands.iter().zip(n.operands..);
                (*s, of.flat_map(|(o, p)| self.at(p, o[i])).collect())
            })),
            Op::Unwind { slot, source, .. } => bound.push((*slot, self.of(place, source))),
            Op::Argument
            | Op::Select { .. }
            | Op::Filter(_)
            | Op::Apply { .. }
            | Op::Eager
            | Op::Table(_)
            | Op::Distinct(_)
            | Op::Sort(_)
            | Op::Top { .. }
            | Op::Limit { .. }
            | Op::Set { .. }
            | Op::Remove { .. }
            | Op::Delete { .. }
            | Op::Catalog(_)
            | Op::Produce(_) => {}
        }
        each_expr(op, &mut |e| {
            e.walk(&mut |x| {
                if let Expr::Let(defs, _) | Expr::Each(defs, ..) = x {
                    bound.extend(defs.iter().map(|(s, d)| (*s, self.of(place, d))));
                }
            });
        });
        let mut changed = false;
        for (s, from) in bound {
            changed |= self.add(place, s, from);
        }
        changed
    }

    /// Every graph of the statement.
    fn any(&self) -> BTreeSet<usize> {
        (0..self.graphs).collect()
    }

    /// The origins of the elements the value of `e` in `place` can hold: those
    /// of every slot, parameter and value query in it.
    fn of(&self, place: usize, e: &Expr) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        e.walk(&mut |x| match x {
            Expr::Slot(s) | Expr::Const(s) | Expr::ValueQuery(_, s) => {
                out.extend(self.at(place, *s));
            }
            Expr::TableQuery(_, columns) => {
                for (_, s) in columns.iter() {
                    out.extend(self.at(place, *s));
                }
            }
            Expr::Param(i) if self.params.get(*i).copied().unwrap_or(false) => {
                out.extend(0..self.graphs);
            }
            _ => {}
        });
        out
    }

    /// The graphs from which an expression of `nodes` can read a property,
    /// a label or an endpoint of an element: the reads of
    /// [`crate::query::expr::Env`].
    fn reads(&self) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        for Placed { node, place, .. } in &self.nodes.list {
            each_expr(&node.op, &mut |e| {
                e.walk(&mut |x| match x {
                    Expr::Prop(source, _) | Expr::Labels(source, _) => {
                        out.extend(self.of(*place, source));
                    }
                    Expr::IsTyped(source, _, t) | Expr::Convert(source, _, t)
                        if t.reads_content() =>
                    {
                        out.extend(self.of(*place, source));
                    }
                    Expr::Graph(op, args) if op.reads_content() => {
                        out.extend(args.iter().flat_map(|a| self.of(*place, a)));
                    }
                    Expr::Switch(operand, whens, _) => {
                        let tests = whens.iter().flat_map(|(tests, _)| tests);
                        for t in tests.filter(|t| When::reads_content(t)) {
                            out.extend(self.of(*place, operand));
                            out.extend(t.operand().into_iter().flat_map(|e| self.of(*place, e)));
                        }
                    }
                    Expr::Call(Func::PathValue, args) => {
                        out.extend(args.iter().flat_map(|a| self.of(*place, a)));
                    }
                    _ => {}
                });
            });
        }
        out
    }
}

/// Calls `f` on every expression `op` evaluates.
fn each_expr(op: &Op, f: &mut dyn FnMut(&Expr)) {
    match op {
        Op::IndexSeek { seek, .. } => match seek {
            Seek::Eq(es) => es.iter().for_each(f),
            Seek::Range(lo, hi) => lo.iter().chain(hi).for_each(f),
            Seek::Point(e) => f(e),
        },
        Op::Select { selector, .. } => match selector {
            Selector::Any(e) | Selector::Shortest(e) | Selector::ShortestGroups(e) => f(e),
            Selector::All | Selector::AllShortest | Selector::AnyShortest => {}
        },
        Op::Product(p) => p.exprs(f),
        Op::Filter(es) => es.iter().for_each(f),
        Op::Delete { items, .. } => items.iter().for_each(f),
        Op::Project(items) => items.iter().for_each(|(_, e)| f(e)),
        Op::Define(items) => items.iter().for_each(|(_, e)| f(e)),
        Op::Aggregate {
            keys,
            aggs,
            post,
            having,
        } => {
            keys.iter().chain(post).for_each(|(_, e)| f(e));
            aggs.iter().for_each(|(_, _, _, e)| f(e));
            having.iter().for_each(f);
        }
        Op::Sort(keys) => keys.iter().for_each(|(e, _)| f(e)),
        Op::Top {
            keys,
            offset,
            limit,
            ..
        } => {
            keys.iter().for_each(|(e, _)| f(e));
            offset.iter().chain([limit]).for_each(f);
        }
        Op::Unwind { source, .. } => f(source),
        Op::Limit { offset, limit, .. } => offset.iter().chain(limit).for_each(f),
        Op::Insert { pattern, .. } => {
            let nodes = pattern.nodes.iter().flat_map(|n| &n.props);
            let edges = pattern.edges.iter().flat_map(|e| &e.props);
            nodes.chain(edges).for_each(|(_, e)| f(e));
        }
        Op::Set { items, .. } => {
            for i in items {
                match i {
                    SetItem::Prop(_, _, e) => f(e),
                    SetItem::All(_, props) => props.iter().for_each(|(_, e)| f(e)),
                    SetItem::Label(..) => {}
                }
            }
        }
        Op::ProcedureCall { args, .. } => args.iter().for_each(f),
        Op::Argument
        | Op::AllNodesScan { .. }
        | Op::LabelScan { .. }
        | Op::Expand { .. }
        | Op::Repeat(_)
        | Op::Apply { .. }
        | Op::Eager
        | Op::Table(_)
        | Op::Combine { .. }
        | Op::Distinct(_)
        | Op::Remove { .. }
        | Op::Catalog(_)
        | Op::Produce(_) => {}
    }
}

/// The owners an object may have when the statement uses it: that of the
/// object that is there now, and `mine`, the principal, if the statement
/// creates one; each once.
fn owners<'a>(now: Option<&'a str>, mine: Option<&'a str>) -> impl Iterator<Item = &'a str> {
    now.into_iter().chain(mine.filter(|m| now != Some(m)))
}

/// What a statement may create.
#[derive(Default)]
struct Created<'a> {
    /// How many of its catalog statements create an object at each path.
    paths: BTreeMap<&'a [Box<str>], usize>,
    /// Whether it calls a procedure that writes, which can create an object
    /// at any path.
    anywhere: bool,
}

/// Who creates an object that a catalog statement reads.
#[derive(Clone, Copy)]
enum Creator<'a> {
    /// No statement before it: only the object that is there now is read.
    Nobody,
    /// The principal, always: the object read is its own.
    Always(&'a str),
    /// The principal, perhaps: `IF NOT EXISTS` keeps the object that is
    /// there now, a statement in the body of a `CALL` may not run, and a
    /// procedure may create the object.
    Perhaps(&'a str),
}

/// The requests of a list of catalog statements. Each asks its action on
/// the created or dropped object's path: with the object's owner for a
/// drop, and for a create the owner of its parent, or `principal` when the
/// parent does not exist yet (the same list creates it). `CREATE OR
/// REPLACE` drops an object of its kind that exists, and so asks the drop
/// of it too, with that object's owner (rmp #394); an object an earlier
/// statement of the list creates is `principal`'s. The graph type a
/// statement reads is asked about too ([`type_requests`]). `IF EXISTS` and
/// `IF NOT EXISTS` change no request: a principal that may not create or
/// drop the object does not learn whether it exists. `all` is what the
/// whole statement may create.
fn catalog_requests(
    tx: &mut Transaction,
    ops: &[CatalogOp],
    principal: &str,
    all: &Created<'_>,
) -> Result<Vec<Request>, Error> {
    let mut out = Vec::new();
    // What the list has created so far, unless it keeps what was there.
    let mut created: BTreeMap<&[Box<str>], Kind> = BTreeMap::new();
    // Whether a statement other than `op` creates an object at `path`.
    let others = |op: &CatalogOp, path: &[Box<str>]| {
        let own = op.changes() == (path, true);
        all.anywhere || all.paths.get(path).is_some_and(|&n| n > usize::from(own))
    };
    let creator = |created: &BTreeMap<_, _>, op: &CatalogOp, path: &[Box<str>], kind: Kind| {
        if created.get(path) == Some(&kind) {
            Creator::Always(principal)
        } else if others(op, path) {
            Creator::Perhaps(principal)
        } else {
            Creator::Nobody
        }
    };
    for op in ops {
        let (path, kind, create, drop) = match op {
            CatalogOp::CreateSchema { path, .. } => (path, Kind::Schema, true, false),
            CatalogOp::DropSchema { path, .. } => (path, Kind::Schema, false, true),
            CatalogOp::CreateGraph { path, existing, .. } => {
                (path, Kind::Graph, true, *existing == OnExisting::Replace)
            }
            CatalogOp::DropGraph { path, .. } => (path, Kind::Graph, false, true),
            CatalogOp::CreateGraphType { path, existing, .. } => (
                path,
                Kind::GraphType,
                true,
                *existing == OnExisting::Replace,
            ),
            CatalogOp::DropGraphType { path, .. } => (path, Kind::GraphType, false, true),
        };
        let (creates, drops) = match kind {
            Kind::Directory => (Action::CreateDirectory, Action::DropDirectory),
            Kind::Schema => (Action::CreateSchema, Action::DropSchema),
            Kind::GraphType => (Action::CreateGraphType, Action::DropGraphType),
            Kind::Graph => (Action::CreateGraph, Action::DropGraph),
        };
        let names: Vec<&str> = path.iter().map(|s| &**s).collect();
        let object = Object::Catalog(format!("/{}", names.join("/")));
        // Before `op` is recorded below: a type may replace itself by a copy.
        if let Some(read) = type_read(op) {
            let by = creator(&created, op, read, Kind::GraphType);
            out.extend(type_requests(tx, read, by)?);
        }
        let (like, copy) = graph_read(op);
        for (read, typed) in [(like, true), (copy, false)] {
            if let Some(read) = read {
                let by = creator(&created, op, read, Kind::Graph);
                out.extend(graph_requests(tx, read, typed, by)?);
            }
        }
        if drop {
            let mine = others(op, path);
            let owner = match tx.resolve(&names)? {
                // A plain drop names what is there, whatever its kind.
                Some(o) if o.kind == kind || !create => Some(o.owner),
                _ if mine => Some(principal.to_string()),
                _ if !create => Some(String::new()),
                _ => None,
            };
            if let Some(owner) = owner {
                out.push((drops, object.clone(), owner));
            }
        }
        if create {
            let parent = tx.resolve(&names[..names.len().saturating_sub(1)])?;
            let owner = parent.map_or_else(|| principal.to_string(), |o| o.owner);
            out.push((creates, object, owner));
            if !op.keeps() {
                created.insert(path, kind);
            }
        }
    }
    Ok(out)
}

/// The path of the graph type whose content `op` takes, if it takes one's.
/// No wildcard arm: a new statement, or a new source of a type, must state
/// what it reads (rmp #431).
fn type_read(op: &CatalogOp) -> Option<&[Box<str>]> {
    match op {
        CatalogOp::CreateGraph { graph_type, .. } => match graph_type {
            GraphTypeOf::Named(p) => Some(p),
            GraphTypeOf::Open | GraphTypeOf::Inline(_) | GraphTypeOf::Like(_) => None,
        },
        CatalogOp::CreateGraphType { source, .. } => match source {
            GraphTypeSource::Copy(p) => Some(p),
            GraphTypeSource::Inline(_)
            | GraphTypeSource::Like(_)
            | GraphTypeSource::External(_) => None,
        },
        CatalogOp::CreateSchema { .. }
        | CatalogOp::DropSchema { .. }
        | CatalogOp::DropGraph { .. }
        | CatalogOp::DropGraphType { .. } => None,
    }
}

/// The path of an object that a statement may name.
type PathOf<'a> = Option<&'a [Box<str>]>;

/// The paths of the graphs that `op` reads: the one whose graph type it takes
/// (`LIKE`, GG04) and the one whose elements it copies (GG05).
fn graph_read(op: &CatalogOp) -> (PathOf<'_>, PathOf<'_>) {
    match op {
        CatalogOp::CreateGraph {
            graph_type, copy, ..
        } => {
            let like = match graph_type {
                GraphTypeOf::Like(h) => Some(h.as_slice()),
                GraphTypeOf::Open | GraphTypeOf::Inline(_) | GraphTypeOf::Named(_) => None,
            };
            (like, copy.as_deref())
        }
        CatalogOp::CreateGraphType {
            source: GraphTypeSource::Like(h),
            ..
        } => (Some(h), None),
        CatalogOp::CreateGraphType {
            source:
                GraphTypeSource::Copy(_) | GraphTypeSource::Inline(_) | GraphTypeSource::External(_),
            ..
        }
        | CatalogOp::CreateSchema { .. }
        | CatalogOp::DropSchema { .. }
        | CatalogOp::DropGraph { .. }
        | CatalogOp::DropGraphType { .. } => (None, None),
    }
}

/// The requests of a statement that reads the graph at `path`: `TRAVERSE` and
/// `READ`, with the owners it may have (`creator`). `typed`: it takes the
/// graph's type, so a graph type of the catalog that the graph has is asked
/// about too. Nothing is asked for a graph that does not exist: the statement
/// fails with 42002.
fn graph_requests(
    tx: &mut Transaction,
    path: &[Box<str>],
    typed: bool,
    creator: Creator<'_>,
) -> Result<Vec<Request>, Error> {
    let names: Vec<&str> = path.iter().map(|s| &**s).collect();
    let on = |path: &str, owner: &str| {
        [Action::Traverse, Action::Read]
            .map(|a| (a, Object::Catalog(path.to_string()), owner.to_string()))
    };
    let at = format!("/{}", names.join("/"));
    let mine = match creator {
        Creator::Always(owner) => return Ok(on(&at, owner).into()),
        Creator::Perhaps(owner) => Some(owner),
        Creator::Nobody => None,
    };
    let now = tx.resolve(&names)?.filter(|o| o.kind == Kind::Graph);
    let owners = owners(now.as_ref().map(|g| &*g.owner), mine);
    let mut out: Vec<Request> = owners.flat_map(|o| on(&at, o)).collect();
    let Some(g) = &now else {
        return Ok(out);
    };
    if let (true, Definition::Graph(d)) = (typed, &g.definition)
        && d.graph_type != 0
        && let Some(t) = tx.object(d.graph_type)?
        && t.name != inline_type_name(&g.name)
    {
        out.extend(on(&path_of(tx, t.id)?, &t.owner));
    }
    Ok(out)
}

/// The requests of a statement that takes the content of the graph type at
/// `path`: `TRAVERSE` and `READ`, as for a graph that is read, with the
/// owners it may have (`creator`). The inline type of a graph is a part of
/// the graph, so the graph is asked about too: an application knows it by the
/// graph's path, not by the name the crate gives the type. Nothing is asked
/// for a type that does not exist: the statement fails with 42002
/// (FR-AUTH-005).
fn type_requests(
    tx: &mut Transaction,
    path: &[Box<str>],
    creator: Creator<'_>,
) -> Result<Vec<Request>, Error> {
    let names: Vec<&str> = path.iter().map(|s| &**s).collect();
    let on = |path: String, owner: &str| {
        [Action::Traverse, Action::Read]
            .map(|a| (a, Object::Catalog(path.clone()), owner.to_string()))
    };
    let at = format!("/{}", names.join("/"));
    let mine = match creator {
        Creator::Always(owner) => return Ok(on(at, owner).into()),
        Creator::Perhaps(owner) => Some(owner),
        Creator::Nobody => None,
    };
    let now = tx.resolve(&names)?.filter(|o| o.kind == Kind::GraphType);
    let owners = owners(now.as_ref().map(|t| &*t.owner), mine);
    let mut out: Vec<Request> = owners.flat_map(|o| on(at.clone(), o)).collect();
    let Some(t) = &now else {
        return Ok(out);
    };
    if let Some(name) = t.name.strip_prefix(&inline_type_name(""))
        && let Some(g) = tx.lookup(t.parent, name)?
        && matches!(&g.definition, Definition::Graph(d) if d.graph_type == t.id)
    {
        out.extend(on(path_of(tx, g.id)?, &g.owner));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
