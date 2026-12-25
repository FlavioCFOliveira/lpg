//! Import (TS-26; FR-IMP-002 to FR-IMP-005, UC-OPS-003; rmp #57).
//!
//! [`run`] checks the request, resolves and authorises the target, creates
//! the report, opens the input as a [`Source`] and imports it by one
//! transaction ([`transactional`]) or by the fast initial load
//! ([`super::fast::load`]); a database-scope dump is imported as TS-26
//! item D fixes ([`database`]). A refused import therefore leaves every
//! file as it was (rmp #405). Only a database-scope import reads its dump
//! before it asks: what it creates, and so what it asks, is in the dump.
//! Once created, the report is committed whatever the outcome, so an
//! aborted import's report names the record that stopped it (FR-IMP-004).
//!
//! **Transactional import** (TS-26): one transaction through
//! `create_node` and `insert_edge` (`src/storage/graph.rs`); it adds all
//! its records or none, and its writes with their old versions must fit
//! the memory cap (FR-LIM-007). Its identifier map, its skipped
//! identifiers and the uniqueness values it checks within the input are
//! one [`SpillMap`] each ([`ImportMap`]; design Q4 of M-S8Q, rmp #92),
//! each with a workspace of its own ([`MapWorkspace`]): they spill to
//! `tmp/` at its quota instead of failing at the cap. Each record is
//! checked before it is written: duplicate input identifiers, unknown or
//! skipped endpoints, the graph's constraints (existence, type and node-key
//! existence per record, uniqueness against the committed data and within
//! the input) and its closed graph type ([`TypeCheck`]), so that
//! a skipped record never reaches the commit's own checks.

use std::collections::{HashMap, HashSet};

use super::dump::{self, Scope};
use super::model::{
    Ahead, Constraints, DUPLICATE_ID, ENTRY_OVERHEAD, Invalid, Pos, Report, SHARED_ID,
    SKIPPED_ENDPOINT, Tokens, UNKNOWN_ENDPOINT, resolve,
};
use super::{
    Format, ImportMode, ImportRequest, ImportSummary, ImportTarget, check_import, invalid_argument,
};
use crate::auth::{Action, Object, Request};
use crate::catalog::{
    DEFAULT_GRAPH, DEFAULT_GRAPH_ID, DEFAULT_SCHEMA, DEFAULT_SCHEMA_ID, Kind, TokenKind,
};
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::index::{Entity, SchemaDef, State, schema_key};
use crate::storage::btree::Keys;
use crate::storage::btree::node::put_varint;
use crate::storage::engine::Engine;
use crate::storage::error::Error as StorageError;
use crate::storage::graph::EdgeEnds;
use crate::storage::memory::Reservation;
use crate::storage::spill::{Budget, OP_KIND, RUN_KEY, SpillMap};
use crate::sync::Arc;
use crate::sync::atomic::{AtomicU64, Ordering};
use crate::tx::{Isolation, Transaction};
use crate::types::cast::is_data_exception;

use super::model::Source;
use super::types::{End, TypeCheck};

/// The data actions of an import into the graph at `path` owned by
/// `owner` (TS-26 Authorisation).
fn data_requests(path: &str, owner: &str) -> Vec<Request> {
    [Action::Create, Action::SetLabel, Action::SetProperty]
        .into_iter()
        .map(|a| (a, Object::Catalog(path.to_owned()), owner.to_owned()))
        .collect()
}

/// The graph at absolute path `path`: its identifier and owner.
///
/// # Errors
///
/// 22N51 if no graph has that path.
pub(crate) fn graph_at(engine: &Engine, path: &str) -> Result<(u64, String, String), Error> {
    let mut tx = engine.begin(Isolation::Snapshot)?;
    let names: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
    let found = tx.resolve(&names)?;
    tx.abort();
    match found {
        Some(o) if o.kind == Kind::Graph => Ok((o.id, format!("/{}", names.join("/")), o.owner)),
        _ => Err(Error::new(
            codes::C22N51,
            "graph reference not found: the path names no graph",
        )),
    }
}

/// Runs import `req` for `principal`, asking `auth` once per `(action,
/// object)` pair, with the transaction memory limit `memory_limit`
/// (module documentation).
///
/// # Errors
///
/// 22N11 for a request that does not fit (FR-IMP-003); 22N51 for a missing
/// graph; 42NFF for a refusal; the code of the invalid record that aborted
/// the import; 22N05 for a malformed header or a damaged dump; 51N41 for a
/// fast load into a graph that is not empty or a database import into a
/// catalog that holds other objects; 51N72, 51N73 for the memory cap and
/// the transaction limit; 50N00 for I/O failures.
pub(crate) fn run(
    engine: &Engine,
    req: &ImportRequest,
    principal: &str,
    memory_limit: Option<u64>,
    auth: &dyn Fn(&[Request]) -> Result<(), Error>,
) -> Result<ImportSummary, Error> {
    check_import(req)?;
    let storage = engine.core().storage.clone();
    let mut report = ReportSlot {
        storage: &*storage,
        req,
        report: None,
    };
    let mut skipped = None;
    let r = run_with(
        engine,
        req,
        principal,
        memory_limit,
        auth,
        &mut report,
        &mut skipped,
    );
    // A failed import skipped nothing: it added nothing.
    let skipped = skipped.filter(|_| r.is_ok());
    let (invalid, committed) = match report.report {
        Some(mut report) => {
            let count = report.count;
            let mut lines = skipped.iter().flat_map(|s| &s.all);
            let written =
                lines.try_for_each(|(pos, d)| report.skipped(&req.nodes[0].name, *pos, d));
            (count, written.and_then(|()| report.commit()))
        }
        None => (0, Ok(())),
    };
    // The data commit is the import's commit point: after it the outcome
    // is success whatever happens to the report, which is reported beside
    // the counts (rmp #57 DECISION on FINDING 456). Before it, a failed
    // report is the cause of the import's error.
    match r {
        Ok(mut summary) => {
            summary.invalid = invalid;
            summary.report_error = committed.err();
            let skipped = skipped.into_iter().flat_map(|s| s.all);
            summary.skipped_definitions = skipped.map(|(_, d)| d).collect();
            Ok(summary)
        }
        Err(e) => Err(match committed {
            Ok(()) => e,
            // Its cause tells why the outcome is unknown.
            Err(_) if e.status() == codes::C08007 => e,
            Err(re) => e.caused_by(re),
        }),
    }
}

/// The report of an import, created once every request is allowed.
struct ReportSlot<'s> {
    storage: &'s dyn crate::storage::Storage,
    req: &'s ImportRequest,
    report: Option<Report<'s>>,
}

impl<'s> ReportSlot<'s> {
    /// Creates the report file.
    ///
    /// # Errors
    ///
    /// As [`Report::create`].
    fn create(&mut self) -> Result<&mut Report<'s>, Error> {
        let r = self.req;
        let report = Report::create(self.storage, &r.report_location, &r.report, r.on_invalid)?;
        Ok(self.report.insert(report))
    }
}

fn run_with(
    engine: &Engine,
    req: &ImportRequest,
    principal: &str,
    memory_limit: Option<u64>,
    auth: &dyn Fn(&[Request]) -> Result<(), Error>,
    report: &mut ReportSlot<'_>,
    skipped: &mut Option<dump::Skipped>,
) -> Result<ImportSummary, Error> {
    let storage = engine.core().storage.clone();
    let open = |name: &str| -> Result<Box<dyn crate::storage::StorageFile>, Error> {
        storage
            .open(&req.location.join(name))
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => invalid_argument("an input file does not exist"),
                _ => super::files::io_error(e),
            })
    };
    let check = || engine.check_stopped().map_err(Error::from);
    if req.target == ImportTarget::Database {
        let file = open(&req.nodes[0].name)?;
        let d = dump::verify(
            &*file,
            &req.nodes[0].name,
            Some(&engine.core().pool),
            &check,
        )?;
        if d.scope != Scope::Database {
            return Err(invalid_argument(
                "a graph-scope dump imports into a graph, not a database",
            ));
        }
        return database(engine, &d, principal, auth, report, req.workers.get());
    }
    let ImportTarget::Graph(path) = &req.target else {
        unreachable!("handled above")
    };
    let (graph, path, owner) = graph_at(engine, path)?;
    auth(&data_requests(&path, &owner))?;
    let report = report.create()?;
    let pool = &engine.core().pool;
    let mut go = |source: &mut dyn Source| -> Result<ImportSummary, Error> {
        let source = &mut Ahead::new(engine, source);
        let (nodes, edges) = match req.mode {
            ImportMode::Transactional => {
                let mut tx = engine.begin(Isolation::Serializable)?;
                tx.memory_limit = memory_limit;
                match transactional(&mut tx, engine, graph, source, report) {
                    Ok(n) => {
                        tx.commit()?;
                        n
                    }
                    Err(e) => {
                        tx.abort();
                        return Err(e);
                    }
                }
            }
            ImportMode::FastLoad => {
                super::fast::load(engine, graph, source, report, req.workers.get())?
            }
        };
        Ok(ImportSummary {
            nodes,
            edges,
            ..ImportSummary::default()
        })
    };
    match req.format {
        Format::Dump => {
            let file = open(&req.nodes[0].name)?;
            let d = dump::verify(
                &*file,
                &req.nodes[0].name,
                Some(&engine.core().pool),
                &check,
            )?;
            if d.scope != Scope::Graph {
                return Err(invalid_argument(
                    "a database-scope dump imports into a database, not a graph",
                ));
            }
            *skipped = Some(d.skipped_definitions()?);
            go(&mut d.graph(0))
        }
        Format::JsonLines => {
            let file = &req.nodes[0].name;
            go(&mut super::jsonl::Input::new(
                &*storage,
                &req.location,
                file,
                pool,
            ))
        }
        Format::GraphMl => {
            let file = &req.nodes[0].name;
            go(&mut super::graphml::Input::new(
                &*storage,
                &req.location,
                file,
                pool,
                &check,
            ))
        }
        Format::Csv => {
            let workers = match req.mode {
                ImportMode::Transactional => 1,
                ImportMode::FastLoad => req.workers.get(),
            };
            go(&mut super::csv::Input::new(&*storage, req, workers, engine))
        }
    }
}

/// The memory of one import map: a reservation from the accountant,
/// counted against the transaction's memory limit, that grows in chunks
/// of [`crate::query::exec::CHUNK`] bytes up to the operator quota Q_op =
/// min(64 MiB, cap / 16, limit / 16). These are the rules of a
/// statement's operator workspace (TS-20 Memory,
/// `crate::query::exec::Workspace`), which needs a statement that the
/// import does not have. A refusal past Q_op, at the cap (51N72) or at the
/// memory limit (51N73) makes the map spill; only
/// [`MapWorkspace::must_grow`] fails.
#[derive(Default)]
struct MapWorkspace {
    res: Option<Reservation>,
    /// The transaction's operator counter the reservation is added to.
    counted: Option<Arc<AtomicU64>>,
    /// Bytes granted to the map.
    used: u64,
}

impl MapWorkspace {
    fn reserved(&self) -> u64 {
        self.res.as_ref().map_or(0, Reservation::bytes)
    }

    /// Q_op of transaction `tx`, as `Workspace::quota` computes it, or the
    /// tests' override.
    fn quota(tx: &Transaction) -> u64 {
        let core = tx.engine().core();
        #[cfg(test)]
        if let Some(q) = *core
            .spill_quota_override
            .lock()
            .unwrap_or_else(crate::sync::PoisonError::into_inner)
        {
            return q;
        }
        let q = (core.accountant.cap() / 16).min(crate::query::exec::MAX_QUOTA);
        tx.memory_limit.map_or(q, |l| q.min(l / 16))
    }

    /// Reserves `need` more: first against the transaction's memory limit,
    /// then from the pool, which evicts before it refuses.
    fn reserve(&mut self, tx: &Transaction, need: u64) -> Result<(), StorageError> {
        tx.check_memory(need)?;
        let r = tx.engine().core().pool.reserve(need)?;
        // Relaxed: the counter is a sum that only the memory-limit checks
        // of this transaction read, as `Workspace` adds to it.
        self.counted
            .get_or_insert_with(|| tx.operator_bytes.clone())
            .fetch_add(need, Ordering::Relaxed);
        match &mut self.res {
            Some(h) => h.absorb(r),
            None => self.res = Some(r),
        }
        Ok(())
    }

    /// Grants `bytes` more within Q_op, as `Workspace::try_grow` does;
    /// `false` when refused.
    fn try_grow(&mut self, tx: &Transaction, bytes: u64) -> Result<bool, Error> {
        let Some(want) = self.used.checked_add(bytes) else {
            return Ok(false);
        };
        let have = self.reserved();
        if want <= have {
            self.used = want;
            return Ok(true);
        }
        let quota = Self::quota(tx);
        if want > quota {
            return Ok(false);
        }
        let need = (want - have)
            .max(crate::query::exec::CHUNK)
            .min(quota - have);
        match self.reserve(tx, need) {
            Ok(()) => {
                self.used = want;
                Ok(true)
            }
            Err(StorageError::MemoryLimit { .. } | StorageError::TransactionMemoryLimit { .. }) => {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Grants `bytes` more that the map cannot work without, past Q_op.
    ///
    /// # Errors
    ///
    /// 51N73 at the transaction's memory limit, 51N72 at the cap.
    fn must_grow(&mut self, tx: &mut Transaction, bytes: u64) -> Result<(), Error> {
        let want = self
            .used
            .checked_add(bytes)
            .ok_or(StorageError::MemoryLimit { requested: bytes })?;
        let have = self.reserved();
        if want > have {
            // The write set gives way first (rmp #455).
            tx.make_room(want - have)?;
            self.reserve(tx, want - have)?;
        }
        self.used = want;
        Ok(())
    }
}

impl Drop for MapWorkspace {
    fn drop(&mut self) {
        if let (Some(r), Some(c)) = (self.res.take(), &self.counted) {
            c.fetch_sub(r.bytes(), Ordering::Relaxed);
        }
    }
}

/// A [`MapWorkspace`] lent to its [`SpillMap`] with the transaction.
struct MapBudget<'w, 't> {
    ws: &'w mut MapWorkspace,
    tx: &'t mut Transaction,
}

impl Budget for MapBudget<'_, '_> {
    type Error = Error;

    fn try_grow(&mut self, bytes: u64) -> Result<bool, Error> {
        self.ws.try_grow(self.tx, bytes)
    }

    fn must_grow(&mut self, bytes: u64) -> Result<(), Error> {
        self.ws.must_grow(self.tx, bytes)
    }
}

/// One map of a transactional import (design Q4 of M-S8Q, row 12): a
/// [`SpillMap`] with its own [`MapWorkspace`]. A key longer than
/// [`RUN_KEY`] bytes, the run format's limit, stays in memory, charged
/// past the quota, as every key was before rmp #92, so that an input
/// identifier or a uniqueness prefix that long is accepted as before.
struct ImportMap {
    spill: SpillMap,
    long: HashMap<Vec<u8>, Vec<u8>>,
    ws: MapWorkspace,
    /// The value of the last lookup.
    value: Vec<u8>,
}

impl ImportMap {
    fn new(engine: &Engine) -> ImportMap {
        ImportMap {
            spill: SpillMap::new(engine.spill_dir(OP_KIND)),
            long: HashMap::new(),
            ws: MapWorkspace::default(),
            value: Vec::new(),
        }
    }

    /// The value of `key`, if the map holds it.
    ///
    /// # Errors
    ///
    /// 50N00 when a spill file cannot be read or fails its check.
    fn get(&mut self, key: &[u8]) -> Result<Option<&[u8]>, Error> {
        if key.len() > RUN_KEY {
            return Ok(self.long.get(key).map(Vec::as_slice));
        }
        if self.spill.get(key, &mut self.value)? {
            Ok(Some(&self.value))
        } else {
            Ok(None)
        }
    }

    /// Whether the map holds `key`.
    ///
    /// # Errors
    ///
    /// As [`ImportMap::get`].
    fn contains(&mut self, key: &[u8]) -> Result<bool, Error> {
        Ok(self.get(key)?.is_some())
    }

    /// Sets `key` to `value`, its memory granted in transaction `tx`.
    ///
    /// # Errors
    ///
    /// 51N72, 51N73 for memory the map cannot work without; 50N00 when a
    /// spill file cannot be written or read (ENOSPC included).
    fn insert(&mut self, key: &[u8], value: &[u8], tx: &mut Transaction) -> Result<(), Error> {
        if key.len() > RUN_KEY {
            if !self.long.contains_key(key) {
                self.ws
                    .must_grow(tx, (key.len() + value.len()) as u64 + ENTRY_OVERHEAD)?;
                self.long.insert(key.to_vec(), value.to_vec());
            }
            return Ok(());
        }
        self.spill.insert(
            key,
            value,
            &mut MapBudget {
                ws: &mut self.ws,
                tx,
            },
        )
    }
}

#[cfg(test)]
thread_local! {
    /// Tests only: whether the identifier map, the skipped identifiers and
    /// the unique keys of the last transactional import on this thread
    /// spilled.
    pub(super) static SPILLED: std::cell::Cell<[bool; 3]> =
        const { std::cell::Cell::new([false; 3]) };
}

/// The maps and checks of one transactional import.
struct State_<'r, 's> {
    report: &'r mut Report<'s>,
    tokens: Tokens,
    constraints: Constraints,
    types: TypeCheck,
    /// `(space, id)` keys ([`super::fast::id_key`]) to nodes
    /// ([`TypeCheck::put_end`]), each followed by its [`graph_tag`].
    map: ImportMap,
    /// The `(space, id)` keys of skipped nodes, those that the source could
    /// not read included, with their [`graph_tag`]s.
    skipped: ImportMap,
    /// The owned-index prefixes taken in this import, with empty values.
    unique: ImportMap,
}

/// What an import knows of an input identifier.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// No record has it.
    No,
    /// A node of the import or a skipped one has it.
    Taken,
    /// A record of another graph of the document has it ([`SHARED_ID`]).
    OtherGraph,
}

/// The bytes that tell the graph of the record at `pos` from the others of
/// its document; empty for a format without them.
fn graph_tag(pos: Pos) -> Vec<u8> {
    let mut tag = Vec::new();
    if let Some(g) = pos.graph() {
        put_varint(&mut tag, g);
    }
    tag
}

impl State_<'_, '_> {
    /// Whether an earlier record has the identifier of key `k`, for a
    /// record with the [`graph_tag`] `tag`.
    fn seen(&mut self, k: &[u8], tag: &[u8]) -> Result<Seen, Error> {
        let of = |first: &[u8]| {
            if first == tag {
                Seen::Taken
            } else {
                Seen::OtherGraph
            }
        };
        let end = self.types.end_len();
        if let Some(v) = self.map.get(k)? {
            return Ok(of(&v[end..]));
        }
        Ok(self.skipped.get(k)?.map_or(Seen::No, of))
    }

    /// Reports `inv`; under abort its error stops the import.
    fn invalid(&mut self, inv: Invalid) -> Result<(), Error> {
        self.report.invalid(inv)
    }

    /// Reports the node `id` at `pos` of `file`, whose identifier a node of
    /// another graph of the document has, and returns the error that ends
    /// the import whichever option is set.
    fn shared(&mut self, file: &Arc<str>, pos: Pos, id: &str) -> Error {
        self.report.refuse(Invalid {
            file: file.clone(),
            pos,
            id: Some(id.to_owned()),
            space: String::new(),
            error: Box::new(super::invalid_input(SHARED_ID)),
        })
    }

    /// Whether an owned-index prefix of `keys` is already taken in this
    /// import.
    fn unique_taken(&mut self, keys: &[(u64, Vec<u8>)]) -> Result<bool, Error> {
        for (_, k) in keys {
            if self.unique.contains(crate::index::prefix_of(k))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn take_unique(&mut self, keys: &[(u64, Vec<u8>)], tx: &mut Transaction) -> Result<(), Error> {
        for (_, k) in keys {
            self.unique.insert(crate::index::prefix_of(k), &[], tx)?;
        }
        Ok(())
    }
}

/// Tests only: records which maps spilled when the import ends, whether it
/// succeeds or stops at an error ([`SPILLED`]).
#[cfg(test)]
impl Drop for State_<'_, '_> {
    fn drop(&mut self) {
        SPILLED.with(|s| {
            s.set([
                self.map.spill.spilled(),
                self.skipped.spill.spilled(),
                self.unique.spill.spilled(),
            ]);
        });
    }
}

/// Imports `source` into graph `graph` in transaction `tx` (module
/// documentation), reporting invalid records to `report`. Returns the
/// nodes and edges written; the caller commits or aborts `tx`.
///
/// # Errors
///
/// As [`run`].
pub(crate) fn transactional(
    tx: &mut Transaction,
    engine: &Engine,
    graph: u64,
    source: &mut dyn Source,
    report: &mut Report<'_>,
) -> Result<(u64, u64), Error> {
    let g = tx.lock_graph(graph)?;
    let mut st = State_ {
        report,
        tokens: Tokens::new(engine),
        constraints: Constraints::of(engine, graph),
        types: TypeCheck::of(tx, engine, graph, source.stored())?,
        map: ImportMap::new(engine),
        skipped: ImportMap::new(engine),
        unique: ImportMap::new(engine),
    };
    let (mut nodes, mut edges) = (0u64, 0u64);
    let mut end = Vec::new();
    source.nodes(&mut |item| {
        let n = match item {
            Ok(n) => n,
            Err(inv) => {
                if let Some(id) = &inv.id {
                    let k = super::fast::id_key(&inv.space, id);
                    let tag = graph_tag(inv.pos);
                    match st.seen(&k, &tag)? {
                        Seen::No => st.skipped.insert(&k, &tag, tx)?,
                        Seen::Taken => {}
                        Seen::OtherGraph => return Err(st.shared(&inv.file, inv.pos, id)),
                    }
                }
                return st.invalid(inv);
            }
        };
        let tag = graph_tag(n.pos);
        let key = n.id.as_ref().map(|id| super::fast::id_key(&n.space, id));
        let fail = |st: &mut State_<'_, '_>, tx: &mut Transaction, e: Error| -> Result<(), Error> {
            if let Some(k) = &key {
                st.skipped.insert(k, &tag, tx)?;
            }
            st.invalid(Invalid {
                file: n.file.clone(),
                pos: n.pos,
                id: n.id.clone(),
                space: n.space.clone(),
                error: Box::new(e),
            })
        };
        if let (Some(k), Some(id)) = (&key, &n.id) {
            match st.seen(k, &tag)? {
                Seen::No => {}
                Seen::Taken => {
                    return st.invalid(Invalid::new(
                        &n.file,
                        n.pos,
                        Some(id),
                        codes::C22N05,
                        &format!("input failed validation: {DUPLICATE_ID}"),
                    ));
                }
                Seen::OtherGraph => return Err(st.shared(&n.file, n.pos, id)),
            }
        }
        let r = match resolve(&mut st.tokens, TokenKind::Label, &n.labels, &n.props) {
            Ok(r) => r,
            Err((e, true)) => return Err(e),
            Err((e, false)) => return fail(&mut st, tx, e),
        };
        let mut el = r.element();
        // Held until the values are in the transaction.
        let _held = match st.types.fit_node(&mut el) {
            Ok(held) => held,
            Err(e) if is_data_exception(&e) => return fail(&mut st, tx, e),
            Err(e) => return Err(e),
        };
        if let Err(e) = st.constraints.check(Entity::Node, &el) {
            return fail(&mut st, tx, e);
        }
        let node_type = match st.types.node(&el) {
            Ok(t) => t,
            Err(e) => return fail(&mut st, tx, e),
        };
        let keys = st.constraints.unique_keys(Entity::Node, 0, &el);
        if st.unique_taken(&keys)? {
            return fail(
                &mut st,
                tx,
                StorageError::ConstraintViolation(crate::storage::error::Violation::ValueInUse)
                    .into(),
            );
        }
        let id = match tx.create_node(&g, &r.tokens, &el.props) {
            Ok(id) => id,
            Err(e @ StorageError::ConstraintViolation(_)) => return fail(&mut st, tx, e.into()),
            Err(e) => return Err(e.into()),
        };
        st.take_unique(&keys, tx)?;
        if let Some(k) = &key {
            end.clear();
            st.types.put_end(End { id, node_type }, &mut end);
            end.extend_from_slice(&tag);
            st.map.insert(k, &end, tx)?;
        }
        nodes += 1;
        Ok(())
    })?;
    source.edges(&mut |item| {
        let e = match item {
            Ok(e) => e,
            Err(inv) => return st.invalid(inv),
        };
        let invalid = |st: &mut State_<'_, '_>, err: Error| {
            st.invalid(Invalid {
                file: e.file.clone(),
                pos: e.pos,
                id: e.id.clone(),
                space: String::new(),
                error: Box::new(err),
            })
        };
        let mut ends = [End {
            id: 0,
            node_type: 0,
        }; 2];
        for (i, (space, id)) in [&e.start, &e.end].into_iter().enumerate() {
            let k = super::fast::id_key(space, id);
            // Every value of the identifier map begins with an `End`, and a
            // spill file's blocks are checked.
            let len = st.types.end_len();
            let found = st.map.get(&k)?.map(|v| End::read(&v[..len]));
            match found {
                Some(end) => ends[i] = end,
                None => {
                    let why = if st.skipped.contains(&k)? {
                        SKIPPED_ENDPOINT
                    } else {
                        UNKNOWN_ENDPOINT
                    };
                    return invalid(
                        &mut st,
                        Error::new(codes::C22N05, format!("input failed validation: {why}")),
                    );
                }
            }
        }
        let r = match resolve(
            &mut st.tokens,
            TokenKind::EdgeType,
            std::slice::from_ref(&e.ty),
            &e.props,
        ) {
            Ok(r) => r,
            Err((err, true)) => return Err(err),
            Err((err, false)) => return invalid(&mut st, err),
        };
        let mut el = r.element();
        let _held = match st.types.fit_edge(&mut el, e.directed, ends[0], ends[1]) {
            Ok(held) => held,
            Err(err) if is_data_exception(&err) => return invalid(&mut st, err),
            Err(err) => return Err(err),
        };
        if let Err(err) = st.constraints.check(Entity::Edge, &el) {
            return invalid(&mut st, err);
        }
        if let Err(err) = st.types.edge(&el, e.directed, ends[0], ends[1]) {
            return invalid(&mut st, err);
        }
        let keys = st.constraints.unique_keys(Entity::Edge, 0, &el);
        if st.unique_taken(&keys)? {
            return invalid(
                &mut st,
                StorageError::ConstraintViolation(crate::storage::error::Violation::ValueInUse)
                    .into(),
            );
        }
        let between = EdgeEnds::new(ends[0].id, ends[1].id, r.tokens[0], e.directed);
        match tx.insert_edge(&g, between, &el.props) {
            Ok(_) => {}
            Err(err @ StorageError::ConstraintViolation(_)) => {
                return invalid(&mut st, err.into());
            }
            Err(err) => return Err(err.into()),
        }
        st.take_unique(&keys, tx)?;
        edges += 1;
        Ok(())
    })?;
    Ok((nodes, edges))
}

/// The create action of a catalog object of `kind`.
fn create_action(kind: Kind) -> Action {
    match kind {
        Kind::Directory => Action::CreateDirectory,
        Kind::Schema => Action::CreateSchema,
        Kind::GraphType => Action::CreateGraphType,
        Kind::Graph => Action::CreateGraph,
    }
}

/// The path of the default schema.
const SCHEMA_PATH: &str = "/public";
/// The path of the default graph.
const GRAPH_PATH: &str = "/public/lpg";

/// The object of a new database that takes the place of dump object `p`:
/// the default schema or the default graph (TS-17 Creation), which keep
/// their identifiers because sessions find their home by them.
fn default_object(p: &dump::Placed<'_>) -> Option<u64> {
    match (p.object.kind, p.path.as_str()) {
        (Kind::Schema, SCHEMA_PATH) => Some(DEFAULT_SCHEMA_ID),
        (Kind::Graph, GRAPH_PATH) => Some(DEFAULT_GRAPH_ID),
        _ => None,
    }
}

/// Imports a database-scope dump (TS-26 item D, rmp #55 DECISION 402 and
/// 413): the target catalog must hold only `/public` and an empty
/// `/public/lpg`; the dump's catalog is checked whole before anything is
/// created ([`dump::Dump::check_catalog`]); one transaction drops the
/// default graph and schema that the dump lacks, creates the dump's other
/// objects (directories, schemas, graph types, then graphs, owned by
/// `principal`), gives the default graph its graph type, and creates every
/// index and constraint definition, ONLINE with empty trees;
/// then each graph is fast-loaded, which builds those indexes and checks
/// those constraints. A failure after that transaction leaves what it
/// created, and the graphs loaded before it.
fn database(
    engine: &Engine,
    d: &dump::Dump<'_>,
    principal: &str,
    auth: &dyn Fn(&[Request]) -> Result<(), Error>,
    report: &mut ReportSlot<'_>,
    workers: usize,
) -> Result<ImportSummary, Error> {
    let core = engine.core();
    let placement = d.check_catalog()?;
    let objects = &placement.objects;
    let not_empty = || {
        Error::new(
            codes::C51N41,
            "admin operation failed: the catalog holds objects other than the default schema \
             and an empty default graph",
        )
    };
    {
        let objects = core.catalog.objects();
        if objects
            .keys()
            .copied()
            .ne([DEFAULT_SCHEMA_ID, DEFAULT_GRAPH_ID])
        {
            return Err(not_empty());
        }
    }
    // The default graph's lookup indexes, which every new database has
    // (TS-18 Default lookup indexes), do not count: the dump's definitions
    // replace them.
    if core.catalog.schema().values().any(|d| !default_lookup(d))
        || !super::fast::is_empty(engine, DEFAULT_GRAPH_ID)?
    {
        return Err(not_empty());
    }
    let schema = objects
        .iter()
        .find(|p| p.object.kind == Kind::Schema && p.path == SCHEMA_PATH);
    let graph = objects
        .iter()
        .find(|p| p.object.kind == Kind::Graph && p.path == GRAPH_PATH);
    // TS-26 Authorisation: the create action of each object created, on
    // its path; the index and constraint actions on each graph with
    // definitions; the data actions on each graph. A default object that
    // the dump lacks is dropped, and a default graph with a graph type is
    // replaced, as `CREATE OR REPLACE GRAPH` replaces one. A default graph
    // that stays as it is loses its lookup indexes to the dump's
    // definitions, which asks `DROP INDEX`; those of a graph that is
    // dropped or replaced go with it, as `DROP GRAPH` takes them.
    //
    // The owner of each request is the one a statement would give
    // (`auth::catalog_requests`): that of an object that exists for what is
    // done to it, that of the parent for a creation, and `principal` for
    // what the import creates and for the root.
    let recorded = |id: u64| {
        let objects = core.catalog.objects();
        objects
            .get(&id)
            .map(|o| o.owner.clone())
            .unwrap_or_default()
    };
    let schema_owner = recorded(DEFAULT_SCHEMA_ID);
    let graph_owner = recorded(DEFAULT_GRAPH_ID);
    let mut requests: Vec<Request> = Vec::new();
    let default_graph = Object::Catalog(GRAPH_PATH.to_owned());
    requests.push(if graph.is_some_and(|p| p.object.graph_type == 0) {
        (Action::DropIndex, default_graph, graph_owner.clone())
    } else {
        (Action::DropGraph, default_graph, graph_owner.clone())
    });
    if schema.is_none() {
        let default_schema = Object::Catalog(SCHEMA_PATH.to_owned());
        requests.push((Action::DropSchema, default_schema, schema_owner.clone()));
    }
    let mut definers: HashSet<(u64, bool)> = HashSet::new();
    for s in &d.definitions {
        // An owned index comes with its constraint.
        if !s.kind.is_index() || s.link == 0 {
            definers.insert((s.graph, s.kind.is_index()));
        }
    }
    for p in objects {
        let o = p.object;
        let owner = match default_object(p) {
            Some(DEFAULT_GRAPH_ID) => &graph_owner,
            Some(_) => &schema_owner,
            None => principal,
        };
        let mut ask = |action, owner: &str| {
            requests.push((action, Object::Catalog(p.path.clone()), owner.to_owned()));
        };
        if default_object(p).is_none() || o.graph_type != 0 {
            let in_default = schema.is_some_and(|s| s.object.id == o.parent);
            let parent = if in_default { &schema_owner } else { principal };
            ask(create_action(o.kind), parent);
        }
        if definers.contains(&(o.id, true)) {
            ask(Action::CreateIndex, owner);
        }
        if definers.contains(&(o.id, false)) {
            ask(Action::CreateConstraint, owner);
        }
        if o.kind == Kind::Graph {
            requests.extend(data_requests(&p.path, owner));
        }
    }
    requests.sort();
    requests.dedup();
    auth(&requests)?;
    let report = report.create()?;
    let mut tokens = Tokens::new(engine);
    let token = |tokens: &mut Tokens, id: u64, kind: TokenKind| -> Result<u64, Error> {
        let name = d
            .token(id, kind)
            .ok_or_else(|| super::invalid_input("a definition names an unknown token"))?;
        tokens.get(kind, name)
    };
    // One transaction: objects, then definitions.
    let mut tx = engine.begin(Isolation::Serializable)?;
    let made = (|| -> Result<HashMap<u64, u64>, Error> {
        // The empty-catalog rule read again inside the serializable
        // transaction: a catalog object, a definition or an element
        // committed concurrently fails its validation (rmp #57 FINDING
        // 460). The check above only spares a refused import the
        // authoriser's questions.
        let root: Vec<u64> = tx
            .children(crate::catalog::ROOT)?
            .iter()
            .map(|o| o.id)
            .collect();
        let public: Vec<u64> = tx
            .children(DEFAULT_SCHEMA_ID)?
            .iter()
            .map(|o| o.id)
            .collect();
        if root != [DEFAULT_SCHEMA_ID] || public != [DEFAULT_GRAPH_ID] {
            return Err(not_empty());
        }
        if tx
            .schema_defs(DEFAULT_GRAPH_ID)?
            .iter()
            .any(|d| !default_lookup(d))
        {
            return Err(not_empty());
        }
        let g = tx.graph(DEFAULT_GRAPH_ID)?;
        for t in [g.nodes, g.edges] {
            let mut any = false;
            tx.scan_chunk(t, b"", None, 1, |_, _| {
                any = true;
                false
            })?;
            if any {
                return Err(not_empty());
            }
        }
        crate::index::build::pause(core, crate::index::build::Phase::DatabaseChecked);
        let mut ids: HashMap<u64, u64> = HashMap::new();
        ids.insert(crate::catalog::ROOT, crate::catalog::ROOT);
        // A default object that the source had dropped is dropped here too.
        if graph.is_none() {
            tx.drop_object(DEFAULT_SCHEMA_ID, DEFAULT_GRAPH)?;
        }
        if schema.is_none() {
            tx.drop_object(crate::catalog::ROOT, DEFAULT_SCHEMA)?;
        }
        for p in objects {
            let o = p.object;
            let graph_type = if o.graph_type == 0 {
                None
            } else {
                Some(*ids.get(&o.graph_type).ok_or_else(|| {
                    super::invalid_input("a graph whose graph type the dump lacks")
                })?)
            };
            if let Some(existing) = default_object(p) {
                if let Some(t) = graph_type {
                    tx.retype_empty_graph(existing, t)?;
                }
                ids.insert(o.id, existing);
                continue;
            }
            let parent = *ids
                .get(&o.parent)
                .ok_or_else(|| super::invalid_input("a native dump object before its parent"))?;
            let new = match o.kind {
                Kind::Directory => tx.create_directory(parent, &o.name, principal)?,
                Kind::Schema => tx.create_schema(parent, &o.name, principal)?,
                Kind::GraphType => {
                    tx.create_graph_type(parent, &o.name, principal, &o.definition)?
                }
                Kind::Graph => tx.create_graph(parent, &o.name, principal, graph_type)?,
            };
            ids.insert(o.id, new);
        }
        // The lookup indexes the target graphs have, the default graph's
        // and those `create_graph` gave each new graph, give way to the
        // dump's definitions, so the restored graphs have exactly the
        // source's indexes (TS-18 Default lookup indexes).
        for p in objects.iter().filter(|p| p.object.kind == Kind::Graph) {
            let graph = ids[&p.object.id];
            for def in tx.schema_defs(graph)? {
                tx.drop_schema(graph, def.id)?;
            }
        }
        // The definitions' tokens, created together (rmp #400).
        let used: HashSet<u64> = d
            .definitions
            .iter()
            .flat_map(|s| s.props.iter().copied().chain([s.token]))
            .collect();
        let names: Vec<(TokenKind, String)> = d
            .catalog
            .tokens
            .iter()
            .filter(|(id, _, _)| used.contains(id))
            .map(|(_, kind, name)| (*kind, name.clone()))
            .collect();
        engine.create_tokens(&names)?;
        let mut def_ids: HashMap<u64, u64> = HashMap::new();
        for s in &d.definitions {
            def_ids.insert(s.id, core.ids.catalog()?);
        }
        let cat = tx.tree(crate::catalog::CATALOG_TREE)?;
        for s in &d.definitions {
            let graph = *ids
                .get(&s.graph)
                .ok_or_else(|| super::invalid_input("a definition of a graph the dump lacks"))?;
            let token_kind = match s.entity {
                Entity::Node => TokenKind::Label,
                Entity::Edge => TokenKind::EdgeType,
            };
            let def = SchemaDef {
                id: def_ids[&s.id],
                graph,
                kind: s.kind.clone(),
                entity: s.entity,
                token: if s.token == 0 && s.kind == crate::index::SchemaKind::Lookup {
                    0
                } else {
                    token(&mut tokens, s.token, token_kind)?
                },
                props: s
                    .props
                    .iter()
                    .map(|&p| token(&mut tokens, p, TokenKind::PropertyKey))
                    .collect::<Result<_, _>>()?,
                state: State::Online,
                tree: if s.kind.is_index() {
                    tx.create_tree(Keys::Prefix)?.id()
                } else {
                    0
                },
                side: 0,
                link: if s.link == 0 {
                    0
                } else {
                    *def_ids
                        .get(&s.link)
                        .ok_or_else(|| super::invalid_input("a definition links an unknown one"))?
                },
            };
            tx.put(cat, &schema_key(graph, def.id), &def.encode())?;
        }
        Ok(ids)
    })();
    let ids = match made {
        Ok(ids) => ids,
        Err(e) => {
            tx.abort();
            return Err(e);
        }
    };
    tx.commit()?;
    let mut summary = ImportSummary::default();
    for o in objects.iter().map(|p| p.object) {
        if o.kind != Kind::Graph {
            continue;
        }
        // The commit before this load was not the import's last: a stop
        // takes effect again, one that came during that commit included.
        if let Some(s) = engine.status() {
            s.resume();
        }
        engine.check_stopped()?;
        let mut records = d.graph(o.id);
        let source = &mut Ahead::new(engine, &mut records);
        let (n, e) = super::fast::load(engine, ids[&o.id], source, report, workers)?;
        summary.nodes += n;
        summary.edges += e;
    }
    Ok(summary)
}

/// Whether `d` is a lookup index of the default graph, as a new database
/// has (TS-18 Default lookup indexes): a database import into a new
/// database replaces them by the dump's definitions.
fn default_lookup(d: &SchemaDef) -> bool {
    d.graph == DEFAULT_GRAPH_ID && d.kind == crate::index::SchemaKind::Lookup
}
